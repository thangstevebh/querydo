//! Following a foreign key, both ways, against the databases of `docker/compose.yml` and a SQLite
//! file, and the `varchar` keys of SQL Server that a save compares the same way.

mod common;

use std::time::Duration;

use common::meta::{Server, Target, exec};
use qd_core::{Column, KeyKind, Value};
use qd_driver::Outcome;
use qd_engine::{
    Editable, EditedRow, Edits, Engine, KeyMatch, Metadata, Run, RunState, SaveError, Secrets,
    SessionHandle, SessionOptions, Settings, match_filter,
};
use qd_sql::{TableQuery, insert_statements};
use tokio::time::timeout;

const ALL: [Server; 5] = [
    Server::Postgres,
    Server::MySql,
    Server::MariaDb,
    Server::Sqlite,
    Server::SqlServer2022,
];

struct Db {
    target: Target,
    engine: Engine,
    /// Each test has its own, as tests run at once.
    namespace: String,
    session: SessionHandle,
}

impl Db {
    async fn new(server: Server, name: &str) -> Self {
        let target = Target::new(server, name);
        let namespace = format!("qd_{name}");
        let admin = target.admin().await;
        for sql in target.reset(&namespace) {
            exec(&admin, &sql).await;
        }
        admin.close().await.unwrap();
        let engine = Engine::with_default_drivers(Settings::default());
        let session = open(&engine, &target).await;
        Self {
            namespace: match server {
                Server::Sqlite => "main".to_owned(),
                _ => namespace,
            },
            target,
            engine,
            session,
        }
    }

    fn server(&self) -> Server {
        self.target.server
    }

    /// SQLite takes no namespace in a foreign key.
    fn table(&self, name: &str) -> String {
        match self.target.server {
            Server::Sqlite => name.to_owned(),
            _ => format!("{}.{name}", self.namespace),
        }
    }

    async fn exec(&self, sql: &str) {
        exec(&self.session, sql).await;
    }

    async fn insert(&self, table: &str, columns: &[&str], rows: &[Vec<Option<&str>>]) {
        let target = qd_sql::InsertTarget {
            schema: Some(self.namespace.clone()),
            table: table.to_owned(),
            columns: columns.iter().map(|&column| column.to_owned()).collect(),
        };
        let rows: Vec<Vec<Option<String>>> = rows
            .iter()
            .map(|row| row.iter().map(|cell| cell.map(str::to_owned)).collect())
            .collect();
        for insert in insert_statements(&target, &rows, self.target.kind()) {
            self.exec(&insert.sql).await;
        }
    }

    async fn metadata(&self) -> Metadata {
        let (config, secret) = self.target.config(false);
        let metadata = self.engine.metadata(&config);
        metadata.connect(&Secrets::database(secret)).await.unwrap();
        metadata
    }

    /// Every row of `table` where `filter` holds.
    async fn data(&self, namespace: &str, table: &str, filter: &str) -> Rows {
        let query = TableQuery {
            namespace: Some(namespace.to_owned()),
            relation: table.to_owned(),
            filter: filter.to_owned(),
            order: String::new(),
        };
        let run = self
            .session
            .table_data(&query)
            .await
            .unwrap_or_else(|error| panic!("{:?} {query:?}: {error}", self.server()));
        Rows::read(run, &format!("{:?} {query:?}", self.server())).await
    }

    async fn all(&self, table: &str) -> Rows {
        self.data(&self.namespace, table, "").await
    }

    async fn close(self) {
        self.session.close().await.unwrap();
    }
}

async fn open(engine: &Engine, target: &Target) -> SessionHandle {
    let (config, secret) = target.config(false);
    let options = SessionOptions {
        idle_close: None,
        confirm: false,
        manual_commit: false,
        idle_rollback: None,
    };
    engine
        .open(&config, &Secrets::database(secret), options)
        .await
        .unwrap_or_else(|error| panic!("{:?}: {error}", target.server))
}

struct Rows {
    columns: Vec<Column>,
    rows: Vec<Vec<Value>>,
}

impl Rows {
    async fn read(mut run: Run, what: &str) -> Self {
        run.load_all();
        let status = timeout(Duration::from_secs(30), run.finished())
            .await
            .unwrap_or_else(|_| panic!("{what} did not end"));
        assert_eq!(status.state, RunState::Done, "{what}");
        let Some(Outcome::Rows { columns }) = status.outcome else {
            panic!("{what}: no rows");
        };
        let rows = run.buffer().rows(0..run.buffer().len());
        Self {
            columns,
            rows: rows.iter().map(|row| row.to_vec()).collect(),
        }
    }

    fn position(&self, name: &str) -> usize {
        self.columns
            .iter()
            .position(|column| column.name == name)
            .unwrap_or_else(|| panic!("no column {name}"))
    }

    /// The numbers in column `name`, sorted.
    fn ids(&self, name: &str) -> Vec<i64> {
        let at = self.position(name);
        let mut ids: Vec<i64> = self
            .rows
            .iter()
            .map(|row| match row[at] {
                Value::Int(id) => id,
                ref other => panic!("{other:?}"),
            })
            .collect();
        ids.sort_unstable();
        ids
    }

    /// What finds, by the columns `to`, the rows that match the columns `from` of row `index`.
    fn filter(&self, index: usize, from: &[String], to: &[String], db: &Db) -> Option<String> {
        assert_eq!(from.len(), to.len());
        let key: Vec<KeyMatch<'_>> = from
            .iter()
            .zip(to)
            .map(|(from, to)| {
                let at = self.position(from);
                KeyMatch {
                    column: to,
                    type_name: &self.columns[at].type_name,
                    value: &self.rows[index][at],
                }
            })
            .collect();
        match_filter(&key, db.target.kind())
    }
}

/// The text of every key column made of text.
const TEXTS: [&str; 11] = [
    "A-1",
    "",
    "it's",
    "50%_[x]*",
    "c:\\x",
    "a\\\nb",
    "line\r\nnext",
    "'; drop table t; --",
    "NULL",
    " lead",
    "café",
];

fn strings(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

/// `children (region, code)` points at `parents`, `children (boss)` at `children`.
async fn family(db: &Db) {
    let (parents, children) = (db.table("parents"), db.table("children"));
    db.exec(&format!(
        "create table {parents} (n int not null, region varchar(20) not null, \
         code varchar(20) not null, primary key (region, code))"
    ))
    .await;
    db.exec(&format!(
        "create table {children} (id int primary key, region varchar(20), code varchar(20), \
         boss int, \
         constraint children_parents foreign key (region, code) \
           references {parents} (region, code), \
         constraint children_boss foreign key (boss) references {children} (id))"
    ))
    .await;
    let numbers: Vec<String> = (0..TEXTS.len()).map(|n| n.to_string()).collect();
    let mut parents = Vec::new();
    let mut children = vec![
        vec![Some("1000"), Some("EU"), None, None],
        vec![Some("1001"), None, Some("A-1"), None],
        vec![Some("1002"), None, None, None],
    ];
    let ids: Vec<String> = (0..4 * TEXTS.len()).map(|id| id.to_string()).collect();
    for (at, (n, text)) in numbers.iter().zip(TEXTS).enumerate() {
        // The same code in two regions, so half a key is not enough.
        parents.push(vec![Some(n.as_str()), Some("EU"), Some(text)]);
        parents.push(vec![Some(n.as_str()), Some(text), Some("A-1")]);
        for (k, (region, code)) in [("EU", text), ("EU", text), (text, "A-1")]
            .into_iter()
            .enumerate()
        {
            let boss = (at > 0).then_some("0");
            children.push(vec![
                Some(ids[4 * at + k].as_str()),
                Some(region),
                Some(code),
                boss,
            ]);
        }
    }
    children.sort_by_key(|row| row[3].is_some());
    db.insert("parents", &["n", "region", "code"], &parents)
        .await;
    db.insert("children", &["id", "region", "code", "boss"], &children)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_is_followed_both_ways() {
    for server in ALL {
        let db = Db::new(server, "follow_keys").await;
        family(&db).await;
        let metadata = db.metadata().await;
        let ns = db.namespace.as_str();
        let parents = db.all("parents").await;
        let children = db.all("children").await;
        assert_eq!(parents.rows.len(), 2 * TEXTS.len(), "{server:?}");
        assert_eq!(children.rows.len(), 3 * TEXTS.len() + 3, "{server:?}");
        let cells = |rows: &Rows, index: usize, names: &[String]| -> Vec<Value> {
            names
                .iter()
                .map(|name| rows.rows[index][rows.position(name)].clone())
                .collect()
        };

        let details = metadata.details(ns, "children").await.unwrap().unwrap();
        let mut followed = 0;
        for key in &details.keys {
            let KeyKind::Foreign {
                namespace,
                relation,
                columns: to,
                ..
            } = &key.kind
            else {
                continue;
            };
            for child in 0..children.rows.len() {
                let value = cells(&children, child, &key.columns);
                let filter = children.filter(child, &key.columns, to, &db);
                if value.contains(&Value::Null) {
                    assert_eq!(filter, None, "{server:?}: {value:?}");
                    continue;
                }
                let filter = filter.unwrap();
                let found = db.data(namespace, relation, &filter).await;
                assert_eq!(found.rows.len(), 1, "{server:?}: {filter}");
                assert_eq!(cells(&found, 0, to), value, "{server:?}: {filter}");
                followed += 1;
            }
        }
        // Every child but the three with a `NULL` has a parent; all but the first three a boss.
        let count = 3 * TEXTS.len();
        assert_eq!(followed, count + (count - 3), "{server:?}");

        let references = metadata.references(ns, "parents").await.unwrap().unwrap();
        let references = references.iter().collect::<Vec<_>>();
        assert_eq!(references.len(), 1, "{server:?}");
        let reference = references[0];
        for parent in 0..parents.rows.len() {
            let value = cells(&parents, parent, &reference.referenced);
            let filter = parents
                .filter(parent, &reference.referenced, &reference.columns, &db)
                .unwrap();
            let found = db
                .data(&reference.namespace, &reference.relation, &filter)
                .await;
            let at = children.position("id");
            let mut expected: Vec<i64> = (0..children.rows.len())
                .filter(|&child| cells(&children, child, &reference.columns) == value)
                .map(|child| match children.rows[child][at] {
                    Value::Int(id) => id,
                    ref other => panic!("{other:?}"),
                })
                .collect();
            expected.sort_unstable();
            assert!(!expected.is_empty(), "{server:?}: {filter}");
            assert_eq!(found.ids("id"), expected, "{server:?}: {filter}");
        }
        metadata.close().await.unwrap();
        db.close().await;
    }
}

/// `(type, values as SQL)`; `TEXT` stands for every text of [`TEXTS`].
const TEXT: &[&str] = &[];

fn key_types(server: Server) -> Vec<(&'static str, &'static [&'static str])> {
    match server {
        Server::Postgres => vec![
            ("smallint", &["-32768", "0", "7"]),
            (
                "bigint",
                &[
                    "9223372036854775807",
                    "9223372036854775806",
                    "-9223372036854775808",
                ],
            ),
            (
                "numeric",
                &[
                    "0.1",
                    "12345678901234567890.1",
                    "12345678901234567890.2",
                    "'NaN'",
                ],
            ),
            (
                "real",
                &["0.1", "3.4028235e38", "1e-45", "-2.5", "'Infinity'"],
            ),
            (
                "double precision",
                &["0.1", "1e308", "1e-05", "16777217", "'-Infinity'", "'NaN'"],
            ),
            ("oid", &["42", "4294967295"]),
            ("boolean", &["true", "false"]),
            ("text", TEXT),
            ("varchar(40)", TEXT),
            ("char(5)", &["'ab'", "'é'", "''"]),
            (
                "uuid",
                &[
                    "'6f9619ff-8b86-d011-b42d-00c04fc964ff'",
                    "'00000000-0000-0000-0000-000000000000'",
                ],
            ),
            ("date", &["'2024-01-02'", "'infinity'", "'0044-03-15 BC'"]),
            (
                "timestamp",
                &[
                    "'2024-01-02 10:00:00.123456'",
                    "'2024-01-02 10:00:00.123457'",
                ],
            ),
            (
                "timestamptz",
                &["'2024-01-02 10:00:00.123456+07'", "'-infinity'"],
            ),
            ("time", &["'10:00:00.5'", "'24:00:00'"]),
            ("interval", &["'1 day 02:03:04'", "'-3 mons'"]),
            ("bytea", &["'\\x00ff5c27'", "''"]),
            ("inet", &["'10.0.0.1'", "'10.0.0.0/8'"]),
            ("money", &["'12.50'", "'-1'"]),
            ("int[]", &["'{1,2}'", "'{}'"]),
            ("jsonb", &["'{\"a\": 1}'", "'null'"]),
            ("bit(4)", &["B'1010'", "B'0000'"]),
        ],
        Server::MySql | Server::MariaDb => vec![
            ("tinyint", &["-128", "0", "7"]),
            ("bigint", &["9223372036854775807", "9223372036854775806"]),
            (
                "bigint unsigned",
                &["18446744073709551615", "18446744073709551614"],
            ),
            (
                "decimal(40, 10)",
                &[
                    "12345678901234567890.1234567890",
                    "12345678901234567890.1234567891",
                    "-0.5",
                ],
            ),
            ("double", &["0.1", "1e308", "1e-05", "16777217"]),
            ("float", &["0.1", "1e-05", "16777216"]),
            ("year", &["'0000'", "'2000'", "'2024'"]),
            ("varchar(40)", TEXT),
            ("char(5)", &["'ab'", "'é'", "''"]),
            ("binary(3)", &["X'00FF5C'", "X'000000'"]),
            ("varbinary(8)", &["X'00FF5C27'", "''"]),
            ("date", &["'2024-01-02'", "'9999-12-31'"]),
            (
                "datetime(6)",
                &[
                    "'2024-01-02 10:00:00.123456'",
                    "'2024-01-02 10:00:00.123457'",
                ],
            ),
            ("timestamp(3)", &["'2024-01-02 10:00:00.123'"]),
            ("time", &["'-12:00:00'", "'838:59:59'"]),
            ("bit(4)", &["b'0101'", "b'0000'"]),
            ("enum('a', 'it''s')", &["'a'", "'it''s'"]),
        ],
        Server::Sqlite => vec![
            (
                "integer",
                &["9223372036854775807", "9223372036854775806", "-1"],
            ),
            ("real", &["0.1", "1e-05", "9e999", "-9e999"]),
            ("text", TEXT),
            ("varchar(40)", TEXT),
            ("blob", &["x'00ff5c27'", "x''", "'text'"]),
            ("numeric", &["1", "1.5", "'abc'"]),
            ("", &["1", "'1'", "1.5", "x'31'"]),
        ],
        Server::SqlServer2022 => vec![
            ("tinyint", &["0", "255"]),
            ("bigint", &["9223372036854775807", "9223372036854775806"]),
            (
                "decimal(38, 10)",
                &[
                    "12345678901234567890.1234567890",
                    "12345678901234567890.1234567891",
                    "-0.5",
                ],
            ),
            ("real", &["0.1", "3.4028235e38", "1e-05"]),
            ("float", &["0.1", "1e300", "1e-05", "16777217"]),
            ("money", &["12.5", "-0.0001", "922337203685477.5807"]),
            ("bit", &["0", "1"]),
            ("varchar(40)", TEXT),
            ("nvarchar(40)", TEXT),
            ("char(40)", TEXT),
            ("nchar(40)", TEXT),
            (
                "varchar(40) collate Japanese_CI_AS",
                &["N'日本'", "'??'", "'?'", "'ABC'", "N'ア'"],
            ),
            (
                "varchar(40) collate Latin1_General_100_CI_AS_SC_UTF8",
                &["N'日本 😀'", "'?? ??'", "'ABC'", "N'café'"],
            ),
            (
                "varchar(40) collate Latin1_General_BIN2",
                &["'abc'", "'ABC'", "'Abc'"],
            ),
            ("nvarchar(40) collate Japanese_CI_AS", &["N'日本'", "N'??'"]),
            (
                "uniqueidentifier",
                &[
                    "'6F9619FF-8B86-D011-B42D-00C04FC964FF'",
                    "'00000000-0000-0000-0000-000000000000'",
                ],
            ),
            ("date", &["'2024-01-02'", "'0001-01-01'"]),
            (
                "datetime",
                &["'2024-01-02T10:00:00.123'", "'2024-01-02T10:00:00.127'"],
            ),
            ("smalldatetime", &["'2024-01-02T10:00:00'"]),
            (
                "datetime2(7)",
                &[
                    "'2024-01-02 10:00:00.1234567'",
                    "'2024-01-02 10:00:00.1234568'",
                ],
            ),
            (
                "datetimeoffset(7)",
                &["'2024-01-02 10:00:00.1234567 +07:00'"],
            ),
            ("time(7)", &["'10:00:00.1234567'", "'00:00:00'"]),
            ("varbinary(8)", &["0x00FF5C27", "0x"]),
            ("binary(3)", &["0x00FF5C", "0x000000"]),
            ("hierarchyid", &["'/1/'", "'/1/2/'"]),
        ],
    }
}

/// Each value of each type, as the grid holds it, finds its own row and no other.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_of_any_type_finds_its_row() {
    for server in ALL {
        let db = Db::new(server, "follow_types").await;
        let k = strings(&["k"]);
        for (index, (ty, values)) in key_types(server).into_iter().enumerate() {
            let values: Vec<String> = if values.is_empty() {
                let kind = db.target.kind();
                TEXTS.map(|text| qd_sql::value_literal(text, kind)).to_vec()
            } else {
                strings(values)
            };
            let name = format!("t{index}");
            let table = db.table(&name);
            db.exec(&format!(
                "create table {table} (n int, k {ty} not null primary key)"
            ))
            .await;
            for (n, value) in values.iter().enumerate() {
                db.exec(&format!("insert into {table} values ({n}, {value})"))
                    .await;
            }
            let rows = db.all(&name).await;
            assert_eq!(rows.rows.len(), values.len(), "{server:?} {ty}");
            for row in 0..rows.rows.len() {
                let filter = rows.filter(row, &k, &k, &db).unwrap();
                let found = db.data(&db.namespace, &name, &filter).await;
                let n = |rows: &Rows, row: usize| rows.rows[row][0].clone();
                assert_eq!(found.rows.len(), 1, "{server:?} {ty}: {filter}");
                assert_eq!(n(&found, 0), n(&rows, row), "{server:?} {ty}: {filter}");
            }
        }
        db.close().await;
    }
}

/// Sets `column` of the row where `key` is `value` to `new`, as the grid saves it.
async fn save(
    db: &Db,
    metadata: &Metadata,
    table: &str,
    key: (&str, &str),
    change: (&str, &str),
) -> Result<(), SaveError> {
    let sql = format!("select * from {}", db.table(table));
    let run = db.session.run(&sql).await.unwrap();
    let rows = Rows::read(run, &sql).await;
    let Editable::Yes(target) = metadata.editable(&rows.columns, &sql).await.unwrap() else {
        panic!("{sql}: not editable");
    };
    let at = rows.position(key.0);
    let row = rows
        .rows
        .iter()
        .position(|row| row[at] == Value::Text(key.1.to_owned()))
        .unwrap_or_else(|| panic!("no row {key:?}"));
    let edits = Edits {
        target,
        rows: vec![EditedRow {
            row,
            values: rows.rows[row].clone(),
            cells: vec![(rows.position(change.0), Some(change.1.to_owned()))],
        }],
        columns: rows.columns,
        inserted: Vec::new(),
        deleted: Vec::new(),
        filter: None,
    };
    let plan = db.session.prepare_save(&edits).unwrap();
    db.session.save(plan).await.map(|_| ())
}

/// A `varchar` whose code page is not the database's: `日本` written without `N` would be `??`, which
/// is another row.
#[tokio::test(flavor = "multi_thread")]
async fn sqlserver_saves_the_row_of_a_varchar_key() {
    let db = Db::new(Server::SqlServer2022, "follow_save").await;
    let table = db.table("words");
    let codes = ["日本", "??", "?", "ABC", "it's", "ｱ"];
    db.exec(&format!(
        "create table {table} (code varchar(20) collate Japanese_CI_AS primary key, n int)"
    ))
    .await;
    for code in codes {
        db.exec(&format!(
            "insert into {table} values ({}, 0)",
            qd_sql::value_literal(code, db.target.kind())
        ))
        .await;
    }
    let metadata = db.metadata().await;
    for (index, code) in codes.iter().enumerate() {
        let new = (index + 1).to_string();
        save(&db, &metadata, "words", ("code", code), ("n", &new))
            .await
            .unwrap_or_else(|error| panic!("{code}: {error}"));
        let rows = db.all("words").await;
        let saved: Vec<i64> = codes
            .iter()
            .map(|code| {
                let row = rows
                    .rows
                    .iter()
                    .find(|row| row[0] == Value::Text((*code).to_owned()));
                match row.unwrap()[1] {
                    Value::Int(n) => n,
                    ref other => panic!("{other:?}"),
                }
            })
            .collect();
        let expected: Vec<i64> = (0..codes.len() as i64)
            .map(|at| if at <= index as i64 { at + 1 } else { 0 })
            .collect();
        assert_eq!(saved, expected, "{code}");
    }

    // A key typed over is read back by its new text.
    for (old, new) in [("ABC", "ABD"), ("日本", "日本語"), ("ABD", "漢")] {
        save(&db, &metadata, "words", ("code", old), ("code", new))
            .await
            .unwrap_or_else(|error| panic!("{old} to {new}: {error}"));
    }
    metadata.close().await.unwrap();
    db.close().await;
}

/// While another session holds one row of 20,000, a key of another row is followed and saved.
/// Reading every row would wait for that one.
#[tokio::test(flavor = "multi_thread")]
async fn sqlserver_reads_one_row_for_a_varchar_key() {
    let db = Db::new(Server::SqlServer2022, "follow_seek").await;
    let table = db.table("codes");
    db.exec(&format!(
        "create table {table} (code varchar(20) collate SQL_Latin1_General_CP1_CI_AS primary key, \
         n int, pad char(200) not null default 'x')"
    ))
    .await;
    db.exec(&format!(
        "insert into {table} (code, n) select top 20000 'C' + right('00000' + \
         cast(row_number() over (order by (select 1)) as varchar(10)), 5), 0 \
         from sys.all_columns a cross join sys.all_columns b"
    ))
    .await;
    let metadata = db.metadata().await;
    let sql = format!("select code, n from {table} where code in ('C15000', 'C15001')");
    let run = db.session.run(&sql).await.unwrap();
    let rows = Rows::read(run, &sql).await;
    let Editable::Yes(target) = metadata.editable(&rows.columns, &sql).await.unwrap() else {
        panic!("{sql}: not editable");
    };
    let edits = Edits {
        target,
        rows: vec![EditedRow {
            row: 0,
            values: rows.rows[0].clone(),
            cells: vec![(1, Some("7".to_owned()))],
        }],
        columns: rows.columns.clone(),
        inserted: Vec::new(),
        deleted: Vec::new(),
        filter: None,
    };

    let other = open(&db.engine, &db.target).await;
    exec(&other, "begin transaction").await;
    exec(
        &other,
        &format!("update {table} set n = 1 where code = 'C00001'"),
    )
    .await;

    db.exec("set lock_timeout 500").await;
    let mut scan = db
        .session
        .run(&format!("select n from {table} where code = N'C15000'"))
        .await
        .unwrap();
    assert_ne!(
        scan.finished().await.state,
        RunState::Done,
        "a key as N'…' reads every row"
    );
    let plan = db.session.prepare_save(&edits).unwrap();
    db.session.save(plan).await.unwrap();
    let k = strings(&["code"]);
    let filter = rows.filter(1, &k, &k, &db).unwrap();
    let found = db.data(&db.namespace, "codes", &filter).await;
    assert_eq!(found.rows.len(), 1, "{filter}");

    other.rollback().await.unwrap();
    other.close().await.unwrap();
    metadata.close().await.unwrap();
    db.close().await;
}
