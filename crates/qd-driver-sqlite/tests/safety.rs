//! Read-only sessions, transaction status and column origins on SQLite, beyond the shared suite.

mod common;

use std::time::Duration;

use common::{SLOW_QUERY, TempDir, config, connect, create, int, run};
use qd_core::{ColumnOrigin, DbError, Error, TransactionStatus};
use qd_driver::{Driver, Outcome, Session};
use qd_driver_sqlite::SqliteDriver;

async fn exec(session: &mut dyn Session, sql: &str) {
    if let Err(error) = run(session, sql).await {
        panic!("{sql}: {error}");
    }
}

/// `dir/test.db` with one table, and a read-only session on it.
async fn read_only_file(dir: &TempDir) -> Box<dyn Session> {
    let mut admin = create(dir).await;
    exec(admin.as_mut(), "create table t (n integer)").await;
    exec(admin.as_mut(), "insert into t values (1)").await;
    admin.close().await.unwrap();
    let mut config = config(&dir.path("test.db"), &[]);
    config.read_only = true;
    connect(&config).await
}

#[tokio::test]
async fn read_only_wins_over_mode() {
    let dir = TempDir::new("safety-mode");
    let missing = dir.path("missing.db");
    let mut create = config(&missing, &[("mode", "rwc")]);
    create.read_only = true;
    match SqliteDriver::new().connect(&create, None).await {
        Err(Error::Connect { .. }) => {}
        Err(other) => panic!("expected a connect error, got {other}"),
        Ok(_) => panic!("a read-only connection opened a file that does not exist"),
    }
    assert!(!missing.exists(), "a read-only connection created the file");

    let mut session = read_only_file(&dir).await;
    let error = run(session.as_mut(), "insert into t values (2)")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("readonly database"), "{error}");
    session.close().await.unwrap();
    let mut rw = config(&dir.path("test.db"), &[("mode", "rw")]);
    rw.read_only = true;
    let mut session = connect(&rw).await;
    assert!(run(session.as_mut(), "delete from t").await.is_err());
    session.close().await.unwrap();
}

#[tokio::test]
async fn attached_files_are_read_only_too() {
    let dir = TempDir::new("safety-attach");
    let mut other = connect(&config(&dir.path("other.db"), &[("mode", "rwc")])).await;
    exec(other.as_mut(), "create table o (n integer)").await;
    other.close().await.unwrap();

    let mut session = read_only_file(&dir).await;
    let other = dir.path("other.db").display().to_string();
    for (sql, refused) in [
        (format!("attach '{other}' as o"), false),
        ("insert into o.o values (1)".to_owned(), true),
        ("attach ':memory:' as m".to_owned(), false),
        ("create table m.x (n integer)".to_owned(), true),
        ("pragma query_only = 0".to_owned(), false),
        ("insert into t values (2)".to_owned(), true),
        (format!("attach 'file:{other}?mode=rw' as rw"), true),
    ] {
        let result = run(session.as_mut(), &sql).await;
        assert_eq!(result.is_err(), refused, "{sql}: {result:?}");
    }
    assert_eq!(int(session.as_mut(), "select count(*) from t").await, 1);
    session.close().await.unwrap();
}

/// Known holes, kept so a change in SQLite shows: the `temp` database is writable, and
/// `VACUUM INTO` writes a new file. `qd-sql` lets neither run on a read-only connection.
#[tokio::test]
async fn what_read_only_still_lets_through() {
    let dir = TempDir::new("safety-holes");
    let mut session = read_only_file(&dir).await;
    for sql in [
        "create temp table scratch (n integer)",
        "insert into scratch values (1)",
    ] {
        exec(session.as_mut(), sql).await;
    }
    assert_eq!(
        int(session.as_mut(), "select count(*) from scratch").await,
        1
    );
    let copy = dir.path("copy.db");
    exec(
        session.as_mut(),
        &format!("vacuum into '{}'", copy.display()),
    )
    .await;
    assert!(copy.exists());
    session.close().await.unwrap();
}

async fn status_after(session: &mut dyn Session, sql: &str) -> Option<TransactionStatus> {
    let _ = run(session, sql).await;
    session.transaction_status()
}

#[tokio::test]
async fn transaction_status_after_each_kind_of_end() {
    use TransactionStatus::{Active, Idle};
    let dir = TempDir::new("safety-tx");
    let mut session = create(&dir).await;
    let s = session.as_mut();
    assert_eq!(s.transaction_status(), Some(Idle), "connected");
    let steps: [(&str, TransactionStatus); 16] = [
        (
            "create table t (n integer unique on conflict rollback, m integer unique)",
            Idle,
        ),
        ("begin", Active),
        ("insert into t values (1, 1)", Active),
        ("begin", Active),
        ("insert into t values (2, 1)", Active),
        ("selec 1", Active),
        ("insert into t values (1, 3)", Idle),
        ("select count(*) from t", Idle),
        ("begin immediate", Active),
        ("savepoint a", Active),
        ("release a", Active),
        ("end", Idle),
        ("savepoint b", Active),
        ("rollback to b", Active),
        ("release b", Idle),
        ("", Idle),
    ];
    for (index, (sql, expected)) in steps.into_iter().enumerate() {
        assert_eq!(
            status_after(s, sql).await,
            Some(expected),
            "step {}: {sql}",
            index + 1
        );
    }
    assert_eq!(
        int(s, "select count(*) from t").await,
        0,
        "ON CONFLICT ROLLBACK"
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn a_cancel_or_an_early_close_keeps_the_transaction() {
    let dir = TempDir::new("safety-cancel");
    let mut session = create(&dir).await;
    exec(session.as_mut(), "begin").await;
    let canceller = session.canceller();
    let cancel = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        canceller.cancel().await
    });
    let error = run(session.as_mut(), SLOW_QUERY).await.unwrap_err();
    cancel.await.unwrap().unwrap();
    assert!(matches!(error, Error::Cancelled), "{error:?}");
    assert_eq!(
        session.transaction_status(),
        Some(TransactionStatus::Active),
        "after a cancel"
    );
    {
        let sql = "with recursive n(x) as (select 1 union all select x + 1 from n where x < 100000) \
                   select x from n";
        let mut execution = session.execute(sql).await.unwrap();
        assert!(!execution.next_batch(10).await.unwrap().is_empty());
        execution.close().await.unwrap();
    }
    assert_eq!(
        session.transaction_status(),
        Some(TransactionStatus::Active),
        "after closing a result early"
    );
    exec(session.as_mut(), "rollback").await;
    assert_eq!(session.transaction_status(), Some(TransactionStatus::Idle));
    session.close().await.unwrap();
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
            Some(other) => panic!("{sql}: SQLite names its origins, got {other:?}"),
            None => None,
        })
        .collect()
}

fn named(namespace: &str, relation: &str, column: &str) -> Named {
    Some((namespace.to_owned(), relation.to_owned(), column.to_owned()))
}

/// SQLite looks through views and names the first branch of a `UNION`, so the engine checks the
/// statement too.
#[tokio::test]
async fn origins_name_the_table_column_behind_each_result_column() {
    let dir = TempDir::new("safety-origins");
    let mut other = connect(&config(&dir.path("other.db"), &[("mode", "rwc")])).await;
    exec(other.as_mut(), "create table far (id integer primary key)").await;
    other.close().await.unwrap();
    let mut session = create(&dir).await;
    let s = session.as_mut();
    for sql in [
        "create table t (id integer primary key, v text)",
        "create table u (id integer primary key, t_id integer, w text)",
        "create view vw as select id, v from t",
        "create temp table scratch (k integer)",
        &format!("attach '{}' as o", dir.path("other.db").display()),
    ] {
        exec(s, sql).await;
    }
    let t = |column| named("main", "t", column);
    let cases: Vec<(&str, Vec<Named>)> = vec![
        ("select * from t", vec![t("id"), t("v")]),
        ("select id as k from t x", vec![t("id")]),
        (
            "select t.v, u.w from t join u on u.t_id = t.id",
            vec![t("v"), named("main", "u", "w")],
        ),
        ("select id, v from vw", vec![t("id"), t("v")]),
        (
            "select upper(v), id + 1, count(*), 'x' from t group by v, id",
            vec![None, None, None, None],
        ),
        (
            "with c as (select * from t) select id from c",
            vec![t("id")],
        ),
        ("select id from (select * from t) s", vec![t("id")]),
        ("select id from t union all select id from u", vec![t("id")]),
        ("select distinct v from t", vec![t("v")]),
        ("select k from scratch", vec![named("temp", "scratch", "k")]),
        ("select id from o.far", vec![named("o", "far", "id")]),
        ("select rowid, _rowid_ from t", vec![t("id"), t("id")]),
    ];
    for (sql, expected) in cases {
        assert_eq!(origins_of(s, sql).await, expected, "{sql}");
    }
    session.close().await.unwrap();
}

#[test]
fn every_read_only_code_is_a_refused_write() {
    let refused = |code: Option<&str>| {
        SqliteDriver::new().refused_write(&DbError {
            code: code.map(str::to_owned),
            message: "attempt to write a readonly database".to_owned(),
            detail: None,
            hint: None,
            position: None,
        })
    };
    for code in ["8", "264", "520", "776", "1032", "1288", "1544"] {
        assert!(refused(Some(code)), "{code}");
    }
    for code in ["1", "5", "19", "80", "256", "SQLITE_READONLY", ""] {
        assert!(!refused(Some(code)), "{code:?}");
    }
    assert!(!refused(None));
}
