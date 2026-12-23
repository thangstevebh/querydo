//! The read-only flag, transaction status and column origins on the test SQL Server, beyond the
//! shared suite.

mod common;

use common::{Server, connect_with, exec, int, run};
use qd_core::{Error, RelationColumn, RelationKind, TransactionStatus};
use qd_driver::Session;
use qd_driver_sqlserver::SqlServerDriver;

/// The server has no read-only mode for a session; `qd-sql` is the only guard, so the driver itself
/// still runs a write.
#[tokio::test(flavor = "multi_thread")]
async fn the_read_only_flag_leaves_the_guard_to_qd_sql() {
    let (mut config, secret) = Server::SqlServer2022.settings();
    config.read_only = true;
    let mut session = connect_with(&config, secret.as_ref()).await;
    exec(session.as_mut(), "create table #qd_flag (n int)").await;
    exec(session.as_mut(), "insert into #qd_flag values (1)").await;
    assert_eq!(
        int(session.as_mut(), "select count(*) from #qd_flag").await,
        1
    );
    session.close().await.unwrap();
}

/// The engine tells the user a transaction was lost from the status before the loss.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_keeps_the_last_status() {
    let mut session = Server::SqlServer2022.connect().await;
    let spid = int(session.as_mut(), "select cast(@@spid as int)").await;
    exec(session.as_mut(), "begin transaction").await;
    let mut admin = Server::SqlServer2022.connect().await;
    exec(admin.as_mut(), &format!("kill {spid}")).await;
    admin.close().await.unwrap();
    match run(session.as_mut(), "select 1").await {
        Err(Error::ConnectionLost { .. }) => {}
        other => panic!("expected ConnectionLost, got {other:?}"),
    }
    assert_eq!(
        session.transaction_status(),
        Some(TransactionStatus::Active)
    );
    let _ = session.close().await;
}

type Named = Option<(String, String)>;

async fn origins_of(session: &mut dyn Session, sql: &str) -> qd_core::Result<Vec<Named>> {
    let introspector = qd_driver::Driver::introspector(&SqlServerDriver::new());
    let origins = introspector.query_origins(session, sql).await?;
    Ok(origins
        .into_iter()
        .map(|origin| {
            origin.map(
                |RelationColumn {
                     namespace,
                     relation,
                     kind,
                     column,
                 }| {
                    assert_eq!((namespace.as_str(), kind), ("dbo", RelationKind::Table));
                    (relation, column)
                },
            )
        })
        .collect())
}

fn named(relation: &str, column: &str) -> Named {
    Some((relation.to_owned(), column.to_owned()))
}

/// What `sys.dm_exec_describe_first_result_set` reports in browse mode: the base table behind a
/// view, a CTE or a derived table; nothing for an expression, a union, or a table of another
/// database. Nothing runs.
#[tokio::test(flavor = "multi_thread")]
async fn origins_name_what_the_server_reports() {
    let mut session = Server::SqlServer2022.connect().await;
    let s = session.as_mut();
    for sql in [
        "drop view if exists dbo.qd_or_v",
        "drop table if exists dbo.qd_or_t, dbo.qd_or_u",
        "create table dbo.qd_or_t (id int primary key, v nvarchar(10))",
        "create table dbo.qd_or_u (id int primary key, t_id int, w nvarchar(10))",
        "create view dbo.qd_or_v as select id, v from dbo.qd_or_t",
        "create table #qd_or_temp (id int)",
    ] {
        exec(s, sql).await;
    }
    let cases: Vec<(&str, Vec<Named>)> = vec![
        (
            "select * from dbo.qd_or_t",
            vec![named("qd_or_t", "id"), named("qd_or_t", "v")],
        ),
        (
            "select id as k from qd_or_t x",
            vec![named("qd_or_t", "id")],
        ),
        (
            "select t.v, u.w from qd_or_t t join qd_or_u u on u.t_id = t.id",
            vec![named("qd_or_t", "v"), named("qd_or_u", "w")],
        ),
        (
            "select id, v from qd_or_v",
            vec![named("qd_or_t", "id"), named("qd_or_t", "v")],
        ),
        (
            "select upper(v), id + 1, count(*), 'x' from qd_or_t group by v, id",
            vec![None, None, None, None],
        ),
        (
            "with c as (select * from qd_or_t) select id from c",
            vec![named("qd_or_t", "id")],
        ),
        (
            "select id from (select * from qd_or_t) s",
            vec![named("qd_or_t", "id")],
        ),
        (
            "select id from qd_or_t union all select id from qd_or_u",
            vec![None],
        ),
        (
            "select distinct v from qd_or_t",
            vec![named("qd_or_t", "v")],
        ),
        ("select id from #qd_or_temp", vec![None]),
        ("select name from master.sys.databases", vec![None]),
        (
            "select id from qd_or_t; select w from qd_or_u",
            vec![named("qd_or_t", "id")],
        ),
        ("insert into qd_or_t values (1, N'x')", vec![]),
    ];
    for (sql, expected) in cases {
        assert_eq!(
            origins_of(s, sql)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}")),
            expected,
            "{sql}"
        );
    }
    assert_eq!(
        int(s, "select count(*) from qd_or_t").await,
        0,
        "nothing ran"
    );
    for sql in ["select from", "select * from qd_or_nope"] {
        match origins_of(s, sql).await {
            Err(Error::Database(db)) => assert!(db.code.is_some(), "{sql}: {db:?}"),
            other => panic!("{sql}: expected the server's error, got {other:?}"),
        }
    }
    assert_eq!(int(s, "select 1").await, 1, "the session goes on");
    for sql in [
        "drop view dbo.qd_or_v",
        "drop table dbo.qd_or_t, dbo.qd_or_u",
    ] {
        exec(s, sql).await;
    }
    session.close().await.unwrap();
}
