//! A copy of tables on the servers of `docker/compose.yml` and SQLite files: every cell the same
//! after the copy, keys kept and counters moved on, foreign keys added, a second copy refused; an
//! existing empty table filled through the columns both have; a cancelled copy leaves no table;
//! MySQL to MariaDB and back.

mod common;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use common::meta::{Server, Target, exec};
use qd_core::{DbKind, RelationKind, Row, Value};
use qd_engine::{
    CopyCheck, CopyEnd, CopySide, CopyState, CopyWay, Engine, RunState, Secrets, SessionHandle,
    Settings, TablesCopy, TargetState,
};

/// The SQL Server tests take turns: each makes schemas and tables, and SQL Server may end another's
/// catalog read as the victim of a deadlock with that DDL (`1205`).
static SQL_SERVER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The source and the target of one test, made ready on their servers.
struct Ends {
    from: Target,
    to: Target,
    from_ns: String,
    to_ns: String,
    source: SessionHandle,
    target: SessionHandle,
}

impl Ends {
    /// The source schema made again with `tables`, the target one empty. `name` keeps the
    /// schemas of tests running at once apart.
    async fn new(from: Server, to: Server, name: &str, tables: &[&str]) -> Self {
        let from = Target::new(from, &format!("copy-{name}-from"));
        let to = Target::new(to, &format!("copy-{name}-to"));
        let from_ns = namespace(&from, &format!("qd_copy_{name}_src"));
        let to_ns = namespace(&to, &format!("qd_copy_{name}_dst"));
        let source = from.admin().await;
        for sql in from.reset(&from_ns) {
            exec(&source, &sql).await;
        }
        let target = to.admin().await;
        for sql in to.reset(&to_ns) {
            exec(&target, &sql).await;
        }
        let ends = Self {
            from,
            to,
            from_ns,
            to_ns,
            source,
            target,
        };
        for sql in tables {
            exec(&ends.source, &ends.source_names(sql)).await;
        }
        ends
    }

    /// `{ns}.` is the source schema, or nothing on SQLite.
    fn source_names(&self, sql: &str) -> String {
        names(sql, &self.from_ns)
    }

    fn to_names(&self, sql: &str) -> String {
        names(sql, &self.to_ns)
    }

    async fn check(&self, engine: &Engine) -> CopyCheck {
        let (from, from_secret) = self.from.config(false);
        let (to, to_secret) = self.to.config(false);
        let (from_secrets, to_secrets) =
            (Secrets::database(from_secret), Secrets::database(to_secret));
        let way = CopyWay {
            from: CopySide {
                config: &from,
                secrets: &from_secrets,
                namespace: &self.from_ns,
            },
            to: CopySide {
                config: &to,
                secrets: &to_secrets,
                namespace: &self.to_ns,
            },
            refused: None,
        };
        engine.check_copy(way).await.unwrap()
    }

    /// The rows of `select` at the source and at the target.
    async fn both(&self, select: &str) -> (Vec<Row>, Vec<Row>) {
        (
            rows(&self.source, &self.source_names(select)).await,
            rows(&self.target, &self.to_names(select)).await,
        )
    }

    async fn int(&self, sql: &str) -> i64 {
        let found = rows(&self.target, &self.to_names(sql)).await;
        match found.first().map(|row| &row[..]) {
            Some([value]) => number(value).unwrap_or_else(|| panic!("{sql}: {value:?}")),
            other => panic!("{sql}: {other:?}"),
        }
    }

    /// Drops both schemas, so that a test that passed leaves nothing on the servers: the tree of
    /// the desktop's window tests lists every schema.
    async fn clear(self) {
        for (target, session, namespace) in [
            (&self.from, &self.source, &self.from_ns),
            (&self.to, &self.target, &self.to_ns),
        ] {
            if let Some(drop) = target.reset(namespace).first() {
                exec(session, drop).await;
            }
        }
    }

    /// Whether the target schema has a table of this name.
    async fn has_table(&self, name: &str) -> bool {
        let sql = match self.to.kind() {
            DbKind::Postgres => format!(
                "select count(*) from pg_catalog.pg_tables where schemaname = '{}' and \
                 tablename = '{name}'",
                self.to_ns
            ),
            DbKind::MySql => format!(
                "select count(*) from information_schema.tables where table_schema = '{}' and \
                 table_name = '{name}'",
                self.to_ns
            ),
            DbKind::Sqlite => {
                format!(
                    "select count(*) from sqlite_master where type = 'table' and name = '{name}'"
                )
            }
            DbKind::SqlServer => format!(
                "select count(*) from sys.tables t join sys.schemas s on s.schema_id = t.schema_id \
                 where s.name = '{}' and t.name = '{name}'",
                self.to_ns
            ),
        };
        self.int(&sql).await == 1
    }
}

fn namespace(target: &Target, name: &str) -> String {
    match target.kind() {
        DbKind::Sqlite => "main".to_owned(),
        _ => name.to_owned(),
    }
}

fn names(sql: &str, namespace: &str) -> String {
    match namespace {
        "main" => sql.replace("{ns}.", ""),
        namespace => sql.replace("{ns}", namespace),
    }
}

fn number(value: &Value) -> Option<i64> {
    match value {
        Value::Int(n) => Some(*n),
        Value::UInt(n) => i64::try_from(*n).ok(),
        Value::Decimal(text) | Value::Text(text) => text.parse().ok(),
        _ => None,
    }
}

async fn rows(session: &SessionHandle, sql: &str) -> Vec<Row> {
    let mut run = session.run(sql).await.unwrap();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Done, "{sql}: {status:?}");
    let buffer = run.buffer();
    let rows: Vec<Row> = buffer.rows(0..buffer.len()).iter().cloned().collect();
    assert!(rows.len() < 200, "{sql}: more than the first batch");
    rows
}

/// Each cell as it prints, so that NaN equals NaN.
fn cells(rows: &[Row]) -> Vec<Vec<String>> {
    rows.iter()
        .map(|row| row.iter().map(|value| format!("{value:?}")).collect())
        .collect()
}

async fn refused(session: &SessionHandle, sql: &str) {
    let refused = match session.run(sql).await {
        Ok(mut run) => run.finished().await.state != RunState::Done,
        Err(_) => true,
    };
    assert!(refused, "{sql} went in");
}

/// `D` done, `F` failed, `S` stopped, one for each table, and the failures.
fn states(copy: &TablesCopy) -> (String, Vec<String>) {
    let mut failures = Vec::new();
    let states = (0..copy.len())
        .map(|index| match copy.status(index).state {
            CopyState::Done => 'D',
            CopyState::Failed(failure) => {
                failures.push(format!("{}: {failure}", copy.name(index)));
                'F'
            }
            CopyState::Stopped => 'S',
            state => panic!("{} is {state:?}", copy.name(index)),
        })
        .collect();
    (states, failures)
}

/// Each kind's two tables, a select of what is compared, and the next keys a counter gives.
struct Case {
    tables: &'static [&'static str],
    customers: &'static str,
    orders: &'static str,
    next_customer: i64,
    /// A name already in `customers`, which the unique key refuses again.
    taken: &'static str,
}

fn case(kind: DbKind) -> Case {
    match kind {
        DbKind::Postgres => Case {
            tables: &[
                "create type {ns}.mood as enum ('ok', 'sad')",
                "create table {ns}.customers ( \
                   id bigint generated always as identity primary key, \
                   name text not null unique, \
                   photo bytea, \
                   joined timestamptz, \
                   born date, \
                   amount numeric(38,10) check (amount >= 0), \
                   ratio double precision, \
                   tags text[], \
                   extra jsonb, \
                   mood {ns}.mood, \
                   span interval, \
                   doubled numeric generated always as (amount * 2) stored)",
                "create index customers_joined on {ns}.customers (joined desc)",
                "comment on table {ns}.customers is 'people who buy'",
                "create table {ns}.orders ( \
                   id serial primary key, \
                   customer_id bigint not null \
                     constraint orders_customer references {ns}.customers (id), \
                   total numeric(10,2) not null default 0, \
                   note varchar(20))",
                "insert into {ns}.customers \
                   (name, photo, joined, born, amount, ratio, tags, extra, mood, span) values \
                   ('Dvořák ☃', '\\x00ff10', '2026-12-13 10:20:30.123456+07', '1990-02-28', \
                    12345678901234567890.0123456789, 0.1, '{a,\"b c\",NULL}', \
                    '{\"a\": [1, 2.50, \"x\"]}', 'sad', '1 year 2 mons 3 days 04:05:06.789'), \
                   ('O''Brien \\ back', null, null, null, 0, 1e308, '{}', 'null', 'ok', null), \
                   ('empty', '\\x', '-infinity', 'infinity', null, 'NaN', null, null, null, \
                    '-1 days')",
                "insert into {ns}.orders (customer_id, total, note) values \
                   (1, 10.50, 'first'), (1, 0, null), (3, 99999999.99, 'last')",
            ],
            customers: "select id, name, photo, joined, born, amount, ratio, tags, extra, mood, \
                        span, doubled from {ns}.customers order by id",
            orders: "select id, customer_id, total, note from {ns}.orders order by id",
            next_customer: 4,
            taken: "empty",
        },
        DbKind::MySql => Case {
            tables: &[
                "create table {ns}.customers ( \
                   id bigint unsigned not null auto_increment primary key, \
                   name varchar(100) not null unique, \
                   photo varbinary(16), \
                   joined timestamp(6) null, \
                   born date, \
                   amount decimal(38,10) check (amount >= 0), \
                   ratio double, \
                   small float, \
                   mood enum('ok','sad'), \
                   flags set('a','b'), \
                   doubled decimal(39,10) as (amount * 2) stored, \
                   key customers_joined (joined)) comment 'people who buy' \
                   collate utf8mb4_general_ci",
                "create table {ns}.orders ( \
                   id int not null auto_increment primary key, \
                   customer_id bigint unsigned not null, \
                   total decimal(10,2) not null default 0, \
                   note varchar(20), \
                   constraint orders_customer foreign key (customer_id) \
                     references {ns}.customers (id)) collate utf8mb4_general_ci",
                "set session sql_mode = 'NO_AUTO_VALUE_ON_ZERO'",
                "insert into {ns}.customers \
                   (id, name, photo, joined, born, amount, ratio, small, mood, flags) values \
                   (0, 'zero', x'00ff10', '2026-12-13 10:20:30.123456', '0000-00-00', \
                    12345678901234567890.0123456789, 0.1, 16777216, 'sad', 'a,b'), \
                   (5, 'Dvořák ☃', null, null, '2026-02-28', 0, 1e308, 0.1, 'ok', ''), \
                   (6, 'O''Brien \\\\ back', x'', '1970-01-01 00:00:01', null, null, -0.0, \
                    -0e0, null, null)",
                "insert into {ns}.orders (customer_id, total, note) values \
                   (0, 10.50, 'first'), (5, 0, null), (6, 99999999.99, 'last')",
            ],
            customers: "select id, name, photo, joined, born, amount, ratio, small, mood, flags, \
                        doubled from {ns}.customers order by id",
            orders: "select id, customer_id, total, note from {ns}.orders order by id",
            next_customer: 7,
            taken: "zero",
        },
        DbKind::Sqlite => Case {
            tables: &[
                "create table customers ( \
                   id integer primary key autoincrement, \
                   name text not null unique, \
                   photo blob, \
                   joined text, \
                   amount numeric check (amount >= 0), \
                   ratio real, \
                   doubled real generated always as (amount * 2) stored)",
                "create index customers_joined on customers (joined desc)",
                "create table orders ( \
                   id integer primary key, \
                   customer_id integer not null references customers (id), \
                   total numeric not null default 0, \
                   note text)",
                "insert into customers (name, photo, joined, amount, ratio) values \
                   ('Dvořák ☃', x'00ff10', '2026-12-13 10:20:30', 12.5, 0.1), \
                   ('O''Brien', null, null, 0, 1e308), \
                   ('empty', x'', null, null, -0.0)",
                "insert into orders (customer_id, total, note) values \
                   (1, 10.50, 'first'), (1, 0, null), (3, 99999999.99, 'last')",
            ],
            customers: "select id, name, photo, joined, amount, ratio, doubled from customers \
                        order by id",
            orders: "select id, customer_id, total, note from orders order by id",
            next_customer: 4,
            taken: "empty",
        },
        DbKind::SqlServer => Case {
            tables: &[
                "create table {ns}.customers ( \
                   id bigint identity(1,1) primary key, \
                   name nvarchar(100) not null unique, \
                   photo varbinary(16), \
                   joined datetimeoffset(7), \
                   born date, \
                   amount decimal(38,10) check (amount >= 0), \
                   ratio float, \
                   guid uniqueidentifier, \
                   stamp rowversion, \
                   doubled as (amount * 2) persisted)",
                "create index customers_joined on {ns}.customers (joined desc)",
                "create table {ns}.orders ( \
                   id int identity primary key, \
                   customer_id bigint not null \
                     constraint orders_customer references {ns}.customers (id), \
                   total decimal(10,2) not null default 0, \
                   note nvarchar(20))",
                "insert into {ns}.customers \
                   (name, photo, joined, born, amount, ratio, guid) values \
                   (N'Dvořák ☃', 0x00ff10, '2026-12-13 10:20:30.1234567 +07:00', '1990-02-28', \
                    12345678901234567890.0123456789, 0.1, '6F9619FF-8B86-D011-B42D-00C04FC964FF'), \
                   (N'O''Brien', null, null, null, 0, 1e308, null), \
                   (N'empty', 0x, null, null, null, -0.0, newid())",
                "insert into {ns}.orders (customer_id, total, note) values \
                   (1, 10.50, N'first'), (1, 0, null), (3, 99999999.99, N'last')",
            ],
            customers: "select id, name, photo, joined, born, amount, ratio, guid, doubled \
                        from {ns}.customers order by id",
            orders: "select id, customer_id, total, note from {ns}.orders order by id",
            next_customer: 4,
            taken: "empty",
        },
    }
}

/// Copies both tables into the empty target and checks every cell, the counters, the foreign
/// key, and that a second copy finds them with rows.
async fn new_tables_are_the_same(server: Server) {
    let kind = Target::new(server, "kind").kind();
    let case = case(kind);
    let ends = Ends::new(
        server,
        server,
        &format!("new_{server:?}").to_lowercase(),
        case.tables,
    )
    .await;
    let engine = Engine::with_default_drivers(Settings::default());
    let check = ends.check(&engine).await;
    let found: Vec<(&str, &TargetState)> = check
        .tables
        .iter()
        .map(|table| (table.name.as_str(), &table.state))
        .collect();
    assert_eq!(
        found,
        [
            ("customers", &TargetState::New),
            ("orders", &TargetState::New)
        ]
    );
    assert_eq!(check.servers_note(), None);
    assert!(check.missing_keys(&["orders"]).len() == usize::from(kind != DbKind::Sqlite));
    assert!(check.missing_keys(&["orders", "customers"]).is_empty());

    let copy = check.plan(&["customers", "orders"]);
    let summary = engine.copy_tables(&copy).await;
    assert!(matches!(summary.end, CopyEnd::Finished), "{summary:?}");
    assert_eq!(states(&copy), ("DD".to_owned(), Vec::new()));
    for index in 0..copy.len() {
        assert_eq!(copy.status(index).missing, [], "{}", copy.name(index));
        assert_eq!(copy.status(index).rows, 3);
    }

    for select in [case.customers, case.orders] {
        let (source, target) = ends.both(select).await;
        assert_eq!(cells(&target), cells(&source), "{select}");
        assert_eq!(source.len(), 3);
    }

    // The counters go on past the keys copied.
    exec(
        &ends.target,
        &ends.to_names("insert into {ns}.customers (name) values ('next')"),
    )
    .await;
    let next = ends.int("select max(id) from {ns}.customers").await;
    assert_eq!(next, case.next_customer);
    let first = rows(
        &ends.target,
        &ends.to_names("select min(id) from {ns}.customers"),
    )
    .await;
    exec(
        &ends.target,
        &ends.to_names(&format!(
            "insert into {{ns}}.orders (customer_id) values ({})",
            number(&first[0][0]).unwrap()
        )),
    )
    .await;
    assert_eq!(ends.int("select max(id) from {ns}.orders").await, 4);

    // The foreign key came last, and holds.
    if kind == DbKind::Sqlite {
        let sql = rows(
            &ends.target,
            "select sql from sqlite_master where name = 'orders'",
        )
        .await;
        assert!(
            format!("{sql:?}").contains("references customers (id)"),
            "{sql:?}"
        );
    } else {
        refused(
            &ends.target,
            &ends.to_names("insert into {ns}.orders (customer_id) values (999)"),
        )
        .await;
    }

    // The index, the check and the unique key came too.
    let index = match kind {
        DbKind::Postgres => {
            "select count(*) from pg_catalog.pg_indexes where schemaname = '{ns}' and \
             indexname = 'customers_joined'"
        }
        DbKind::MySql => {
            "select count(distinct index_name) from information_schema.statistics where \
             table_schema = '{ns}' and index_name = 'customers_joined'"
        }
        DbKind::Sqlite => {
            "select count(*) from sqlite_master where type = 'index' and name = 'customers_joined'"
        }
        DbKind::SqlServer => {
            "select count(*) from sys.indexes where name = 'customers_joined' and \
             object_id = object_id('{ns}.customers')"
        }
    };
    assert_eq!(ends.int(index).await, 1);
    refused(
        &ends.target,
        &ends.to_names("insert into {ns}.customers (name, amount) values ('minus', -1)"),
    )
    .await;
    refused(
        &ends.target,
        &ends.to_names(&format!(
            "insert into {{ns}}.customers (name) values ('{}')",
            case.taken
        )),
    )
    .await;

    let again = ends.check(&engine).await;
    let found: Vec<&TargetState> = again.tables.iter().map(|table| &table.state).collect();
    assert_eq!(found, [&TargetState::HasRows, &TargetState::HasRows]);
    assert!(again.plan(&["customers", "orders"]).is_empty());
    ends.clear().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_new_tables_are_the_same() {
    new_tables_are_the_same(Server::Postgres).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql_new_tables_are_the_same() {
    new_tables_are_the_same(Server::MySql).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mariadb_new_tables_are_the_same() {
    new_tables_are_the_same(Server::MariaDb).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite_new_tables_are_the_same() {
    new_tables_are_the_same(Server::Sqlite).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlserver_new_tables_are_the_same() {
    let _turn = SQL_SERVER.lock().await;
    new_tables_are_the_same(Server::SqlServer2022).await;
}

/// Existing tables at the target: an empty one takes the rows through the columns both have,
/// one with rows, one with no column in common and a view of the same name are left alone.
async fn existing_tables_are_filled_or_left(server: Server) {
    let source_tables = [
        "create table {ns}.people (id int primary key, name varchar(50), city varchar(50))",
        "insert into {ns}.people values (1, 'An', 'Hue'), (2, 'Binh', null), (3, 'O''Neil', 'Cesky Tesin')",
        "create table {ns}.lonely (a int)",
        "insert into {ns}.lonely values (1)",
        "create table {ns}.seen (id int)",
        "create table {ns}.filled (id int)",
    ];
    let name = format!("old_{server:?}").to_lowercase();
    let ends = Ends::new(server, server, &name, &source_tables).await;
    for sql in [
        "create table {ns}.people (id int primary key, name varchar(50), \
         note varchar(20) default 'none')",
        "create table {ns}.lonely (b int)",
        "create view {ns}.seen as select 1 as id",
        "create table {ns}.filled (id int)",
        "insert into {ns}.filled values (1)",
    ] {
        exec(&ends.target, &ends.to_names(sql)).await;
    }
    let engine = Engine::with_default_drivers(Settings::default());
    let check = ends.check(&engine).await;
    let found: BTreeMap<&str, &TargetState> = check
        .tables
        .iter()
        .map(|table| (table.name.as_str(), &table.state))
        .collect();
    assert_eq!(
        found,
        BTreeMap::from([
            ("filled", &TargetState::HasRows),
            ("lonely", &TargetState::NoColumnInCommon),
            (
                "people",
                &TargetState::Empty {
                    left_behind: vec!["city".to_owned()],
                    defaulted: vec!["note".to_owned()],
                }
            ),
            ("seen", &TargetState::Taken(RelationKind::View)),
        ])
    );
    let copy = check.plan(&["filled", "lonely", "people", "seen"]);
    assert_eq!(copy.len(), 1);
    assert!(!copy.is_new(0));
    let summary = engine.copy_tables(&copy).await;
    assert!(matches!(summary.end, CopyEnd::Finished), "{summary:?}");
    assert_eq!(states(&copy), ("D".to_owned(), Vec::new()));

    let (source, target) = ends
        .both("select id, name from {ns}.people order by id")
        .await;
    assert_eq!(cells(&target), cells(&source));
    assert_eq!(
        ends.int("select count(*) from {ns}.people where note = 'none'")
            .await,
        3
    );
    assert_eq!(ends.int("select count(*) from {ns}.filled").await, 1);
    assert_eq!(ends.int("select count(*) from {ns}.lonely").await, 0);
    ends.clear().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_existing_tables_are_filled_or_left() {
    existing_tables_are_filled_or_left(Server::Postgres).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql_existing_tables_are_filled_or_left() {
    existing_tables_are_filled_or_left(Server::MySql).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mariadb_existing_tables_are_filled_or_left() {
    existing_tables_are_filled_or_left(Server::MariaDb).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite_existing_tables_are_filled_or_left() {
    existing_tables_are_filled_or_left(Server::Sqlite).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlserver_existing_tables_are_filled_or_left() {
    let _turn = SQL_SERVER.lock().await;
    existing_tables_are_filled_or_left(Server::SqlServer2022).await;
}

/// 300,000 rows of 150 characters, made by the server.
fn big_rows(server: Server) -> Vec<&'static str> {
    let make = "create table {ns}.big (id int primary key, body varchar(200))";
    match server {
        Server::Postgres => vec![
            make,
            "insert into {ns}.big select g, repeat('x', 150) from generate_series(1, 300000) g",
        ],
        Server::MySql | Server::MariaDb => vec![
            make,
            if matches!(server, Server::MySql) {
                "set session cte_max_recursion_depth = 1000000"
            } else {
                "set session max_recursive_iterations = 1000000"
            },
            "insert into {ns}.big with recursive n (i) as \
             (select 1 union all select i + 1 from n where i < 300000) \
             select i, repeat('x', 150) from n",
        ],
        Server::Sqlite => vec![
            make,
            "with recursive n (i) as (select 1 union all select i + 1 from n where i < 300000) \
             insert into big select i, hex(zeroblob(75)) from n",
        ],
        Server::SqlServer2022 => vec![
            make,
            "insert into {ns}.big select top 300000 row_number() over (order by (select null)), \
             replicate('x', 150) from sys.all_objects a cross join sys.all_objects b",
        ],
    }
}

/// Cancelled once rows are going in: the new table is not left at the target.
async fn cancel_leaves_no_table(server: Server) {
    let name = format!("stop_{server:?}").to_lowercase();
    let ends = Ends::new(server, server, &name, &big_rows(server)).await;
    let engine = Engine::with_default_drivers(Settings::default());
    let copy = ends.check(&engine).await.plan(&["big"]);
    let watch = async {
        while copy.status(0).rows == 0 {
            let state = copy.status(0).state;
            assert!(
                !matches!(state, CopyState::Done | CopyState::Failed(_)),
                "ended before a row: {state:?}"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        copy.cancel();
    };
    let (summary, ()) = tokio::join!(engine.copy_tables(&copy), watch);
    assert!(matches!(summary.end, CopyEnd::Cancelled), "{summary:?}");
    assert_eq!(states(&copy), ("S".to_owned(), Vec::new()));
    assert!(!ends.has_table("big").await);
    ends.clear().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_cancel_leaves_no_table() {
    cancel_leaves_no_table(Server::Postgres).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql_cancel_leaves_no_table() {
    cancel_leaves_no_table(Server::MySql).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mariadb_cancel_leaves_no_table() {
    cancel_leaves_no_table(Server::MariaDb).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite_cancel_leaves_no_table() {
    cancel_leaves_no_table(Server::Sqlite).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlserver_cancel_leaves_no_table() {
    let _turn = SQL_SERVER.lock().await;
    cancel_leaves_no_table(Server::SqlServer2022).await;
}

/// MySQL 8.4 and MariaDB 11.8 count as one kind: the tables go across with a note, and a table the
/// other server refuses fails alone with the server's words. `plain` keeps the server's own
/// collation; `refused` names the tables that fail, with the server's code.
async fn across(from: Server, to: Server, odd: &[&'static str], refused: &[(&str, &str)]) {
    let name = format!("{from:?}_{to:?}").to_lowercase();
    let mut tables = case(DbKind::MySql).tables.to_vec();
    tables.extend([
        "create table {ns}.plain (id int primary key, name varchar(20))",
        "insert into {ns}.plain values (1, 'Český Těšín'), (2, 'a'), (3, 'A')",
    ]);
    tables.extend(odd);
    let ends = Ends::new(from, to, &name, &tables).await;
    let engine = Engine::with_default_drivers(Settings::default());
    let check = ends.check(&engine).await;
    let note = check.servers_note().expect("a note for two servers");
    assert!(note.contains("may not exist there"), "{note}");
    let names: Vec<&str> = check
        .tables
        .iter()
        .map(|table| table.name.as_str())
        .collect();
    let copy = check.plan(&names);
    let summary = engine.copy_tables(&copy).await;
    assert!(matches!(summary.end, CopyEnd::Finished), "{summary:?}");
    let mut failed: Vec<(String, String)> = Vec::new();
    for index in 0..copy.len() {
        match copy.status(index).state {
            CopyState::Done => {}
            CopyState::Failed(failure) => {
                failed.push((copy.name(index).to_owned(), failure.to_string()))
            }
            state => panic!("{} is {state:?}", copy.name(index)),
        }
    }
    assert_eq!(failed.len(), refused.len(), "{failed:?}");
    for ((table, words), (name, code)) in failed.iter().zip(refused) {
        assert_eq!(table, name);
        assert!(words.ends_with(&format!("({code})")), "{table}: {words}");
        assert!(!ends.has_table(table).await);
    }

    let case = case(DbKind::MySql);
    let mut selects = vec![case.customers, case.orders];
    if !refused.iter().any(|(name, _)| *name == "plain") {
        selects.push("select id, name from {ns}.plain order by id");
    }
    for select in selects {
        let (source, target) = ends.both(select).await;
        let mut expected = cells(&source);
        if matches!(to, Server::MariaDb) {
            // MariaDB stores a `FLOAT` -0 as 0.
            for cell in expected.iter_mut().flatten() {
                if cell == "Float32(-0.0)" {
                    *cell = "Float32(0.0)".to_owned();
                }
            }
        }
        assert_eq!(cells(&target), expected, "{select}");
    }
    self::refused(
        &ends.target,
        &ends.to_names("insert into {ns}.orders (customer_id) values (999)"),
    )
    .await;
    ends.clear().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql_into_mariadb() {
    across(Server::MySql, Server::MariaDb, &[], &[]).await;
}

/// MariaDB 11.8 writes its default collation, `utf8mb4_uca1400_ai_ci`, into every table it makes;
/// MySQL 8.4 does not know it.
#[tokio::test(flavor = "multi_thread")]
async fn mariadb_into_mysql() {
    across(
        Server::MariaDb,
        Server::MySql,
        &["create table {ns}.odd (id int primary key, address inet6) collate utf8mb4_general_ci"],
        &[("odd", "1064"), ("plain", "1273")],
    )
    .await;
}

/// Times the check and the copy of 200 and 1,000 small tables chained by foreign keys, into an
/// empty schema and again once every table has rows. Run with `--ignored --nocapture`, in release.
async fn many_tables(server: Server) {
    for count in [200, 1_000] {
        let name = format!("many_{server:?}").to_lowercase();
        let ends = Ends::new(server, server, &name, &[]).await;
        let text = match server {
            Server::SqlServer2022 => "nvarchar(40)",
            _ => "varchar(40)",
        };
        for index in 0..count {
            let parent = match index {
                0 => String::new(),
                _ => format!(", parent int references {{ns}}.t{:04} (id)", index - 1),
            };
            exec(
                &ends.source,
                &ends.source_names(&format!(
                    "create table {{ns}}.t{index:04} (id int primary key, name {text}, \
                     created date{parent})"
                )),
            )
            .await;
            exec(
                &ends.source,
                &ends.source_names(&format!(
                    "insert into {{ns}}.t{index:04} (id, name) values (1, 'one'), (2, 'two')"
                )),
            )
            .await;
        }
        let engine = Engine::with_default_drivers(Settings::default());
        let started = Instant::now();
        let check = ends.check(&engine).await;
        let first = started.elapsed();
        assert!(
            check
                .tables
                .iter()
                .all(|table| table.state == TargetState::New)
        );
        let names: Vec<&str> = check
            .tables
            .iter()
            .map(|table| table.name.as_str())
            .collect();
        let copy = check.plan(&names);
        let started = Instant::now();
        let summary = engine.copy_tables(&copy).await;
        let copied = started.elapsed();
        assert!(matches!(summary.end, CopyEnd::Finished), "{summary:?}");
        let (states, failures) = states(&copy);
        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(states.len(), count);
        let started = Instant::now();
        let again = ends.check(&engine).await;
        let second = started.elapsed();
        assert!(
            again
                .tables
                .iter()
                .all(|table| table.state == TargetState::HasRows)
        );
        println!(
            "{server:?}, {count} tables: check {first:.2?} (new), copy {copied:.2?} \
             ({} pairs), check {second:.2?} (with rows)",
            summary.pairs
        );
        ends.clear().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measure, not a test"]
async fn postgres_many_tables() {
    many_tables(Server::Postgres).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measure, not a test"]
async fn mysql_many_tables() {
    many_tables(Server::MySql).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measure, not a test"]
async fn sqlite_many_tables() {
    many_tables(Server::Sqlite).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measure, not a test"]
async fn sqlserver_many_tables() {
    let _turn = SQL_SERVER.lock().await;
    many_tables(Server::SqlServer2022).await;
}
