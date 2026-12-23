//! `client_encoding` must stay UTF8.

mod common;

use common::{connect, int, run};
use qd_core::Error;

const REASON: &str =
    "client_encoding was changed to LATIN1; querydo needs UTF8, so the session was closed";

fn lost_message(result: qd_core::Result<impl std::fmt::Debug>) -> String {
    match result {
        Err(Error::ConnectionLost { message }) => message,
        other => panic!("expected ConnectionLost, got {other:?}"),
    }
}

#[tokio::test]
async fn leaving_utf8_closes_the_session() {
    let mut session = connect().await;
    let result = run(session.as_mut(), "set client_encoding = 'LATIN1'").await;
    assert_eq!(lost_message(result), REASON);
    let result = run(session.as_mut(), "select 1").await;
    assert_eq!(lost_message(result), REASON);
}

#[tokio::test]
async fn a_statement_after_the_change_never_runs() {
    let table = "qd_driver_encoding_insert";
    let mut other = connect().await;
    run(other.as_mut(), &format!("drop table if exists {table}"))
        .await
        .unwrap();
    run(other.as_mut(), &format!("create table {table} (v text)"))
        .await
        .unwrap();

    let mut session = connect().await;
    let _ = run(session.as_mut(), "set client_encoding = 'LATIN1'").await;
    let _ = run(
        session.as_mut(),
        &format!("insert into {table} values ('Café')"),
    )
    .await;
    let count = int(other.as_mut(), &format!("select count(*) from {table}")).await;
    run(other.as_mut(), &format!("drop table {table}"))
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn a_change_inside_a_query_closes_the_session() {
    let mut session = connect().await;
    let result = run(
        session.as_mut(),
        "select set_config('client_encoding', 'LATIN1', false), 'Café'",
    )
    .await;
    assert_eq!(lost_message(result), REASON);
}

#[tokio::test]
async fn staying_on_utf8_keeps_the_session() {
    let mut session = connect().await;
    for sql in [
        "set client_encoding = 'UTF8'",
        "set client_encoding = 'unicode'",
        "reset client_encoding",
        "set client_encoding to default",
        "set application_name = 'qd-driver-encoding'",
    ] {
        run(session.as_mut(), sql).await.expect(sql);
    }
    assert_eq!(int(session.as_mut(), "select 1").await, 1);
}
