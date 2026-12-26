//! `qd mcp` as an MCP client runs it: a process whose output is MCP and nothing else, that ends in
//! time, holds no connection open and says no password. What each tool answers:
//! `crates/qd-mcp/tests`.
//!
//! The connections are written by the tests' own store, so nothing reaches the login keychain.

#[allow(dead_code)]
#[path = "../../../crates/qd-mcp/tests/common/process.rs"]
mod process;

use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use process::{Client, Ended, end_limit};
use qd_core::{ConnectionConfig, DbKind};
use qd_store::{AddOptions, ConnectionStore, MemorySecrets, Prompt};
use serde_json::{Value, json};

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static MADE: AtomicUsize = AtomicUsize::new(0);
        let made = MADE.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("qd-mcp-cli-{}-{made}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn save(&self, name: &str, config: &ConnectionConfig) {
        ConnectionStore::new(&self.0, Arc::new(MemorySecrets::default()))
            .add(name, config, AddOptions::default(), None, Prompt::Never)
            .unwrap();
    }

    /// `file`, a SQLite database with one table.
    fn save_sqlite(&self, name: &str) {
        let file = self.0.join("shop.db");
        let made = Command::new(env!("CARGO_BIN_EXE_qd"))
            .args(["--url", &format!("sqlite:{}?mode=rwc", file.display())])
            .args([
                "-e",
                "create table orders (id integer primary key, total real)",
            ])
            .env("QD_CONFIG_DIR", self.0.join("none"))
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let mut config = ConnectionConfig::new(DbKind::Sqlite);
        config.path = Some(file);
        self.save(name, &config);
    }

    /// `name`, on a server that takes the connection and never says a word.
    fn save_silent(&self, name: &str) -> TcpListener {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut config = ConnectionConfig::new(DbKind::Postgres);
        config.host = Some("127.0.0.1".to_owned());
        config.port = Some(listener.local_addr().unwrap().port());
        config.user = Some("qd".to_owned());
        self.save(name, &config);
        listener
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
        command
            .arg("mcp")
            .args(args)
            .env("QD_CONFIG_DIR", &self.0)
            .env("QD_DATA_DIR", self.0.join("data"))
            .env_remove("QD_PASSWORD");
        command
    }

    fn client(&self, args: &[&str]) -> Client {
        Client::start(&mut self.command(args))
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// macOS checks a program it has not run before, which takes longer than what is timed here.
fn run_once_before() {
    let ran = Command::new(env!("CARGO_BIN_EXE_qd"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(ran.status.success());
}

fn accept(listener: TcpListener) -> TcpStream {
    let (sender, accepted) = channel();
    std::thread::spawn(move || sender.send(listener.accept()));
    let accepted = accepted.recv_timeout(Duration::from_secs(10));
    accepted.expect("it connects").unwrap().0
}

fn signal(client: &Client, signal: i32) {
    let pid = libc::pid_t::try_from(client.pid()).unwrap();
    // SAFETY: a signal to a child this test started and has not waited for.
    assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
}

fn in_time(ended: &Ended, code: i32) {
    assert_eq!(ended.code, Some(code), "{}", ended.stderr);
    assert!(ended.took < end_limit(), "{:?}", ended.took);
    assert_eq!(ended.stderr, "");
}

#[test]
fn an_agent_looks_at_a_table_and_checks_a_statement() {
    let dir = Dir::new();
    dir.save_sqlite("shop");
    let log = dir.0.join("calls.log");
    let mut client = dir.client(&["--conn", "shop", "--log", log.to_str().unwrap()]);
    let found = client.discover();
    assert!(found["capabilities"]["tools"].is_object(), "{found}");
    let shop = |more: Value| {
        let mut given = json!({ "connection": "shop" });
        given
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        given
    };
    let list = client.call("list_connections", json!({}));
    assert_eq!(list, ("shop (SQLite)".to_owned(), false));
    let tables = client.call("find_objects", shop(json!({})));
    assert_eq!(tables, ("database main:\norders".to_owned(), false));
    let (table, _) = client.call("describe_objects", shop(json!({ "names": ["orders"] })));
    assert!(table.starts_with("main.orders\n  id "), "{table}");
    let gone = shop(json!({ "statement": "drop table orders" }));
    let (checked, _) = client.call("check_query", gone);
    assert!(
        checked.starts_with("The server found no error. "),
        "{checked}"
    );
    let wrong = shop(json!({ "statement": "select totl from orders" }));
    let (wrong, is_error) = client.call("check_query", wrong);
    assert!(wrong.contains("totl") && !is_error, "{wrong}");
    let again = client.call("find_objects", shop(json!({ "name": "ord" })));
    assert_eq!(again, tables);
    client.close_input();
    in_time(&client.ended(), 0);

    let log = fs::read_to_string(log).unwrap();
    let tools: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["tool"].clone())
        .collect();
    assert_eq!(
        tools,
        [
            "list_connections",
            "find_objects",
            "describe_objects",
            "check_query",
            "check_query",
            "find_objects"
        ]
    );
}

/// With a call under way that the server never answers.
#[test]
fn it_ends_in_time_however_the_client_ends_it() {
    for (how, code) in [
        (None, 0),
        (Some(libc::SIGINT), 130),
        (Some(libc::SIGTERM), 143),
    ] {
        let dir = Dir::new();
        let silent = dir.save_silent("shop");
        let mut client = dir.client(&["--conn", "shop"]);
        client.discover();
        client.send_call(
            "check_query",
            json!({ "connection": "shop", "statement": "select 1" }),
        );
        let mut server_side = accept(silent);
        match how {
            None => client.close_input(),
            Some(number) => signal(&client, number),
        }
        in_time(&client.ended(), code);
        server_side
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mut rest = Vec::new();
        std::io::Read::read_to_end(&mut server_side, &mut rest).expect("the connection is closed");
    }
}

#[test]
fn it_ends_when_nobody_spoke() {
    run_once_before();
    let dir = Dir::new();
    let mut client = dir.client(&["--conn", "shop"]);
    client.close_input();
    in_time(&client.ended(), 0);
}

/// Claude Code sends both, 100 ms apart.
#[test]
fn a_second_signal_does_not_change_the_end() {
    let dir = Dir::new();
    let mut client = dir.client(&["--conn", "shop"]);
    client.discover();
    signal(&client, libc::SIGINT);
    signal(&client, libc::SIGTERM);
    let ended = client.ended();
    assert!(matches!(ended.code, Some(130 | 143)), "{:?}", ended.code);
    assert!(ended.took < end_limit(), "{:?}", ended.took);
}

#[test]
fn a_password_in_the_environment_is_not_used_nor_said() {
    let secret = "hunter2-secret";
    let dir = Dir::new();
    let mut config = ConnectionConfig::new(DbKind::Postgres);
    let url = std::env::var("QD_TEST_POSTGRES_URL")
        .unwrap_or_else(|_| "postgres://qd:qd_test@127.0.0.1:55432/qd_test".to_owned());
    let (server, password) = ConnectionConfig::from_url(&url).unwrap();
    (config.host, config.port) = (server.host, server.port);
    (config.user, config.database) = (server.user, server.database);
    dir.save("shop", &config);
    let right = secrecy::ExposeSecret::expose_secret(&password.unwrap()).to_owned();
    for given in [secret.to_owned(), right] {
        let log = dir.0.join("calls.log");
        let mut command = dir.command(&["--conn", "shop", "--log", log.to_str().unwrap()]);
        let mut client = Client::start(command.env("QD_PASSWORD", &given));
        client.discover();
        let statement = json!({ "connection": "shop", "statement": "select 1" });
        let (text, is_error) = client.call("check_query", statement);
        assert!(is_error, "{text}");
        assert!(
            text.contains("`shop` has no saved password. Ask the user to save one"),
            "{text}"
        );
        client.close_input();
        let ended = client.ended();
        assert!(!ended.stdout.contains(secret), "{}", ended.stdout);
        assert_eq!(ended.stderr, "");
        assert!(!fs::read_to_string(log).unwrap().contains(secret));
    }
}

#[test]
fn two_processes_share_a_log() {
    let dir = Dir::new();
    dir.save_sqlite("shop");
    let log = dir.0.join("calls.log");
    let args = ["--conn", "shop", "--log", log.to_str().unwrap()];
    let mut clients = [dir.client(&args), dir.client(&args)];
    for client in &mut clients {
        client.discover();
    }
    for n in 0..40 {
        let statement = format!("select '{n} {}'", "x".repeat(4_000));
        for client in &mut clients {
            let given = json!({ "connection": "shop", "statement": statement });
            client.send_call("check_query", given);
        }
    }
    for client in &mut clients {
        for _ in 0..40 {
            client.next();
        }
    }
    let text = fs::read_to_string(&log).unwrap();
    let mut sessions: Vec<u64> = text
        .lines()
        .map(|line| {
            serde_json::from_str::<Value>(line).unwrap()["session"]
                .as_u64()
                .unwrap()
        })
        .collect();
    assert_eq!(sessions.len(), 80);
    sessions.sort_unstable();
    sessions.dedup();
    let mut started = clients.each_ref().map(|client| u64::from(client.pid()));
    started.sort_unstable();
    assert_eq!(sessions, started);
}

/// The client shows the user what goes to stderr, or nothing.
#[test]
fn a_wrong_start_says_why_and_not_on_stdout() {
    let dir = Dir::new();
    for (args, says) in [
        (vec![], "--conn <NAME>"),
        (
            vec!["--conn", "shop", "--log", "calls.log"],
            "the log needs a full path",
        ),
        (
            vec!["--conn", "shop", "--log", "/nonexistent/calls.log"],
            "cannot write the log /nonexistent/calls.log: ",
        ),
        (
            vec!["--conn", "shop", "--url", "sqlite:x.db"],
            "unexpected argument '--url'",
        ),
    ] {
        let ran = dir.command(&args).stdin(Stdio::null()).output().unwrap();
        let stderr = String::from_utf8(ran.stderr).unwrap();
        assert_eq!(ran.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(
            stderr.starts_with("error: ") && stderr.contains(says),
            "{args:?}: {stderr}"
        );
        assert!(ran.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn a_mongodb_connection_is_read_as_the_others_are() {
    let dir = Dir::new();
    let (config, _) = ConnectionConfig::from_url("mongodb://127.0.0.1:1/shop").unwrap();
    dir.save("orders", &config);
    let mut client = dir.client(&["--conn", "orders"]);
    client.discover();
    let (text, _) = client.call("list_connections", json!({}));
    assert_eq!(text, "orders (MongoDB)");
    let (text, is_error) = client.call("find_objects", json!({ "connection": "orders" }));
    assert!(is_error, "{text}");
    assert!(text.contains("127.0.0.1:1"), "{text}");
}

/// The user may add the connection after the client has started it, and the agent is told so.
#[test]
fn a_name_that_is_not_saved_yet_does_not_stop_the_start() {
    let dir = Dir::new();
    let mut client = dir.client(&["--conn", "shop"]);
    client.discover();
    let (text, _) = client.call("list_connections", json!({}));
    assert!(
        text.contains("querydo has no saved connection named `shop`"),
        "{text}"
    );
    dir.save_sqlite("shop");
    let (text, _) = client.call("list_connections", json!({}));
    assert_eq!(text, "shop (SQLite)");
}

#[test]
fn the_help_says_what_leaves_the_computer() {
    let ran = Dir::new().command(&["--help"]).output().unwrap();
    let help = String::from_utf8(ran.stdout).unwrap();
    let add = format!(
        "claude mcp add querydo -- {} mcp --conn shop --conn crm",
        env!("CARGO_BIN_EXE_qd")
    );
    for said in [
        add.as_str(),
        "What leaves this computer: every answer goes to the AI provider of the client.",
        "Never a row, a point, a value of a document or a password.",
        "No tool runs a statement\nor returns a row or a document.",
    ] {
        assert!(help.contains(said), "no `{said}` in\n{help}");
    }
}

/// From the start of the process to its first answer.
#[test]
fn it_starts_fast() {
    run_once_before();
    let dir = Dir::new();
    let started = Instant::now();
    dir.client(&["--conn", "shop"]).discover();
    let took = started.elapsed();
    assert!(took < Duration::from_secs(1), "{took:?}");
    println!("first answer after {took:?}");
}
