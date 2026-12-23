//! Tags, errors, cancel, close, charset changes and result sets.

mod common;

use std::time::{Duration, Instant};

use common::{Server, database_code, exec, int, run, select_rows};
use qd_core::{Error, Value};
use qd_driver::{Outcome, Session};

async fn tag(session: &mut dyn Session, sql: &str) -> (Option<String>, Option<u64>) {
    match run(session, sql).await {
        Ok((Outcome::Command { tag, rows_affected }, _)) => (tag, rows_affected),
        Ok((other, _)) => panic!("{sql}: expected a command, got {other:?}"),
        Err(error) => panic!("{sql}: {error}"),
    }
}

fn tagged(tag: &str, n: u64) -> (Option<String>, Option<u64>) {
    (Some(format!("{tag} {n}")), Some(n))
}

const UNTAGGED: (Option<String>, Option<u64>) = (None, None);

#[tokio::test(flavor = "multi_thread")]
async fn tags_and_rows_affected() {
    for server in Server::ALL {
        let mut session = server.connect().await;
        let s = session.as_mut();
        exec(
            s,
            "create temporary table qd_tags (x int primary key, y int)",
        )
        .await;
        assert_eq!(
            tag(s, "insert into qd_tags values (1, 1), (2, 2), (3, 3)").await,
            tagged("INSERT", 3)
        );
        assert_eq!(
            tag(s, "update qd_tags set y = y").await,
            tagged("UPDATE", 3),
            "matched rows count"
        );
        assert_eq!(
            tag(s, "update qd_tags set y = 0 where 0").await,
            tagged("UPDATE", 0)
        );
        assert_eq!(
            tag(
                s,
                "insert into qd_tags values (1, 9) on duplicate key update y = values(y)"
            )
            .await,
            tagged("INSERT", 2)
        );
        assert_eq!(
            tag(s, "replace into qd_tags values (2, 7)").await,
            tagged("REPLACE", 2)
        );
        assert_eq!(
            tag(s, "insert ignore into qd_tags values (3, 3)").await,
            tagged("INSERT", 0)
        );
        assert_eq!(
            tag(s, "/* why */ delete from qd_tags where x = 3").await,
            tagged("DELETE", 1)
        );
        if server == Server::MySql {
            assert_eq!(
                tag(
                    s,
                    "with d as (select 2 as x) delete qd_tags from qd_tags join d using (x)"
                )
                .await,
                tagged("DELETE", 1)
            );
        }
        for sql in [
            "create temporary table qd_tags_copy as select * from qd_tags",
            "alter table qd_tags_copy add column z int",
            "begin",
            "commit",
            "set @qd = 1",
            "do 1",
            "/*!40101 SET @qd = 2 */",
            "",
            "-- only a comment",
        ] {
            assert_eq!(tag(s, sql).await, UNTAGGED, "{sql}");
        }
        session.close().await.unwrap();
    }
}

/// Rows a trigger writes are not counted. MySQL with the binary log on lets only an account
/// with SUPER create a trigger, so this test runs as root.
#[tokio::test(flavor = "multi_thread")]
async fn trigger_rows_are_not_counted() {
    for server in Server::ALL {
        let mut session = server.connect_root().await;
        let s = session.as_mut();
        for sql in [
            "drop table if exists qd_trigger_t, qd_trigger_log",
            "create table qd_trigger_t (x int)",
            "create table qd_trigger_log (x int)",
            "create trigger qd_trigger after insert on qd_trigger_t \
             for each row insert into qd_trigger_log values (new.x), (new.x)",
        ] {
            exec(s, sql).await;
        }
        assert_eq!(
            tag(s, "insert into qd_trigger_t values (1), (2)").await,
            tagged("INSERT", 2)
        );
        assert_eq!(int(s, "select count(*) from qd_trigger_log").await, 4);
        exec(s, "drop table qd_trigger_t, qd_trigger_log").await;
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn errors_have_codes_and_positions() {
    for server in Server::ALL {
        let mut session = server.connect().await;
        let s = session.as_mut();
        for (sql, code, position) in [
            ("selec 1", "1064", Some(1)),
            ("select * frm qd_nope", "1064", Some(10)),
            ("select 'ẅ' from from", "1064", Some(17)),
            ("select 1 +", "1064", Some(11)),
            ("select * from qd_nope", "1146", None),
            ("select nope", "1054", None),
            ("select 1; select 2", "1064", Some(11)),
        ] {
            let error = run(s, sql).await.expect_err(sql);
            let Error::Database(db) = &error else {
                panic!("{sql}: {error:?}");
            };
            assert_eq!(
                (db.code.as_deref(), db.position),
                (Some(code), position),
                "{sql}: {}",
                db.message
            );
        }
        let long = format!("select * frm t where a = '{}'", "x".repeat(100));
        match run(s, &long).await {
            Err(Error::Database(db)) => assert_eq!(db.position, Some(10), "{}", db.message),
            other => panic!("{other:?}"),
        }
        exec(s, "create temporary table qd_errors (x int primary key)").await;
        exec(s, "insert into qd_errors values (1)").await;
        let error = run(s, "insert into qd_errors values (1)")
            .await
            .unwrap_err();
        assert_eq!(database_code(&error), Some("1062"));
        assert_eq!(int(s, "select 1").await, 1, "the session goes on");
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_error_mid_result_comes_after_the_rows_before_it() {
    for server in Server::ALL {
        let mut session = server.connect().await;
        let sql = "select x, (select 1 union all select 2 from dual where x = 3) as y \
                   from (select 1 as x union all select 2 union all select 3) s";
        let mut execution = session.execute(sql).await.unwrap();
        let rows = execution.next_batch(100).await.unwrap();
        assert_eq!(rows.len(), 2);
        let error = execution.next_batch(100).await.unwrap_err();
        assert_eq!(database_code(&error), Some("1242"));
        execution.close().await.unwrap();
        drop(execution);
        assert_eq!(int(session.as_mut(), "select 2").await, 2);
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn local_infile_and_several_statements_are_refused() {
    for server in Server::ALL {
        let mut session = server.connect().await;
        let s = session.as_mut();
        exec(s, "create temporary table qd_infile (line text)").await;
        let error = run(
            s,
            "load data local infile '/etc/hosts' into table qd_infile",
        )
        .await
        .unwrap_err();
        let expected = match server {
            Server::MySql | Server::MySql80 => "3948",
            Server::MariaDb | Server::MariaDb1011 => "4166",
        };
        assert_eq!(database_code(&error), Some(expected), "{error}");
        let error = run(s, "select 1; drop temporary table qd_infile")
            .await
            .unwrap_err();
        assert_eq!(database_code(&error), Some("1064"));
        assert_eq!(int(s, "select count(*) from qd_infile").await, 0);
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_rolls_back_a_long_update() {
    for server in Server::ALL {
        let mut session = server.connect().await;
        exec(
            session.as_mut(),
            "create temporary table qd_cancel (n int primary key, y int)",
        )
        .await;
        exec(
            session.as_mut(),
            &format!(
                "insert into qd_cancel select n, 0 from ({}) r",
                select_rows(1_000_000)
            ),
        )
        .await;
        let canceller = session.canceller();
        let update = async {
            let started = Instant::now();
            let result = run(session.as_mut(), "update qd_cancel set y = y + 1").await;
            (result, started.elapsed())
        };
        let cancel = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            canceller.cancel().await.unwrap();
        };
        let ((result, took), ()) = tokio::join!(update, cancel);
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert!(took < Duration::from_secs(2), "took {took:?}");
        assert_eq!(
            int(
                session.as_mut(),
                "select count(*) from qd_cancel where y <> 0"
            )
            .await,
            0
        );
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_while_idle_does_not_stop_the_next_statement() {
    for server in Server::ALL {
        let mut session = server.connect().await;
        session.canceller().cancel().await.unwrap();
        assert_eq!(int(session.as_mut(), "select 1").await, 1);
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_abandoned_result_is_stopped_before_the_next_statement() {
    for server in Server::ALL {
        let mut session = server.connect().await;
        let sql = select_rows(1_000_000);
        let mut execution = session.execute(&sql).await.unwrap();
        assert_eq!(execution.next_batch(10).await.unwrap().len(), 10);
        drop(execution);
        let started = Instant::now();
        assert_eq!(int(session.as_mut(), "select 7").await, 7);
        let took = started.elapsed();
        assert!(took < Duration::from_millis(500), "took {took:?}");
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_utf8mb4_closes_the_session() {
    for server in Server::ALL {
        for sql in [
            "set names latin1",
            "/*!40101 SET NAMES latin1 */",
            "set character_set_client = latin1",
            "set character_set_results = null",
            "set names utf8mb3",
        ] {
            let mut session = server.connect().await;
            match run(session.as_mut(), sql).await {
                Err(Error::ConnectionLost { message }) => {
                    assert!(message.contains("querydo needs utf8mb4"), "{message}")
                }
                other => panic!("{sql}: {other:?}"),
            }
            assert!(
                matches!(
                    run(session.as_mut(), "select 1").await,
                    Err(Error::ConnectionLost { .. })
                ),
                "{sql}: the session stays closed"
            );
            session.close().await.unwrap();
        }
        let mut session = server.connect().await;
        exec(session.as_mut(), "set names utf8mb4 collate utf8mb4_bin").await;
        assert_eq!(int(session.as_mut(), "select 1").await, 1);
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_charset_change_inside_prepare_or_a_procedure_is_caught() {
    for server in Server::ALL {
        let mut session = server.connect().await;
        exec(session.as_mut(), "prepare qd_names from 'set names latin1'").await;
        let error = run(session.as_mut(), "execute qd_names").await.unwrap_err();
        assert!(matches!(error, Error::ConnectionLost { .. }), "{error:?}");
        session.close().await.unwrap();

        let procedure = format!("qd_names_{}", server.name());
        let mut session = server.connect().await;
        exec(
            session.as_mut(),
            &format!("drop procedure if exists {procedure}"),
        )
        .await;
        exec(
            session.as_mut(),
            &format!("create procedure {procedure}() begin set names latin1; select 1; end"),
        )
        .await;
        let error = run(session.as_mut(), &format!("call {procedure}()"))
            .await
            .unwrap_err();
        assert!(matches!(error, Error::ConnectionLost { .. }), "{error:?}");
        session.close().await.unwrap();
        let mut session = server.connect().await;
        exec(session.as_mut(), &format!("drop procedure {procedure}")).await;
        session.close().await.unwrap();
    }
}

/// Closing the session ends its transaction, as the PostgreSQL driver does.
#[tokio::test(flavor = "multi_thread")]
async fn leaving_utf8mb4_rolls_back_the_open_transaction() {
    for server in Server::ALL {
        let table = format!("qd_names_tx_{}", server.name());
        let mut other = server.connect().await;
        exec(other.as_mut(), &format!("drop table if exists {table}")).await;
        exec(other.as_mut(), &format!("create table {table} (x int)")).await;
        let mut session = server.connect().await;
        exec(session.as_mut(), "begin").await;
        exec(session.as_mut(), &format!("insert into {table} values (1)")).await;
        assert!(run(session.as_mut(), "set names latin1").await.is_err());
        session.close().await.unwrap();
        assert_eq!(
            int(other.as_mut(), &format!("select count(*) from {table}")).await,
            0
        );
        exec(other.as_mut(), &format!("drop table {table}")).await;
        other.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn call_with_two_result_sets() {
    for server in Server::ALL {
        let procedure = format!("qd_two_sets_{}", server.name());
        let mut session = server.connect().await;
        exec(
            session.as_mut(),
            &format!("drop procedure if exists {procedure}"),
        )
        .await;
        exec(
            session.as_mut(),
            &format!(
                "create procedure {procedure}() begin \
                 select 1 as a; select 2 as b, 3 as c union all select 4, 5; end"
            ),
        )
        .await;
        let call = format!("call {procedure}()");

        let mut execution = session.execute(&call).await.unwrap();
        let first = execution.next_batch(10).await.unwrap();
        assert_eq!(first, vec![vec![Value::Int(1)]]);
        assert!(execution.next_batch(10).await.unwrap().is_empty());
        assert!(execution.next_result().await.unwrap());
        match execution.outcome() {
            Outcome::Rows { columns } => assert_eq!(columns.len(), 2),
            other => panic!("{other:?}"),
        }
        assert_eq!(execution.next_batch(10).await.unwrap().len(), 2);
        assert!(execution.next_batch(10).await.unwrap().is_empty());
        assert!(!execution.next_result().await.unwrap());
        execution.close().await.unwrap();
        drop(execution);
        assert_eq!(int(session.as_mut(), "select 8").await, 8);

        let mut execution = session.execute(&call).await.unwrap();
        assert_eq!(execution.next_batch(10).await.unwrap().len(), 1);
        execution.close().await.unwrap();
        drop(execution);
        assert_eq!(int(session.as_mut(), "select 9").await, 9);

        exec(session.as_mut(), &format!("drop procedure {procedure}")).await;
        session.close().await.unwrap();
    }
}
