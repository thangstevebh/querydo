//! The databases an import test writes to: the servers of `docker/compose.yml` and a SQLite file
//! of the test's own, each test in a schema or database of its own.

#![allow(dead_code)]

use std::env;
use std::path::{Path, PathBuf};

use qd_core::{ColumnInfo, ConnectionConfig, DbKind, Value};
use qd_engine::{
    Engine, ImportError, ImportProgress, ImportSummary, RunState, Secrets, SessionHandle, Settings,
};
use qd_import::{ColumnMap, CsvOptions, CsvSource, sniff};
use secrecy::SecretString;
use tokio::sync::watch;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Database {
    Postgres,
    MySql,
    MariaDb,
    Sqlite,
    SqlServer,
}

pub const ALL: [Database; 5] = [
    Database::Postgres,
    Database::MySql,
    Database::MariaDb,
    Database::Sqlite,
    Database::SqlServer,
];

pub struct Db {
    pub server: Database,
    pub engine: Engine,
    /// Each test has its own, as tests run at once.
    pub namespace: String,
    file: Option<PathBuf>,
}

impl Db {
    pub async fn new(server: Database, name: &str, settings: Settings) -> Self {
        let file = matches!(server, Database::Sqlite).then(|| {
            let file = env::temp_dir().join(format!("qd-import-{name}-{}.db", std::process::id()));
            let _ = std::fs::remove_file(&file);
            file
        });
        let db = Self {
            server,
            engine: Engine::with_default_drivers(settings),
            namespace: format!("qd_{}", name.replace('-', "_")),
            file,
        };
        let admin = db.open(true, false).await;
        for sql in db.reset() {
            exec(&admin, &sql).await;
        }
        admin.close().await.unwrap();
        db
    }

    pub fn kind(&self) -> DbKind {
        match self.server {
            Database::Postgres => DbKind::Postgres,
            Database::MySql | Database::MariaDb => DbKind::MySql,
            Database::Sqlite => DbKind::Sqlite,
            Database::SqlServer => DbKind::SqlServer,
        }
    }

    /// Test-only defaults of `docker/compose.yml`.
    fn url(&self, admin: bool) -> String {
        let (var, default) = match (self.server, admin) {
            (Database::Postgres, _) => (
                "QD_TEST_POSTGRES_URL",
                "postgres://qd:qd_test@127.0.0.1:55432/qd_test",
            ),
            (Database::MySql, false) => (
                "QD_TEST_MYSQL_URL",
                "mysql://qd:qd_test@127.0.0.1:53306/qd_test",
            ),
            (Database::MySql, true) => (
                "QD_TEST_MYSQL_ROOT_URL",
                "mysql://root:qd_test@127.0.0.1:53306/qd_test",
            ),
            (Database::MariaDb, false) => (
                "QD_TEST_MARIADB_URL",
                "mysql://qd:qd_test@127.0.0.1:53307/qd_test",
            ),
            (Database::MariaDb, true) => (
                "QD_TEST_MARIADB_ROOT_URL",
                "mysql://root:qd_test@127.0.0.1:53307/qd_test",
            ),
            (Database::SqlServer, _) => (
                "QD_TEST_SQLSERVER_URL",
                "sqlserver://qd:qd_test@127.0.0.1:51433/qd_test",
            ),
            (Database::Sqlite, _) => unreachable!("a SQLite file has no URL"),
        };
        env::var(var).unwrap_or_else(|_| default.to_owned())
    }

    pub fn config(&self, admin: bool) -> (ConnectionConfig, Option<SecretString>) {
        if let Some(file) = &self.file {
            let mut config = ConnectionConfig::new(DbKind::Sqlite);
            config.path = Some(file.clone());
            config.options.insert("mode".to_owned(), "rwc".to_owned());
            return (config, None);
        }
        let (mut config, secret) =
            ConnectionConfig::from_url(&self.url(admin)).expect("a test URL");
        if admin && matches!(self.server, Database::MySql) {
            config
                .options
                .insert("get_server_public_key".to_owned(), "on".to_owned());
        }
        (config, secret)
    }

    fn reset(&self) -> Vec<String> {
        let namespace = &self.namespace;
        match self.server {
            Database::Postgres => vec![
                format!("drop schema if exists {namespace} cascade"),
                format!("create schema {namespace}"),
            ],
            Database::MySql | Database::MariaDb => vec![
                format!("drop database if exists {namespace}"),
                format!("create database {namespace}"),
                format!("grant all on {namespace}.* to 'qd'@'%'"),
            ],
            Database::Sqlite => Vec::new(),
            Database::SqlServer => vec![
                // Foreign keys first: a table they point to cannot be dropped.
                format!(
                    "declare @sql nvarchar(max) = N''; \
                     select @sql += N'alter table ' + quotename(s.name) + N'.' \
                       + quotename(t.name) + N' drop constraint ' + quotename(f.name) + N';' \
                     from sys.foreign_keys f \
                     join sys.tables t on t.object_id = f.parent_object_id \
                     join sys.schemas s on s.schema_id = t.schema_id \
                     where s.name = N'{namespace}'; \
                     select @sql += N'drop table ' + quotename(s.name) + N'.' \
                       + quotename(t.name) + N';' \
                     from sys.tables t join sys.schemas s on s.schema_id = t.schema_id \
                     where s.name = N'{namespace}'; \
                     exec sys.sp_executesql @sql; \
                     if schema_id(N'{namespace}') is not null drop schema {namespace}"
                ),
                format!("create schema {namespace}"),
            ],
        }
    }

    pub async fn open(&self, admin: bool, read_only: bool) -> SessionHandle {
        let (mut config, secret) = self.config(admin);
        config.read_only = read_only;
        self.engine
            .open(
                &config,
                &Secrets::database(secret),
                self.engine.session_options(),
            )
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "cannot reach the test {:?} ({error}); start it with \
                     `docker compose -f docker/compose.yml up -d --wait`",
                    self.server
                )
            })
    }

    /// The schema the table is in; `None` on SQLite.
    pub fn schema(&self) -> Option<String> {
        (self.server != Database::Sqlite).then(|| self.namespace.clone())
    }

    pub fn table(&self, name: &str) -> String {
        match self.schema() {
            Some(schema) => format!("{schema}.{name}"),
            None => name.to_owned(),
        }
    }

    /// The table's columns, as the shells read them from `Metadata`.
    pub async fn columns(&self, table: &str) -> Vec<ColumnInfo> {
        let (config, secret) = self.config(false);
        let metadata = self.engine.metadata(&config);
        metadata.connect(&Secrets::database(secret)).await.unwrap();
        let namespace = self.schema().unwrap_or_else(|| "main".to_owned());
        let mut columns = metadata.columns(&namespace, &[table]).await.unwrap();
        columns.remove(table).expect("the table exists").to_vec()
    }

    /// The flow the shells follow: sniff, match columns by name, read the file into the table.
    pub async fn import_file(
        &self,
        session: &SessionHandle,
        table: &str,
        path: &Path,
        null_text: Option<&str>,
        progress: watch::Sender<ImportProgress>,
    ) -> Result<ImportSummary, ImportError> {
        let columns = self.columns(table).await;
        let names: Vec<String> = columns.iter().map(|column| column.name.clone()).collect();
        let sniffed = sniff(path, &names).unwrap();
        let map = if sniffed.header {
            ColumnMap::by_name(&sniffed.first, &columns, self.kind()).unwrap()
        } else {
            ColumnMap::by_position(sniffed.first.len(), &columns, self.kind()).unwrap()
        };
        let options = CsvOptions {
            delimiter: sniffed.delimiter,
            header: sniffed.header,
            null_text: null_text.map(str::to_owned),
        };
        let source = CsvSource::open(path, &options, &map).unwrap();
        let target = map.target(self.schema(), table.to_owned());
        session.import(target, Box::new(source), progress).await
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        if let Some(file) = &self.file {
            let _ = std::fs::remove_file(file);
        }
    }
}

pub async fn exec(session: &SessionHandle, sql: &str) {
    let mut run = session.run(sql).await.unwrap();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Done, "{sql}: {status:?}");
}

/// The rows of `sql`, every value as the grid shows it, `None` for NULL.
pub async fn rows(session: &SessionHandle, sql: &str) -> Vec<Vec<Option<String>>> {
    let mut run = session.run(sql).await.unwrap();
    run.load_all();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Done, "{sql}: {status:?}");
    let buffer = run.buffer();
    let view = buffer.rows(0..buffer.len());
    let mut scratch = String::new();
    (0..view.len())
        .map(|index| {
            view.get(index)
                .unwrap()
                .iter()
                .map(|value| match value {
                    Value::Null => None,
                    value => Some(qd_core::value_text(value, &mut scratch).to_owned()),
                })
                .collect()
        })
        .collect()
}

pub async fn count(session: &SessionHandle, table: &str) -> u64 {
    let found = rows(session, &format!("select count(*) from {table}")).await;
    found[0][0].as_deref().unwrap().parse().unwrap()
}

/// A file in the temp directory, removed on drop.
pub struct TempCsv(pub PathBuf);

impl TempCsv {
    pub fn new(name: &str, bytes: &[u8]) -> Self {
        let path = env::temp_dir().join(format!("qd-import-{name}-{}.csv", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        Self(path)
    }
}

impl Drop for TempCsv {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
