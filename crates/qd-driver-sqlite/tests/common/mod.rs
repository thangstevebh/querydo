#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use qd_core::{
    AutoKind, ConnectionConfig, DbKind, Error, Relation, RelationKind, Result, Row, ServerInfo,
    TransactionStatus, Value,
};
use qd_driver::conformance::Target;
use qd_driver::conformance::check::{Checks, Expect, pairs};
use qd_driver::conformance::insert::Inserts;
use qd_driver::conformance::meta::{MetaTarget, ODD_NAME};
use qd_driver::conformance::safety::{Origins, ReadOnly, Transactions};
use qd_driver::{Driver, Outcome, Session};
use qd_driver_sqlite::SqliteDriver;

/// Never ends unless interrupted.
pub const SLOW_QUERY: &str =
    "with recursive c(x) as (select 1 union all select x + 1 from c) select count(*) from c";

/// A folder of its own for each test, removed when dropped.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "qd-driver-sqlite-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub fn path(&self, file: &str) -> PathBuf {
        self.0.join(file)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn config(path: &Path, options: &[(&str, &str)]) -> ConnectionConfig {
    let mut config = ConnectionConfig::new(DbKind::Sqlite);
    config.path = Some(path.to_owned());
    for (key, value) in options {
        config
            .options
            .insert((*key).to_owned(), (*value).to_owned());
    }
    config
}

pub async fn connect(config: &ConnectionConfig) -> Box<dyn Session> {
    SqliteDriver::new()
        .connect(config, None)
        .await
        .unwrap_or_else(|error| panic!("connect: {error}"))
}

/// A new database file in `dir`.
pub async fn create(dir: &TempDir) -> Box<dyn Session> {
    connect(&config(&dir.path("test.db"), &[("mode", "rwc")])).await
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

pub fn database_code(error: &Error) -> Option<&str> {
    match error {
        Error::Database(db) => db.code.as_deref(),
        _ => None,
    }
}

pub struct SqliteTarget {
    driver: SqliteDriver,
    dir: TempDir,
}

impl SqliteTarget {
    pub fn new() -> Self {
        Self {
            driver: SqliteDriver::new(),
            dir: TempDir::new("conformance"),
        }
    }

    pub fn dir(&self) -> &TempDir {
        &self.dir
    }
}

impl Target for SqliteTarget {
    fn checks(&self, _server: &ServerInfo) -> Option<Checks> {
        Some(checks())
    }

    fn driver(&self) -> &dyn Driver {
        &self.driver
    }

    fn config(&self) -> ConnectionConfig {
        config(&self.dir.path("test.db"), &[("mode", "rwc")])
    }

    fn select_rows(&self, n: u64) -> String {
        format!(
            "with recursive n(x) as (select 1 union all select x + 1 from n where x < {n}) \
             select x from n"
        )
    }

    /// `strict`: without it SQLite keeps `abc` in an integer column.
    fn inserts(&self) -> Option<Inserts> {
        let mut inserts = Inserts::temporary();
        inserts.setup = vec!["create temp table qd_insert (n int, t text) strict".to_owned()];
        Some(inserts)
    }

    fn update_three_rows(&self) -> (Vec<String>, String) {
        (
            vec![
                "create temp table qd_conformance (n integer)".to_owned(),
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

    /// The file opens read-only: nothing turns that off, and no SQL reads it.
    fn read_only(&self, _server: &ServerInfo) -> Option<ReadOnly> {
        let strings = |list: &[&str]| list.iter().map(|sql| (*sql).to_owned()).collect();
        Some(ReadOnly {
            setup: strings(&[
                "drop table if exists qd_conformance_ro",
                "create table qd_conformance_ro (n integer)",
            ]),
            teardown: strings(&["drop table if exists qd_conformance_ro"]),
            probe: None,
            reads: strings(&[
                "select 1",
                "select count(*) from qd_conformance_ro",
                "explain query plan select * from qd_conformance_ro",
                "pragma table_info(qd_conformance_ro)",
                "pragma query_only = 0",
                "begin",
                "select 1",
                "commit",
                "begin immediate",
                "rollback",
                "savepoint qd_s",
                "release qd_s",
            ]),
            writes: strings(&[
                "insert into qd_conformance_ro values (1)",
                "update qd_conformance_ro set n = 2",
                "delete from qd_conformance_ro",
                "replace into qd_conformance_ro values (1)",
                "create table qd_conformance_ro_new (n integer)",
                "create index qd_conformance_ro_i on qd_conformance_ro (n)",
                "create view qd_conformance_ro_v as select 1",
                "alter table qd_conformance_ro add column m integer",
                "drop table qd_conformance_ro",
                "pragma user_version = 5",
                "vacuum",
            ]),
            turns_off: Vec::new(),
            closes_when_turned_off: false,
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
            rollback_to_savepoint: "rollback to qd_s".to_owned(),
            after_error: TransactionStatus::Active,
        })
    }

    fn origins(&self) -> Option<Origins> {
        let table = "qd_conformance_origin";
        Some(Origins {
            setup: vec![
                format!("drop table if exists {table}"),
                format!("create table {table} (id integer primary key, name text)"),
            ],
            teardown: vec![format!("drop table if exists {table}")],
            namespace: "main".to_owned(),
            relation: table.to_owned(),
            query: format!("select id, name, id + 1 from {table}"),
        })
    }
}

/// Each target has a file of its own, so the fixture lives in `main` and needs no reset.
impl MetaTarget for SqliteTarget {
    fn namespace(&self) -> String {
        "main".to_owned()
    }

    fn scale_namespace(&self) -> String {
        "main".to_owned()
    }

    fn wide_namespace(&self) -> String {
        "main".to_owned()
    }

    fn reset_namespace(&self, _: &str) -> Vec<String> {
        Vec::new()
    }

    fn copy_namespace(&self, namespace: &str) -> Vec<String> {
        vec![format!("attach database ':memory:' as {namespace}")]
    }

    fn fixture(&self, ns: &str) -> Vec<String> {
        let odd = format!("\"{}\"", ODD_NAME.replace('"', "\"\""));
        vec![
            format!(
                "create table {ns}.parent (id integer primary key, \
                 code varchar(20) not null constraint parent_code_key unique)"
            ),
            format!(
                "create table {ns}.child (\n  \
                   id integer constraint child_pk primary key,\n  \
                   parent_id integer not null constraint child_parent_fk \
                     references parent (id) on delete cascade,\n  \
                   name varchar(40) not null default 'none',\n  \
                   amount numeric(10,2) constraint child_amount_check check (amount >= 0),\n  \
                   mood text check (mood in ('ok', 'bad')),\n  \
                   note text\n)"
            ),
            format!("create index {ns}.child_name_idx on child (name)"),
            format!("create index {ns}.child_lower_name on child (lower(name), amount desc)"),
            format!(
                "create trigger {ns}.child_touches_parent after update of name on child \
                 begin update parent set code = code where id = new.parent_id; end"
            ),
            format!("create view {ns}.child_names as select id, name from child"),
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
            format!("create table {ns}.secret (x integer)"),
            format!(
                "create table {ns}.gauge (\n  \
                   id integer constraint gauge_pk primary key autoincrement,\n  \
                   parent_code varchar(20) constraint gauge_parent_fk references parent (code) \
                     on update cascade on delete set null deferrable initially deferred,\n  \
                   label varchar(30) collate nocase,\n  \
                   price numeric(8,3),\n  \
                   doubled numeric generated always as (price * 2) stored\n)"
            ),
            format!(
                "create index {ns}.gauge_label_desc on gauge (label desc, price) \
                 where price is not null"
            ),
            format!(
                "create trigger {ns}.gauge_touch after update on gauge \
                 begin select new.id; end"
            ),
            format!(
                "create table {ns}.events (id integer not null, at date not null, \
                 id_twice integer generated always as (id * 2) stored, \
                 primary key (id, at)) without rowid"
            ),
        ]
    }

    /// SQLite writes the standard type names in upper case, the rest as declared.
    fn child_column_types(&self, _: &str) -> Vec<String> {
        [
            "INTEGER",
            "INTEGER",
            "varchar(40)",
            "numeric(10,2)",
            "TEXT",
            "TEXT",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    fn system_namespaces(&self) -> Vec<String> {
        vec!["temp".to_owned()]
    }

    fn extra_relations(&self) -> Vec<Relation> {
        vec![Relation {
            name: "events".to_owned(),
            kind: RelationKind::Table,
            comment: None,
        }]
    }

    fn has_comments(&self) -> bool {
        false
    }

    fn primary_key_has_index(&self) -> bool {
        false
    }

    fn lists_unreadable(&self) -> bool {
        false
    }

    fn gauge_auto(&self) -> AutoKind {
        AutoKind::AutoIncrement
    }

    /// SQLite keeps the name as written.
    fn label_collation(&self) -> String {
        "nocase".to_owned()
    }

    /// SQLite stores what was declared and enforces none of it.
    fn declares_sizes(&self) -> bool {
        false
    }

    fn index_method(&self) -> Option<String> {
        None
    }

    fn deferrable_keys(&self) -> bool {
        true
    }
}

/// `prepare` without a step: the writes keep the file as it was, and a `PRAGMA`, which SQLite may
/// run while it prepares it, is not checked.
fn checks() -> Checks {
    use Expect::{Error, Fine, Missing, Unchecked};
    let strings = |list: &[&str]| list.iter().map(|sql| (*sql).to_owned()).collect();
    let pragma = Unchecked(qd_core::Unchecked::NotPreparable);
    Checks {
        setup: strings(&[
            "drop table if exists qd_check_t",
            "drop table if exists qd_check_new",
            "create table qd_check_t (id integer primary key, amount integer)",
            "insert into qd_check_t values (1, 10), (2, 20), (3, 30)",
        ]),
        teardown: strings(&["drop table if exists qd_check_t"]),
        cases: pairs(&[
            ("select id, amount from qd_check_t where id = 1", Fine),
            ("with x as (select 1 as n) select n from x", Fine),
            ("select json('{}')", Fine),
            ("select 1;", Fine),
            ("-- note\nselect 1", Fine),
            ("select 1 as \"ẅ\"", Fine),
            ("select ?", Fine),
            ("select :name, @p, $q", Fine),
            ("select id from qd_check_t where id = ?1", Fine),
            ("select * from pragma_table_info('qd_check_t')", Fine),
            ("selec 1", Error(Some(1))),
            ("select id, from qd_check_t", Error(Some(12))),
            ("select 'ẅ', id, from qd_check_t", Error(Some(17))),
            ("select nope from qd_check_t", Missing),
            ("select o.amout from qd_check_t o", Missing),
            ("select * from qd_check_nope", Missing),
            ("select qd_check_nope()", Missing),
            ("select * from qd_nope_db.t", Missing),
            ("pragma table_info(qd_check_t)", pragma.clone()),
        ]),
        writes: pairs(&[
            ("insert into qd_check_t values (4, 40)", Fine),
            ("insert into qd_check_t values (?, ?)", Fine),
            ("insert into qd_check_t values (5, 50) returning id", Fine),
            ("replace into qd_check_t values (1, 0)", Fine),
            ("update qd_check_t set amount = 0", Fine),
            ("delete from qd_check_t", Fine),
            ("drop table qd_check_t", Fine),
            ("alter table qd_check_t add extra integer", Fine),
            ("create table qd_check_new (x integer)", Fine),
            (
                "create table qd_check_new as select * from qd_check_t",
                Fine,
            ),
            ("create temp table qd_check_new (x integer)", Fine),
            ("create index qd_check_i on qd_check_t (amount)", Fine),
            ("create view qd_check_v as select 1", Fine),
            ("attach ':memory:' as qd_check_x", Fine),
            ("vacuum", Fine),
            ("begin immediate", Fine),
            ("pragma user_version = 7", pragma.clone()),
            ("pragma foreign_keys = on", pragma.clone()),
            ("pragma query_only = on", pragma.clone()),
            ("pragma cache_size = 123", pragma),
        ]),
        state: strings(&[
            "select id, amount from qd_check_t order by id",
            "select type, name, sql from sqlite_schema where name like 'qd_check%' order by name",
            "select name from sqlite_temp_schema order by name",
            "select name from pragma_database_list order by name",
            "select * from pragma_user_version",
            "select * from pragma_foreign_keys",
            "select * from pragma_query_only",
            "select * from pragma_cache_size",
        ]),
    }
}
