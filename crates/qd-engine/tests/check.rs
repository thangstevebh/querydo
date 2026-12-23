//! A statement checked before it runs, against the fake driver on tokio's paused clock: what is not
//! sent, the queue of the metadata connection, its time limit, and the session's flag for missing
//! names.

use std::sync::Arc;
use std::time::Duration;

use qd_core::{Checked, ConnectionConfig, DbError, DbKind, Unchecked};
use qd_driver::testing::{FakeAnswer, FakeDriver, FakeServer};
use qd_engine::{
    CHECK_MAX_BYTES, CHECK_TIMEOUT, Engine, Metadata, RunState, Secrets, SessionHandle,
    SessionOptions, Settings,
};
use tokio::time::{Instant, sleep};

fn engine_of(kind: DbKind) -> (Engine, Arc<FakeServer>) {
    let driver = FakeDriver::new(kind);
    let server = driver.server();
    (
        Engine::new(vec![Box::new(driver)], Settings::default()),
        server,
    )
}

async fn connected(kind: DbKind) -> (Engine, Metadata, Arc<FakeServer>) {
    let (engine, server) = engine_of(kind);
    let metadata = engine.metadata(&ConnectionConfig::new(kind));
    metadata.connect(&Secrets::default()).await.unwrap();
    (engine, metadata, server)
}

fn missing(code: &str, message: &str) -> FakeAnswer {
    FakeAnswer::Error(DbError {
        code: Some(code.to_owned()),
        message: message.to_owned(),
        detail: None,
        hint: None,
        position: Some(8),
    })
}

fn not_checked(reason: Unchecked) -> Checked {
    Checked::Unchecked(reason)
}

#[tokio::test(start_paused = true)]
async fn the_server_answers_fine_or_with_its_error() {
    let (_engine, metadata, server) = connected(DbKind::Postgres).await;
    server.answer(
        "select nope",
        missing("42703", "column \"nope\" does not exist"),
    );
    assert_eq!(metadata.check(1, "select 1", true).await, Checked::Fine);
    match metadata.check(1, "selec 1", true).await {
        Checked::Problem {
            error,
            missing_name: false,
        } => {
            assert_eq!(error.code.as_deref(), Some("42601"));
            assert_eq!(error.position, Some(1));
        }
        other => panic!("{other:?}"),
    }
    match metadata.check(1, "select nope from t", true).await {
        Checked::Problem {
            error,
            missing_name: true,
        } => assert_eq!(error.position, Some(8)),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        server.checked(),
        ["select 1", "selec 1", "select nope from t"]
    );
    assert!(server.executed().is_empty(), "a check runs nothing");
}

#[tokio::test(start_paused = true)]
async fn names_off_keep_only_errors_that_are_not_about_names() {
    let (_engine, metadata, server) = connected(DbKind::Postgres).await;
    server.answer(
        "select * from tmp",
        missing("42P01", "relation \"tmp\" does not exist"),
    );
    assert_eq!(
        metadata.check(1, "select * from tmp", false).await,
        Checked::Fine
    );
    assert!(matches!(
        metadata.check(1, "selec 1", false).await,
        Checked::Problem {
            missing_name: false,
            ..
        }
    ));
}

#[tokio::test(start_paused = true)]
async fn empty_long_and_password_statements_are_not_sent() {
    let (_engine, metadata, server) = connected(DbKind::Postgres).await;
    for empty in ["", "  \n", "-- note\n/* more */", ";", "-- a\n;\n"] {
        assert_eq!(
            metadata.check(1, empty, true).await,
            not_checked(Unchecked::Empty),
            "{empty:?}"
        );
    }
    let longest = format!("select 1{}", " ".repeat(CHECK_MAX_BYTES - "select 1".len()));
    assert_eq!(longest.len(), CHECK_MAX_BYTES);
    assert_eq!(metadata.check(1, &longest, true).await, Checked::Fine);
    let longer = format!("{longest} ");
    assert_eq!(
        metadata.check(1, &longer, true).await,
        not_checked(Unchecked::TooLong)
    );
    for secret in [
        "alter role app password 'hunter2'",
        "create user app identified by 'hunter2'",
        "select passwd from users",
    ] {
        assert_eq!(
            metadata.check(1, secret, true).await,
            not_checked(Unchecked::Password),
            "{secret}"
        );
    }
    assert_eq!(server.checked(), [longest], "only the 64 KB statement went");
}

#[tokio::test(start_paused = true)]
async fn nothing_is_checked_or_opened_while_not_connected() {
    let (engine, server) = engine_of(DbKind::Postgres);
    let metadata = engine.metadata(&ConnectionConfig::new(DbKind::Postgres));
    assert_eq!(
        metadata.check(1, "select 1", true).await,
        not_checked(Unchecked::NotConnected)
    );
    assert_eq!(
        server.open_sessions(),
        0,
        "a check never opens the connection"
    );
    assert!(!metadata.is_connected());

    metadata.connect(&Secrets::default()).await.unwrap();
    metadata.close().await.unwrap();
    assert_eq!(
        metadata.check(1, "select 1", true).await,
        not_checked(Unchecked::NotConnected)
    );
    assert!(server.checked().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_slow_server_is_cancelled_after_the_limit_and_the_connection_stays() {
    let (_engine, metadata, server) = connected(DbKind::Postgres).await;
    let started = Instant::now();
    assert_eq!(
        metadata.check(1, "sleep 60000", true).await,
        not_checked(Unchecked::TimedOut)
    );
    let took = started.elapsed();
    assert!(
        took >= CHECK_TIMEOUT && took < CHECK_TIMEOUT + Duration::from_secs(1),
        "{took:?}"
    );
    assert!(server.journal().contains(&"cancel".to_owned()));
    assert!(metadata.is_connected());
    assert_eq!(metadata.check(1, "select 1", true).await, Checked::Fine);
    assert_eq!(metadata.namespaces().await.unwrap().len(), 0);
}

/// A check waits behind a slow read of the catalog. A newer check of the same tab takes the
/// place of the one still queued; another tab's check keeps its own.
#[tokio::test(start_paused = true)]
async fn a_newer_check_of_the_same_origin_takes_the_queued_ones_place() {
    let (_engine, metadata, server) = connected(DbKind::Postgres).await;
    server.set_meta_delay(Duration::from_millis(500));
    let read = {
        let metadata = metadata.clone();
        tokio::spawn(async move { metadata.namespaces().await.map(|n| n.len()) })
    };
    sleep(Duration::from_millis(1)).await;
    let check = |origin: u64, sql: &'static str| {
        let metadata = metadata.clone();
        tokio::spawn(async move {
            let checked = metadata.check(origin, sql, true).await;
            (checked, Instant::now())
        })
    };
    let started = Instant::now();
    let first = check(1, "rows 1");
    sleep(Duration::from_millis(1)).await;
    let other = check(2, "rows 2");
    sleep(Duration::from_millis(1)).await;
    let newer = check(1, "rows 3");
    let (replaced, at) = first.await.unwrap();
    assert_eq!(replaced, not_checked(Unchecked::Replaced));
    assert!(
        at - started < Duration::from_millis(100),
        "answered as it was replaced"
    );
    let (checked, at) = newer.await.unwrap();
    assert_eq!(checked, Checked::Fine);
    assert!(
        at - started >= Duration::from_millis(400),
        "it waited for the read"
    );
    assert_eq!(other.await.unwrap().0, Checked::Fine);
    read.await.unwrap().unwrap();
    assert_eq!(
        server.checked(),
        ["rows 3", "rows 2"],
        "the newer check takes the first one's turn"
    );
}

/// Both checks wait behind a slow read; the first loses the connection, and the second dies
/// with the actor.
#[tokio::test(start_paused = true)]
async fn a_lost_connection_ends_the_check_and_the_ones_queued() {
    let (_engine, metadata, server) = connected(DbKind::Postgres).await;
    server.answer("select gone", FakeAnswer::Lost);
    server.set_meta_delay(Duration::from_millis(100));
    let read = {
        let metadata = metadata.clone();
        tokio::spawn(async move { metadata.namespaces().await.map(|n| n.len()) })
    };
    sleep(Duration::from_millis(1)).await;
    let check = |origin: u64, sql: &'static str| {
        let metadata = metadata.clone();
        tokio::spawn(async move { metadata.check(origin, sql, true).await })
    };
    let lost = check(1, "select gone");
    sleep(Duration::from_millis(1)).await;
    let queued = check(2, "rows 2");
    read.await.unwrap().unwrap();
    assert_eq!(lost.await.unwrap(), not_checked(Unchecked::ConnectionLost));
    assert_eq!(
        queued.await.unwrap(),
        not_checked(Unchecked::ConnectionLost)
    );
    assert!(!metadata.is_connected());
    assert_eq!(server.checked(), ["select gone"]);
    assert_eq!(
        metadata.check(3, "rows 1", true).await,
        not_checked(Unchecked::NotConnected)
    );
}

#[tokio::test(start_paused = true)]
async fn mysql_says_which_statements_it_cannot_check() {
    let (_engine, metadata, server) = connected(DbKind::MySql).await;
    server.answer(
        "use shop",
        FakeAnswer::Error(DbError {
            code: Some("1295".to_owned()),
            message: "This command is not supported in the prepared statement protocol yet"
                .to_owned(),
            detail: None,
            hint: None,
            position: None,
        }),
    );
    assert_eq!(
        metadata.check(1, "use shop", true).await,
        not_checked(Unchecked::NotPreparable)
    );
}

async fn open(engine: &Engine, kind: DbKind, read_only: bool) -> SessionHandle {
    let mut config = ConnectionConfig::new(kind);
    config.read_only = read_only;
    engine
        .open(&config, &Secrets::default(), engine.session_options())
        .await
        .unwrap()
}

async fn finish(session: &SessionHandle, sql: &str) -> RunState {
    let mut run = session.run(sql).await.unwrap();
    run.load_all();
    run.finished().await.state
}

#[tokio::test(start_paused = true)]
async fn a_session_stops_checking_names_once_it_sees_its_own() {
    let (engine, _server) = engine_of(DbKind::Postgres);
    let session = open(&engine, DbKind::Postgres, false).await;
    assert!(session.check_names());
    finish(&session, "select 1").await;
    finish(&session, "insert into t values (1)").await;
    finish(&session, "create table t (x int)").await;
    assert!(
        session.check_names(),
        "committed at once: the metadata connection sees it"
    );
    assert_eq!(
        finish(&session, "create temp table x (n int)").await,
        RunState::Done
    );
    assert!(!session.check_names());
    finish(&session, "select 1").await;
    assert!(!session.check_names(), "to the end of the session");
    assert!(open(&engine, DbKind::Postgres, false).await.check_names());
}

#[tokio::test(start_paused = true)]
async fn a_failed_statement_counts_once_sent() {
    let (engine, _server) = engine_of(DbKind::Postgres);
    let session = open(&engine, DbKind::Postgres, false).await;
    assert!(matches!(
        finish(&session, "set search_path to shop").await,
        RunState::Failed(_)
    ));
    assert!(!session.check_names());
}

#[tokio::test(start_paused = true)]
async fn a_schema_change_in_an_open_transaction_counts() {
    let (engine, _server) = engine_of(DbKind::Postgres);
    let session = open(&engine, DbKind::Postgres, false).await;
    finish(&session, "begin").await;
    finish(&session, "select 1").await;
    assert!(session.check_names());
    finish(&session, "create table t (x int)").await;
    assert!(!session.check_names());
}

#[tokio::test(start_paused = true)]
async fn a_statement_never_sent_leaves_the_flag() {
    let (engine, server) = engine_of(DbKind::Postgres);
    let session = open(&engine, DbKind::Postgres, true).await;
    assert!(session.run("create temp table x (n int)").await.is_err());
    assert!(session.check_names());
    assert!(server.executed().iter().all(|sql| !sql.contains("temp")));
}

#[tokio::test(start_paused = true)]
async fn the_shell_passes_the_sessions_flag_to_the_check() {
    let (engine, metadata, server) = connected(DbKind::SqlServer).await;
    // The fake marks a missing name by PostgreSQL's codes, whatever the kind.
    server.answer(
        "select * from #t",
        missing("42P01", "Invalid object name '#t'."),
    );
    let session = open(&engine, DbKind::SqlServer, false).await;
    let sql = "select * from #t";
    assert!(matches!(
        metadata.check(7, sql, session.check_names()).await,
        Checked::Problem {
            missing_name: true,
            ..
        }
    ));
    finish(&session, "create table #t (x int)").await;
    assert_eq!(
        metadata.check(7, sql, session.check_names()).await,
        Checked::Fine
    );
}

#[tokio::test(start_paused = true)]
async fn session_options_do_not_matter_to_the_flag() {
    let (engine, _server) = engine_of(DbKind::MySql);
    let session = engine
        .open(
            &ConnectionConfig::new(DbKind::MySql),
            &Secrets::default(),
            SessionOptions {
                manual_commit: true,
                ..engine.session_options()
            },
        )
        .await
        .unwrap();
    finish(&session, "select 1").await;
    assert!(session.check_names());
    finish(&session, "use shop").await;
    assert!(!session.check_names());
}
