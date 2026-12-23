//! Statements beyond the shared suite.

mod common;

use std::time::Duration;

use common::{connect, database_code, int, run};
use qd_core::{Error, Value};
use qd_driver::Outcome;

fn command(outcome: &Outcome) -> (Option<&str>, Option<u64>) {
    match outcome {
        Outcome::Command { tag, rows_affected } => (tag.as_deref(), *rows_affected),
        other => panic!("expected a command, got {other:?}"),
    }
}

#[tokio::test]
async fn special_statements_run_with_their_tags() {
    let mut session = connect().await;
    let cases = [
        ("drop table if exists qd_driver_special", "DROP TABLE"),
        ("create table qd_driver_special (n int)", "CREATE TABLE"),
        (
            "insert into qd_driver_special select generate_series(1, 1000)",
            "INSERT 0 1000",
        ),
        ("vacuum qd_driver_special", "VACUUM"),
        (
            "create index concurrently qd_driver_special_n on qd_driver_special (n)",
            "CREATE INDEX",
        ),
        ("begin", "BEGIN"),
        (
            "update qd_driver_special set n = n + 1 where n < 4",
            "UPDATE 3",
        ),
        ("commit", "COMMIT"),
        ("set application_name = 'qd-driver-test'", "SET"),
        ("do $$ begin raise notice 'hello'; end $$", "DO"),
        ("listen qd_driver_channel", "LISTEN"),
        (
            "create table qd_driver_special_copy as select * from qd_driver_special",
            "SELECT 1000",
        ),
        (
            "drop table qd_driver_special, qd_driver_special_copy",
            "DROP TABLE",
        ),
    ];
    for (sql, tag) in cases {
        let (outcome, rows) = run(session.as_mut(), sql).await.expect(sql);
        assert_eq!(command(&outcome).0, Some(tag), "{sql}");
        assert!(rows.is_empty(), "{sql}");
    }

    let (outcome, rows) = run(session.as_mut(), "show application_name")
        .await
        .unwrap();
    assert!(matches!(outcome, Outcome::Rows { .. }));
    assert_eq!(rows, [vec![Value::Text("qd-driver-test".into())]]);

    let (_, rows) = run(session.as_mut(), "explain analyze select 1")
        .await
        .unwrap();
    assert!(!rows.is_empty());
}

#[tokio::test]
async fn command_reports_tag_and_count() {
    let mut session = connect().await;
    let (outcome, _) = run(session.as_mut(), "create temp table qd_tag (n int)")
        .await
        .unwrap();
    assert_eq!(command(&outcome), (Some("CREATE TABLE"), None));
    let (outcome, _) = run(session.as_mut(), "insert into qd_tag values (1), (2), (3)")
        .await
        .unwrap();
    assert_eq!(command(&outcome), (Some("INSERT 0 3"), Some(3)));
    let (outcome, _) = run(session.as_mut(), "delete from qd_tag where n > 1")
        .await
        .unwrap();
    assert_eq!(command(&outcome), (Some("DELETE 2"), Some(2)));
    let (outcome, _) = run(session.as_mut(), "").await.unwrap();
    assert_eq!(command(&outcome), (None, None));
}

#[tokio::test]
async fn small_batches_from_the_first_request() {
    let mut session = connect().await;
    let mut execution = session
        .execute("select n from generate_series(1, 500) n")
        .await
        .unwrap();
    let mut values = Vec::new();
    loop {
        let batch = execution.next_batch(150).await.unwrap();
        assert!(batch.len() <= 150);
        if batch.is_empty() {
            break;
        }
        values.extend(batch.into_iter().map(|row| row[0].clone()));
    }
    assert_eq!(values, (1..=500).map(Value::Int).collect::<Vec<_>>());
    execution.close().await.unwrap();
}

#[tokio::test]
async fn refused_statements_keep_the_session() {
    let mut session = connect().await;
    run(session.as_mut(), "create temp table qd_copy (n int)")
        .await
        .unwrap();
    for sql in [
        "copy qd_copy from stdin",
        "copy qd_copy to stdout",
        "select $1::int",
    ] {
        match run(session.as_mut(), sql).await {
            Err(Error::Unsupported(_)) => {}
            other => panic!("{sql}: expected Unsupported, got {other:?}"),
        }
        assert_eq!(int(session.as_mut(), "select 1").await, 1, "after {sql}");
    }

    let error = run(session.as_mut(), "select 1; select 2")
        .await
        .unwrap_err();
    assert_eq!(database_code(&error), Some("42601"));
    assert_eq!(int(session.as_mut(), "select 2").await, 2);
}

#[tokio::test]
async fn errors_keep_the_server_details() {
    let mut session = connect().await;
    match run(session.as_mut(), "select * from qd_driver_nowhere").await {
        Err(Error::Database(db)) => {
            assert_eq!(db.code.as_deref(), Some("42P01"));
            assert_eq!(db.position, Some(15));
            assert!(db.message.contains("qd_driver_nowhere"));
        }
        other => panic!("expected a database error, got {other:?}"),
    }
}

#[tokio::test]
async fn user_transaction_is_left_alone() {
    let mut mine = connect().await;
    let mut other = connect().await;
    run(
        mine.as_mut(),
        "create table if not exists qd_driver_tx (n int)",
    )
    .await
    .unwrap();
    run(mine.as_mut(), "truncate qd_driver_tx").await.unwrap();

    run(mine.as_mut(), "begin").await.unwrap();
    run(mine.as_mut(), "insert into qd_driver_tx values (1)")
        .await
        .unwrap();
    let mut execution = mine.execute("select n from qd_driver_tx").await.unwrap();
    assert_eq!(execution.next_batch(10).await.unwrap().len(), 1);
    execution.close().await.unwrap();
    drop(execution);

    assert_eq!(
        int(other.as_mut(), "select count(*) from qd_driver_tx").await,
        0
    );
    let (_, rows) = run(mine.as_mut(), "select now() = statement_timestamp()")
        .await
        .unwrap();
    assert_eq!(
        rows,
        [vec![Value::Bool(false)]],
        "still inside the transaction"
    );
    run(mine.as_mut(), "rollback").await.unwrap();
    assert_eq!(
        int(mine.as_mut(), "select count(*) from qd_driver_tx").await,
        0
    );
    run(mine.as_mut(), "drop table qd_driver_tx").await.unwrap();
}

#[tokio::test]
async fn returning_runs_even_when_closed_before_the_first_batch() {
    let mut session = connect().await;
    run(session.as_mut(), "create temp table qd_returning (n int)")
        .await
        .unwrap();

    let mut execution = session
        .execute("insert into qd_returning select generate_series(1, 1000) returning n")
        .await
        .unwrap();
    execution.close().await.unwrap();
    drop(execution);
    assert_eq!(
        int(session.as_mut(), "select count(*) from qd_returning").await,
        1000
    );

    let execution = session
        .execute("insert into qd_returning select generate_series(1, 500) returning n")
        .await
        .unwrap();
    drop(execution);
    assert_eq!(
        int(session.as_mut(), "select count(*) from qd_returning").await,
        1500
    );
}

#[tokio::test]
async fn statement_timeout_is_not_a_cancel() {
    let mut session = connect().await;
    run(session.as_mut(), "set statement_timeout = 100")
        .await
        .unwrap();
    let error = run(session.as_mut(), "select pg_sleep(5)")
        .await
        .unwrap_err();
    assert_eq!(database_code(&error), Some("57014"), "{error:?}");
    run(session.as_mut(), "reset statement_timeout")
        .await
        .unwrap();
}

#[tokio::test]
async fn cancel_before_the_first_batch() {
    let mut session = connect().await;
    let canceller = session.canceller();
    let mut execution = session.execute("select pg_sleep(30)").await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    canceller.cancel().await.unwrap();
    assert!(matches!(
        execution.next_batch(10).await,
        Err(Error::Cancelled)
    ));
    execution.close().await.unwrap();
    drop(execution);
    assert_eq!(int(session.as_mut(), "select 1").await, 1);
}

#[tokio::test]
async fn terminated_backend_is_a_lost_connection() {
    let mut killer = connect().await;

    let mut idle = connect().await;
    let pid = int(idle.as_mut(), "select pg_backend_pid()").await;
    int(
        killer.as_mut(),
        &format!("select pg_terminate_backend({pid})::int"),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    for _ in 0..2 {
        assert!(matches!(
            idle.execute("select 1").await.err(),
            Some(Error::ConnectionLost { .. })
        ));
    }

    let mut busy = connect().await;
    let pid = int(busy.as_mut(), "select pg_backend_pid()").await;
    let mut execution = busy.execute("select pg_sleep(30)").await.unwrap();
    let kill = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        int(
            killer.as_mut(),
            &format!("select pg_terminate_backend({pid})::int"),
        )
        .await
    };
    let (read, _) = tokio::join!(execution.next_batch(10), kill);
    assert!(
        matches!(read, Err(Error::ConnectionLost { .. })),
        "{read:?}"
    );
    drop(execution);
    assert!(matches!(
        busy.execute("select 1").await.err(),
        Some(Error::ConnectionLost { .. })
    ));
}
