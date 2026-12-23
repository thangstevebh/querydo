//! The databases a metadata test reads: the servers of `docker/compose.yml` and a SQLite file of
//! the test's own.

use std::env;
use std::path::PathBuf;

use qd_core::{ConnectionConfig, DbKind};
use qd_engine::{Engine, RunState, Secrets, SessionHandle, Settings};
use secrecy::SecretString;

#[derive(Debug, Clone, Copy)]
pub enum Server {
    Postgres,
    MySql,
    MariaDb,
    Sqlite,
    SqlServer2022,
}

pub struct Target {
    pub server: Server,
    file: Option<PathBuf>,
}

impl Target {
    /// `name` tells apart the SQLite files of tests running at once.
    pub fn new(server: Server, name: &str) -> Self {
        let file = matches!(server, Server::Sqlite).then(|| {
            let file = env::temp_dir().join(format!("qd-engine-{name}-{}.db", std::process::id()));
            let _ = std::fs::remove_file(&file);
            file
        });
        Self { server, file }
    }

    pub fn kind(&self) -> DbKind {
        match self.server {
            Server::Postgres => DbKind::Postgres,
            Server::MySql | Server::MariaDb => DbKind::MySql,
            Server::Sqlite => DbKind::Sqlite,
            Server::SqlServer2022 => DbKind::SqlServer,
        }
    }

    /// Test-only defaults of `docker/compose.yml`.
    fn url(&self, admin: bool) -> String {
        let (var, default) = match (self.server, admin) {
            (Server::Postgres, _) => (
                "QD_TEST_POSTGRES_URL",
                "postgres://qd:qd_test@127.0.0.1:55432/qd_test",
            ),
            (Server::MySql, false) => (
                "QD_TEST_MYSQL_URL",
                "mysql://qd:qd_test@127.0.0.1:53306/qd_test",
            ),
            (Server::MySql, true) => (
                "QD_TEST_MYSQL_ROOT_URL",
                "mysql://root:qd_test@127.0.0.1:53306/qd_test",
            ),
            (Server::MariaDb, false) => (
                "QD_TEST_MARIADB_URL",
                "mysql://qd:qd_test@127.0.0.1:53307/qd_test",
            ),
            (Server::MariaDb, true) => (
                "QD_TEST_MARIADB_ROOT_URL",
                "mysql://root:qd_test@127.0.0.1:53307/qd_test",
            ),
            // `qd` may do anything on the test server, as `root` on MySQL.
            (Server::SqlServer2022, _) => (
                "QD_TEST_SQLSERVER_URL",
                "sqlserver://qd:qd_test@127.0.0.1:51433/qd_test",
            ),
            (Server::Sqlite, _) => unreachable!("a SQLite file has no URL"),
        };
        env::var(var).unwrap_or_else(|_| default.to_owned())
    }

    /// The user the metadata connection reads as; `admin` builds the schema (MySQL: creating a
    /// database takes `root`).
    pub fn config(&self, admin: bool) -> (ConnectionConfig, Option<SecretString>) {
        if let Some(file) = &self.file {
            let mut config = ConnectionConfig::new(DbKind::Sqlite);
            config.path = Some(file.clone());
            if admin {
                config.options.insert("mode".to_owned(), "rwc".to_owned());
            }
            return (config, None);
        }
        let (mut config, secret) =
            ConnectionConfig::from_url(&self.url(admin)).expect("a test URL");
        if admin && matches!(self.server, Server::MySql) {
            config
                .options
                .insert("get_server_public_key".to_owned(), "on".to_owned());
        }
        (config, secret)
    }

    /// Statements that drop `namespace` with everything in it and create it empty, for the
    /// metadata user to fill. SQLite: none, the file starts empty.
    pub fn reset(&self, namespace: &str) -> Vec<String> {
        match self.server {
            Server::Postgres => vec![
                format!("drop schema if exists {namespace} cascade"),
                format!("create schema {namespace}"),
            ],
            Server::MySql | Server::MariaDb => vec![
                format!("drop database if exists {namespace}"),
                format!("create database {namespace}"),
                format!("grant all on {namespace}.* to 'qd'@'%'"),
            ],
            Server::Sqlite => Vec::new(),
            // A schema drops only once empty.
            Server::SqlServer2022 => vec![
                format!(
                    "declare @sql nvarchar(max) = N''; \
                     select @sql += N'alter table ' + quotename(s.name) + N'.' \
                       + quotename(t.name) + N' drop constraint ' + quotename(f.name) + N';' \
                     from sys.foreign_keys f \
                     join sys.tables t on t.object_id = f.parent_object_id \
                     join sys.schemas s on s.schema_id = t.schema_id \
                     where s.name = N'{namespace}'; \
                     select @sql += N'drop view ' + quotename(s.name) + N'.' \
                       + quotename(v.name) + N';' \
                     from sys.views v join sys.schemas s on s.schema_id = v.schema_id \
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

    pub async fn admin(&self) -> SessionHandle {
        let (config, secret) = self.config(true);
        let engine = Engine::with_default_drivers(Settings::default());
        engine
            .open(
                &config,
                &Secrets::database(secret.clone()),
                engine.session_options(),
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
}

impl Drop for Target {
    fn drop(&mut self) {
        if let Some(file) = &self.file {
            let _ = std::fs::remove_file(file);
        }
    }
}

pub async fn exec(session: &SessionHandle, sql: &str) {
    let mut run = session.run(sql).await.unwrap();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Done, "{sql}");
}
