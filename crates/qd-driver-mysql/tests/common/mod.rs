#![allow(dead_code)]

use std::collections::BTreeSet;
use std::env;

use qd_core::{
    AutoKind, ConnectionConfig, DbKind, Error, MetadataLimit, Relation, RelationKind, Result, Row,
    ServerInfo, TlsConfig, TlsMode, TransactionStatus, Value,
};
use qd_driver::conformance::Target;
use qd_driver::conformance::check::{Checks, Expect, pairs};
use qd_driver::conformance::meta::{MetaTarget, ODD_NAME, prepare};
use qd_driver::conformance::safety::{Origins, Probe, ReadOnly, ReadOnlyAccount, Transactions};
use qd_driver::{BoxFuture, Driver, Introspector, Outcome, Session};
use qd_driver_mysql::MySqlDriver;
use secrecy::SecretString;

/// Test-only defaults of `docker/compose.yml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Server {
    MySql,
    MariaDb,
    /// Version matrix: off unless started with `--profile matrix`.
    MySql80,
    MariaDb1011,
}

impl Server {
    /// The versions `cargo test --workspace` runs against.
    pub const ALL: [Server; 2] = [Server::MySql, Server::MariaDb];

    pub fn name(self) -> &'static str {
        match self {
            Self::MySql => "mysql",
            Self::MariaDb => "mariadb",
            Self::MySql80 => "mysql80",
            Self::MariaDb1011 => "mariadb1011",
        }
    }

    fn port(self) -> u16 {
        match self {
            Self::MySql => 53306,
            Self::MariaDb => 53307,
            Self::MySql80 => 53308,
            Self::MariaDb1011 => 53309,
        }
    }

    /// The `qd` user the shared test databases give every test.
    pub fn url(self) -> String {
        let var = match self {
            Self::MySql => "QD_TEST_MYSQL_URL",
            Self::MariaDb => "QD_TEST_MARIADB_URL",
            Self::MySql80 => "QD_TEST_MYSQL_80_URL",
            Self::MariaDb1011 => "QD_TEST_MARIADB_1011_URL",
        };
        env::var(var)
            .unwrap_or_else(|_| format!("mysql://qd:qd_test@127.0.0.1:{}/qd_test", self.port()))
    }

    /// For what `qd` may not do: triggers on MySQL with the binary log on, users.
    pub fn root_url(self) -> String {
        let var = match self {
            Self::MySql => "QD_TEST_MYSQL_ROOT_URL",
            Self::MariaDb => "QD_TEST_MARIADB_ROOT_URL",
            Self::MySql80 => "QD_TEST_MYSQL_80_ROOT_URL",
            Self::MariaDb1011 => "QD_TEST_MARIADB_1011_ROOT_URL",
        };
        env::var(var)
            .unwrap_or_else(|_| format!("mysql://root:qd_test@127.0.0.1:{}/qd_test", self.port()))
    }

    pub fn settings(self) -> (ConnectionConfig, Option<SecretString>) {
        parse(&self.url())
    }

    pub async fn connect(self) -> Box<dyn Session> {
        connect_url(&self.url()).await
    }

    /// `root` as settings; on MySQL with the server's key, since the server caches a password only
    /// after one full sign-in and the connection is not encrypted.
    pub fn root_settings(self) -> (ConnectionConfig, Option<SecretString>) {
        let (mut config, secret) = parse(&self.root_url());
        if !self.is_mariadb() {
            public_key(&mut config);
        }
        (config, secret)
    }

    pub async fn connect_root(self) -> Box<dyn Session> {
        let (config, secret) = self.root_settings();
        connect_with(&config, secret.as_ref()).await
    }

    /// An account a test made, signing in like `root` does; its password is its name.
    pub async fn connect_as(self, user: &str, database: &str) -> Box<dyn Session> {
        let (mut config, _) = self.root_settings();
        config.user = Some(user.to_owned());
        config.database = Some(database.to_owned());
        connect_with(&config, Some(&SecretString::from(user))).await
    }
}

fn public_key(config: &mut ConnectionConfig) {
    config
        .options
        .insert("get_server_public_key".to_owned(), "on".to_owned());
}

pub fn parse(url: &str) -> (ConnectionConfig, Option<SecretString>) {
    ConnectionConfig::from_url(url).expect("not a valid test URL")
}

pub async fn connect_url(url: &str) -> Box<dyn Session> {
    let (config, secret) = parse(url);
    connect_with(&config, secret.as_ref()).await
}

pub async fn connect_with(
    config: &ConnectionConfig,
    secret: Option<&SecretString>,
) -> Box<dyn Session> {
    MySqlDriver::new()
        .connect(config, secret)
        .await
        .unwrap_or_else(|error| {
            panic!(
                "cannot reach the test database at {} ({error}); start it with \
                 `docker compose -f docker/compose.yml up -d --wait`",
                config.port.unwrap_or_default()
            )
        })
}

pub async fn try_connect(url: &str) -> Result<Box<dyn Session>> {
    let (config, secret) = parse(url);
    MySqlDriver::new().connect(&config, secret.as_ref()).await
}

/// Runs one statement to the end and returns its outcome and rows.
pub async fn run(session: &mut dyn Session, sql: &str) -> Result<(Outcome, Vec<Row>)> {
    let mut execution = session.execute(sql).await?;
    let outcome = execution.outcome().clone();
    let mut rows = Vec::new();
    loop {
        let batch = execution.next_batch(1_000).await?;
        if batch.is_empty() {
            break;
        }
        rows.extend(batch);
    }
    execution.close().await?;
    Ok((outcome, rows))
}

pub async fn exec(session: &mut dyn Session, sql: &str) {
    if let Err(error) = run(session, sql).await {
        panic!("{sql}: {error}");
    }
}

pub async fn int(session: &mut dyn Session, sql: &str) -> i64 {
    match run(session, sql).await.expect(sql).1.as_slice() {
        [row] => match row.as_slice() {
            [Value::Int(n)] => *n,
            other => panic!("{sql}: expected one Int, got {other:?}"),
        },
        rows => panic!("{sql}: expected one row, got {}", rows.len()),
    }
}

/// A word of `information_schema.keywords`: MariaDB also lists operators such as `<=>`.
pub fn is_word(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The keywords the server rejects as an unquoted column name. MariaDB has no `reserved` column in
/// `information_schema.keywords`, so the server is asked word by word.
pub async fn reserved_words(session: &mut dyn Session) -> BTreeSet<String> {
    let (_, rows) = run(
        session,
        "select upper(word) from information_schema.keywords",
    )
    .await
    .unwrap();
    let mut reserved = BTreeSet::new();
    for row in rows {
        let word = match &row[..] {
            [Value::Text(word)] if is_word(word) => word,
            [Value::Text(_)] => continue,
            other => panic!("expected one Text, got {other:?}"),
        };
        match run(
            session,
            &format!("create temporary table qd_keyword ({word} int)"),
        )
        .await
        {
            Ok(_) => exec(session, "drop temporary table qd_keyword").await,
            Err(error) if database_code(&error) == Some("1064") => {
                reserved.insert(word.clone());
            }
            Err(error) => panic!("{word}: {error}"),
        }
    }
    reserved
}

pub fn database_code(error: &Error) -> Option<&str> {
    match error {
        Error::Database(db) => db.code.as_deref(),
        _ => None,
    }
}

/// One integer column holding 1..=`n` in order, from digit tables crossed with each other.
pub fn select_rows(n: u64) -> String {
    let mut places = 1;
    while 10_u64.pow(places) < n {
        places += 1;
    }
    let digits = "(select 0 d union all select 1 union all select 2 union all select 3 \
                  union all select 4 union all select 5 union all select 6 union all select 7 \
                  union all select 8 union all select 9)";
    let tables: Vec<String> = (0..places).map(|i| format!("{digits} t{i}")).collect();
    let sum: Vec<String> = (0..places)
        .map(|i| format!("t{i}.d * {}", 10_u64.pow(i)))
        .collect();
    format!(
        "select n from (select {} + 1 as n from {}) s where n <= {n} order by n",
        sum.join(" + "),
        tables.join(" cross join ")
    )
}

pub const SLOW_QUERY: &str = "select sleep(30) as qd_conformance_slow";
/// A test user of the containers only: it may read every fixture table but `secret`.
const READER: &str = "qd_meta_reader";
/// The read-only account case's user, password and database, on the containers only.
const ACCOUNT: &str = "qd_ro_account";

pub struct MySqlTarget {
    server: Server,
    driver: MySqlDriver,
    config: ConnectionConfig,
    secret: Option<SecretString>,
    /// Open while the target lives, when the session under test goes through SSH.
    tunnel: Option<qd_tunnel::Tunnel>,
}

impl MySqlTarget {
    pub fn server(&self) -> Server {
        self.server
    }

    pub fn new(server: Server) -> Self {
        let (config, secret) = server.settings();
        Self {
            server,
            driver: MySqlDriver::new(),
            config,
            secret,
            tunnel: None,
        }
    }

    /// Over TLS with the test CA, as `localhost`: the full check on MariaDB, whose certificate
    /// names it; the CA check on MySQL, whose certificate names no host.
    pub fn with_tls(server: Server) -> Self {
        let mut target = Self::new(server);
        target.config.host = Some("localhost".to_owned());
        target.config.tls = TlsConfig {
            mode: Some(if server.is_mariadb() {
                TlsMode::VerifyFull
            } else {
                TlsMode::VerifyCa
            }),
            ca_file: Some(qd_driver::tls::testing::cert("ca.pem")),
            ..TlsConfig::default()
        };
        target
    }

    /// The server through the SSH server of `docker/compose.yml`: the driver connects to the
    /// tunnel's local port, as the engine makes it. Helper sessions of the suite still connect
    /// directly.
    pub async fn through_ssh(server: Server) -> Self {
        let mut target = Self::new(server);
        let remote = match server {
            Server::MySql => qd_tunnel::testing::mysql(),
            Server::MariaDb => qd_tunnel::testing::mariadb(),
            other => panic!("{other:?} is not behind the test SSH server"),
        };
        let dir = qd_tunnel::testing::TempDir::new("mysql-conformance");
        let tunnel = qd_tunnel::testing::tunnel(dir.path(), remote).await;
        target.config.host = Some(tunnel.local_addr().ip().to_string());
        target.config.port = Some(tunnel.local_addr().port());
        target.tunnel = Some(tunnel);
        target
    }
}

impl Target for MySqlTarget {
    fn checks(&self, server: &ServerInfo) -> Option<Checks> {
        Some(checks(server.product == "MariaDB"))
    }

    fn driver(&self) -> &dyn Driver {
        &self.driver
    }

    fn config(&self) -> ConnectionConfig {
        self.config.clone()
    }

    fn secret(&self) -> Option<SecretString> {
        self.secret.clone()
    }

    fn through_tunnel(&self) -> bool {
        self.tunnel.is_some()
    }

    fn select_rows(&self, n: u64) -> String {
        select_rows(n)
    }

    fn update_three_rows(&self) -> (Vec<String>, String) {
        (
            vec![
                "create temporary table qd_conformance (n int)".to_owned(),
                "insert into qd_conformance values (1), (2), (3)".to_owned(),
            ],
            "update qd_conformance set n = n + 1".to_owned(),
        )
    }

    fn slow_query(&self) -> String {
        SLOW_QUERY.to_owned()
    }

    fn unknown_type(&self) -> Option<String> {
        None
    }

    fn running_slow_queries(&self) -> BoxFuture<'_, Result<Option<usize>>> {
        Box::pin(async move {
            let mut session = self.server.connect().await;
            let count = int(
                session.as_mut(),
                &format!(
                    "select count(*) from information_schema.processlist \
                     where info = '{SLOW_QUERY}'"
                ),
            )
            .await;
            session.close().await?;
            Ok(Some(usize::try_from(count).unwrap_or_default()))
        })
    }

    fn read_only(&self, _server: &ServerInfo) -> Option<ReadOnly> {
        let table = "qd_conformance_ro";
        let strings = |list: &[&str]| list.iter().map(|sql| (*sql).to_owned()).collect();
        let sequences = |list: &[&[&str]]| list.iter().map(|sql| strings(sql)).collect();
        // MariaDB 10.11 has only the older name; MariaDB 11.8 takes both.
        let variable = if self.server == Server::MariaDb1011 {
            "tx_read_only"
        } else {
            "transaction_read_only"
        };
        let set_variable = [
            format!("set @@session.{variable} = 0"),
            format!("set {variable} = off"),
            format!("set {variable} = default"),
            format!("set session {variable} = 0"),
        ];
        let set_statement = format!("set statement {variable} = 0 for select 1");
        let mut turns_off: Vec<Vec<String>> = sequences(&[
            &["set session transaction read write"],
            &["set session transaction isolation level serializable, read write"],
            &["set transaction read write"],
            &["start transaction read write"],
            &["/*! set session transaction read write */"],
            &[
                "prepare qd_conformance_ro_s from 'set session transaction read write'",
                "execute qd_conformance_ro_s",
            ],
            &["call qd_conformance_ro_off()"],
        ]);
        turns_off.extend(set_variable.iter().map(|sql| vec![sql.clone()]));
        if self.server.is_mariadb() {
            turns_off.push(vec![set_statement]);
        }
        Some(ReadOnly {
            setup: vec![
                format!("drop table if exists {table}"),
                format!("create table {table} (n int)"),
                "drop procedure if exists qd_conformance_ro_off".to_owned(),
                "create procedure qd_conformance_ro_off()                  begin set session transaction read write; end"
                    .to_owned(),
            ],
            teardown: vec![
                format!("drop table if exists {table}"),
                "drop procedure if exists qd_conformance_ro_off".to_owned(),
            ],
            probe: Some(Probe {
                sql: format!("select @@session.{variable}"),
                on: Value::Int(1),
            }),
            reads: strings(&[
                "select 1",
                "select count(*) from qd_conformance_ro",
                "explain select * from qd_conformance_ro",
                "show tables",
                "set session sql_mode = 'ANSI_QUOTES'",
                "begin",
                "select 1",
                "commit",
                "start transaction read only",
                "rollback",
                "do 0",
                "set autocommit = 0",
                "select * from qd_conformance_ro",
                "commit",
                "set autocommit = 1",
            ]),
            writes: strings(&[
                "insert into qd_conformance_ro values (1)",
                "update qd_conformance_ro set n = 2",
                "delete from qd_conformance_ro",
                "replace into qd_conformance_ro values (1)",
                "insert into qd_conformance_ro select 1",
                "create table qd_conformance_ro_new (n int)",
                "create temporary table qd_conformance_ro_temp (n int)",
                "alter table qd_conformance_ro add column m int",
                "create index qd_conformance_ro_i on qd_conformance_ro (n)",
                "rename table qd_conformance_ro to qd_conformance_ro_moved",
                "truncate table qd_conformance_ro",
                "drop table qd_conformance_ro",
                "select * from qd_conformance_ro for update",
                "insert /*+ SET_VAR(transaction_read_only = 0) */ into qd_conformance_ro values (1)",
            ]),
            turns_off,
            closes_when_turned_off: true,
            turns_off_unreported: Vec::new(),
            write: "insert into qd_conformance_ro values (1)".to_owned(),
            count_written: "select count(*) from qd_conformance_ro".to_owned(),
        })
    }

    fn transactions(&self) -> Option<Transactions> {
        Some(Transactions {
            begin: "begin".to_owned(),
            commit: "commit".to_owned(),
            rollback: "rollback".to_owned(),
            savepoint: "savepoint qd_s".to_owned(),
            rollback_to_savepoint: "rollback to savepoint qd_s".to_owned(),
            after_error: TransactionStatus::Active,
        })
    }

    /// A read-only account: `SELECT` and `SHOW VIEW` on the database, no `EXECUTE`.
    fn read_only_account(&self, _server: &ServerInfo) -> Option<ReadOnlyAccount> {
        let strings = |list: &[&str]| list.iter().map(|sql| (*sql).to_owned()).collect();
        let user = format!("'{ACCOUNT}'@'%'");
        let drop = vec![
            format!("drop database if exists {ACCOUNT}"),
            format!("drop user if exists {user}"),
        ];
        let mut create = drop.clone();
        create.extend([
            format!("create database {ACCOUNT}"),
            format!("create user {user} identified by '{ACCOUNT}'"),
            format!("grant select, show view on {ACCOUNT}.* to {user}"),
        ]);
        let (admin, admin_secret) = self.server.root_settings();
        let mut account = admin.clone();
        account.user = Some(ACCOUNT.to_owned());
        account.database = Some(ACCOUNT.to_owned());
        let mut writes: Vec<String> = strings(&[
            "insert into qd_ro values (1)",
            "update qd_ro set n = 2",
            "delete from qd_ro",
            "replace into qd_ro values (1)",
            "insert into qd_ro select 1",
            "insert into qd_ro with added as (select 1 as n) select n from added",
            "create table qd_ro_new (n int)",
            "create temporary table qd_ro_temp (n int)",
            "create view qd_ro_new_view as select 1",
            "alter table qd_ro add column m int",
            "create index qd_ro_index on qd_ro (n)",
            "rename table qd_ro to qd_ro_moved",
            "truncate table qd_ro",
            "drop table qd_ro",
            "lock tables qd_ro write",
            "call qd_ro_insert()",
            "select qd_ro_invoker()",
            "create database qd_ro_other",
            "create user qd_ro_other",
        ]);
        let mut harmless = Vec::new();
        let for_update = "select * from qd_ro for update".to_owned();
        if self.server.is_mariadb() {
            harmless.push(for_update);
        } else {
            writes.push(for_update);
        }
        Some(ReadOnlyAccount {
            admin: (admin, admin_secret),
            create,
            drop,
            fixture: strings(&[
                "create table qd_ro (n int)",
                "create view qd_ro_view as select n from qd_ro",
                "create procedure qd_ro_insert() insert into qd_ro values (1)",
                "create function qd_ro_invoker() returns int deterministic sql security invoker \
                 modifies sql data begin insert into qd_ro values (1); return 1; end",
            ]),
            account: (account, Some(SecretString::from(ACCOUNT))),
            namespace: ACCOUNT.to_owned(),
            relations: strings(&["qd_ro", "qd_ro_view"]),
            reads: strings(&[
                "select count(*) from qd_ro",
                "select n from qd_ro_view",
                "explain select * from qd_ro",
                "show tables",
                "show create table qd_ro",
                "show create view qd_ro_view",
                "begin",
                "select 1",
                "commit",
            ]),
            writes,
            refused: strings(&["1142", "1044", "1370", "1227"]),
            harmless,
            widen: vec![format!(
                "grant execute on procedure {ACCOUNT}.qd_ro_insert to {user}"
            )],
            find_holes: format!("show grants for {user}"),
            finds: "EXECUTE".to_owned(),
            ignores: Vec::new(),
            still_writes: strings(&["call qd_ro_insert()"]),
            close_holes: vec![format!(
                "revoke execute on procedure {ACCOUNT}.qd_ro_insert from {user}"
            )],
            count: "select count(*) from qd_ro".to_owned(),
        })
    }

    fn origins(&self) -> Option<Origins> {
        let table = "qd_conformance_origin";
        Some(Origins {
            setup: vec![
                format!("drop table if exists {table}"),
                format!("create table {table} (id int primary key, name text)"),
            ],
            teardown: vec![format!("drop table if exists {table}")],
            namespace: self.config.database.clone().expect("a test database"),
            relation: table.to_owned(),
            query: format!("select id, name, id + 1 from {table}"),
        })
    }
}

impl Server {
    pub fn is_mariadb(self) -> bool {
        matches!(self, Self::MariaDb | Self::MariaDb1011)
    }
}

/// `root` builds the fixture: `qd` may not create databases or users.
impl MetaTarget for MySqlTarget {
    fn admin(&self) -> Option<(ConnectionConfig, Option<SecretString>)> {
        Some(self.server.root_settings())
    }

    fn check_marks(&self) -> (Option<bool>, Option<bool>) {
        ((!self.server.is_mariadb()).then_some(true), None)
    }

    fn reset_namespace(&self, ns: &str) -> Vec<String> {
        vec![
            format!("drop database if exists {ns}"),
            format!("create database {ns}"),
            format!("grant all on {ns}.* to 'qd'@'%'"),
        ]
    }

    fn fixture(&self, ns: &str) -> Vec<String> {
        let odd = format!("`{}`", ODD_NAME.replace('`', "``"));
        let mut statements = vec![
            format!(
                "create table {ns}.parent ( \
                   id integer not null, \
                   code varchar(20) collate utf8mb4_bin not null, \
                   constraint parent_pk primary key (id), \
                   constraint parent_code_key unique (code))"
            ),
            format!(
                "create table {ns}.child ( \
                   id integer not null auto_increment, \
                   parent_id integer not null, \
                   name varchar(40) not null default 'none', \
                   amount decimal(10,2), \
                   mood enum('ok', 'bad'), \
                   note text comment 'free text', \
                   constraint child_pk primary key (id), \
                   constraint child_parent_fk foreign key (parent_id) \
                     references {ns}.parent (id) on delete cascade, \
                   constraint child_amount_check check (amount >= 0), \
                   index child_name_idx (name)) \
                 comment 'rows under a parent'"
            ),
            format!("create view {ns}.child_names as select id, name from {ns}.child"),
            format!("create table {ns}.`Order` (id integer primary key, `select` integer)"),
            format!("create table {ns}.`CamelCase` (`Id` integer)"),
            format!(
                "create table {ns}.pair (a integer not null, b integer not null, note text, \
                 primary key (a, b))"
            ),
            format!(
                "create table {ns}.loose (id integer, code varchar(20) not null, \
                 constraint loose_code_key unique (code))"
            ),
            format!("create table {ns}.{odd} (x integer) comment 'it''s odd, with a \\\\ too'"),
            format!("create table {ns}.secret (x integer)"),
            format!(
                "create table {ns}.events ( \
                   id integer not null, \
                   at date not null, \
                   id_twice integer as (id * 2) stored, \
                   primary key (id, at))"
            ),
            format!(
                "create table {ns}.gauge ( \
                   id integer not null auto_increment, \
                   parent_code varchar(20) collate utf8mb4_bin, \
                   label varchar(30) collate utf8mb4_unicode_ci, \
                   price decimal(8,3), \
                   doubled decimal(9,3) as (price * 2) stored, \
                   constraint gauge_pk primary key (id), \
                   constraint gauge_parent_fk foreign key (parent_code) \
                     references {ns}.parent (code) on update cascade on delete set null, \
                   index gauge_label_desc (label desc, price)) \
                 comment 'measured values'"
            ),
            format!(
                "create trigger {ns}.gauge_touch after update on {ns}.gauge \
                 for each row set @qd_gauge = new.id"
            ),
            format!("create user if not exists '{READER}'@'%' identified by '{READER}'"),
        ];
        if !self.server.is_mariadb() {
            statements.push(format!(
                "create index child_lower_name on {ns}.child ((lower(name)), amount desc)"
            ));
        }
        for table in ["parent", "child", "child_names", "gauge"] {
            statements.push(format!("grant select on {ns}.{table} to '{READER}'@'%'"));
        }
        statements
    }

    fn child_column_types(&self, _: &str) -> Vec<String> {
        let int = if self.server.is_mariadb() {
            "int(11)"
        } else {
            "int"
        };
        [
            int,
            int,
            "varchar(40)",
            "decimal(10,2)",
            "enum('ok','bad')",
            "text",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    fn system_namespaces(&self) -> Vec<String> {
        ["mysql", "sys", "performance_schema", "information_schema"]
            .map(str::to_owned)
            .to_vec()
    }

    fn extra_relations(&self) -> Vec<Relation> {
        vec![Relation {
            name: "events".to_owned(),
            kind: RelationKind::Table,
            comment: None,
        }]
    }

    fn restricted(&self) -> Option<(ConnectionConfig, Option<SecretString>)> {
        let mut config = self.config.clone();
        config.user = Some(READER.to_owned());
        config.database = Some(self.namespace());
        if !self.server.is_mariadb() {
            // A new user's password is not cached yet, and the connection is not encrypted.
            public_key(&mut config);
        }
        Some((config, Some(SecretString::from(READER))))
    }

    fn lists_unreadable(&self) -> bool {
        false
    }

    fn gauge_auto(&self) -> AutoKind {
        AutoKind::AutoIncrement
    }

    fn label_collation(&self) -> String {
        "utf8mb4_unicode_ci".to_owned()
    }

    fn index_method(&self) -> Option<String> {
        Some("BTREE".to_owned())
    }

    fn partial_indexes(&self) -> bool {
        false
    }

    /// MariaDB lists the keys to a user with only `SELECT`, but not their rules.
    fn restricted_limits(&self) -> Vec<MetadataLimit> {
        let mut limits = vec![MetadataLimit::TriggersNeedPrivilege];
        if self.server.is_mariadb() {
            limits.push(MetadataLimit::ForeignKeyRulesHidden);
        }
        limits
    }

    fn restricted_sees_triggers(&self) -> bool {
        false
    }
}

/// Fixture relations in the order their DDL can run.
pub const RELATIONS: [&str; 7] = [
    "parent",
    "child",
    "child_names",
    "events",
    "Order",
    "CamelCase",
    ODD_NAME,
];

pub async fn ddl(
    introspector: &dyn Introspector,
    session: &mut dyn Session,
    namespace: &str,
    name: &str,
) -> String {
    introspector
        .ddl(session, namespace, name)
        .await
        .unwrap_or_else(|error| panic!("ddl of {name}: {error}"))
        .unwrap_or_else(|| panic!("{name} exists"))
}

/// `root` with `database` as the current database. `SHOW CREATE VIEW` names the database of
/// every relation outside the current one, so both sides of the round trip read from inside.
async fn root_in(server: Server, database: &str) -> Box<dyn Session> {
    let (mut config, secret) = server.root_settings();
    config.database = Some(database.to_owned());
    connect_with(&config, secret.as_ref()).await
}

async fn all_ddl(
    introspector: &dyn Introspector,
    session: &mut dyn Session,
    ns: &str,
) -> Vec<String> {
    let mut texts = Vec::new();
    for name in RELATIONS {
        texts.push(ddl(introspector, session, ns, name).await);
    }
    texts
}

/// The DDL of every fixture relation, run as `root` into an empty database, builds relations
/// whose DDL reads back the same. The database is dropped afterwards.
pub async fn ddl_round_trip(server: Server) {
    let target = MySqlTarget::new(server);
    prepare(&target).await;
    let introspector = target.driver().introspector();
    let ns = target.namespace();
    let check = format!("{ns}_ddl_check");
    let mut session = root_in(server, &ns).await;
    let before = all_ddl(introspector.as_ref(), session.as_mut(), &ns).await;
    exec(
        session.as_mut(),
        &format!("drop database if exists {check}"),
    )
    .await;
    exec(session.as_mut(), &format!("create database {check}")).await;
    session.close().await.unwrap();

    let mut session = root_in(server, &check).await;
    for text in &before {
        for statement in qd_sql::split(text, DbKind::MySql) {
            let sql = statement.text(text);
            if let Err(error) = run(session.as_mut(), sql).await {
                panic!("{error}\n{sql}");
            }
        }
    }
    let after = all_ddl(introspector.as_ref(), session.as_mut(), &check).await;
    exec(session.as_mut(), &format!("drop database {check}")).await;
    session.close().await.unwrap();
    for ((name, before), after) in RELATIONS.iter().zip(&before).zip(&after) {
        assert_eq!(before, after, "{}: DDL of {name} changed", server.name());
    }
}

/// The 18 kinds of statement MySQL 8.4 cannot prepare (1295), which read nothing and change
/// nothing.
const NOT_PREPARED_READS: [&str; 13] = [
    "use information_schema",
    "begin",
    "start transaction",
    "savepoint qd_check_s",
    "release savepoint qd_check_s",
    "rollback to qd_check_s",
    "lock tables qd_check_t write",
    "unlock tables",
    "check table qd_check_t",
    "handler qd_check_t open",
    "xa start 'qd_check'",
    "help 'select'",
    "show warnings",
];
/// The rest of the 18, which would make an object or write rows.
const NOT_PREPARED_WRITES: [&str; 5] = [
    "create procedure qd_check_p() delete from qd_check_t",
    "create function qd_check_f() returns int deterministic return 1",
    "create trigger qd_check_tr before insert on qd_check_t for each row set new.amount = 0",
    "create event qd_check_e on schedule every 1 day do delete from qd_check_t",
    "load data infile '/nope/qd_check.csv' into table qd_check_t",
];

/// `COM_STMT_PREPARE` only: the writes keep the table and the catalog as they were.
fn checks(mariadb: bool) -> Checks {
    use Expect::{Error, Fine, Missing, Unchecked};
    let strings = |list: &[&str]| list.iter().map(|sql| (*sql).to_owned()).collect();
    let not_prepared = if mariadb {
        Fine
    } else {
        Unchecked(qd_core::Unchecked::NotPreparable)
    };
    let with = |list: &[&str]| -> Vec<(String, Expect)> {
        list.iter()
            .map(|sql| ((*sql).to_owned(), not_prepared.clone()))
            .collect()
    };
    let mut cases = pairs(&[
        ("select id, amount from qd_check_t where id = 1", Fine),
        ("select 1", Fine),
        ("select * from qd_check_t limit 1", Fine),
        ("with x as (select 1 as n) select n from x", Fine),
        ("-- note\nselect 1", Fine),
        ("select 1 as `ẅ`", Fine),
        ("select ?", Fine),
        ("select id from qd_check_t where id = ?", Fine),
        (
            "select id from qd_check_t where id = :id",
            Unchecked(qd_core::Unchecked::Unsupported),
        ),
        ("selec 1", Error(Some(1))),
        ("select id, from qd_check_t", Error(Some(12))),
        ("select id from qd_check_t where", Error(Some(32))),
        ("select 'ẅ', id, from qd_check_t", Error(Some(17))),
        ("select nope from qd_check_t", Missing),
        ("select o.amout from qd_check_t o", Missing),
        ("select * from qd_check_nope", Missing),
        ("select qd_check_nope()", Missing),
        // A database the account may not read is refused, whether it exists or not (1142).
        ("select * from qd_nope_db.t", Error(None)),
    ]);
    cases.extend(with(&NOT_PREPARED_READS));
    let mut writes = pairs(&[
        ("insert into qd_check_t values (4, 40)", Fine),
        ("insert into qd_check_t values (?, ?)", Fine),
        ("replace into qd_check_t values (1, 0)", Fine),
        ("update qd_check_t set amount = 0", Fine),
        ("update qd_check_t set amount = ? where id = ?", Fine),
        ("delete from qd_check_t", Fine),
        ("truncate table qd_check_t", Fine),
        ("drop table qd_check_t", Fine),
        ("alter table qd_check_t add extra int", Fine),
        ("rename table qd_check_t to qd_check_new", Fine),
        ("create table qd_check_new (x int)", Fine),
        (
            "create table qd_check_new as select * from qd_check_t",
            Fine,
        ),
        ("create index qd_check_i on qd_check_t (amount)", Fine),
        ("create view qd_check_v as select 1 as n", Fine),
        ("set @qd_check_v = 1", Fine),
    ]);
    writes.extend(with(&NOT_PREPARED_WRITES));
    Checks {
        setup: strings(&[
            "drop table if exists qd_check_t, qd_check_new",
            "drop view if exists qd_check_v",
            "create table qd_check_t (id int primary key, amount int)",
            "insert into qd_check_t values (1, 10), (2, 20), (3, 30)",
        ]),
        teardown: strings(&["drop table if exists qd_check_t, qd_check_new"]),
        cases,
        writes,
        state: strings(&[
            "select id, amount from qd_check_t order by id",
            "select table_name, column_name from information_schema.columns \
             where table_schema = database() and table_name like 'qd_check%' order by 1, 2",
            "select index_name from information_schema.statistics \
             where table_schema = database() and table_name like 'qd_check%' order by 1",
            "select routine_name from information_schema.routines \
             where routine_schema = database() and routine_name like 'qd_check%' order by 1",
            "select trigger_name from information_schema.triggers \
             where trigger_schema = database() and trigger_name like 'qd_check%' order by 1",
            "select event_name from information_schema.events \
             where event_schema = database() and event_name like 'qd_check%' order by 1",
            "select database(), @qd_check_v",
        ]),
    }
}
