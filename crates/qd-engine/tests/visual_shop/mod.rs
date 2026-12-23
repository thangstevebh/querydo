//! A small shop in schema `qd_visual`, made again on each run and left on the test stack, and the
//! canvases built over it: each statement `qd_sql::visual` writes runs and gives the rows of a
//! statement written by hand (`visual_db.rs` on the main versions, `matrix.rs` on the others).

#![allow(dead_code)]

use std::env;
use std::path::PathBuf;

use qd_core::{ConnectionConfig, DbKind, Row, value_text};
use qd_engine::{Engine, RunState, Secrets, SessionHandle, Settings};
use qd_sql::visual::{
    ColumnRef, Condition, Field, FieldValue, Group, Grouping, Join, JoinKind, Op, Operand, Query,
    Sort, Source, SourceBody, SourceId, Table, Target, Test, sql,
};
use qd_sql::{Dialect, ReadCheck, classify, quote_identifier, value_literal};
use secrecy::SecretString;

pub const NAMESPACE: &str = "qd_visual";

/// One server, or a SQLite file.
pub struct Db {
    pub dialect: Dialect,
    url: Option<String>,
    file: Option<PathBuf>,
}

impl Db {
    /// `QD_TEST_…` when set, else the test default. MySQL and MariaDB connect as `root`: making a
    /// database takes it.
    pub fn server(dialect: Dialect, variable: &str, default: &str) -> Self {
        Self {
            dialect,
            url: Some(env::var(variable).unwrap_or_else(|_| default.to_owned())),
            file: None,
        }
    }

    pub fn sqlite(name: &str) -> Self {
        let file = env::temp_dir().join(format!("qd-visual-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&file);
        Self {
            dialect: Dialect::Sqlite,
            url: None,
            file: Some(file),
        }
    }

    fn kind(&self) -> DbKind {
        self.dialect.kind()
    }

    fn config(&self) -> (ConnectionConfig, Option<SecretString>) {
        if let Some(file) = &self.file {
            let mut config = ConnectionConfig::new(DbKind::Sqlite);
            config.path = Some(file.clone());
            config.options.insert("mode".to_owned(), "rwc".to_owned());
            return (config, None);
        }
        let url = self.url.as_deref().expect("a server has a URL");
        let (mut config, secret) = ConnectionConfig::from_url(url).expect("a test URL");
        if self.dialect == Dialect::MySql {
            config
                .options
                .insert("get_server_public_key".to_owned(), "on".to_owned());
        }
        (config, secret)
    }

    async fn open(&self) -> SessionHandle {
        let (config, secret) = self.config();
        let engine = Engine::with_default_drivers(Settings::default());
        engine
            .open(
                &config,
                &Secrets::database(secret),
                engine.session_options(),
            )
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "cannot reach {:?} ({error}); start it with \
                     `docker compose -f docker/compose.yml up -d --wait`",
                    self.url
                )
            })
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        if let Some(file) = &self.file {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// The shop made, a session on it, and the tables as the server describes them.
pub struct Shop {
    pub dialect: Dialect,
    pub session: SessionHandle,
    pub target: Target,
    tables: Vec<(String, Table)>,
}

#[derive(Clone, Copy)]
enum Ty {
    Int,
    Text,
    Long,
    Bool,
    Stamp,
    Instant,
    Date,
    Dec,
    /// SQL Server `datetime`, read by the session's language.
    Old,
}

/// Name, columns, and the table its foreign key points at (empty: none).
type ShopTable = (&'static str, Vec<(&'static str, Ty)>, &'static str);

enum V<'a> {
    I(i64),
    T(&'a str),
    B(bool),
    /// A date or time, as `YYYY-MM-DD[ HH:MM:SS]`.
    D(&'a str),
    /// A point in time in UTC.
    U(&'a str),
    N,
}

use V::{B, D, I, N, T, U};

const LONG_ROWS: usize = 600;
const LONG_BODY: usize = 2000;

impl Shop {
    pub async fn new(db: &Db) -> Self {
        let session = db.open().await;
        let dialect = db.dialect;
        let kind = db.kind();
        for statement in reset(dialect) {
            exec(&session, &statement).await;
        }
        let ns = prefix(dialect);
        let q = |name: &str| quote_identifier(name, kind).into_owned();
        let tables: Vec<ShopTable> = vec![
            (
                "customers",
                vec![
                    ("id", Ty::Int),
                    ("name", Ty::Text),
                    ("country", Ty::Text),
                    ("status", Ty::Text),
                    ("vip", Ty::Bool),
                    ("created_at", Ty::Stamp),
                ],
                "",
            ),
            (
                "products",
                vec![("id", Ty::Int), ("name", Ty::Text), ("category", Ty::Text)],
                "",
            ),
            (
                "orders",
                vec![
                    ("id", Ty::Int),
                    ("customer_id", Ty::Int),
                    ("created_at", Ty::Stamp),
                    ("paid_at", Ty::Instant),
                    ("due", Ty::Date),
                    ("logged_at", Ty::Old),
                    ("status", Ty::Text),
                    ("total", Ty::Dec),
                    ("order", Ty::Int),
                ],
                "customers",
            ),
            (
                "order_items",
                vec![
                    ("id", Ty::Int),
                    ("order_id", Ty::Int),
                    ("product_id", Ty::Int),
                    ("quantity", Ty::Int),
                    ("price", Ty::Dec),
                ],
                "",
            ),
            (
                "payments",
                vec![
                    ("id", Ty::Int),
                    ("order_id", Ty::Int),
                    ("status", Ty::Text),
                    ("amount", Ty::Dec),
                ],
                "orders",
            ),
            (
                "order notes",
                vec![("id", Ty::Int), ("order_id", Ty::Int), ("note", Ty::Long)],
                "orders",
            ),
            (
                "long_notes",
                vec![("id", Ty::Int), ("grp", Ty::Int), ("body", Ty::Long)],
                "",
            ),
        ];
        for (name, columns, references) in &tables {
            let mut parts: Vec<String> = columns
                .iter()
                .map(|(column, ty)| {
                    let key = if *column == "id" { " primary key" } else { "" };
                    format!("{} {}{key}", q(column), type_name(*ty, dialect))
                })
                .collect();
            if !references.is_empty() {
                let column = if *references == "customers" {
                    "customer_id"
                } else {
                    "order_id"
                };
                parts.push(format!(
                    "foreign key ({column}) references {ns}{}(id)",
                    q(references)
                ));
            }
            if *name == "order_items" {
                parts.push("unique (order_id, product_id)".to_owned());
                parts.push(format!("foreign key (order_id) references {ns}orders(id)"));
                parts.push(format!(
                    "foreign key (product_id) references {ns}products(id)"
                ));
            }
            exec(
                &session,
                &format!("create table {ns}{} ({})", q(name), parts.join(", ")),
            )
            .await;
        }
        let rows: Vec<(&str, Vec<Vec<V>>)> = vec![
            (
                "customers",
                vec![
                    vec![
                        I(1),
                        T("Dvořák Jan A"),
                        T("VN"),
                        T("active"),
                        B(true),
                        D("2025-12-31 23:30:00"),
                    ],
                    vec![
                        I(2),
                        T("O'Brien"),
                        T("IE"),
                        T("active"),
                        B(false),
                        D("2026-01-15 10:00:00"),
                    ],
                    vec![
                        I(3),
                        T("Back\\slash"),
                        T("VN"),
                        T("closed"),
                        B(true),
                        D("2026-02-01 00:00:00"),
                    ],
                    vec![I(4), T("Nová Eva B"), N, T("active"), N, N],
                    vec![
                        I(5),
                        T("No orders"),
                        N,
                        T("active"),
                        B(false),
                        D("2026-03-01 08:00:00"),
                    ],
                ],
            ),
            (
                "products",
                vec![
                    vec![I(1), T("Trà xanh"), T("Tea")],
                    vec![I(2), T("Coffee"), T("Coffee")],
                    vec![I(3), T("Green tea"), T("Tea")],
                    vec![I(4), T("Cup"), N],
                ],
            ),
            (
                "orders",
                vec![
                    vec![
                        I(1),
                        I(1),
                        D("2026-01-02 10:00:00"),
                        U("2026-01-02 03:05:00"),
                        D("2026-01-10"),
                        D("2026-01-02 10:00:00"),
                        T("paid"),
                        T("120.50"),
                        I(1),
                    ],
                    vec![
                        I(2),
                        I(1),
                        D("2026-02-28 20:00:00"),
                        U("2026-02-28 20:00:00"),
                        D("2026-03-05"),
                        D("2026-02-28 20:00:00"),
                        T("paid"),
                        T("80.00"),
                        I(2),
                    ],
                    vec![
                        I(3),
                        I(2),
                        D("2026-03-17 09:30:00"),
                        N,
                        D("2026-03-20"),
                        D("2026-03-17 09:30:00"),
                        T("new"),
                        T("15.25"),
                        I(3),
                    ],
                    vec![
                        I(4),
                        I(3),
                        D("2026-03-01 00:00:00"),
                        U("2026-03-01 00:00:00"),
                        N,
                        N,
                        T("void"),
                        T("0.00"),
                        N,
                    ],
                    vec![
                        I(5),
                        N,
                        D("2026-01-02 08:00:00"),
                        N,
                        D("2026-01-03"),
                        D("2026-01-02 08:00:00"),
                        N,
                        N,
                        I(5),
                    ],
                    vec![
                        I(6),
                        I(4),
                        D("2026-02-01 12:00:00"),
                        U("2026-02-01 12:00:00"),
                        D("2026-02-02"),
                        D("2026-02-01 12:00:00"),
                        T("paid"),
                        T("999.99"),
                        I(6),
                    ],
                ],
            ),
            (
                "order_items",
                vec![
                    vec![I(1), I(1), I(1), I(2), T("10.00")],
                    vec![I(2), I(1), I(2), I(1), T("100.50")],
                    vec![I(3), I(2), I(3), I(4), T("20.00")],
                    vec![I(4), I(3), I(1), I(1), T("15.25")],
                    vec![I(5), I(6), I(2), I(2_000_000_000), T("0.01")],
                    vec![I(6), I(6), I(3), I(2_000_000_000), T("0.01")],
                    vec![I(7), I(2), I(4), I(2), T("5.00")],
                ],
            ),
            (
                "payments",
                vec![
                    vec![I(1), I(1), T("paid"), T("120.50")],
                    vec![I(2), I(2), T("paid"), T("40.00")],
                    vec![I(3), I(2), T("paid"), T("40.00")],
                    vec![I(4), I(3), T("failed"), T("15.25")],
                    vec![I(5), I(6), T("paid"), T("999.99")],
                    vec![I(6), I(6), N, N],
                ],
            ),
            (
                "order notes",
                vec![
                    vec![I(1), I(1), T("it's fine")],
                    vec![I(2), I(1), T("Poznámka: spěchá")],
                    vec![I(3), I(3), T("C:\\path")],
                    vec![I(4), I(5), N],
                ],
            ),
        ];
        for (name, values) in rows {
            let (_, columns, _) = tables.iter().find(|(table, ..)| *table == name).unwrap();
            let names: Vec<String> = columns.iter().map(|(column, _)| q(column)).collect();
            let values: Vec<String> = values
                .iter()
                .map(|row| {
                    let cells: Vec<String> = row
                        .iter()
                        .zip(columns)
                        .map(|(value, (_, ty))| literal(value, *ty, dialect))
                        .collect();
                    format!("({})", cells.join(", "))
                })
                .collect();
            exec(
                &session,
                &format!(
                    "insert into {ns}{} ({}) values {}",
                    q(name),
                    names.join(", "),
                    values.join(", ")
                ),
            )
            .await;
        }
        for batch in (1..=LONG_ROWS).collect::<Vec<_>>().chunks(50) {
            let values: Vec<String> = batch
                .iter()
                .map(|n| {
                    let body = format!("{n:06}{}", "x".repeat(LONG_BODY));
                    format!("({n}, 1, {})", value_literal(&body, kind))
                })
                .collect();
            exec(
                &session,
                &format!(
                    "insert into {ns}long_notes (id, grp, body) values {}",
                    values.join(", ")
                ),
            )
            .await;
        }
        let (config, secret) = db.config();
        let engine = Engine::with_default_drivers(Settings::default());
        let metadata = engine.metadata(&config);
        metadata.connect(&Secrets::database(secret)).await.unwrap();
        let namespace = schema(dialect);
        let mut described = Vec::new();
        for (name, ..) in &tables {
            let details = metadata
                .details(namespace, name)
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("{name} is described"));
            described.push((
                (*name).to_owned(),
                Table::from_details(namespace, name, &details),
            ));
        }
        let default_namespace = match dialect {
            Dialect::Postgres => "public",
            Dialect::MySql | Dialect::MariaDb => "qd_test",
            Dialect::Sqlite => "main",
            Dialect::SqlServer => "dbo",
        };
        let target = Target::of(kind, Some(session.server()), default_namespace).unwrap();
        assert_eq!(target.dialect, dialect);
        Self {
            dialect,
            session,
            target,
            tables: described,
        }
    }

    pub fn table(&self, name: &str) -> Table {
        self.tables
            .iter()
            .find(|(table, _)| table == name)
            .map(|(_, table)| table.clone())
            .unwrap_or_else(|| panic!("no table {name}"))
    }

    /// The statement of `query`, checked to be a read.
    #[track_caller]
    pub fn sql(&self, query: &Query) -> String {
        let text = sql(query, &self.target).unwrap_or_else(|problems| {
            panic!("{:?}: {problems:#?}", self.dialect);
        });
        let class = classify(&text, self.dialect.kind());
        assert_eq!(class.read, ReadCheck::Reads, "{text}");
        text
    }

    /// `{ns}` is the schema with its dot (none on SQLite), `{order}` and `{notes}` the names
    /// that need quotes.
    pub fn hand(&self, text: &str) -> String {
        let kind = self.dialect.kind();
        text.replace("{ns}", prefix(self.dialect))
            .replace("{order}", &quote_identifier("order", kind))
            .replace("{notes}", &quote_identifier("order notes", kind))
    }

    pub async fn rows(&self, sql: &str) -> Vec<Vec<String>> {
        let mut run = self.session.run(sql).await.unwrap();
        let status = run.finished().await;
        assert_eq!(
            status.state,
            RunState::Done,
            "{:?} {sql}: {status:?}",
            self.dialect
        );
        let buffer = run.buffer();
        let rows: Vec<Row> = buffer.rows(0..buffer.len()).iter().cloned().collect();
        assert!(rows.len() < 200, "{sql}: more than the first batch");
        rows.iter()
            .map(|row| row.iter().map(cell).collect())
            .collect()
    }

    pub async fn exec(&self, sql: &str) {
        exec(&self.session, sql).await;
    }

    /// The rows of the canvas are those of the statement written by hand: as a set, or in
    /// order when `ordered`. Returns them.
    pub async fn same(
        &self,
        query: &Query,
        hand: &str,
        ordered: bool,
        count: usize,
    ) -> Vec<Vec<String>> {
        let generated = self.sql(query);
        let mut ours = self.rows(&generated).await;
        let mut theirs = self.rows(&self.hand(hand)).await;
        if !ordered {
            ours.sort();
            theirs.sort();
        }
        assert_eq!(
            ours,
            theirs,
            "{:?}\n--- generated\n{generated}\n--- by hand\n{}",
            self.dialect,
            self.hand(hand)
        );
        assert_eq!(ours.len(), count, "{:?}\n{generated}", self.dialect);
        ours
    }
}

/// Numbers to six places, so `2.250000` and `2.25` are one value; text as it is.
fn cell(value: &qd_core::Value) -> String {
    let mut scratch = String::new();
    let text = value_text(value, &mut scratch).to_owned();
    if matches!(value, qd_core::Value::Null) {
        return "NULL".to_owned();
    }
    match text.parse::<f64>() {
        Ok(number) if !text.contains('-') || text.starts_with('-') => {
            let rounded = format!("{number:.6}");
            rounded
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_owned()
        }
        _ => text,
    }
}

async fn exec(session: &SessionHandle, sql: &str) {
    let mut run = session.run(sql).await.unwrap();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Done, "{sql}: {status:?}");
}

fn schema(dialect: Dialect) -> &'static str {
    if dialect == Dialect::Sqlite {
        "main"
    } else {
        NAMESPACE
    }
}

fn prefix(dialect: Dialect) -> &'static str {
    if dialect == Dialect::Sqlite {
        ""
    } else {
        "qd_visual."
    }
}

fn reset(dialect: Dialect) -> Vec<String> {
    match dialect {
        Dialect::Postgres => vec![
            format!("drop schema if exists {NAMESPACE} cascade"),
            format!("create schema {NAMESPACE}"),
        ],
        Dialect::MySql | Dialect::MariaDb => vec![
            format!("drop database if exists {NAMESPACE}"),
            format!("create database {NAMESPACE} character set utf8mb4"),
        ],
        Dialect::Sqlite => Vec::new(),
        Dialect::SqlServer => vec![
            format!(
                "declare @sql nvarchar(max) = N''; \
                 select @sql += N'alter table ' + quotename(s.name) + N'.' + quotename(t.name) \
                   + N' drop constraint ' + quotename(f.name) + N';' \
                 from sys.foreign_keys f join sys.tables t on t.object_id = f.parent_object_id \
                 join sys.schemas s on s.schema_id = t.schema_id where s.name = N'{NAMESPACE}'; \
                 select @sql += N'drop table ' + quotename(s.name) + N'.' + quotename(t.name) \
                   + N';' \
                 from sys.tables t join sys.schemas s on s.schema_id = t.schema_id \
                 where s.name = N'{NAMESPACE}'; \
                 exec sys.sp_executesql @sql; \
                 if schema_id(N'{NAMESPACE}') is not null drop schema {NAMESPACE}"
            ),
            format!("create schema {NAMESPACE}"),
        ],
    }
}

fn type_name(ty: Ty, dialect: Dialect) -> &'static str {
    use Dialect::*;
    match (ty, dialect) {
        (Ty::Int, Sqlite) => "INTEGER",
        (Ty::Int, _) => "int",
        (Ty::Text, SqlServer) => "nvarchar(100)",
        (Ty::Text, Sqlite) => "VARCHAR(100)",
        (Ty::Text, _) => "varchar(100)",
        (Ty::Long, Postgres) => "text",
        (Ty::Long, MySql | MariaDb) => "longtext",
        (Ty::Long, SqlServer) => "nvarchar(max)",
        (Ty::Long, Sqlite) => "TEXT",
        (Ty::Bool, Postgres) => "boolean",
        (Ty::Bool, MySql | MariaDb) => "tinyint(1)",
        (Ty::Bool, SqlServer) => "bit",
        (Ty::Bool, Sqlite) => "BOOLEAN",
        (Ty::Stamp, Postgres) => "timestamp",
        (Ty::Stamp | Ty::Old, MySql | MariaDb) => "datetime",
        (Ty::Stamp, SqlServer) => "datetime2",
        (Ty::Stamp | Ty::Old, Sqlite) => "DATETIME",
        (Ty::Instant, Postgres) => "timestamptz",
        (Ty::Instant, MySql | MariaDb) => "timestamp null",
        (Ty::Instant, SqlServer) => "datetimeoffset",
        (Ty::Instant, Sqlite) => "TIMESTAMP",
        (Ty::Date, Sqlite) => "DATE",
        (Ty::Date, _) => "date",
        (Ty::Dec, Sqlite) => "NUMERIC(12,2)",
        (Ty::Dec, _) => "decimal(12,2)",
        (Ty::Old, Postgres) => "timestamp",
        (Ty::Old, SqlServer) => "datetime",
    }
}

fn literal(value: &V, ty: Ty, dialect: Dialect) -> String {
    match value {
        I(n) => n.to_string(),
        T(text) if matches!(ty, Ty::Dec) => (*text).to_owned(),
        T(text) => value_literal(text, dialect.kind()),
        B(yes) => match (dialect, yes) {
            (Dialect::Postgres, true) => "true".into(),
            (Dialect::Postgres, false) => "false".into(),
            (_, true) => "1".into(),
            (_, false) => "0".into(),
        },
        // `T` reads the same whatever the session's language.
        D(text) if dialect == Dialect::SqlServer => format!("'{}'", text.replace(' ', "T")),
        D(text) => format!("'{text}'"),
        U(text) => match dialect {
            Dialect::Postgres | Dialect::SqlServer => format!("'{text}+00:00'"),
            _ => format!("'{text}'"),
        },
        N => "null".into(),
    }
}

// ---- Canvas parts ----

pub fn col(source: u32, column: &str) -> ColumnRef {
    ColumnRef {
        source: SourceId(source),
        column: column.to_owned(),
    }
}

pub fn source(id: u32, alias: &str, table: Table) -> Source {
    Source {
        id: SourceId(id),
        alias: alias.to_owned(),
        body: SourceBody::Table(table),
    }
}

pub fn subquery(id: u32, alias: &str, query: Query) -> Source {
    Source {
        id: SourceId(id),
        alias: alias.to_owned(),
        body: SourceBody::Subquery(Box::new(query)),
    }
}

pub fn test(source: u32, column: &str, test: Test) -> Condition {
    Condition::Test {
        column: col(source, column),
        test,
    }
}

pub fn compare(op: Op, right: Operand) -> Test {
    Test::Compare { op, right }
}

pub fn value(text: &str) -> Operand {
    Operand::Value(text.to_owned())
}

pub fn column(source: u32, name: &str) -> Operand {
    Operand::Column(col(source, name))
}

pub fn eq(source: u32, name: &str, right: Operand) -> Condition {
    test(source, name, compare(Op::Eq, right))
}

pub fn join(source: u32, kind: JoinKind, items: Vec<Condition>) -> Join {
    Join {
        source: SourceId(source),
        kind,
        on: Group::all(items),
    }
}

pub fn show(source: u32, name: &str) -> Field {
    Field {
        value: FieldValue::Column(col(source, name)),
        name: String::new(),
        show: true,
        sort: None,
        group: Grouping::None,
        filter: None,
    }
}

pub fn hidden(source: u32, name: &str) -> Field {
    Field {
        show: false,
        ..show(source, name)
    }
}

pub fn grouped(field: Field, group: Grouping) -> Field {
    Field { group, ..field }
}

pub fn named(field: Field, name: &str) -> Field {
    Field {
        name: name.to_owned(),
        ..field
    }
}

pub fn sorted(field: Field, rank: u32, descending: bool) -> Field {
    Field {
        sort: Some(Sort { descending, rank }),
        ..field
    }
}

pub fn filtered(field: Field, filter: Test) -> Field {
    Field {
        filter: Some(filter),
        ..field
    }
}

pub fn exists(negated: bool, query: Query) -> Condition {
    Condition::Exists {
        negated,
        query: Box::new(query),
    }
}

// ---- The canvases ----

const OI: u32 = 1;
const P: u32 = 2;
const O: u32 = 3;
const C: u32 = 4;
const PA: u32 = 5;
const NOTES: u32 = 6;

impl Shop {
    fn of(&self, id: u32, alias: &str, table: &str, fields: Vec<Field>) -> Query {
        Query {
            fields,
            ..Query::of_table(SourceId(id), alias, self.table(table))
        }
    }

    /// Order items with their products, orders and customers.
    fn joined(&self) -> Query {
        Query {
            sources: vec![
                source(OI, "oi", self.table("order_items")),
                source(P, "p", self.table("products")),
                source(O, "o", self.table("orders")),
                source(C, "c", self.table("customers")),
            ],
            joins: vec![
                join(
                    P,
                    JoinKind::Inner,
                    vec![eq(P, "id", column(OI, "product_id"))],
                ),
                join(
                    O,
                    JoinKind::Inner,
                    vec![eq(O, "id", column(OI, "order_id"))],
                ),
                join(
                    C,
                    JoinKind::Left,
                    vec![eq(C, "id", column(O, "customer_id"))],
                ),
            ],
            ..Query::default()
        }
    }

    /// Every canvas of the list; panics at the first that differs from its statement by hand.
    pub async fn run_all(&self) {
        self.four_tables_and_quoted_names().await;
        self.dates_and_times().await;
        self.text_and_flags().await;
        self.groups_totals_and_having().await;
        self.day_month_year().await;
        self.distinct_limit_offset().await;
        self.three_levels_and_exists().await;
        self.units_by_country().await;
        self.equal_with_null().await;
        self.long_list().await;
        self.datetime_whatever_the_language().await;
    }

    async fn four_tables_and_quoted_names(&self) {
        let query = Query {
            fields: vec![
                sorted(show(OI, "id"), 0, false),
                show(P, "name"),
                named(show(C, "name"), "customer"),
                show(O, "order"),
                show(OI, "quantity"),
            ],
            ..self.joined()
        };
        self.same(
            &query,
            "select oi.id, p.name, c.name, o.{order}, oi.quantity
             from {ns}order_items oi
             join {ns}products p on p.id = oi.product_id
             join {ns}orders o on o.id = oi.order_id
             left join {ns}customers c on c.id = o.customer_id
             order by oi.id",
            true,
            7,
        )
        .await;
        let notes = Query {
            sources: vec![
                source(O, "o", self.table("orders")),
                source(NOTES, "n", self.table("order notes")),
            ],
            joins: vec![join(
                NOTES,
                JoinKind::Right,
                vec![eq(NOTES, "order_id", column(O, "id"))],
            )],
            fields: vec![show(O, "order"), show(NOTES, "note")],
            filter: Group::any(vec![
                eq(NOTES, "note", value("it's fine")),
                eq(NOTES, "note", value("C:\\path")),
                test(NOTES, "note", Test::Null { negated: false }),
            ]),
            ..Query::default()
        };
        let rows = self
            .same(
                &notes,
                "select o.{order}, n.note from {ns}orders o
                 right join {ns}{notes} n on n.order_id = o.id
                 where n.id in (1, 3, 4)",
                false,
                3,
            )
            .await;
        assert!(rows.contains(&vec!["3".to_owned(), "C:\\path".to_owned()]));
        assert!(rows.contains(&vec!["5".to_owned(), "NULL".to_owned()]));
    }

    async fn dates_and_times(&self) {
        let query = Query {
            filter: Group::all(vec![
                test(O, "created_at", compare(Op::Ge, value("2026-02-01"))),
                test(O, "due", compare(Op::Lt, value("2026-03-06"))),
            ]),
            ..self.of(O, "o", "orders", vec![show(O, "id")])
        };
        self.same(
            &query,
            "select o.id from {ns}orders o where o.id in (2, 6)",
            false,
            2,
        )
        .await;
        let between = Query {
            filter: Group::all(vec![test(
                O,
                "created_at",
                Test::Between {
                    low: value("2026-01-02 08:00"),
                    high: value("2026-01-02 10:00:00.000"),
                },
            )]),
            ..self.of(O, "o", "orders", vec![show(O, "id")])
        };
        self.same(
            &between,
            "select o.id from {ns}orders o where o.id in (1, 5)",
            false,
            2,
        )
        .await;
        if self.dialect == Dialect::Sqlite {
            return;
        }
        if matches!(self.dialect, Dialect::MySql | Dialect::MariaDb) {
            self.exec("set time_zone = '+07:00'").await;
        }
        for typed in [
            "2026-02-28 20:00:00+00:00",
            "2026-02-28 20:00Z",
            "2026-03-01 03:00+07",
            "2026-02-28T15:00:00-0500",
        ] {
            let query = Query {
                filter: Group::all(vec![test(O, "paid_at", compare(Op::Ge, value(typed)))]),
                ..self.of(O, "o", "orders", vec![show(O, "id")])
            };
            self.same(
                &query,
                "select o.id from {ns}orders o where o.id in (2, 4)",
                false,
                2,
            )
            .await;
        }
        if matches!(self.dialect, Dialect::MySql | Dialect::MariaDb) {
            self.exec("set time_zone = 'SYSTEM'").await;
        }
    }

    async fn text_and_flags(&self) {
        for (typed, id) in [("O'Brien", 2), ("Back\\slash", 3), ("Nová Eva B", 4)] {
            let query = Query {
                filter: Group::all(vec![eq(C, "name", value(typed))]),
                ..self.of(C, "c", "customers", vec![show(C, "id")])
            };
            self.same(
                &query,
                &format!("select c.id from {{ns}}customers c where c.id = {id}"),
                false,
                1,
            )
            .await;
        }
        let like = Query {
            filter: Group::all(vec![test(C, "name", compare(Op::Like, value("Dvořák%")))]),
            ..self.of(C, "c", "customers", vec![show(C, "id")])
        };
        self.same(
            &like,
            "select c.id from {ns}customers c where c.id = 1",
            false,
            1,
        )
        .await;
        for typed in ["true", "TRUE", "1"] {
            let query = Query {
                filter: Group::all(vec![eq(C, "vip", value(typed))]),
                ..self.of(C, "c", "customers", vec![show(C, "id")])
            };
            self.same(
                &query,
                "select c.id from {ns}customers c where c.id in (1, 3)",
                false,
                2,
            )
            .await;
        }
        let not_in = Query {
            filter: Group::all(vec![test(
                C,
                "country",
                Test::In {
                    values: vec!["VN".into(), "Česko".into()],
                    negated: true,
                },
            )]),
            ..self.of(C, "c", "customers", vec![show(C, "id")])
        };
        self.same(
            &not_in,
            "select c.id from {ns}customers c where c.id = 2",
            false,
            1,
        )
        .await;
    }

    async fn groups_totals_and_having(&self) {
        let query = Query {
            fields: vec![
                sorted(grouped(show(C, "country"), Grouping::GroupBy), 0, false),
                named(grouped(show(OI, "id"), Grouping::Count), "lines"),
                filtered(
                    named(grouped(show(OI, "quantity"), Grouping::Sum), "units"),
                    compare(Op::Gt, value("1")),
                ),
                named(grouped(show(OI, "quantity"), Grouping::Avg), "mean"),
                named(grouped(show(O, "id"), Grouping::CountDistinct), "orders"),
                named(
                    grouped(
                        show(OI, "quantity"),
                        Grouping::CountIf(compare(Op::Ge, value("2"))),
                    ),
                    "big",
                ),
                named(grouped(show(O, "created_at"), Grouping::Min), "first"),
                named(grouped(show(O, "total"), Grouping::Max), "top"),
                named(grouped(show(P, "name"), Grouping::List), "products"),
            ],
            ..self.joined()
        };
        let (sum, avg, list) = match self.dialect {
            Dialect::SqlServer => (
                "sum(cast(oi.quantity as bigint))",
                "avg(oi.quantity * 1.0)",
                "string_agg(p.name, ', ') within group (order by p.name)",
            ),
            Dialect::Postgres => (
                "sum(oi.quantity)",
                "avg(oi.quantity)",
                "string_agg(p.name, ', ' order by p.name)",
            ),
            Dialect::Sqlite => (
                "sum(oi.quantity)",
                "avg(oi.quantity)",
                "group_concat(p.name, ', ' order by p.name)",
            ),
            Dialect::MySql | Dialect::MariaDb => (
                "sum(oi.quantity)",
                "avg(oi.quantity)",
                "group_concat(p.name order by p.name separator ', ')",
            ),
        };
        let rows = self
            .same(
                &query,
                &format!(
                    "select c.country, count(oi.id), {sum}, {avg}, count(distinct o.id),
                       sum(case when oi.quantity >= 2 then 1 else 0 end), min(o.created_at),
                       max(o.total), {list}
                     from {{ns}}order_items oi
                     join {{ns}}products p on p.id = oi.product_id
                     join {{ns}}orders o on o.id = oi.order_id
                     left join {{ns}}customers c on c.id = o.customer_id
                     group by c.country
                     having {sum} > 1"
                ),
                false,
                2,
            )
            .await;
        let vn = rows.iter().find(|row| row[0] == "VN").unwrap();
        assert_eq!(vn[3], "2.25", "Avg keeps its fraction: {rows:?}");
        assert_eq!(vn[8], "Coffee, Cup, Green tea, Trà xanh");
        let none = rows.iter().find(|row| row[0] == "NULL").unwrap();
        assert_eq!(none[2], "4000000000", "Sum goes past int: {rows:?}");
    }

    async fn day_month_year(&self) {
        let months = |name: &str, group: Grouping| Query {
            fields: vec![
                sorted(grouped(show(O, name), group), 0, false),
                named(grouped(show(O, "id"), Grouping::Count), "n"),
            ],
            ..self.of(O, "o", "orders", vec![])
        };
        let expect = |rows: &[(&str, &str)]| -> Vec<Vec<String>> {
            let mut rows: Vec<Vec<String>> = rows
                .iter()
                .map(|(day, n)| vec![(*day).to_owned(), (*n).to_owned()])
                .collect();
            rows.sort();
            rows
        };
        let cases: Vec<(&str, Grouping, Vec<Vec<String>>)> = vec![
            (
                "created_at",
                Grouping::Month,
                expect(&[
                    ("2026-01-01", "2"),
                    ("2026-02-01", "2"),
                    ("2026-03-01", "2"),
                ]),
            ),
            (
                "due",
                Grouping::Year,
                expect(&[("2026-01-01", "5"), ("NULL", "1")]),
            ),
            (
                "logged_at",
                Grouping::Day,
                expect(&[
                    ("2026-01-02", "2"),
                    ("2026-02-01", "1"),
                    ("2026-02-28", "1"),
                    ("2026-03-17", "1"),
                    ("NULL", "1"),
                ]),
            ),
            (
                "paid_at",
                Grouping::Month,
                expect(&[
                    ("2026-01-01", "1"),
                    ("2026-02-01", "2"),
                    ("2026-03-01", "1"),
                    ("NULL", "2"),
                ]),
            ),
        ];
        for (name, group, expected) in cases {
            let text = self.sql(&months(name, group));
            let mut rows = self.rows(&text).await;
            for row in &mut rows {
                row[0] = row[0].chars().take(10).collect();
            }
            rows.sort();
            assert_eq!(rows, expected, "{:?} {name}\n{text}", self.dialect);
        }
        let filtered_month = Query {
            fields: vec![
                filtered(
                    grouped(show(O, "created_at"), Grouping::Month),
                    compare(Op::Ge, value("2026-02-01")),
                ),
                named(grouped(show(O, "id"), Grouping::Count), "n"),
            ],
            ..self.of(O, "o", "orders", vec![])
        };
        let text = self.sql(&filtered_month);
        assert_eq!(self.rows(&text).await.len(), 2, "{text}");
    }

    async fn distinct_limit_offset(&self) {
        let query = Query {
            distinct: true,
            limit: Some(2),
            offset: Some(1),
            fields: vec![sorted(show(O, "status"), 0, true)],
            ..self.of(O, "o", "orders", vec![])
        };
        let paging = match self.dialect {
            Dialect::SqlServer => "offset 1 rows fetch next 2 rows only",
            _ => "limit 2 offset 1",
        };
        self.same(
            &query,
            &format!(
                "select distinct o.status from {{ns}}orders o order by o.status desc {paging}"
            ),
            true,
            2,
        )
        .await;
        let top = Query {
            limit: Some(3),
            fields: vec![sorted(show(O, "total"), 0, true), show(O, "id")],
            filter: Group::all(vec![test(O, "total", Test::Null { negated: true })]),
            ..self.of(O, "o", "orders", vec![])
        };
        let rows = self
            .same(
                &top,
                "select o.total, o.id from {ns}orders o where o.id in (6, 1, 2) order by o.total desc",
                true,
                3,
            )
            .await;
        assert_eq!(rows[0], vec!["999.99".to_owned(), "6".to_owned()]);
    }

    async fn three_levels_and_exists(&self) {
        let level3 = Query {
            filter: Group::all(vec![
                eq(PA, "order_id", column(O, "id")),
                eq(PA, "status", value("paid")),
            ]),
            ..Query::of_table(SourceId(PA), "pa", self.table("payments"))
        };
        let level2 = Query {
            fields: vec![show(O, "id"), show(O, "customer_id")],
            filter: Group::all(vec![exists(false, level3)]),
            ..Query::of_table(SourceId(O), "o", self.table("orders"))
        };
        let level1 = Query {
            sources: vec![subquery(10, "po", level2)],
            fields: vec![
                grouped(show(10, "customer_id"), Grouping::GroupBy),
                named(grouped(show(10, "id"), Grouping::Count), "paid_orders"),
            ],
            ..Query::default()
        };
        let query = Query {
            sources: vec![
                source(C, "c", self.table("customers")),
                subquery(11, "x", level1),
            ],
            joins: vec![join(
                11,
                JoinKind::Inner,
                vec![eq(11, "customer_id", column(C, "id"))],
            )],
            fields: vec![show(C, "name"), show(11, "paid_orders")],
            ..Query::default()
        };
        let rows = self
            .same(
                &query,
                "select c.name, count(*) from {ns}customers c
                 join {ns}orders o on o.customer_id = c.id
                 where o.id in (select order_id from {ns}payments where status = 'paid')
                 group by c.name",
                false,
                2,
            )
            .await;
        assert!(rows.contains(&vec!["Dvořák Jan A".to_owned(), "2".to_owned()]));
        let none = Query {
            filter: Group::all(vec![exists(
                true,
                Query {
                    filter: Group::all(vec![eq(O, "customer_id", column(C, "id"))]),
                    ..Query::of_table(SourceId(O), "o", self.table("orders"))
                },
            )]),
            ..self.of(C, "c", "customers", vec![show(C, "name")])
        };
        self.same(
            &none,
            "select c.name from {ns}customers c where c.id = 5",
            false,
            1,
        )
        .await;
    }

    async fn units_by_country(&self) {
        let paid = Query {
            filter: Group::all(vec![
                eq(PA, "order_id", column(O, "id")),
                eq(PA, "status", value("paid")),
            ]),
            ..Query::of_table(SourceId(PA), "pa", self.table("payments"))
        };
        let mut query = Query {
            fields: vec![
                sorted(show(C, "country"), 1, false),
                show(P, "category"),
                sorted(
                    filtered(
                        named(grouped(show(OI, "quantity"), Grouping::Sum), "units"),
                        compare(Op::Gt, value("1")),
                    ),
                    0,
                    true,
                ),
                filtered(
                    hidden(O, "created_at"),
                    compare(Op::Ge, value("2026-01-01")),
                ),
            ],
            filter: Group::all(vec![
                Condition::Group(Group::any(vec![
                    test(
                        C,
                        "country",
                        Test::In {
                            values: vec!["VN".into(), "TH".into(), "SG".into()],
                            negated: false,
                        },
                    ),
                    eq(P, "category", value("Tea")),
                ])),
                exists(false, paid),
                Condition::Custom("o.total > 0 or o.total is null".into()),
            ]),
            ..self.joined()
        };
        query.joins[2]
            .on
            .items
            .push(eq(C, "status", value("active")));
        let sum = if self.dialect == Dialect::SqlServer {
            "sum(cast(oi.quantity as bigint))"
        } else {
            "sum(oi.quantity)"
        };
        self.same(
            &query,
            &format!(
                "select c.country, p.category, {sum}
                 from {{ns}}order_items oi
                 join {{ns}}products p on p.id = oi.product_id
                 join {{ns}}orders o on o.id = oi.order_id
                 left join {{ns}}customers c on c.id = o.customer_id and c.status = 'active'
                 where o.created_at >= '2026-01-01'
                   and (c.country in ('VN', 'TH', 'SG') or p.category = 'Tea')
                   and o.id in (select order_id from {{ns}}payments where status = 'paid')
                   and (o.total > 0 or o.total is null)
                 group by c.country, p.category
                 having {sum} > 1
                 order by {sum} desc, c.country"
            ),
            true,
            3,
        )
        .await;
    }

    async fn equal_with_null(&self) {
        let query = Query {
            sources: vec![
                source(1, "c1", self.table("customers")),
                source(2, "c2", self.table("customers")),
            ],
            joins: vec![join(
                2,
                JoinKind::Inner,
                vec![
                    test(2, "country", compare(Op::NotDistinct, column(1, "country"))),
                    test(2, "id", compare(Op::Gt, column(1, "id"))),
                ],
            )],
            fields: vec![named(show(1, "id"), "a"), named(show(2, "id"), "b")],
            ..Query::default()
        };
        self.same(
            &query,
            "select c1.id, c2.id from {ns}customers c1 join {ns}customers c2 on c2.id > c1.id
             and (c1.country = c2.country or (c1.country is null and c2.country is null))",
            false,
            2,
        )
        .await;
    }

    async fn long_list(&self) {
        let query = Query {
            fields: vec![
                grouped(show(1, "grp"), Grouping::GroupBy),
                named(grouped(show(1, "body"), Grouping::List), "bodies"),
            ],
            ..Query::of_table(SourceId(1), "l", self.table("long_notes"))
        };
        let text = self.sql(&query);
        let rows = self.rows(&text).await;
        let list = &rows[0][1];
        let expected = LONG_ROWS * (6 + LONG_BODY) + (LONG_ROWS - 1) * 2;
        assert_eq!(list.chars().count(), expected, "{:?}", self.dialect);
        assert!(list.starts_with("000001xx"));
        assert!(list.ends_with(&format!("{LONG_ROWS:06}{}", "x".repeat(LONG_BODY))));
    }

    /// SQL Server reads `'2026-01-02'` as 1 February under British.
    async fn datetime_whatever_the_language(&self) {
        if self.dialect == Dialect::SqlServer {
            self.exec("set language british").await;
        }
        let day = Query {
            filter: Group::all(vec![
                test(O, "logged_at", compare(Op::Ge, value("2026-01-02"))),
                test(O, "logged_at", compare(Op::Lt, value("2026-01-03"))),
            ]),
            ..self.of(O, "o", "orders", vec![show(O, "id")])
        };
        self.same(
            &day,
            "select o.id from {ns}orders o where o.id in (1, 5)",
            false,
            2,
        )
        .await;
        let time = Query {
            filter: Group::all(vec![test(
                O,
                "logged_at",
                Test::In {
                    values: vec!["2026-02-28 20:00".into(), "2026-02-01 12:00:00".into()],
                    negated: false,
                },
            )]),
            ..self.of(O, "o", "orders", vec![show(O, "id")])
        };
        self.same(
            &time,
            "select o.id from {ns}orders o where o.id in (2, 6)",
            false,
            2,
        )
        .await;
        if self.dialect == Dialect::SqlServer {
            self.exec("set language us_english").await;
        }
    }
}
