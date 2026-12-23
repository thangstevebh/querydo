//! A server whose certificate is X.509 version 1, as SQL Server makes for itself when no
//! certificate is set up (`SSL_Self_Signed_Fallback`): the modes that do not check the
//! certificate connect, the modes that check it do not, and the handshake must still be signed
//! by the key in the certificate.

use std::sync::Arc;

use qd_core::{Error, TlsConfig, TlsMode, TlsProblem};
use qd_driver::tls::{client_config, handshake_error, provider};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::{
    CertificateError, ClientConfig, ClientConnection, ProtocolVersion, ServerConfig,
    ServerConnection, SupportedProtocolVersion,
};

const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;
const INTEGER: u8 = 0x02;
const BIT_STRING: u8 = 0x03;
const UTF8_STRING: u8 = 0x0c;
const UTC_TIME: u8 = 0x17;
const VERSION: u8 = 0xa0;
const ECDSA_WITH_SHA256: &[u8] = &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const EC_P256_KEY: &[u8] = &[
    0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d,
    0x03, 0x01, 0x07,
];
const COMMON_NAME: &[u8] = &[0x06, 0x03, 0x55, 0x04, 0x03];

fn der(tag: u8, contents: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let len = contents.len();
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes = len.to_be_bytes();
        let skip = bytes.iter().take_while(|byte| **byte == 0).count();
        out.push(0x80 | (bytes.len() - skip) as u8);
        out.extend_from_slice(&bytes[skip..]);
    }
    out.extend_from_slice(contents);
    out
}

fn name(common_name: &str) -> Vec<u8> {
    let attribute = der(
        SEQUENCE,
        &[COMMON_NAME, &der(UTF8_STRING, common_name.as_bytes())].concat(),
    );
    der(SEQUENCE, &der(SET, &attribute))
}

struct Key {
    pair: EcdsaKeyPair,
    pkcs8: Vec<u8>,
}

fn key() -> Key {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
    let pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    Key {
        pair,
        pkcs8: pkcs8.as_ref().to_vec(),
    }
}

/// A self-signed certificate for `localhost`. `version` is the number in the `[0]` field, which
/// is 2 for X.509 version 3; `None` leaves the field out, as version 1 certificates do.
fn certificate(key: &Key, version: Option<u8>) -> CertificateDer<'static> {
    let algorithm = der(SEQUENCE, ECDSA_WITH_SHA256);
    let public_key = [&[0][..], key.pair.public_key().as_ref()].concat();
    let spki = der(
        SEQUENCE,
        &[der(SEQUENCE, EC_P256_KEY), der(BIT_STRING, &public_key)].concat(),
    );
    let validity = der(
        SEQUENCE,
        &[
            der(UTC_TIME, b"250101000000Z"),
            der(UTC_TIME, b"491231235959Z"),
        ]
        .concat(),
    );
    let version = version
        .map(|number| der(VERSION, &der(INTEGER, &[number])))
        .unwrap_or_default();
    let tbs = der(
        SEQUENCE,
        &[
            version,
            der(INTEGER, &[1]),
            algorithm.clone(),
            name("localhost"),
            validity,
            name("localhost"),
            spki,
        ]
        .concat(),
    );
    let signature = key.pair.sign(&SystemRandom::new(), &tbs).unwrap();
    let signature = [&[0][..], signature.as_ref()].concat();
    CertificateDer::from(der(
        SEQUENCE,
        &[tbs, algorithm, der(BIT_STRING, &signature)].concat(),
    ))
}

/// Shows `certificate` and signs with `signer`, which need not be its key.
#[derive(Debug)]
struct Shows(Arc<CertifiedKey>);

impl ResolvesServerCert for Shows {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

fn server(
    certificate: CertificateDer<'static>,
    signer: &Key,
    version: &'static SupportedProtocolVersion,
) -> Arc<ServerConfig> {
    let provider = provider();
    let signing = provider
        .key_provider
        .load_private_key(PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            signer.pkcs8.clone(),
        )))
        .unwrap();
    let shows = Shows(Arc::new(CertifiedKey::new(vec![certificate], signing)));
    Arc::new(
        ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[version])
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(shows)),
    )
}

fn client(mode: TlsMode) -> Arc<ClientConfig> {
    client_config(&TlsConfig {
        mode: Some(mode),
        ..TlsConfig::default()
    })
    .unwrap()
    .unwrap()
}

/// The protocol both ends agreed on, or the client's error.
fn handshake(
    client: Arc<ClientConfig>,
    server: Arc<ServerConfig>,
) -> Result<ProtocolVersion, rustls::Error> {
    let name = ServerName::try_from("localhost").unwrap();
    let mut client = ClientConnection::new(client, name)?;
    let mut server = ServerConnection::new(server).unwrap();
    for _ in 0..10 {
        let mut bytes = Vec::new();
        while client.wants_write() {
            client.write_tls(&mut bytes).unwrap();
        }
        server.read_tls(&mut bytes.as_slice()).unwrap();
        let served = server.process_new_packets();
        let mut bytes = Vec::new();
        while server.wants_write() {
            server.write_tls(&mut bytes).unwrap();
        }
        client.read_tls(&mut bytes.as_slice()).unwrap();
        client.process_new_packets()?;
        served.unwrap();
        if !client.is_handshaking() && !server.is_handshaking() {
            return Ok(client.protocol_version().unwrap());
        }
    }
    panic!("the handshake did not end");
}

#[test]
fn require_takes_a_version_1_certificate_over_tls_1_2_and_1_3() {
    let key = key();
    // DER leaves the version 1 number out; some certificates write it anyway.
    for number in [None, Some(0)] {
        let certificate = certificate(&key, number);
        for (version, expected) in [
            (&rustls::version::TLS12, ProtocolVersion::TLSv1_2),
            (&rustls::version::TLS13, ProtocolVersion::TLSv1_3),
        ] {
            let agreed = handshake(
                client(TlsMode::Require),
                server(certificate.clone(), &key, version),
            );
            assert_eq!(agreed, Ok(expected), "{number:?}");
        }
    }
}

#[test]
fn a_version_1_certificate_must_still_sign_the_handshake() {
    let key = key();
    let other = key_other_than(&key);
    let certificate = certificate(&key, None);
    for version in [&rustls::version::TLS12, &rustls::version::TLS13] {
        let agreed = handshake(
            client(TlsMode::Require),
            server(certificate.clone(), &other, version),
        );
        assert_eq!(
            agreed,
            Err(rustls::Error::InvalidCertificate(
                CertificateError::BadSignature
            )),
            "{version:?}"
        );
    }
}

#[test]
fn the_modes_that_check_refuse_a_version_1_certificate() {
    let key = key();
    let certificate = certificate(&key, None);
    for mode in [TlsMode::VerifyCa, TlsMode::VerifyFull] {
        let agreed = handshake(
            client(mode),
            server(certificate.clone(), &key, &rustls::version::TLS13),
        );
        let error = agreed.expect_err("a version 1 certificate is refused");
        assert!(
            matches!(error, rustls::Error::InvalidCertificate(_)),
            "{mode:?}: {error:?}"
        );
        // Said in words, not as `Other(OtherError(UnsupportedCertVersion))`.
        let Error::Tls { problem, message } = handshake_error(&error) else {
            panic!("{mode:?}: not a TLS error");
        };
        assert_eq!(problem, TlsProblem::OldCertificate, "{mode:?}");
        assert_eq!(
            format!("{}", handshake_error(&error)),
            "TLS: the server's certificate is X.509 version 1, which querydo can't verify"
        );
        assert!(!message.contains("UnsupportedCertVersion"), "{message}");
    }
}

/// Only the version is put in words: a version 1 certificate whose key did not sign the
/// handshake, and a version 3 one from an unknown CA, keep their own problems.
#[test]
fn only_the_version_becomes_old_certificate() {
    let key = key();
    let other = key_other_than(&key);
    let forged = handshake(
        client(TlsMode::Require),
        server(certificate(&key, None), &other, &rustls::version::TLS13),
    )
    .expect_err("the handshake is signed by another key");
    assert!(matches!(
        handshake_error(&forged),
        Error::Tls {
            problem: TlsProblem::Other,
            ..
        }
    ));
    let unknown = handshake(
        client(TlsMode::VerifyFull),
        server(certificate(&key, Some(2)), &key, &rustls::version::TLS13),
    )
    .expect_err("no trusted CA signed it");
    assert!(
        matches!(
            handshake_error(&unknown),
            Error::Tls {
                problem: TlsProblem::UnknownCa,
                ..
            }
        ),
        "{unknown:?}"
    );
}

/// The same certificate with the version 3 number goes through rustls, as before.
#[test]
fn require_still_takes_a_version_3_certificate() {
    let key = key();
    let certificate = certificate(&key, Some(2));
    for version in [&rustls::version::TLS12, &rustls::version::TLS13] {
        assert!(
            handshake(
                client(TlsMode::Require),
                server(certificate.clone(), &key, version)
            )
            .is_ok()
        );
    }
}

fn key_other_than(key: &Key) -> Key {
    let other = self::key();
    assert_ne!(
        other.pair.public_key().as_ref(),
        key.pair.public_key().as_ref()
    );
    other
}
