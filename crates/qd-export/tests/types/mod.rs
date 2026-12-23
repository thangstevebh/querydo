//! The type conversion suite: per database, a table of every common type holding edge values,
//! exported as `qd` exports it. Each column is also checked against the server's own text for it
//! (`cast(… as text)`); a column may differ only when its suite says why.

#![allow(dead_code)]

use qd_core::ConnectionConfig;
use qd_engine::{Engine, RunState, Secrets, SessionHandle, Settings};
use qd_export::{CsvOptions, CsvSink, JsonLayout, JsonSink};

use crate::common::Shared;

pub mod inserts;
pub mod literals;
pub mod mysql;
pub mod postgres;
pub mod sqlite;
pub mod sqlserver;

pub struct Suite {
    /// Session settings, then `create temporary table qd_types (id …, <columns>)` (SQL Server:
    /// `create table #qd_types`) and its rows.
    pub setup: &'static [&'static str],
    /// The table the setup makes.
    pub table: &'static str,
    pub columns: &'static [&'static str],
    /// The server's text for a column, e.g. `cast(c as char)`.
    pub as_text: fn(&str) -> String,
    /// Columns whose export differs from the server's text on purpose, with the reason.
    pub differs: &'static [(&'static str, &'static str)],
}

pub fn select(suite: &Suite) -> String {
    format!("select * from {} order by id", suite.table)
}

pub async fn open(url: &str) -> SessionHandle {
    let (config, secret) = ConnectionConfig::from_url(url).expect("not a valid test URL");
    let engine = Engine::with_default_drivers(Settings::default());
    engine
        .open(
            &config,
            &Secrets::database(secret.clone()),
            engine.session_options(),
        )
        .await
        .unwrap_or_else(|error| {
            panic!(
                "cannot reach {url} ({error}); start it with \
                 `docker compose -f docker/compose.yml up -d --wait` (`--profile matrix` for the \
                 version matrix)"
            )
        })
}

pub async fn prepare(session: &SessionHandle, suite: &Suite) {
    for sql in suite.setup {
        let mut run = session.run(sql).await.unwrap();
        let status = run.finished().await;
        assert_eq!(status.state, RunState::Done, "{sql}");
    }
}

pub async fn csv(session: &SessionHandle, sql: &str) -> String {
    let out = Shared::default();
    let sink = CsvSink::new(out.clone(), CsvOptions::default()).unwrap();
    session.export(sql, Box::new(sink)).await.expect(sql);
    out.text()
}

pub async fn jsonl(session: &SessionHandle, sql: &str) -> String {
    let out = Shared::default();
    let sink = JsonSink::new(out.clone(), JsonLayout::Lines);
    session.export(sql, Box::new(sink)).await.expect(sql);
    out.text()
}

/// Columns whose CSV differs from the CSV of the server's text for them, with both texts.
pub async fn against_server_text(
    session: &SessionHandle,
    suite: &Suite,
) -> Vec<(String, String, String)> {
    let mut differ = Vec::new();
    for column in suite.columns {
        let ours = csv(
            session,
            &format!("select {column} from {} order by id", suite.table),
        )
        .await;
        let server = csv(
            session,
            &format!(
                "select {} as {column} from {} order by id",
                (suite.as_text)(column),
                suite.table
            ),
        )
        .await;
        if ours != server {
            differ.push(((*column).to_owned(), ours, server));
        }
    }
    differ
}

/// Exports the table as CSV and JSON Lines after checking every column against the server's
/// text; every line of the JSON parses.
pub async fn export_checked(session: &SessionHandle, suite: &Suite) -> (String, String) {
    let differ = against_server_text(session, suite).await;
    let found: Vec<&str> = differ.iter().map(|(column, ..)| column.as_str()).collect();
    let expected: Vec<&str> = suite.differs.iter().map(|(column, _)| *column).collect();
    assert_eq!(
        found, expected,
        "columns that differ from the server's text: {differ:#?}"
    );
    let csv = csv(session, &select(suite)).await;
    let jsonl = jsonl(session, &select(suite)).await;
    for line in jsonl.lines() {
        serde_json::from_str::<serde_json::Value>(line)
            .unwrap_or_else(|error| panic!("{error}: {line}"));
    }
    (csv, jsonl)
}
