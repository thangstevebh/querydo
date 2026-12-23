//! `--log`: a line for every call, no password in any, and no answer that is not written down.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use common::{Saved, ask, call, check, fake_engine, shop};
use qd_core::{ConnectionConfig, Database, DbKind};
use qd_mcp::{Options, Outcome, StartError, Tools};
use serde_json::{Value, json};
use tokio::time::sleep;

/// Without what changes from run to run, once it is seen to be there.
fn told(mut line: Value) -> Value {
    let line_fields = line.as_object_mut().unwrap();
    let at = line_fields.remove("at").unwrap();
    chrono::DateTime::parse_from_rfc3339(at.as_str().unwrap()).unwrap();
    assert_eq!(
        line_fields.remove("session"),
        Some(json!(std::process::id()))
    );
    assert!(line_fields.remove("ms").unwrap().is_u64());
    line
}

#[tokio::test]
async fn every_call_is_a_line() {
    let (saved, tools, _server) = shop();
    let listed = ask(&tools, "list_connections", json!({})).await;
    let checked = check(&tools, "shop", "select 1").await;
    ask(
        &tools,
        "find_objects",
        json!({ "connection": "nope", "name": "a", "x": 1 }),
    )
    .await;
    ask(&tools, "run\nquery", json!({ "connection": 7 })).await;
    let log: Vec<Value> = saved.log().into_iter().map(told).collect();
    let line = |tool: &str, connection: Value, given: Value, outcome: &str, chars: usize| {
        json!({
            "client": "test 1.0",
            "tool": tool,
            "connection": connection,
            "arguments": given,
            "outcome": outcome,
            "chars": chars,
        })
    };
    let chars = |text: &str| text.chars().count();
    assert_eq!(
        log[..2],
        [
            line(
                "list_connections",
                Value::Null,
                json!({}),
                "ok",
                chars(&listed.text)
            ),
            line(
                "check_query",
                json!("shop"),
                json!({ "statement": "select 1" }),
                "ok",
                chars(&checked.text)
            ),
        ]
    );
    assert_eq!(log.len(), 4);
    assert_eq!(log[2]["connection"], "nope");
    assert_eq!(log[2]["arguments"], json!({ "name": "a" }));
    assert_eq!(log[2]["outcome"], "error");
    assert_eq!(log[3]["tool"], "run query");
    assert_eq!(log[3]["connection"], Value::Null);
}

#[tokio::test]
async fn a_statement_with_a_password_is_left_out() {
    let (saved, tools, _server) = shop();
    let secret = "create user bob password 'hunter2-secret'";
    check(&tools, "shop", secret).await;
    check(&tools, "shop", &format!("select 1; {secret}")).await;
    // Of a connection never read, and in a type that is refused.
    check(&tools, "nope", secret).await;
    let given = json!({ "connection": "shop", "statement": [secret] });
    ask(&tools, "check_query", given).await;
    let text = fs::read_to_string(saved.log_path()).unwrap();
    assert!(!text.contains("hunter2"), "{text}");
    let log = saved.log();
    assert_eq!(log.len(), 4);
    for line in log {
        let without = json!({ "statement": null, "holds_password": true });
        assert_eq!(line["arguments"], without);
    }
}

#[tokio::test]
async fn a_call_that_ends_early_is_written_as_cancelled() {
    let (saved, tools, server) = shop();
    server.set_connect_delay(Duration::from_secs(60));
    let given = json!({ "connection": "shop", "statement": "select 1" });
    let gone = sleep(Duration::from_millis(20));
    let cancelled = tools.call(call("check_query", given.clone()), gone).await;
    assert_eq!(cancelled.outcome, Outcome::Cancelled);
    let dropped = tools.call(call("check_query", given.clone()), std::future::pending());
    assert!(
        tokio::time::timeout(Duration::from_millis(20), dropped)
            .await
            .is_err()
    );
    let stopped = tokio::join!(ask(&tools, "check_query", given), async {
        sleep(Duration::from_millis(20)).await;
        tools.stop();
    });
    assert_eq!(stopped.0.outcome, Outcome::Cancelled);
    let log = saved.log();
    assert_eq!(log.len(), 3);
    assert!(
        log.iter().all(|line| line["outcome"] == "cancelled"),
        "{log:?}"
    );
}

#[tokio::test]
async fn outcomes_tell_a_check_that_did_not_happen() {
    let saved = Saved::new();
    saved.add("vectors", &ConnectionConfig::new(Database::Qdrant), None);
    let (engine, _server) = fake_engine(DbKind::Postgres);
    let tools = saved.tools(engine, &["vectors"]);
    let answer = check(&tools, "vectors", "select 1").await;
    assert_eq!(
        answer.text,
        "NOT CHECKED: Qdrant takes no SQL, and querydo cannot check a Qdrant request without \
         running it. This does not mean the request is right."
    );
    assert_eq!(saved.log()[0]["outcome"], "not checked");
}

/// As several sessions of a client share one file.
#[tokio::test(flavor = "multi_thread")]
async fn two_servers_share_a_file_line_by_line() {
    let saved = Saved::new();
    saved.add("shop", &ConnectionConfig::new(DbKind::Postgres), None);
    let mut running = Vec::new();
    for server in 0..2 {
        let (engine, _server) = fake_engine(DbKind::Postgres);
        let tools = saved.tools(engine, &["shop"]);
        running.push(tokio::spawn(async move {
            for n in 0..200 {
                let statement = format!("select '{server} {n} {}'", "x".repeat(5_000));
                check(&tools, "shop", &statement).await;
            }
        }));
    }
    for one in running {
        one.await.unwrap();
    }
    let log = saved.log();
    assert_eq!(log.len(), 400);
    for server in 0..2 {
        let of: Vec<&str> = log
            .iter()
            .filter_map(|line| line["arguments"]["statement"].as_str())
            .filter(|statement| statement.starts_with(&format!("select '{server} ")))
            .collect();
        assert_eq!(of.len(), 200);
    }
}

#[tokio::test]
async fn only_its_owner_reads_a_new_file_and_an_old_one_is_added_to() {
    let (saved, tools, _server) = shop();
    check(&tools, "shop", "select 1").await;
    let mode = fs::metadata(saved.log_path()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let (engine, _server) = fake_engine(DbKind::Postgres);
    let again = saved.tools(engine, &["shop"]);
    check(&again, "shop", "select 1").await;
    assert_eq!(saved.log().len(), 2);
}

#[test]
fn a_log_that_cannot_be_written_stops_the_start() {
    let start = |log: PathBuf| {
        let saved = Saved::new();
        let (engine, _server) = fake_engine(DbKind::Postgres);
        let options = Options {
            connections: vec!["shop".to_owned()],
            log: Some(log),
        };
        Tools::new(engine, saved.store(), options).err().unwrap()
    };
    let relative = start(PathBuf::from("calls.log"));
    assert!(matches!(relative, StartError::LogNotAbsolute(_)));
    assert!(relative.to_string().contains("the log needs a full path"));
    let nowhere = start(PathBuf::from("/nonexistent/calls.log"));
    assert!(matches!(nowhere, StartError::Log { .. }));
    assert!(
        nowhere
            .to_string()
            .starts_with("cannot write the log /nonexistent/calls.log: "),
        "{nowhere}"
    );
}

#[test]
fn without_the_option_nothing_is_written() {
    let saved = Saved::new();
    let (engine, _server) = fake_engine(DbKind::Postgres);
    saved.tools_with(engine, &["shop"], false).unwrap();
    assert!(!saved.log_path().exists());
}
