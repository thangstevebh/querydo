//! The computer stays awake while rows move, and no longer.
#![cfg(target_os = "macos")]

use std::io;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use qd_core::{Column, ConnectionConfig, DbKind, Error, Row};
use qd_driver::testing::{FakeAnswer, FakeDriver};
use qd_engine::{
    Engine, ExportError, ImportProgress, InsertTarget, RowSink, RowSource, Secrets, Settings,
    SourceBatch, SourceError, TableOutput, TableOutputs, TablesExport, Written,
};
use qd_sql::TableQuery;
use tokio::sync::watch;
use tokio::time::sleep;

/// What this process holds, by `pmset`.
fn held(reason: &str) -> bool {
    let output = Command::new("/usr/bin/pmset")
        .args(["-g", "assertions"])
        .output()
        .unwrap();
    let process = format!("pid {}(", std::process::id());
    let reason = format!("PreventUserIdleSystemSleep named: \"{reason}\"");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line.contains(&process) && line.contains(&reason))
}

const EXPORTING: &str = "querydo is exporting";
const IMPORTING: &str = "querydo is importing";

struct Discard;

impl RowSink for Discard {
    fn begin(&mut self, _: &[Column]) -> io::Result<()> {
        Ok(())
    }

    fn rows(&mut self, _: &[Row]) -> io::Result<()> {
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl TableOutput for Discard {
    fn sink(&mut self) -> io::Result<Box<dyn RowSink>> {
        Ok(Box::new(Discard))
    }

    fn finish(self: Box<Self>) -> io::Result<()> {
        Ok(())
    }
}

impl TableOutputs for Discard {
    fn open(&self, _: usize, _: Arc<Written>) -> io::Result<Box<dyn TableOutput>> {
        Ok(Box::new(Discard))
    }
}

/// One row.
struct One(bool);

impl RowSource for One {
    fn read(&mut self, _: usize) -> Result<SourceBatch, SourceError> {
        let rows = match std::mem::take(&mut self.0) {
            true => vec![vec![Some("1".to_owned())]],
            false => Vec::new(),
        };
        Ok(SourceBatch {
            lines: vec![1; rows.len()],
            rows,
            position: 0,
        })
    }
}

/// One test, as `pmset` sees the whole process.
#[tokio::test]
async fn awake_while_rows_move() {
    let driver = FakeDriver::new(DbKind::Postgres);
    let server = driver.server();
    let engine = Engine::new(vec![Box::new(driver)], Settings::default());
    let session = engine
        .open(
            &ConnectionConfig::new(DbKind::Postgres),
            &Secrets::default(),
            engine.session_options(),
        )
        .await
        .unwrap();
    assert!(!held(EXPORTING));

    let (exported, ()) = tokio::join!(session.export("sleep 60000", Box::new(Discard)), async {
        sleep(Duration::from_millis(100)).await;
        assert!(held(EXPORTING));
        session.cancel().await.unwrap();
    });
    assert!(matches!(
        exported,
        Err(ExportError::Query(Error::Cancelled))
    ));
    // The reply comes just before the actor lets go of it.
    sleep(Duration::from_millis(100)).await;
    assert!(!held(EXPORTING));

    server.answer(
        "select * from \"t\"",
        FakeAnswer::Slow(Duration::from_secs(60)),
    );
    let export = TablesExport::new(vec![TableQuery {
        relation: "t".to_owned(),
        ..TableQuery::default()
    }]);
    let (_, ()) = tokio::join!(
        engine.export_tables(&export, &session, None, Arc::new(Discard)),
        async {
            sleep(Duration::from_millis(100)).await;
            assert!(held(EXPORTING));
            export.cancel();
        }
    );
    sleep(Duration::from_millis(100)).await;
    assert!(!held(EXPORTING));

    server.set_insert_delay(Duration::from_millis(300));
    let target = InsertTarget {
        schema: None,
        table: "t".to_owned(),
        columns: vec!["n".to_owned()],
    };
    let (progress, _) = watch::channel(ImportProgress::default());
    let (imported, ()) = tokio::join!(
        session.import(target, Box::new(One(true)), progress),
        async {
            sleep(Duration::from_millis(100)).await;
            assert!(held(IMPORTING));
        }
    );
    assert_eq!(imported.unwrap().rows_inserted, 1);
    sleep(Duration::from_millis(100)).await;
    assert!(!held(IMPORTING));
}
