use std::time::Duration;

use qd_core::{
    Capabilities, ConnectErrorKind, ConnectionConfig, DbKind, Error, Namespace, Relation,
    RelationDetails, RelationKind, Row, Value,
};
use qd_driver::testing::{FakeCatalog, FakeDriver, FakeNamespace, FakeRelation};
use qd_driver::{Driver, Execution, Outcome, Session};

async fn connect(driver: &FakeDriver) -> Box<dyn Session> {
    driver
        .connect(&ConnectionConfig::new(DbKind::Postgres), None)
        .await
        .unwrap()
}

fn ints(rows: &[Row]) -> Vec<i64> {
    rows.iter()
        .map(|row| match row.as_slice() {
            [Value::Int(n)] => *n,
            other => panic!("expected one Int, got {other:?}"),
        })
        .collect()
}

async fn batches(execution: &mut dyn Execution, max_rows: usize) -> Vec<Vec<i64>> {
    let mut out = Vec::new();
    loop {
        let batch = execution.next_batch(max_rows).await.unwrap();
        if batch.is_empty() {
            return out;
        }
        out.push(ints(&batch));
    }
}

#[tokio::test]
async fn rows_come_in_batches() {
    let driver = FakeDriver::new(DbKind::Postgres);
    let mut session = connect(&driver).await;
    let mut execution = session.execute("ROWS 5;").await.unwrap();
    assert!(matches!(execution.outcome(), Outcome::Rows { columns } if columns[0].name == "n"));
    assert_eq!(
        batches(execution.as_mut(), 2).await,
        [vec![1, 2], vec![3, 4], vec![5]]
    );
}

#[tokio::test]
async fn error_after_some_rows_keeps_earlier_batches() {
    let driver = FakeDriver::new(DbKind::Postgres);
    let mut session = connect(&driver).await;
    let mut execution = session.execute("rows 10 fail_after 3").await.unwrap();
    assert_eq!(ints(&execution.next_batch(2).await.unwrap()), [1, 2]);
    assert_eq!(ints(&execution.next_batch(2).await.unwrap()), [3]);
    match execution.next_batch(2).await {
        Err(Error::Database(db)) => assert_eq!(db.code.as_deref(), Some("22012")),
        other => panic!("expected a database error, got {other:?}"),
    }
    execution.close().await.unwrap();
    drop(execution);
    let mut execution = session.execute("rows 1").await.unwrap();
    assert_eq!(batches(execution.as_mut(), 10).await, [vec![1]]);
}

#[tokio::test]
async fn several_result_sets() {
    let driver = FakeDriver::new(DbKind::MySql);
    let mut session = connect(&driver).await;
    let mut execution = session.execute("results 2 1").await.unwrap();
    assert_eq!(batches(execution.as_mut(), 10).await, [vec![1, 2]]);
    assert!(execution.next_result().await.unwrap());
    assert_eq!(batches(execution.as_mut(), 10).await, [vec![1]]);
    assert!(!execution.next_result().await.unwrap());
}

#[tokio::test]
async fn cancel_while_rows_stream() {
    let driver = FakeDriver::new(DbKind::Postgres);
    let mut session = connect(&driver).await;
    let canceller = session.canceller();
    let mut execution = session.execute("rows 1000").await.unwrap();
    assert_eq!(execution.next_batch(10).await.unwrap().len(), 10);
    canceller.cancel().await.unwrap();
    assert!(matches!(
        execution.next_batch(10).await,
        Err(Error::Cancelled)
    ));
}

#[tokio::test]
async fn cancel_with_nothing_running_does_nothing() {
    let driver = FakeDriver::new(DbKind::Postgres);
    let mut session = connect(&driver).await;
    session.canceller().cancel().await.unwrap();
    let mut execution = session.execute("rows 2").await.unwrap();
    assert_eq!(batches(execution.as_mut(), 10).await, [vec![1, 2]]);
}

#[tokio::test]
async fn sleep_finishes_when_not_cancelled() {
    let driver = FakeDriver::new(DbKind::Postgres);
    let mut session = connect(&driver).await;
    let mut execution = session.execute("sleep 20").await.unwrap();
    assert_eq!(batches(execution.as_mut(), 10).await, [vec![1]]);
    assert_eq!(driver.server().running(), 0);
}

#[tokio::test]
async fn dropped_sleep_stops_counting_as_running() {
    let driver = FakeDriver::new(DbKind::Postgres);
    let server = driver.server();
    let mut session = connect(&driver).await;
    let mut execution = session.execute("sleep 30000").await.unwrap();
    let read = tokio::time::timeout(Duration::from_millis(50), execution.next_batch(1)).await;
    assert!(read.is_err(), "sleep should still run");
    assert_eq!(server.running(), 0);
}

#[tokio::test]
async fn lost_connection_stays_lost() {
    let driver = FakeDriver::new(DbKind::Postgres);
    let mut session = connect(&driver).await;
    assert!(matches!(
        session.execute("lose_connection").await.err(),
        Some(Error::ConnectionLost { .. })
    ));
    assert!(matches!(
        session.execute("rows 1").await.err(),
        Some(Error::ConnectionLost { .. })
    ));
}

#[tokio::test]
async fn connect_errors_on_request() {
    let driver = FakeDriver::new(DbKind::Postgres);
    for (option, expected) in [
        ("auth", ConnectErrorKind::Auth),
        ("network", ConnectErrorKind::Network),
    ] {
        let mut config = ConnectionConfig::new(DbKind::Postgres);
        config
            .options
            .insert("fake.connect".to_owned(), option.to_owned());
        match driver.connect(&config, None).await {
            Err(Error::Connect { kind, .. }) => assert_eq!(kind, expected),
            Err(other) => panic!("expected a connect error, got {other:?}"),
            Ok(_) => panic!("expected a connect error"),
        }
    }
    assert_eq!(driver.server().open_sessions(), 0);
}

#[tokio::test]
async fn server_records_statements_and_sessions() {
    let driver = FakeDriver::new(DbKind::Postgres);
    let server = driver.server();
    let mut first = connect(&driver).await;
    let second = connect(&driver).await;
    assert_eq!(server.open_sessions(), 2);
    first.execute("rows 1").await.unwrap();
    assert!(first.execute("selec 1").await.is_err());
    assert_eq!(server.executed(), ["rows 1", "selec 1"]);
    first.close().await.unwrap();
    drop(second);
    assert_eq!(server.open_sessions(), 0);
}

fn catalog() -> FakeCatalog {
    FakeCatalog {
        namespaces: vec![FakeNamespace {
            namespace: Namespace {
                name: "app".to_owned(),
                is_default: true,
            },
            relations: ["orders", "payroll"]
                .into_iter()
                .map(|name| FakeRelation {
                    ddl: format!("CREATE TABLE app.{name} ();"),
                    denied: name == "payroll",
                    ..FakeRelation::new(
                        Relation {
                            name: name.to_owned(),
                            kind: RelationKind::Table,
                            comment: None,
                        },
                        RelationDetails::default(),
                    )
                })
                .collect(),
        }],
    }
}

#[tokio::test]
async fn introspector_reads_the_catalog_through_the_session() {
    let driver = FakeDriver::new(DbKind::Postgres);
    let server = driver.server();
    server.set_catalog(catalog());
    let introspector = driver.introspector();
    let mut session = connect(&driver).await;
    let names: Vec<String> = introspector
        .relations(session.as_mut(), "app")
        .await
        .unwrap()
        .into_iter()
        .map(|relation| relation.name)
        .collect();
    assert_eq!(names, ["orders", "payroll"]);
    assert_eq!(
        introspector
            .ddl(session.as_mut(), "app", "orders")
            .await
            .unwrap()
            .as_deref(),
        Some("CREATE TABLE app.orders ();")
    );
    assert_eq!(
        introspector
            .details(session.as_mut(), "app", "gone")
            .await
            .unwrap(),
        None
    );
    match introspector
        .details(session.as_mut(), "app", "payroll")
        .await
    {
        Err(Error::Database(db)) => assert_eq!(db.code.as_deref(), Some("42501")),
        other => panic!("expected a permission error, got {other:?}"),
    }
    assert_eq!(
        server.executed(),
        [
            "meta relations app",
            "meta ddl app.orders",
            "meta details app.gone",
            "meta details app.payroll"
        ]
    );
    assert_eq!(server.open_results(), 0);
}

#[tokio::test]
async fn introspector_waits_and_can_be_cancelled() {
    let driver = FakeDriver::new(DbKind::Postgres);
    let server = driver.server();
    server.set_catalog(catalog());
    server.set_meta_delay(Duration::from_secs(30));
    let introspector = driver.introspector();
    let mut session = connect(&driver).await;
    let canceller = session.canceller();
    let read = introspector.namespaces(session.as_mut());
    let cancel = async {
        while server.running() == 0 {
            tokio::task::yield_now().await;
        }
        canceller.cancel().await.unwrap();
    };
    let (read, ()) = tokio::join!(read, cancel);
    assert!(matches!(read, Err(Error::Cancelled)), "{read:?}");
    server.set_meta_delay(Duration::ZERO);
    assert_eq!(
        introspector
            .namespaces(session.as_mut())
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn lost_connections_fail_open_sessions_only() {
    let driver = FakeDriver::new(DbKind::Postgres);
    let server = driver.server();
    let introspector = driver.introspector();
    let mut old = connect(&driver).await;
    server.lose_connections();
    let mut new = connect(&driver).await;
    for _ in 0..2 {
        assert!(matches!(
            introspector.namespaces(old.as_mut()).await,
            Err(Error::ConnectionLost { .. })
        ));
    }
    assert!(introspector.namespaces(new.as_mut()).await.is_ok());
}

#[tokio::test]
async fn the_default_introspector_is_unsupported() {
    struct Bare;
    impl Driver for Bare {
        fn kind(&self) -> DbKind {
            DbKind::Sqlite
        }
        fn connect<'a>(
            &'a self,
            _: &'a ConnectionConfig,
            _: Option<&'a secrecy::SecretString>,
        ) -> qd_driver::BoxFuture<'a, qd_core::Result<Box<dyn Session>>> {
            unreachable!()
        }
    }
    let fake = FakeDriver::new(DbKind::Sqlite);
    let mut session = connect(&fake).await;
    assert!(matches!(
        Bare.introspector().namespaces(session.as_mut()).await,
        Err(Error::Unsupported(_))
    ));
    assert!(fake.server().executed().is_empty());
}

#[test]
fn a_driver_answers_with_the_table_unless_it_knows_better() {
    struct Own;
    impl Driver for Own {
        fn kind(&self) -> DbKind {
            DbKind::Postgres
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                parallel_writes: false,
                ..DbKind::Postgres.capabilities()
            }
        }
        fn connect<'a>(
            &'a self,
            _: &'a ConnectionConfig,
            _: Option<&'a secrecy::SecretString>,
        ) -> qd_driver::BoxFuture<'a, qd_core::Result<Box<dyn Session>>> {
            unreachable!()
        }
    }
    for kind in DbKind::ALL {
        let driver: Box<dyn Driver> = Box::new(FakeDriver::new(kind));
        assert_eq!(driver.capabilities(), kind.capabilities());
    }
    let own: Box<dyn Driver> = Box::new(Own);
    assert_ne!(own.capabilities(), DbKind::Postgres.capabilities());
}

async fn connect_as(driver: &FakeDriver, kind: DbKind, read_only: bool) -> Box<dyn Session> {
    let mut config = ConnectionConfig::new(kind);
    config.read_only = read_only;
    driver.connect(&config, None).await.unwrap()
}

/// The tag of a command, or the error code; reads rows to the end, so a failure while reading
/// counts.
async fn answer(session: &mut dyn Session, sql: &str) -> String {
    let mut execution = match session.execute(sql).await {
        Ok(execution) => execution,
        Err(Error::Database(error)) => return error.code.unwrap_or_default(),
        Err(other) => panic!("{sql}: {other:?}"),
    };
    let tag = match execution.outcome() {
        Outcome::Command { tag, .. } => tag.clone().unwrap_or_default(),
        Outcome::Rows { .. } => "rows".to_owned(),
    };
    loop {
        match execution.next_batch(100).await {
            Ok(batch) if batch.is_empty() => break,
            Ok(_) => {}
            Err(Error::Database(error)) => return error.code.unwrap_or_default(),
            Err(other) => panic!("{sql}: {other:?}"),
        }
    }
    execution.close().await.unwrap();
    tag
}

#[tokio::test]
async fn transactions_follow_the_commands() {
    use qd_core::TransactionStatus::{Active, Failed, Idle};
    let driver = FakeDriver::new(DbKind::Postgres);
    let mut session = connect(&driver).await;
    let steps = [
        ("rows 1", "rows", Idle),
        ("vacuum", "VACUUM", Idle),
        ("BEGIN;", "BEGIN", Active),
        ("rows 2", "rows", Active),
        ("vacuum", "25001", Failed),
        ("rows 1", "25P02", Failed),
        ("commit", "ROLLBACK", Idle),
        ("begin", "BEGIN", Active),
        ("rows 3 fail_after 1", "22012", Failed),
        ("rollback", "ROLLBACK", Idle),
        ("start   transaction", "BEGIN", Active),
        ("selec 1", "42601", Failed),
        ("rollback", "ROLLBACK", Idle),
        ("begin", "BEGIN", Active),
        ("create table t", "CREATE", Active),
        ("commit", "COMMIT", Idle),
    ];
    for (sql, expected, status) in steps {
        assert_eq!(answer(session.as_mut(), sql).await, expected, "{sql}");
        assert_eq!(session.transaction_status(), Some(status), "{sql}");
    }

    let mut mysql = connect_as(&driver, DbKind::MySql, false).await;
    let steps = [
        ("rows 1", "rows", Idle),
        ("set autocommit = 0", "SET", Idle),
        ("rows 1", "rows", Active),
        ("selec 1", "42601", Active),
        ("delete from t", "DELETE", Active),
        ("create table t", "CREATE", Idle),
        ("insert into t", "INSERT", Active),
        ("set autocommit = 1", "SET", Idle),
        ("rows 1", "rows", Idle),
        ("begin", "BEGIN", Active),
        ("rows 3 fail_after 1", "22012", Active),
        ("rollback", "ROLLBACK", Idle),
    ];
    for (sql, expected, status) in steps {
        assert_eq!(answer(mysql.as_mut(), sql).await, expected, "MySQL {sql}");
        assert_eq!(mysql.transaction_status(), Some(status), "MySQL {sql}");
    }
}

#[tokio::test]
async fn a_cancelled_statement_fails_a_postgres_transaction() {
    let driver = FakeDriver::new(DbKind::Postgres);
    let mut session = connect(&driver).await;
    answer(session.as_mut(), "begin").await;
    let canceller = session.canceller();
    let mut execution = session.execute("sleep 30000").await.unwrap();
    let (rows, ()) = tokio::join!(execution.next_batch(10), async {
        tokio::time::sleep(Duration::from_millis(20)).await;
        canceller.cancel().await.unwrap();
    });
    assert!(matches!(rows, Err(Error::Cancelled)));
    drop(execution);
    assert_eq!(
        session.transaction_status(),
        Some(qd_core::TransactionStatus::Failed)
    );
}

#[tokio::test]
async fn a_read_only_session_refuses_writes() {
    let driver = FakeDriver::new(DbKind::Postgres);
    let mut session = connect_as(&driver, DbKind::Postgres, true).await;
    for sql in [
        "update 1",
        "insert into t",
        "drop table t",
        "select nextval",
    ] {
        assert_eq!(answer(session.as_mut(), sql).await, "25006", "{sql}");
    }
    let refused = session.execute("select nextval").await.err().unwrap();
    assert_eq!(
        refused.to_string(),
        "cannot execute nextval() in a read-only transaction (25006)"
    );
    assert_eq!(answer(session.as_mut(), "rows 2").await, "rows");
    answer(session.as_mut(), "begin").await;
    assert_eq!(answer(session.as_mut(), "update 1").await, "25006");
    assert_eq!(
        session.transaction_status(),
        Some(qd_core::TransactionStatus::Failed)
    );

    let mut writable = connect(&driver).await;
    assert_eq!(answer(writable.as_mut(), "select nextval").await, "rows");
    assert_eq!(answer(writable.as_mut(), "update 2").await, "UPDATE 2");
}

fn db_error(code: &str) -> qd_core::DbError {
    qd_core::DbError {
        code: Some(code.to_owned()),
        message: "new row violates check constraint".to_owned(),
        detail: None,
        hint: None,
        position: None,
    }
}

#[tokio::test]
async fn answers_follow_the_statement_prefix() {
    use qd_core::TransactionStatus::{Active, Failed};
    use qd_driver::testing::FakeAnswer;
    let driver = FakeDriver::new(DbKind::Postgres);
    let server = driver.server();
    let column = qd_core::Column {
        name: "status".to_owned(),
        type_name: "text".to_owned(),
        nullable: Some(true),
        origin: None,
    };
    server.answer(
        "update \"orders\"",
        FakeAnswer::Rows {
            columns: vec![column],
            rows: vec![vec![Value::Text("a".into())], vec![Value::Text("b".into())]],
        },
    );
    server.answer("UPDATE  \"orders\" set x", FakeAnswer::Affected(3));
    server.answer("update \"bad\"", FakeAnswer::Error(db_error("23514")));
    let mut session = connect(&driver).await;

    let mut execution = session
        .execute("update \"orders\" set \"status\" = 'a'\nwhere \"id\" = '1'\nreturning \"status\"")
        .await
        .unwrap();
    assert!(
        matches!(execution.outcome(), Outcome::Rows { columns } if columns[0].name == "status")
    );
    assert_eq!(execution.next_batch(1).await.unwrap().len(), 1);
    assert_eq!(execution.next_batch(5).await.unwrap().len(), 1);
    assert!(execution.next_batch(5).await.unwrap().is_empty());
    execution.close().await.unwrap();
    drop(execution);

    assert_eq!(
        answer(session.as_mut(), "update \"orders\" SET x = 1;").await,
        "UPDATE 3",
        "the later prefix wins"
    );
    assert_eq!(
        answer(session.as_mut(), "savepoint qd_edit").await,
        "SAVEPOINT"
    );
    assert_eq!(
        answer(session.as_mut(), "release savepoint qd_edit").await,
        "RELEASE"
    );
    answer(session.as_mut(), "begin").await;
    assert_eq!(
        answer(session.as_mut(), "update \"bad\" set").await,
        "23514"
    );
    assert_eq!(session.transaction_status(), Some(Failed));
    assert_eq!(
        answer(session.as_mut(), "update \"orders\" set").await,
        "25P02"
    );
    answer(session.as_mut(), "rollback").await;

    let mut read_only = connect_as(&driver, DbKind::Postgres, true).await;
    assert_eq!(
        answer(read_only.as_mut(), "update \"orders\" set").await,
        "25006"
    );
    answer(session.as_mut(), "begin").await;
    server.answer("update \"gone\"", FakeAnswer::Lost);
    assert!(matches!(
        session.execute("update \"gone\" set").await.err(),
        Some(Error::ConnectionLost { .. })
    ));
    assert!(matches!(
        session.execute("select 1").await.err(),
        Some(Error::ConnectionLost { .. })
    ));
    assert_eq!(session.transaction_status(), Some(Active));
}

#[tokio::test]
async fn origins_and_product_come_from_the_test() {
    let driver = FakeDriver::new(DbKind::Postgres);
    let server = driver.server();
    let orders = qd_core::RelationColumn {
        namespace: "public".to_owned(),
        relation: "orders".to_owned(),
        kind: RelationKind::Table,
        column: "id".to_owned(),
    };
    server.set_origins([((16384, 1), orders.clone())].into());
    let mut session = connect(&driver).await;
    assert_eq!(session.server().product, "Fake");
    let origins = driver
        .introspector()
        .origins(session.as_mut(), &[(16384, 1), (16384, 2)])
        .await
        .unwrap();
    assert_eq!(origins, [Some(orders), None]);
    assert_eq!(server.meta_reads(), ["origins"]);

    let mut config = ConnectionConfig::new(DbKind::MySql);
    config
        .options
        .insert("fake.product".to_owned(), "MariaDB".to_owned());
    let session = driver.connect(&config, None).await.unwrap();
    assert_eq!(session.server().product, "MariaDB");
}
