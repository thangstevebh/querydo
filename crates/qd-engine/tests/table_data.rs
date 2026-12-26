//! What the engine sends around the `SELECT` of table data, and when, against the fake driver on
//! tokio's paused clock.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qd_core::Row;
use qd_core::{
    Column, ConnectionConfig, DbError, DbKind, Error, FilterField, FilterProblemKind,
    TransactionStatus, Value,
};
use qd_driver::testing::{FakeAnswer, FakeDriver, FakeServer};
use qd_engine::{
    CloseReason, Engine, ExportError, MemoryCap, RowSink, Run, RunState, Secrets, SessionHandle,
    SessionOptions, Settings, TransactionEnd, TransactionState,
};
use qd_sql::TableQuery;
use tokio::time::timeout;

const MINUTE: Duration = Duration::from_secs(60);
const KINDS: [DbKind; 4] = DbKind::ALL;

const BEGIN: &str = "BEGIN READ ONLY";
const START: &str = "START TRANSACTION READ ONLY";
const COMMIT: &str = "COMMIT";
const SAVEPOINT: &str = "SAVEPOINT qd_read";
const READ_ONLY: &str = "SET TRANSACTION READ ONLY";
const BACK: &str = "ROLLBACK TO SAVEPOINT qd_read";
const RELEASE: &str = "RELEASE SAVEPOINT qd_read";
const SELECT: &str = r#"select * from "t""#;

struct Fake {
    session: SessionHandle,
    server: Arc<FakeServer>,
    kind: DbKind,
}

fn options() -> SessionOptions {
    SessionOptions {
        idle_close: None,
        confirm: false,
        manual_commit: false,
        idle_rollback: None,
    }
}

fn manual() -> SessionOptions {
    SessionOptions {
        manual_commit: true,
        ..options()
    }
}

async fn open_as(kind: DbKind, options: SessionOptions, read_only: bool) -> Fake {
    open_with(kind, options, read_only, Settings::default()).await
}

async fn open_with(
    kind: DbKind,
    options: SessionOptions,
    read_only: bool,
    settings: Settings,
) -> Fake {
    let driver = FakeDriver::new(kind);
    let server = driver.server();
    server.answer("select * from", rows(3));
    let engine = Engine::new(vec![Box::new(driver)], settings);
    let mut config = ConnectionConfig::new(kind);
    config.read_only = read_only;
    let session = engine
        .open(&config, &Secrets::default(), options)
        .await
        .unwrap();
    Fake {
        session,
        server,
        kind,
    }
}

async fn open(kind: DbKind) -> Fake {
    open_as(kind, options(), false).await
}

fn rows(count: i64) -> FakeAnswer {
    FakeAnswer::Rows {
        columns: vec![Column {
            name: "n".into(),
            type_name: "int8".into(),
            nullable: Some(false),
            origin: None,
        }],
        rows: (1..=count).map(|n| vec![Value::Int(n)]).collect(),
    }
}

fn error(code: &str, message: &str) -> DbError {
    DbError {
        code: Some(code.into()),
        message: message.into(),
        detail: None,
        hint: None,
        position: None,
    }
}

fn table() -> TableQuery {
    TableQuery {
        relation: "t".into(),
        ..TableQuery::default()
    }
}

/// On the paused clock a wait that never ends would hang the test; this one fails instead.
async fn within<T>(future: impl Future<Output = T>) -> T {
    timeout(24 * 60 * MINUTE, future)
        .await
        .expect("waited a day on the paused clock")
}

impl Fake {
    fn select(&self) -> String {
        qd_sql::table_select(&table(), self.kind).unwrap().sql
    }

    async fn read(&self) -> Run {
        self.session.table_data(&table()).await.unwrap()
    }

    /// Table data read to its end.
    async fn finish_table(&self) -> RunState {
        let mut run = self.read().await;
        run.load_all();
        within(run.finished()).await.state
    }

    async fn finish(&self, sql: &str) -> RunState {
        let mut run = self.session.run(sql).await.unwrap();
        run.load_all();
        within(run.finished()).await.state
    }

    /// What went to the server since the last call.
    fn sent(&self, from: &mut usize) -> Vec<String> {
        let all = self.server.executed();
        all[std::mem::replace(from, all.len())..].to_vec()
    }

    fn tx(&self) -> TransactionState {
        self.session.transaction().borrow().clone()
    }
}

/// The first batch is loaded and more rows may follow.
async fn reading(run: &Run) {
    let mut status = run.status();
    let status = within(status.wait_for(|status| status.loaded > 0 || status.state.is_final()))
        .await
        .unwrap();
    assert_eq!(status.state, RunState::Reading);
}

#[tokio::test(start_paused = true)]
async fn with_no_transaction_open() {
    for (kind, around) in [
        (DbKind::Postgres, Some(BEGIN)),
        (DbKind::MySql, Some(START)),
        (DbKind::Sqlite, None),
        (DbKind::SqlServer, None),
    ] {
        let fake = open(kind).await;
        let before = fake.tx();
        let mut run = fake.read().await;
        assert_eq!(within(run.finished()).await.state, RunState::Done);
        assert_eq!(run.buffer().len(), 3);
        assert_eq!(run.is_guarded(), around.is_some(), "{kind:?}");
        let select = fake.select();
        let expected: Vec<&str> = match around {
            Some(open) => vec![open, &select, COMMIT],
            None => vec![&select],
        };
        assert_eq!(fake.server.executed(), expected, "{kind:?}");
        assert_eq!(
            fake.tx(),
            before,
            "{kind:?}: nothing is counted, nothing is open"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn inside_the_users_transaction() {
    for kind in KINDS {
        let fake = open(kind).await;
        let mut seen = 0;
        let begin = match kind {
            DbKind::SqlServer => "begin transaction",
            _ => "begin",
        };
        fake.finish(begin).await;
        fake.finish("update 1").await;
        assert_eq!(fake.tx().statements, 1);
        fake.sent(&mut seen);

        assert_eq!(fake.finish_table().await, RunState::Done, "{kind:?}");
        let select = fake.select();
        let expected = if kind == DbKind::Postgres {
            vec![SAVEPOINT, READ_ONLY, &select, BACK, RELEASE]
        } else {
            vec![select.as_str()]
        };
        assert_eq!(fake.sent(&mut seen), expected, "{kind:?}");
        let state = fake.tx();
        assert_eq!(state.status, TransactionStatus::Active, "{kind:?}");
        assert_eq!(state.statements, 2, "{kind:?}: the SELECT alone counts");

        fake.session.commit().await.unwrap();
        assert_eq!(
            fake.tx().ended,
            Some(TransactionEnd::Committed { statements: 2 })
        );
    }
}

/// The count of the open transaction includes the `SELECT` while its rows are still read.
#[tokio::test(start_paused = true)]
async fn the_select_counts_from_when_it_is_sent() {
    let fake = open(DbKind::Postgres).await;
    fake.server.answer("select * from", rows(1_000));
    fake.finish("begin").await;
    let run = fake.read().await;
    reading(&run).await;
    assert_eq!(fake.tx().statements, 1);
    run.close().await.unwrap();
    assert_eq!(fake.tx().statements, 1);
}

/// Manual commit opens a transaction for a statement of the editor; browsing a table leaves none
/// open where the engine reads it in one of its own.
#[tokio::test(start_paused = true)]
async fn manual_commit_opens_nothing_for_a_guarded_read() {
    for kind in KINDS {
        let fake = open_as(kind, manual(), false).await;
        let mut seen = 0;
        fake.sent(&mut seen);
        assert_eq!(fake.finish_table().await, RunState::Done);
        let guarded = matches!(kind, DbKind::Postgres | DbKind::MySql);
        let status = if guarded {
            TransactionStatus::Idle
        } else {
            TransactionStatus::Active
        };
        assert_eq!(fake.tx().status, status, "{kind:?}");
        let sent = fake.sent(&mut seen);
        assert_eq!(sent.last().map(String::as_str) == Some(COMMIT), guarded);
        assert!(
            !sent.iter().any(|sql| guarded && sql == "BEGIN"),
            "{sent:?}"
        );

        // The next statement opens the user's transaction as ever.
        assert_eq!(fake.finish("update 1").await, RunState::Done);
        assert_eq!(fake.tx().status, TransactionStatus::Active, "{kind:?}");
        assert_eq!(
            fake.tx().statements,
            if guarded { 1 } else { 2 },
            "{kind:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn the_read_transaction_lasts_as_long_as_the_result() {
    let fake = open(DbKind::Postgres).await;
    fake.server.answer("select * from", rows(1_000));
    let mut seen = 0;

    let mut run = fake.read().await;
    reading(&run).await;
    assert!(run.is_guarded());
    assert_eq!(
        fake.sent(&mut seen),
        [BEGIN, SELECT],
        "open while rows are left"
    );
    run.load_all();
    assert_eq!(within(run.finished()).await.state, RunState::Done);
    assert_eq!(fake.sent(&mut seen), [COMMIT], "read to the end");
    assert_eq!(run.buffer().len(), 1_000);

    let run = fake.read().await;
    reading(&run).await;
    run.close().await.unwrap();
    assert_eq!(fake.sent(&mut seen), [BEGIN, SELECT, COMMIT], "closed");

    let mut run = fake.read().await;
    reading(&run).await;
    assert_eq!(fake.finish("select 1").await, RunState::Done);
    assert_eq!(
        within(run.finished()).await.state,
        RunState::Closed(CloseReason::NextStatement)
    );
    assert_eq!(
        fake.sent(&mut seen),
        [BEGIN, SELECT, COMMIT, "select 1"],
        "ended before the next statement"
    );

    let first = fake.read().await;
    reading(&first).await;
    let second = fake.read().await;
    reading(&second).await;
    assert_eq!(
        fake.sent(&mut seen),
        [BEGIN, SELECT, COMMIT, BEGIN, SELECT],
        "one read after another"
    );

    fake.session.cancel().await.unwrap();
    let mut second = second;
    within(second.finished()).await;
    assert_eq!(
        fake.sent(&mut seen),
        [COMMIT],
        "cancelled with no read waiting"
    );

    let run = fake.read().await;
    reading(&run).await;
    fake.session.clone().close().await.unwrap();
    assert_eq!(
        fake.sent(&mut seen),
        [BEGIN, SELECT, COMMIT],
        "the session closing"
    );
    assert_eq!(fake.server.open_results(), 0);
}

#[tokio::test(start_paused = true)]
async fn the_read_transaction_ends_after_the_idle_limit() {
    let limit = Some(2 * MINUTE);
    let idle = SessionOptions {
        idle_close: limit,
        ..options()
    };
    let fake = open_as(DbKind::Postgres, idle, false).await;
    fake.server.answer("select * from", rows(1_000));
    let mut run = fake.read().await;
    assert_eq!(
        within(run.finished()).await.state,
        RunState::Closed(CloseReason::IdleTimeout)
    );
    assert_eq!(fake.server.executed(), [BEGIN, SELECT, COMMIT]);

    // The idle rollback of the user's transaction comes after the savepoint is gone.
    let rollback = SessionOptions {
        idle_rollback: limit,
        ..options()
    };
    let fake = open_as(DbKind::Postgres, rollback, false).await;
    fake.server.answer("select * from", rows(1_000));
    fake.finish("begin").await;
    let mut seen = 0;
    fake.sent(&mut seen);
    let mut run = fake.read().await;
    within(run.finished()).await;
    let mut state = fake.session.transaction();
    within(state.wait_for(|state| state.ended.is_some()))
        .await
        .unwrap();
    assert_eq!(
        fake.sent(&mut seen),
        [SAVEPOINT, READ_ONLY, SELECT, BACK, RELEASE, "ROLLBACK"]
    );

    // With no transaction of the user's there is nothing to roll back.
    let fake = open_as(
        DbKind::Postgres,
        SessionOptions {
            idle_rollback: limit,
            ..options()
        },
        false,
    )
    .await;
    fake.server.answer("select * from", rows(1_000));
    let run = fake.read().await;
    reading(&run).await;
    tokio::time::sleep(30 * MINUTE).await;
    assert_eq!(run.status().borrow().state, RunState::Reading);
    assert_eq!(fake.server.executed(), [BEGIN, SELECT]);
}

/// `COMMIT` and `ROLLBACK` of the user reach their transaction, not the savepoint.
#[tokio::test(start_paused = true)]
async fn commit_and_rollback_close_the_result_first() {
    for commit in [true, false] {
        let fake = open(DbKind::Postgres).await;
        fake.server.answer("select * from", rows(1_000));
        fake.finish("begin").await;
        let run = fake.read().await;
        reading(&run).await;
        let mut seen = 0;
        fake.sent(&mut seen);
        let end = if commit {
            fake.session.commit().await.unwrap();
            COMMIT
        } else {
            fake.session.rollback().await.unwrap();
            "ROLLBACK"
        };
        assert_eq!(fake.sent(&mut seen), [BACK, RELEASE, end]);
        assert_eq!(fake.tx().status, TransactionStatus::Idle);
    }
}

#[tokio::test(start_paused = true)]
async fn an_error_leaves_the_users_transaction_open() {
    let fake = open(DbKind::Postgres).await;
    let missing = error("42703", "column \"x\" does not exist");
    fake.server
        .answer("select * from", FakeAnswer::Error(missing.clone()));
    let mut seen = 0;
    assert_eq!(
        fake.finish_table().await,
        RunState::Failed(Error::Database(missing.clone()))
    );
    assert_eq!(fake.sent(&mut seen), [BEGIN, SELECT, COMMIT]);
    assert_eq!(fake.tx().status, TransactionStatus::Idle);

    fake.finish("begin").await;
    fake.finish("update 1").await;
    fake.sent(&mut seen);
    assert_eq!(
        fake.finish_table().await,
        RunState::Failed(Error::Database(missing))
    );
    assert_eq!(
        fake.sent(&mut seen),
        [SAVEPOINT, READ_ONLY, SELECT, BACK, RELEASE]
    );
    assert_eq!(fake.tx().status, TransactionStatus::Active);
    assert_eq!(fake.finish("update 1").await, RunState::Done);
    fake.session.commit().await.unwrap();
    assert!(matches!(
        fake.tx().ended,
        Some(TransactionEnd::Committed { .. })
    ));
}

#[tokio::test(start_paused = true)]
async fn a_failed_transaction_gets_the_servers_error() {
    let fake = open(DbKind::Postgres).await;
    fake.finish("begin").await;
    fake.finish("nope").await;
    assert_eq!(fake.tx().status, TransactionStatus::Failed);
    let mut seen = 0;
    fake.sent(&mut seen);
    let state = fake.finish_table().await;
    assert!(
        matches!(&state, RunState::Failed(Error::Database(db)) if db.code.as_deref() == Some("25P02")),
        "{state:?}"
    );
    assert_eq!(fake.sent(&mut seen), [SELECT]);
    assert_eq!(fake.tx().status, TransactionStatus::Failed);
}

#[tokio::test(start_paused = true)]
async fn a_function_that_writes_is_refused() {
    for (kind, code) in [(DbKind::Postgres, "25006"), (DbKind::MySql, "1792")] {
        let refused = error(code, "cannot execute DELETE in a read-only transaction");
        let fake = open(kind).await;
        fake.server
            .answer("select * from", FakeAnswer::Error(refused.clone()));
        assert_eq!(
            fake.finish_table().await,
            RunState::Failed(Error::TableDataRefused(refused.clone())),
            "{kind:?}"
        );
        // The flag of the connection is what the user knows of there.
        let fake = open_as(kind, options(), true).await;
        fake.server
            .answer("select * from", FakeAnswer::Error(refused.clone()));
        assert_eq!(
            fake.finish_table().await,
            RunState::Failed(Error::ReadOnlyRefused(refused.clone()))
        );
        // A statement of the editor says what the server says.
        let fake = open(kind).await;
        fake.server
            .answer("select * from", FakeAnswer::Error(refused.clone()));
        assert_eq!(
            fake.finish("select * from t").await,
            RunState::Failed(Error::Database(refused))
        );
    }
}

#[tokio::test(start_paused = true)]
async fn text_that_does_not_fit_is_not_sent() {
    for kind in KINDS {
        let fake = open(kind).await;
        for (filter, order, field, problem) in [
            (
                "status = 'open'; delete from t",
                "",
                FilterField::Where,
                FilterProblemKind::EndsStatement,
            ),
            (
                "",
                "id for update",
                FilterField::OrderBy,
                FilterProblemKind::Clause("FOR".into()),
            ),
            (
                "1 = 1) into outfile '/tmp/x' -- ",
                "",
                FilterField::Where,
                FilterProblemKind::ParenthesisNotOpened,
            ),
        ] {
            let query = TableQuery {
                filter: filter.into(),
                order: order.into(),
                ..table()
            };
            match fake.session.table_data(&query).await.err() {
                Some(Error::Filter(found)) => {
                    assert_eq!((found.field, found.kind), (field, problem), "{kind:?}");
                }
                other => panic!("{kind:?} {filter:?} {order:?}: {other:?}"),
            }
        }
        assert!(fake.server.executed().is_empty(), "{kind:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_cancel_ends_the_read_transaction() {
    for in_transaction in [false, true] {
        let fake = open(DbKind::Postgres).await;
        fake.server
            .answer("select * from", FakeAnswer::Slow(60 * MINUTE));
        if in_transaction {
            fake.finish("begin").await;
        }
        let mut seen = 0;
        fake.sent(&mut seen);
        let mut run = fake.read().await;
        within(async {
            while fake.server.running() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        fake.session.cancel().await.unwrap();
        assert_eq!(within(run.finished()).await.state, RunState::Cancelled);
        let sent = fake.sent(&mut seen);
        if in_transaction {
            assert_eq!(sent, [SAVEPOINT, READ_ONLY, SELECT, BACK, RELEASE]);
            assert_eq!(fake.tx().status, TransactionStatus::Active);
        } else {
            assert_eq!(sent, [BEGIN, SELECT, COMMIT]);
            assert_eq!(fake.tx().status, TransactionStatus::Idle);
        }
        assert_eq!(fake.finish("select 1").await, RunState::Done);
    }
}

#[tokio::test(start_paused = true)]
async fn one_cancelled_in_the_queue_sends_nothing() {
    let fake = open(DbKind::Postgres).await;
    let mut busy = fake.session.run("sleep 60000").await.unwrap();
    let mut run = fake.read().await;
    within(async {
        while fake.server.running() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    fake.session.cancel().await.unwrap();
    assert_eq!(within(busy.finished()).await.state, RunState::Cancelled);
    assert_eq!(within(run.finished()).await.state, RunState::Cancelled);
    assert_eq!(fake.server.executed(), ["sleep 60000"]);
    assert!(!run.is_guarded());
}

/// The closing statement waits out a cancel on its way to the server.
#[tokio::test(start_paused = true)]
async fn the_end_waits_for_a_cancel_in_flight() {
    let fake = open(DbKind::Postgres).await;
    fake.server.set_cancel_delay(Duration::from_millis(50));
    fake.server
        .answer("select * from", FakeAnswer::Slow(60 * MINUTE));
    let mut run = fake.read().await;
    within(async {
        while fake.server.running() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    fake.session.cancel().await.unwrap();
    within(run.finished()).await;
    let journal = fake.server.journal();
    let at = |what: &str| journal.iter().position(|entry| entry == what).unwrap();
    assert!(at("cancel done") < at("execute COMMIT"), "{journal:?}");
}

#[tokio::test(start_paused = true)]
async fn a_lost_connection() {
    // While the server runs the SELECT.
    let fake = open(DbKind::Postgres).await;
    fake.server.answer("select * from", FakeAnswer::Lost);
    let state = fake.finish_table().await;
    assert!(
        matches!(state, RunState::Failed(Error::ConnectionLost { .. })),
        "{state:?}"
    );
    assert_eq!(fake.server.executed(), [BEGIN, SELECT]);

    // With a transaction of the user's open.
    let fake = open(DbKind::Postgres).await;
    fake.server.answer("select * from", FakeAnswer::Lost);
    fake.finish("begin").await;
    fake.finish("update 1").await;
    assert_eq!(
        fake.finish_table().await,
        RunState::Failed(Error::TransactionLost { statements: 1 })
    );
    assert_eq!(
        fake.tx().ended,
        Some(TransactionEnd::Lost { statements: 1 })
    );

    // Before the read transaction opens.
    let fake = open(DbKind::Postgres).await;
    fake.server.lose_connections();
    let state = fake.finish_table().await;
    assert!(
        matches!(state, RunState::Failed(Error::ConnectionLost { .. })),
        "{state:?}"
    );
    assert_eq!(fake.server.executed(), [BEGIN]);

    // As the read transaction ends: what was read stays, and what comes next is told.
    let fake = open(DbKind::Postgres).await;
    fake.server.answer("select * from", rows(1_000));
    let mut run = fake.read().await;
    reading(&run).await;
    fake.server.lose_connections();
    let state = fake.finish("select 1").await;
    assert!(
        matches!(state, RunState::Failed(Error::ConnectionLost { .. })),
        "{state:?}"
    );
    assert_eq!(
        within(run.finished()).await.state,
        RunState::Closed(CloseReason::NextStatement)
    );
    assert_eq!(run.buffer().len(), 200);
    assert_eq!(fake.server.executed(), [BEGIN, SELECT, COMMIT]);
    assert!(fake.session.table_data(&table()).await.is_err());
}

/// The savepoint is there but the server would not read only: nothing is read, and the user's
/// transaction is as it was.
#[tokio::test(start_paused = true)]
async fn a_read_only_mode_the_server_refuses() {
    let fake = open(DbKind::Postgres).await;
    fake.finish("begin").await;
    let mut seen = 0;
    fake.sent(&mut seen);
    fake.server.answer(
        READ_ONLY,
        FakeAnswer::Error(error(
            "57014",
            "canceling statement due to statement timeout",
        )),
    );
    let state = fake.finish_table().await;
    assert!(
        matches!(state, RunState::Failed(Error::Database(_))),
        "{state:?}"
    );
    assert_eq!(fake.sent(&mut seen), [SAVEPOINT, READ_ONLY, BACK, RELEASE]);
    assert_eq!(fake.tx().status, TransactionStatus::Active);
    assert_eq!(fake.tx().statements, 0);
}

/// The rows a sink was given.
struct Collect(Arc<Mutex<usize>>);

impl RowSink for Collect {
    fn begin(&mut self, _: &[Column]) -> io::Result<()> {
        Ok(())
    }

    fn rows(&mut self, rows: &[Row]) -> io::Result<()> {
        *self.0.lock().unwrap() += rows.len();
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Fake {
    async fn export(&self, query: &TableQuery) -> (Result<u64, ExportError>, usize) {
        let written = Arc::new(Mutex::new(0));
        let sink = Box::new(Collect(Arc::clone(&written)));
        let result = within(self.session.export_table(query, sink)).await;
        let written = *written.lock().unwrap();
        (result.map(|summary| summary.rows), written)
    }
}

/// Table data written again to a file is read as Data reads it: in the engine's read-only
/// transaction where the server has one, which ends with the export, and nothing counted.
#[tokio::test(start_paused = true)]
async fn an_export_of_table_data_is_read_the_same_way() {
    for (kind, around) in [
        (DbKind::Postgres, Some(BEGIN)),
        (DbKind::MySql, Some(START)),
        (DbKind::Sqlite, None),
        (DbKind::SqlServer, None),
    ] {
        let fake = open(kind).await;
        let before = fake.tx();
        let (result, written) = fake.export(&table()).await;
        assert_eq!(result.unwrap(), 3, "{kind:?}");
        assert_eq!(written, 3, "{kind:?}");
        let select = fake.select();
        let expected: Vec<&str> = match around {
            Some(open) => vec![open, &select, COMMIT],
            None => vec![&select],
        };
        assert_eq!(fake.server.executed(), expected, "{kind:?}");
        assert_eq!(fake.tx(), before, "{kind:?}");

        // An export of a statement of the editor is not guarded.
        let mut seen = fake.server.executed().len();
        let sink = Box::new(Collect(Arc::new(Mutex::new(0))));
        within(fake.session.export(&select, sink)).await.unwrap();
        assert_eq!(fake.sent(&mut seen), [select.as_str()], "{kind:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_export_inside_the_users_transaction() {
    for kind in KINDS {
        let fake = open(kind).await;
        let mut seen = 0;
        let begin = match kind {
            DbKind::SqlServer => "begin transaction",
            _ => "begin",
        };
        fake.finish(begin).await;
        fake.finish("update 1").await;
        fake.sent(&mut seen);
        let (result, _) = fake.export(&table()).await;
        assert_eq!(result.unwrap(), 3, "{kind:?}");
        let select = fake.select();
        let expected = if kind == DbKind::Postgres {
            vec![SAVEPOINT, READ_ONLY, &select, BACK, RELEASE]
        } else {
            vec![select.as_str()]
        };
        assert_eq!(fake.sent(&mut seen), expected, "{kind:?}");
        assert_eq!(fake.tx().status, TransactionStatus::Active, "{kind:?}");
        fake.session.rollback().await.unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn an_export_of_a_function_that_writes_is_refused() {
    for (kind, code) in [(DbKind::Postgres, "25006"), (DbKind::MySql, "1792")] {
        let refused = error(code, "cannot execute DELETE in a read-only transaction");
        let fake = open(kind).await;
        fake.server
            .answer("select * from", FakeAnswer::Error(refused.clone()));
        let (result, written) = fake.export(&table()).await;
        match result {
            Err(ExportError::Query(Error::TableDataRefused(db))) => assert_eq!(db, refused),
            other => panic!("{kind:?}: {other:?}"),
        }
        assert_eq!(written, 0, "{kind:?}");
        assert!(!fake.tx().is_open(), "{kind:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_export_of_text_that_does_not_fit_sends_nothing() {
    for kind in KINDS {
        let fake = open(kind).await;
        for (filter, order, field) in [
            ("status = 'open'; delete from t", "", FilterField::Where),
            ("", "id limit 10", FilterField::OrderBy),
        ] {
            let query = TableQuery {
                filter: filter.into(),
                order: order.into(),
                ..table()
            };
            match fake.export(&query).await.0 {
                Err(ExportError::Query(Error::Filter(found))) => {
                    assert_eq!(found.field, field, "{kind:?}")
                }
                other => panic!("{kind:?} {filter:?} {order:?}: {other:?}"),
            }
        }
        // The read-only flag of the connection holds as for every export.
        let fake = open_as(kind, options(), true).await;
        let (result, _) = fake.export(&table()).await;
        assert_eq!(result.unwrap(), 3, "{kind:?}");
        assert!(
            fake.server
                .executed()
                .iter()
                .any(|sql| sql == &fake.select()),
            "{kind:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_read_goes_on_in_the_room_of_the_one_it_replaces() {
    let settings = Settings {
        memory_cap: 40_000,
        ..Settings::default()
    };
    let fake = open_with(DbKind::Postgres, options(), false, settings).await;
    fake.server.answer("select * from", rows(3_000));
    let mut shown = fake.read().await;
    shown.load_all();
    let full = within(shown.finished()).await;
    assert_eq!(full.state, RunState::CapReached(MemoryCap::Session));

    let mut beside = fake.read().await;
    beside.load_all();
    let stopped = within(beside.finished()).await;
    assert_eq!(stopped.state, full.state);
    assert!(stopped.loaded < full.loaded, "both stay");
    drop(beside);

    let mut next = fake
        .session
        .table_data_instead(&table(), Some(shown.buffer()))
        .await
        .unwrap();
    reading(&next).await;
    drop(shown);
    next.load_all();
    let again = within(next.finished()).await;
    assert_eq!((again.state, again.loaded), (full.state, full.loaded));
}
