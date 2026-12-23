//! The engine against the fake driver of `qd-driver`, on tokio's paused clock.

use std::io;
use std::mem::size_of;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qd_core::{Checked, Column, ConnectionConfig, Database, DbKind, Error, Row, Unchecked, Value};
use qd_driver::Outcome;
use qd_driver::testing::{FakeDriver, FakeServer};
use qd_engine::{
    CloseReason, CopyError, CopySide, CopyWay, Engine, ExportError, MemoryCap, OnError, RowSink,
    Run, RunState, RunStatus, Secrets, SessionHandle, SessionOptions, Settings, Side, Warning,
};
use tokio::time::sleep;

const ROW_BYTES: usize = size_of::<Row>() + size_of::<Value>();

fn fake_engine(settings: Settings) -> (Engine, Arc<FakeServer>) {
    let driver = FakeDriver::new(DbKind::Postgres);
    let server = driver.server();
    (Engine::new(vec![Box::new(driver)], settings), server)
}

async fn session_of(engine: &Engine, idle_close: Option<Duration>) -> SessionHandle {
    engine
        .open(
            &ConnectionConfig::new(DbKind::Postgres),
            &Secrets::default(),
            SessionOptions {
                idle_close,
                ..engine.session_options()
            },
        )
        .await
        .unwrap()
}

async fn open_with(
    settings: Settings,
    idle_close: Option<Duration>,
) -> (SessionHandle, Arc<FakeServer>) {
    let (engine, server) = fake_engine(settings);
    (session_of(&engine, idle_close).await, server)
}

async fn open(idle_close: Option<Duration>) -> (SessionHandle, Arc<FakeServer>) {
    open_with(Settings::default(), idle_close).await
}

async fn until(run: &Run, done: impl Fn(&RunStatus) -> bool) -> RunStatus {
    run.status()
        .wait_for(|status| done(status))
        .await
        .unwrap()
        .clone()
}

fn state(run: &Run) -> RunState {
    run.status().borrow().state.clone()
}

fn numbers(run: &Run, range: std::ops::Range<usize>) -> Vec<i64> {
    run.buffer()
        .rows(range)
        .iter()
        .map(|row| match row[..] {
            [Value::Int(n)] => n,
            _ => panic!("expected one Int, got {row:?}"),
        })
        .collect()
}

async fn wait_closed(server: &FakeServer) {
    while server.open_sessions() > 0 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn reads_200_rows_first_then_1000_per_scroll() {
    let (session, server) = open(None).await;
    let mut run = session.run("rows 5000").await.unwrap();
    let status = until(&run, |status| status.state == RunState::Reading).await;
    assert_eq!(status.loaded, 200);
    assert_eq!(run.buffer().columns()[0].name, "n");
    assert!(matches!(status.outcome, Some(Outcome::Rows { .. })));

    run.want_rows(150);
    run.want_rows(700);
    until(&run, |status| status.loaded == 1_200).await;
    run.want_rows(1_201);
    until(&run, |status| status.loaded == 2_200).await;
    assert_eq!(server.batches(), 3);
    assert_eq!(numbers(&run, 1_198..1_202), [1_199, 1_200, 1_201, 1_202]);

    run.close().await.unwrap();
    assert_eq!(
        run.finished().await.state,
        RunState::Closed(CloseReason::ByUser)
    );
    assert_eq!(server.open_results(), 0);
    assert_eq!(run.buffer().len(), 2_200);
}

#[tokio::test(start_paused = true)]
async fn scrolling_during_a_read_only_raises_its_target() {
    let (session, server) = open(None).await;
    let run = session.run("rows 100000 delay 10").await.unwrap();
    until(&run, |status| status.state == RunState::Reading).await;
    for to in (300..=1_500).step_by(10) {
        run.want_rows(to);
        sleep(Duration::from_millis(1)).await;
    }
    let status = until(&run, |status| status.loaded >= 1_500).await;
    assert_eq!(status.loaded, 2_200);
    assert_eq!(server.batches(), 3);
}

#[tokio::test(start_paused = true)]
async fn small_results_finish_with_the_first_read() {
    let (session, server) = open(None).await;
    for (sql, rows) in [("rows 0", 0), ("rows 50", 50), ("rows 199", 199)] {
        let mut run = session.run(sql).await.unwrap();
        let status = run.finished().await;
        assert_eq!(status.state, RunState::Done, "{sql}");
        assert_eq!(status.loaded, rows, "{sql}");
    }

    let mut run = session.run("update 3").await.unwrap();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Done);
    assert_eq!(
        status.outcome,
        Some(Outcome::Command {
            tag: Some("UPDATE 3".to_owned()),
            rows_affected: Some(3),
        })
    );
    assert_eq!(server.open_results(), 0);
}

#[tokio::test(start_paused = true)]
async fn load_all_reads_to_the_end() {
    let (session, server) = open(None).await;
    let mut run = session.run("rows 25000").await.unwrap();
    run.load_all();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Done);
    assert_eq!(status.loaded, 25_000);
    assert_eq!(numbers(&run, 24_999..25_000), [25_000]);
    assert_eq!(server.open_results(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_error_mid_read_keeps_the_loaded_rows() {
    let (session, _server) = open(None).await;
    let mut run = session.run("rows 1000 fail_after 500").await.unwrap();
    run.load_all();
    let status = run.finished().await;
    assert!(
        matches!(&status.state, RunState::Failed(Error::Database(db)) if db.code.as_deref() == Some("22012")),
        "{status:?}"
    );
    assert_eq!(status.loaded, 500);
}

#[tokio::test(start_paused = true)]
async fn memory_cap_counts_every_live_result_of_the_session() {
    let settings = Settings {
        memory_cap: 1_000 * ROW_BYTES,
        ..Settings::default()
    };
    let (session, server) = open_with(settings, None).await;

    let mut first = session.run("rows 100000").await.unwrap();
    first.load_all();
    let status = first.finished().await;
    assert_eq!(status.state, RunState::CapReached(MemoryCap::Session));
    assert_eq!(status.loaded, 10_200, "the cap may be passed by one batch");
    assert_eq!(session.memory_used(), 10_200 * ROW_BYTES);
    assert_eq!(first.buffer().estimated_bytes(), 10_200 * ROW_BYTES);

    let mut second = session.run("rows 100000").await.unwrap();
    let status = second.finished().await;
    assert_eq!(status.state, RunState::CapReached(MemoryCap::Session));
    assert_eq!(status.loaded, 200);

    drop(first);
    drop(second);
    assert_eq!(session.memory_used(), 0);
    let mut third = session.run("rows 500").await.unwrap();
    third.want_rows(500);
    let status = third.finished().await;
    assert_eq!(status.state, RunState::Done);
    assert_eq!(session.memory_used(), 500 * ROW_BYTES);
    assert_eq!(server.open_results(), 0);
}

#[tokio::test(start_paused = true)]
async fn idle_limit_counts_from_the_last_scroll() {
    let (session, server) = open(Some(Duration::from_secs(120))).await;
    let mut run = session.run("rows 5000").await.unwrap();
    until(&run, |status| status.state == RunState::Reading).await;

    sleep(Duration::from_secs(119)).await;
    assert_eq!(state(&run), RunState::Reading);
    run.want_rows(100);
    sleep(Duration::from_secs(119)).await;
    assert_eq!(state(&run), RunState::Reading);
    assert_eq!(server.open_results(), 1);

    let status = run.finished().await;
    assert_eq!(status.state, RunState::Closed(CloseReason::IdleTimeout));
    assert_eq!(status.loaded, 200);
    // The wait is not part of the time.
    assert_eq!(status.elapsed, Duration::ZERO);
    assert_eq!(server.open_results(), 0);
    assert_eq!(numbers(&run, 0..200).len(), 200);
}

#[tokio::test(start_paused = true)]
async fn idle_limit_does_not_count_a_slow_read() {
    let (session, _server) = open(Some(Duration::from_secs(120))).await;
    let mut run = session.run("rows 5000 delay 150000").await.unwrap();
    until(&run, |status| status.state == RunState::Reading).await;
    assert_eq!(run.status().borrow().loaded, 200);

    run.want_rows(1_000);
    sleep(Duration::from_secs(140)).await;
    assert_eq!(state(&run), RunState::Reading);
    until(&run, |status| status.loaded == 1_200).await;
    sleep(Duration::from_secs(119)).await;
    assert_eq!(state(&run), RunState::Reading);

    let status = run.finished().await;
    assert_eq!(status.state, RunState::Closed(CloseReason::IdleTimeout));
    assert_eq!(status.elapsed, Duration::from_secs(150 + 150));
}

/// The time under the grid counts the reads, not the minutes the grid sat waiting.
#[tokio::test(start_paused = true)]
async fn elapsed_counts_the_reads_not_the_wait_for_more_rows() {
    let (session, server) = open(None).await;
    let mut run = session.run("rows 5000 delay 2000").await.unwrap();
    let first = until(&run, |status| status.state == RunState::Reading).await;
    assert_eq!(first.elapsed, Duration::from_secs(2));

    sleep(Duration::from_secs(60)).await;
    assert_eq!(run.status().borrow().elapsed, Duration::from_secs(2));
    run.want_rows(1_000);
    let more = until(&run, |status| status.loaded == 1_200).await;
    assert_eq!(more.elapsed, Duration::from_secs(4));

    sleep(Duration::from_secs(60)).await;
    run.want_rows(100);
    sleep(Duration::from_secs(60)).await;
    run.load_all();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Done);
    assert_eq!(status.loaded, 5_000);
    assert_eq!(server.batches(), 3);
    // Three batches, and the call that finds the end.
    assert_eq!(status.elapsed, Duration::from_secs(8));
}

#[tokio::test(start_paused = true)]
async fn a_cancel_after_a_wait_keeps_only_the_read_time() {
    let (session, _server) = open(None).await;
    let mut run = session.run("rows 5000 delay 2000").await.unwrap();
    until(&run, |status| status.state == RunState::Reading).await;
    sleep(Duration::from_secs(60)).await;
    session.cancel().await.unwrap();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Closed(CloseReason::ByUser));
    assert_eq!(status.elapsed, Duration::from_secs(2));
}

#[tokio::test(start_paused = true)]
async fn no_idle_limit_keeps_the_result_open() {
    let (session, server) = open(None).await;
    let run = session.run("rows 5000").await.unwrap();
    until(&run, |status| status.state == RunState::Reading).await;
    sleep(Duration::from_secs(10 * 3600)).await;
    assert_eq!(state(&run), RunState::Reading);
    assert_eq!(server.open_results(), 1);
}

#[tokio::test(start_paused = true)]
async fn cancel_stops_a_running_statement() {
    let (session, server) = open(None).await;
    let mut run = session.run("sleep 10000").await.unwrap();
    until(&run, |status| status.state == RunState::Running).await;
    session.cancel().await.unwrap();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Cancelled);
    assert_eq!(server.running(), 0);
    assert_eq!(server.open_results(), 0);

    let mut next = session.run("rows 3").await.unwrap();
    assert_eq!(next.finished().await.loaded, 3);
}

#[tokio::test(start_paused = true)]
async fn rows_arriving_after_a_cancel_are_dropped() {
    let (session, server) = open(None).await;
    let mut run = session.run("rows 50000 delay 1000").await.unwrap();
    until(&run, |status| status.state == RunState::Reading).await;
    run.load_all();
    sleep(Duration::from_millis(500)).await;

    session.cancel().await.unwrap();
    assert_eq!(state(&run), RunState::Cancelling);
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Cancelled);
    assert_eq!(status.loaded, 200);
    assert_eq!(
        server.batches(),
        2,
        "the second batch arrived and was dropped"
    );
    assert_eq!(server.open_results(), 0);
}

#[tokio::test(start_paused = true)]
async fn next_statement_waits_for_the_cancel_request() {
    let (session, server) = open(None).await;
    server.set_cancel_delay(Duration::from_millis(50));
    let mut first = session.run("sleep 10000").await.unwrap();
    until(&first, |status| status.state == RunState::Running).await;

    let cancel = tokio::spawn({
        let session = session.clone();
        async move { session.cancel().await }
    });
    tokio::task::yield_now().await;
    let mut second = session.run("rows 1").await.unwrap();
    cancel.await.unwrap().unwrap();

    assert_eq!(first.finished().await.state, RunState::Cancelled);
    assert_eq!(second.finished().await.state, RunState::Done);
    let journal = server.journal();
    let at = |event: &str| journal.iter().position(|e| e == event).unwrap();
    assert!(at("cancel done") < at("execute rows 1"), "{journal:?}");
}

#[tokio::test(start_paused = true)]
async fn cancel_with_nothing_running_does_not_call_the_server() {
    let (session, server) = open(None).await;
    session.cancel().await.unwrap();

    let mut done = session.run("rows 3").await.unwrap();
    done.finished().await;
    session.cancel().await.unwrap();

    let mut open = session.run("rows 5000").await.unwrap();
    until(&open, |status| status.state == RunState::Reading).await;
    session.cancel().await.unwrap();
    assert_eq!(
        open.finished().await.state,
        RunState::Closed(CloseReason::ByUser)
    );
    assert!(!server.journal().iter().any(|event| event == "cancel"));
    assert_eq!(server.open_results(), 0);
}

#[tokio::test(start_paused = true)]
async fn cancel_also_drops_queued_statements() {
    let (session, server) = open(None).await;
    let mut running = session.run("sleep 10000").await.unwrap();
    let mut queued = session.run("rows 5").await.unwrap();
    until(&running, |status| status.state == RunState::Running).await;
    assert_eq!(state(&queued), RunState::Queued);

    session.cancel().await.unwrap();
    assert_eq!(running.finished().await.state, RunState::Cancelled);
    assert_eq!(queued.finished().await.state, RunState::Cancelled);
    assert_eq!(server.executed(), ["sleep 10000"]);
}

#[tokio::test(start_paused = true)]
async fn closing_a_queued_run_never_sends_it() {
    let (session, server) = open(None).await;
    let mut running = session.run("sleep 1000").await.unwrap();
    let queued = session.run("rows 5").await.unwrap();
    queued.close().await.unwrap();
    assert_eq!(state(&queued), RunState::Closed(CloseReason::ByUser));
    assert_eq!(running.finished().await.state, RunState::Done);
    assert_eq!(server.executed(), ["sleep 1000"]);
}

#[tokio::test(start_paused = true)]
async fn a_new_statement_closes_the_open_result() {
    let (session, server) = open(None).await;
    let mut first = session.run("rows 5000").await.unwrap();
    until(&first, |status| status.state == RunState::Reading).await;

    let mut second = session.run("rows 10").await.unwrap();
    assert_eq!(
        first.finished().await.state,
        RunState::Closed(CloseReason::NextStatement)
    );
    assert_eq!(numbers(&first, 0..1_000).len(), 200);
    assert_eq!(second.finished().await.loaded, 10);
    assert_eq!(
        server.journal(),
        ["execute rows 5000", "close", "execute rows 10", "close"]
    );
}

#[tokio::test(start_paused = true)]
async fn errors_come_through_and_the_session_goes_on() {
    let (session, _server) = open(None).await;
    let mut run = session.run("bad").await.unwrap();
    match run.finished().await.state {
        RunState::Failed(Error::Database(db)) => {
            assert_eq!(db.code.as_deref(), Some("42601"));
            assert_eq!(db.position, Some(1));
        }
        other => panic!("expected a database error, got {other:?}"),
    }
    let mut next = session.run("rows 2").await.unwrap();
    assert_eq!(next.finished().await.state, RunState::Done);
}

#[tokio::test(start_paused = true)]
async fn a_lost_connection_ends_the_session() {
    let (session, server) = open(None).await;
    let mut run = session.run("lose_connection").await.unwrap();
    assert!(matches!(
        run.finished().await.state,
        RunState::Failed(Error::ConnectionLost { .. })
    ));
    wait_closed(&server).await;
    assert!(matches!(
        session.run("rows 1").await.err(),
        Some(Error::ConnectionLost { .. })
    ));
}

#[tokio::test(start_paused = true)]
async fn close_ends_the_session_for_every_clone() {
    let (session, server) = open(None).await;
    let other = session.clone();
    let mut run = session.run("rows 5000").await.unwrap();
    until(&run, |status| status.state == RunState::Reading).await;

    session.close().await.unwrap();
    assert_eq!(
        run.finished().await.state,
        RunState::Closed(CloseReason::ByUser)
    );
    assert_eq!(server.open_sessions(), 0);
    assert_eq!(server.open_results(), 0);
    assert!(matches!(
        other.run("rows 1").await.err(),
        Some(Error::ConnectionLost { .. })
    ));
}

#[tokio::test(start_paused = true)]
async fn dropping_every_handle_closes_the_session() {
    let (session, server) = open(None).await;
    let mut run = session.run("rows 5000").await.unwrap();
    until(&run, |status| status.state == RunState::Reading).await;
    drop(session);
    assert_eq!(
        run.finished().await.state,
        RunState::Closed(CloseReason::ByUser)
    );
    wait_closed(&server).await;
    assert_eq!(server.open_results(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_database_without_a_driver_is_refused() {
    let engine = Engine::new(
        vec![Box::new(FakeDriver::new(DbKind::Postgres))],
        Settings::default(),
    );
    let error = engine
        .open(
            &ConnectionConfig::new(DbKind::MySql),
            &Secrets::default(),
            engine.session_options(),
        )
        .await
        .err()
        .unwrap();
    assert!(matches!(error, Error::Unsupported(_)), "{error:?}");
    assert!(engine.has_driver(DbKind::Postgres));
    assert!(!engine.has_driver(DbKind::MySql));
    assert_eq!(
        engine.session_options().idle_close,
        Some(Duration::from_secs(120))
    );
}

/// What sends statements takes a SQL database only.
#[tokio::test]
async fn a_connection_that_takes_no_sql_is_refused_where_statements_start() {
    let (engine, server) = fake_engine(Settings::default());
    let vectors = ConnectionConfig::from_url("qdrant://localhost:56333")
        .unwrap()
        .0;
    assert!(!engine.has_driver(Database::Qdrant));
    let secrets = Secrets::default();
    for opened in [
        engine
            .open(&vectors, &secrets, engine.session_options())
            .await
            .err(),
        engine
            .open_alone(&vectors, &secrets, engine.session_options())
            .await
            .err(),
        engine.metadata(&vectors).connect(&secrets).await.err(),
    ] {
        let error = opened.unwrap();
        assert!(matches!(&error, Error::Unsupported(_)), "{error:?}");
        assert_eq!(error.to_string(), "not supported: Qdrant takes no SQL");
    }
    let metadata = engine.metadata(&vectors);
    assert_eq!(
        metadata.check(1, "select 1", true).await,
        Checked::Unchecked(Unchecked::Unsupported)
    );
    let side = |config| CopySide {
        config,
        secrets: &secrets,
        namespace: "public",
    };
    let postgres = ConnectionConfig::new(DbKind::Postgres);
    let copy = engine
        .check_copy(CopyWay {
            from: side(&vectors),
            to: side(&postgres),
            refused: None,
        })
        .await
        .err()
        .unwrap();
    assert!(
        matches!(
            &copy,
            CopyError::Connect {
                side: Side::From,
                error: Error::Unsupported(_)
            }
        ),
        "{copy:?}"
    );
    assert_eq!(server.open_sessions(), 0);
}

#[test]
fn default_drivers_follow_the_features() {
    let engine = Engine::with_default_drivers(Settings::default());
    for (kind, built) in [
        (DbKind::Postgres, cfg!(feature = "postgres")),
        (DbKind::Sqlite, cfg!(feature = "sqlite")),
        (DbKind::MySql, cfg!(feature = "mysql")),
    ] {
        assert_eq!(engine.has_driver(kind), built, "{kind:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn next_set_reads_away_the_rest_and_keeps_the_loaded_rows() {
    let (session, server) = open(None).await;
    let mut first = session.run("results 5000 3").await.unwrap();
    let status = until(&first, |status| status.state == RunState::Reading).await;
    assert!(status.more_sets);
    assert_eq!(first.set_number(), 1);

    let mut second = first.next_set().await.unwrap();
    let status = first.finished().await;
    assert_eq!(status.state, RunState::Closed(CloseReason::NextResultSet));
    assert_eq!(status.loaded, 200);
    assert!(!status.more_sets);
    assert_eq!(numbers(&first, 198..200), [199, 200]);

    assert_eq!(second.set_number(), 2);
    let status = second.finished().await;
    assert_eq!(status.state, RunState::Done);
    assert_eq!(numbers(&second, 0..10), [1, 2, 3]);
    assert!(!status.more_sets);
    assert!(second.next_set().await.is_none());
    assert_eq!(server.open_results(), 0);
    assert_eq!(server.executed(), ["results 5000 3"]);
}

#[tokio::test(start_paused = true)]
async fn a_set_read_to_the_end_waits_for_next_set() {
    let (session, server) = open(None).await;
    let mut first = session.run("results 2 3 4").await.unwrap();
    let status = first.finished().await;
    assert_eq!(status.state, RunState::Done);
    assert!(status.more_sets, "the next set waits");
    assert_eq!(server.open_results(), 1);

    let mut second = first.next_set().await.unwrap();
    assert!(!first.status().borrow().more_sets);
    assert_eq!(second.finished().await.loaded, 3);
    let mut third = second.next_set().await.unwrap();
    let status = third.finished().await;
    assert_eq!((third.set_number(), status.loaded), (3, 4));
    assert!(!status.more_sets);
    assert!(third.next_set().await.is_none());
    assert!(first.next_set().await.is_none(), "handed out already");
    assert_eq!(server.open_results(), 0);
    assert!(status.warnings.is_empty(), "{:?}", status.warnings);
}

#[tokio::test(start_paused = true)]
async fn a_statement_with_one_set_is_left_alone() {
    let (session, server) = open(None).await;
    let run = session.run("rows 5000").await.unwrap();
    let status = until(&run, |status| status.state == RunState::Reading).await;
    assert!(!status.more_sets);
    assert!(run.next_set().await.is_none());
    assert_eq!(state(&run), RunState::Reading, "still open");
    assert_eq!(server.open_results(), 1);

    // Like a `CALL` that returns one set: it could have had more until the end.
    let mut run = session.run("results 3").await.unwrap();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Done);
    assert!(!status.more_sets);
    assert!(run.next_set().await.is_none());
    assert_eq!(server.open_results(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_waiting_set_closes_with_the_next_statement() {
    let (session, server) = open(None).await;
    let mut first = session.run("results 2 3").await.unwrap();
    assert!(first.finished().await.more_sets);
    let mut next = session.run("rows 1").await.unwrap();
    assert_eq!(next.finished().await.state, RunState::Done);
    assert!(!first.status().borrow().more_sets);
    assert!(first.next_set().await.is_none());
    assert_eq!(server.open_results(), 0);
    assert_eq!(
        server.journal(),
        ["execute results 2 3", "close", "execute rows 1", "close"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_waiting_set_closes_after_the_idle_limit() {
    let (session, server) = open(Some(Duration::from_secs(120))).await;
    let mut first = session.run("results 2 3").await.unwrap();
    assert!(first.finished().await.more_sets);
    sleep(Duration::from_secs(119)).await;
    assert_eq!(server.open_results(), 1);
    sleep(Duration::from_secs(2)).await;
    assert_eq!(server.open_results(), 0);
    assert!(!first.status().borrow().more_sets);
    assert_eq!(first.status().borrow().state, RunState::Done);
    assert!(first.next_set().await.is_none());
}

#[tokio::test(start_paused = true)]
async fn cancel_closes_a_waiting_set_without_calling_the_server() {
    let (session, server) = open(None).await;
    let mut first = session.run("results 2 3").await.unwrap();
    assert!(first.finished().await.more_sets);
    session.cancel().await.unwrap();
    while server.open_results() > 0 {
        tokio::task::yield_now().await;
    }
    assert!(!first.status().borrow().more_sets);
    assert!(first.next_set().await.is_none());
    assert!(!server.journal().contains(&"cancel".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn an_error_after_a_set_fails_that_set() {
    let (session, server) = open(None).await;
    let mut run = session.run("results 3 error").await.unwrap();
    let status = run.finished().await;
    assert!(
        matches!(&status.state, RunState::Failed(Error::Database(db)) if db.code.as_deref() == Some("22012")),
        "{status:?}"
    );
    assert_eq!(status.loaded, 3);

    let mut run = session.run("results 5000 error").await.unwrap();
    until(&run, |status| status.state == RunState::Reading).await;
    assert!(run.next_set().await.is_none());
    let status = run.finished().await;
    assert!(matches!(status.state, RunState::Failed(_)), "{status:?}");
    assert_eq!(status.loaded, 200);
    assert_eq!(server.open_results(), 0);
}

#[tokio::test(start_paused = true)]
async fn script_gives_every_set_before_the_next_statement() {
    let (session, server) = open(None).await;
    let mut script = session.script("results 2 3; results 5000 1; rows 4", OnError::Stop);
    let mut seen = Vec::new();
    let mut runs = Vec::new();
    while let Some(run) = script.next().await {
        let run = run.unwrap();
        until(&run, |status| {
            status.state.is_final() || status.state == RunState::Reading
        })
        .await;
        seen.push((script.started(), run.set_number(), run.buffer().len()));
        runs.push(run);
    }
    assert_eq!(
        seen,
        [(1, 1, 2), (1, 2, 3), (2, 1, 200), (2, 2, 1), (3, 1, 4)]
    );
    assert_eq!(
        state(&runs[2]),
        RunState::Closed(CloseReason::NextResultSet)
    );
    assert_eq!(state(&runs[4]), RunState::Done);
    assert_eq!(
        server.executed(),
        ["results 2 3", "results 5000 1", "rows 4"]
    );
    assert_eq!(server.open_results(), 0);
}

#[tokio::test(start_paused = true)]
async fn script_stops_when_a_later_set_fails() {
    let (session, server) = open(None).await;
    let mut script = session.script("results 3 error; rows 1", OnError::Stop);
    let mut run = script.next().await.unwrap().unwrap();
    assert!(matches!(run.finished().await.state, RunState::Failed(_)));
    assert!(script.next().await.is_none());
    assert_eq!(server.executed(), ["results 3 error"]);
}

#[tokio::test(start_paused = true)]
async fn cancel_in_the_second_set_stops_the_script() {
    let (session, server) = open(None).await;
    let mut script = session.script("results 3 100000 delay 100; rows 1", OnError::Continue);
    let mut first = script.next().await.unwrap().unwrap();
    let mut second = script.next().await.unwrap().unwrap();
    assert_eq!(first.finished().await.state, RunState::Done);
    until(&second, |status| status.state == RunState::Reading).await;
    second.load_all();
    until(&second, |status| status.loaded > 200).await;
    session.cancel().await.unwrap();
    let status = second.finished().await;
    assert_eq!(status.state, RunState::Cancelled);
    assert!(status.loaded > 200);
    assert!(script.next().await.is_none());
    assert_eq!(server.executed(), ["results 3 100000 delay 100"]);
    assert_eq!(server.open_results(), 0);
}

#[tokio::test(start_paused = true)]
async fn the_engine_cap_counts_every_session() {
    let settings = Settings {
        memory_cap: 100_000 * ROW_BYTES,
        app_memory_cap: 15_000 * ROW_BYTES,
        ..Settings::default()
    };
    let (engine, _server) = fake_engine(settings);
    let one = session_of(&engine, None).await;
    let two = session_of(&engine, None).await;

    let mut first = one.run("rows 10000").await.unwrap();
    first.load_all();
    assert_eq!(first.finished().await.state, RunState::Done);
    let mut second = two.run("rows 100000").await.unwrap();
    second.load_all();
    let status = second.finished().await;
    assert_eq!(status.state, RunState::CapReached(MemoryCap::App));
    assert_eq!(status.loaded, 10_200, "the cap may be passed by one batch");
    assert_eq!(engine.memory_used(), 20_200 * ROW_BYTES);
    assert_eq!(two.memory_used(), 10_200 * ROW_BYTES);

    drop(first);
    assert_eq!(engine.memory_used(), 10_200 * ROW_BYTES);
    assert_eq!(one.memory_used(), 0);
    let mut third = one.run("rows 4000").await.unwrap();
    third.load_all();
    assert_eq!(third.finished().await.state, RunState::Done);
    drop((second, third));
    assert_eq!(engine.memory_used(), 0);
}

#[tokio::test(start_paused = true)]
async fn later_sets_count_against_the_caps() {
    let settings = Settings {
        memory_cap: 1_000 * ROW_BYTES,
        ..Settings::default()
    };
    let (session, _server) = open_with(settings, None).await;
    let mut first = session.run("results 900 5000").await.unwrap();
    first.load_all();
    assert_eq!(first.finished().await.loaded, 900);
    let mut second = first.next_set().await.unwrap();
    second.load_all();
    let status = second.finished().await;
    assert_eq!(status.state, RunState::CapReached(MemoryCap::Session));
    assert_eq!(status.loaded, 200);
    assert_eq!(session.memory_used(), 1_100 * ROW_BYTES);
}

#[tokio::test(start_paused = true)]
async fn script_stops_at_the_first_error() {
    let (session, server) = open(None).await;
    let mut script = session.script("rows 2;\nbad;\nrows 3;", OnError::Stop);
    assert_eq!(script.statements().len(), 3);

    let mut first = script.next().await.unwrap().unwrap();
    assert_eq!(first.finished().await.loaded, 2);
    let mut second = script.next().await.unwrap().unwrap();
    assert!(matches!(
        second.finished().await.state,
        RunState::Failed(Error::Database(_))
    ));
    assert!(script.next().await.is_none());
    assert_eq!(script.started(), 2);
    assert_eq!(server.executed(), ["rows 2", "bad"]);
}

#[tokio::test(start_paused = true)]
async fn script_can_go_on_after_errors() {
    let (session, server) = open(None).await;
    let mut script = session.script("rows 2;\nbad;\nrows 3", OnError::Continue);
    let mut states = Vec::new();
    while let Some(run) = script.next().await {
        let mut run = run.unwrap();
        states.push(run.finished().await.state);
    }
    assert_eq!(states.len(), 3);
    assert_eq!(states[2], RunState::Done);
    assert_eq!(server.executed(), ["rows 2", "bad", "rows 3"]);
}

#[tokio::test(start_paused = true)]
async fn script_closes_the_previous_result_before_the_next_statement() {
    let (session, _server) = open(None).await;
    let mut script = session.script("rows 5000; rows 1", OnError::Stop);
    let mut first = script.next().await.unwrap().unwrap();
    until(&first, |status| status.state == RunState::Reading).await;
    let mut second = script.next().await.unwrap().unwrap();
    assert_eq!(
        first.finished().await.state,
        RunState::Closed(CloseReason::NextStatement)
    );
    assert_eq!(first.buffer().len(), 200);
    assert_eq!(second.finished().await.state, RunState::Done);
}

#[tokio::test(start_paused = true)]
async fn cancel_stops_a_script() {
    let (session, server) = open(None).await;
    let mut script = session.script("sleep 10000; rows 1", OnError::Continue);
    let mut run = script.next().await.unwrap().unwrap();
    until(&run, |status| status.state == RunState::Running).await;
    session.cancel().await.unwrap();
    assert_eq!(run.finished().await.state, RunState::Cancelled);
    assert!(script.next().await.is_none());
    assert_eq!(server.executed(), ["sleep 10000"]);
}

#[derive(Default)]
struct Collected {
    columns: Vec<String>,
    batches: Vec<usize>,
    finished: bool,
}

struct Collect(Arc<Mutex<Collected>>);

impl RowSink for Collect {
    fn begin(&mut self, columns: &[Column]) -> io::Result<()> {
        self.0.lock().unwrap().columns = columns.iter().map(|c| c.name.clone()).collect();
        Ok(())
    }

    fn rows(&mut self, rows: &[Row]) -> io::Result<()> {
        self.0.lock().unwrap().batches.push(rows.len());
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        self.0.lock().unwrap().finished = true;
        Ok(())
    }
}

struct DiskFull {
    batches_before_failing: usize,
}

impl RowSink for DiskFull {
    fn begin(&mut self, _columns: &[Column]) -> io::Result<()> {
        Ok(())
    }

    fn rows(&mut self, _rows: &[Row]) -> io::Result<()> {
        if self.batches_before_failing == 0 {
            return Err(io::Error::new(io::ErrorKind::StorageFull, "disk full"));
        }
        self.batches_before_failing -= 1;
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        panic!("finish after a failed write");
    }
}

#[tokio::test]
async fn export_streams_batches_to_the_sink() {
    let (session, server) = open(None).await;
    let collected = Arc::new(Mutex::new(Collected::default()));
    let summary = session
        .export("rows 25000", Box::new(Collect(Arc::clone(&collected))))
        .await
        .unwrap();
    assert_eq!(summary.rows, 25_000);
    let collected = collected.lock().unwrap();
    assert_eq!(collected.columns, ["n"]);
    // A few rows first, then batches sized by the rows.
    assert_eq!(collected.batches, [10, 100, 1_000, 10_000, 10_000, 3_890]);
    assert!(collected.finished);
    assert_eq!(session.memory_used(), 0);
    assert_eq!(server.open_results(), 0);
}

#[tokio::test]
async fn export_stops_when_the_sink_fails() {
    let (session, server) = open(None).await;
    let error = session
        .export(
            "rows 100000",
            Box::new(DiskFull {
                batches_before_failing: 1,
            }),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&error, ExportError::Write(io) if io.kind() == io::ErrorKind::StorageFull),
        "{error:?}"
    );
    assert!(server.batches() < 10, "stopped reading after the failure");
    assert_eq!(server.open_results(), 0);
    let mut next = session.run("rows 1").await.unwrap();
    assert_eq!(next.finished().await.state, RunState::Done);
}

#[tokio::test]
async fn export_of_a_statement_without_rows_skips_the_sink() {
    let (session, _server) = open(None).await;
    let collected = Arc::new(Mutex::new(Collected::default()));
    let summary = session
        .export("update 4", Box::new(Collect(Arc::clone(&collected))))
        .await
        .unwrap();
    assert_eq!(summary.rows, 0);
    assert!(matches!(
        summary.outcome,
        Outcome::Command {
            rows_affected: Some(4),
            ..
        }
    ));
    assert!(collected.lock().unwrap().columns.is_empty());
}

#[tokio::test(start_paused = true)]
async fn export_loaded_writes_the_buffer_without_running_anything() {
    let (session, server) = open(None).await;
    let mut run = session.run("rows 2500").await.unwrap();
    run.load_all();
    assert_eq!(run.finished().await.state, RunState::Done);
    let executed = server.executed().len();
    let collected = Arc::new(Mutex::new(Collected::default()));
    let summary = run
        .export_loaded(Box::new(Collect(Arc::clone(&collected))))
        .await
        .unwrap();
    assert_eq!(summary.rows, 2500);
    assert!(summary.warnings.is_empty(), "{:?}", summary.warnings);
    let collected = collected.lock().unwrap();
    assert_eq!(collected.columns, ["n"]);
    assert_eq!(collected.batches.iter().sum::<usize>(), 2500);
    assert!(collected.batches.len() > 1, "the buffer's own slices");
    assert!(collected.finished);
    assert_eq!(server.executed().len(), executed, "nothing sent");
}

#[tokio::test(start_paused = true)]
async fn export_loaded_of_a_partial_result_says_so() {
    let (session, _server) = open(None).await;
    let run = session.run("rows 5000").await.unwrap();
    until(&run, |status| status.loaded == 200).await;
    let collected = Arc::new(Mutex::new(Collected::default()));
    let summary = run
        .export_loaded(Box::new(Collect(Arc::clone(&collected))))
        .await
        .unwrap();
    assert_eq!(summary.rows, 200);
    assert_eq!(summary.warnings, [Warning::NotReadToEnd]);
    assert_eq!(
        Warning::NotReadToEnd.to_string(),
        "the result was not read to the end; only the loaded rows were written"
    );
    run.close().await.unwrap();
    let summary = run
        .export_loaded(Box::new(Collect(Arc::new(Mutex::default()))))
        .await
        .unwrap();
    assert_eq!(
        (summary.rows, summary.warnings),
        (200, vec![Warning::NotReadToEnd]),
        "closed early"
    );

    let error = run
        .export_loaded(Box::new(DiskFull {
            batches_before_failing: 0,
        }))
        .await
        .unwrap_err();
    assert!(matches!(&error, ExportError::Write(io) if io.kind() == io::ErrorKind::StorageFull));

    let mut command = session.run("update 3").await.unwrap();
    command.finished().await;
    let summary = command
        .export_loaded(Box::new(Collect(Arc::clone(&collected))))
        .await
        .unwrap();
    assert_eq!(summary.rows, 0);
    assert!(matches!(summary.outcome, Outcome::Command { .. }));

    let mut failed = session.run("selec").await.unwrap();
    failed.finished().await;
    assert!(matches!(
        failed
            .export_loaded(Box::new(Collect(Arc::new(Mutex::default()))))
            .await,
        Err(ExportError::Query(Error::Database(_)))
    ));
}

#[tokio::test]
async fn export_reports_result_sets_it_did_not_write() {
    let (session, server) = open(None).await;
    let collected = Arc::new(Mutex::new(Collected::default()));
    let summary = session
        .export("results 3 4", Box::new(Collect(Arc::clone(&collected))))
        .await
        .unwrap();
    assert_eq!(summary.rows, 3);
    assert_eq!(summary.warnings, [Warning::MoreResultSets]);
    assert_eq!(collected.lock().unwrap().batches, [3]);
    assert!(collected.lock().unwrap().finished);
    assert_eq!(server.open_results(), 0);

    let summary = session
        .export(
            "results 3",
            Box::new(Collect(Arc::new(Mutex::new(Collected::default())))),
        )
        .await
        .unwrap();
    assert!(summary.warnings.is_empty(), "{:?}", summary.warnings);
}

#[tokio::test]
async fn export_reports_query_errors() {
    let (session, _server) = open(None).await;
    let error = session
        .export(
            "bad",
            Box::new(Collect(Arc::new(Mutex::new(Collected::default())))),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, ExportError::Query(Error::Database(_))),
        "{error:?}"
    );
}

// Real clock: tokio does not advance a paused clock while the sink's blocking thread waits.
#[tokio::test]
async fn cancel_stops_an_export() {
    let (session, _server) = open(None).await;
    let export = tokio::spawn({
        let session = session.clone();
        async move {
            session
                .export(
                    "rows 100000 delay 200",
                    Box::new(Collect(Arc::new(Mutex::new(Collected::default())))),
                )
                .await
        }
    });
    sleep(Duration::from_millis(300)).await;
    session.cancel().await.unwrap();
    let error = export.await.unwrap().unwrap_err();
    assert!(
        matches!(error, ExportError::Query(Error::Cancelled)),
        "{error:?}"
    );
}

fn collect() -> (Box<dyn RowSink>, Arc<Mutex<Collected>>) {
    let collected = Arc::new(Mutex::new(Collected::default()));
    (Box::new(Collect(Arc::clone(&collected))), collected)
}

#[tokio::test]
async fn script_exports_statement_by_statement() {
    let (session, server) = open(None).await;
    let mut script = session.script("rows 3; update 2; rows 25000", OnError::Stop);
    let mut summaries = Vec::new();
    let mut sinks = Vec::new();
    loop {
        let (sink, collected) = collect();
        let Some(result) = script.next_export(sink).await else {
            break;
        };
        summaries.push(result.unwrap());
        sinks.push(collected);
    }
    assert_eq!(server.executed(), ["rows 3", "update 2", "rows 25000"]);
    assert_eq!(
        summaries.iter().map(|s| s.rows).collect::<Vec<_>>(),
        [3, 0, 25_000]
    );
    assert!(matches!(
        summaries[1].outcome,
        Outcome::Command {
            rows_affected: Some(2),
            ..
        }
    ));
    assert_eq!(sinks[0].lock().unwrap().batches, [3]);
    assert!(sinks[1].lock().unwrap().columns.is_empty());
    assert_eq!(
        sinks[2].lock().unwrap().batches,
        [10, 100, 1_000, 10_000, 10_000, 3_890]
    );
    assert_eq!(session.memory_used(), 0);
}

#[tokio::test]
async fn script_exports_every_set_of_a_statement() {
    let (session, server) = open(None).await;
    let mut script = session.script("results 3 25000; update 2; results 4", OnError::Stop);
    let mut summaries = Vec::new();
    let mut sinks = Vec::new();
    loop {
        let (sink, collected) = collect();
        let Some(result) = script.next_export(sink).await else {
            break;
        };
        summaries.push(result.unwrap());
        sinks.push(collected);
    }
    assert_eq!(
        server.executed(),
        ["results 3 25000", "update 2", "results 4"]
    );
    assert_eq!(
        summaries.iter().map(|s| s.rows).collect::<Vec<_>>(),
        [3, 25_000, 0, 4]
    );
    assert!(summaries.iter().all(|s| s.warnings.is_empty()));
    let batches: Vec<_> = sinks
        .iter()
        .map(|sink| sink.lock().unwrap().batches.clone())
        .collect();
    assert_eq!(
        batches,
        [
            vec![3],
            vec![10, 100, 1_000, 10_000, 10_000, 3_890],
            vec![],
            vec![4]
        ]
    );
    assert!(sinks.iter().all(|sink| {
        let sink = sink.lock().unwrap();
        sink.finished == !sink.columns.is_empty()
    }));
    assert_eq!(server.open_results(), 0);
}

#[tokio::test]
async fn script_export_stops_when_a_later_set_fails() {
    let (session, server) = open(None).await;
    let mut script = session.script("results 3 error; rows 1", OnError::Stop);
    let error = script.next_export(collect().0).await.unwrap().unwrap_err();
    assert!(
        matches!(error, ExportError::Query(Error::Database(_))),
        "{error:?}"
    );
    assert!(script.next_export(collect().0).await.is_none());
    assert_eq!(server.executed(), ["results 3 error"]);
}

#[tokio::test]
async fn script_export_stops_at_the_first_error() {
    let (session, server) = open(None).await;
    let mut script = session.script("rows 1; bad; rows 2", OnError::Stop);
    assert!(script.next_export(collect().0).await.unwrap().is_ok());
    let error = script.next_export(collect().0).await.unwrap().unwrap_err();
    assert!(
        matches!(error, ExportError::Query(Error::Database(_))),
        "{error:?}"
    );
    assert!(script.next_export(collect().0).await.is_none());
    assert_eq!(server.executed(), ["rows 1", "bad"]);
}

#[tokio::test]
async fn script_export_can_go_on_after_errors() {
    let (session, server) = open(None).await;
    let mut script = session.script("bad; rows 2", OnError::Continue);
    assert!(script.next_export(collect().0).await.unwrap().is_err());
    assert_eq!(
        script.next_export(collect().0).await.unwrap().unwrap().rows,
        2
    );
    assert!(script.next_export(collect().0).await.is_none());
    assert_eq!(server.executed(), ["bad", "rows 2"]);
}

#[tokio::test]
async fn script_export_stops_after_a_failed_write_even_when_going_on() {
    let (session, server) = open(None).await;
    let mut script = session.script("rows 20000; rows 1", OnError::Continue);
    let error = script
        .next_export(Box::new(DiskFull {
            batches_before_failing: 0,
        }))
        .await
        .unwrap()
        .unwrap_err();
    assert!(matches!(error, ExportError::Write(_)), "{error:?}");
    assert!(script.next_export(collect().0).await.is_none());
    assert_eq!(server.executed(), ["rows 20000"]);
}

#[tokio::test]
async fn script_export_stops_after_a_lost_connection_even_when_going_on() {
    let (session, server) = open(None).await;
    let mut script = session.script("lose_connection; rows 1", OnError::Continue);
    let error = script.next_export(collect().0).await.unwrap().unwrap_err();
    assert!(
        matches!(error, ExportError::Query(Error::ConnectionLost { .. })),
        "{error:?}"
    );
    assert!(script.next_export(collect().0).await.is_none());
    assert_eq!(server.executed(), ["lose_connection"]);
}

#[tokio::test]
async fn script_export_closes_an_open_result_first() {
    let (session, _server) = open(None).await;
    let mut script = session.script("rows 5000; rows 1", OnError::Stop);
    let mut first = script.next().await.unwrap().unwrap();
    until(&first, |status| status.state == RunState::Reading).await;
    assert_eq!(
        script.next_export(collect().0).await.unwrap().unwrap().rows,
        1
    );
    assert_eq!(
        first.finished().await.state,
        RunState::Closed(CloseReason::NextStatement)
    );
}

// Real clock, as in `cancel_stops_an_export`.
#[tokio::test]
async fn cancel_stops_a_script_export() {
    let (session, server) = open(None).await;
    let script = tokio::spawn({
        let session = session.clone();
        async move {
            let mut script = session.script("rows 100000 delay 200; rows 1", OnError::Continue);
            let first = script.next_export(collect().0).await.unwrap();
            let second = script.next_export(collect().0).await;
            (first, second.is_none())
        }
    });
    sleep(Duration::from_millis(300)).await;
    session.cancel().await.unwrap();
    let (first, stopped) = script.await.unwrap();
    assert!(
        matches!(first, Err(ExportError::Query(Error::Cancelled))),
        "{first:?}"
    );
    assert!(stopped);
    assert_eq!(server.executed(), ["rows 100000 delay 200"]);
}
