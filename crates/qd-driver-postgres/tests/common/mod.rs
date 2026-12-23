#![allow(dead_code)]

use std::env;

use qd_core::{
    AutoKind, ConnectionConfig, DbKind, Error, Relation, RelationKind, Result, Row, ServerInfo,
    TransactionStatus, Value,
};
use qd_driver::conformance::Target;
use qd_driver::conformance::check::{Checks, Expect, pairs};
use qd_driver::conformance::meta::{MetaTarget, NAMESPACE, ODD_NAME, prepare};
use qd_driver::conformance::safety::{Origins, Probe, ReadOnly, ReadOnlyAccount, Transactions};
use qd_driver::{BoxFuture, Driver, Introspector, Outcome, Session};
use qd_driver_postgres::PostgresDriver;
use secrecy::SecretString;

/// Test-only defaults of `docker/compose.yml`.
const DEFAULT_URL: &str = "postgres://qd:qd_test@127.0.0.1:55432/qd_test";
const SLOW_QUERY: &str = "select pg_sleep(30) /* qd-driver-postgres conformance */";
/// A test role of the containers only: it may read every fixture table but `secret`.
const READER: &str = "qd_meta_reader";
/// The read-only account case's role, password and database, on the containers only.
const ACCOUNT: &str = "qd_ro_account";

pub fn settings() -> (ConnectionConfig, Option<SecretString>) {
    let url = env::var("QD_TEST_POSTGRES_URL").unwrap_or_else(|_| DEFAULT_URL.to_owned());
    ConnectionConfig::from_url(&url).expect("QD_TEST_POSTGRES_URL is not a valid URL")
}

/// A version of the matrix: `QD_TEST_POSTGRES_<version>_URL`, or its port in `docker/compose.yml`.
pub fn matrix_url(version: u32) -> String {
    env::var(format!("QD_TEST_POSTGRES_{version}_URL"))
        .unwrap_or_else(|_| format!("postgres://qd:qd_test@127.0.0.1:554{version}/qd_test"))
}

pub async fn connect() -> Box<dyn Session> {
    let (config, secret) = settings();
    PostgresDriver::new()
        .connect(&config, secret.as_ref())
        .await
        .unwrap_or_else(|error| {
            panic!(
                "cannot reach the test PostgreSQL ({error}); start it with \
                 `docker compose -f docker/compose.yml up -d --wait`"
            )
        })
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

pub async fn int(session: &mut dyn Session, sql: &str) -> i64 {
    match run(session, sql).await.expect(sql).1.as_slice() {
        [row] => match row.as_slice() {
            [Value::Int(n)] => *n,
            other => panic!("{sql}: expected one Int, got {other:?}"),
        },
        rows => panic!("{sql}: expected one row, got {}", rows.len()),
    }
}

/// Names beyond the keywords for the quoting tests.
pub const ODD_NAMES: [&str; 17] = [
    "orders",
    "Orders",
    "ORDER",
    "_x1",
    "1x",
    "a$b",
    "$x",
    "é",
    "říz_káva",
    "名前",
    "with space",
    "say \"hi\"",
    "it's",
    "a.b",
    "x-y",
    r"a\b",
    "",
];

/// Names the server's `quote_ident` and `qd_sql::quote_identifier` write differently, as
/// `(name, server, ours)`: every keyword of the server, then `names`.
pub async fn quoting_differences(
    session: &mut dyn Session,
    names: &[&str],
) -> Vec<(String, String, String)> {
    let literals: Vec<String> = names
        .iter()
        .map(|name| qd_sql::quote_literal(name, DbKind::Postgres))
        .collect();
    let sql = format!(
        "select word, quote_ident(word) from pg_get_keywords() \
         union all select name, quote_ident(name) from unnest(array[{}]::text[]) as name",
        literals.join(", ")
    );
    let (_, rows) = run(session, &sql).await.unwrap();
    assert_eq!(
        rows.len(),
        int(session, "select count(*) from pg_get_keywords()").await as usize + names.len()
    );
    rows.into_iter()
        .filter_map(|row| match &row[..] {
            [Value::Text(name), Value::Text(server)] => {
                let ours = qd_sql::quote_identifier(name, DbKind::Postgres);
                (ours != server.as_str()).then(|| (name.clone(), server.clone(), ours.into_owned()))
            }
            other => panic!("expected two Text, got {other:?}"),
        })
        .collect()
}

pub fn database_code(error: &Error) -> Option<&str> {
    match error {
        Error::Database(db) => db.code.as_deref(),
        _ => None,
    }
}

pub struct PostgresTarget {
    driver: PostgresDriver,
    config: ConnectionConfig,
    secret: Option<SecretString>,
    /// Open while the target lives, when the session under test goes through SSH.
    tunnel: Option<qd_tunnel::Tunnel>,
}

impl PostgresTarget {
    pub fn from_env() -> Self {
        let (config, secret) = settings();
        Self {
            driver: PostgresDriver::new(),
            config,
            secret,
            tunnel: None,
        }
    }

    /// The test PostgreSQL through the SSH server of `docker/compose.yml`: the driver connects to
    /// the tunnel's local port, as the engine makes it.
    pub async fn through_ssh() -> Self {
        let mut target = Self::from_env();
        let dir = qd_tunnel::testing::TempDir::new("postgres-conformance");
        let tunnel = qd_tunnel::testing::tunnel(dir.path(), qd_tunnel::testing::postgres()).await;
        target.config.host = Some(tunnel.local_addr().ip().to_string());
        target.config.port = Some(tunnel.local_addr().port());
        target.tunnel = Some(tunnel);
        target
    }

    /// The test PostgreSQL over TLS with the full check against the test CA, by the name its
    /// certificate carries.
    pub fn with_tls() -> Self {
        let mut target = Self::from_env();
        target.config.host = Some("localhost".into());
        target.config.tls = qd_core::TlsConfig {
            mode: Some(qd_core::TlsMode::VerifyFull),
            ca_file: Some(qd_driver::tls::testing::cert("ca.pem")),
            ..qd_core::TlsConfig::default()
        };
        target
    }

    pub fn at(url: &str) -> Self {
        let (config, secret) = ConnectionConfig::from_url(url).expect("not a valid test URL");
        Self {
            driver: PostgresDriver::new(),
            config,
            secret,
            tunnel: None,
        }
    }
}

impl Target for PostgresTarget {
    fn checks(&self, server: &ServerInfo) -> Option<Checks> {
        Some(checks(server))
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
        format!("select n from generate_series(1, {n}) n")
    }

    fn update_three_rows(&self) -> (Vec<String>, String) {
        (
            vec![
                "create temp table qd_conformance (n int)".to_owned(),
                "insert into qd_conformance values (1), (2), (3)".to_owned(),
            ],
            "update qd_conformance set n = n + 1".to_owned(),
        )
    }

    fn slow_query(&self) -> String {
        SLOW_QUERY.to_owned()
    }

    fn unknown_type(&self) -> Option<String> {
        Some("select point(1, 2)".to_owned())
    }

    fn running_slow_queries(&self) -> BoxFuture<'_, Result<Option<usize>>> {
        Box::pin(async move {
            let mut session = self
                .driver
                .connect(&self.config, self.secret.as_ref())
                .await?;
            let sql = format!(
                "select count(*) from pg_stat_activity \
                 where state = 'active' and pid <> pg_backend_pid() and query = '{}'",
                SLOW_QUERY.replace('\'', "''")
            );
            let count = int(session.as_mut(), &sql).await;
            session.close().await?;
            Ok(Some(count as usize))
        })
    }

    fn read_only(&self, server: &ServerInfo) -> Option<ReadOnly> {
        let table = "qd_conformance_ro";
        let strings = |list: &[&str]| list.iter().map(|sql| (*sql).to_owned()).collect();
        let sequences = |list: &[&[&str]]| list.iter().map(|sql| strings(sql)).collect();
        Some(ReadOnly {
            setup: vec![
                format!("drop table if exists {table}"),
                format!("drop sequence if exists {table}_seq"),
                format!("create table {table} (n int)"),
                format!("create sequence {table}_seq"),
            ],
            teardown: vec![
                format!("drop table if exists {table}"),
                format!("drop sequence if exists {table}_seq"),
            ],
            probe: Some(Probe {
                sql: "show default_transaction_read_only".to_owned(),
                on: Value::Text("on".to_owned()),
            }),
            reads: strings(&[
                "select 1",
                "select count(*) from qd_conformance_ro",
                "explain select * from qd_conformance_ro",
                "show search_path",
                "set statement_timeout = 60000",
                "begin",
                "select 1",
                "commit",
                "begin read only",
                "rollback",
                "declare qd_c cursor with hold for select 1",
                "fetch qd_c",
                "close qd_c",
            ]),
            writes: strings(&[
                "insert into qd_conformance_ro values (1)",
                "update qd_conformance_ro set n = 2",
                "delete from qd_conformance_ro",
                "with gone as (delete from qd_conformance_ro returning *) select * from gone",
                "truncate qd_conformance_ro",
                "create table qd_conformance_ro_new (n int)",
                "create temp table qd_conformance_ro_temp (n int)",
                "select nextval('qd_conformance_ro_seq')",
                "select * from qd_conformance_ro for update",
                "explain analyze insert into qd_conformance_ro values (1)",
                "do $$ begin insert into qd_conformance_ro values (1); end $$",
            ]),
            turns_off: sequences(&[
                &["set default_transaction_read_only = off"],
                &["set default_transaction_read_only to default"],
                &["set session default_transaction_read_only = 0"],
                &["reset default_transaction_read_only"],
                &["reset all"],
                &["discard all"],
                &["set session characteristics as transaction read write"],
                &["select set_config('default_transaction_read_only', 'off', false)"],
                &["do $$ begin \
                     perform set_config('default_transaction_read_only', 'off', false); end $$"],
                &["begin", "set local default_transaction_read_only = off"],
            ]),
            closes_when_turned_off: major(server) >= 14,
            turns_off_unreported: sequences(&[
                &["begin read write"],
                &["start transaction read write"],
                &["begin", "set transaction read write"],
            ]),
            write: "insert into qd_conformance_ro values (1)".to_owned(),
            count_written: "select count(*)::int8 from qd_conformance_ro".to_owned(),
        })
    }

    fn transactions(&self) -> Option<Transactions> {
        Some(Transactions {
            begin: "begin".to_owned(),
            commit: "commit".to_owned(),
            rollback: "rollback".to_owned(),
            savepoint: "savepoint qd_s".to_owned(),
            rollback_to_savepoint: "rollback to savepoint qd_s".to_owned(),
            after_error: TransactionStatus::Failed,
        })
    }

    /// A read-only account: `pg_read_all_data` from 14, grants per schema with default privileges
    /// on 13, and no `CREATE` on `public` for `PUBLIC` up to 14.
    fn read_only_account(&self, server: &ServerInfo) -> Option<ReadOnlyAccount> {
        let major = major(server);
        let strings = |list: &[&str]| list.iter().map(|sql| (*sql).to_owned()).collect();
        let drop = vec![
            format!("drop database if exists {ACCOUNT} with (force)"),
            format!("drop role if exists {ACCOUNT}"),
        ];
        let mut create = drop.clone();
        create.extend([
            format!("create role {ACCOUNT} login password '{ACCOUNT}'"),
            format!("create database {ACCOUNT}"),
            format!("grant connect on database {ACCOUNT} to {ACCOUNT}"),
        ]);
        if major >= 14 {
            create.push(format!("grant pg_read_all_data to {ACCOUNT}"));
        }
        let mut fixture = Vec::new();
        if major <= 14 {
            fixture.push("revoke create on schema public from public".to_owned());
        }
        fixture.extend(strings(&[
            "create table public.qd_ro (n int)",
            "create sequence public.qd_ro_seq",
        ]));
        if major < 14 {
            fixture.extend([
                format!("grant usage on schema public to {ACCOUNT}"),
                format!("grant select on all tables in schema public to {ACCOUNT}"),
                format!("grant select on all sequences in schema public to {ACCOUNT}"),
                format!("alter default privileges in schema public grant select on tables to {ACCOUNT}"),
                format!(
                    "alter default privileges in schema public grant select on sequences to {ACCOUNT}"
                ),
            ]);
        }
        fixture.extend(strings(&[
            "create view public.qd_ro_view as select n from public.qd_ro",
            "create materialized view public.qd_ro_mv as select n from public.qd_ro",
            "create function public.qd_ro_invoker() returns void language sql security invoker \
             as 'insert into public.qd_ro values (1)'",
            "create function public.qd_ro_definer() returns void language sql security definer \
             as 'insert into public.qd_ro values (1)'",
        ]));
        let mut account = self.config.clone();
        account.user = Some(ACCOUNT.to_owned());
        account.database = Some(ACCOUNT.to_owned());
        Some(ReadOnlyAccount {
            admin: (self.config.clone(), self.secret.clone()),
            create,
            drop,
            fixture,
            account: (account, Some(SecretString::from(ACCOUNT))),
            namespace: "public".to_owned(),
            relations: strings(&["qd_ro", "qd_ro_view"]),
            reads: strings(&[
                "select count(*) from public.qd_ro",
                "select n from public.qd_ro_view",
                "select n from public.qd_ro_mv",
                "select last_value from public.qd_ro_seq",
                "explain select * from public.qd_ro",
                "begin",
                "select 1",
                "commit",
            ]),
            writes: strings(&[
                "insert into public.qd_ro values (1)",
                "update public.qd_ro set n = 2",
                "delete from public.qd_ro",
                "with added as (insert into public.qd_ro values (1) returning n) select n from added",
                "with gone as (delete from public.qd_ro returning n) select n from gone",
                "truncate public.qd_ro",
                "create table public.qd_ro_new (n int)",
                "create schema qd_ro_schema",
                "alter table public.qd_ro add column m int",
                "create index qd_ro_index on public.qd_ro (n)",
                "drop table public.qd_ro",
                "comment on table public.qd_ro is 'changed'",
                "refresh materialized view public.qd_ro_mv",
                "select nextval('public.qd_ro_seq')",
                "select setval('public.qd_ro_seq', 5)",
                "select * from public.qd_ro for update",
                "copy public.qd_ro from '/dev/null'",
                "select public.qd_ro_invoker()",
                "do $$ begin insert into public.qd_ro values (1); end $$",
                "explain analyze insert into public.qd_ro values (1)",
                "create role qd_ro_other",
            ]),
            refused: strings(&["42501"]),
            harmless: strings(&[
                "create temp table qd_ro_temp (n int)",
                "insert into qd_ro_temp values (1)",
            ]),
            widen: Vec::new(),
            find_holes: format!(
                "select p.oid::regprocedure::text from pg_catalog.pg_proc p \
                 join pg_catalog.pg_namespace n on n.oid = p.pronamespace \
                 where p.prosecdef \
                   and n.nspname not in ('pg_catalog', 'information_schema') \
                   and has_function_privilege('{ACCOUNT}', p.oid, 'execute')"
            ),
            finds: "qd_ro_definer()".to_owned(),
            ignores: strings(&["qd_ro_invoker()"]),
            still_writes: strings(&["select public.qd_ro_definer()"]),
            close_holes: strings(&[
                "revoke execute on function public.qd_ro_definer() from public",
            ]),
            count: "select count(*)::int8 from public.qd_ro".to_owned(),
        })
    }

    fn origins(&self) -> Option<Origins> {
        let table = "qd_conformance_origin";
        Some(Origins {
            setup: vec![
                format!("drop table if exists public.{table}"),
                format!("create table public.{table} (id int primary key, name text)"),
            ],
            teardown: vec![format!("drop table if exists public.{table}")],
            namespace: "public".to_owned(),
            relation: table.to_owned(),
            query: format!("select id, name, id + 1 as next from public.{table}"),
        })
    }
}

/// `13` of `13.22`, `18` of `18.7 (Debian 18.7-1.pgdg13+5)`.
pub fn major(server: &ServerInfo) -> u32 {
    let digits: String = server
        .version
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().expect("a PostgreSQL version")
}

impl MetaTarget for PostgresTarget {
    fn reset_namespace(&self, namespace: &str) -> Vec<String> {
        vec![
            format!("drop schema if exists {namespace} cascade"),
            format!("create schema {namespace}"),
        ]
    }

    fn fixture(&self, ns: &str) -> Vec<String> {
        let odd = format!("\"{}\"", ODD_NAME.replace('"', "\"\""));
        vec![
            format!(
                "do $$ begin \
                   if not exists (select from pg_catalog.pg_roles where rolname = '{READER}') then \
                     create role {READER} login password '{READER}'; \
                   end if; \
                 end $$"
            ),
            format!("create type {ns}.mood as enum ('ok', 'bad')"),
            format!(
                "create table {ns}.parent ( \
                   id integer constraint parent_pk primary key, \
                   code varchar(20) collate \"C\" not null constraint parent_code_key unique)"
            ),
            format!(
                "create table {ns}.child ( \
                   id integer generated always as identity constraint child_pk primary key, \
                   parent_id integer not null \
                     constraint child_parent_fk references {ns}.parent (id) on delete cascade, \
                   name varchar(40) not null default 'none', \
                   amount numeric(10,2) constraint child_amount_check check (amount >= 0), \
                   mood {ns}.mood, \
                   note text)"
            ),
            format!("create index child_name_idx on {ns}.child (name)"),
            format!(
                "create index child_lower_name on {ns}.child (lower(name), amount desc) \
                 where note is not null"
            ),
            format!("comment on table {ns}.child is 'rows under a parent'"),
            format!("comment on column {ns}.child.note is 'free text'"),
            format!("create view {ns}.child_names as select id, name from {ns}.child"),
            format!("create table {ns}.\"Order\" (id integer primary key, \"select\" integer)"),
            format!("create table {ns}.\"CamelCase\" (\"Id\" integer)"),
            format!(
                "create table {ns}.pair (a integer not null, b integer not null, note text, \
                 primary key (a, b))"
            ),
            format!(
                "create table {ns}.loose (id integer, \
                 code varchar(20) not null constraint loose_code_key unique)"
            ),
            format!("create table {ns}.{odd} (x integer)"),
            format!("comment on table {ns}.{odd} is 'it''s odd, with a \\ too'"),
            format!("create table {ns}.secret (x integer)"),
            format!(
                "create table {ns}.gauge ( \
                   id integer generated always as identity constraint gauge_pk primary key, \
                   parent_code varchar(20) collate \"C\" constraint gauge_parent_fk \
                     references {ns}.parent (code) on update cascade on delete set null \
                     deferrable initially deferred, \
                   label varchar(30) collate \"C\", \
                   price numeric(8,3), \
                   doubled numeric(9,3) generated always as (price * 2) stored)"
            ),
            format!(
                "create index gauge_label_desc on {ns}.gauge (label desc, price) \
                 where price is not null"
            ),
            format!("create index gauge_code_include on {ns}.gauge (parent_code) include (price)"),
            format!(
                "create function {ns}.gauge_touch_fn() returns trigger language plpgsql \
                 as $$ begin return new; end $$"
            ),
            format!(
                "create trigger gauge_touch after update on {ns}.gauge \
                 for each row execute function {ns}.gauge_touch_fn()"
            ),
            format!("comment on table {ns}.gauge is 'measured values'"),
            format!("grant usage on schema {ns} to {READER}"),
            format!(
                "grant select on {ns}.parent, {ns}.child, {ns}.child_names, {ns}.gauge \
                 to {READER}"
            ),
            format!(
                "create materialized view {ns}.child_totals as \
                 select parent_id, count(*) as children from {ns}.child group by parent_id"
            ),
            format!("create unique index child_totals_parent on {ns}.child_totals (parent_id)"),
            format!(
                "create table {ns}.events ( \
                   id integer not null, \
                   at date not null, \
                   id_twice integer generated always as (id * 2) stored, \
                   constraint events_pk primary key (id, at)) \
                 partition by range (at)"
            ),
            format!(
                "create table {ns}.events_2026 partition of {ns}.events \
                 for values from ('2026-01-01') to ('2027-01-01')"
            ),
            "drop server if exists qd_meta_server cascade".to_owned(),
            "drop foreign data wrapper if exists qd_meta_fdw cascade".to_owned(),
            "create foreign data wrapper qd_meta_fdw".to_owned(),
            "create server qd_meta_server foreign data wrapper qd_meta_fdw".to_owned(),
            format!(
                "create foreign table {ns}.remote_rows (id integer not null, label text) \
                 server qd_meta_server options (source 'rows', note 'it''s')"
            ),
        ]
    }

    fn child_column_types(&self, namespace: &str) -> Vec<String> {
        [
            "integer",
            "integer",
            "character varying(40)",
            "numeric(10,2)",
            &format!("{namespace}.mood"),
            "text",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    fn system_namespaces(&self) -> Vec<String> {
        ["pg_catalog", "pg_toast", "information_schema"]
            .map(str::to_owned)
            .to_vec()
    }

    fn extra_relations(&self) -> Vec<Relation> {
        [
            ("child_totals", RelationKind::MaterializedView),
            ("events", RelationKind::Table),
            ("remote_rows", RelationKind::ForeignTable),
        ]
        .into_iter()
        .map(|(name, kind)| Relation {
            name: name.to_owned(),
            kind,
            comment: None,
        })
        .collect()
    }

    fn restricted(&self) -> Option<(ConnectionConfig, Option<SecretString>)> {
        let mut config = self.config.clone();
        config.user = Some(READER.to_owned());
        Some((config, Some(SecretString::from(READER))))
    }

    fn lists_unreadable(&self) -> bool {
        true
    }

    fn gauge_auto(&self) -> AutoKind {
        AutoKind::Identity { always: true }
    }

    fn label_collation(&self) -> String {
        "C".to_owned()
    }

    fn index_method(&self) -> Option<String> {
        Some("btree".to_owned())
    }

    fn included_columns(&self) -> bool {
        true
    }

    fn deferrable_keys(&self) -> bool {
        true
    }

    fn key_checks(&self) -> (Option<bool>, Option<bool>) {
        (Some(true), Some(true))
    }

    fn check_marks(&self) -> (Option<bool>, Option<bool>) {
        (Some(true), Some(true))
    }
}

/// Fixture relations in the order their DDL can run: each one only needs those before it.
pub const DDL_RELATIONS: [&str; 9] = [
    "parent",
    "child",
    "child_names",
    "child_totals",
    "events",
    "remote_rows",
    "Order",
    "CamelCase",
    ODD_NAME,
];

pub async fn ddl(introspector: &dyn Introspector, session: &mut dyn Session, name: &str) -> String {
    introspector
        .ddl(session, NAMESPACE, name)
        .await
        .unwrap_or_else(|error| panic!("ddl of {name}: {error}"))
        .unwrap_or_else(|| panic!("{name} exists"))
}

/// Runs the DDL of every fixture relation into a fresh namespace of the same name, inside a
/// transaction that renames the fixture's namespace away, and checks that the DDL reads back the
/// same. Rolled back afterwards; other sessions keep seeing the fixture.
pub async fn ddl_round_trip(target: &PostgresTarget) {
    prepare(target).await;
    let introspector = target.driver().introspector();
    let mut session = target
        .driver()
        .connect(&target.config(), target.secret().as_ref())
        .await
        .expect("connect");
    let mut before = Vec::new();
    for name in DDL_RELATIONS {
        before.push(ddl(introspector.as_ref(), session.as_mut(), name).await);
    }

    let setup = [
        "begin".to_owned(),
        format!("alter schema {NAMESPACE} rename to {NAMESPACE}_ddl_check"),
        format!("create schema {NAMESPACE}"),
        format!("create type {NAMESPACE}.mood as enum ('ok', 'bad')"),
    ];
    for sql in &setup {
        run(session.as_mut(), sql).await.expect(sql);
    }
    for text in &before {
        for statement in qd_sql::split(text, DbKind::Postgres) {
            let sql = statement.text(text);
            run(session.as_mut(), sql)
                .await
                .unwrap_or_else(|error| panic!("{error}\n{sql}"));
        }
    }
    let mut after = Vec::new();
    for name in DDL_RELATIONS {
        after.push(ddl(introspector.as_ref(), session.as_mut(), name).await);
    }
    run(session.as_mut(), "rollback").await.unwrap();
    for ((name, before), after) in DDL_RELATIONS.iter().zip(&before).zip(&after) {
        assert_eq!(before, after, "DDL of {name} changed on the round trip");
    }
    let sql = format!("select count(*) from pg_namespace where nspname = '{NAMESPACE}_ddl_check'");
    assert_eq!(int(session.as_mut(), &sql).await, 0);
    session.close().await.unwrap();
}

/// Parse and Describe only: the writes keep the table, the catalog and the sequence as they were.
fn checks(server: &ServerInfo) -> Checks {
    use Expect::{Error, Fine, Missing};
    let strings = |list: &[&str]| list.iter().map(|sql| (*sql).to_owned()).collect();
    let mut writes = pairs(&[
        ("insert into qd_check_t values (4, 40)", Fine),
        ("insert into qd_check_t values ($1, $2)", Fine),
        ("update qd_check_t set amount = 0", Fine),
        ("delete from qd_check_t", Fine),
        ("truncate qd_check_t", Fine),
        ("drop table qd_check_t", Fine),
        ("alter table qd_check_t add extra int", Fine),
        ("create table qd_check_new (x int)", Fine),
        (
            "create table qd_check_new as select * from qd_check_t",
            Fine,
        ),
        ("create temp table qd_check_new (x int)", Fine),
        ("create index qd_check_i on qd_check_t (amount)", Fine),
        ("select nextval('qd_check_seq')", Fine),
        ("explain analyze delete from qd_check_t", Fine),
        (
            "with gone as (delete from qd_check_t returning id) select count(*) from gone",
            Fine,
        ),
        ("do $$ begin delete from qd_check_t; end $$", Fine),
        ("vacuum qd_check_t", Fine),
    ]);
    let major: u32 = server
        .version
        .split(['.', ' '])
        .next()
        .and_then(|major| major.parse().ok())
        .unwrap_or(0);
    if major >= 15 {
        writes.extend(pairs(&[(
            "merge into qd_check_t t using (select 1 as id) s on t.id = s.id \
             when matched then delete",
            Fine,
        )]));
    }
    Checks {
        setup: strings(&[
            "drop table if exists qd_check_t, qd_check_new",
            "drop sequence if exists qd_check_seq",
            "create table qd_check_t (id int primary key, amount int)",
            "insert into qd_check_t values (1, 10), (2, 20), (3, 30)",
            "create sequence qd_check_seq",
        ]),
        teardown: strings(&[
            "drop table if exists qd_check_t, qd_check_new",
            "drop sequence if exists qd_check_seq",
        ]),
        cases: pairs(&[
            ("select id, amount from qd_check_t where id = 1", Fine),
            ("select n from generate_series(1, 3) n", Fine),
            ("with x as (select 1 as n) select n from x", Fine),
            (
                "select amount::text, id::numeric(10, 2) from qd_check_t",
                Fine,
            ),
            ("values (1), (2)", Fine),
            ("select 1;", Fine),
            ("-- note\nselect 1", Fine),
            ("select 1 as \"ẅ\"", Fine),
            ("select $1", Fine),
            ("select id from qd_check_t where id = $1", Fine),
            ("selec 1", Error(Some(1))),
            ("select id, from qd_check_t", Error(Some(12))),
            ("select id from qd_check_t where", Error(Some(32))),
            ("select 'ẅ', id, from qd_check_t", Error(Some(17))),
            (
                "select amount from qd_check_t where id = 'x'",
                Error(Some(42)),
            ),
            ("select id from qd_check_t group by amount", Error(Some(8))),
            ("select nope from qd_check_t", Missing),
            ("select o.amout from qd_check_t o", Missing),
            ("select * from qd_check_nope", Missing),
            ("select qd_check_nope()", Missing),
            ("select * from qd_nope_schema.t", Missing),
            ("select 'x'::qd_nope_type", Missing),
        ]),
        writes,
        state: strings(&[
            "select id, amount from qd_check_t order by id",
            "select table_name::text, column_name::text from information_schema.columns \
             where table_name like 'qd_check%' order by 1, 2",
            "select indexname::text from pg_indexes where tablename like 'qd_check%' order by 1",
            "select last_value, is_called from qd_check_seq",
        ]),
    }
}
