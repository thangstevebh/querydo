//! Manual commit, idle rollback, a transaction lost with its connection and the read-only checks,
//! through the engine against the databases of `docker/compose.yml` and a SQLite file.

mod common;

use std::time::Duration;

use common::int;
use common::meta::{Server, Target};
use qd_core::{Error, TransactionStatus, Value};
use qd_engine::{
    CloseReason, Engine, RunState, Secrets, SessionHandle, SessionOptions, Settings, TransactionEnd,
};

const ALL: [Server; 5] = [
    Server::Postgres,
    Server::MySql,
    Server::MariaDb,
    Server::Sqlite,
    Server::SqlServer2022,
];

fn options(manual_commit: bool, idle_rollback: Option<Duration>) -> SessionOptions {
    SessionOptions {
        idle_close: None,
        confirm: false,
        manual_commit,
        idle_rollback,
    }
}

async fn open(target: &Target, options: SessionOptions, read_only: bool) -> SessionHandle {
    let (mut config, secret) = target.config(false);
    config.read_only = read_only;
    Engine::with_default_drivers(Settings::default())
        .open(&config, &Secrets::database(secret.clone()), options)
        .await
        .unwrap_or_else(|error| panic!("{:?}: {error}", target.server))
}

/// A session of its own that sees only what is committed; for SQLite it creates the file. SQL
/// Server reads at SNAPSHOT, where READ COMMITTED would wait for the other session's locks.
async fn observer(target: &Target, table: &str) -> SessionHandle {
    let session = match target.server {
        Server::Sqlite => target.admin().await,
        _ => open(target, options(false, None), false).await,
    };
    exec(&session, &format!("drop table if exists {table}")).await;
    exec(&session, &format!("create table {table} (n int)")).await;
    if matches!(target.server, Server::SqlServer2022) {
        exec(&session, "set transaction isolation level snapshot").await;
    }
    session
}

async fn finish(session: &SessionHandle, sql: &str) -> RunState {
    let mut run = session.run(sql).await.unwrap();
    run.load_all();
    run.finished().await.state
}

async fn exec(session: &SessionHandle, sql: &str) {
    assert_eq!(finish(session, sql).await, RunState::Done, "{sql}");
}

async fn rows(session: &SessionHandle, table: &str) -> i64 {
    int(session, &format!("select count(*) from {table}")).await
}

fn ended(session: &SessionHandle) -> Option<TransactionEnd> {
    session.transaction().borrow().ended.clone()
}

/// MySQL's `connection_id()` is unsigned.
async fn session_id(session: &SessionHandle, sql: &str) -> u64 {
    let mut run = session.run(sql).await.unwrap();
    assert_eq!(run.finished().await.state, RunState::Done, "{sql}");
    match run.buffer().rows(0..1).get(0).map(|row| &row[..]) {
        Some([Value::Int(n)]) => u64::try_from(*n).unwrap(),
        Some([Value::UInt(n)]) => *n,
        other => panic!("{sql}: expected one integer, got {other:?}"),
    }
}

async fn clean(observer: SessionHandle, table: &str) {
    exec(&observer, &format!("drop table if exists {table}")).await;
    observer.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn manual_commit_keeps_changes_until_commit() {
    let table = "qd_engine_tx_manual";
    for server in ALL {
        let target = Target::new(server, "tx-manual");
        let observer = observer(&target, table).await;
        let manual = open(&target, options(true, None), false).await;
        let insert = |n: i64| format!("insert into {table} values ({n})");

        exec(&manual, &insert(1)).await;
        exec(&manual, &insert(2)).await;
        let state = manual.transaction().borrow().clone();
        assert_eq!(
            (state.status, state.statements),
            (TransactionStatus::Active, 2),
            "{server:?}"
        );
        assert_eq!(
            rows(&observer, table).await,
            0,
            "{server:?}: not committed yet"
        );
        manual.commit().await.unwrap();
        assert_eq!(
            ended(&manual),
            Some(TransactionEnd::Committed { statements: 2 }),
            "{server:?}"
        );
        assert_eq!(rows(&observer, table).await, 2, "{server:?}");

        exec(&manual, &insert(3)).await;
        manual.rollback().await.unwrap();
        assert_eq!(
            ended(&manual),
            Some(TransactionEnd::RolledBack { statements: 1 })
        );
        assert_eq!(rows(&observer, table).await, 2, "{server:?}: rolled back");

        exec(&manual, &insert(4)).await;
        let missing = finish(&manual, "insert into qd_engine_no_such_table values (1)").await;
        assert!(matches!(missing, RunState::Failed(_)), "{server:?}");
        let failed = matches!(server, Server::Postgres);
        let expected = if failed {
            TransactionStatus::Failed
        } else {
            TransactionStatus::Active
        };
        assert_eq!(manual.transaction().borrow().status, expected, "{server:?}");
        manual.commit().await.unwrap();
        let (end, kept) = if failed {
            (TransactionEnd::CommitRolledBack { statements: 2 }, 2)
        } else {
            (TransactionEnd::Committed { statements: 2 }, 3)
        };
        assert_eq!(ended(&manual), Some(end), "{server:?}");
        assert_eq!(rows(&observer, table).await, kept, "{server:?}");

        manual.close().await.unwrap();
        clean(observer, table).await;
    }
}

/// The transaction bar counts a statement still reading its rows, and once only when it ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_statement_still_reading_counts_in_the_open_transaction() {
    let table = "qd_engine_tx_reading";
    let digit = "(select 0 n union all select 1 union all select 2 union all select 3 \
                 union all select 4 union all select 5 union all select 6 union all select 7 \
                 union all select 8 union all select 9)";
    let many = format!("select a.n from {digit} a, {digit} b, {digit} c, {digit} d, {digit} e");
    for server in ALL {
        let target = Target::new(server, "tx-reading");
        let observer = observer(&target, table).await;
        let manual = open(&target, options(true, None), false).await;
        exec(&manual, &format!("insert into {table} values (1)")).await;
        assert_eq!(manual.transaction().borrow().statements, 1, "{server:?}");

        let mut open = manual.run(&many).await.unwrap();
        let status = open
            .status()
            .wait_for(|status| status.loaded > 0)
            .await
            .unwrap()
            .clone();
        assert_eq!(status.state, RunState::Reading, "{server:?}");
        let state = manual.transaction().borrow().clone();
        assert_eq!(
            (state.status, state.statements),
            (TransactionStatus::Active, 2),
            "{server:?}"
        );

        manual.commit().await.unwrap();
        assert_eq!(
            open.finished().await.state,
            RunState::Closed(CloseReason::NextStatement),
            "{server:?}"
        );
        assert_eq!(
            ended(&manual),
            Some(TransactionEnd::Committed { statements: 2 }),
            "{server:?}"
        );
        assert_eq!(rows(&observer, table).await, 1, "{server:?}");

        exec(&manual, &format!("insert into {table} values (2)")).await;
        let mut read = manual.run("select n from (select 1 n) t").await.unwrap();
        read.load_all();
        assert_eq!(read.finished().await.state, RunState::Done, "{server:?}");
        assert_eq!(manual.transaction().borrow().statements, 2, "{server:?}");
        manual.rollback().await.unwrap();
        assert_eq!(
            ended(&manual),
            Some(TransactionEnd::RolledBack { statements: 2 }),
            "{server:?}"
        );

        manual.close().await.unwrap();
        clean(observer, table).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_begin_before_a_statement_that_cannot_run_in_one() {
    let table = "qd_engine_tx_vacuum";
    for (server, sql) in [
        (Server::Postgres, format!("vacuum {table}")),
        (Server::Sqlite, "vacuum".to_owned()),
        (Server::Sqlite, "pragma user_version = 3".to_owned()),
        // A `SELECT` that reads no table opens no implicit transaction.
        (Server::SqlServer2022, "select 1".to_owned()),
        (Server::SqlServer2022, "set nocount on".to_owned()),
    ] {
        let target = Target::new(server, "tx-vacuum");
        let observer = observer(&target, table).await;
        let manual = open(&target, options(true, None), false).await;
        exec(&manual, &sql).await;
        assert!(
            !manual.transaction().borrow().is_open(),
            "{server:?}: {sql}"
        );
        exec(&manual, &format!("insert into {table} values (1)")).await;
        assert!(manual.transaction().borrow().is_open(), "{server:?}");
        manual.rollback().await.unwrap();
        manual.close().await.unwrap();
        clean(observer, table).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_forgotten_transaction_rolls_back() {
    let table = "qd_engine_tx_idle";
    for server in ALL {
        let target = Target::new(server, "tx-idle");
        let observer = observer(&target, table).await;
        let limit = Duration::from_millis(800);
        let manual = open(&target, options(true, Some(limit)), false).await;
        exec(&manual, &format!("insert into {table} values (1)")).await;
        tokio::time::sleep(limit * 2).await;
        assert_eq!(
            ended(&manual),
            Some(TransactionEnd::IdleRollback {
                statements: 1,
                after: limit
            }),
            "{server:?}"
        );
        assert_eq!(rows(&observer, table).await, 0, "{server:?}");
        exec(&manual, &format!("insert into {table} values (2)")).await;
        manual.commit().await.unwrap();
        assert_eq!(
            rows(&observer, table).await,
            1,
            "{server:?}: the session goes on"
        );
        manual.close().await.unwrap();
        clean(observer, table).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_lost_with_a_transaction_open_loses_it() {
    let table = "qd_engine_tx_lost";
    for (server, whoami, kill) in [
        (
            Server::Postgres,
            "select pg_backend_pid()",
            "select pg_terminate_backend",
        ),
        (Server::MySql, "select connection_id()", "kill"),
        (Server::MariaDb, "select connection_id()", "kill"),
        (Server::SqlServer2022, "select cast(@@spid as int)", "kill"),
    ] {
        let target = Target::new(server, "tx-lost");
        let observer = observer(&target, table).await;
        let manual = open(&target, options(true, None), false).await;
        let id = session_id(&manual, whoami).await;
        exec(&manual, &format!("insert into {table} values (1)")).await;
        let statements = manual.transaction().borrow().statements;
        // MySQL and SQL Server open the transaction at the first statement that reads a table;
        // the engine sends `BEGIN` before the PostgreSQL `SELECT`.
        let expected = if matches!(server, Server::Postgres) {
            2
        } else {
            1
        };
        assert_eq!(statements, expected, "{server:?}");
        let kill = match server {
            Server::Postgres => format!("{kill}({id})"),
            _ => format!("{kill} {id}"),
        };
        finish(&observer, &kill).await;

        let lost = Error::TransactionLost { statements };
        assert_eq!(
            finish(&manual, "commit").await,
            RunState::Failed(lost.clone()),
            "{server:?}"
        );
        assert_eq!(ended(&manual), Some(TransactionEnd::Lost { statements }));
        assert_eq!(manual.run("select 1").await.err(), Some(lost), "{server:?}");
        assert_eq!(rows(&observer, table).await, 0, "{server:?}");
        clean(observer, table).await;
    }
}

/// `commit()` closes the result still open first; the close finds the connection gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_that_closes_an_open_result_hears_the_transaction_was_lost() {
    let table = "qd_engine_tx_lost_open";
    let digit = "(select 0 n union all select 1 union all select 2 union all select 3 \
                 union all select 4 union all select 5 union all select 6 union all select 7 \
                 union all select 8 union all select 9)";
    // More rows than the client and the socket can hold, so the close has to reach the server.
    let many = format!(
        "select a.n from {digit} a, {digit} b, {digit} c, {digit} d, {digit} e, {digit} f, \
         {digit} g"
    );
    for (server, whoami, kill, many) in [
        (
            Server::Postgres,
            "select pg_backend_pid()",
            "select pg_terminate_backend",
            "select generate_series(1, 10000000)",
        ),
        (Server::MySql, "select connection_id()", "kill", &*many),
        (Server::MariaDb, "select connection_id()", "kill", &*many),
        (
            Server::SqlServer2022,
            "select cast(@@spid as int)",
            "kill",
            &*many,
        ),
    ] {
        let target = Target::new(server, "tx-lost-open");
        let observer = observer(&target, table).await;
        let manual = open(&target, options(true, None), false).await;
        let id = session_id(&manual, whoami).await;
        exec(&manual, &format!("insert into {table} values (1)")).await;
        let mut open = manual.run(many).await.unwrap();
        open.status()
            .wait_for(|status| status.loaded > 0)
            .await
            .unwrap();
        let statements = manual.transaction().borrow().statements;
        let kill = match server {
            Server::Postgres => format!("{kill}({id})"),
            _ => format!("{kill} {id}"),
        };
        finish(&observer, &kill).await;

        let lost = Error::TransactionLost { statements };
        assert_eq!(manual.commit().await, Err(lost.clone()), "{server:?}");
        assert_eq!(
            ended(&manual),
            Some(TransactionEnd::Lost { statements }),
            "{server:?}"
        );
        assert_eq!(
            open.finished().await.state,
            RunState::Closed(CloseReason::NextStatement),
            "{server:?}"
        );
        assert_eq!(manual.run("select 1").await.err(), Some(lost), "{server:?}");
        assert_eq!(rows(&observer, table).await, 0, "{server:?}");
        clean(observer, table).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql_reports_the_commit_before_ddl_and_switches_autocommit() {
    let table = "qd_engine_tx_ddl";
    for server in [Server::MySql, Server::MariaDb] {
        let target = Target::new(server, "tx-ddl");
        let observer = observer(&target, table).await;
        let manual = open(&target, options(true, None), false).await;
        exec(&manual, &format!("insert into {table} values (1)")).await;
        exec(
            &manual,
            "create table if not exists qd_engine_tx_made (n int)",
        )
        .await;
        assert_eq!(
            ended(&manual),
            Some(TransactionEnd::ImplicitCommit {
                statements: 1,
                verb: "CREATE".into()
            }),
            "{server:?}"
        );
        assert_eq!(
            rows(&observer, table).await,
            1,
            "{server:?}: committed by the DDL"
        );
        exec(&manual, "drop table qd_engine_tx_made").await;

        manual.set_manual_commit(false).await.unwrap();
        exec(&manual, &format!("insert into {table} values (2)")).await;
        assert_eq!(
            rows(&observer, table).await,
            2,
            "{server:?}: auto-commit again"
        );
        manual.set_manual_commit(true).await.unwrap();
        exec(&manual, &format!("insert into {table} values (3)")).await;
        assert_eq!(rows(&observer, table).await, 2, "{server:?}: manual again");
        assert_eq!(
            manual.set_manual_commit(false).await,
            Err(Error::TransactionOpen { statements: 1 })
        );
        manual.rollback().await.unwrap();
        manual.close().await.unwrap();
        clean(observer, table).await;
    }
}

const READ_ONLY_DATABASE_DROP: &str = "if db_id(N'qd_engine_ro') is not null \
     begin alter database qd_engine_ro set read_write with rollback immediate; \
     drop database qd_engine_ro; end";

#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_connection_blocks_writes_and_explains_refusals() {
    let table = "qd_engine_tx_ro";
    let function = "qd_engine_write";
    for server in ALL {
        let target = Target::new(server, "tx-read-only");
        let observer = observer(&target, table).await;
        let writes = match server {
            Server::Postgres => {
                exec(&observer, "create sequence if not exists qd_engine_seq").await;
                Some(("select nextval('qd_engine_seq')", "25006"))
            }
            Server::MySql | Server::MariaDb => {
                // Creating a function with binary logging on takes SUPER.
                let admin = target.admin().await;
                exec(&admin, &format!("drop function if exists {function}")).await;
                exec(
                    &admin,
                    &format!(
                        "create function {function}() returns int deterministic modifies sql \
                         data begin insert into {table} values (9); return 1; end"
                    ),
                )
                .await;
                admin.close().await.unwrap();
                Some(("select qd_engine_write()", "1792"))
            }
            Server::Sqlite => None,
            // SQL Server has no read-only session; the refusal it has is that of a database set
            // `READ_ONLY`.
            Server::SqlServer2022 => {
                let admin = target.admin().await;
                for sql in [
                    READ_ONLY_DATABASE_DROP,
                    "create database qd_engine_ro",
                    "exec qd_engine_ro.sys.sp_executesql N'create sequence dbo.qd_engine_seq'",
                    "alter database qd_engine_ro set read_only with rollback immediate",
                ] {
                    exec(&admin, sql).await;
                }
                admin.close().await.unwrap();
                Some((
                    "select next value for qd_engine_ro.dbo.qd_engine_seq",
                    "3906",
                ))
            }
        };
        let session = open(&target, options(false, None), true).await;
        assert_eq!(
            session
                .run(&format!("select 1;\ninsert into {table} values (1)"))
                .await
                .err(),
            Some(Error::ReadOnly {
                line: 2,
                verb: "INSERT".into(),
                turns_off: false
            }),
            "{server:?}"
        );
        exec(&session, &format!("select count(*) from {table}")).await;
        if let Some((sql, code)) = writes {
            let RunState::Failed(Error::ReadOnlyRefused(error)) = finish(&session, sql).await
            else {
                panic!("{server:?}: expected the server to refuse {sql}");
            };
            assert_eq!(error.code.as_deref(), Some(code), "{server:?}");
            let text = Error::ReadOnlyRefused(error).to_string();
            assert!(
                text.ends_with("\nThis connection is read-only in querydo."),
                "{text}"
            );
        }
        assert_eq!(rows(&observer, table).await, 0, "{server:?}");
        session.close().await.unwrap();
        match server {
            Server::Postgres => exec(&observer, "drop sequence qd_engine_seq").await,
            Server::MySql | Server::MariaDb => {
                let admin = target.admin().await;
                exec(&admin, &format!("drop function {function}")).await;
                admin.close().await.unwrap();
            }
            Server::Sqlite => {}
            Server::SqlServer2022 => {
                let admin = target.admin().await;
                exec(&admin, READ_ONLY_DATABASE_DROP).await;
                admin.close().await.unwrap();
            }
        }
        clean(observer, table).await;
    }
}
