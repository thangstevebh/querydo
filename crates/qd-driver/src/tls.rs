//! TLS for the drivers that speak it: rustls with `ring`, the CAs of the macOS keychain or of one
//! file, a certificate check per [`TlsMode`].

use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use qd_core::{
    ConnectionConfig, Error, Result, TlsConfig, TlsInfo, TlsMode, TlsProblem, expand_home,
};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{
    CryptoProvider, WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature,
    verify_tls13_signature_with_raw_key,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{
    CertificateDer, PrivateKeyDer, ServerName, SubjectPublicKeyInfoDer, UnixTime,
};
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, PeerMisbehaved,
    ProtocolVersion, RootCertStore, SignatureScheme, SupportedCipherSuite,
};

/// Also the process default: `mysql_async` builds its settings with `ClientConfig::builder()`,
/// which panics when no default is installed and more than one backend is built in.
pub fn provider() -> Arc<CryptoProvider> {
    static PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    PROVIDER
        .get_or_init(|| {
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let _ = CryptoProvider::install_default(provider.as_ref().clone());
            provider
        })
        .clone()
}

/// The rustls settings of one connection: who it trusts, how it checks, which certificate it
/// shows. `None` for [`TlsMode::Disable`].
pub fn client_config(tls: &TlsConfig) -> Result<Option<Arc<ClientConfig>>> {
    match verifier(tls)? {
        Some(verifier) => Ok(Some(build(tls, verifier)?)),
        None => Ok(None),
    }
}

/// [`client_config`] whose certificate check keeps what it found wrong, for a client library
/// that reports a failed handshake only in words (`tiberius`). `None` for
/// [`TlsMode::Disable`].
pub fn client_config_noting(
    tls: &TlsConfig,
) -> Result<Option<(Arc<ClientConfig>, CertificateFailure)>> {
    let Some(inner) = verifier(tls)? else {
        return Ok(None);
    };
    let failure = CertificateFailure::default();
    let noting = Arc::new(Noting {
        inner,
        failure: failure.clone(),
    });
    Ok(Some((build(tls, noting)?, failure)))
}

/// The certificate error of the last handshake of a [`client_config_noting`] connection.
#[derive(Debug, Clone, Default)]
pub struct CertificateFailure(Arc<Mutex<Option<rustls::Error>>>);

impl CertificateFailure {
    /// The error as [`handshake_error`] words it, once.
    pub fn take(&self) -> Option<Error> {
        let mut found = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        found.take().map(|error| handshake_error(&error))
    }

    fn note(&self, error: &rustls::Error) {
        let mut found = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *found = Some(error.clone());
    }
}

fn verifier(tls: &TlsConfig) -> Result<Option<Arc<dyn ServerCertVerifier>>> {
    let mode = tls.mode();
    let verifier: Arc<dyn ServerCertVerifier> = match mode {
        TlsMode::Disable => return Ok(None),
        TlsMode::Prefer | TlsMode::Require => Arc::new(Unchecked(provider())),
        TlsMode::VerifyCa | TlsMode::VerifyFull => {
            let checked = WebPkiServerVerifier::builder_with_provider(roots(tls)?, provider())
                .build()
                .map_err(|err| other(err.to_string()))?;
            if mode == TlsMode::VerifyCa {
                Arc::new(AnyName(checked))
            } else {
                checked
            }
        }
    };
    Ok(Some(verifier))
}

fn build(tls: &TlsConfig, verifier: Arc<dyn ServerCertVerifier>) -> Result<Arc<ClientConfig>> {
    let builder = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|err| other(err.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(verifier);
    let config = match (&tls.client_cert, &tls.client_key) {
        (Some(cert), Some(key)) => builder
            .with_client_auth_cert(read_certs(cert, "client certificate")?, read_key(key)?)
            .map_err(|err| other(format!("cannot use the client certificate: {err}")))?,
        _ => builder.with_no_client_auth(),
    };
    Ok(Arc::new(config))
}

/// The CAs a connection trusts: those of [`TlsConfig::ca_file`] only, as `sslrootcert` of libpq, or
/// else those of the macOS keychain.
pub fn roots(tls: &TlsConfig) -> Result<Arc<RootCertStore>> {
    match &tls.ca_file {
        Some(path) => Ok(Arc::new(ca_file(path)?.1)),
        None => Ok(keychain()?.store.clone()),
    }
}

/// The CAs of [`roots`] as certificates, for a client library that builds its own store.
pub fn root_certs(tls: &TlsConfig) -> Result<Vec<CertificateDer<'static>>> {
    match &tls.ca_file {
        Some(path) => Ok(ca_file(path)?.0),
        None => Ok(keychain()?.certs.clone()),
    }
}

/// The certificates of the file that make a CA, and the store of them.
fn ca_file(path: &Path) -> Result<(Vec<CertificateDer<'static>>, RootCertStore)> {
    let mut store = RootCertStore::empty();
    let certs: Vec<_> = read_certs(path, "CA file")?
        .into_iter()
        .filter(|cert| store.add(cert.clone()).is_ok())
        .collect();
    if certs.is_empty() {
        return Err(other(format!(
            "the CA file {} holds no CA certificate",
            path.display()
        )));
    }
    Ok((certs, store))
}

struct Keychain {
    certs: Vec<CertificateDer<'static>>,
    store: Arc<RootCertStore>,
}

/// Read once per process: asking the keychain takes a moment. A CA added to the keychain later
/// counts after querydo starts again.
fn keychain() -> Result<&'static Keychain> {
    static KEYCHAIN: OnceLock<std::result::Result<Keychain, String>> = OnceLock::new();
    KEYCHAIN
        .get_or_init(|| {
            let found = rustls_native_certs::load_native_certs();
            let mut store = RootCertStore::empty();
            let certs: Vec<_> = found
                .certs
                .into_iter()
                .filter(|cert| store.add(cert.clone()).is_ok())
                .collect();
            if certs.is_empty() {
                return Err(no_system_ca(found.errors.first()));
            }
            Ok(Keychain {
                certs,
                store: Arc::new(store),
            })
        })
        .as_ref()
        .map_err(|message| other(message.clone()))
}

/// On Linux the CAs come from files such as `/etc/ssl/certs`, not a keychain.
fn no_system_ca(error: Option<&rustls_native_certs::Error>) -> String {
    match (error, cfg!(target_os = "linux")) {
        (Some(err), false) => format!("cannot read the CAs of the macOS keychain: {err}"),
        (None, false) => "the macOS keychain has no CA certificate".to_owned(),
        (Some(err), true) => format!("cannot read the system's CA certificates: {err}"),
        (None, true) => "the system has no CA certificate".to_owned(),
    }
}

/// The name the certificate must be for: the database host, also when `host` points at an SSH
/// tunnel.
pub fn server_name(config: &ConnectionConfig) -> Result<ServerName<'static>> {
    let name = config
        .tls
        .server_name
        .as_deref()
        .or(config.host.as_deref())
        .unwrap_or("localhost");
    ServerName::try_from(name.to_owned())
        .map_err(|_| other(format!("TLS needs a host name or address, not `{name}`")))
}

/// What the handshake agreed on.
pub fn info(connection: &ClientConnection, mode: TlsMode) -> TlsInfo {
    info_of(
        connection.protocol_version(),
        connection.negotiated_cipher_suite(),
        mode,
    )
}

/// [`info`] from what a client library reports of the handshake.
pub fn info_of(
    version: Option<ProtocolVersion>,
    suite: Option<SupportedCipherSuite>,
    mode: TlsMode,
) -> TlsInfo {
    let version = match version {
        Some(ProtocolVersion::TLSv1_3) => "TLS 1.3".to_owned(),
        Some(ProtocolVersion::TLSv1_2) => "TLS 1.2".to_owned(),
        Some(other) => format!("{other:?}"),
        None => "TLS".to_owned(),
    };
    let cipher = suite
        .map(|suite| format!("{:?}", suite.suite()))
        .unwrap_or_default();
    TlsInfo {
        version,
        cipher,
        verified: mode.checks_certificate(),
    }
}

/// The server answered that it takes no TLS (PostgreSQL `N`, MySQL without `CLIENT_SSL`).
pub fn no_tls() -> Error {
    Error::Tls {
        problem: TlsProblem::NoTls,
        message: "the server does not accept TLS connections".to_owned(),
    }
}

/// A failed handshake, in the words of rustls, with what the user can do about it.
pub fn handshake_error(error: &rustls::Error) -> Error {
    let problem = match error {
        rustls::Error::InvalidCertificate(CertificateError::UnknownIssuer) => TlsProblem::UnknownCa,
        rustls::Error::InvalidCertificate(
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
        ) => TlsProblem::WrongName,
        rustls::Error::InvalidCertificate(CertificateError::Other(other))
            if matches!(
                other.0.downcast_ref::<webpki::Error>(),
                Some(webpki::Error::UnsupportedCertVersion)
            ) =>
        {
            return Error::Tls {
                problem: TlsProblem::OldCertificate,
                message: "the server's certificate is X.509 version 1, which querydo can't verify"
                    .to_owned(),
            };
        }
        _ => TlsProblem::Other,
    };
    Error::Tls {
        problem,
        message: error.to_string(),
    }
}

/// The rustls error somewhere in `error`'s chain, as [`handshake_error`] words it. rustls
/// errors reach the drivers inside an `io::Error`.
pub fn find_handshake_error(error: &(dyn std::error::Error + 'static)) -> Option<Error> {
    let mut next = Some(error);
    while let Some(error) = next {
        if let Some(found) = error.downcast_ref::<rustls::Error>() {
            return Some(handshake_error(found));
        }
        if let Some(found) = error
            .downcast_ref::<io::Error>()
            .and_then(|io| io.get_ref())
            .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        {
            return Some(handshake_error(found));
        }
        next = error.source();
    }
    None
}

fn other(message: String) -> Error {
    Error::Tls {
        problem: TlsProblem::Other,
        message,
    }
}

fn read(path: &Path, what: &str) -> Result<Vec<u8>> {
    std::fs::read(expand_home(path)).map_err(|err| {
        other(format!(
            "cannot read the {what} {}: {}",
            path.display(),
            io_text(&err)
        ))
    })
}

fn read_certs(path: &Path, what: &str) -> Result<Vec<CertificateDer<'static>>> {
    let data = read(path, what)?;
    let certs = CertificateDer::pem_slice_iter(&data)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|err| other(format!("cannot read the {what} {}: {err}", path.display())))?;
    if certs.is_empty() {
        return Err(other(format!(
            "the {what} {} holds no PEM certificate",
            path.display()
        )));
    }
    Ok(certs)
}

fn read_key(path: &Path) -> Result<PrivateKeyDer<'static>> {
    let data = read(path, "client key")?;
    PrivateKeyDer::from_pem_slice(&data).map_err(|err| {
        other(format!(
            "cannot read the client key {}: {err}; querydo reads unencrypted PEM keys",
            path.display()
        ))
    })
}

/// `No such file or directory (os error 2)` reads as `no such file or directory`.
fn io_text(err: &io::Error) -> String {
    let text = err.to_string();
    let text = match text.rfind(" (os error ") {
        Some(at) => &text[..at],
        None => &text,
    };
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// [`TlsMode::Prefer`], [`TlsMode::Require`]: any certificate, but the handshake must still be
/// signed by its key. rustls reads the key with webpki, which takes only X.509 version 3; the
/// key of an older certificate is read here (see [`old_certificate_key`]).
#[derive(Debug)]
struct Unchecked(Arc<CryptoProvider>);

impl ServerCertVerifier for Unchecked {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        match old_certificate_key(cert) {
            Some(key) => tls12_signed_by(&key, message, dss, algorithms),
            None => verify_tls12_signature(message, cert, dss, algorithms),
        }
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        match old_certificate_key(cert) {
            Some(key) => verify_tls13_signature_with_raw_key(
                message,
                &SubjectPublicKeyInfoDer::from(key.der),
                dss,
                algorithms,
            ),
            None => verify_tls13_signature(message, cert, dss, algorithms),
        }
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// The public key of a certificate older than X.509 version 3. SQL Server makes such a
/// certificate for itself when none is set up (`SSL_Self_Signed_Fallback`, version 1).
#[derive(Debug, PartialEq)]
struct OldCertificateKey<'a> {
    /// The whole `SubjectPublicKeyInfo`.
    der: &'a [u8],
    /// The contents of its `AlgorithmIdentifier`, as webpki compares them.
    algorithm: &'a [u8],
    /// The bits of `subjectPublicKey`.
    bits: &'a [u8],
}

/// `None` for a version 3 certificate, and for one that is not DER as expected: rustls reads
/// those and says what is wrong.
fn old_certificate_key(cert: &[u8]) -> Option<OldCertificateKey<'_>> {
    const SEQUENCE: u8 = 0x30;
    const INTEGER: u8 = 0x02;
    const BIT_STRING: u8 = 0x03;
    const VERSION: u8 = 0xa0;
    let (certificate, _) = der(cert, SEQUENCE)?;
    let (mut fields, _) = der(certificate, SEQUENCE)?;
    if fields.first() == Some(&VERSION) {
        let (version, rest) = der(fields, VERSION)?;
        let (number, _) = der(version, INTEGER)?;
        // 0 is version 1, 1 is version 2.
        if !matches!(number, [0] | [1]) {
            return None;
        }
        fields = rest;
    }
    // serialNumber, signature, issuer, validity, subject
    for tag in [INTEGER, SEQUENCE, SEQUENCE, SEQUENCE, SEQUENCE] {
        fields = der(fields, tag)?.1;
    }
    let (spki, rest) = der(fields, SEQUENCE)?;
    let (algorithm, key) = der(spki, SEQUENCE)?;
    let (bits, _) = der(key, BIT_STRING)?;
    let (unused, bits) = bits.split_first()?;
    (*unused == 0).then_some(OldCertificateKey {
        der: &fields[..fields.len() - rest.len()],
        algorithm,
        bits,
    })
}

/// The DER element of `tag` at the start of `input`: its contents, and what follows it.
fn der(input: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
    let (found, rest) = input.split_first()?;
    if *found != tag {
        return None;
    }
    let (first, rest) = rest.split_first()?;
    let (len, rest) = match *first {
        short @ 0..=0x7f => (usize::from(short), rest),
        long @ 0x81..=0x84 => {
            let count = usize::from(long & 0x7f);
            if rest.len() < count {
                return None;
            }
            let (bytes, rest) = rest.split_at(count);
            let len = bytes
                .iter()
                .fold(0, |len: usize, byte| len << 8 | usize::from(*byte));
            (len, rest)
        }
        _ => return None,
    };
    (rest.len() >= len).then(|| rest.split_at(len))
}

/// `verify_tls12_signature` of rustls, on a key [`old_certificate_key`] read.
fn tls12_signed_by(
    key: &OldCertificateKey<'_>,
    message: &[u8],
    dss: &DigitallySignedStruct,
    algorithms: &WebPkiSupportedAlgorithms,
) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
    let Some((_, possible)) = algorithms
        .mapping
        .iter()
        .find(|(scheme, _)| *scheme == dss.scheme)
    else {
        return Err(PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme.into());
    };
    let mut tried = Vec::new();
    for algorithm in *possible {
        if algorithm.public_key_alg_id().as_ref() != key.algorithm {
            tried = algorithm.signature_alg_id().as_ref().to_vec();
            continue;
        }
        return algorithm
            .verify_signature(key.bits, message, dss.signature())
            .map(|()| HandshakeSignatureValid::assertion())
            .map_err(|_| CertificateError::BadSignature.into());
    }
    Err(
        CertificateError::UnsupportedSignatureAlgorithmForPublicKeyContext {
            signature_algorithm_id: tried,
            public_key_algorithm_id: key.algorithm.to_vec(),
        }
        .into(),
    )
}

/// Keeps the error of the check it wraps.
#[derive(Debug)]
struct Noting {
    inner: Arc<dyn ServerCertVerifier>,
    failure: CertificateFailure,
}

impl ServerCertVerifier for Noting {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let result = self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        );
        if let Err(error) = &result {
            self.failure.note(error);
        }
        result
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// [`TlsMode::VerifyCa`]: the full check, less the host name. rustls checks the chain before
/// the name, so a name error means the chain passed.
#[derive(Debug)]
struct AnyName(Arc<WebPkiServerVerifier>);

impl ServerCertVerifier for AnyName {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        match self
            .0
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
        {
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) => Ok(ServerCertVerified::assertion()),
            result => result,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

/// The certificates of the test stack.
#[cfg(feature = "testing")]
pub mod testing {
    use std::path::PathBuf;

    /// `QD_TEST_TLS_CERTS`, or `docker/tls/certs` of the repo.
    pub fn certs() -> PathBuf {
        std::env::var_os("QD_TEST_TLS_CERTS")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docker/tls/certs")
            })
    }

    /// One file of [`certs`]: `ca.pem`, `other-ca.pem`, `client.pem`, `client.key`.
    pub fn cert(name: &str) -> PathBuf {
        let path = certs().join(name);
        assert!(
            path.is_file(),
            "{} is missing; make the test certificates with \
             `docker compose -f docker/compose.yml up -d --build --wait`",
            path.display()
        );
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tls(mode: TlsMode) -> TlsConfig {
        TlsConfig {
            mode: Some(mode),
            ..TlsConfig::default()
        }
    }

    #[test]
    fn no_mode_and_disable_build_no_tls() {
        assert!(client_config(&TlsConfig::default()).unwrap().is_none());
        assert!(client_config(&tls(TlsMode::Disable)).unwrap().is_none());
        assert!(client_config(&tls(TlsMode::Require)).unwrap().is_some());
    }

    #[test]
    fn the_keychain_has_cas() {
        assert!(root_certs(&tls(TlsMode::VerifyFull)).unwrap().len() > 10);
        assert!(client_config(&tls(TlsMode::VerifyFull)).unwrap().is_some());
    }

    #[test]
    fn files_that_cannot_be_read_name_the_file() {
        let config = TlsConfig {
            ca_file: Some("/nowhere/ca.pem".into()),
            ..tls(TlsMode::VerifyFull)
        };
        assert_eq!(
            client_config(&config).unwrap_err().to_string(),
            "TLS: cannot read the CA file /nowhere/ca.pem: no such file or directory"
        );
        let dir = std::env::temp_dir().join(format!("qd-driver-tls-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let empty = dir.join("empty.pem");
        std::fs::write(&empty, "not a certificate\n").unwrap();
        let config = TlsConfig {
            ca_file: Some(empty.clone()),
            ..tls(TlsMode::VerifyCa)
        };
        assert_eq!(
            client_config(&config).unwrap_err().to_string(),
            format!(
                "TLS: the CA file {} holds no PEM certificate",
                empty.display()
            )
        );
        let config = TlsConfig {
            client_cert: Some(empty.clone()),
            client_key: Some(empty.clone()),
            ..tls(TlsMode::Require)
        };
        assert!(
            client_config(&config)
                .unwrap_err()
                .to_string()
                .starts_with("TLS: the client certificate")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_name_checked_is_the_database_host() {
        let (mut config, _) = ConnectionConfig::from_url("postgres://127.0.0.1:41234/x").unwrap();
        assert_eq!(
            server_name(&config).unwrap(),
            ServerName::try_from("127.0.0.1").unwrap()
        );
        config.tls.server_name = Some("db.internal".into());
        assert_eq!(
            server_name(&config).unwrap(),
            ServerName::try_from("db.internal").unwrap()
        );
        config.tls.server_name = Some("/var/run/postgresql".into());
        assert_eq!(
            server_name(&config).unwrap_err().to_string(),
            "TLS: TLS needs a host name or address, not `/var/run/postgresql`"
        );
    }

    #[test]
    fn der_reads_short_and_long_lengths_and_stops_at_cut_input() {
        assert_eq!(
            der(&[0x02, 0x01, 0x07, 0xff], 0x02),
            Some((&[0x07][..], &[0xff][..]))
        );
        let long = [&[0x04, 0x82, 0x01, 0x00][..], &[0xab; 256]].concat();
        assert_eq!(der(&long, 0x04), Some((&long[4..], &[][..])));
        assert_eq!(der(&[0x02, 0x01, 0x07], 0x30), None);
        assert_eq!(der(&[0x02, 0x02, 0x07], 0x02), None);
        assert_eq!(der(&[0x04, 0x82, 0x01], 0x04), None);
        assert_eq!(der(&[0x04, 0x80], 0x04), None);
        assert_eq!(der(&[0x04, 0x85, 1, 0, 0, 0, 0], 0x04), None);
        assert_eq!(der(&[], 0x04), None);
    }

    #[test]
    fn only_certificates_before_version_3_are_read_here() {
        let tbs = |version: &[u8]| {
            let mut fields = version.to_vec();
            fields.extend_from_slice(&[0x02, 0x01, 0x01]);
            for _ in 0..4 {
                fields.extend_from_slice(&[0x30, 0x00]);
            }
            fields.extend_from_slice(&[
                0x30, 0x0a, 0x30, 0x03, 0x06, 0x01, 0x2a, 0x03, 0x03, 0x00, 0x0b, 0x0c,
            ]);
            let mut tbs = vec![0x30, fields.len() as u8];
            tbs.extend(fields);
            let mut cert = vec![0x30, tbs.len() as u8];
            cert.extend(tbs);
            cert
        };
        let version_1 = tbs(&[]);
        assert_eq!(
            old_certificate_key(&version_1),
            Some(OldCertificateKey {
                der: &[
                    0x30, 0x0a, 0x30, 0x03, 0x06, 0x01, 0x2a, 0x03, 0x03, 0x00, 0x0b, 0x0c
                ],
                algorithm: &[0x06, 0x01, 0x2a],
                bits: &[0x0b, 0x0c],
            })
        );
        assert!(old_certificate_key(&tbs(&[0xa0, 0x03, 0x02, 0x01, 0x00])).is_some());
        assert!(old_certificate_key(&tbs(&[0xa0, 0x03, 0x02, 0x01, 0x01])).is_some());
        assert_eq!(
            old_certificate_key(&tbs(&[0xa0, 0x03, 0x02, 0x01, 0x02])),
            None
        );
        assert_eq!(old_certificate_key(&version_1[..version_1.len() - 1]), None);
        assert_eq!(old_certificate_key(b"not a certificate"), None);
    }

    #[test]
    fn handshake_errors_tell_what_to_do() {
        let unknown = rustls::Error::InvalidCertificate(CertificateError::UnknownIssuer);
        assert_eq!(
            handshake_error(&unknown),
            Error::Tls {
                problem: TlsProblem::UnknownCa,
                message: "invalid peer certificate: UnknownIssuer".into(),
            }
        );
        let wrapped = io::Error::new(io::ErrorKind::InvalidData, unknown);
        assert_eq!(
            find_handshake_error(&wrapped),
            Some(handshake_error(&rustls::Error::InvalidCertificate(
                CertificateError::UnknownIssuer
            )))
        );
        let name = rustls::Error::InvalidCertificate(CertificateError::NotValidForName);
        assert!(matches!(
            handshake_error(&name),
            Error::Tls {
                problem: TlsProblem::WrongName,
                ..
            }
        ));
        assert!(find_handshake_error(&io::Error::other("reset")).is_none());
        assert_eq!(
            no_tls().to_string(),
            "TLS: the server does not accept TLS connections"
        );
    }
}
