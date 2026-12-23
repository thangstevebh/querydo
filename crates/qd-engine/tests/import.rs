//! Importing rows against the fake driver: one transaction, a savepoint per batch, the first
//! refused row found and reported by its line, everything rolled back on an error or a cancel.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qd_core::{ConnectionConfig, DbError, DbKind, Error};
use qd_driver::testing::{FakeAnswer, FakeDriver, FakeServer};
use qd_engine::{
    Engine, ImportError, ImportProgress, ImportSummary, InsertTarget, RowSource, Secrets,
    SessionHandle, SessionOptions, Settings, SourceBatch, SourceError, VALUE_CHARS,
};
use tokio::sync::watch;
use tokio::time::timeout;

/// Rows in memory, each with the line it came from; an error after `fail_after` rows.
struct Rows {
    rows: Vec<Vec<Option<String>>>,
    lines: Vec<u64>,
    next: usize,
    fail_after: Option<usize>,
    reads: Arc<AtomicUsize>,
}

impl Rows {
    /// One column `n`: `1`, `2`, … on lines 2, 3, … after a header.
    fn numbers(count: usize) -> Self {
        Self::of(
            (1..=count).map(|n| vec![Some(n.to_string())]).collect(),
            (2..).take(count).collect(),
        )
    }

    fn of(rows: Vec<Vec<Option<String>>>, lines: Vec<u64>) -> Self {
        Self {
            rows,
            lines,
            next: 0,
            fail_after: None,
            reads: Arc::default(),
        }
    }

    fn with(mut self, index: usize, text: &str) -> Self {
        self.rows[index][0] = Some(text.to_owned());
        self
    }
}

impl RowSource for Rows {
    fn read(&mut self, max: usize) -> Result<SourceBatch, SourceError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let end = (self.next + max).min(self.rows.len());
        if let Some(after) = self.fail_after
            && end > after
        {
            return Err(SourceError::Cells {
                line: self.lines[after],
                cells: 3,
                expected: 1,
            });
        }
        let batch = SourceBatch {
            rows: self.rows[self.next..end].to_vec(),
            lines: self.lines[self.next..end].to_vec(),
            position: end as u64 * 10,
        };
        self.next = end;
        Ok(batch)
    }
}

fn target() -> InsertTarget {
    InsertTarget {
        schema: Some("public".to_owned()),
        table: "t".to_owned(),
        columns: vec!["n".to_owned()],
    }
}

struct Fake {
    session: SessionHandle,
    server: Arc<FakeServer>,
}

async fn open(kind: DbKind, batch: Option<usize>, read_only: bool) -> Fake {
    let driver = FakeDriver::new(kind);
    let server = driver.server();
    let settings = Settings {
        import_batch: batch,
        ..Settings::default()
    };
    let engine = Engine::new(vec![Box::new(driver)], settings);
    let mut config = ConnectionConfig::new(kind);
    config.read_only = read_only;
    let options = SessionOptions {
        idle_close: None,
        confirm: false,
        manual_commit: false,
        idle_rollback: None,
    };
    let session = engine
        .open(&config, &Secrets::default(), options)
        .await
        .unwrap();
    Fake { session, server }
}

async fn import(fake: &Fake, rows: Rows) -> Result<ImportSummary, ImportError> {
    let (progress, _) = watch::channel(ImportProgress::default());
    timeout(
        Duration::from_secs(60),
        fake.session.import(target(), Box::new(rows), progress),
    )
    .await
    .expect("the import ended")
}

/// What the server ran, each `INSERT` as `insert N` with its row count.
fn statements(server: &FakeServer) -> Vec<String> {
    server
        .executed()
        .iter()
        .map(|sql| match sql.split_once("\nvalues ") {
            Some((head, values)) if head.starts_with("insert into ") => {
                format!("insert {}", values.split(",\n").count())
            }
            _ => sql.clone(),
        })
        .collect()
}

fn row_error(result: Result<ImportSummary, ImportError>) -> qd_engine::RowError {
    match result {
        Err(ImportError::Row(error)) => *error,
        other => panic!("expected a refused row, got {other:?}"),
    }
}

#[tokio::test]
async fn one_transaction_with_a_savepoint_per_batch() {
    let fake = open(DbKind::Postgres, Some(3), false).await;
    let summary = import(&fake, Rows::numbers(7)).await.unwrap();
    assert_eq!(summary.rows_sent, 7);
    assert_eq!(summary.rows_inserted, 7);
    assert_eq!(
        statements(&fake.server),
        [
            "BEGIN",
            "SAVEPOINT qd_import",
            "insert 3",
            "RELEASE SAVEPOINT qd_import",
            "SAVEPOINT qd_import",
            "insert 3",
            "RELEASE SAVEPOINT qd_import",
            "SAVEPOINT qd_import",
            "insert 1",
            "RELEASE SAVEPOINT qd_import",
            "COMMIT",
        ]
    );
    let mut next = fake.session.run("select 1").await.unwrap();
    assert!(next.finished().await.state.is_final());
}

#[tokio::test]
async fn sql_server_saves_and_has_nothing_to_release() {
    let fake = open(DbKind::SqlServer, Some(2), false).await;
    import(&fake, Rows::numbers(3)).await.unwrap();
    assert_eq!(
        statements(&fake.server),
        [
            "BEGIN TRANSACTION",
            "SAVE TRANSACTION qd_import",
            "insert 2",
            "SAVE TRANSACTION qd_import",
            "insert 1",
            "COMMIT",
        ]
    );
}

#[tokio::test]
async fn batches_of_a_thousand_rows_or_ten_thousand_on_postgres() {
    let fake = open(DbKind::MySql, None, false).await;
    import(&fake, Rows::numbers(2_500)).await.unwrap();
    let inserts: Vec<String> = statements(&fake.server)
        .into_iter()
        .filter(|sql| sql.starts_with("insert"))
        .collect();
    assert_eq!(inserts, ["insert 1000", "insert 1000", "insert 500"]);

    let fake = open(DbKind::Postgres, None, false).await;
    fake.server.copy_inserts();
    import(&fake, Rows::numbers(25_000)).await.unwrap();
    let copies: Vec<String> = statements(&fake.server)
        .into_iter()
        .filter(|sql| sql.starts_with("insert"))
        .collect();
    assert_eq!(
        copies,
        [
            "insert copy of 10000 rows",
            "insert copy of 10000 rows",
            "insert copy of 5000 rows"
        ]
    );
}

#[tokio::test]
async fn a_refused_row_is_found_row_by_row_and_everything_rolls_back() {
    let fake = open(DbKind::MySql, Some(4), false).await;
    fake.server.refuse_text("abc");
    // Lines jump where a cell held line breaks.
    let lines = vec![2, 3, 5, 6, 9, 10, 11, 12, 13];
    let rows = Rows::of((1..=9).map(|n| vec![Some(n.to_string())]).collect(), lines).with(5, "abc");
    let error = row_error(import(&fake, rows).await);
    assert_eq!(error.line, 10);
    assert_eq!(error.column.as_deref(), Some("n"));
    assert_eq!(error.value.as_deref(), Some("abc"));
    assert_eq!(error.error.code.as_deref(), Some("22P02"));
    assert_eq!(
        error.to_string(),
        "line 10, column n, value \"abc\": invalid input syntax for type integer: \"abc\" (22P02)"
    );
    assert_eq!(
        statements(&fake.server),
        [
            "BEGIN",
            "SAVEPOINT qd_import",
            "insert 4",
            "RELEASE SAVEPOINT qd_import",
            "SAVEPOINT qd_import",
            "insert 4",
            "ROLLBACK TO SAVEPOINT qd_import",
            "insert 1",
            "insert 1",
            "ROLLBACK",
        ]
    );
}

#[tokio::test]
async fn the_first_refused_row_of_a_batch_is_reported() {
    let fake = open(DbKind::Sqlite, Some(10), false).await;
    fake.server.refuse_text("x");
    fake.server.refuse_text("y");
    let rows = Rows::numbers(10).with(7, "y").with(3, "x");
    let error = row_error(import(&fake, rows).await);
    assert_eq!(error.line, 5);
    assert_eq!(error.value.as_deref(), Some("x"));
}

#[tokio::test]
async fn a_driver_that_names_the_row_needs_no_retry() {
    let fake = open(DbKind::Postgres, Some(5), false).await;
    fake.server.copy_inserts();
    fake.server.refuse_text("bad");
    let error = row_error(import(&fake, Rows::numbers(12).with(8, "bad")).await);
    assert_eq!(error.line, 10);
    assert_eq!(error.column.as_deref(), Some("n"));
    assert_eq!(error.value.as_deref(), Some("bad"));
    assert_eq!(
        statements(&fake.server),
        [
            "BEGIN",
            "SAVEPOINT qd_import",
            "insert copy of 5 rows",
            "RELEASE SAVEPOINT qd_import",
            "SAVEPOINT qd_import",
            "insert copy of 5 rows",
            "ROLLBACK",
        ]
    );
}

#[tokio::test]
async fn a_batch_that_fails_only_whole_goes_in_row_by_row() {
    let fake = open(DbKind::MySql, Some(3), false).await;
    // Only a statement with rows 4 and 5 side by side holds this.
    fake.server.refuse_text("4'),\n('5");
    let summary = import(&fake, Rows::numbers(6)).await.unwrap();
    assert_eq!(summary.rows_sent, 6);
    assert_eq!(summary.rows_inserted, 6);
    assert_eq!(
        statements(&fake.server),
        [
            "BEGIN",
            "SAVEPOINT qd_import",
            "insert 3",
            "RELEASE SAVEPOINT qd_import",
            "SAVEPOINT qd_import",
            "insert 3",
            "ROLLBACK TO SAVEPOINT qd_import",
            "insert 1",
            "insert 1",
            "insert 1",
            "RELEASE SAVEPOINT qd_import",
            "COMMIT",
        ]
    );
}

#[tokio::test]
async fn a_long_value_is_cut() {
    let fake = open(DbKind::SqlServer, Some(5), false).await;
    let long = "ẁ".repeat(150);
    fake.server.refuse_text(&long);
    let error = row_error(import(&fake, Rows::numbers(3).with(1, &long)).await);
    let value = error.value.unwrap();
    assert_eq!(value.chars().count(), VALUE_CHARS);
    assert!(value.ends_with('…'));
    assert_eq!(error.line, 3);
}

#[tokio::test]
async fn a_server_that_ended_the_transaction_is_searched_in_a_new_one() {
    // SQL Server rolls the whole transaction back on a conversion error, savepoint and all.
    let fake = open(DbKind::SqlServer, Some(2), false).await;
    fake.server.refuse_text("abc");
    let error = row_error(import(&fake, Rows::numbers(5).with(3, "abc")).await);
    assert_eq!(error.line, 5);
    assert_eq!(error.error.code.as_deref(), Some("245"));
    assert_eq!(error.column.as_deref(), Some("n"));
    assert_eq!(
        statements(&fake.server),
        [
            "BEGIN TRANSACTION",
            "SAVE TRANSACTION qd_import",
            "insert 2",
            "SAVE TRANSACTION qd_import",
            "insert 2",
            "ROLLBACK TRANSACTION qd_import",
            "BEGIN TRANSACTION",
            "insert 1",
            "insert 1",
            "ROLLBACK",
        ]
    );
}

#[tokio::test]
async fn a_deadlock_that_rows_alone_get_past_is_the_batch_error() {
    let fake = open(DbKind::MySql, Some(2), false).await;
    let deadlock = DbError {
        code: Some("1213".to_owned()),
        message: "Deadlock found when trying to get lock; try restarting transaction".to_owned(),
        detail: None,
        hint: None,
        position: None,
    };
    fake.server.answer(
        "insert into `public`.`t` (`n`) values ('3'), ('4')",
        FakeAnswer::Error(deadlock),
    );
    match import(&fake, Rows::numbers(5)).await {
        Err(ImportError::Query(Error::Database(error))) => {
            assert_eq!(error.code.as_deref(), Some("1213"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        statements(&fake.server),
        [
            "BEGIN",
            "SAVEPOINT qd_import",
            "insert 2",
            "RELEASE SAVEPOINT qd_import",
            "SAVEPOINT qd_import",
            "insert 2",
            "ROLLBACK TO SAVEPOINT qd_import",
            "BEGIN",
            "insert 1",
            "insert 1",
            "ROLLBACK",
        ]
    );
}

#[tokio::test]
async fn a_file_error_rolls_back() {
    let fake = open(DbKind::Postgres, Some(2), false).await;
    let mut rows = Rows::numbers(6);
    rows.fail_after = Some(3);
    match import(&fake, rows).await {
        Err(ImportError::Read(SourceError::Cells {
            line: 5,
            cells: 3,
            expected: 1,
        })) => {}
        other => panic!("{other:?}"),
    }
    assert_eq!(
        statements(&fake.server),
        [
            "BEGIN",
            "SAVEPOINT qd_import",
            "insert 2",
            "RELEASE SAVEPOINT qd_import",
            "ROLLBACK",
        ]
    );
}

#[tokio::test]
async fn read_only_sends_nothing() {
    let fake = open(DbKind::Postgres, Some(2), true).await;
    let rows = Rows::numbers(3);
    let reads = Arc::clone(&rows.reads);
    match import(&fake, rows).await {
        Err(ImportError::ReadOnly) => {}
        other => panic!("{other:?}"),
    }
    assert!(fake.server.executed().is_empty());
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    assert_eq!(
        ImportError::ReadOnly.to_string(),
        "read-only connection: querydo does not import into it, so nothing was sent"
    );
}

#[tokio::test]
async fn no_columns_sends_nothing() {
    let fake = open(DbKind::Postgres, Some(2), false).await;
    let (progress, _) = watch::channel(ImportProgress::default());
    let mut target = target();
    target.columns.clear();
    let result = fake
        .session
        .import(target, Box::new(Rows::numbers(3)), progress)
        .await;
    assert!(matches!(result, Err(ImportError::NoColumns)), "{result:?}");
    assert!(fake.server.executed().is_empty());
}

#[tokio::test]
async fn an_open_transaction_is_left_alone() {
    let fake = open(DbKind::Postgres, Some(2), false).await;
    let mut run = fake.session.run("begin").await.unwrap();
    run.finished().await;
    let result = import(&fake, Rows::numbers(3)).await;
    assert!(
        matches!(
            result,
            Err(ImportError::Query(Error::TransactionOpen { .. }))
        ),
        "{result:?}"
    );
    assert_eq!(fake.server.executed(), ["begin"]);
}

#[tokio::test]
async fn an_empty_source_commits_nothing() {
    let fake = open(DbKind::MySql, Some(2), false).await;
    let summary = import(&fake, Rows::numbers(0)).await.unwrap();
    assert_eq!(summary.rows_sent, 0);
    assert_eq!(statements(&fake.server), ["BEGIN", "COMMIT"]);
}

#[tokio::test]
async fn progress_follows_each_batch() {
    let fake = open(DbKind::Postgres, Some(4), false).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (progress, mut watching) = watch::channel(ImportProgress::default());
    let collect = {
        let seen = Arc::clone(&seen);
        tokio::spawn(async move {
            while watching.changed().await.is_ok() {
                seen.lock().unwrap().push(*watching.borrow_and_update());
            }
        })
    };
    let summary = fake
        .session
        .import(target(), Box::new(Rows::numbers(10)), progress)
        .await
        .unwrap();
    collect.await.unwrap();
    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen.last(),
        Some(&ImportProgress {
            rows_sent: 10,
            position: 100
        })
    );
    assert!(
        seen.windows(2)
            .all(|pair| pair[0].rows_sent < pair[1].rows_sent)
    );
    assert_eq!(summary.rows_sent, 10);
}

#[tokio::test]
async fn the_file_is_read_one_batch_ahead_at_most() {
    let fake = open(DbKind::MySql, Some(10), false).await;
    fake.server.refuse_text("bad");
    let rows = Rows::numbers(10_000).with(5, "bad");
    let reads = Arc::clone(&rows.reads);
    row_error(import(&fake, rows).await);
    // Give a read already started time to finish.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(reads.load(Ordering::SeqCst) <= 3, "{reads:?}");
}

// On the real clock: the paused clock does not move while the reader's blocking thread runs.
#[tokio::test]
async fn cancel_rolls_back() {
    let fake = open(DbKind::Postgres, Some(2), false).await;
    fake.server.set_insert_delay(Duration::from_secs(3_600));
    let session = fake.session.clone();
    let running = tokio::spawn(async move {
        let (progress, _) = watch::channel(ImportProgress::default());
        session
            .import(target(), Box::new(Rows::numbers(5)), progress)
            .await
    });
    while !fake
        .server
        .executed()
        .iter()
        .any(|sql| sql == "SAVEPOINT qd_import")
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(10)).await;
    fake.session.cancel().await.unwrap();
    let result = running.await.unwrap();
    assert!(
        matches!(result, Err(ImportError::Query(Error::Cancelled))),
        "{result:?}"
    );
    assert_eq!(
        statements(&fake.server),
        ["BEGIN", "SAVEPOINT qd_import", "ROLLBACK"]
    );
    assert!(fake.server.journal().contains(&"cancel".to_owned()));
}

#[tokio::test]
async fn a_lost_connection_ends_the_session() {
    let fake = open(DbKind::MySql, Some(2), false).await;
    fake.server.answer("insert", FakeAnswer::Lost);
    let result = import(&fake, Rows::numbers(3)).await;
    assert!(
        matches!(
            result,
            Err(ImportError::Query(Error::ConnectionLost { .. }))
        ),
        "{result:?}"
    );
    assert!(fake.session.run("select 1").await.is_err());
}

/// Gives rows only when told to.
struct Waiting {
    go: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    rows: Rows,
}

impl RowSource for Waiting {
    fn read(&mut self, max: usize) -> Result<SourceBatch, SourceError> {
        let _ = self
            .go
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(30));
        self.rows.read(max)
    }
}

#[tokio::test]
async fn cancel_while_the_file_is_read_rolls_back() {
    let fake = open(DbKind::MySql, Some(2), false).await;
    let (go, wait) = std::sync::mpsc::channel();
    let source = Waiting {
        go: std::sync::Mutex::new(wait),
        rows: Rows::numbers(6),
    };
    go.send(()).unwrap();
    let session = fake.session.clone();
    let (progress, mut watching) = watch::channel(ImportProgress::default());
    let running =
        tokio::spawn(async move { session.import(target(), Box::new(source), progress).await });
    watching
        .wait_for(|progress| progress.rows_sent == 2)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    fake.session.cancel().await.unwrap();
    let result = running.await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(
        matches!(result, Err(ImportError::Query(Error::Cancelled))),
        "{result:?}"
    );
    drop(go);
    assert_eq!(
        statements(&fake.server),
        [
            "BEGIN",
            "SAVEPOINT qd_import",
            "insert 2",
            "RELEASE SAVEPOINT qd_import",
            "ROLLBACK",
        ]
    );
}
