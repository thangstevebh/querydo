//! The MongoDB servers of `docker/compose.yml`, and a client of these tests' own that may write:
//! the driver under test has no way to.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bson::spec::BinarySubtype;
use bson::{Binary, Bson, Document, RawDocument, RawDocumentBuf, Utf8Lossy, doc};
use data_encoding::BASE64;
use qd_core::{ConnectionConfig, TlsConfig, TlsMode};
use qd_driver::{Direct, DocumentDriver, DocumentSession};
use qd_driver_mongodb::MongoDbDriver;
use ring::{digest, hmac, pbkdf2};
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

/// Every user's password on the test servers.
pub const PASSWORD: &str = "qd_test";
/// Where these tests write.
pub const DATABASE: &str = "qd_test";

/// A server by its address, as `QD_TEST_MONGODB_URL` gives it for the first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Server {
    /// 9.0, a replica set of one, over TLS only.
    Main,
    /// One of the matrix profile, or any other at this port of this computer: on its own, no TLS.
    At(u16),
}

pub fn cert(name: &str) -> PathBuf {
    std::env::var_os("QD_TEST_TLS_CERTS")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docker/tls/certs"))
        .join(name)
}

impl Server {
    pub fn config(self, user: &str) -> ConnectionConfig {
        let url = match self {
            Self::Main => std::env::var("QD_TEST_MONGODB_URL")
                .unwrap_or_else(|_| "mongodb://localhost:57017".into()),
            // Not `localhost`: it is tried at `::1` first, where nobody listens. The system can give
            // the client this very port there, and the connection reaches itself.
            Self::At(port) => format!("mongodb://127.0.0.1:{port}"),
        };
        let mut config = ConnectionConfig::from_url(&url).unwrap().0;
        config.user = Some(user.to_owned());
        if self == Self::Main {
            config.tls = TlsConfig {
                mode: Some(TlsMode::VerifyFull),
                ca_file: Some(cert("ca.pem")),
                ..TlsConfig::default()
            };
        }
        config
    }

    /// As `qd`, who reads and writes every database.
    pub async fn connect(self) -> Box<dyn DocumentSession> {
        connect(&self.config("qd")).await.unwrap_or_else(|error| {
            panic!(
                "{error}; start it with `docker compose -f docker/compose.yml up -d --wait mongodb`"
            )
        })
    }

    pub async fn admin(self, user: &str) -> Admin {
        Admin::open(&self.config(user), user).await
    }
}

pub async fn connect(config: &ConnectionConfig) -> qd_core::Result<Box<dyn DocumentSession>> {
    let password = PASSWORD.into();
    MongoDbDriver::default()
        .connect(config, Some(&password), Arc::new(Direct))
        .await
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

pub struct Admin(Box<dyn Io>);

impl Admin {
    async fn open(config: &ConnectionConfig, user: &str) -> Self {
        let host = config.host.clone().unwrap();
        let tcp = TcpStream::connect((host.as_str(), config.port.unwrap()))
            .await
            .unwrap();
        let mut admin = match qd_driver::tls::client_config(&config.tls).unwrap() {
            None => Self(Box::new(tcp)),
            Some(client) => {
                let name = ServerName::try_from(host).unwrap();
                let connector = tokio_rustls::TlsConnector::from(client);
                Self(Box::new(connector.connect(name, tcp).await.unwrap()))
            }
        };
        admin.log_in(user).await;
        admin
    }

    async fn log_in(&mut self, user: &str) {
        let payload = |text: String| Binary {
            subtype: BinarySubtype::Generic,
            bytes: text.into_bytes(),
        };
        let first = format!("n={user},r=0123456789abcdefghij");
        let started = doc! {
            "saslStart": 1, "mechanism": "SCRAM-SHA-256",
            "options": { "skipEmptyExchange": true }, "payload": payload(format!("n,,{first}")),
        };
        let started = self.run("admin", started).await;
        let server = started.get_binary_generic("payload").unwrap().clone();
        let server = String::from_utf8(server).unwrap();
        let fields: HashMap<_, _> = server
            .split(',')
            .map(|field| field.split_once('=').unwrap())
            .collect();
        let salt = BASE64.decode(fields["s"].as_bytes()).unwrap();
        let mut salted = [0; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            fields["i"].parse().unwrap(),
            &salt,
            PASSWORD.as_bytes(),
            &mut salted,
        );
        let mac = |key: &[u8], text: &[u8]| {
            let key = hmac::Key::new(hmac::HMAC_SHA256, key);
            hmac::sign(&key, text)
        };
        let client = mac(&salted, b"Client Key");
        let last = format!("c=biws,r={}", fields["r"]);
        let signature = mac(
            digest::digest(&digest::SHA256, client.as_ref()).as_ref(),
            format!("{first},{server},{last}").as_bytes(),
        );
        let proof: Vec<u8> = client
            .as_ref()
            .iter()
            .zip(signature.as_ref())
            .map(|(a, b)| a ^ b)
            .collect();
        let proved = doc! {
            "saslContinue": 1, "conversationId": started.get("conversationId").cloned(),
            "payload": payload(format!("{last},p={}", BASE64.encode(&proof))),
        };
        assert!(self.run("admin", proved).await.get_bool("done").unwrap());
    }

    /// The server's answer, also when it refuses.
    pub async fn ask(&mut self, database: &str, mut command: Document) -> Document {
        command.insert("$db", database);
        self.send(&command.to_vec().unwrap()).await
    }

    /// `command` with its `$db`, in the binary form.
    pub async fn send(&mut self, command: &[u8]) -> Document {
        let mut message = Vec::new();
        for number in [21 + command.len() as i32, 1, 0, 2013, 0] {
            message.extend_from_slice(&number.to_le_bytes());
        }
        message.push(0);
        message.extend_from_slice(command);
        self.0.write_all(&message).await.unwrap();
        self.0.flush().await.unwrap();
        let mut header = [0; 21];
        self.0.read_exact(&mut header).await.unwrap();
        let length = i32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
        let mut body = vec![0; length - 21];
        self.0.read_exact(&mut body).await.unwrap();
        // A list of the commands under way has what other tests send too, broken text among it.
        let body = RawDocument::from_bytes(&body).unwrap();
        Utf8Lossy::<Document>::try_from(body).unwrap().0
    }

    pub async fn run(&mut self, database: &str, command: Document) -> Document {
        let answer = self.ask(database, command.clone()).await;
        let ok = matches!(answer.get("ok"), Some(Bson::Double(ok)) if *ok == 1.0);
        assert!(ok, "{command}: {answer}");
        answer
    }

    /// Makes the collection again with these documents.
    pub async fn fill(&mut self, name: &str, documents: Vec<Document>) {
        self.drop(name).await;
        for batch in documents.chunks(5_000) {
            let insert = doc! { "insert": name, "documents": batch.to_vec() };
            let answer = self.run(DATABASE, insert).await;
            assert!(!answer.contains_key("writeErrors"), "{answer}");
        }
    }

    /// No error when there is none.
    pub async fn drop(&mut self, name: &str) {
        self.ask(DATABASE, doc! { "drop": name }).await;
    }

    pub async fn index(&mut self, name: &str, index: Document) {
        let create = doc! { "createIndexes": name, "indexes": [index] };
        self.run(DATABASE, create).await;
    }

    /// The commands under way and the cursors waiting whose text holds `words`.
    pub async fn running(&mut self, words: &str) -> Vec<Document> {
        let look = doc! {
            "aggregate": 1, "cursor": {},
            "pipeline": [{ "$currentOp": { "allUsers": true, "idleCursors": true } }],
        };
        let answer = self.run("admin", look).await;
        let cursor = answer.get_document("cursor").unwrap();
        let found = cursor.get_array("firstBatch").unwrap();
        found
            .iter()
            .filter(|op| op.to_string().contains(words))
            .map(|op| op.as_document().unwrap().clone())
            .collect()
    }
}

/// `document` with the text `XX` in it made a byte that no UTF-8 text has.
pub fn broken(document: &Document) -> RawDocumentBuf {
    let mut bytes = document.to_vec().unwrap();
    let at = bytes.windows(2).position(|two| two == b"XX").unwrap();
    bytes[at] = 0xff;
    RawDocumentBuf::from_bytes(bytes).unwrap()
}
