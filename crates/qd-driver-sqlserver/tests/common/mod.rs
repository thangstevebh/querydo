#![allow(dead_code)]

use std::env;

use qd_core::{
    AutoKind, ConnectionConfig, DbKind, Error, MetadataLimit, Relation, Result, Row, ServerInfo,
    TlsConfig, TlsMode, TransactionStatus, Value,
};
use qd_driver::conformance::Target;
use qd_driver::conformance::check::{Checks, Expect, pairs};
use qd_driver::conformance::insert::Inserts;
use qd_driver::conformance::meta::{MetaTarget, ODD_NAME, prepare};
use qd_driver::conformance::safety::{Origins, ReadOnlyAccount, Transactions};
use qd_driver::{BoxFuture, Driver, InsertTarget, Introspector, Outcome, Session};
use qd_driver_sqlserver::SqlServerDriver;
use secrecy::SecretString;

/// Test-only defaults of `docker/compose.yml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Server {
    SqlServer2022,
    /// Version matrix: off unless started with `--profile matrix`.
    SqlServer2019,
    SqlServer2025,
}

impl Server {
    pub fn name(self) -> &'static str {
        match self {
            Self::SqlServer2022 => "sqlserver",
            Self::SqlServer2019 => "sqlserver2019",
            Self::SqlServer2025 => "sqlserver2025",
        }
    }

    fn port(self) -> u16 {
        match self {
            Self::SqlServer2022 => 51433,
            Self::SqlServer2019 => 51419,
            Self::SqlServer2025 => 51425,
        }
    }

    /// The `qd` login the test server gives every test; it may do anything (sysadmin).
    pub fn url(self) -> String {
        let var = match self {
            Self::SqlServer2022 => "QD_TEST_SQLSERVER_URL",
            Self::SqlServer2019 => "QD_TEST_SQLSERVER_2019_URL",
            Self::SqlServer2025 => "QD_TEST_SQLSERVER_2025_URL",
        };
        env::var(var)
            .unwrap_or_else(|_| format!("sqlserver://qd:qd_test@127.0.0.1:{}/qd_test", self.port()))
    }

    pub fn settings(self) -> (ConnectionConfig, Option<SecretString>) {
        parse(&self.url())
    }

    pub async fn connect(self) -> Box<dyn Session> {
        connect_url(&self.url()).await
    }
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
    SqlServerDriver::new()
        .connect(config, secret)
        .await
        .unwrap_or_else(|error| {
            panic!(
                "cannot reach the test SQL Server at {} ({error}); start it with \
                 `docker compose -f docker/compose.yml up -d --wait`",
                config.port.unwrap_or_default()
            )
        })
}

pub async fn try_connect(
    config: &ConnectionConfig,
    secret: Option<&SecretString>,
) -> Result<Box<dyn Session>> {
    SqlServerDriver::new().connect(config, secret).await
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
    let digits = "(values (0), (1), (2), (3), (4), (5), (6), (7), (8), (9))";
    let tables: Vec<String> = (0..places).map(|i| format!("{digits} t{i}(d)")).collect();
    let sum: Vec<String> = (0..places)
        .map(|i| format!("t{i}.d * {}", 10_u64.pow(i)))
        .collect();
    format!(
        "select n from (select {} + 1 as n from {}) s where n <= {n} order by n",
        sum.join(" + "),
        tables.join(" cross join ")
    )
}

pub const SLOW_QUERY: &str = "waitfor delay '00:00:30'";
/// A test login of the container only: it may read every fixture table but `secret`.
const READER: &str = "qd_meta_reader";
/// The read-only account case's login, password and database, on the container only.
const ACCOUNT: &str = "qd_ro_account";

pub struct SqlServerTarget {
    server: Server,
    driver: SqlServerDriver,
    config: ConnectionConfig,
    secret: Option<SecretString>,
    /// Open while the target lives, when the session under test goes through SSH.
    tunnel: Option<qd_tunnel::Tunnel>,
}

impl SqlServerTarget {
    pub fn server(&self) -> Server {
        self.server
    }

    pub fn new(server: Server) -> Self {
        let (config, secret) = server.settings();
        Self {
            server,
            driver: SqlServerDriver::new(),
            config,
            secret,
            tunnel: None,
        }
    }

    /// Over TLS with the full check against the test CA, as `localhost`, which the server's
    /// certificate names.
    pub fn with_tls(server: Server) -> Self {
        let mut target = Self::new(server);
        target.config.host = Some("localhost".to_owned());
        target.config.tls = TlsConfig {
            mode: Some(TlsMode::VerifyFull),
            ca_file: Some(qd_driver::tls::testing::cert("ca.pem")),
            ..TlsConfig::default()
        };
        target
    }

    /// The server through the SSH server of `docker/compose.yml`; helper sessions of the suite
    /// still connect directly.
    pub async fn through_ssh(server: Server) -> Self {
        let mut target = Self::new(server);
        let dir = qd_tunnel::testing::TempDir::new("sqlserver-conformance");
        let tunnel = qd_tunnel::testing::tunnel(dir.path(), qd_tunnel::testing::sqlserver()).await;
        target.config.host = Some(tunnel.local_addr().ip().to_string());
        target.config.port = Some(tunnel.local_addr().port());
        target.tunnel = Some(tunnel);
        target
    }

    pub fn tunnel_config(&self) -> ConnectionConfig {
        self.config.clone()
    }
}

impl Target for SqlServerTarget {
    fn checks(&self, _server: &ServerInfo) -> Option<Checks> {
        Some(checks())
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

    fn inserts(&self) -> Option<Inserts> {
        Some(Inserts {
            setup: vec!["create table #qd_insert (n int, t nvarchar(2000))".to_owned()],
            target: InsertTarget {
                schema: None,
                table: "#qd_insert".to_owned(),
                columns: vec!["n".to_owned(), "t".to_owned()],
            },
            select: "select n, t from #qd_insert order by n".to_owned(),
        })
    }

    fn update_three_rows(&self) -> (Vec<String>, String) {
        (
            vec![
                "create table #qd_conformance (n int)".to_owned(),
                "insert into #qd_conformance values (1), (2), (3)".to_owned(),
            ],
            "update #qd_conformance set n = n + 1".to_owned(),
        )
    }

    /// `selec 1` is a call of a procedure named `selec` in T-SQL.
    fn syntax_error(&self) -> String {
        "select from".to_owned()
    }

    fn slow_query(&self) -> String {
        SLOW_QUERY.to_owned()
    }

    fn unknown_type(&self) -> Option<String> {
        Some("select cast('/1/' as hierarchyid) as node".to_owned())
    }

    fn running_slow_queries(&self) -> BoxFuture<'_, Result<Option<usize>>> {
        Box::pin(async move {
            let mut session = self.server.connect().await;
            let count = int(
                session.as_mut(),
                &format!(
                    "select count(*) from sys.dm_exec_requests r \
                     cross apply sys.dm_exec_sql_text(r.sql_handle) t \
                     where t.text = N'{}'",
                    SLOW_QUERY.replace('\'', "''")
                ),
            )
            .await;
            session.close().await?;
            Ok(Some(usize::try_from(count).unwrap_or_default()))
        })
    }

    fn read_only_by_statement(&self) -> bool {
        true
    }

    fn transactions(&self) -> Option<Transactions> {
        Some(Transactions {
            begin: "begin transaction".to_owned(),
            commit: "commit".to_owned(),
            rollback: "rollback".to_owned(),
            savepoint: "save transaction qd_s".to_owned(),
            rollback_to_savepoint: "rollback transaction qd_s".to_owned(),
            after_error: TransactionStatus::Active,
        })
    }

    fn read_only_account(&self, _server: &ServerInfo) -> Option<ReadOnlyAccount> {
        Some(read_only_account(self.server))
    }

    fn origins(&self) -> Option<Origins> {
        let table = "dbo.qd_conformance_origin";
        Some(Origins {
            setup: vec![
                format!("drop table if exists {table}"),
                format!("create table {table} (id int primary key, name nvarchar(max))"),
            ],
            teardown: vec![format!("drop table if exists {table}")],
            namespace: "dbo".to_owned(),
            relation: "qd_conformance_origin".to_owned(),
            query: format!("select id, name, id + 1 from {table}"),
        })
    }
}

/// A read-only account: a login, a user of the database in `db_datareader`, and `VIEW DEFINITION`
/// for the DDL of views.
fn read_only_account(server: Server) -> ReadOnlyAccount {
    let strings = |list: &[&str]| list.iter().map(|sql| (*sql).to_owned()).collect::<Vec<_>>();
    let (admin, admin_secret) = server.settings();
    let drop = vec![
        format!(
            "if db_id(N'{ACCOUNT}') is not null begin \
               alter database {ACCOUNT} set single_user with rollback immediate; \
               drop database {ACCOUNT}; end"
        ),
        format!("if suser_id(N'{ACCOUNT}') is not null drop login {ACCOUNT}"),
    ];
    let mut create = drop.clone();
    create.extend([
        format!("create database {ACCOUNT}"),
        format!(
            "create login {ACCOUNT} with password = N'{ACCOUNT}', check_policy = off, \
             default_database = {ACCOUNT}"
        ),
    ]);
    let mut account = admin.clone();
    account.user = Some(ACCOUNT.to_owned());
    account.database = Some(ACCOUNT.to_owned());
    ReadOnlyAccount {
        admin: (admin, admin_secret),
        create,
        drop,
        fixture: strings(&[
            "create user qd_ro_account for login qd_ro_account",
            "alter role db_datareader add member qd_ro_account",
            "grant view definition to qd_ro_account",
            "create table dbo.qd_ro (n int)",
            "create view dbo.qd_ro_view as select n from dbo.qd_ro",
            "create procedure dbo.qd_ro_insert as insert into dbo.qd_ro values (1)",
        ]),
        account: (account, Some(SecretString::from(ACCOUNT))),
        namespace: "dbo".to_owned(),
        relations: strings(&["qd_ro", "qd_ro_view"]),
        reads: strings(&[
            "select count(*) from dbo.qd_ro",
            "select n from dbo.qd_ro_view",
            "begin transaction",
            "select 1",
            "commit",
        ]),
        writes: strings(&[
            "insert into dbo.qd_ro values (1)",
            "update dbo.qd_ro set n = 2",
            "delete from dbo.qd_ro",
            "merge dbo.qd_ro as t using (select 1 as n) as s on t.n = s.n \
             when not matched then insert values (s.n);",
            "insert into dbo.qd_ro select 1",
            "insert into dbo.qd_ro output inserted.n values (1)",
            "select * into dbo.qd_ro_copy from dbo.qd_ro",
            "create table dbo.qd_ro_new (n int)",
            "create view dbo.qd_ro_new_view as select 1 as n",
            "alter table dbo.qd_ro add m int",
            "create index qd_ro_index on dbo.qd_ro (n)",
            "truncate table dbo.qd_ro",
            "drop table dbo.qd_ro",
            "exec dbo.qd_ro_insert",
            "exec sp_rename N'dbo.qd_ro', N'qd_ro_moved'",
            "create schema qd_ro_other",
            "create database qd_ro_other",
            "create login qd_ro_other with password = N'qd_ro_other_1'",
            "update statistics dbo.qd_ro",
        ]),
        refused: strings(&["229", "262", "297", "1088", "3701", "15247"]),
        harmless: strings(&[
            "create table #qd_ro_temp (n int)",
            "insert into #qd_ro_temp values (1)",
            "select * into #qd_ro_copy from dbo.qd_ro",
        ]),
        widen: vec![format!("grant execute to {ACCOUNT}")],
        find_holes: format!(
            "select permission_name, state_desc from sys.database_permissions \
             where grantee_principal_id = user_id(N'{ACCOUNT}')"
        ),
        finds: "EXECUTE".to_owned(),
        ignores: Vec::new(),
        still_writes: strings(&["exec dbo.qd_ro_insert"]),
        close_holes: vec![format!("revoke execute to {ACCOUNT}")],
        count: "select count(*) from dbo.qd_ro".to_owned(),
    }
}

impl MetaTarget for SqlServerTarget {
    fn reset_namespace(&self, ns: &str) -> Vec<String> {
        vec![
            drop_schema(ns),
            format!("create schema {ns}"),
            format!(
                "if suser_id(N'{READER}') is null \
                   create login {READER} with password = N'{READER}', check_policy = off, \
                   default_database = qd_test"
            ),
            format!("if user_id(N'{READER}') is null create user {READER} for login {READER}"),
        ]
    }

    fn fixture(&self, ns: &str) -> Vec<String> {
        let odd = format!("[{}]", ODD_NAME.replace(']', "]]"));
        let describe = |text: &str, table: &str, column: Option<&str>| {
            let column = column
                .map(|column| format!(", N'COLUMN', N'{column}'"))
                .unwrap_or_default();
            format!(
                "exec sys.sp_addextendedproperty N'MS_Description', N'{text}', \
                 N'SCHEMA', N'{ns}', N'TABLE', N'{table}'{column}"
            )
        };
        let mut statements = vec![
            format!(
                "create table {ns}.parent ( \
                   id int not null, \
                   code varchar(20) not null, \
                   constraint parent_pk primary key (id), \
                   constraint parent_code_key unique (code))"
            ),
            format!(
                "create table {ns}.child ( \
                   id int identity not null, \
                   parent_id int not null, \
                   name varchar(40) not null constraint child_name_default default 'none', \
                   amount decimal(10,2), \
                   mood varchar(3) constraint child_mood_check check (mood in ('ok', 'bad')), \
                   note nvarchar(max), \
                   constraint child_pk primary key (id), \
                   constraint child_parent_fk foreign key (parent_id) \
                     references {ns}.parent (id) on delete cascade, \
                   constraint child_amount_check check (amount >= 0))"
            ),
            format!("create index child_name_idx on {ns}.child (name)"),
            describe("rows under a parent", "child", None),
            describe("free text", "child", Some("note")),
            format!("create view {ns}.child_names as select id, name from {ns}.child"),
            format!("create table {ns}.[Order] (id int primary key, [select] int)"),
            format!("create table {ns}.[CamelCase] ([Id] int)"),
            format!(
                "create table {ns}.pair (a int not null, b int not null, note nvarchar(max), \
                 primary key (a, b))"
            ),
            format!(
                "create table {ns}.loose (id int, code varchar(20) not null, \
                 constraint loose_code_key unique (code))"
            ),
            format!("create table {ns}.{odd} (x int)"),
            describe(
                &ODD_NAME.replace('\'', "''"),
                &ODD_NAME.replace('\'', "''"),
                None,
            ),
            format!("create table {ns}.secret (x int)"),
            format!(
                "create table {ns}.events ( \
                   id int not null, \
                   at date not null, \
                   id_twice as (id * 2) persisted, \
                   id_thrice as (id * 3) persisted not null, \
                   label as (cast(id as varchar(10))), \
                   kind varchar(10) not null default 'x' check (kind <> ''), \
                   parent_id int null references {ns}.parent (id), \
                   constraint events_pk primary key nonclustered (id, at desc))"
            ),
            format!("create clustered index events_at on {ns}.events (at)"),
            format!(
                "create unique index events_recent on {ns}.events (id) where at > '2000-01-01'"
            ),
            format!("create index events_label on {ns}.events (id) include (at)"),
            format!(
                "create table {ns}.gauge ( \
                   id int identity not null, \
                   parent_code varchar(20), \
                   label varchar(30) collate Latin1_General_BIN2, \
                   price decimal(8,3), \
                   doubled as (price * 2) persisted, \
                   constraint gauge_pk primary key (id), \
                   constraint gauge_parent_fk foreign key (parent_code) \
                     references {ns}.parent (code) on update cascade on delete set null)"
            ),
            format!(
                "create index gauge_label_desc on {ns}.gauge (label desc, price) \
                 where price is not null"
            ),
            format!("create index gauge_code_include on {ns}.gauge (parent_code) include (price)"),
            format!(
                "create trigger {ns}.gauge_touch on {ns}.gauge after update as \
                 begin set nocount on; end"
            ),
            describe("measured values", "gauge", None),
            // An empty table has no pages, so no size.
            format!("insert into {ns}.gauge (label, price) values ('a', 1.5)"),
        ];
        for table in ["parent", "child", "child_names", "gauge"] {
            statements.push(format!("grant select on {ns}.{table} to {READER}"));
        }
        statements
    }

    fn child_column_types(&self, _: &str) -> Vec<String> {
        [
            "int",
            "int",
            "varchar(40)",
            "decimal(10,2)",
            "varchar(3)",
            "nvarchar(max)",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    fn system_namespaces(&self) -> Vec<String> {
        [
            "sys",
            "INFORMATION_SCHEMA",
            "guest",
            "db_owner",
            "db_datareader",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    fn extra_relations(&self) -> Vec<Relation> {
        vec![Relation {
            name: "events".to_owned(),
            kind: qd_core::RelationKind::Table,
            comment: None,
        }]
    }

    fn restricted(&self) -> Option<(ConnectionConfig, Option<SecretString>)> {
        let mut config = self.config.clone();
        config.user = Some(READER.to_owned());
        Some((config, Some(SecretString::from(READER))))
    }

    /// The catalog views show a user only the objects it holds some permission on.
    fn lists_unreadable(&self) -> bool {
        false
    }

    fn gauge_auto(&self) -> AutoKind {
        AutoKind::Identity { always: false }
    }

    fn label_collation(&self) -> String {
        "Latin1_General_BIN2".to_owned()
    }

    fn index_method(&self) -> Option<String> {
        Some("NONCLUSTERED".to_owned())
    }

    fn included_columns(&self) -> bool {
        true
    }

    fn key_checks(&self) -> (Option<bool>, Option<bool>) {
        (Some(true), Some(true))
    }

    fn check_marks(&self) -> (Option<bool>, Option<bool>) {
        (Some(true), Some(true))
    }

    fn row_level_triggers(&self) -> bool {
        false
    }

    /// Definitions need `VIEW DEFINITION`, which `SELECT` does not give.
    fn restricted_limits(&self) -> Vec<MetadataLimit> {
        vec![MetadataLimit::DefinitionsHidden]
    }
}

/// Drops the schema with everything in it: SQL Server drops a schema only once it is empty.
pub fn drop_schema(ns: &str) -> String {
    format!(
        "declare @sql nvarchar(max) = N''; \
         select @sql += N'alter table ' + quotename(s.name) + N'.' + quotename(t.name) \
           + N' drop constraint ' + quotename(f.name) + N';' \
         from sys.foreign_keys f \
         join sys.tables t on t.object_id = f.parent_object_id \
         join sys.schemas s on s.schema_id = t.schema_id where s.name = N'{ns}'; \
         select @sql += N'drop view ' + quotename(s.name) + N'.' + quotename(v.name) + N';' \
         from sys.views v join sys.schemas s on s.schema_id = v.schema_id \
         where s.name = N'{ns}'; \
         select @sql += N'drop table ' + quotename(s.name) + N'.' + quotename(t.name) + N';' \
         from sys.tables t join sys.schemas s on s.schema_id = t.schema_id \
         where s.name = N'{ns}'; \
         select @sql += N'drop procedure ' + quotename(s.name) + N'.' + quotename(p.name) \
           + N';' \
         from sys.procedures p join sys.schemas s on s.schema_id = p.schema_id \
         where s.name = N'{ns}'; \
         exec sys.sp_executesql @sql; \
         if schema_id(N'{ns}') is not null drop schema {ns}"
    )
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

pub fn kind() -> DbKind {
    DbKind::SqlServer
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

async fn session_in(server: Server, database: &str) -> Box<dyn Session> {
    let (mut config, secret) = server.settings();
    config.database = Some(database.to_owned());
    connect_with(&config, secret.as_ref()).await
}

/// The DDL of each relation, run in a fresh database under the same schema, builds relations
/// whose DDL reads the same.
pub async fn ddl_round_trip(server: Server) {
    let target = SqlServerTarget::new(server);
    prepare(&target).await;
    let introspector = target.driver().introspector();
    let ns = target.namespace();
    let check = "qd_meta_ddl_check";
    let mut session = server.connect().await;
    let before = all_ddl(introspector.as_ref(), session.as_mut(), &ns).await;
    exec(
        session.as_mut(),
        &format!(
            "if db_id(N'{check}') is not null begin \
               alter database {check} set single_user with rollback immediate; \
               drop database {check}; end"
        ),
    )
    .await;
    exec(session.as_mut(), &format!("create database {check}")).await;

    let mut inside = session_in(server, check).await;
    exec(inside.as_mut(), &format!("create schema {ns}")).await;
    for text in &before {
        for statement in qd_sql::split(text, DbKind::SqlServer) {
            let sql = statement.text(text);
            if let Err(error) = run(inside.as_mut(), sql).await {
                panic!("{error}\n{sql}");
            }
        }
    }
    let after = all_ddl(introspector.as_ref(), inside.as_mut(), &ns).await;
    inside.close().await.unwrap();
    exec(
        session.as_mut(),
        &format!("alter database {check} set single_user with rollback immediate"),
    )
    .await;
    exec(session.as_mut(), &format!("drop database {check}")).await;
    session.close().await.unwrap();
    for ((name, before), after) in RELATIONS.iter().zip(&before).zip(&after) {
        assert_eq!(before, after, "{}: DDL of {name} changed", server.name());
    }
}

/// Whether the server refuses `word` as an unquoted column alias.
pub async fn refused(session: &mut dyn Session, word: &str) -> bool {
    match run(session, &format!("select 1 as {word}")).await {
        Ok(_) => false,
        // Severity 15: the server could not parse the statement.
        Err(Error::Database(db))
            if db
                .detail
                .as_deref()
                .is_some_and(|d| d.starts_with("Level 15,")) =>
        {
            true
        }
        Err(error) => panic!("{word}: {error}"),
    }
}

/// Reserved in Microsoft's list, which `qd-sql` keeps, yet taken as names by the server's
/// parser; quoting them costs nothing.
pub const DOCUMENTED_ONLY: [&str; 6] = [
    "DISK",
    "DUMP",
    "LOAD",
    "PRECISION",
    "SECURITYAUDIT",
    "WITHIN",
];

/// The server refuses every reserved word of `qd-sql` as a name, but those of
/// [`DOCUMENTED_ONLY`].
pub async fn reserved_words_are_refused(server: Server) {
    let mut session = server.connect().await;
    let mut accepted = Vec::new();
    for word in qd_sql::reserved(DbKind::SqlServer) {
        if !refused(session.as_mut(), word).await {
            accepted.push(*word);
        }
    }
    assert_eq!(
        accepted,
        DOCUMENTED_ONLY,
        "{}: the server takes these unquoted; check KEYWORDS in crates/qd-sql/src/keywords/sqlserver.rs",
        server.name()
    );
    session.close().await.unwrap();
}

/// `sys.dm_exec_describe_first_result_set`: the server compiles the batch and runs nothing, so the
/// writes keep the table and the catalog as they were. A statement that must start a batch is not
/// checked.
fn checks() -> Checks {
    use Expect::{Error, Fine, Missing};
    let strings = |list: &[&str]| list.iter().map(|sql| (*sql).to_owned()).collect();
    let not_checked = Expect::Unchecked(qd_core::Unchecked::NotPreparable);
    Checks {
        setup: strings(&[
            "drop table if exists qd_check_t",
            "drop table if exists qd_check_new",
            "drop view if exists qd_check_v",
            "create table qd_check_t (id int primary key, amount int)",
            "insert into qd_check_t values (1, 10), (2, 20), (3, 30)",
            "create or alter procedure qd_check_tmp_p as begin \
             create table #x (a int); select a from #x; end",
            "create or alter procedure qd_check_del_p as delete from qd_check_t",
        ]),
        teardown: strings(&[
            "drop table if exists qd_check_t",
            "drop procedure if exists qd_check_tmp_p",
            "drop procedure if exists qd_check_del_p",
        ]),
        cases: pairs(&[
            ("select id, amount from qd_check_t where id = 1", Fine),
            ("select top 1 * from qd_check_t", Fine),
            ("with x as (select 1 as n) select n from x", Fine),
            ("select 1;", Fine),
            ("-- note\nselect 1", Fine),
            ("select N'ẅ' as v", Fine),
            ("select 1 select 2", Fine),
            ("select id from qd_check_t where id = @p", Fine),
            ("select @x", Fine),
            ("select * from @tv", Fine),
            ("declare @x int = 1; select @x as v", Fine),
            ("if 1 = 1 select 1 as a else select 'x' as b", Fine),
            ("exec qd_check_tmp_p", Fine),
            ("exec sp_who", Fine),
            ("exec ('select 1')", Fine),
            ("select amount from qd_check_t where id = 'x'", Fine),
            ("select id, from qd_check_t", Error(Some(12))),
            ("select id from qd_check_t where", Error(Some(27))),
            ("select N'ẅ', id, from qd_check_t", Error(Some(18))),
            ("select 1 from qd_check_t where from", Error(None)),
            ("select nope from qd_check_t", Missing),
            ("select o.amout from qd_check_t o", Missing),
            ("select * from qd_check_nope", Missing),
            ("select dbo.qd_check_nope()", Missing),
            ("exec qd_check_nope", Missing),
            // A batch that starts with a name calls the procedure of that name.
            ("selec 1", Missing),
            ("select * from #qd_nope", Missing),
        ]),
        writes: pairs(&[
            ("insert into qd_check_t values (4, 40)", Fine),
            ("insert into qd_check_t values (@a, @b)", Fine),
            (
                "insert into qd_check_t output inserted.id values (5, 50)",
                Fine,
            ),
            ("update qd_check_t set amount = 0", Fine),
            ("delete from qd_check_t", Fine),
            ("truncate table qd_check_t", Fine),
            ("drop table qd_check_t", Fine),
            ("alter table qd_check_t add extra int", Fine),
            ("create table qd_check_new (x int)", Fine),
            ("select * into qd_check_new from qd_check_t", Fine),
            ("create index qd_check_i on qd_check_t (amount)", Fine),
            (
                "create view qd_check_v as select 1 as n",
                not_checked.clone(),
            ),
            (
                "create or alter procedure qd_check_del_p as select 1",
                not_checked.clone(),
            ),
            ("create schema qd_check_s", not_checked),
            (
                "merge qd_check_t as t using (select 1 as id) as s on t.id = s.id \
                 when matched then delete;",
                Fine,
            ),
            ("exec ('delete from qd_check_t')", Fine),
            ("exec qd_check_del_p", Fine),
        ]),
        state: strings(&[
            "select id, amount from qd_check_t order by id",
            "select table_name, column_name from information_schema.columns \
             where table_name like 'qd[_]check%' order by 1, 2",
            "select name, type from sys.objects where name like 'qd[_]check%' order by 1",
            "select name from sys.indexes \
             where object_id = object_id('qd_check_t') and name like 'qd%' order by 1",
        ]),
    }
}
