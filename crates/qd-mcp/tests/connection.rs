//! Opening, keeping and closing connections, and the keychain, against the engine's fake database.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{Saved, ask, catalog, check, column, describe, fake_engine, shop, table};
use qd_core::{ConnectionConfig, DbKind};
use qd_driver::testing::{FakeAnswer, FakeServer};
use qd_mcp::{Answer, IDLE_CLOSE, MAX_AGE, Outcome, Tools};
use secrecy::SecretString;
use serde_json::json;
use tokio::time::{advance, resume, sleep, timeout};

const PASSWORD: &str = "hunter2-secret";

/// `shop` with a password in the keychain, and `crm` with none.
fn with_password() -> (Saved, Tools, Arc<FakeServer>) {
    let saved = Saved::new();
    let config = ConnectionConfig::new(DbKind::Postgres);
    saved.add("shop", &config, Some(&SecretString::from(PASSWORD)));
    saved.add("crm", &config, None);
    let (engine, server) = fake_engine(DbKind::Postgres);
    let tools = saved.tools(engine, &["shop", "crm"]);
    (saved, tools, server)
}

fn is_fine(answer: &Answer) -> bool {
    answer.text.starts_with("The server found no error. ")
}

/// Real time: what waits here is a thread.
async fn eventually(met: impl AsyncFn() -> bool) {
    let started = Instant::now();
    while !met().await {
        assert!(started.elapsed() < Duration::from_secs(5), "never happened");
        sleep(Duration::from_millis(2)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_connection_opens_at_its_first_use_and_closes_when_idle() {
    let (_saved, tools, server) = shop();
    ask(&tools, "list_connections", json!({})).await;
    assert_eq!(server.open_sessions(), 0);
    assert!(is_fine(&check(&tools, "shop", "select 1").await));
    assert_eq!(server.open_sessions(), 1);

    sleep(IDLE_CLOSE - Duration::from_secs(1)).await;
    assert_eq!(server.open_sessions(), 1);
    assert!(is_fine(&check(&tools, "shop", "select 1").await));
    sleep(IDLE_CLOSE - Duration::from_secs(1)).await;
    assert_eq!(
        server.open_sessions(),
        1,
        "the second use starts the wait again"
    );
    sleep(Duration::from_secs(2)).await;
    assert_eq!(server.open_sessions(), 0);

    assert!(is_fine(&check(&tools, "shop", "select 1").await));
    assert_eq!(server.open_sessions(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_connection_in_use_is_not_idle() {
    let (_saved, tools, server) = shop();
    let names: Vec<String> = (0..20).map(|n| format!("t{n}")).collect();
    let tables = names
        .iter()
        .map(|name| table(name, vec![column("id", "int")]));
    server.set_catalog(catalog(vec![("app", tables.collect())]));
    assert!(is_fine(&check(&tools, "shop", "select 1").await));
    server.set_meta_delay(Duration::from_secs(20));
    let started = tokio::time::Instant::now();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let described = describe(&tools, "shop", &names).await;
    assert!(started.elapsed() > IDLE_CLOSE + Duration::from_secs(60));
    assert_eq!(described.text.lines().count(), 40, "{}", described.text);
    assert_eq!(server.open_sessions(), 1);
}

#[tokio::test(start_paused = true)]
async fn structure_older_than_its_age_is_read_again() {
    let (_saved, tools, server) = shop();
    let orders = |columns| catalog(vec![("app", vec![table("orders", columns)])]);
    server.set_catalog(orders(vec![column("id", "integer")]));
    let before = describe(&tools, "shop", &["orders"]).await;
    assert_eq!(before.text, "app.orders\n  id integer");
    server.set_catalog(orders(vec![
        column("id", "integer"),
        column("total", "numeric"),
    ]));
    advance(MAX_AGE - Duration::from_secs(1)).await;
    assert_eq!(describe(&tools, "shop", &["orders"]).await, before);
    advance(Duration::from_secs(1)).await;
    let after = describe(&tools, "shop", &["orders"]).await;
    assert_eq!(after.text, "app.orders\n  id integer\n  total numeric");
}

#[tokio::test]
async fn a_lost_connection_is_opened_again_by_the_next_call() {
    let (_saved, tools, server) = shop();
    assert!(is_fine(&check(&tools, "shop", "select 1").await));
    server.lose_connections();
    let lost = check(&tools, "shop", "select 1; select 1; select 1").await;
    assert_eq!(lost.outcome, Outcome::NotChecked);
    assert_eq!(
        lost.text,
        "Statement 1: NOT CHECKED: the connection was lost. This does not mean the statement is \
         right. Call again: querydo opens the connection again.\n\
         NOT CHECKED either: the statements after statement 1."
    );
    assert!(is_fine(&check(&tools, "shop", "select 1").await));

    server.lose_connections();
    let given = json!({ "connection": "shop" });
    let lost = ask(&tools, "find_objects", given.clone()).await;
    assert_eq!(lost.outcome, Outcome::Error);
    assert!(
        lost.text
            .ends_with(". Call again: querydo opens the connection again."),
        "{}",
        lost.text
    );
    let again = ask(&tools, "find_objects", given).await;
    assert_eq!(again.text, "there are no tables or views");
}

#[tokio::test(start_paused = true)]
async fn the_agent_is_told_when_the_keychain_asks_the_user() {
    let (saved, tools, server) = with_password();
    saved.keychain.ask();
    for _ in 0..3 {
        let waiting = check(&tools, "shop", "select 1").await;
        assert_eq!(waiting.outcome, Outcome::Error);
        assert!(
            waiting.text.contains(
                "is asking the user whether querydo may read the password of \
                                   `shop`. Ask the user to choose Always Allow"
            ),
            "{}",
            waiting.text
        );
    }
    assert!(
        is_fine(&check(&tools, "crm", "select 1").await),
        "crm does not wait for shop"
    );
    resume();
    eventually(async || saved.keychain.reads() == 1).await;
    saved.keychain.allow();
    eventually(async || is_fine(&check(&tools, "shop", "select 1").await)).await;
    assert_eq!(
        saved.keychain.reads(),
        1,
        "one dialog, whoever waits for it"
    );
    assert_eq!(server.open_sessions(), 2);
}

#[tokio::test]
async fn a_user_who_said_no_is_not_asked_again() {
    let (saved, tools, server) = with_password();
    saved.keychain.deny();
    for _ in 0..10 {
        let denied = check(&tools, "shop", "select 1").await;
        assert_eq!(denied.outcome, Outcome::Error);
        assert!(
            denied
                .text
                .contains("does not ask again until this MCP server restarts"),
            "{}",
            denied.text
        );
    }
    assert_eq!(saved.keychain.reads(), 1);
    assert_eq!(server.open_sessions(), 0);
}

#[tokio::test]
async fn a_connection_opens_again_without_the_keychain() {
    let (saved, tools, server) = with_password();
    assert!(is_fine(&check(&tools, "shop", "select 1").await));
    server.lose_connections();
    check(&tools, "shop", "select 1").await;
    assert!(is_fine(&check(&tools, "shop", "select 1").await));
    assert_eq!(saved.keychain.reads(), 1);
}

#[tokio::test]
async fn calls_at_once_open_one_connection() {
    let (saved, tools, server) = with_password();
    server.set_connect_delay(Duration::from_millis(50));
    server.answer("select", FakeAnswer::Affected(0));
    let checks = (0..10).map(|n| {
        let tools = &tools;
        async move { check(tools, "shop", &format!("select {n}")).await }
    });
    let answers = futures_util::future::join_all(checks).await;
    assert!(answers.iter().all(is_fine), "{answers:?}");
    assert_eq!(server.open_sessions(), 1);
    assert_eq!(saved.keychain.reads(), 1);
}

/// The one who goes must not take the connection the others wait for with it.
#[tokio::test(start_paused = true)]
async fn a_client_that_goes_leaves_the_others_their_connection() {
    let (_saved, tools, server) = shop();
    server.set_connect_delay(Duration::from_secs(2));
    let gone = timeout(Duration::from_secs(1), check(&tools, "shop", "select 1"));
    let (gone, stays) = tokio::join!(gone, check(&tools, "shop", "select 1"));
    assert!(gone.is_err());
    assert!(is_fine(&stays), "{}", stays.text);
    assert_eq!(server.open_sessions(), 1);
}

/// The user may be mending the connection while the agent waits.
#[tokio::test]
async fn a_connection_saved_after_the_start_is_found() {
    let saved = Saved::new();
    let (engine, _server) = fake_engine(DbKind::Postgres);
    let tools = saved.tools(engine, &["shop"]);
    let missing = check(&tools, "shop", "select 1").await;
    assert_eq!(missing.outcome, Outcome::Error);
    assert!(
        missing
            .text
            .starts_with("querydo has no saved connection named `shop`.")
    );
    saved.add("shop", &ConnectionConfig::new(DbKind::Postgres), None);
    assert!(is_fine(&check(&tools, "shop", "select 1").await));
}

#[tokio::test]
async fn closing_leaves_no_connection_open() {
    let (_saved, tools, server) = with_password();
    check(&tools, "shop", "select 1").await;
    check(&tools, "crm", "select 1").await;
    assert_eq!(server.open_sessions(), 2);
    tools.close().await;
    assert_eq!(server.open_sessions(), 0);
}
