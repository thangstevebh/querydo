//! Tags, errors, result sets, cancel and the transaction state the server reports.

mod common;

use std::time::{Duration, Instant};

use common::{SLOW_QUERY, Server, database_code, exec, int, run, select_rows};
use qd_core::{Error, TransactionStatus, Value};
use qd_driver::{Outcome, Session};

async fn connect() -> Box<dyn Session> {
    Server::SqlServer2022.connect().await
}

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

fn ints(rows: &[Vec<Value>]) -> Vec<Vec<i64>> {
    rows.iter()
        .map(|row| {
            row.iter()
                .map(|value| match value {
                    Value::Int(n) => *n,
                    other => panic!("{other:?}"),
                })
                .collect()
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn tags_and_rows_affected() {
    let mut session = connect().await;
    let s = session.as_mut();
    assert_eq!(
        tag(s, "create table #qd_tags (x int primary key, y int)").await,
        UNTAGGED
    );
    assert_eq!(
        tag(s, "insert into #qd_tags values (1, 1), (2, 2), (3, 3)").await,
        tagged("INSERT", 3)
    );
    assert_eq!(
        tag(s, "update #qd_tags set y = y").await,
        tagged("UPDATE", 3)
    );
    assert_eq!(
        tag(s, "update #qd_tags set y = 0 where 1 = 0").await,
        tagged("UPDATE", 0)
    );
    assert_eq!(
        tag(
            s,
            "merge #qd_tags as t using (values (3, 9), (4, 4)) as s (x, y) on t.x = s.x \
             when matched then update set y = s.y \
             when not matched then insert values (s.x, s.y);"
        )
        .await,
        tagged("MERGE", 2)
    );
    assert_eq!(
        tag(s, "/* why */ delete from #qd_tags where x = 4").await,
        tagged("DELETE", 1)
    );
    assert_eq!(
        tag(
            s,
            "with d as (select 3 as x) delete t from #qd_tags t join d on t.x = d.x"
        )
        .await,
        tagged("DELETE", 1)
    );
    assert_eq!(
        tag(s, "select * into #qd_tags_copy from #qd_tags").await,
        tagged("SELECT", 2)
    );
    for sql in [
        "alter table #qd_tags_copy add z int",
        "begin transaction",
        "commit",
        "declare @qd int = 1",
        "print 'only a message'",
        "raiserror('only a note', 10, 1)",
        "",
        "-- only a comment",
    ] {
        assert_eq!(tag(s, sql).await, UNTAGGED, "{sql}");
    }

    exec(s, "set nocount on").await;
    assert_eq!(
        tag(s, "insert into #qd_tags values (5, 5)").await,
        UNTAGGED,
        "NOCOUNT drops the count"
    );
    exec(s, "set nocount off").await;
    assert_eq!(int(s, "select count(*) from #qd_tags").await, 3);
    session.close().await.unwrap();
}

/// Rows a trigger or a procedure writes are not counted: an edit checks the count of its own
/// statement.
#[tokio::test(flavor = "multi_thread")]
async fn trigger_and_procedure_rows_are_not_counted() {
    let mut session = connect().await;
    let s = session.as_mut();
    for sql in [
        "drop table if exists dbo.qd_trigger_t, dbo.qd_trigger_log",
        "drop procedure if exists dbo.qd_trigger_proc",
        "create table dbo.qd_trigger_t (x int)",
        "create table dbo.qd_trigger_log (x int)",
        "create trigger dbo.qd_trigger on dbo.qd_trigger_t after insert as \
         insert into dbo.qd_trigger_log select x from inserted union all select x from inserted",
        "create procedure dbo.qd_trigger_proc as insert into dbo.qd_trigger_log values (0)",
    ] {
        exec(s, sql).await;
    }
    assert_eq!(
        tag(s, "insert into dbo.qd_trigger_t values (1), (2)").await,
        tagged("INSERT", 2)
    );
    assert_eq!(int(s, "select count(*) from dbo.qd_trigger_log").await, 4);
    assert_eq!(tag(s, "exec dbo.qd_trigger_proc").await, UNTAGGED);
    assert_eq!(int(s, "select count(*) from dbo.qd_trigger_log").await, 5);
    exec(s, "drop table dbo.qd_trigger_t, dbo.qd_trigger_log").await;
    exec(s, "drop procedure dbo.qd_trigger_proc").await;
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn errors_have_codes_and_lines() {
    let mut session = connect().await;
    let s = session.as_mut();
    for (sql, code, detail) in [
        ("select from", "156", "Level 15, State 1, Line 1"),
        ("selec 1", "2812", "Level 16, State 62, Line 1"),
        ("select 1 +", "102", "Level 15, State 1, Line 1"),
        ("select * from qd_nope", "208", "Level 16, State 1, Line 1"),
        ("select nope", "207", "Level 16, State 1, Line 1"),
        (
            "select 1\n\nselect * from qd_nope",
            "208",
            "Level 16, State 1, Line 3",
        ),
        ("select 1 / 0", "8134", "Level 16, State 1, Line 1"),
        (
            "throw 51000, N'qd says ẅ no', 7",
            "51000",
            "Level 16, State 7, Line 1",
        ),
        (
            "raiserror('qd fails', 16, 3)",
            "50000",
            "Level 16, State 3, Line 1",
        ),
    ] {
        let error = run(s, sql).await.expect_err(sql);
        let Error::Database(db) = &error else {
            panic!("{sql}: {error:?}");
        };
        assert_eq!(
            (db.code.as_deref(), db.detail.as_deref(), db.position),
            (Some(code), Some(detail), None),
            "{sql}: {}",
            db.message
        );
    }
    let error = run(s, "throw 51000, N'qd says ẅ no', 7").await.unwrap_err();
    let Error::Database(db) = error else { panic!() };
    assert_eq!(db.message, "qd says ẅ no");

    exec(s, "drop procedure if exists dbo.qd_failing").await;
    exec(
        s,
        "create procedure dbo.qd_failing as begin\n  select 1;\n  select 1 / 0;\nend",
    )
    .await;
    let mut execution = s.execute("exec dbo.qd_failing").await.unwrap();
    assert_eq!(ints(&execution.next_batch(10).await.unwrap()), [[1]]);
    assert!(execution.next_batch(10).await.unwrap().is_empty());
    assert!(
        execution.next_result().await.unwrap(),
        "the columns come first"
    );
    let error = execution.next_batch(10).await.unwrap_err();
    let Error::Database(db) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(db.code.as_deref(), Some("8134"));
    assert_eq!(
        db.detail.as_deref(),
        Some("Level 16, State 1, Procedure dbo.qd_failing, Line 3")
    );
    execution.close().await.unwrap();
    drop(execution);
    exec(s, "drop procedure dbo.qd_failing").await;

    exec(s, "create table #qd_errors (x int primary key)").await;
    exec(s, "insert into #qd_errors values (1)").await;
    let error = run(s, "insert into #qd_errors values (1)")
        .await
        .unwrap_err();
    assert_eq!(database_code(&error), Some("2627"));
    assert_eq!(int(s, "select 1").await, 1, "the session goes on");
    session.close().await.unwrap();
}

/// A syntax error stops the whole batch before it runs; a missing table stops it at that
/// statement, after the ones before it ran.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_stops_where_the_server_stops_it() {
    let mut session = connect().await;
    let s = session.as_mut();
    exec(s, "create table #qd_batch (x int)").await;
    let error = run(s, "insert into #qd_batch values (1)\nselect from")
        .await
        .unwrap_err();
    assert_eq!(database_code(&error), Some("156"));
    assert_eq!(int(s, "select count(*) from #qd_batch").await, 0);

    let mut execution = s
        .execute("insert into #qd_batch values (2); select * from qd_nope")
        .await
        .unwrap();
    assert_eq!(
        execution.outcome(),
        &Outcome::Command {
            tag: Some("INSERT 1".into()),
            rows_affected: Some(1)
        }
    );
    assert_eq!(
        database_code(&execution.next_result().await.unwrap_err()),
        Some("208")
    );
    execution.close().await.unwrap();
    drop(execution);
    assert_eq!(int(s, "select count(*) from #qd_batch").await, 1);
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_error_mid_result_comes_after_the_rows_before_it() {
    let mut session = connect().await;
    let sql = "select n, 1 / (3 - n) as y from (values (1), (2), (3), (4)) t(n) order by n";
    let mut execution = session.execute(sql).await.unwrap();
    let rows = execution.next_batch(100).await.unwrap();
    assert_eq!(ints(&rows), [[1, 0], [2, 1]]);
    let error = execution.next_batch(100).await.unwrap_err();
    assert_eq!(database_code(&error), Some("8134"));
    execution.close().await.unwrap();
    drop(execution);
    assert_eq!(int(session.as_mut(), "select 2").await, 2);
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn several_results_in_one_batch() {
    let mut session = connect().await;
    let s = session.as_mut();
    exec(s, "create table #qd_sets (x int)").await;
    let mut execution = s
        .execute(
            "select 1 as a\n\
             insert into #qd_sets values (7), (8)\n\
             select 2 as b, 3 as c union all select 4, 5\n\
             select x from #qd_sets where 1 = 0",
        )
        .await
        .unwrap();
    assert!(execution.may_have_more_results());
    assert_eq!(ints(&execution.next_batch(10).await.unwrap()), [[1]]);
    assert!(execution.next_batch(10).await.unwrap().is_empty());
    assert!(execution.next_result().await.unwrap());
    assert_eq!(
        execution.outcome(),
        &Outcome::Command {
            tag: Some("INSERT 2".into()),
            rows_affected: Some(2)
        }
    );
    assert!(execution.next_result().await.unwrap());
    match execution.outcome() {
        Outcome::Rows { columns } => {
            let names: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
            assert_eq!(names, ["b", "c"]);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        ints(&execution.next_batch(10).await.unwrap()),
        [[2, 3], [4, 5]]
    );
    assert!(
        execution.next_result().await.unwrap(),
        "an empty set is one"
    );
    assert!(execution.next_batch(10).await.unwrap().is_empty());
    assert!(!execution.next_result().await.unwrap());
    assert!(!execution.may_have_more_results());
    execution.close().await.unwrap();
    drop(execution);

    let three = select_rows(3);
    let mut execution = s.execute(&three).await.unwrap();
    assert!(!execution.may_have_more_results(), "a lone select");
    assert_eq!(execution.next_batch(10).await.unwrap().len(), 3);
    execution.close().await.unwrap();
    drop(execution);

    let mut execution = s.execute("select 1; select 2").await.unwrap();
    assert_eq!(execution.next_batch(10).await.unwrap().len(), 1);
    execution.close().await.unwrap();
    drop(execution);
    assert_eq!(int(s, "select 9").await, 9, "close skips the second set");
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_procedure_with_two_result_sets() {
    let mut session = connect().await;
    let s = session.as_mut();
    exec(s, "drop procedure if exists dbo.qd_two_sets").await;
    exec(
        s,
        "create procedure dbo.qd_two_sets as begin \
         select 1 as a; select 2 as b, 3 as c union all select 4, 5; end",
    )
    .await;
    let mut execution = s.execute("exec dbo.qd_two_sets").await.unwrap();
    assert_eq!(ints(&execution.next_batch(10).await.unwrap()), [[1]]);
    assert!(execution.next_batch(10).await.unwrap().is_empty());
    assert!(execution.next_result().await.unwrap());
    assert_eq!(execution.next_batch(10).await.unwrap().len(), 2);
    assert!(!execution.next_result().await.unwrap());
    execution.close().await.unwrap();
    drop(execution);
    assert_eq!(int(s, "select 8").await, 8);
    exec(s, "drop procedure dbo.qd_two_sets").await;
    session.close().await.unwrap();
}

/// The Attention stops the statement, not the transaction: what ran before it stays, and the
/// session says the transaction is still open.
#[tokio::test(flavor = "multi_thread")]
async fn cancel_leaves_the_transaction_open() {
    let mut session = connect().await;
    exec(session.as_mut(), "create table #qd_cancel (n int)").await;
    let canceller = session.canceller();
    let work = async {
        let started = Instant::now();
        let result = run(
            session.as_mut(),
            &format!("begin transaction\ninsert into #qd_cancel values (1)\n{SLOW_QUERY}"),
        )
        .await;
        (result, started.elapsed())
    };
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        canceller.cancel().await.unwrap();
    };
    let ((result, took), ()) = tokio::join!(work, cancel);
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert!(took < Duration::from_secs(2), "took {took:?}");
    assert_eq!(
        session.transaction_status(),
        Some(TransactionStatus::Active)
    );
    assert_eq!(
        int(session.as_mut(), "select count(*) from #qd_cancel").await,
        1
    );
    exec(session.as_mut(), "rollback").await;
    assert_eq!(session.transaction_status(), Some(TransactionStatus::Idle));
    assert_eq!(
        int(session.as_mut(), "select count(*) from #qd_cancel").await,
        0
    );
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_while_reading_a_million_rows() {
    let mut session = connect().await;
    let canceller = session.canceller();
    let sql = select_rows(1_000_000);
    let mut execution = session.execute(&sql).await.unwrap();
    assert_eq!(execution.next_batch(10).await.unwrap().len(), 10);
    let started = Instant::now();
    canceller.cancel().await.unwrap();
    let error = loop {
        match execution.next_batch(10_000).await {
            Ok(rows) if rows.is_empty() => panic!("all rows read before the cancel"),
            Ok(_) => {}
            Err(error) => break error,
        }
    };
    assert_eq!(error, Error::Cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    execution.close().await.unwrap();
    drop(execution);
    assert_eq!(int(session.as_mut(), "select 7").await, 7);
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_while_idle_does_not_stop_the_next_statement() {
    let mut session = connect().await;
    session.canceller().cancel().await.unwrap();
    assert_eq!(int(session.as_mut(), "select 1").await, 1);
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_abandoned_result_is_stopped_before_the_next_statement() {
    let mut session = connect().await;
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

/// The status comes from the server's own reports, so a transaction the statement text does not
/// show is seen too.
#[tokio::test(flavor = "multi_thread")]
async fn transaction_status_follows_the_server() {
    use TransactionStatus::{Active, Idle};
    let mut session = connect().await;
    let s = session.as_mut();
    exec(s, "create table #qd_tx (n int)").await;

    exec(s, "set implicit_transactions on").await;
    assert_eq!(s.transaction_status(), Some(Idle));
    exec(s, "insert into #qd_tx values (1)").await;
    assert_eq!(s.transaction_status(), Some(Active), "implicit transaction");
    exec(s, "commit").await;
    assert_eq!(s.transaction_status(), Some(Idle));
    exec(s, "set implicit_transactions off").await;

    // The server objects to the count changing inside `EXECUTE`, and keeps the transaction.
    let error = run(s, "exec (N'begin transaction')").await.unwrap_err();
    assert_eq!(database_code(&error), Some("266"));
    assert_eq!(s.transaction_status(), Some(Active), "dynamic SQL");
    exec(s, "rollback").await;
    assert_eq!(s.transaction_status(), Some(Idle));

    exec(s, "set xact_abort on").await;
    exec(s, "begin transaction").await;
    assert_eq!(s.transaction_status(), Some(Active));
    let error = run(s, "insert into #qd_tx values (1 / 0)")
        .await
        .unwrap_err();
    assert_eq!(database_code(&error), Some("8134"));
    assert_eq!(s.transaction_status(), Some(Idle), "XACT_ABORT rolls back");
    exec(s, "set xact_abort off").await;

    exec(s, "begin transaction").await;
    exec(s, "save transaction qd_inner").await;
    exec(s, "begin transaction").await;
    assert_eq!(int(s, "select @@trancount").await, 2);
    exec(s, "commit").await;
    assert_eq!(s.transaction_status(), Some(Active), "one level left");
    exec(s, "commit").await;
    assert_eq!(s.transaction_status(), Some(Idle));
    assert_eq!(int(s, "select count(*) from #qd_tx").await, 1);
    session.close().await.unwrap();
}

/// From severity 20 the server ends the connection; the session says so and refuses what
/// comes after.
#[tokio::test(flavor = "multi_thread")]
async fn a_fatal_error_loses_the_session() {
    let mut session = connect().await;
    let error = run(
        session.as_mut(),
        "raiserror('qd ends this', 20, 1) with log",
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&error, Error::Database(db) if db.message == "qd ends this")
            || matches!(&error, Error::ConnectionLost { .. }),
        "{error:?}"
    );
    let next = run(session.as_mut(), "select 1").await.unwrap_err();
    assert!(
        matches!(&next, Error::ConnectionLost { message } if message.contains("qd ends this")),
        "{next:?}"
    );
    let _ = session.close().await;

    let mut other = connect().await;
    assert_eq!(int(other.as_mut(), "select 1").await, 1);
    other.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn changing_database_keeps_the_session() {
    let mut session = connect().await;
    exec(session.as_mut(), "use master").await;
    let (_, rows) = run(session.as_mut(), "select db_name()").await.unwrap();
    assert_eq!(rows, [vec![Value::Text("master".into())]]);
    exec(session.as_mut(), "use qd_test").await;
    assert_eq!(int(session.as_mut(), "select 3").await, 3);
    session.close().await.unwrap();
}
