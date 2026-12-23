//! The check before sending, manual commit, idle rollback and a transaction lost with its
//! connection, against the fake driver on tokio's paused clock.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use qd_core::{Column, ConnectionConfig, DbKind, Error, Row, TransactionStatus};
use qd_driver::testing::{FakeDriver, FakeServer};
use qd_engine::{
    Check, CloseReason, Engine, ExportError, OnError, RowSink, Run, RunState, Secrets,
    SessionHandle, SessionOptions, Settings, TransactionEnd, TransactionState,
};
use tokio::time::{Instant, sleep, timeout};

const MINUTE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Default)]
struct Options {
    read_only: bool,
    confirm: bool,
    manual_commit: bool,
    idle_rollback: Option<Duration>,
}

async fn open_as(kind: DbKind, options: Options) -> (SessionHandle, Arc<FakeServer>) {
    let driver = FakeDriver::new(kind);
    let server = driver.server();
    let engine = Engine::new(vec![Box::new(driver)], Settings::default());
    let mut config = ConnectionConfig::new(kind);
    config.read_only = options.read_only;
    let session_options = SessionOptions {
        idle_close: None,
        confirm: options.confirm,
        manual_commit: options.manual_commit,
        idle_rollback: options.idle_rollback,
    };
    let session = engine
        .open(&config, &Secrets::default(), session_options)
        .await
        .unwrap();
    (session, server)
}

async fn open(options: Options) -> (SessionHandle, Arc<FakeServer>) {
    open_as(DbKind::Postgres, options).await
}

fn manual() -> Options {
    Options {
        manual_commit: true,
        ..Options::default()
    }
}

/// On the paused clock a wait that never ends would hang the test; this one fails instead.
async fn within<T>(future: impl Future<Output = T>) -> T {
    timeout(24 * 60 * MINUTE, future)
        .await
        .expect("waited a day on the paused clock")
}

/// Runs `sql` to its end and gives the final state.
async fn finish(session: &SessionHandle, sql: &str) -> RunState {
    let mut run = session.run(sql).await.unwrap();
    run.load_all();
    within(run.finished()).await.state
}

async fn run_all(script: &mut qd_engine::Script) {
    while let Some(next) = within(script.next()).await {
        let mut run = next.unwrap();
        run.load_all();
        within(run.finished()).await;
    }
}

async fn reading(run: &Run, done: impl Fn(&qd_engine::RunStatus) -> bool) -> qd_engine::RunStatus {
    within(run.status().wait_for(|status| done(status)))
        .await
        .unwrap()
        .clone()
}

fn tx(session: &SessionHandle) -> TransactionState {
    session.transaction().borrow().clone()
}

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

#[tokio::test(start_paused = true)]
async fn a_read_only_connection_sends_only_reads() {
    let (session, server) = open(Options {
        read_only: true,
        ..Options::default()
    })
    .await;
    let blocked = |line: usize, verb: &str, turns_off: bool| Error::ReadOnly {
        line,
        verb: verb.into(),
        turns_off,
    };
    assert_eq!(
        session.run("update 1").await.err(),
        Some(blocked(1, "UPDATE", false))
    );
    assert_eq!(
        session.run("rows 5").await.err(),
        Some(blocked(1, "ROWS", false)),
        "a statement qd-sql does not know is not a read"
    );
    assert_eq!(
        session
            .run("set default_transaction_read_only = off")
            .await
            .err(),
        Some(blocked(1, "SET", true))
    );
    let export = session.export("delete from t", Box::new(Discard)).await;
    assert!(matches!(
        export,
        Err(ExportError::Query(Error::ReadOnly { .. }))
    ));
    assert!(server.executed().is_empty());

    assert_eq!(finish(&session, "select 1").await, RunState::Done);
    assert!(matches!(session.check("select 1"), Check::Ok));
    match session.check("select 1;\n\ninsert into t") {
        Check::Blocked(blocked) => assert_eq!((blocked.line, blocked.verb.as_str()), (3, "INSERT")),
        other => panic!("expected a block, got {other:?}"),
    }
    assert_eq!(server.executed(), ["select 1"]);
}

#[tokio::test(start_paused = true)]
async fn a_script_with_one_write_runs_nothing_on_a_read_only_connection() {
    let (session, server) = open(Options {
        read_only: true,
        ..Options::default()
    })
    .await;
    let text = "select 1;\nselect 1;\n/* then */ insert into t;\nselect 1";
    let mut script = session.script(text, OnError::Continue);
    let first = script.next().await.unwrap();
    assert_eq!(
        first.err(),
        Some(Error::ReadOnly {
            line: 3,
            verb: "INSERT".into(),
            turns_off: false
        })
    );
    assert_eq!(script.started(), 3, "the statement refused");
    assert!(script.next().await.is_none());
    let mut export = session.script(text, OnError::Continue);
    assert!(matches!(
        export.next_export(Box::new(Discard)).await,
        Some(Err(ExportError::Query(Error::ReadOnly { line: 3, .. })))
    ));
    assert!(server.executed().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_server_refusing_a_write_says_the_connection_is_read_only() {
    let (session, _server) = open(Options {
        read_only: true,
        ..Options::default()
    })
    .await;
    let RunState::Failed(error) = finish(&session, "select nextval").await else {
        panic!("expected the server to refuse");
    };
    assert!(matches!(error, Error::ReadOnlyRefused(_)));
    assert_eq!(
        error.to_string(),
        "cannot execute nextval() in a read-only transaction (25006)\n\
         This connection is read-only in querydo."
    );

    let (writable, _server) = open(Options::default()).await;
    assert_eq!(finish(&writable, "select nextval").await, RunState::Done);
}

#[tokio::test(start_paused = true)]
async fn dangerous_statements_run_only_once_confirmed() {
    let (session, server) = open(Options {
        confirm: true,
        ..Options::default()
    })
    .await;
    assert_eq!(
        session.run("drop table t").await.err(),
        Some(Error::NeedsConfirm {
            line: 1,
            verb: "DROP".into()
        })
    );
    assert!(matches!(
        session.export("truncate t", Box::new(Discard)).await,
        Err(ExportError::Query(Error::NeedsConfirm { .. }))
    ));
    assert!(server.executed().is_empty());
    assert_eq!(
        finish(&session, "delete from t where id = 1").await,
        RunState::Done
    );

    let Check::NeedsConfirm(confirm) = session.check("drop table t") else {
        panic!("expected a confirmation");
    };
    assert_eq!(confirm.dangers().len(), 1);
    let mut run = session.run_confirmed(confirm).await.unwrap();
    assert_eq!(within(run.finished()).await.state, RunState::Done);
    assert_eq!(
        server.executed(),
        ["delete from t where id = 1", "drop table t"]
    );

    let (asks_nothing, server) = open(Options::default()).await;
    assert_eq!(finish(&asks_nothing, "drop table t").await, RunState::Done);
    assert_eq!(server.executed(), ["drop table t"]);
}

#[tokio::test(start_paused = true)]
async fn a_script_asks_once_before_its_first_statement() {
    let (session, server) = open(Options {
        confirm: true,
        ..Options::default()
    })
    .await;
    let text = "rows 1;\ndelete from a;\nrows 2;\ndrop table b";
    let mut script = session.script(text, OnError::Stop);
    assert_eq!(
        script.next().await.unwrap().err(),
        Some(Error::NeedsConfirm {
            line: 2,
            verb: "DELETE".into()
        })
    );
    assert!(script.next().await.is_none());
    assert!(server.executed().is_empty());

    let Check::NeedsConfirm(confirm) = session.check(text) else {
        panic!("expected a confirmation");
    };
    let lines: Vec<usize> = confirm.dangers().iter().map(|d| d.line).collect();
    assert_eq!((lines, confirm.statements()), (vec![2, 4], 4));
    let mut script = session.script_confirmed(confirm, OnError::Stop);
    run_all(&mut script).await;
    assert_eq!(
        server.executed(),
        ["rows 1", "delete from a", "rows 2", "drop table b"]
    );
}

/// A yes answers only the question: the read-only flag of the session still applies, even to
/// a `Confirm` made on another session.
#[tokio::test(start_paused = true)]
async fn a_confirmation_does_not_pass_the_read_only_flag() {
    let (asks, _) = open(Options {
        confirm: true,
        ..Options::default()
    })
    .await;
    let (flagged, server) = open(Options {
        read_only: true,
        confirm: true,
        ..Options::default()
    })
    .await;
    let text = "select 1;\ndrop table b";
    let confirm = || match asks.check(text) {
        Check::NeedsConfirm(confirm) => confirm,
        other => panic!("expected a confirmation, got {other:?}"),
    };
    let blocked = Some(Error::ReadOnly {
        line: 2,
        verb: "DROP".into(),
        turns_off: false,
    });
    assert_eq!(flagged.run_confirmed(confirm()).await.err(), blocked);
    let mut script = flagged.script_confirmed(confirm(), OnError::Stop);
    assert_eq!(within(script.next()).await.unwrap().err(), blocked);
    assert_eq!(script.started(), 2);
    assert!(within(script.next()).await.is_none());
    assert!(server.executed().is_empty());
}

#[tokio::test(start_paused = true)]
async fn manual_commit_begins_before_the_first_statement_only() {
    let (session, server) = open(manual()).await;
    assert!(tx(&session).manual_commit);
    finish(&session, "rows 2").await;
    finish(&session, "update 3").await;
    let state = tx(&session);
    assert_eq!(
        (state.status, state.statements),
        (TransactionStatus::Active, 2)
    );
    session.commit().await.unwrap();
    assert_eq!(
        tx(&session).ended,
        Some(TransactionEnd::Committed { statements: 2 })
    );
    finish(&session, "vacuum").await;
    finish(&session, "begin").await;
    finish(&session, "rows 1").await;
    session.rollback().await.unwrap();
    assert_eq!(
        server.executed(),
        [
            "BEGIN", "rows 2", "update 3", "COMMIT", "vacuum", "begin", "rows 1", "ROLLBACK"
        ]
    );
    assert_eq!(
        tx(&session).ended,
        Some(TransactionEnd::RolledBack { statements: 1 })
    );

    let before = server.executed().len();
    session.commit().await.unwrap();
    session.rollback().await.unwrap();
    assert_eq!(
        server.executed().len(),
        before,
        "nothing open, nothing sent"
    );
}

#[tokio::test(start_paused = true)]
async fn a_script_and_an_export_open_the_transaction_too() {
    let (session, server) = open(manual()).await;
    let mut script = session.script("rows 1;\nrows 2", OnError::Stop);
    run_all(&mut script).await;
    session.commit().await.unwrap();
    session.export("rows 3", Box::new(Discard)).await.unwrap();
    assert_eq!(
        server.executed(),
        ["BEGIN", "rows 1", "rows 2", "COMMIT", "BEGIN", "rows 3"]
    );
    assert_eq!(tx(&session).statements, 1);
}

#[tokio::test(start_paused = true)]
async fn commit_of_a_failed_transaction_rolls_it_back() {
    let (session, server) = open(manual()).await;
    finish(&session, "update 1").await;
    assert!(matches!(
        finish(&session, "selec 1").await,
        RunState::Failed(_)
    ));
    assert!(matches!(
        finish(&session, "rows 1").await,
        RunState::Failed(_)
    ));
    let state = tx(&session);
    assert_eq!(
        (state.status, state.statements),
        (TransactionStatus::Failed, 3)
    );
    session.commit().await.unwrap();
    let state = tx(&session);
    assert_eq!(state.status, TransactionStatus::Idle);
    assert_eq!(
        state.ended,
        Some(TransactionEnd::CommitRolledBack { statements: 3 })
    );
    assert_eq!(server.executed().last().unwrap(), "COMMIT");
}

#[tokio::test(start_paused = true)]
async fn switching_modes_waits_for_the_open_transaction() {
    let (session, server) = open(manual()).await;
    finish(&session, "rows 1").await;
    assert_eq!(
        session.set_manual_commit(false).await,
        Err(Error::TransactionOpen { statements: 1 })
    );
    session.commit().await.unwrap();
    session.set_manual_commit(false).await.unwrap();
    assert!(!tx(&session).manual_commit);
    finish(&session, "rows 1").await;
    assert_eq!(server.executed(), ["BEGIN", "rows 1", "COMMIT", "rows 1"]);
    session.set_manual_commit(true).await.unwrap();
    finish(&session, "rows 1").await;
    assert_eq!(server.executed()[4..], ["BEGIN", "rows 1"]);
}

#[tokio::test(start_paused = true)]
async fn mysql_turns_autocommit_off_and_reports_implicit_commits() {
    let (session, server) = open_as(DbKind::MySql, manual()).await;
    assert_eq!(server.executed(), ["SET autocommit = 0"]);
    finish(&session, "rows 1").await;
    finish(&session, "update 2").await;
    assert_eq!(tx(&session).statements, 2);
    finish(&session, "create table t").await;
    assert_eq!(
        tx(&session).ended,
        Some(TransactionEnd::ImplicitCommit {
            statements: 2,
            verb: "CREATE".into()
        })
    );
    session.set_manual_commit(false).await.unwrap();
    finish(&session, "rows 1").await;
    assert_eq!(tx(&session).status, TransactionStatus::Idle);
    assert_eq!(
        server.executed(),
        [
            "SET autocommit = 0",
            "rows 1",
            "update 2",
            "create table t",
            "SET autocommit = 1",
            "rows 1"
        ]
    );
}

/// SQL Server opens the transaction itself at the first statement once implicit transactions
/// are on: the engine sends no `BEGIN`, which would open a second one inside it.
#[tokio::test(start_paused = true)]
async fn sql_server_turns_implicit_transactions_on() {
    let (session, server) = open_as(DbKind::SqlServer, manual()).await;
    assert_eq!(server.executed(), ["SET IMPLICIT_TRANSACTIONS ON"]);
    finish(&session, "rows 1").await;
    finish(&session, "update 2").await;
    let state = tx(&session);
    assert_eq!(
        (state.status, state.statements),
        (TransactionStatus::Active, 2)
    );
    assert_eq!(
        session.set_manual_commit(false).await,
        Err(Error::TransactionOpen { statements: 2 })
    );
    session.commit().await.unwrap();
    assert_eq!(
        tx(&session).ended,
        Some(TransactionEnd::Committed { statements: 2 })
    );
    session.set_manual_commit(true).await.unwrap();
    session.set_manual_commit(false).await.unwrap();
    session.set_manual_commit(false).await.unwrap();
    finish(&session, "rows 1").await;
    assert_eq!(tx(&session).status, TransactionStatus::Idle);
    assert_eq!(
        server.executed(),
        [
            "SET IMPLICIT_TRANSACTIONS ON",
            "rows 1",
            "update 2",
            "COMMIT",
            "SET IMPLICIT_TRANSACTIONS OFF",
            "rows 1"
        ]
    );
}

/// `GO 3` asks for the batch above it three times; the engine sends nothing of the text, run at
/// once or as a script. A bare `GO` only separates batches.
#[tokio::test(start_paused = true)]
async fn a_repeated_batch_sends_nothing() {
    let (session, server) = open_as(
        DbKind::SqlServer,
        Options {
            confirm: true,
            ..Options::default()
        },
    )
    .await;
    let text = "rows 1\nGO\nupdate 2\n  go 3\nrows 3\nGO 2";
    let refused = Error::Unsupported(
        "`go 3` on line 4 repeats a batch; querydo sends each batch once, so nothing was sent"
            .into(),
    );
    assert_eq!(session.run(text).await.err(), Some(refused.clone()));

    let mut script = session.script(text, OnError::Continue);
    assert_eq!(script.statements().len(), 3);
    match within(script.next()).await {
        Some(Err(error)) => assert_eq!(error, refused),
        other => panic!("expected the refusal, got {:?}", other.map(|r| r.err())),
    }
    assert_eq!(script.started(), 2, "it stops at the batch `go 3` repeats");
    assert!(within(script.next()).await.is_none());

    let Check::NeedsConfirm(confirm) = session.check("drop table t\nGO 2") else {
        panic!("a DROP asks first");
    };
    assert!(matches!(
        session.run_confirmed(confirm).await,
        Err(Error::Unsupported(_))
    ));
    assert!(server.executed().is_empty(), "{:?}", server.executed());

    let mut script = session.script("rows 1\nGO\nrows 2\ngo", OnError::Stop);
    run_all(&mut script).await;
    assert_eq!(server.executed(), ["rows 1", "rows 2"]);
}

#[tokio::test(start_paused = true)]
async fn a_forgotten_transaction_rolls_back() {
    let (session, server) = open(Options {
        idle_rollback: Some(5 * MINUTE),
        ..manual()
    })
    .await;
    finish(&session, "update 1").await;
    let opened = Instant::now();
    assert_eq!(tx(&session).rolls_back_at, Some(opened + 5 * MINUTE));
    sleep(4 * MINUTE).await;
    finish(&session, "update 2").await;
    sleep(4 * MINUTE + Duration::from_secs(59)).await;
    assert_eq!(server.executed().last().unwrap(), "update 2");
    sleep(Duration::from_secs(2)).await;
    assert_eq!(server.executed().last().unwrap(), "ROLLBACK");
    let state = tx(&session);
    assert_eq!(
        state.ended,
        Some(TransactionEnd::IdleRollback {
            statements: 2,
            after: 5 * MINUTE
        })
    );
    assert_eq!(
        (state.status, state.rolls_back_at),
        (TransactionStatus::Idle, None)
    );

    sleep(60 * MINUTE).await;
    assert_eq!(server.executed().len(), 4, "nothing more once rolled back");
}

#[tokio::test(start_paused = true)]
async fn a_forgotten_transaction_with_a_result_open_closes_it_first() {
    let (session, server) = open(Options {
        idle_rollback: Some(5 * MINUTE),
        ..manual()
    })
    .await;
    let run = session.run("rows 5000").await.unwrap();
    reading(&run, |status| status.state == RunState::Reading).await;
    sleep(4 * MINUTE).await;
    run.want_rows(1_000);
    reading(&run, |status| status.loaded > 1_000).await;
    sleep(4 * MINUTE + Duration::from_secs(59)).await;
    assert_eq!(run.status().borrow().state, RunState::Reading);
    sleep(Duration::from_secs(2)).await;
    let state = reading(&run, |status| status.state.is_final()).await.state;
    assert_eq!(state, RunState::Closed(CloseReason::IdleTimeout));
    within(async {
        while server.executed().last().unwrap() != "ROLLBACK" {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
    assert_eq!(server.open_results(), 0);
    assert_eq!(server.executed(), ["BEGIN", "rows 5000", "ROLLBACK"]);
    assert!(matches!(
        tx(&session).ended,
        Some(TransactionEnd::IdleRollback { statements: 1, .. })
    ));
}

#[tokio::test(start_paused = true)]
async fn auto_commit_follows_a_begin_the_user_typed() {
    let (session, server) = open(Options {
        idle_rollback: Some(MINUTE),
        ..Options::default()
    })
    .await;
    finish(&session, "update 1").await;
    assert_eq!(tx(&session).status, TransactionStatus::Idle);
    finish(&session, "begin").await;
    finish(&session, "update 2").await;
    let state = tx(&session);
    assert_eq!(
        (state.status, state.statements),
        (TransactionStatus::Active, 1)
    );
    finish(&session, "commit").await;
    assert_eq!(
        tx(&session).ended,
        Some(TransactionEnd::Committed { statements: 1 })
    );
    finish(&session, "begin").await;
    sleep(2 * MINUTE).await;
    assert_eq!(server.executed().last().unwrap(), "ROLLBACK");

    let (no_limit, server) = open(Options::default()).await;
    finish(&no_limit, "begin").await;
    sleep(600 * MINUTE).await;
    assert_eq!(server.executed(), ["begin"]);
}

#[tokio::test(start_paused = true)]
async fn a_lost_connection_loses_the_open_transaction() {
    let (session, server) = open(manual()).await;
    finish(&session, "update 1").await;
    finish(&session, "update 2").await;
    server.lose_connections();
    let lost = Error::TransactionLost { statements: 2 };
    assert_eq!(
        finish(&session, "commit").await,
        RunState::Failed(lost.clone())
    );
    assert_eq!(
        tx(&session).ended,
        Some(TransactionEnd::Lost { statements: 2 })
    );
    assert_eq!(session.run("rows 1").await.err(), Some(lost.clone()));
    assert_eq!(session.commit().await, Err(lost));
    assert_eq!(
        server.executed(),
        ["BEGIN", "update 1", "update 2", "commit"]
    );
    assert_eq!(
        lost_message(),
        "the connection was lost while a transaction was open; the server rolled back 2 \
         statements"
    );
}

fn lost_message() -> String {
    Error::TransactionLost { statements: 2 }.to_string()
}

#[tokio::test(start_paused = true)]
async fn commit_on_a_lost_connection_loses_the_transaction() {
    let (session, _server) = open(manual()).await;
    finish(&session, "update 1").await;
    _server.lose_connections();
    assert_eq!(
        session.commit().await,
        Err(Error::TransactionLost { statements: 1 })
    );
    assert_eq!(
        tx(&session).ended,
        Some(TransactionEnd::Lost { statements: 1 })
    );
    assert_eq!(
        session.run("rows 1").await.err(),
        Some(Error::TransactionLost { statements: 1 })
    );
}

#[tokio::test(start_paused = true)]
async fn a_connection_lost_with_no_transaction_is_as_before() {
    let (session, server) = open(manual()).await;
    server.lose_connections();
    let RunState::Failed(error) = finish(&session, "rows 1").await else {
        panic!("expected the BEGIN to fail");
    };
    assert!(matches!(error, Error::ConnectionLost { .. }), "{error}");
    assert_eq!(server.executed(), ["BEGIN"]);
    assert!(tx(&session).ended.is_none());

    let (session, server) = open(Options::default()).await;
    finish(&session, "rows 1").await;
    server.lose_connections();
    assert!(matches!(
        finish(&session, "rows 1").await,
        RunState::Failed(Error::ConnectionLost { .. })
    ));
    assert!(matches!(
        session.run("rows 1").await.err(),
        Some(Error::ConnectionLost { .. })
    ));
}

#[tokio::test(start_paused = true)]
async fn commit_closes_the_open_result_first() {
    let (session, server) = open(manual()).await;
    let run = session.run("rows 5000").await.unwrap();
    reading(&run, |status| status.state == RunState::Reading).await;
    within(session.commit()).await.unwrap();
    assert_eq!(state_of(&run), RunState::Closed(CloseReason::NextStatement));
    assert_eq!(server.open_results(), 0);
    assert_eq!(server.executed(), ["BEGIN", "rows 5000", "COMMIT"]);
    assert_eq!(
        tx(&session).ended,
        Some(TransactionEnd::Committed { statements: 1 })
    );
}

fn state_of(run: &Run) -> RunState {
    run.status().borrow().state.clone()
}

#[tokio::test(start_paused = true)]
async fn the_bar_counts_from_the_first_statement() {
    let (session, _server) = open(manual()).await;
    let mut transaction = session.transaction();
    assert!(!transaction.borrow_and_update().is_open());
    let start = Instant::now();
    sleep(MINUTE).await;
    finish(&session, "update 1").await;
    assert!(transaction.has_changed().unwrap());
    let state = transaction.borrow_and_update().clone();
    assert_eq!(state.opened, Some(start + MINUTE));
    assert_eq!(state.last_activity, Some(start + MINUTE));
    assert_eq!(state.rolls_back_at, None, "no limit set");
    finish(&session, "savepoint a").await;
    assert_eq!(tx(&session).statements, 1, "a savepoint does not count");
}

/// The engine reads the transaction status before it says the statement ended, so a shell
/// reading the state right after `finished()` sees the statement counted. On one thread the
/// order would always hold; two threads let the test read between the two.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_state_follows_before_the_statement_ends() {
    let (session, _server) = open(manual()).await;
    for n in 1..=500 {
        let mut run = session.run("update 1").await.unwrap();
        assert_eq!(within(run.finished()).await.state, RunState::Done);
        assert_eq!(tx(&session).statements, n, "statement {n}");
    }
}
