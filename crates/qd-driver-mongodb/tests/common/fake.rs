//! A server that speaks enough of MongoDB to answer the driver, and writes down every command.

use std::collections::{BTreeSet, HashMap};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bson::oid::ObjectId;
use bson::spec::BinarySubtype;
use bson::{Binary, Bson, DateTime, Document, RawDocument, doc};
use data_encoding::BASE64;
use ring::{digest, hmac, pbkdf2};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// What the clock of the server says, in milliseconds.
pub const NOW: i64 = 1_800_000_000_000;

pub enum Reply {
    Document(Document),
    /// Bytes in place of an answer, then the end.
    Raw(Vec<u8>),
    /// An answer, then the end.
    Last(Document),
    Close,
    /// Nothing, until the client closes the connection.
    Hang,
}

impl From<Document> for Reply {
    fn from(document: Document) -> Self {
        Self::Document(document)
    }
}

pub fn refused(code: i32, name: &str, message: &str) -> Reply {
    doc! { "ok": 0.0, "errmsg": message, "code": code, "codeName": name }.into()
}

#[derive(Clone, Debug)]
pub struct Seen {
    /// Counted from 0, in the order the connections came.
    pub connection: usize,
    pub command: Document,
}

impl Seen {
    pub fn name(&self) -> &str {
        self.command.keys().next().unwrap()
    }
}

pub struct Fake {
    pub port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
    /// Connections the client closed while a command hung.
    pub closed: Arc<AtomicUsize>,
}

impl Fake {
    pub fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    /// The names of the commands after the login, and what they were asked about.
    pub fn commands(&self) -> Vec<String> {
        let seen = self.seen();
        seen.iter()
            .filter(|seen| !matches!(seen.name(), "hello" | "saslStart" | "saslContinue"))
            .filter(|seen| !is_version_question(&seen.command))
            .map(|seen| seen.name().to_owned())
            .collect()
    }

    pub fn last(&self) -> Document {
        self.seen().pop().unwrap().command
    }

    pub fn url(&self) -> String {
        format!("mongodb://127.0.0.1:{}", self.port)
    }
}

fn is_version_question(command: &Document) -> bool {
    command
        .get_document("explain")
        .is_ok_and(|explained| explained.get_i32("aggregate").ok() == Some(1))
}

pub async fn fake<F>(answer: F) -> Fake
where
    F: FnMut(&Seen) -> Reply + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let closed = Arc::new(AtomicUsize::new(0));
    let answer = Arc::new(Mutex::new(answer));
    let fake = Fake {
        port,
        seen: seen.clone(),
        closed: closed.clone(),
    };
    tokio::spawn(async move {
        let mut connection = 0;
        while let Ok((stream, _)) = listener.accept().await {
            let (seen, closed, answer) = (seen.clone(), closed.clone(), answer.clone());
            tokio::spawn(async move { serve(stream, connection, &seen, &closed, &*answer).await });
            connection += 1;
        }
    });
    fake
}

async fn serve<F: FnMut(&Seen) -> Reply>(
    mut stream: TcpStream,
    connection: usize,
    seen: &Mutex<Vec<Seen>>,
    closed: &AtomicUsize,
    answer: &Mutex<F>,
) {
    loop {
        let mut header = [0; 21];
        if stream.read_exact(&mut header).await.is_err() {
            return;
        }
        let number = |at: usize| i32::from_le_bytes(header[at..at + 4].try_into().unwrap());
        assert_eq!(
            (number(12), number(16), header[20]),
            (2013, 0, 0),
            "OP_MSG, no flags"
        );
        let mut body = vec![0; number(0) as usize - 21];
        stream.read_exact(&mut body).await.unwrap();
        let command = Document::try_from(RawDocument::from_bytes(&body).unwrap()).unwrap();
        let this = Seen {
            connection,
            command,
        };
        seen.lock().unwrap().push(this.clone());
        let reply = answer.lock().unwrap()(&this);
        match reply {
            Reply::Document(document) => {
                let _ = stream.write_all(&message(number(4), &document)).await;
            }
            Reply::Last(document) => {
                let _ = stream.write_all(&message(number(4), &document)).await;
                return;
            }
            Reply::Raw(bytes) => {
                let _ = stream.write_all(&bytes).await;
                let _ = stream.shutdown().await;
                return;
            }
            Reply::Close => return,
            Reply::Hang => {
                let _ = stream.read_to_end(&mut Vec::new()).await;
                closed.fetch_add(1, Ordering::SeqCst);
                return;
            }
        }
    }
}

pub fn message(answers: i32, document: &Document) -> Vec<u8> {
    let body = document.to_vec().unwrap();
    let mut message = Vec::new();
    for number in [21 + body.len() as i32, 9, answers, 2013, 0] {
        message.extend_from_slice(&number.to_le_bytes());
    }
    message.push(0);
    message.extend_from_slice(&body);
    message
}

/// A database `shop` with one collection, `orders`, of documents `{_id: 1, n: 1}` and on.
pub struct Shop {
    pub count: i64,
    /// `maxWireVersion`.
    pub wire: i32,
    /// More of the answer to `hello`, over what is there.
    pub hello: Document,
    pub login: Option<Login>,
    /// The next document of each cursor open, and the last.
    cursors: HashMap<i64, (i64, i64)>,
    next: i64,
}

impl Shop {
    pub fn new(count: i64) -> Self {
        Self {
            count,
            wire: 29,
            hello: doc! {},
            login: None,
            cursors: HashMap::new(),
            next: 100,
        }
    }

    /// Says which process it is, and gives each connection its number.
    pub fn of_process(mut self, process: u8) -> Self {
        let id = ObjectId::from_bytes([process; 12]);
        self.hello.insert(
            "topologyVersion",
            doc! { "processId": id, "counter": 0_i64 },
        );
        self
    }

    pub fn open_cursors(&self) -> usize {
        self.cursors.len()
    }

    pub fn answer(&mut self, seen: &Seen) -> Reply {
        let command = &seen.command;
        let number = |key: &str| match command.get(key) {
            Some(Bson::Int32(number)) => Some(i64::from(*number)),
            Some(Bson::Int64(number)) => Some(*number),
            _ => None,
        };
        if let Some(login) = &mut self.login {
            if let Some(reply) = login.answer(seen) {
                return reply;
            }
            if seen.name() != "hello" && !login.done.contains(&seen.connection) {
                return refused(13, "Unauthorized", "Command requires authentication");
            }
        }
        match seen.name() {
            "hello" => {
                let mut hello = doc! {
                    "localTime": DateTime::from_millis(NOW),
                    "isWritablePrimary": true, "minWireVersion": 0, "maxWireVersion": self.wire,
                    "ok": 1.0,
                };
                if let Some(login) = &self.login
                    && command.contains_key("saslSupportedMechs")
                {
                    hello.insert("saslSupportedMechs", login.mechanisms.clone());
                }
                hello.insert("connectionId", number_of(seen.connection));
                hello.extend(self.hello.clone());
                hello.into()
            }
            "explain" => doc! {
                "queryPlanner": { "winningPlan": {
                    "stage": "FETCH", "inputStage": { "stage": "IXSCAN", "indexName": "n_1" },
                } },
                "serverInfo": { "version": "9.0.9" },
                "ok": 1.0,
            }
            .into(),
            "listDatabases" => doc! {
                "databases": [{ "name": "shop" }, { "name": "Zoo" }, { "name": "admin" }],
                "ok": 1.0,
            }
            .into(),
            "listCollections" => list(
                "shop.$cmd.listCollections",
                vec![doc! { "name": "orders", "type": "collection", "options": {} }],
            ),
            "listIndexes" => list(
                "shop.orders",
                vec![
                    doc! { "v": 2, "key": { "_id": 1 }, "name": "_id_" },
                    doc! { "v": 2, "key": { "n": 1 }, "name": "n_1", "unique": true },
                ],
            ),
            "find" => {
                let last = number("limit").map_or(self.count, |limit| limit.min(self.count));
                let batch = number("batchSize").unwrap_or(101);
                self.batch(None, 1, last, batch, "firstBatch")
            }
            "aggregate" if is_index_look(command) => list("admin.$cmd.aggregate", Vec::new()),
            "aggregate" if is_look(command) => {
                list("admin.$cmd.aggregate", vec![doc! { "opid": 4_321 }])
            }
            "killOp" => doc! { "info": "attempting to kill op", "ok": 1.0 }.into(),
            "aggregate" => {
                let counts = command
                    .get_array("pipeline")
                    .unwrap()
                    .last()
                    .is_some_and(|stage| {
                        stage
                            .as_document()
                            .is_some_and(|stage| stage.contains_key("$count"))
                    });
                if counts {
                    return match self.count {
                        0 => list("shop.orders", Vec::new()),
                        count => list("shop.orders", vec![doc! { "n": count }]),
                    };
                }
                let cursor = command.get_document("cursor").unwrap();
                let batch = cursor.get_i64("batchSize").unwrap();
                self.batch(None, 1, self.count, batch, "firstBatch")
            }
            "getMore" => {
                let id = number("getMore").unwrap();
                match self.cursors.remove(&id) {
                    Some((next, last)) => {
                        let batch = number("batchSize").unwrap();
                        self.batch(Some(id), next, last, batch, "nextBatch")
                    }
                    None => refused(43, "CursorNotFound", &format!("cursor id {id} not found")),
                }
            }
            "killCursors" => {
                for id in command.get_array("cursors").unwrap() {
                    self.cursors.remove(&id.as_i64().unwrap());
                }
                doc! { "ok": 1.0 }.into()
            }
            "count" => doc! { "n": self.count as i32, "ok": 1.0 }.into(),
            "authenticate" => doc! { "ok": 1.0 }.into(),
            other => refused(
                59,
                "CommandNotFound",
                &format!("no such command: '{other}'"),
            ),
        }
    }

    fn batch(&mut self, id: Option<i64>, next: i64, last: i64, size: i64, key: &str) -> Reply {
        let end = last.min(next + size - 1);
        let batch: Vec<_> = (next..=end)
            .map(|n| Bson::Document(doc! { "_id": n, "n": n }))
            .collect();
        let mut cursor = 0;
        if end < last {
            cursor = id.unwrap_or_else(|| {
                self.next += 1;
                self.next
            });
            self.cursors.insert(cursor, (end + 1, last));
        }
        doc! { "cursor": { key: batch, "id": cursor, "ns": "shop.orders" }, "ok": 1.0 }.into()
    }
}

pub fn list(name: &str, documents: Vec<Document>) -> Reply {
    doc! { "cursor": { "firstBatch": documents, "id": 0_i64, "ns": name }, "ok": 1.0 }.into()
}

/// What the server calls the connection that came as this one.
pub fn number_of(connection: usize) -> i32 {
    700 + connection as i32
}

/// The question for what one connection of the user's own is running.
pub fn is_look(command: &Document) -> bool {
    let look = |number: &Bson| {
        doc! {
            "aggregate": 1,
            "pipeline": [
                { "$currentOp": { "allUsers": false } },
                { "$match": { "connectionId": number.clone() } },
                { "$project": { "opid": 1 } },
            ],
            "cursor": {},
            "$db": "admin",
        }
    };
    let number = command.get_array("pipeline").ok().and_then(|stages| {
        let matched = stages.get(1)?.as_document()?.get_document("$match").ok()?;
        matched.get("connectionId")
    });
    number.is_some_and(|number| *command == look(number))
}

/// The question for the indexes of a collection of `shop` that the user is having made.
pub fn is_index_look(command: &Document) -> bool {
    let collection = command.get_array("pipeline").ok().and_then(|stages| {
        let matched = stages.get(1)?.as_document()?.get_document("$match").ok()?;
        matched.get_str("command.createIndexes").ok()
    });
    collection.is_some_and(|collection| *command == index_look(collection))
}

pub fn index_look(collection: &str) -> Document {
    doc! {
        "aggregate": 1,
        "pipeline": [
            { "$currentOp": { "allUsers": false } },
            { "$match": { "ns": format!("shop.{collection}"), "command.createIndexes": collection } },
            { "$project": {
                "command.indexes.name": 1, "msg": 1, "progress": 1, "microsecs_running": 1,
            } },
        ],
        "cursor": {},
        "$db": "admin",
    }
}

/// The server's side of SCRAM-SHA-256.
pub struct Login {
    pub database: &'static str,
    pub user: &'static str,
    pub password: &'static str,
    /// What `hello` says the user may use.
    pub mechanisms: Vec<&'static str>,
    /// Pretends to know the password.
    pub lies: bool,
    /// The nonce and the first messages of each login under way.
    started: HashMap<usize, (String, String)>,
    pub done: BTreeSet<usize>,
}

const SALT: &[u8] = b"0123456789abcdef";

impl Login {
    pub fn new(user: &'static str, password: &'static str) -> Self {
        Self {
            database: "admin",
            user,
            password,
            mechanisms: vec!["SCRAM-SHA-1", "SCRAM-SHA-256"],
            lies: false,
            started: HashMap::new(),
            done: BTreeSet::new(),
        }
    }

    fn answer(&mut self, seen: &Seen) -> Option<Reply> {
        let failed = || refused(18, "AuthenticationFailed", "Authentication failed.");
        let command = &seen.command;
        let payload = || {
            let bytes = command.get_binary_generic("payload").unwrap();
            String::from_utf8(bytes.clone()).unwrap()
        };
        match seen.name() {
            "saslStart" => {
                if command.get_str("mechanism").ok() != Some("SCRAM-SHA-256") {
                    let words = "Unable to use SCRAM-SHA-1 based authentication for user without \
                                 any SCRAM-SHA-1 credentials registered";
                    return Some(refused(334, "MechanismUnavailable", words));
                }
                let first = payload().strip_prefix("n,,").unwrap().to_owned();
                let (user, nonce) = first.split_once(",r=").unwrap();
                if user != format!("n={}", self.user)
                    || command.get_str("$db").ok() != Some(self.database)
                {
                    return Some(failed());
                }
                let nonce = format!("{nonce}SERVER");
                let answer = format!("r={nonce},s={},i=4096", BASE64.encode(SALT));
                let words = format!("{first},{answer}");
                self.started.insert(seen.connection, (nonce, words));
                Some(turn(&answer, false))
            }
            "saslContinue" => {
                let (nonce, words) = self.started.remove(&seen.connection).unwrap();
                let last = payload();
                let (bare, proof) = last.split_once(",p=").unwrap();
                assert_eq!(bare, format!("c=biws,r={nonce}"));
                let rounds = NonZeroU32::new(4096).unwrap();
                let mut salted = [0; 32];
                pbkdf2::derive(
                    pbkdf2::PBKDF2_HMAC_SHA256,
                    rounds,
                    SALT,
                    self.password.as_bytes(),
                    &mut salted,
                );
                let mac = |key: &[u8], text: &[u8]| {
                    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), text)
                };
                let words = format!("{words},{bare}");
                let client_key = mac(&salted, b"Client Key");
                let stored = digest::digest(&digest::SHA256, client_key.as_ref());
                let signature = mac(stored.as_ref(), words.as_bytes());
                let expected: Vec<u8> = client_key
                    .as_ref()
                    .iter()
                    .zip(signature.as_ref())
                    .map(|(a, b)| a ^ b)
                    .collect();
                if self.lies {
                    return Some(turn(&format!("v={}", BASE64.encode(&[0; 32])), true));
                }
                if BASE64.encode(&expected) != proof {
                    return Some(failed());
                }
                self.done.insert(seen.connection);
                let server_key = mac(&salted, b"Server Key");
                let signature = mac(server_key.as_ref(), words.as_bytes());
                Some(turn(
                    &format!("v={}", BASE64.encode(signature.as_ref())),
                    true,
                ))
            }
            _ => None,
        }
    }
}

fn turn(payload: &str, done: bool) -> Reply {
    let payload = Binary {
        subtype: BinarySubtype::Generic,
        bytes: payload.as_bytes().to_vec(),
    };
    doc! { "conversationId": 1, "done": done, "payload": payload, "ok": 1.0 }.into()
}

pub async fn shop(shop: Shop) -> (Fake, Arc<Mutex<Shop>>) {
    let shop = Arc::new(Mutex::new(shop));
    let too = shop.clone();
    let fake = fake(move |seen| too.lock().unwrap().answer(seen)).await;
    (fake, shop)
}

/// Every command the driver may send, with the keys it may have besides `$db` and, for a server
/// that is not the primary, `$readPreference`.
pub const ALLOWED: [(&str, &[&str]); 14] = [
    ("hello", &["client", "saslSupportedMechs"]),
    ("saslStart", &["mechanism", "payload", "options"]),
    ("saslContinue", &["conversationId", "payload"]),
    ("authenticate", &["mechanism", "user"]),
    ("listDatabases", &["nameOnly"]),
    (
        "listCollections",
        &["cursor", "nameOnly", "authorizedCollections"],
    ),
    ("listIndexes", &["cursor"]),
    (
        "find",
        &["filter", "sort", "limit", "batchSize", "allowDiskUse"],
    ),
    ("aggregate", &["pipeline", "cursor", "allowDiskUse"]),
    ("getMore", &["collection", "batchSize"]),
    ("killCursors", &["cursors"]),
    ("count", &["query"]),
    ("explain", &["verbosity"]),
    ("killOp", &["op"]),
];

/// The names of the commands seen, once each: all of them allowed, and their pipelines of stages
/// that read. Two more look for a command to stop and for indexes being made.
pub fn only_reads(seen: &[Seen]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for seen in seen {
        check(&seen.command);
        if let Ok(explained) = seen.command.get_document("explain") {
            let name = explained.keys().next().unwrap().as_str();
            assert!(matches!(name, "find" | "aggregate"), "{explained}");
            check(explained);
        }
        assert!(seen.command.contains_key("$db"), "{}", seen.command);
        names.insert(seen.name().to_owned());
    }
    names
}

fn check(command: &Document) {
    if is_look(command) || is_index_look(command) {
        return;
    }
    let mut keys = command.keys();
    let name = keys.next().unwrap();
    let (_, allowed) = ALLOWED
        .iter()
        .find(|(allowed, _)| allowed == name)
        .unwrap_or_else(|| panic!("`{name}` was sent"));
    for key in keys {
        assert!(
            allowed.contains(&key.as_str()) || key == "$db" || key == "$readPreference",
            "`{key}` in {command}"
        );
    }
    for stage in command.get_array("pipeline").into_iter().flatten() {
        let stage = stage.as_document().unwrap().keys().next().unwrap();
        assert!(
            qd_driver_mongodb::READ_STAGES.contains(&stage.as_str()),
            "{stage}"
        );
    }
}
