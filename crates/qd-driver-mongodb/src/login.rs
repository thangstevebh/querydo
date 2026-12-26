//! Logging in: SCRAM-SHA-256 or SCRAM-SHA-1 with a password (RFC 5802, RFC 7677), neither of which
//! sends it, or the client certificate the TLS connection has shown. Written after
//! `src/client/auth/scram.rs` of the crate `mongodb` 3.11 (Apache-2.0).

use std::borrow::Cow;
use std::num::NonZeroU32;

use data_encoding::{BASE64, HEXLOWER};
use md5::{Digest, Md5};
use qd_core::{ConnectErrorKind, Error, Result};
use ring::rand::{SecureRandom, SystemRandom};
use ring::{digest, hmac, pbkdf2};
use secrecy::{ExposeSecret, SecretString};

/// A server that asks for fewer rounds makes the password easy to guess from what is sent.
const FEWEST_ROUNDS: u32 = 4_096;
/// A server that asks for more keeps the computer busy: MongoDB's own numbers are 10,000 and 15,000.
const MOST_ROUNDS: u32 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mechanism {
    Sha1,
    Sha256,
}

impl Mechanism {
    pub fn name(self) -> &'static str {
        match self {
            Self::Sha1 => "SCRAM-SHA-1",
            Self::Sha256 => "SCRAM-SHA-256",
        }
    }

    pub fn other(self) -> Self {
        match self {
            Self::Sha1 => Self::Sha256,
            Self::Sha256 => Self::Sha1,
        }
    }

    fn hmac(self) -> hmac::Algorithm {
        match self {
            Self::Sha1 => hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
            Self::Sha256 => hmac::HMAC_SHA256,
        }
    }

    fn mac(self, key: &[u8], text: &[u8]) -> hmac::Tag {
        hmac::sign(&hmac::Key::new(self.hmac(), key), text)
    }

    fn hash(self, bytes: &[u8]) -> digest::Digest {
        let algorithm = match self {
            Self::Sha1 => &digest::SHA1_FOR_LEGACY_USE_ONLY,
            Self::Sha256 => &digest::SHA256,
        };
        digest::digest(algorithm, bytes)
    }

    /// The password as it was salted when the user was made.
    fn salted(
        self,
        user: &str,
        password: &str,
        salt: &[u8],
        rounds: NonZeroU32,
    ) -> Result<Vec<u8>> {
        let (algorithm, length, text) = match self {
            Self::Sha1 => {
                let hashed = Md5::digest(format!("{user}:mongo:{password}"));
                let text = Cow::Owned(HEXLOWER.encode(&hashed));
                (pbkdf2::PBKDF2_HMAC_SHA1, 20, text)
            }
            Self::Sha256 => {
                let text = stringprep::saslprep(password).map_err(|_| {
                    auth("the password holds characters that MongoDB does not take in one")
                })?;
                (pbkdf2::PBKDF2_HMAC_SHA256, 32, text)
            }
        };
        let mut salted = vec![0; length];
        pbkdf2::derive(algorithm, rounds, salt, text.as_bytes(), &mut salted);
        Ok(salted)
    }
}

/// The first message, and what the proof needs of it.
pub(crate) struct Scram {
    mechanism: Mechanism,
    nonce: String,
    first: String,
}

impl Scram {
    pub fn new(mechanism: Mechanism, user: &str) -> Result<Self> {
        let mut random = [0; 24];
        SystemRandom::new()
            .fill(&mut random)
            .map_err(|_| auth("this computer gave no random bytes"))?;
        Ok(Self::with_nonce(mechanism, user, BASE64.encode(&random)))
    }

    fn with_nonce(mechanism: Mechanism, user: &str, nonce: String) -> Self {
        let user = user.replace('=', "=3D").replace(',', "=2C");
        let first = format!("n={user},r={nonce}");
        Self {
            mechanism,
            nonce,
            first,
        }
    }

    pub fn first(&self) -> Vec<u8> {
        format!("n,,{}", self.first).into_bytes()
    }

    /// The answer to the server's first message, and what its last one must hold.
    pub fn proof(&self, server: &[u8], user: &str, password: &SecretString) -> Result<Proof> {
        let server = std::str::from_utf8(server).map_err(|_| strange())?;
        let mut fields = server.split(',');
        let mut field = |key: &str| {
            fields
                .next()
                .and_then(|field| field.strip_prefix(key))
                .ok_or_else(strange)
        };
        let nonce = field("r=")?;
        let salt = BASE64
            .decode(field("s=")?.as_bytes())
            .map_err(|_| strange())?;
        let rounds: u32 = field("i=")?.parse().map_err(|_| strange())?;
        if !nonce.starts_with(&self.nonce) || nonce.len() == self.nonce.len() {
            return Err(strange());
        }
        if !(FEWEST_ROUNDS..=MOST_ROUNDS).contains(&rounds) {
            return Err(auth(format!(
                "the server asks for {rounds} rounds of hashing, and querydo takes {FEWEST_ROUNDS} \
                 to {MOST_ROUNDS}"
            )));
        }
        let rounds = NonZeroU32::new(rounds).ok_or_else(strange)?;
        let mechanism = self.mechanism;
        let salted = mechanism.salted(user, password.expose_secret(), &salt, rounds)?;
        let client_key = mechanism.mac(&salted, b"Client Key");
        let stored_key = mechanism.hash(client_key.as_ref());
        // `biws` is `n,,` in base64: no channel binding, as the first message says.
        let last = format!("c=biws,r={nonce}");
        let signed = format!("{},{server},{last}", self.first);
        let signature = mechanism.mac(stored_key.as_ref(), signed.as_bytes());
        let proof: Vec<u8> = client_key
            .as_ref()
            .iter()
            .zip(signature.as_ref())
            .map(|(key, signature)| key ^ signature)
            .collect();
        let server_key = mechanism.mac(&salted, b"Server Key");
        Ok(Proof {
            message: format!("{last},p={}", BASE64.encode(&proof)).into_bytes(),
            server_key: hmac::Key::new(mechanism.hmac(), server_key.as_ref()),
            signed,
        })
    }
}

pub(crate) struct Proof {
    pub message: Vec<u8>,
    server_key: hmac::Key,
    signed: String,
}

impl Proof {
    /// Whether the server knows the password too: one that only pretends to does not pass.
    pub fn check(&self, server: &[u8]) -> Result<()> {
        let signature = std::str::from_utf8(server)
            .ok()
            .and_then(|text| text.split(',').next()?.strip_prefix("v="))
            .and_then(|text| BASE64.decode(text.as_bytes()).ok())
            .ok_or_else(strange)?;
        hmac::verify(&self.server_key, self.signed.as_bytes(), &signature)
            .map_err(|_| auth("the server did not prove that it knows this user's password"))
    }
}

fn strange() -> Error {
    auth("the server's answer to the login is not one of SCRAM")
}

pub(crate) fn auth(message: impl Into<String>) -> Error {
    Error::Connect {
        kind: ConnectErrorKind::Auth,
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret(text: &str) -> SecretString {
        SecretString::from(text)
    }

    /// The examples of RFC 7677 and, with MongoDB's own hash of the password, of the SCRAM-SHA-1
    /// part of the drivers' specification.
    #[test]
    fn the_published_examples() {
        let sha256 = Scram::with_nonce(Mechanism::Sha256, "user", "rOprNGfwEbeRWgbNEkqO".into());
        assert_eq!(sha256.first(), b"n,,n=user,r=rOprNGfwEbeRWgbNEkqO");
        let server = b"r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,\
            s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
        let proof = sha256.proof(server, "user", &secret("pencil")).unwrap();
        assert_eq!(
            String::from_utf8(proof.message.clone()).unwrap(),
            "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,\
             p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ="
        );
        proof
            .check(b"v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=")
            .unwrap();
        assert!(
            proof
                .check(b"v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G5=")
                .is_err()
        );
        assert!(proof.check(b"e=other-error").is_err());

        let sha1 = Scram::with_nonce(Mechanism::Sha1, "user", "fyko+d2lbbFgONRv9qkxdawL".into());
        let server = b"r=fyko+d2lbbFgONRv9qkxdawLHo+Vgk7qvUOKUwuWLIWg4l/9SraGMHEE,\
            s=rQ9ZY3MntBeuP3E1TDVC4w==,i=10000";
        let proof = sha1.proof(server, "user", &secret("pencil")).unwrap();
        assert_eq!(
            String::from_utf8(proof.message.clone()).unwrap(),
            "c=biws,r=fyko+d2lbbFgONRv9qkxdawLHo+Vgk7qvUOKUwuWLIWg4l/9SraGMHEE,\
             p=MC2T8BvbmWRckDw8oWl5IVghwCY="
        );
        proof.check(b"v=UMWeI25JD1yNYZRMpZ4VHvhZ9e0=").unwrap();
    }

    #[test]
    fn a_server_that_plays_wrong_is_refused() {
        let scram = Scram::with_nonce(Mechanism::Sha256, "user", "abc".into());
        let refused = |server: &str| {
            scram
                .proof(server.as_bytes(), "user", &secret("pencil"))
                .err()
                .unwrap_or_else(|| panic!("{server} is taken"))
                .to_string()
        };
        for server in [
            "",
            "r=abcd",
            "r=xyzabc,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096",
            "r=abc,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096",
            "r=abcd,s=***,i=4096",
            "r=abcd,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=many",
            "s=W22ZaJ0SNY7soEsUEjb6gQ==,r=abcd,i=4096",
        ] {
            assert!(refused(server).ends_with("is not one of SCRAM"), "{server}");
        }
        for rounds in ["0", "1000", "4000000000"] {
            let server = format!("r=abcd,s=W22ZaJ0SNY7soEsUEjb6gQ==,i={rounds}");
            assert!(refused(&server).contains("rounds of hashing"), "{rounds}");
        }
    }

    #[test]
    fn names_with_a_comma_or_an_equals_sign_are_escaped() {
        let scram = Scram::with_nonce(Mechanism::Sha256, "a=b,c", "x".into());
        assert_eq!(scram.first(), b"n,,n=a=3Db=2Cc,r=x");
    }

    #[test]
    fn each_login_has_its_own_random_part() {
        let nonce = || Scram::new(Mechanism::Sha256, "a").unwrap().nonce;
        let (one, two) = (nonce(), nonce());
        assert_ne!(one, two);
        assert!(!one.contains(','));
    }

    #[test]
    fn a_password_is_prepared_as_rfc_4013_says() {
        let rounds = NonZeroU32::new(4096).unwrap();
        let salted = |text: &str| Mechanism::Sha256.salted("u", text, b"salt", rounds);
        // A soft hyphen counts for nothing, and a Roman numeral nine is the letters I and X.
        assert_eq!(salted("I\u{ad}X").unwrap(), salted("\u{2168}").unwrap());
        assert_ne!(salted("ix").unwrap(), salted("IX").unwrap());
        assert!(salted("a\u{7}b").is_err());
        assert!(
            Mechanism::Sha1
                .salted("u", "a\u{7}b", b"salt", rounds)
                .is_ok()
        );
    }
}
