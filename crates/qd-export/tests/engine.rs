//! The sinks behind the engine's export path, with the fake driver of `qd-driver`.

mod common;

use std::io::{self, Write};

use common::Shared;
use qd_core::{ConnectionConfig, DbKind};
use qd_driver::testing::FakeDriver;
use qd_engine::{Engine, ExportError, RunState, Secrets, SessionHandle, Settings};
use qd_export::{CsvOptions, CsvSink, JsonLayout, JsonSink};

async fn open() -> SessionHandle {
    let engine = Engine::new(
        vec![Box::new(FakeDriver::new(DbKind::Postgres))],
        Settings::default(),
    );
    engine
        .open(
            &ConnectionConfig::new(DbKind::Postgres),
            &Secrets::default(),
            engine.session_options(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn csv_across_batches() {
    let session = open().await;
    let out = Shared::default();
    let sink = CsvSink::new(out.clone(), CsvOptions::default()).unwrap();
    let summary = session.export("rows 25000", Box::new(sink)).await.unwrap();
    assert_eq!(summary.rows, 25_000);
    let expected: String = std::iter::once("n".to_owned())
        .chain((1..=25_000).map(|n| n.to_string()))
        .map(|line| line + "\n")
        .collect();
    assert_eq!(out.text(), expected);
}

#[tokio::test]
async fn json_array_and_lines() {
    let session = open().await;
    let out = Shared::default();
    let sink = JsonSink::new(out.clone(), JsonLayout::Array);
    session.export("rows 3", Box::new(sink)).await.unwrap();
    assert_eq!(out.text(), "[\n{\"n\":1},\n{\"n\":2},\n{\"n\":3}\n]\n");

    let out = Shared::default();
    let sink = JsonSink::new(out.clone(), JsonLayout::Lines);
    session.export("rows 3", Box::new(sink)).await.unwrap();
    assert_eq!(out.text(), "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n");

    let out = Shared::default();
    let sink = JsonSink::new(out.clone(), JsonLayout::Array);
    session.export("rows 0", Box::new(sink)).await.unwrap();
    assert_eq!(out.text(), "[]\n");
}

#[tokio::test]
async fn a_statement_without_rows_writes_nothing() {
    let session = open().await;
    let out = Shared::default();
    let sink = CsvSink::new(out.clone(), CsvOptions::default()).unwrap();
    let summary = session.export("update 4", Box::new(sink)).await.unwrap();
    assert_eq!(summary.rows, 0);
    assert_eq!(out.text(), "");
}

/// A pipe whose reader has gone, as with `qd … | head`.
struct ClosedPipe;

impl Write for ClosedPipe {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::BrokenPipe.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_failed_write_stops_the_export_and_keeps_the_session() {
    let session = open().await;
    let sink = CsvSink::new(ClosedPipe, CsvOptions::default()).unwrap();
    let error = session
        .export("rows 100000", Box::new(sink))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, ExportError::Write(io) if io.kind() == io::ErrorKind::BrokenPipe),
        "{error:?}"
    );
    let mut next = session.run("rows 1").await.unwrap();
    assert_eq!(next.finished().await.state, RunState::Done);
}
