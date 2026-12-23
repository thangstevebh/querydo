//! `insert_rows` by `COPY … FROM STDIN` on the test PostgreSQL, beyond the shared suite: a `COPY`
//! that ends before the server reads any data leaves the session usable (`vendor/README.md`,
//! `copy_in`).

mod common;

use std::time::{Duration, Instant};

use common::{connect, int, run, settings};
use qd_core::{Error, TransactionStatus};
use qd_driver::{Driver, InsertTarget, Session};
use qd_driver_postgres::PostgresDriver;

fn target(table: &str) -> InsertTarget {
    InsertTarget {
        schema: None,
        table: table.to_owned(),
        columns: vec!["n".to_owned()],
    }
}

fn numbers(count: usize) -> Vec<Vec<Option<String>>> {
    (1..=count).map(|n| vec![Some(n.to_string())]).collect()
}

async fn still_usable(session: &mut dyn Session) {
    assert_eq!(int(session, "select 1").await, 1);
    assert_eq!(session.transaction_status(), Some(TransactionStatus::Idle));
}

#[tokio::test]
async fn a_cancelled_copy_leaves_the_session_usable() {
    let mut session = connect().await;
    let canceller = session.canceller();
    for sql in [
        "create temp table qd_copy_slow (n int)",
        "create function pg_temp.qd_hold() returns trigger language plpgsql as \
         $$ begin perform pg_sleep(30); return null; end $$",
        "create trigger qd_hold before insert on qd_copy_slow \
         for each statement execute function pg_temp.qd_hold()",
        "begin",
    ] {
        run(session.as_mut(), sql).await.expect(sql);
    }
    // The trigger holds the copy before the server reads any of the data.
    let rows = numbers(3);
    let slow = target("qd_copy_slow");
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(1_000)).await;
        let started = Instant::now();
        canceller.cancel().await.expect("cancel");
        started
    };
    let (result, started) = tokio::join!(session.insert_rows(&slow, &rows), cancel);
    let error = result.expect_err("cancelled");
    assert!(matches!(error.error, Error::Cancelled), "{error:?}");
    assert_eq!(error.row, None);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(
        session.transaction_status(),
        Some(TransactionStatus::Failed)
    );
    run(session.as_mut(), "rollback").await.expect("rollback");
    still_usable(session.as_mut()).await;
    assert_eq!(
        int(session.as_mut(), "select count(*) from qd_copy_slow").await,
        0
    );
    let inserted = session.insert_rows(&slow, &[]).await.expect("no rows");
    assert_eq!(inserted, 0);
    session.close().await.expect("close");
}

#[tokio::test]
async fn a_copy_refused_at_its_start_leaves_the_session_usable() {
    let table = format!("qd_copy_refused_{}", std::process::id());
    let mut admin = connect().await;
    run(admin.as_mut(), &format!("create table {table} (n int)"))
        .await
        .expect("create");
    let (mut config, secret) = settings();
    config.read_only = true;
    let mut session = PostgresDriver::new()
        .connect(&config, secret.as_ref())
        .await
        .expect("connect read-only");
    for _ in 0..3 {
        let error = session
            .insert_rows(&target(&table), &numbers(2))
            .await
            .expect_err("a read-only session");
        match &error.error {
            Error::Database(db) => assert_eq!(db.code.as_deref(), Some("25006"), "{db}"),
            other => panic!("{other:?}"),
        }
        still_usable(session.as_mut()).await;
    }
    run(session.as_mut(), "begin").await.expect("begin");
    let error = session
        .insert_rows(&target(&table), &numbers(2))
        .await
        .expect_err("a read-only session");
    assert!(matches!(error.error, Error::Database(_)), "{error:?}");
    run(session.as_mut(), "rollback").await.expect("rollback");
    still_usable(session.as_mut()).await;
    session.close().await.expect("close");
    run(admin.as_mut(), &format!("drop table {table}"))
        .await
        .expect("drop");
    admin.close().await.expect("close");
}

#[tokio::test]
async fn a_copy_refused_mid_data_leaves_the_session_usable() {
    let mut session = connect().await;
    run(session.as_mut(), "create temp table qd_copy_bad (n int)")
        .await
        .expect("create");
    // Over one chunk of data, so the server refuses a row while more is on its way.
    let mut rows = numbers(300_000);
    rows[250_000][0] = Some("x".to_owned());
    let error = session
        .insert_rows(&target("qd_copy_bad"), &rows)
        .await
        .expect_err("x is not an integer");
    assert_eq!(error.row, Some(250_000));
    assert_eq!(error.column.as_deref(), Some("n"));
    still_usable(session.as_mut()).await;
    assert_eq!(
        int(session.as_mut(), "select count(*) from qd_copy_bad").await,
        0
    );
    let inserted = session
        .insert_rows(&target("qd_copy_bad"), &numbers(10))
        .await
        .expect("good rows");
    assert_eq!(inserted, 10);
    session.close().await.expect("close");
}
