//! Read-only sessions, transaction status and column origins on the test MySQL and MariaDB, beyond
//! the shared suite.

mod common;

use std::time::Duration;

use common::{Server, connect_with, exec, int, run, select_rows};
use qd_core::{ColumnOrigin, ConnectErrorKind, Error, TransactionStatus};
use qd_driver::{Driver, Outcome, Session};
use qd_driver_mysql::MySqlDriver;

async fn connect_read_only(server: Server) -> Box<dyn Session> {
    let (mut config, secret) = server.settings();
    config.read_only = true;
    connect_with(&config, secret.as_ref()).await
}

fn lost_message<T: std::fmt::Debug>(result: qd_core::Result<T>) -> String {
    match result {
        Err(Error::ConnectionLost { message }) => message,
        other => panic!("expected ConnectionLost, got {other:?}"),
    }
}

/// A table `qd` reads and writes from another session, to count what a read-only session wrote.
async fn fresh_table(admin: &mut dyn Session, table: &str) {
    exec(admin, &format!("drop table if exists {table}")).await;
    exec(admin, &format!("create table {table} (n int)")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_read_only_off_says_why_the_session_closed() {
    for server in Server::ALL {
        for (sql, reason) in [
            (
                "set session transaction read write",
                "transaction_read_only was turned off; querydo closed the read-only session",
            ),
            (
                "set transaction read write",
                "a transaction was set to READ WRITE; querydo closed the read-only session",
            ),
            (
                "set session session_track_transaction_info = STATE",
                "session_track_transaction_info was changed to STATE, which hides READ WRITE \
                 transactions; querydo closed the read-only session",
            ),
            (
                "set session session_track_transaction_info = OFF",
                "session_track_transaction_info was changed to OFF, which hides READ WRITE \
                 transactions; querydo closed the read-only session",
            ),
        ] {
            let mut session = connect_read_only(server).await;
            let message = lost_message(run(session.as_mut(), sql).await);
            assert_eq!(message, reason, "{server:?}: {sql}");
            let again = lost_message(run(session.as_mut(), "select 1").await);
            assert_eq!(again, reason, "{server:?}: {sql}, the next call");
            session.close().await.unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn keeping_read_only_on_keeps_the_session() {
    for server in Server::ALL {
        let mut session = connect_read_only(server).await;
        for sql in [
            "set session transaction read only",
            "set transaction_read_only = on",
            "set @@session.transaction_read_only = 1",
            "set transaction read only",
            "start transaction read only",
            "rollback",
            "set transaction isolation level serializable",
            "set session transaction isolation level read committed",
            "set session session_track_transaction_info = CHARACTERISTICS",
            "set names utf8mb4",
            "set session sql_mode = default",
            "set autocommit = 0",
            "set autocommit = 1",
        ] {
            run(session.as_mut(), sql)
                .await
                .unwrap_or_else(|error| panic!("{server:?}: {sql}: {error}"));
        }
        assert_eq!(int(session.as_mut(), "select 1").await, 1, "{server:?}");
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_without_the_flag_may_turn_it_off() {
    for server in Server::ALL {
        let mut session = server.connect().await;
        for sql in [
            "set session transaction read only",
            "set session transaction read write",
            "set transaction read write",
            "start transaction read write",
            "rollback",
        ] {
            exec(session.as_mut(), sql).await;
        }
        assert_eq!(
            int(session.as_mut(), "select @@session.transaction_read_only").await,
            0
        );
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_connection_still_reports_connect_errors() {
    for server in Server::ALL {
        let (mut config, _) = server.settings();
        config.read_only = true;
        if !server.is_mariadb() {
            // Without the server's key MySQL cannot tell a wrong password from one not cached.
            config
                .options
                .insert("get_server_public_key".to_owned(), "on".to_owned());
        }
        let wrong = secrecy::SecretString::from("not the password".to_owned());
        match MySqlDriver::new().connect(&config, Some(&wrong)).await {
            Err(Error::Connect {
                kind: ConnectErrorKind::Auth,
                ..
            }) => {}
            Err(other) => panic!("{server:?}: expected an Auth error, got {other}"),
            Ok(_) => panic!("{server:?}: connected with a wrong password"),
        }
    }
}

/// The error packet carries no session state: MariaDB never reports the change, MySQL only with
/// the next statement's OK packet, after that statement ran. The driver reads the mode back
/// after an error instead.
#[tokio::test(flavor = "multi_thread")]
async fn a_procedure_that_turns_it_off_and_fails_is_caught() {
    let table = "qd_driver_ro_failed";
    for server in Server::ALL {
        let mut admin = server.connect().await;
        fresh_table(admin.as_mut(), table).await;
        exec(admin.as_mut(), "drop procedure if exists qd_driver_ro_fail").await;
        exec(
            admin.as_mut(),
            "create procedure qd_driver_ro_fail() begin set session transaction read write; \
             signal sqlstate '45000' set message_text = 'qd test failure'; end",
        )
        .await;

        let mut session = connect_read_only(server).await;
        let message = lost_message(run(session.as_mut(), "call qd_driver_ro_fail()").await);
        assert_eq!(
            message, "transaction_read_only was turned off; querydo closed the read-only session",
            "{server:?}"
        );
        lost_message(run(session.as_mut(), &format!("insert into {table} values (1)")).await);
        session.close().await.unwrap();
        let count = format!("select count(*) from {table}");
        assert_eq!(int(admin.as_mut(), &count).await, 0, "{server:?}");

        exec(admin.as_mut(), "drop procedure if exists qd_driver_ro_fail").await;
        exec(admin.as_mut(), &format!("drop table if exists {table}")).await;
        admin.close().await.unwrap();
    }
}

/// Known holes, kept so a server change shows: the report comes after the statement, so a statement
/// that turns the mode off and writes has written (`qd-sql` blocks `CALL` and `SET STATEMENT` on a
/// read-only connection).
#[tokio::test(flavor = "multi_thread")]
async fn what_the_driver_cannot_stop() {
    let table = "qd_driver_ro_holes";
    for server in Server::ALL {
        let mut admin = server.connect().await;
        fresh_table(admin.as_mut(), table).await;
        exec(
            admin.as_mut(),
            "drop procedure if exists qd_driver_ro_write",
        )
        .await;
        exec(
            admin.as_mut(),
            &format!(
                "create procedure qd_driver_ro_write() begin set session transaction read \
                 write; insert into {table} values (1); end"
            ),
        )
        .await;
        let count = format!("select count(*) from {table}");

        let mut session = connect_read_only(server).await;
        lost_message(run(session.as_mut(), "call qd_driver_ro_write()").await);
        session.close().await.unwrap();
        assert_eq!(int(admin.as_mut(), &count).await, 1, "{server:?}: CALL");

        if server.is_mariadb() {
            let mut session = connect_read_only(server).await;
            let sql = format!("set statement tx_read_only = 0 for insert into {table} values (2)");
            lost_message(run(session.as_mut(), &sql).await);
            session.close().await.unwrap();
            assert_eq!(
                int(admin.as_mut(), &count).await,
                2,
                "{server:?}: SET STATEMENT"
            );
        }

        exec(
            admin.as_mut(),
            "drop procedure if exists qd_driver_ro_write",
        )
        .await;
        exec(admin.as_mut(), &format!("drop table if exists {table}")).await;
        admin.close().await.unwrap();
    }
}

/// The server does not report a change of `session_track_system_variables`, and reports nothing a
/// list leaves out, so the driver reads the list again after a statement naming it.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_stops_the_reports_closes() {
    let table = "qd_driver_ro_untracked";
    let charsets = "character_set_client,character_set_connection,character_set_results";
    for server in Server::ALL {
        let mut admin = server.connect().await;
        fresh_table(admin.as_mut(), table).await;
        let count = format!("select count(*) from {table}");

        for read_only in [false, true] {
            let mut session = if read_only {
                connect_read_only(server).await
            } else {
                server.connect().await
            };
            let message = lost_message(
                run(
                    session.as_mut(),
                    "set session session_track_system_variables = ''",
                )
                .await,
            );
            assert_eq!(
                message,
                "session_track_system_variables no longer lists character_set_client; \
                 querydo needs the server to report it, so the session was closed",
                "{server:?}, read-only {read_only}"
            );
            lost_message(run(session.as_mut(), "select 1").await);
            session.close().await.unwrap();
        }

        let mut session = connect_read_only(server).await;
        let message = lost_message(
            run(
                session.as_mut(),
                &format!("SET @@Session.Session_Track_System_Variables = '{charsets}'"),
            )
            .await,
        );
        assert!(
            message.contains("no longer lists transaction_read_only;"),
            "{server:?}: {message}"
        );
        assert!(
            run(session.as_mut(), &format!("insert into {table} values (1)"))
                .await
                .is_err()
        );
        session.close().await.unwrap();
        assert_eq!(int(admin.as_mut(), &count).await, 0, "{server:?}");

        let mut session = server.connect().await;
        for sql in [
            format!("set session session_track_system_variables = 'autocommit,{charsets}'"),
            "set session session_track_system_variables = '*'".to_owned(),
            "select 'session_track_system_variables'".to_owned(),
            "/* session_track */ select 1".to_owned(),
            "set names latin1".to_owned(),
        ] {
            let result = run(session.as_mut(), &sql).await;
            if sql.starts_with("set names") {
                let message = lost_message(result);
                assert!(
                    message.contains("was changed to latin1; querydo needs utf8mb4"),
                    "{server:?}: tracking all variables still reports a charset change: {message}"
                );
            } else {
                result.unwrap_or_else(|error| panic!("{server:?}: {sql}: {error}"));
            }
        }
        session.close().await.unwrap();

        exec(admin.as_mut(), &format!("drop table if exists {table}")).await;
        admin.close().await.unwrap();
    }
}

async fn status_after(session: &mut dyn Session, sql: &str) -> Option<TransactionStatus> {
    let _ = run(session, sql).await;
    session.transaction_status()
}

#[tokio::test(flavor = "multi_thread")]
async fn transaction_status_after_each_kind_of_end() {
    use TransactionStatus::{Active, Idle};
    for server in Server::ALL {
        let mut session = server.connect().await;
        let s = session.as_mut();
        assert_eq!(s.transaction_status(), Some(Idle), "{server:?}: connected");
        let steps: [(&str, TransactionStatus); 22] = [
            ("create temporary table qd_tx (n int)", Idle),
            ("begin", Active),
            ("insert into qd_tx values (1)", Active),
            ("create temporary table qd_tx_more (n int)", Active),
            ("drop temporary table qd_tx_more", Active),
            ("drop table if exists qd_tx_implicit", Idle),
            ("begin", Active),
            ("begin", Active),
            ("commit", Idle),
            ("start transaction read only", Active),
            ("select * from qd_tx", Active),
            ("rollback", Idle),
            ("begin", Active),
            ("select * from qd_tx_missing", Active),
            ("selec 1", Active),
            ("insert into qd_tx values ('not a number')", Active),
            ("rollback", Idle),
            ("set autocommit = 0", Idle),
            ("select * from qd_tx", Active),
            ("commit", Idle),
            ("set autocommit = 1", Idle),
            ("selec 1", Idle),
        ];
        for (index, (sql, expected)) in steps.into_iter().enumerate() {
            assert_eq!(
                status_after(s, sql).await,
                Some(expected),
                "{server:?}: step {}: {sql}",
                index + 1
            );
        }
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_or_an_early_close_keeps_the_transaction() {
    for server in Server::ALL {
        let mut session = server.connect().await;
        exec(session.as_mut(), "begin").await;
        let canceller = session.canceller();
        let cancel = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            canceller.cancel().await
        });
        let error = run(session.as_mut(), "select sleep(10)").await;
        cancel.await.unwrap().unwrap();
        // `KILL QUERY` on `SLEEP` returns a row of 1 rather than an error on some versions.
        if let Err(error) = &error {
            assert!(matches!(error, Error::Cancelled), "{server:?}: {error:?}");
        }
        assert_eq!(
            session.transaction_status(),
            Some(TransactionStatus::Active),
            "{server:?}: after a cancel"
        );

        {
            let sql = select_rows(100_000);
            let mut execution = session.execute(&sql).await.unwrap();
            assert!(!execution.next_batch(10).await.unwrap().is_empty());
            execution.close().await.unwrap();
        }
        assert_eq!(
            session.transaction_status(),
            Some(TransactionStatus::Active),
            "{server:?}: after closing a result early"
        );
        exec(session.as_mut(), "rollback").await;
        assert_eq!(
            session.transaction_status(),
            Some(TransactionStatus::Idle),
            "{server:?}"
        );
        session.close().await.unwrap();
    }
}

/// The engine tells the user a transaction was lost from the status before the loss.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_keeps_the_last_status() {
    for server in Server::ALL {
        let mut session = server.connect().await;
        let id = int(session.as_mut(), "select cast(connection_id() as signed)").await;
        exec(session.as_mut(), "begin").await;
        let mut root = server.connect_root().await;
        exec(root.as_mut(), &format!("kill {id}")).await;
        root.close().await.unwrap();
        match run(session.as_mut(), "select 1").await {
            Err(Error::ConnectionLost { .. }) => {}
            other => panic!("{server:?}: expected ConnectionLost, got {other:?}"),
        }
        assert_eq!(
            session.transaction_status(),
            Some(TransactionStatus::Active),
            "{server:?}"
        );
        session.close().await.unwrap();
    }
}

type Named = Option<(String, String, String)>;

async fn origins_of(session: &mut dyn Session, sql: &str) -> Vec<Named> {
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
        .into_iter()
        .map(|column| match column.origin {
            Some(ColumnOrigin::Named {
                namespace,
                relation,
                column,
            }) => Some((namespace, relation, column)),
            Some(other) => panic!("{sql}: MySQL names its origins, got {other:?}"),
            None => None,
        })
        .collect()
}

fn named(relation: &str, column: &str) -> Named {
    Some(("qd_test".to_owned(), relation.to_owned(), column.to_owned()))
}

/// MariaDB names a CTE or a derived table as if it were a table, which the engine must not take
/// for one.
#[tokio::test(flavor = "multi_thread")]
async fn origins_name_what_the_server_reports() {
    for server in Server::ALL {
        let mut session = server.connect().await;
        let s = session.as_mut();
        for sql in [
            "drop view if exists qd_or_v",
            "drop table if exists qd_or_t",
            "drop table if exists qd_or_u",
            "create table qd_or_t (id int primary key, v varchar(10))",
            "create table qd_or_u (id int primary key, t_id int, w varchar(10))",
            "create view qd_or_v as select id, v from qd_or_t",
        ] {
            exec(s, sql).await;
        }
        let maria = server.is_mariadb();
        let cases: Vec<(&str, Vec<Named>)> = vec![
            (
                "select * from qd_or_t",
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
                vec![named("qd_or_v", "id"), named("qd_or_v", "v")],
            ),
            (
                "select upper(v), id + 1, count(*), 'x' from qd_or_t group by v, id",
                vec![None, None, None, None],
            ),
            (
                "with c as (select * from qd_or_t) select id from c",
                vec![if maria {
                    named("c", "id")
                } else {
                    named("qd_or_t", "id")
                }],
            ),
            (
                "select id from (select * from qd_or_t) s",
                vec![if maria {
                    named("s", "id")
                } else {
                    named("qd_or_t", "id")
                }],
            ),
            (
                "select id from qd_or_t union all select id from qd_or_u",
                vec![None],
            ),
            (
                "select distinct v from qd_or_t",
                vec![named("qd_or_t", "v")],
            ),
        ];
        for (sql, expected) in cases {
            assert_eq!(origins_of(s, sql).await, expected, "{server:?}: {sql}");
        }
        for sql in [
            "drop view if exists qd_or_v",
            "drop table if exists qd_or_t",
            "drop table if exists qd_or_u",
        ] {
            exec(s, sql).await;
        }
        session.close().await.unwrap();
    }
}
