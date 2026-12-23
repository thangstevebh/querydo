//! TLS for PostgreSQL over tokio-rustls: the check of `qd_driver::tls`, the database host as the
//! name to check also through an SSH tunnel, and `tls-server-end-point` channel binding for
//! SCRAM-SHA-256-PLUS. The cancel connection uses the same adapter.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use qd_core::{ConnectionConfig, Result, TlsInfo, TlsMode};
use ring::digest;
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres::tls::{ChannelBinding, MakeTlsConnect, TlsConnect, TlsStream};
use tokio_rustls::TlsConnector;

#[derive(Clone)]
pub(crate) struct MakeRustls {
    /// `None` for [`TlsMode::Disable`]; tokio-postgres then never asks for TLS.
    config: Option<Arc<ClientConfig>>,
    name: ServerName<'static>,
    mode: TlsMode,
    /// What the last handshake agreed on.
    info: Arc<Mutex<Option<TlsInfo>>>,
}

impl MakeRustls {
    pub(crate) fn new(config: &ConnectionConfig) -> Result<Self> {
        let rustls = qd_driver::tls::client_config(&config.tls)?;
        let name = match rustls {
            Some(_) => qd_driver::tls::server_name(config)?,
            None => ServerName::try_from("localhost").expect("a host name"),
        };
        Ok(Self {
            config: rustls,
            name,
            mode: config.tls.mode(),
            info: Arc::default(),
        })
    }

    /// `None` when the connection went without TLS, as with [`TlsMode::Prefer`] and a server
    /// that has none.
    pub(crate) fn info(&self) -> Option<TlsInfo> {
        self.info.lock().expect("tls info").clone()
    }
}

impl<S> MakeTlsConnect<S> for MakeRustls
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = RustlsStream<S>;
    type TlsConnect = RustlsConnect;
    type Error = io::Error;

    /// `domain` is the host tokio-postgres connects to, an SSH tunnel's `127.0.0.1` included;
    /// the certificate is checked against the database host instead.
    fn make_tls_connect(&mut self, _domain: &str) -> io::Result<RustlsConnect> {
        Ok(RustlsConnect(self.clone()))
    }
}

pub(crate) struct RustlsConnect(MakeRustls);

impl<S> TlsConnect<S> for RustlsConnect
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = RustlsStream<S>;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<RustlsStream<S>>> + Send>>;

    fn connect(self, stream: S) -> Self::Future {
        let make = self.0;
        Box::pin(async move {
            let config = make
                .config
                .clone()
                .ok_or_else(|| io::Error::other("TLS is off for this connection"))?;
            let stream = TlsConnector::from(config)
                .connect(make.name.clone(), stream)
                .await?;
            *make.info.lock().expect("tls info") =
                Some(qd_driver::tls::info(stream.get_ref().1, make.mode));
            Ok(RustlsStream(stream))
        })
    }
}

pub(crate) struct RustlsStream<S>(tokio_rustls::client::TlsStream<S>);

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for RustlsStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for RustlsStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> TlsStream for RustlsStream<S> {
    fn channel_binding(&self) -> ChannelBinding {
        let (_, connection) = self.0.get_ref();
        match connection
            .peer_certificates()
            .and_then(|certs| certs.first())
            .and_then(|cert| end_point_hash(cert))
        {
            Some(hash) => ChannelBinding::tls_server_end_point(hash),
            None => ChannelBinding::none(),
        }
    }
}

/// RFC 5929 `tls-server-end-point`: the certificate hashed with the hash of its signature, SHA-256
/// in place of SHA-1. `None` for a signature without one hash (Ed25519, RSA-PSS): SCRAM then goes
/// without channel binding.
fn end_point_hash(cert: &[u8]) -> Option<Vec<u8>> {
    const RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01];
    const ECDSA_SHA1: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x01];
    const ECDSA: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03];
    let oid = signature_oid(cert)?;
    let algorithm = match oid.split_last()? {
        (0x05 | 0x0b, prefix) if prefix == RSA => &digest::SHA256,
        (0x0c, prefix) if prefix == RSA => &digest::SHA384,
        (0x0d, prefix) if prefix == RSA => &digest::SHA512,
        _ if oid == ECDSA_SHA1 => &digest::SHA256,
        (0x02, prefix) if prefix == ECDSA => &digest::SHA256,
        (0x03, prefix) if prefix == ECDSA => &digest::SHA384,
        (0x04, prefix) if prefix == ECDSA => &digest::SHA512,
        _ => return None,
    };
    Some(digest::digest(algorithm, cert).as_ref().to_vec())
}

/// `Certificate ::= SEQUENCE { tbsCertificate, signatureAlgorithm SEQUENCE { OID, … }, … }`.
fn signature_oid(cert: &[u8]) -> Option<&[u8]> {
    let (0x30, certificate, _) = tlv(cert)? else {
        return None;
    };
    let (0x30, _, rest) = tlv(certificate)? else {
        return None;
    };
    let (0x30, algorithm, _) = tlv(rest)? else {
        return None;
    };
    let (0x06, oid, _) = tlv(algorithm)? else {
        return None;
    };
    Some(oid)
}

/// One DER element: tag, content, what follows it.
fn tlv(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = data.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let bytes = usize::from(first & 0x7f);
        if bytes == 0 || bytes > 4 || rest.len() < bytes {
            return None;
        }
        let (length, rest) = rest.split_at(bytes);
        (
            length
                .iter()
                .fold(0, |length, byte| length << 8 | usize::from(*byte)),
            rest,
        )
    };
    (rest.len() >= length).then(|| (tag, &rest[..length], &rest[length..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A certificate's outer shape with `oid` as its signature algorithm; the content does not
    /// matter to the hash choice.
    fn certificate(oid: &[u8]) -> Vec<u8> {
        let tbs = [0x30, 0x03, 0x02, 0x01, 0x01];
        let mut algorithm = vec![0x06, oid.len() as u8];
        algorithm.extend_from_slice(oid);
        let mut body = tbs.to_vec();
        body.extend([0x30, algorithm.len() as u8]);
        body.extend(algorithm);
        body.extend([0x03, 0x02, 0x00, 0xff]);
        let mut cert = vec![0x30, 0x81, body.len() as u8];
        cert.extend(body);
        cert
    }

    #[test]
    fn the_hash_follows_the_signature() {
        let rsa = |last: u8| [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, last];
        let ecdsa = |last: u8| [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, last];
        for (oid, length) in [
            (rsa(0x05).to_vec(), 32),
            (rsa(0x0b).to_vec(), 32),
            (rsa(0x0c).to_vec(), 48),
            (rsa(0x0d).to_vec(), 64),
            (vec![0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x01], 32),
            (ecdsa(0x02).to_vec(), 32),
            (ecdsa(0x03).to_vec(), 48),
            (ecdsa(0x04).to_vec(), 64),
        ] {
            let cert = certificate(&oid);
            assert_eq!(signature_oid(&cert), Some(oid.as_slice()));
            assert_eq!(end_point_hash(&cert).map(|hash| hash.len()), Some(length));
        }
        let ed25519 = certificate(&[0x2b, 0x65, 0x70]);
        assert_eq!(end_point_hash(&ed25519), None);
        let rsa_pss = certificate(&rsa(0x0a));
        assert_eq!(end_point_hash(&rsa_pss), None);
    }

    #[test]
    fn broken_der_has_no_hash() {
        for broken in [
            &[][..],
            &[0x30],
            &[0x30, 0x05, 0x30],
            &[0x30, 0x84, 0xff, 0xff, 0xff, 0xff],
            &[0x31, 0x00],
        ] {
            assert_eq!(end_point_hash(broken), None, "{broken:?}");
        }
    }
}
