//! Opening files, URL options and foreign keys.

mod common;

use common::{TempDir, config, connect, database_code, int, run};
use qd_core::{ConnectErrorKind, ConnectionConfig, Error, Value};
use qd_driver::Driver;
use qd_driver_sqlite::SqliteDriver;
use secrecy::SecretString;

async fn connect_error(config: &ConnectionConfig) -> String {
    match SqliteDriver::new().connect(config, None).await {
        Ok(_) => panic!("expected the connection to fail"),
        Err(Error::Connect {
            kind: ConnectErrorKind::Other,
            message,
        }) => message,
        Err(other) => panic!("expected a connect error, got {other:?}"),
    }
}

#[tokio::test]
async fn a_missing_file_is_an_error_unless_mode_rwc() {
    let dir = TempDir::new("missing");
    let path = dir.path("new.db");
    let message = connect_error(&config(&path, &[])).await;
    assert_eq!(
        message,
        format!(
            "no SQLite database at {}; add ?mode=rwc to create one",
            path.display()
        )
    );
    assert!(!path.exists());

    let mut session = connect(&config(&path, &[("mode", "rwc")])).await;
    assert!(path.exists());
    assert_eq!(session.server().product, "SQLite");
    assert!(
        session.server().version.starts_with("3."),
        "{}",
        session.server().version
    );
    run(session.as_mut(), "create table t(x)").await.unwrap();
    session.close().await.unwrap();

    let mut session = connect(&config(&path, &[])).await;
    assert_eq!(int(session.as_mut(), "select count(*) from t").await, 0);
    session.close().await.unwrap();
}

#[tokio::test]
async fn files_that_cannot_be_opened() {
    let dir = TempDir::new("cannotopen");
    let folder = dir.path("no-such-folder").join("x.db");
    let message = connect_error(&config(&folder, &[("mode", "rwc")])).await;
    assert!(
        message.starts_with("unable to open database file"),
        "{message}"
    );

    let text = dir.path("notes.txt");
    std::fs::write(&text, "not a database at all\n".repeat(20)).unwrap();
    let message = connect_error(&config(&text, &[])).await;
    assert_eq!(
        message,
        format!("file is not a database: {}", text.display())
    );

    match SqliteDriver::new()
        .connect(&config(&text, &[("mode", "wal")]), None)
        .await
    {
        Err(Error::InvalidConfig(message)) => {
            assert_eq!(message, "SQLite option `mode` takes ro, rw or rwc")
        }
        Err(other) => panic!("{other:?}"),
        Ok(_) => panic!("an unknown mode was accepted"),
    }
}

#[tokio::test]
async fn mode_ro_blocks_writes() {
    let dir = TempDir::new("readonly");
    let path = dir.path("test.db");
    let mut session = connect(&config(&path, &[("mode", "rwc")])).await;
    run(session.as_mut(), "create table t(x)").await.unwrap();
    session.close().await.unwrap();

    let mut session = connect(&config(&path, &[("mode", "ro")])).await;
    let error = run(session.as_mut(), "insert into t values (1)")
        .await
        .unwrap_err();
    assert_eq!(database_code(&error), Some("8"), "{error}");
    assert_eq!(int(session.as_mut(), "select count(*) from t").await, 0);
    session.close().await.unwrap();
}

#[tokio::test]
async fn memory_and_a_password_left_in_the_environment() {
    let (config, _) = ConnectionConfig::from_url("sqlite::memory:").unwrap();
    let secret = SecretString::from("for another database");
    let mut session = SqliteDriver::new()
        .connect(&config, Some(&secret))
        .await
        .unwrap();
    let (_, rows) = run(session.as_mut(), "select 'in memory'").await.unwrap();
    assert_eq!(rows, [vec![Value::Text("in memory".into())]]);
    session.close().await.unwrap();
}

const FAMILY: &[&str] = &[
    "create table parent(id integer primary key)",
    "create table child(id integer primary key, parent integer \
     references parent(id) on delete cascade)",
    "insert into parent values (1)",
    "insert into child values (10, 1)",
];

/// Off by default, as in SQLite and `sqlite3`, so a DELETE never cascades.
#[tokio::test]
async fn foreign_keys_are_off_unless_asked_for() {
    let dir = TempDir::new("foreignkeys");
    let path = dir.path("test.db");
    let mut session = connect(&config(&path, &[("mode", "rwc")])).await;
    for sql in FAMILY {
        run(session.as_mut(), sql).await.expect(sql);
    }
    assert_eq!(int(session.as_mut(), "pragma foreign_keys").await, 0);
    run(session.as_mut(), "delete from parent").await.unwrap();
    assert_eq!(int(session.as_mut(), "select count(*) from child").await, 1);
    run(session.as_mut(), "insert into child values (11, 99)")
        .await
        .unwrap();
    session.close().await.unwrap();

    let mut session = connect(&config(&path, &[("foreign_keys", "on")])).await;
    assert_eq!(int(session.as_mut(), "pragma foreign_keys").await, 1);
    let error = run(session.as_mut(), "insert into child values (12, 99)")
        .await
        .unwrap_err();
    assert_eq!(database_code(&error), Some("787"), "{error}");
    run(session.as_mut(), "insert into parent values (2)")
        .await
        .unwrap();
    run(session.as_mut(), "insert into child values (13, 2)")
        .await
        .unwrap();
    run(session.as_mut(), "delete from parent where id = 2")
        .await
        .unwrap();
    assert_eq!(
        int(session.as_mut(), "select count(*) from child where id = 13").await,
        0
    );
    session.close().await.unwrap();
}
