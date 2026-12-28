//! Tags, errors, cancel and transactions.

mod common;

use std::future::poll_fn;
use std::task::Poll;
use std::time::{Duration, Instant};

use common::{TempDir, database_code, int, run};
use qd_core::{Error, Value};
use qd_driver::Outcome;

fn command(outcome: &Outcome) -> (Option<&str>, Option<u64>) {
    match outcome {
        Outcome::Command { tag, rows_affected } => (tag.as_deref(), *rows_affected),
        other => panic!("expected a command, got {other:?}"),
    }
}

#[tokio::test]
async fn tags_count_only_rows_the_statement_writes() {
    let dir = TempDir::new("tags");
    let mut session = common::create(&dir).await;
    let cases: &[(&str, Option<&str>)] = &[
        ("create table t(x integer primary key, y unique)", None),
        ("insert into t(y) values (1), (2), (3)", Some("INSERT 3")),
        // changes() still says 3 here; the tag must not.
        ("create table log(z)", None),
        ("update t set y = y where 0", Some("UPDATE 0")),
        (
            "create trigger tr after update on t begin insert into log values (new.x); end",
            None,
        ),
        // The trigger writes 3 more rows; they are not this statement's.
        ("update t set y = y + 10", Some("UPDATE 3")),
        ("replace into t(x, y) values (1, 100)", Some("INSERT 1")),
        (
            "insert into t(y) values (12) on conflict(y) do update set y = 20",
            Some("INSERT 1"),
        ),
        ("delete from t where x = 3", Some("DELETE 1")),
        (
            "with d as (select 2 as x) delete from t where x in (select x from d)",
            Some("DELETE 1"),
        ),
        (
            "-- a comment first\ninsert into log values (9)",
            Some("INSERT 1"),
        ),
        ("create table t2 as select * from t", None),
        ("drop table t2", None),
        ("begin", None),
        ("savepoint a", None),
        ("release a", None),
        ("commit", None),
        ("pragma user_version = 3", None),
        ("vacuum", None),
        ("analyze", None),
        ("", None),
        ("-- only a comment", None),
    ];
    for (sql, tag) in cases {
        let (outcome, rows) = run(session.as_mut(), sql).await.expect(sql);
        assert!(rows.is_empty(), "{sql}");
        let (got, rows_affected) = command(&outcome);
        assert_eq!(got, *tag, "{sql}");
        let count = tag.map(|tag| tag.rsplit(' ').next().unwrap().parse::<u64>().unwrap());
        assert_eq!(rows_affected, count, "{sql}");
    }
    // 3 from the trigger on UPDATE, 1 from the trigger on the upsert's DO UPDATE, 1 inserted.
    assert_eq!(int(session.as_mut(), "select count(*) from log").await, 5);
}

#[tokio::test]
async fn returning_writes_even_when_closed_before_the_first_batch() {
    let dir = TempDir::new("returning");
    let mut session = common::create(&dir).await;
    run(session.as_mut(), "create table t(x)").await.unwrap();
    let mut execution = session
        .execute("insert into t values (1), (2), (3) returning x")
        .await
        .unwrap();
    assert!(matches!(execution.outcome(), Outcome::Rows { .. }));
    execution.close().await.unwrap();
    drop(execution);
    assert_eq!(int(session.as_mut(), "select count(*) from t").await, 3);
}

#[tokio::test]
async fn errors_keep_the_session() {
    let dir = TempDir::new("errors");
    let mut session = common::create(&dir).await;
    run(session.as_mut(), "create table u(x unique)")
        .await
        .unwrap();
    run(session.as_mut(), "insert into u values (1)")
        .await
        .unwrap();

    let error = run(session.as_mut(), "select 'ẅ', nope from u")
        .await
        .unwrap_err();
    let Error::Database(db) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(
        (db.code.as_deref(), db.message.as_str(), db.position),
        (Some("1"), "no such column: nope", Some(13))
    );

    let error = run(session.as_mut(), "select * from nope")
        .await
        .unwrap_err();
    let Error::Database(db) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(
        (db.message.as_str(), db.position),
        ("no such table: nope", None)
    );

    let error = run(session.as_mut(), "insert into u values (1)")
        .await
        .unwrap_err();
    assert_eq!(database_code(&error), Some("2067"), "{error}");
    assert_eq!(error.to_string(), "UNIQUE constraint failed: u.x (2067)");

    let error = run(session.as_mut(), "select ?").await.unwrap_err();
    assert!(matches!(error, Error::Unsupported(_)), "{error:?}");
    let error = run(session.as_mut(), "select :name").await.unwrap_err();
    assert!(matches!(error, Error::Unsupported(_)), "{error:?}");

    assert_eq!(int(session.as_mut(), "select 7").await, 7);
}

/// Rows read before an error come first; the error follows with the next batch.
#[tokio::test]
async fn an_error_mid_result_comes_after_the_rows_before_it() {
    let dir = TempDir::new("midresult");
    let mut session = common::create(&dir).await;
    let sql = "with recursive n(x) as (select 1 union all select x + 1 from n where x < 5) \
               select case when x = 3 then abs(-9223372036854775808) else x end from n";
    let mut execution = session.execute(sql).await.unwrap();
    let rows = execution.next_batch(10).await.unwrap();
    assert_eq!(rows, [vec![Value::Int(1)], vec![Value::Int(2)]]);
    let error = execution.next_batch(10).await.unwrap_err();
    assert_eq!(error.to_string(), "integer overflow (1)");
    execution.close().await.unwrap();
    drop(execution);
    assert_eq!(int(session.as_mut(), "select 8").await, 8);
}

#[tokio::test]
async fn cancel_stops_a_write_running_inside_execute() {
    let dir = TempDir::new("cancelwrite");
    let mut session = common::create(&dir).await;
    run(session.as_mut(), "create table t(x)").await.unwrap();
    let canceller = session.canceller();
    let endless = "insert into t select x from \
                   (with recursive c(x) as (select 1 union all select x + 1 from c) select x from c)";
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        canceller.cancel().await.unwrap();
        Instant::now()
    };
    let write = async {
        let result = session.execute(endless).await.map(|_| ());
        (result, Instant::now())
    };
    let (cancelled, (result, returned)) = tokio::join!(cancel, write);
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert!(returned - cancelled < Duration::from_millis(100));
    // The statement was rolled back.
    assert_eq!(int(session.as_mut(), "select count(*) from t").await, 0);
}

/// SQLite forgets an interrupt that comes before the first step of a statement, and the thread of
/// the session needs a moment to get there.
#[tokio::test]
async fn a_cancel_right_after_the_statement_was_sent_is_not_lost() {
    let dir = TempDir::new("cancelearly");
    let mut session = common::create(&dir).await;
    run(session.as_mut(), "create table t(x)").await.unwrap();
    let canceller = session.canceller();
    let write = format!("insert into t {}", common::SLOW_QUERY);
    for sql in [common::SLOW_QUERY, &write] {
        for attempt in 0..100 {
            let mut executing = session.execute(sql);
            // The first poll sends the statement to the thread.
            let sent = poll_fn(|cx| Poll::Ready(executing.as_mut().poll(cx).is_pending())).await;
            assert!(sent, "{sql}");
            canceller.cancel().await.unwrap();
            let result = tokio::time::timeout(Duration::from_secs(5), executing).await;
            let result = result.unwrap_or_else(|_| panic!("attempt {attempt} runs on: {sql}"));
            assert!(matches!(result.map(drop), Err(Error::Cancelled)), "{sql}");
        }
    }
    assert_eq!(int(session.as_mut(), "select count(*) from t").await, 0);
}

#[tokio::test]
async fn cancel_between_batches_and_while_idle() {
    let dir = TempDir::new("cancelidle");
    let mut session = common::create(&dir).await;
    let canceller = session.canceller();
    let sql = "with recursive n(x) as (select 1 union all select x + 1 from n where x < 100000) \
               select x from n";
    let mut execution = session.execute(sql).await.unwrap();
    assert_eq!(execution.next_batch(100).await.unwrap().len(), 100);
    canceller.cancel().await.unwrap();
    let error = execution.next_batch(100).await.unwrap_err();
    assert!(matches!(error, Error::Cancelled), "{error:?}");
    execution.close().await.unwrap();
    drop(execution);

    // With nothing running, a cancel is not left over for the next statement.
    canceller.cancel().await.unwrap();
    assert_eq!(int(session.as_mut(), "select 9").await, 9);
}

#[tokio::test]
async fn the_user_transaction_is_left_alone() {
    let dir = TempDir::new("transaction");
    let mut session = common::create(&dir).await;
    run(session.as_mut(), "create table t(x)").await.unwrap();
    run(session.as_mut(), "begin").await.unwrap();
    run(session.as_mut(), "insert into t values (1)")
        .await
        .unwrap();
    assert_eq!(int(session.as_mut(), "select count(*) from t").await, 1);

    let mut other = common::connect(&common::config(&dir.path("test.db"), &[])).await;
    assert_eq!(int(other.as_mut(), "select count(*) from t").await, 0);

    run(session.as_mut(), "rollback").await.unwrap();
    assert_eq!(int(session.as_mut(), "select count(*) from t").await, 0);
    other.close().await.unwrap();
    session.close().await.unwrap();
}

/// A statement whose `execute` future was dropped keeps running on the thread until `close()`
/// interrupts it.
#[tokio::test]
async fn close_stops_a_statement_left_running() {
    let dir = TempDir::new("closerunning");
    let mut session = common::create(&dir).await;
    let pending = tokio::time::timeout(
        Duration::from_millis(200),
        session.execute(common::SLOW_QUERY),
    )
    .await
    .is_err();
    assert!(pending, "the slow query finished");
    let started = Instant::now();
    session.close().await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
}
