//! The tests every driver must pass against its real database.
//!
//! A driver's integration tests describe their database with a [`Target`], then generate one
//! `#[tokio::test]` per case with [`conformance_tests!`](crate::conformance_tests):
//!
//! ```text
//! qd_driver::conformance_tests!(PostgresTarget::from_env());
//! ```
//!
//! The calling crate needs `tokio` as a dev-dependency. The metadata cases are in [`meta`], the
//! 1,000-table measurement in [`scale`], read-only sessions, read-only accounts, transaction status
//! and column origins in [`safety`], `Session::insert_rows` in [`insert`], the same table in
//! another namespace in [`copy`], `Session::check` in [`check`].

pub mod check;
pub mod copy;
pub mod insert;
pub mod meta;
pub mod safety;
pub mod scale;
pub mod wide;

use std::future::Future;
use std::time::{Duration, Instant};

use qd_core::{ConnectionConfig, Error, Result, Row, ServerInfo, Value};
use secrecy::SecretString;

use crate::time_limit::on_this_cpu;
use crate::{BoxFuture, Driver, Outcome, Session};

/// The limits every driver keeps: a cancel within a second, a close and the next statement within
/// 200 ms.
pub const CANCEL_WITHIN: Duration = Duration::from_secs(1);
pub const CLOSE_AND_NEXT_WITHIN: Duration = Duration::from_millis(200);
/// [`CLOSE_AND_NEXT_WITHIN`] behind an SSH tunnel: a driver that stops a result with a second
/// connection opens it over a new channel of the tunnel.
pub const CLOSE_AND_NEXT_THROUGH_TUNNEL: Duration = CANCEL_WITHIN;
/// No single case may hang a test run.
pub const CASE_TIMEOUT: Duration = Duration::from_secs(60);

pub trait Target: Send + Sync {
    fn driver(&self) -> &dyn Driver;

    fn config(&self) -> ConnectionConfig;

    fn secret(&self) -> Option<SecretString> {
        None
    }

    /// True when the target reaches its server through an SSH tunnel.
    fn through_tunnel(&self) -> bool {
        false
    }

    /// One integer column holding 1, 2, … `n`, in that order.
    fn select_rows(&self, n: u64) -> String;

    /// Statements that leave exactly three rows in a table only this session sees, and a
    /// statement that updates all three.
    fn update_three_rows(&self) -> (Vec<String>, String);

    fn syntax_error(&self) -> String {
        "selec 1".to_owned()
    }

    /// Runs for 30 seconds or more unless cancelled.
    fn slow_query(&self) -> String;

    /// One row, one column of a type the driver has no decoder for. `None` when the database
    /// has no such type (SQLite).
    fn unknown_type(&self) -> Option<String>;

    /// How many copies of [`slow_query`](Target::slow_query) the server runs right now, seen
    /// from another connection (`pg_stat_activity`, `processlist`). `None` when the driver
    /// cannot tell; the cancel case then relies on when the query returns.
    fn running_slow_queries(&self) -> BoxFuture<'_, Result<Option<usize>>> {
        Box::pin(async { Ok(None) })
    }

    /// The read-only cases for the server a session reports. `None` while the driver opens no
    /// read-only sessions: it must then refuse `ConnectionConfig::read_only` with
    /// [`Error::Unsupported`].
    fn read_only(&self, _server: &ServerInfo) -> Option<safety::ReadOnly> {
        None
    }

    /// True where the server has no read-only mode for a session and the driver takes
    /// `ConnectionConfig::read_only` anyway, so only `qd-sql` guards it (SQL Server).
    /// [`Target::read_only`] is then `None`.
    fn read_only_by_statement(&self) -> bool {
        false
    }

    /// A read-only account, for the server a session reports. `None` where the database has no
    /// accounts (SQLite).
    fn read_only_account(&self, _server: &ServerInfo) -> Option<safety::ReadOnlyAccount> {
        None
    }

    /// `None` while the driver reports no `Session::transaction_status`.
    fn transactions(&self) -> Option<safety::Transactions> {
        None
    }

    /// `None` while the driver reports no `Column::origin`.
    fn origins(&self) -> Option<safety::Origins> {
        None
    }

    /// The table `Session::insert_rows` writes to. `None` skips the case: the fake driver keeps
    /// no rows.
    fn inserts(&self) -> Option<insert::Inserts> {
        Some(insert::Inserts::temporary())
    }

    /// The statements `Session::check` is tried with, for the server a session reports. `None`
    /// skips the case.
    fn checks(&self, _server: &ServerInfo) -> Option<check::Checks> {
        None
    }
}

/// Generates one `#[tokio::test]` per conformance case, in a module named `conformance`. The
/// expression is evaluated once per test. An attribute before it goes on every test, e.g.
/// `#[ignore = "version matrix"]` for a server that is not always running.
#[macro_export]
macro_rules! conformance_tests {
    (#[$attr:meta] $target:expr) => {
        $crate::conformance_tests!(@all [#[$attr]] $target);
    };
    ($target:expr) => {
        $crate::conformance_tests!(@all [] $target);
    };
    (@all $attrs:tt $target:expr) => {
        $crate::conformance_tests!(@cases $attrs $target;
            connects
            reads_in_batches
            command_reports_rows_affected
            syntax_error_keeps_session
            cancel_stops_slow_query
            close_mid_result_frees_session
            drop_without_close_keeps_session
            unknown_type_is_other
            read_only_sessions
            read_only_accounts
            transaction_status_follows_statements
            columns_report_their_origin
            insert_rows_keeps_text_and_nulls
            check_reads_without_running
        );
    };
    (@cases $attrs:tt $target:expr; $($case:ident)*) => {
        mod conformance {
            #[allow(unused_imports)]
            use super::*;
            $(
                $crate::conformance_tests!(@case $attrs $target; $case);
            )*
        }
    };
    (@case [$($attr:tt)*] $target:expr; $case:ident) => {
        $($attr)*
        #[::tokio::test(flavor = "multi_thread")]
        async fn $case() {
            let target = $target;
            $crate::conformance::run($crate::conformance::$case(&target)).await;
        }
    };
}

pub use check::check_reads_without_running;
pub use insert::insert_rows_keeps_text_and_nulls;
pub use safety::{
    columns_report_their_origin, read_only_accounts, read_only_sessions,
    transaction_status_follows_statements,
};

pub async fn run(case: impl Future<Output = ()>) {
    tokio::time::timeout(CASE_TIMEOUT, case)
        .await
        .expect("conformance case timed out");
}

/// Connects, reports product and version, closes cleanly.
pub async fn connects(target: &dyn Target) {
    let session = connect(target).await;
    let server = session.server();
    assert!(!server.product.is_empty(), "ServerInfo::product is empty");
    assert!(!server.version.is_empty(), "ServerInfo::version is empty");
    session.close().await.expect("close");
}

/// Batches never exceed `max_rows`, only the last one is empty, every row arrives in order.
pub async fn reads_in_batches(target: &dyn Target) {
    const ROWS: u64 = 2_500;
    const MAX: usize = 1_000;
    let mut session = connect(target).await;
    let sql = target.select_rows(ROWS);
    let mut execution = session.execute(&sql).await.expect("execute");
    match execution.outcome() {
        Outcome::Rows { columns } => assert_eq!(columns.len(), 1, "one column expected"),
        other => panic!("expected rows, got {other:?}"),
    }
    assert!(
        !execution.may_have_more_results(),
        "a SELECT returns one result set"
    );
    let mut values = Vec::new();
    loop {
        let batch = execution.next_batch(MAX).await.expect("next_batch");
        assert!(batch.len() <= MAX, "batch of {} over {MAX}", batch.len());
        if batch.is_empty() {
            break;
        }
        values.extend(batch.iter().map(integer));
    }
    assert_eq!(values, (1..=ROWS as i64).collect::<Vec<_>>());
    assert!(
        execution
            .next_batch(MAX)
            .await
            .expect("next_batch")
            .is_empty(),
        "a finished result set must stay empty"
    );
    assert!(!execution.next_result().await.expect("next_result"));
    assert!(!execution.may_have_more_results());
    execution.close().await.expect("close");
}

/// `UPDATE` reports how many rows it changed, and has no rows to read.
pub async fn command_reports_rows_affected(target: &dyn Target) {
    let mut session = connect(target).await;
    let (setup, update) = target.update_three_rows();
    for sql in &setup {
        read_all(session.as_mut(), sql).await;
    }
    let mut execution = session.execute(&update).await.expect("execute update");
    match execution.outcome() {
        Outcome::Command { rows_affected, .. } => assert_eq!(*rows_affected, Some(3)),
        other => panic!("expected a command result, got {other:?}"),
    }
    assert!(
        execution
            .next_batch(100)
            .await
            .expect("next_batch")
            .is_empty()
    );
    execution.close().await.expect("close");
}

/// A syntax error is a `Database` error with a code, from `execute` or the first batch, and
/// the session runs the next statement.
pub async fn syntax_error_keeps_session(target: &dyn Target) {
    let mut session = connect(target).await;
    let sql = target.syntax_error();
    let error = match session.execute(&sql).await {
        Err(error) => error,
        Ok(mut execution) => {
            let error = execution
                .next_batch(100)
                .await
                .expect_err("a syntax error must fail");
            execution.close().await.expect("close");
            error
        }
    };
    match error {
        Error::Database(db) => assert!(db.code.is_some(), "no error code in {db:?}"),
        other => panic!("expected a database error, got {other:?}"),
    }
    assert_eq!(select_count(session.as_mut(), target, 1).await, 1);
}

/// A cancel stops a running query on the server within [`CANCEL_WITHIN`], and the session
/// stays usable.
pub async fn cancel_stops_slow_query(target: &dyn Target) {
    let mut session = connect(target).await;
    let canceller = session.canceller();
    let sql = target.slow_query();

    let run = async {
        let result = async {
            let mut execution = session.execute(&sql).await?;
            let read = async {
                while !execution.next_batch(100).await?.is_empty() {}
                Ok::<_, Error>(())
            }
            .await;
            execution.close().await?;
            read
        }
        .await;
        (result, Instant::now())
    };
    let cancel = async {
        tokio::time::sleep(CANCEL_WITHIN).await;
        if let Some(running) = target.running_slow_queries().await.expect("count") {
            assert_eq!(running, 1, "the slow query is not running on the server");
        }
        // Taken before the request goes out: MySQL may end the query and answer it before
        // `KILL QUERY` itself returns.
        let sent = Instant::now();
        canceller.cancel().await.expect("cancel");
        sent
    };
    let ((result, finished), cancelled) = tokio::join!(run, cancel);

    assert!(
        matches!(result, Ok(()) | Err(Error::Cancelled)),
        "expected Ok or Cancelled after a cancel, got {result:?}"
    );
    assert!(
        finished >= cancelled,
        "the slow query ended before the cancel was sent"
    );
    assert!(
        finished - cancelled < CANCEL_WITHIN,
        "the query returned {:?} after the cancel was sent",
        finished - cancelled
    );
    if target
        .running_slow_queries()
        .await
        .expect("count")
        .is_some()
    {
        let deadline = cancelled + CANCEL_WITHIN;
        while target.running_slow_queries().await.expect("count") != Some(0) {
            assert!(Instant::now() < deadline, "the server still runs the query");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    assert_eq!(select_count(session.as_mut(), target, 1).await, 1);
}

/// After reading 1,000 of 1,000,000 rows, `close()` plus the next statement take less than
/// [`CLOSE_AND_NEXT_WITHIN`], or [`CLOSE_AND_NEXT_THROUGH_TUNNEL`] through a tunnel.
pub async fn close_mid_result_frees_session(target: &dyn Target) {
    let mut session = connect(target).await;
    let sql = target.select_rows(1_000_000);
    let mut execution = session.execute(&sql).await.expect("execute");
    let mut read = 0;
    while read < 1_000 {
        let batch = execution
            .next_batch(1_000 - read)
            .await
            .expect("next_batch");
        assert!(!batch.is_empty(), "result ended early");
        read += batch.len();
    }
    let started = Instant::now();
    execution.close().await.expect("close");
    drop(execution);
    assert_eq!(select_count(session.as_mut(), target, 1).await, 1);
    let took = started.elapsed();
    let within = on_this_cpu(if target.through_tunnel() {
        CLOSE_AND_NEXT_THROUGH_TUNNEL
    } else {
        CLOSE_AND_NEXT_WITHIN
    });
    assert!(
        took < within,
        "close and the next statement took {took:?}, over {within:?}"
    );
}

/// An `Execution` dropped without `close()` still leaves the session usable (it may be slow).
pub async fn drop_without_close_keeps_session(target: &dyn Target) {
    let mut session = connect(target).await;
    let sql = target.select_rows(10_000);
    let mut execution = session.execute(&sql).await.expect("execute");
    assert!(
        !execution
            .next_batch(100)
            .await
            .expect("next_batch")
            .is_empty()
    );
    drop(execution);
    assert_eq!(select_count(session.as_mut(), target, 3).await, 3);
}

/// A type with no decoder comes back as `Value::Other`, never as an error.
pub async fn unknown_type_is_other(target: &dyn Target) {
    let Some(sql) = target.unknown_type() else {
        return;
    };
    let mut session = connect(target).await;
    let rows = read_all(session.as_mut(), &sql).await;
    assert_eq!(rows.len(), 1, "one row expected");
    match rows[0].as_slice() {
        [Value::Other(other)] => assert!(!other.type_name.is_empty()),
        other => panic!("expected one Value::Other, got {other:?}"),
    }
}

async fn connect(target: &dyn Target) -> Box<dyn Session> {
    let config = target.config();
    let secret = target.secret();
    target
        .driver()
        .connect(&config, secret.as_ref())
        .await
        .unwrap_or_else(|error| panic!("connect: {error}"))
}

async fn read_all(session: &mut dyn Session, sql: &str) -> Vec<Row> {
    let mut execution = session
        .execute(sql)
        .await
        .unwrap_or_else(|error| panic!("execute: {error}"));
    let mut rows = Vec::new();
    loop {
        let batch = execution.next_batch(1_000).await.expect("next_batch");
        if batch.is_empty() {
            break;
        }
        rows.extend(batch);
    }
    execution.close().await.expect("close");
    rows
}

async fn select_count(session: &mut dyn Session, target: &dyn Target, n: u64) -> usize {
    read_all(session, &target.select_rows(n)).await.len()
}

fn integer(row: &Row) -> i64 {
    match row.as_slice() {
        [Value::Int(n)] => *n,
        [Value::UInt(n)] => i64::try_from(*n).expect("integer fits i64"),
        other => panic!("expected one integer, got {other:?}"),
    }
}
