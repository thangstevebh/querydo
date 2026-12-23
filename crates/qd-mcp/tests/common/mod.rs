//! What the tests of `qd-mcp` share: saved connections in a folder of the test's own, a keychain
//! in memory that can wait and refuse as the real one does, and the engine's fake database.

#![allow(dead_code)]

use std::fs;
use std::future::pending;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use qd_core::{
    ColumnInfo, ConnectionConfig, DbKind, Namespace, Relation, RelationDetails, RelationKind,
};
use qd_driver::testing::{FakeCatalog, FakeDriver, FakeNamespace, FakeRelation, FakeServer};
use qd_engine::{Engine, Settings};
use qd_mcp::{Answer, Call, Options, StartError, Tools};
use qd_store::{AddOptions, ConnectionStore, MemorySecrets, Prompt, SecretError, SecretStore};
use secrecy::SecretString;
use serde_json::{Map, Value, json};

pub struct Dir(pub PathBuf);

impl Dir {
    pub fn new() -> Self {
        static MADE: AtomicUsize = AtomicUsize::new(0);
        let made = MADE.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("qd-mcp-test-{}-{made}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Never the login keychain.
#[derive(Default)]
pub struct Keychain {
    secrets: MemorySecrets,
    reads: AtomicUsize,
    state: Mutex<KeychainState>,
    changed: Condvar,
}

#[derive(Default)]
struct KeychainState {
    asking: bool,
    denied: bool,
}

impl Keychain {
    pub fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    /// From now on a read waits for [`Keychain::allow`] or [`Keychain::deny`].
    pub fn ask(&self) {
        self.state.lock().unwrap().asking = true;
    }

    pub fn allow(&self) {
        self.answer(false);
    }

    pub fn deny(&self) {
        self.answer(true);
    }

    fn answer(&self, denied: bool) {
        *self.state.lock().unwrap() = KeychainState {
            asking: false,
            denied,
        };
        self.changed.notify_all();
    }
}

impl SecretStore for Keychain {
    fn get(&self, account: &str, prompt: Prompt) -> Result<Option<SecretString>, SecretError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let state = self.state.lock().unwrap();
        let state = self
            .changed
            .wait_while(state, |state| state.asking)
            .unwrap();
        if state.denied {
            return Err(SecretError::Keychain {
                code: -128,
                message: "User canceled the operation.".to_owned(),
            });
        }
        self.secrets.get(account, prompt)
    }

    fn set(&self, account: &str, secret: &SecretString, prompt: Prompt) -> Result<(), SecretError> {
        self.secrets.set(account, secret, prompt)
    }

    fn delete(&self, account: &str, prompt: Prompt) -> Result<(), SecretError> {
        self.secrets.delete(account, prompt)
    }
}

/// The saved connections of one test.
pub struct Saved {
    pub dir: Dir,
    pub keychain: Arc<Keychain>,
}

impl Saved {
    pub fn new() -> Self {
        Self {
            dir: Dir::new(),
            keychain: Arc::default(),
        }
    }

    pub fn store(&self) -> ConnectionStore {
        ConnectionStore::new(&self.dir.0, self.keychain.clone())
    }

    pub fn add(&self, name: &str, config: &ConnectionConfig, password: Option<&SecretString>) {
        self.add_with(name, config, AddOptions::default(), password);
    }

    pub fn add_with(
        &self,
        name: &str,
        config: &ConnectionConfig,
        options: AddOptions<'_>,
        password: Option<&SecretString>,
    ) {
        self.store()
            .add(name, config, options, password, Prompt::Never)
            .unwrap();
    }

    pub fn log_path(&self) -> PathBuf {
        self.dir.0.join("calls.log")
    }

    /// The lines of the log, each one valid JSON.
    pub fn log(&self) -> Vec<Value> {
        fs::read_to_string(self.log_path())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap_or_else(|_| panic!("{line}")))
            .collect()
    }

    pub fn tools_with(
        &self,
        engine: Engine,
        connections: &[&str],
        log: bool,
    ) -> Result<Tools, StartError> {
        let options = Options {
            connections: connections.iter().map(|name| (*name).to_owned()).collect(),
            log: log.then(|| self.log_path()),
        };
        Tools::new(engine, self.store(), options)
    }

    pub fn tools(&self, engine: Engine, connections: &[&str]) -> Tools {
        self.tools_with(engine, connections, true).unwrap()
    }
}

pub fn fake_engine(kind: DbKind) -> (Engine, Arc<FakeServer>) {
    let driver = FakeDriver::new(kind);
    let server = driver.server();
    let engine = Engine::new(vec![Box::new(driver)], Settings::default());
    (engine, server)
}

/// `shop` on the fake PostgreSQL, with nothing in the keychain.
pub fn shop() -> (Saved, Tools, Arc<FakeServer>) {
    let saved = Saved::new();
    saved.add("shop", &ConnectionConfig::new(DbKind::Postgres), None);
    let (engine, server) = fake_engine(DbKind::Postgres);
    let tools = saved.tools(engine, &["shop"]);
    (saved, tools, server)
}

pub fn arguments(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(arguments) => arguments,
        other => panic!("{other}"),
    }
}

pub fn call(tool: &str, given: Value) -> Call {
    Call {
        tool: tool.to_owned(),
        arguments: arguments(given),
        client: Some("test 1.0".to_owned()),
    }
}

/// A call whose client waits for the answer.
pub async fn ask(tools: &Tools, tool: &str, given: Value) -> Answer {
    tools.call(call(tool, given), pending()).await
}

pub async fn describe(tools: &Tools, connection: &str, names: &[&str]) -> Answer {
    let given = json!({ "connection": connection, "names": names });
    ask(tools, "describe_objects", given).await
}

pub async fn check(tools: &Tools, connection: &str, statement: &str) -> Answer {
    let given = json!({ "connection": connection, "statement": statement });
    ask(tools, "check_query", given).await
}

pub fn column(name: &str, type_name: &str) -> ColumnInfo {
    ColumnInfo {
        name: name.to_owned(),
        type_name: type_name.to_owned(),
        nullable: true,
        ..ColumnInfo::default()
    }
}

pub fn relation(name: &str, kind: RelationKind, comment: Option<&str>) -> Relation {
    Relation {
        name: name.to_owned(),
        kind,
        comment: comment.map(str::to_owned),
    }
}

pub fn table(name: &str, columns: Vec<ColumnInfo>) -> FakeRelation {
    FakeRelation::new(
        relation(name, RelationKind::Table, None),
        RelationDetails {
            columns,
            ..RelationDetails::default()
        },
    )
}

/// The first of them is the default.
pub fn catalog(namespaces: Vec<(&str, Vec<FakeRelation>)>) -> FakeCatalog {
    let namespaces = namespaces.into_iter().enumerate();
    FakeCatalog {
        namespaces: namespaces
            .map(|(at, (name, relations))| FakeNamespace {
                namespace: Namespace {
                    name: name.to_owned(),
                    is_default: at == 0,
                },
                relations,
            })
            .collect(),
    }
}
