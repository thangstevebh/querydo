//! Read-only sessions, transaction status and column origins on the test PostgreSQL, beyond the
//! shared suite.

mod common;

use common::{connect, int, run, settings};
use qd_core::{
    ColumnOrigin, ConnectErrorKind, Error, RelationColumn, RelationKind, TransactionStatus,
};
use qd_driver::{Driver, Outcome, Session};
use qd_driver_postgres::PostgresDriver;

const REASON: &str =
    "default_transaction_read_only was turned off; querydo closed the read-only session";

async fn connect_read_only() -> Box<dyn Session> {
    let (mut config, secret) = settings();
    config.read_only = true;
    PostgresDriver::new()
        .connect(&config, secret.as_ref())
        .await
        .expect("connect read-only")
}

fn lost_message<T: std::fmt::Debug>(result: qd_core::Result<T>) -> String {
    match result {
        Err(Error::ConnectionLost { message }) => message,
        other => panic!("expected ConnectionLost, got {other:?}"),
    }
}

#[tokio::test]
async fn turning_read_only_off_says_why_the_session_closed() {
    let mut session = connect_read_only().await;
    let result = run(session.as_mut(), "set default_transaction_read_only = off").await;
    assert_eq!(lost_message(result), REASON);
    assert_eq!(
        lost_message(run(session.as_mut(), "select 1").await),
        REASON
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn keeping_read_only_on_keeps_the_session() {
    let mut session = connect_read_only().await;
    for sql in [
        "set default_transaction_read_only = on",
        "set default_transaction_read_only = true",
        "set default_transaction_read_only to 1",
        "begin",
        "set local default_transaction_read_only = on",
        "commit",
        "set client_encoding = 'UTF8'",
        "set application_name = 'qd read-only test'",
        "reset application_name",
    ] {
        run(session.as_mut(), sql)
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    assert_eq!(int(session.as_mut(), "select 1::int8").await, 1);
    session.close().await.unwrap();
}

#[tokio::test]
async fn a_session_without_the_flag_may_turn_it_off() {
    let mut session = connect().await;
    run(session.as_mut(), "set default_transaction_read_only = on")
        .await
        .unwrap();
    run(session.as_mut(), "set default_transaction_read_only = off")
        .await
        .unwrap();
    assert_eq!(int(session.as_mut(), "select 1::int8").await, 1);
    session.close().await.unwrap();
}

#[tokio::test]
async fn a_read_only_connection_still_reports_connect_errors() {
    let (mut config, _) = settings();
    config.read_only = true;
    let error = PostgresDriver::new()
        .connect(&config, Some(&"not the password".to_owned().into()))
        .await
        .err()
        .expect("a wrong password must fail");
    assert!(
        matches!(
            error,
            Error::Connect {
                kind: ConnectErrorKind::Auth,
                ..
            }
        ),
        "{error:?}"
    );
}

/// Writes the server lets through on a read-only session, because they turn read-only off for one
/// transaction inside one statement. The driver cannot see them; `qd-sql` refuses `CALL` and `DO`
/// on a read-only connection. Kept to learn if the server changes.
#[tokio::test]
async fn call_and_do_can_write_inside_one_statement() {
    let table = "qd_driver_ro_holes";
    let mut admin = connect().await;
    for sql in [
        format!("drop table if exists {table}"),
        format!("create table {table} (n int)"),
        format!(
            "create or replace procedure {table}_write() language plpgsql as $$ \
             begin commit; set transaction read write; insert into {table} values (1); end $$"
        ),
    ] {
        run(admin.as_mut(), &sql).await.unwrap();
    }

    let mut session = connect_read_only().await;
    run(session.as_mut(), &format!("call {table}_write()"))
        .await
        .expect("CALL");
    run(
        session.as_mut(),
        &format!(
            "do $$ begin commit; set transaction read write; \
             insert into {table} values (2); end $$"
        ),
    )
    .await
    .expect("DO");
    assert_eq!(int(session.as_mut(), "select 1::int8").await, 1);
    session.close().await.unwrap();

    let count = format!("select count(*)::int8 from {table}");
    assert_eq!(int(admin.as_mut(), &count).await, 2);
    for sql in [
        format!("drop procedure if exists {table}_write()"),
        format!("drop table if exists {table}"),
    ] {
        run(admin.as_mut(), &sql).await.unwrap();
    }
    admin.close().await.unwrap();
}

#[tokio::test]
async fn transaction_status_after_each_kind_of_end() {
    let mut session = connect().await;
    let status = |session: &dyn Session| session.transaction_status();
    assert_eq!(status(session.as_ref()), Some(TransactionStatus::Idle));

    run(session.as_mut(), "begin").await.unwrap();
    run(session.as_mut(), "begin").await.unwrap();
    assert_eq!(
        status(session.as_ref()),
        Some(TransactionStatus::Active),
        "a second BEGIN only warns"
    );
    let error = run(session.as_mut(), "select 1 / 0").await.unwrap_err();
    assert!(matches!(error, Error::Database(_)), "{error:?}");
    assert_eq!(status(session.as_ref()), Some(TransactionStatus::Failed));
    let error = run(session.as_mut(), "select 1").await.unwrap_err();
    assert_eq!(common::database_code(&error), Some("25P02"));
    assert_eq!(status(session.as_ref()), Some(TransactionStatus::Failed));
    let (outcome, _) = run(session.as_mut(), "commit").await.unwrap();
    assert!(
        matches!(&outcome, Outcome::Command { tag: Some(tag), .. } if tag == "ROLLBACK"),
        "COMMIT of a failed transaction rolls back: {outcome:?}"
    );
    assert_eq!(status(session.as_ref()), Some(TransactionStatus::Idle));

    run(session.as_mut(), "begin").await.unwrap();
    {
        let mut execution = session
            .execute("select n from generate_series(1, 100000) n")
            .await
            .unwrap();
        execution.next_batch(10).await.unwrap();
        execution.close().await.unwrap();
    }
    assert_eq!(
        status(session.as_ref()),
        Some(TransactionStatus::Active),
        "closing a result early keeps the transaction"
    );
    let error = run(session.as_mut(), "selec").await.unwrap_err();
    assert!(matches!(error, Error::Database(_)), "{error:?}");
    assert_eq!(status(session.as_ref()), Some(TransactionStatus::Failed));
    run(session.as_mut(), "rollback").await.unwrap();
    assert_eq!(status(session.as_ref()), Some(TransactionStatus::Idle));

    run(session.as_mut(), "start transaction").await.unwrap();
    run(session.as_mut(), "end").await.unwrap();
    assert_eq!(status(session.as_ref()), Some(TransactionStatus::Idle));
    session.close().await.unwrap();
}

#[tokio::test]
async fn a_cancel_inside_a_transaction_fails_it() {
    let mut session = connect().await;
    run(session.as_mut(), "begin").await.unwrap();
    let canceller = session.canceller();
    let cancel = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        canceller.cancel().await
    });
    let error = run(session.as_mut(), "select pg_sleep(10)")
        .await
        .unwrap_err();
    cancel.await.unwrap().unwrap();
    assert!(matches!(error, Error::Cancelled), "{error:?}");
    assert_eq!(
        session.transaction_status(),
        Some(TransactionStatus::Failed)
    );
    run(session.as_mut(), "rollback").await.unwrap();
    assert_eq!(session.transaction_status(), Some(TransactionStatus::Idle));
    session.close().await.unwrap();
}

const SCHEMA: &str = "qd_m4_origins";

async fn origins_of(session: &mut dyn Session, sql: &str) -> Vec<Option<RelationColumn>> {
    let pairs: Vec<(u32, i16)> = {
        let mut execution = session
            .execute(sql)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        let columns = match execution.outcome() {
            Outcome::Rows { columns } => columns.clone(),
            other => panic!("{sql}: expected rows, got {other:?}"),
        };
        execution.close().await.unwrap();
        columns
            .iter()
            .map(|column| match column.origin {
                Some(ColumnOrigin::Oid { table, column }) => (table, column),
                _ => (0, 0),
            })
            .collect()
    };
    let introspector = PostgresDriver::new().introspector();
    introspector
        .origins(session, &pairs)
        .await
        .expect("origins")
}

fn named(origins: &[Option<RelationColumn>]) -> Vec<String> {
    origins
        .iter()
        .map(|origin| match origin {
            Some(origin) => format!(
                "{}.{}.{} ({:?})",
                origin.namespace, origin.relation, origin.column, origin.kind
            ),
            None => "-".to_owned(),
        })
        .collect()
}

#[tokio::test]
async fn origins_name_the_table_column_behind_each_result_column() {
    let mut session = connect().await;
    let ns = SCHEMA;
    for sql in [
        format!("drop schema if exists {ns} cascade"),
        format!("create schema {ns}"),
        format!("create table {ns}.orders (id int primary key, status text, note text)"),
        format!("create table {ns}.lines (order_id int, line int, qty int)"),
        format!("create view {ns}.open_orders as select id, status from {ns}.orders"),
        format!(
            "create materialized view {ns}.counts as select status, count(*) n from {ns}.orders group by status"
        ),
        format!("create table {ns}.parts (id int, at date) partition by range (at)"),
        format!(
            "create table {ns}.parts_2026 partition of {ns}.parts for values from ('2026-01-01') to ('2027-01-01')"
        ),
        format!("create sequence {ns}.seq"),
        "create schema \"Odd \"\"Schema\"\"\"".to_owned(),
        "create table \"Odd \"\"Schema\"\"\".\"T 1\" (\"Col \"\"x\"\"\" int)".to_owned(),
        format!("create table {ns}.dropped (a int, b int)"),
    ] {
        run(session.as_mut(), &sql)
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }

    let cases: Vec<(String, Vec<&str>)> = vec![
        (
            format!("select id, status, id + 1, upper(note), 1 from {ns}.orders"),
            vec![
                "qd_m4_origins.orders.id (Table)",
                "qd_m4_origins.orders.status (Table)",
                "-",
                "-",
                "-",
            ],
        ),
        (
            format!("select x.id as k from {ns}.orders x"),
            vec!["qd_m4_origins.orders.id (Table)"],
        ),
        (
            format!("select o.id, l.qty from {ns}.orders o join {ns}.lines l on l.order_id = o.id"),
            vec![
                "qd_m4_origins.orders.id (Table)",
                "qd_m4_origins.lines.qty (Table)",
            ],
        ),
        (
            format!("select * from {ns}.open_orders"),
            vec![
                "qd_m4_origins.open_orders.id (View)",
                "qd_m4_origins.open_orders.status (View)",
            ],
        ),
        (
            format!("select status from {ns}.counts"),
            vec!["qd_m4_origins.counts.status (MaterializedView)"],
        ),
        (
            format!("with c as (select * from {ns}.orders) select id from c"),
            vec!["qd_m4_origins.orders.id (Table)"],
        ),
        (
            format!("select id from (select * from {ns}.orders) s"),
            vec!["qd_m4_origins.orders.id (Table)"],
        ),
        (
            format!("select id from {ns}.orders union all select order_id from {ns}.lines"),
            vec!["-"],
        ),
        (
            format!("select distinct status from {ns}.orders"),
            vec!["qd_m4_origins.orders.status (Table)"],
        ),
        (
            format!("select id from {ns}.parts"),
            vec!["qd_m4_origins.parts.id (Table)"],
        ),
        (
            format!("select id from {ns}.parts_2026"),
            vec!["qd_m4_origins.parts_2026.id (Table)"],
        ),
        (format!("select last_value from {ns}.seq"), vec!["-"]),
        (
            "select * from \"Odd \"\"Schema\"\"\".\"T 1\"".to_owned(),
            vec!["Odd \"Schema\".T 1.Col \"x\" (Table)"],
        ),
    ];
    for (sql, expected) in &cases {
        let found = origins_of(session.as_mut(), sql).await;
        assert_eq!(named(&found), *expected, "{sql}");
    }

    let introspector = PostgresDriver::new().introspector();
    assert_eq!(
        introspector.origins(session.as_mut(), &[]).await.unwrap(),
        Vec::new()
    );
    let before = origins_of(session.as_mut(), &format!("select a, b from {ns}.dropped")).await;
    assert_eq!(before.iter().flatten().count(), 2);
    let pairs: Vec<(u32, i16)> = {
        let sql = format!("select a, b, a from {ns}.dropped");
        let mut execution = session.execute(&sql).await.unwrap();
        let columns = match execution.outcome() {
            Outcome::Rows { columns } => columns.clone(),
            other => panic!("expected rows, got {other:?}"),
        };
        execution.close().await.unwrap();
        columns
            .iter()
            .map(|column| match column.origin {
                Some(ColumnOrigin::Oid { table, column }) => (table, column),
                ref other => panic!("expected an OID origin, got {other:?}"),
            })
            .collect()
    };
    run(
        session.as_mut(),
        &format!("alter table {ns}.dropped drop column b"),
    )
    .await
    .unwrap();
    let after = introspector
        .origins(session.as_mut(), &pairs)
        .await
        .unwrap();
    assert_eq!(
        named(&after),
        [
            "qd_m4_origins.dropped.a (Table)",
            "-",
            "qd_m4_origins.dropped.a (Table)"
        ],
        "a dropped column names nothing; order and repeats follow the input"
    );
    run(session.as_mut(), &format!("drop table {ns}.dropped"))
        .await
        .unwrap();
    let gone = introspector
        .origins(session.as_mut(), &pairs)
        .await
        .unwrap();
    assert_eq!(gone, [None, None, None], "a dropped table names nothing");
    assert_eq!(
        introspector
            .origins(session.as_mut(), &[(u32::MAX, i16::MAX)])
            .await
            .unwrap(),
        [None]
    );

    for sql in [
        format!("drop schema if exists {ns} cascade"),
        "drop schema if exists \"Odd \"\"Schema\"\"\" cascade".to_owned(),
    ] {
        run(session.as_mut(), &sql).await.unwrap();
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn temporary_tables_name_their_session_schema() {
    let mut session = connect().await;
    run(session.as_mut(), "create temp table qd_m4_temp (id int)")
        .await
        .unwrap();
    let found = origins_of(session.as_mut(), "select id from qd_m4_temp").await;
    match found.as_slice() {
        [Some(origin)] => {
            assert!(origin.namespace.starts_with("pg_temp_"), "{origin:?}");
            assert_eq!(
                (
                    origin.relation.as_str(),
                    origin.column.as_str(),
                    origin.kind
                ),
                ("qd_m4_temp", "id", RelationKind::Table)
            );
        }
        other => panic!("expected one origin, got {other:?}"),
    }
    session.close().await.unwrap();
}
