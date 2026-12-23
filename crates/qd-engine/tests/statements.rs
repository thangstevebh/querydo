//! Every statement the engine sends to each database, and what it makes of their types and errors,
//! against the fake driver. Each database has its record in `tests/statements/`; moving code must
//! not change one character of it.
//!
//! `QD_RECORD=1 cargo test -p qd-engine --test statements` writes the records again: only for a
//! change that means to send something else, with the difference read in the commit.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qd_core::{
    AutoKind, Column, ColumnInfo, ColumnOrigin, ConnectionConfig, DbError, DbKind, EXACT_FLOATS,
    Generated, Namespace, OtherValue, Relation, RelationColumn, RelationDetails, RelationKind, Row,
    Value,
};
#[cfg(all(
    feature = "postgres",
    feature = "mysql",
    feature = "sqlite",
    feature = "sqlserver"
))]
use qd_driver::Driver;
use qd_driver::testing::{
    FakeAnswer, FakeCatalog, FakeDriver, FakeNamespace, FakeRelation, FakeServer,
};
use qd_driver::{AfterRows, AfterRowsKind, KeyScript, SharedObject, TableScript};
use qd_engine::{
    ColumnEdit, CopySide, CopyWay, DeletedRow, EditTarget, Editable, EditedRow, Edits, Engine,
    ImportProgress, InsertColumn, InsertTarget, KeyColumn, KeyType, NewRow, RowSource, Secrets,
    SessionHandle, SessionOptions, Settings, SourceBatch, SourceError,
};
use qd_sql::TableQuery;
use tokio::sync::watch;
use tokio::time::timeout;

const MINUTE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
struct Product {
    name: &'static str,
    kind: DbKind,
    product: &'static str,
}

const PRODUCTS: [Product; 5] = [
    Product {
        name: "postgres",
        kind: DbKind::Postgres,
        product: "PostgreSQL",
    },
    Product {
        name: "mysql",
        kind: DbKind::MySql,
        product: "MySQL",
    },
    Product {
        name: "mariadb",
        kind: DbKind::MySql,
        product: "MariaDB",
    },
    Product {
        name: "sqlite",
        kind: DbKind::Sqlite,
        product: "SQLite",
    },
    Product {
        name: "sqlserver",
        kind: DbKind::SqlServer,
        product: "SQL Server",
    },
];

/// The text of one database's file.
#[derive(Default)]
struct Record(String);

impl Record {
    fn title(&mut self, title: &str) {
        if !self.0.is_empty() {
            self.0.push('\n');
        }
        let _ = writeln!(self.0, "# {title}");
    }

    fn line(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.0, "{}", line.as_ref().replace('\n', "\n    "));
    }

    fn lines(&mut self, what: &str, lines: &[String]) {
        self.line(format!("{what}:"));
        for line in lines {
            self.line(format!("  {line}"));
        }
    }
}

struct Fake {
    engine: Engine,
    config: ConnectionConfig,
    server: Arc<FakeServer>,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Start {
    #[default]
    Auto,
    Manual,
    Open,
}

const STARTS: [(Start, &str); 3] = [
    (Start::Auto, "auto commit"),
    (Start::Manual, "manual commit"),
    (Start::Open, "a transaction open"),
];

impl Product {
    fn fake(self) -> Fake {
        self.fake_with(Settings::default())
    }

    fn fake_with(self, settings: Settings) -> Fake {
        let driver = FakeDriver::new(self.kind);
        let server = driver.server();
        Fake {
            engine: Engine::new(vec![Box::new(driver)], settings),
            config: self.config(),
            server,
        }
    }

    fn config(self) -> ConnectionConfig {
        let mut config = ConnectionConfig::new(self.kind);
        config
            .options
            .insert("fake.product".to_owned(), self.product.to_owned());
        config
    }

    fn begin(self) -> &'static str {
        match self.kind {
            DbKind::SqlServer => "begin transaction",
            _ => "begin",
        }
    }
}

impl Fake {
    async fn session(&self, manual_commit: bool) -> SessionHandle {
        let options = SessionOptions {
            idle_close: None,
            confirm: false,
            manual_commit,
            idle_rollback: Some(10 * MINUTE),
        };
        self.engine
            .open(&self.config, &Secrets::default(), options)
            .await
            .unwrap()
    }

    /// A session where a save starts as `start` says.
    async fn started(&self, product: Product, start: Start) -> SessionHandle {
        let session = self.session(start == Start::Manual).await;
        if start == Start::Open {
            finish(&session, product.begin()).await;
            finish(&session, "update 1").await;
        }
        session
    }

    /// What the server ran, without the introspector's reads.
    fn sent(&self) -> Vec<String> {
        self.server
            .executed()
            .into_iter()
            .filter(|sql| !sql.starts_with("meta "))
            .collect()
    }
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    timeout(24 * 60 * MINUTE, future)
        .await
        .expect("waited a day on the paused clock")
}

async fn finish(session: &SessionHandle, sql: &str) -> String {
    let mut run = match session.run(sql).await {
        Ok(run) => run,
        Err(error) => return format!("{error:?}"),
    };
    run.load_all();
    format!("{:?}", within(run.finished()).await.state)
}

fn column(name: &str, type_name: &str) -> Column {
    Column {
        name: name.to_owned(),
        type_name: type_name.to_owned(),
        nullable: Some(true),
        origin: None,
    }
}

fn error(code: &str) -> DbError {
    DbError {
        code: Some(code.to_owned()),
        message: format!("refused with {code}"),
        detail: None,
        hint: None,
        position: None,
    }
}

fn rows(columns: &[(&str, &str)], rows: Vec<Row>) -> FakeAnswer {
    FakeAnswer::Rows {
        columns: columns.iter().map(|(n, t)| column(n, t)).collect(),
        rows,
    }
}

fn text(text: &str) -> Value {
    Value::Text(text.to_owned())
}

/// `orders (id, status)`, keyed on `id`, which the server numbers.
fn orders() -> Edits {
    let editable = |name: &str| ColumnEdit::Editable {
        column: name.to_owned(),
    };
    Edits {
        target: EditTarget {
            namespace: "app".to_owned(),
            table: "orders".to_owned(),
            columns: vec![editable("id"), editable("status")],
            key: vec![KeyColumn {
                index: 0,
                column: "id".to_owned(),
            }],
            insert: vec![
                InsertColumn::Auto {
                    column: "id".to_owned(),
                    typed: true,
                },
                InsertColumn::Value {
                    column: "status".to_owned(),
                },
            ],
            required: Vec::new(),
            key_types: vec![KeyType {
                type_name: "bigint".to_owned(),
                collation: None,
            }],
        },
        columns: vec![column("id", "bigint"), column("status", "varchar")],
        rows: Vec::new(),
        inserted: Vec::new(),
        deleted: Vec::new(),
        filter: None,
    }
}

fn updated(count: i64) -> Edits {
    let mut edits = orders();
    edits.rows = (0..count)
        .map(|n| EditedRow {
            row: n as usize,
            values: vec![Value::Int(n + 1), text("new")],
            cells: vec![(1, Some("paid".to_owned()))],
        })
        .collect();
    edits
}

fn deleted(count: i64) -> Edits {
    let mut edits = orders();
    edits.deleted = (0..count)
        .map(|n| DeletedRow {
            row: n as usize,
            values: vec![Value::Int(n + 1), text("new")],
        })
        .collect();
    edits
}

fn inserted() -> Edits {
    let mut edits = orders();
    edits.inserted = vec![
        NewRow {
            cells: vec![(1, Some("new".to_owned()))],
        },
        NewRow {
            cells: vec![(0, Some("7".to_owned())), (1, None)],
        },
        NewRow::default(),
    ];
    edits.filter = Some("status = 'new'".to_owned());
    edits
}

async fn save(record: &mut Record, fake: &Fake, session: &SessionHandle, edits: &Edits) {
    let plan = session.prepare_save(edits).unwrap();
    record.lines("preview", &plan.statements());
    let before = fake.sent().len();
    let end = match within(session.save(plan)).await {
        Ok(saved) => format!("{saved:?}"),
        Err(error) => error.to_string(),
    };
    record.lines("sent", &fake.sent()[before..]);
    record.line(format!("saved: {end}"));
}

async fn transactions(record: &mut Record, product: Product) {
    record.title("Manual commit, on from the start");
    let fake = product.fake();
    for prefix in ["set transaction isolation", "set nocount"] {
        fake.server.answer(prefix, FakeAnswer::Affected(0));
    }
    let session = fake.session(true).await;
    finish(&session, "select 1").await;
    session.commit().await.unwrap();
    finish(&session, "set transaction isolation level repeatable read").await;
    session.rollback().await.unwrap();
    finish(&session, "savepoint a").await;
    finish(&session, "update 1").await;
    session.rollback().await.unwrap();
    record.lines("sent", &fake.sent());

    record.title("Manual commit, turned on, then off");
    let fake = product.fake();
    let session = fake.session(false).await;
    finish(&session, "update 1").await;
    session.set_manual_commit(true).await.unwrap();
    finish(&session, "update 2").await;
    session.commit().await.unwrap();
    session.set_manual_commit(false).await.unwrap();
    finish(&session, "update 3").await;
    record.lines("sent", &fake.sent());

    record.title("Rolled back after ten idle minutes");
    let fake = product.fake();
    let session = fake.session(true).await;
    finish(&session, "update 1").await;
    tokio::time::sleep(11 * MINUTE).await;
    record.lines("sent", &fake.sent());
    record.line(format!("{:?}", session.transaction().borrow().ended));
}

async fn table_data(record: &mut Record, product: Product) {
    for (start, name) in STARTS {
        record.title(&format!("Table data, {name}"));
        let fake = product.fake();
        fake.server.answer(
            "select * from",
            rows(&[("n", "int8")], vec![vec![Value::Int(1)]]),
        );
        let session = fake.started(product, start).await;
        let query = TableQuery {
            namespace: Some("app".to_owned()),
            relation: "orders".to_owned(),
            filter: "status = 'new'".to_owned(),
            order: "id desc".to_owned(),
        };
        let mut run = session.table_data(&query).await.unwrap();
        run.load_all();
        let state = within(run.finished()).await.state;
        record.lines("sent", &fake.sent());
        record.line(format!("{state:?}"));
    }
}

async fn saves(record: &mut Record, product: Product) {
    for (start, name) in STARTS {
        record.title(&format!("Two edited rows, {name}"));
        let fake = product.fake();
        fake.server.answer("update [", FakeAnswer::Affected(1));
        fake.server.answer("update `", FakeAnswer::Affected(1));
        fake.server.answer("update \"", FakeAnswer::Affected(1));
        fake.server.answer(
            "select",
            rows(&[("status", "varchar")], vec![vec![text("paid")]]),
        );
        let session = fake.started(product, start).await;
        save(record, &fake, &session, &updated(2)).await;

        record.title(&format!("An edited row that changed, {name}"));
        let fake = product.fake();
        for quote in ["[", "`", "\""] {
            fake.server
                .answer(&format!("update {quote}"), FakeAnswer::Affected(0));
        }
        let session = fake.started(product, start).await;
        save(record, &fake, &session, &updated(1)).await;

        record.title(&format!("Two deleted rows, {name}"));
        let fake = product.fake();
        let found = |count: i64| {
            rows(
                &[("id", "bigint"), ("status", "varchar")],
                (1..=count)
                    .map(|n| vec![Value::Int(n), text("new")])
                    .collect(),
            )
        };
        fake.server.answer("select", found(2));
        fake.server.answer("delete from", FakeAnswer::Affected(2));
        let session = fake.started(product, start).await;
        save(record, &fake, &session, &deleted(2)).await;

        record.title(&format!("Four deleted rows the server refuses, {name}"));
        let fake = product.fake();
        fake.server.answer("select", found(4));
        fake.server
            .answer("delete from", FakeAnswer::Error(error("23503")));
        let session = fake.started(product, start).await;
        save(record, &fake, &session, &deleted(4)).await;

        record.title(&format!("Three new rows, {name}"));
        let fake = product.fake();
        let key = rows(&[("id", "bigint")], vec![vec![Value::Int(7)]]);
        let stored = rows(
            &[("id", "bigint"), ("status", "varchar"), ("case", "int4")],
            vec![vec![Value::Int(7), text("new"), Value::Int(1)]],
        );
        fake.server.answer("insert into", key);
        fake.server.answer("select", stored.clone());
        fake.server.answer("set nocount on", stored);
        let session = fake.started(product, start).await;
        save(record, &fake, &session, &inserted()).await;
    }
}

/// A value of each type the engine treats on its own on some database, and what is typed over it.
fn typed() -> Vec<(&'static str, Value, Option<&'static str>)> {
    let other = |type_name: &str, text: &str| {
        Value::Other(Box::new(OtherValue {
            type_name: type_name.to_owned(),
            text: text.to_owned(),
        }))
    };
    vec![
        ("int8", Value::Int(5), Some("6")),
        ("int8", Value::Null, Some("6")),
        ("bigint unsigned", Value::UInt(u64::MAX), None),
        ("numeric", Value::Decimal("1.50".to_owned()), Some("1.5")),
        ("text", text("it's a \\ path"), Some("c:\\new\n")),
        ("text", Value::Bool(true), Some("false")),
        ("json", Value::Json("{\"a\": 1}".to_owned()), Some("[]")),
        ("uuid", Value::Uuid("7f".to_owned()), Some("80")),
        ("float", Value::Float32(0.1), Some("0.2")),
        ("float", Value::Float32(3.4e38), Some("1e+30")),
        ("float(7,4)", Value::Float32(-0.0), Some("0")),
        ("FLOAT", Value::Float64(1e300), Some("Infinity")),
        ("real", Value::Float64(f64::INFINITY), Some("-Infinity")),
        ("REAL", Value::Float64(f64::NEG_INFINITY), Some("Infinity")),
        ("double", Value::Float64(f64::NAN), Some("NaN")),
        ("INTEGER", Value::Int(1), Some("Infinity")),
        ("VARCHAR(40)", text("Infinity"), Some("-Infinity")),
        ("", Value::Float64(1.5), Some("Infinity")),
        ("year", Value::Int(0), Some("0")),
        ("YEAR", Value::UInt(70), Some("00")),
        ("year", Value::UInt(2026), Some("0000")),
        ("bytea", Value::Bytes(vec![0, 0xAB]), Some("x")),
        ("hierarchyid", other("hierarchyid", "0x5AC0"), Some("/1/")),
        ("dbo.point", other("dbo.point", "0x5A"), Some("x")),
        ("geography", other("geography", "no hex"), Some("x")),
        ("inet", other("inet", "0x10"), Some("::1")),
    ]
}

/// One column a type, each the key of a table of its own.
fn types(record: &mut Record, session: &SessionHandle) {
    for (type_name, old, new) in typed() {
        let mut edits = orders();
        edits.target.insert.clear();
        edits.columns = vec![column("key", type_name), column("cell", type_name)];
        edits.target.columns = ["key", "cell"]
            .map(|name| ColumnEdit::Editable {
                column: name.to_owned(),
            })
            .to_vec();
        edits.target.key[0].column = "key".to_owned();
        edits.target.key_types[0].type_name = type_name.to_owned();
        edits.rows = vec![EditedRow {
            row: 0,
            values: vec![old.clone(), old.clone()],
            cells: vec![(1, new.map(str::to_owned))],
        }];
        edits.deleted = vec![DeletedRow {
            row: 1,
            values: vec![text("other"), old],
        }];
        edits.inserted = vec![NewRow {
            cells: vec![(1, new.map(str::to_owned))],
        }];
        let plan = session.prepare_save(&edits).unwrap();
        record.lines(&format!("{type_name:?}"), &plan.statements());
    }
}

async fn typed_values(record: &mut Record, product: Product) {
    record.title("Values by type");
    let fake = product.fake();
    types(record, &fake.session(false).await);
    if product.kind.capabilities().exact_floats_option {
        record.title("Values by type, exact_floats off");
        let mut fake = product.fake();
        fake.config
            .options
            .insert(EXACT_FLOATS.to_owned(), "off".to_owned());
        types(record, &fake.session(false).await);
    }
}

fn info(name: &str, type_name: &str) -> ColumnInfo {
    ColumnInfo {
        name: name.to_owned(),
        type_name: type_name.to_owned(),
        nullable: false,
        ..ColumnInfo::default()
    }
}

fn relation(name: &str, kind: RelationKind, columns: Vec<ColumnInfo>) -> FakeRelation {
    FakeRelation::new(
        Relation {
            name: name.to_owned(),
            kind,
            comment: None,
        },
        RelationDetails {
            columns,
            ..RelationDetails::default()
        },
    )
}

fn namespace(name: &str, relations: Vec<FakeRelation>) -> FakeNamespace {
    FakeNamespace {
        namespace: Namespace {
            name: name.to_owned(),
            is_default: name == "app",
        },
        relations,
    }
}

/// The column of `orders` behind each result column, given to the engine the way the database
/// gives it: with the column, or on SQL Server when asked about the statement.
fn traced(fake: &Fake, columns: &[(&str, &str)]) -> Vec<Column> {
    let origins = columns
        .iter()
        .map(|(name, _)| {
            Some(RelationColumn {
                namespace: "app".to_owned(),
                relation: "orders".to_owned(),
                kind: RelationKind::Table,
                column: (*name).to_owned(),
            })
        })
        .collect();
    fake.server.set_query_origins(origins);
    columns
        .iter()
        .map(|(name, type_name)| Column {
            origin: Some(ColumnOrigin::Named {
                namespace: "app".to_owned(),
                relation: "orders".to_owned(),
                column: (*name).to_owned(),
            }),
            ..column(name, type_name)
        })
        .collect()
}

async fn editable(record: &mut Record, product: Product) {
    const TYPES: [&str; 28] = [
        "int8",
        "text",
        "bytea",
        "bit",
        "geometry",
        "binary",
        "varbinary",
        "tinyblob",
        "blob",
        "mediumblob",
        "longblob",
        "vector",
        "BLOB",
        "MyBlob",
        "image",
        "binary(8)",
        "varbinary(max)",
        "varbinary(16)",
        "hierarchyid",
        "geography",
        "dbo.point",
        "sql_variant",
        "timestamp",
        "rowversion",
        "year",
        "xml",
        "json",
        "nvarchar(40)",
    ];
    record.title("Columns that can be edited");
    let fake = product.fake();
    let auto = |name: &str, auto: AutoKind| ColumnInfo {
        auto: Some(auto),
        ..info(name, "bigint")
    };
    let names: Vec<String> = (0..TYPES.len()).map(|at| format!("c{at}")).collect();
    let mut table = vec![ColumnInfo {
        primary_key: true,
        collation: Some("C".to_owned()),
        ..auto("id", AutoKind::Identity { always: true })
    }];
    table.extend(names.iter().zip(TYPES).map(|(name, t)| info(name, t)));
    table.extend([
        auto("by_default", AutoKind::Identity { always: false }),
        auto("serial", AutoKind::Serial),
        auto("auto_increment", AutoKind::AutoIncrement),
        auto("rowid", AutoKind::RowId),
        ColumnInfo {
            generated: Some(Generated {
                expression: Some("1".to_owned()),
                stored: true,
            }),
            ..info("generated", "bigint")
        },
    ]);
    let catalog = FakeCatalog {
        namespaces: vec![namespace(
            "app",
            vec![relation("orders", RelationKind::Table, table.clone())],
        )],
    };
    fake.server.set_catalog(catalog.clone());
    let metadata = fake.engine.metadata(&fake.config);
    metadata.connect(&Secrets::default()).await.unwrap();
    let pairs: Vec<(&str, &str)> = table
        .iter()
        .map(|c| (c.name.as_str(), c.type_name.as_str()))
        .collect();
    let columns = traced(&fake, &pairs);
    match within(metadata.editable(&columns, "select * from orders"))
        .await
        .unwrap()
    {
        Editable::No(reason) => record.line(format!("{reason:?}")),
        Editable::Yes(target) => {
            for (index, (name, type_name)) in pairs.iter().enumerate() {
                record.line(format!(
                    "{name} {type_name:?}: {:?}, new row {:?}",
                    target.columns[index], target.insert[index]
                ));
            }
            record.line(format!("required: {:?}", target.required));
            record.line(format!("key: {:?} {:?}", target.key, target.key_types));
        }
    }

    record.title("Results that can be edited");
    let cases: [(&str, &[&str]); 9] = [
        ("select id, c1 from orders", &["id", "c1"]),
        ("select ID, C1, c1 from ORDERS", &["ID", "C1", "c1"]),
        ("select id from App.Orders", &["id"]),
        ("select id from order_view", &["id"]),
        ("select id from orders union all select 1", &["id"]),
        (
            "select id from orders where id in (select 1 except select 2)",
            &["id"],
        ),
        ("with c as (select * from orders) select id from c", &["id"]),
        ("select id from (select * from orders) d", &["id"]),
        ("update orders set id = 1", &["id"]),
    ];
    for (statement, names) in cases {
        let pairs: Vec<(&str, &str)> = names.iter().map(|name| (*name, "bigint")).collect();
        let columns = traced(&fake, &pairs);
        let found = within(metadata.editable(&columns, statement))
            .await
            .unwrap();
        record.line(match found {
            Editable::Yes(target) => format!(
                "{statement}\n  yes: {} key {:?} columns {:?}",
                target.table, target.key, target.columns
            ),
            Editable::No(reason) => format!("{statement}\n  no: {reason}"),
        });
    }
    record.line(format!("reads: {:?}", fake.server.meta_reads()));
}

/// One column `n`: `1`, `2`, …, noting how many rows each read asks for.
struct Numbers {
    left: std::ops::RangeInclusive<usize>,
    asked: Arc<Mutex<Vec<usize>>>,
}

impl RowSource for Numbers {
    fn read(&mut self, max: usize) -> Result<SourceBatch, SourceError> {
        self.asked.lock().unwrap().push(max);
        let numbers: Vec<usize> = self.left.by_ref().take(max).collect();
        Ok(SourceBatch {
            lines: numbers.iter().map(|n| *n as u64 + 1).collect(),
            rows: numbers.iter().map(|n| vec![Some(n.to_string())]).collect(),
            position: 0,
        })
    }
}

async fn import(session: &SessionHandle, count: usize) -> (String, Vec<usize>) {
    let asked = Arc::<Mutex<Vec<usize>>>::default();
    let source = Numbers {
        left: 1..=count,
        asked: Arc::clone(&asked),
    };
    let target = InsertTarget {
        schema: Some("app".to_owned()),
        table: "t".to_owned(),
        columns: vec!["n".to_owned()],
    };
    let (progress, _) = watch::channel(ImportProgress::default());
    let end = match session.import(target, Box::new(source), progress).await {
        Ok(summary) => format!("{} rows", summary.rows_inserted),
        Err(error) => error.to_string(),
    };
    let asked = asked.lock().unwrap().clone();
    (end, asked)
}

async fn imports(record: &mut Record, product: Product) {
    let small = || {
        product.fake_with(Settings {
            import_batch: Some(2),
            ..Settings::default()
        })
    };
    record.title("An import of three rows, two a batch");
    let fake = small();
    let (end, _) = import(&fake.session(false).await, 3).await;
    record.lines("sent", &fake.sent());
    record.line(end);

    record.title("An import with a row the server refuses");
    let fake = small();
    fake.server.refuse_text("4");
    let (end, _) = import(&fake.session(false).await, 5).await;
    record.lines("sent", &fake.sent());
    record.line(end);

    record.title("Rows a batch");
    let fake = product.fake();
    fake.server.copy_inserts();
    let (end, asked) = import(&fake.session(false).await, 1).await;
    record.line(format!("{end}, asked for {asked:?}"));
}

fn script(name: &str, columns: &[ColumnInfo]) -> TableScript {
    // Not `create index`: that ends a MySQL transaction, and its savepoints with it.
    let part = |kind, what: &str| AfterRows {
        kind,
        name: format!("{name}_{what}"),
        sql: format!("late {name}_{what}"),
    };
    TableScript {
        columns: columns.to_vec(),
        settings: vec!["set for the script".to_owned()],
        shared: vec![SharedObject {
            exists: "select shared".to_owned(),
            create: "create shared".to_owned(),
        }],
        table: vec![
            format!("create table app2.{name}"),
            format!("alter table app2.{name} once more"),
        ],
        after_rows: vec![
            part(AfterRowsKind::Index, "good"),
            part(AfterRowsKind::Index, "bad"),
            part(AfterRowsKind::Check, "check"),
        ],
        foreign_keys: vec![KeyScript {
            name: format!("{name}_key"),
            namespace: "app2".to_owned(),
            relation: name.to_owned(),
            sql: vec![format!("alter table add {name}_key")],
        }],
        ..TableScript::default()
    }
}

fn copy_server(product: Product, source: Vec<FakeRelation>, target: Vec<FakeRelation>) -> Fake {
    let fake = product.fake();
    for prefix in ["set ", "pragma ", "late "] {
        fake.server.answer(prefix, FakeAnswer::Affected(0));
    }
    fake.server.answer("select shared", rows(&[], Vec::new()));
    fake.server
        .answer("select pg_catalog.setval", rows(&[], Vec::new()));
    for table in &source {
        let columns = &table.details.columns;
        let reads: Vec<(&str, &str)> = columns
            .iter()
            .map(|c| (c.name.as_str(), c.type_name.as_str()))
            .collect();
        let row = |n: i64| -> Row {
            columns
                .iter()
                .map(|c| match c.type_name.as_str() {
                    "text" => Value::Text(format!("t{n}")),
                    "float" => Value::Float32(0.5),
                    _ => Value::Int(n),
                })
                .collect()
        };
        fake.server.answer(
            &qd_sql::copy_select("app", &table.relation.name, &reads, product.kind),
            rows(&reads, vec![row(1), row(2)]),
        );
    }
    fake.server.set_catalog(FakeCatalog {
        namespaces: vec![namespace("app", source), namespace("app2", target)],
    });
    fake
}

/// The check, then the copy of `names`.
async fn copy(record: &mut Record, fake: &Fake, names: &[&str]) {
    let secrets = Secrets::default();
    let side = |namespace| CopySide {
        config: &fake.config,
        secrets: &secrets,
        namespace,
    };
    let way = CopyWay {
        from: side("app"),
        to: side("app2"),
        refused: None,
    };
    let check = fake.engine.check_copy(way).await.unwrap();
    record.lines("checked", &fake.sent());
    let before = fake.sent().len();
    let copy = check.plan(names);
    let summary = fake.engine.copy_tables(&copy).await;
    record.lines("sent", &fake.sent()[before..]);
    record.line(format!("end: {:?}", summary.end));
    for index in 0..copy.len() {
        let status = copy.status(index);
        record.line(format!(
            "{}: {:?}, {} rows, missing {:?}",
            copy.name(index),
            status.state,
            status.rows,
            status.missing
        ));
    }
}

fn counted() -> Vec<ColumnInfo> {
    let auto = |name: &str, type_name: &str| ColumnInfo {
        auto: Some(AutoKind::Identity { always: false }),
        ..info(name, type_name)
    };
    vec![
        auto("id", "bigint"),
        auto("code", "text"),
        info("ratio", "float"),
    ]
}

async fn copies(record: &mut Record, product: Product) {
    record.title("A copy into a new table");
    let columns = counted();
    let table = || relation("t", RelationKind::Table, columns.clone());
    let scripted = || FakeRelation {
        script: Some(script("t", &columns)),
        ..table()
    };
    let fake = copy_server(product, vec![scripted()], Vec::new());
    fake.server
        .answer("late t_bad", FakeAnswer::Error(error("23505")));
    copy(record, &fake, &["t"]).await;

    record.title("A copy into a new table that fails");
    let fake = copy_server(product, vec![scripted()], Vec::new());
    fake.server.refuse_text("t2");
    copy(record, &fake, &["t"]).await;

    record.title("A copy into an empty table");
    let fake = copy_server(product, vec![table()], vec![table()]);
    fake.server.answer(
        &qd_sql::rows_in("app2", &["t"], product.kind),
        rows(
            &[("i", "int4"), ("has", "int4")],
            vec![vec![Value::Int(0), Value::Int(0)]],
        ),
    );
    copy(record, &fake, &["t"]).await;

    record.title("Connections of a copy of six tables");
    let names: Vec<String> = (0..6).map(|n| format!("t{n}")).collect();
    let source = names
        .iter()
        .map(|name| relation(name, RelationKind::Table, vec![info("id", "bigint")]))
        .collect();
    let fake = copy_server(product, source, Vec::new());
    for name in &names {
        let select = qd_sql::copy_select("app", name, &[("id", "bigint")], product.kind);
        fake.server
            .answer(&select, FakeAnswer::Slow(Duration::from_millis(50)));
    }
    let secrets = Secrets::default();
    let side = |namespace| CopySide {
        config: &fake.config,
        secrets: &secrets,
        namespace,
    };
    let way = CopyWay {
        from: side("app"),
        to: side("app2"),
        refused: None,
    };
    let check = fake.engine.check_copy(way).await.unwrap();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let summary = fake.engine.copy_tables(&check.plan(&names)).await;
    record.line(format!("{} pairs", summary.pairs));
}

async fn places(record: &mut Record, product: Product) {
    type Change = fn(&mut ConnectionConfig);
    record.title("The same place");
    let fake = product.fake();
    let mut base = fake.config.clone();
    base.host = Some("db".to_owned());
    base.database = Some("one".to_owned());
    base.path = Some("one.db".into());
    let changes: [(&str, Change); 5] = [
        ("nothing", |_| {}),
        ("the default port", |config| {
            config.port = config.kind.reach().default_port;
        }),
        ("another port", |config| config.port = Some(1)),
        ("another database", |config| {
            config.database = Some("two".to_owned());
        }),
        ("another file", |config| config.path = Some("two.db".into())),
    ];
    let secrets = Secrets::default();
    for (what, change) in changes {
        let mut other = base.clone();
        change(&mut other);
        let side = |config| CopySide {
            config,
            secrets: &secrets,
            namespace: "app",
        };
        let way = CopyWay {
            from: side(&base),
            to: side(&other),
            refused: None,
        };
        let same = match fake.engine.check_copy(way).await {
            Err(error) => error.to_string(),
            Ok(_) => "goes on".to_owned(),
        };
        record.line(format!("{what}: {same}"));
    }

    let mut other = base.clone();
    other
        .options
        .insert("fake.product".to_owned(), "Another".to_owned());
    let way = CopyWay {
        from: CopySide {
            config: &base,
            secrets: &secrets,
            namespace: "app",
        },
        to: CopySide {
            config: &other,
            secrets: &secrets,
            namespace: "app2",
        },
        refused: None,
    };
    fake.server.set_catalog(FakeCatalog {
        namespaces: vec![namespace("app", Vec::new()), namespace("app2", Vec::new())],
    });
    let note = fake.engine.check_copy(way).await.unwrap().servers_note();
    let major = env!("CARGO_PKG_VERSION_MAJOR");
    let both = format!("{major}.{}", env!("CARGO_PKG_VERSION_MINOR"));
    record.line(
        note.unwrap()
            .replace(&both, "MAJOR.MINOR")
            .replace(&format!(" {major} "), " MAJOR ")
            .replace(&format!(" {major}:"), " MAJOR:"),
    );
}

async fn refusals(record: &mut Record, product: Product) {
    const CODES: [&str; 8] = [
        "25006",
        "1792",
        "8",
        "264",
        "1032",
        "3906",
        "19",
        "SQLITE_READONLY",
    ];
    record.title("A write the server refuses on a read-only connection");
    for code in CODES {
        let mut fake = product.fake();
        fake.config.read_only = true;
        fake.server.answer("select", FakeAnswer::Error(error(code)));
        let session = fake.session(false).await;
        record.line(format!("{code}: {}", finish(&session, "select f()").await));
    }

    record.title("Texts read before they are sent");
    let fake = product.fake();
    fake.server.answer("", FakeAnswer::Affected(0));
    let mut read_only = fake.config.clone();
    read_only.read_only = true;
    let options = SessionOptions {
        idle_close: None,
        confirm: true,
        manual_commit: false,
        idle_rollback: None,
    };
    let session = fake
        .engine
        .open(&fake.config, &Secrets::default(), options.clone())
        .await
        .unwrap();
    let reader = fake
        .engine
        .open(&read_only, &Secrets::default(), options)
        .await
        .unwrap();
    let metadata = fake.engine.metadata(&fake.config);
    metadata.connect(&Secrets::default()).await.unwrap();
    for sql in [
        "select 1",
        "-- a note\n",
        ";",
        "/* why */\nupdate t set a = 1",
        "select $$a;b$$; delete from t",
        "select 1\ngo 5\nselect 2",
        "delimiter //\nselect 1//",
        "create user a identified by 'x'",
        "alter role a password 'x'",
        "set search_path = a",
        "use other",
        "create temporary table a (b int)",
    ] {
        record.line(sql);
        record.line(format!("  asks: {:?}", session.check(sql).error()));
        record.line(format!("  read-only: {:?}", reader.check(sql).error()));
        let fresh = fake.session(false).await;
        let ran = finish(&fresh, sql).await;
        record.line(format!("  run: {ran}, names {}", fresh.check_names()));
        let checked = within(metadata.check(1, sql, true)).await;
        record.line(format!("  checked: {checked:?}"));
    }
}

async fn recorded(product: Product) -> String {
    let mut record = Record::default();
    transactions(&mut record, product).await;
    table_data(&mut record, product).await;
    saves(&mut record, product).await;
    typed_values(&mut record, product).await;
    editable(&mut record, product).await;
    imports(&mut record, product).await;
    copies(&mut record, product).await;
    places(&mut record, product).await;
    refusals(&mut record, product).await;
    record.0
}

#[tokio::test(start_paused = true)]
async fn each_database_gets_the_statements_of_its_record() {
    let mut changed = Vec::new();
    for product in PRODUCTS {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/statements")
            .join(format!("{}.txt", product.name));
        let now = recorded(product).await;
        if std::env::var_os("QD_RECORD").is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, now).unwrap();
            continue;
        }
        let before = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        if before == now {
            continue;
        }
        let mut title = "";
        let at = before.lines().zip(now.lines()).position(|(a, b)| {
            if a.starts_with("# ") {
                title = a;
            }
            a != b
        });
        let at = at.unwrap_or_else(|| before.lines().count().min(now.lines().count()));
        changed.push(format!(
            "{} line {}, under {title:?}:\n  was {:?}\n  now {:?}",
            product.name,
            at + 1,
            before.lines().nth(at),
            now.lines().nth(at),
        ));
    }
    assert!(changed.is_empty(), "{}", changed.join("\n"));
}

/// The record holds for the real servers only while the fake driver answers as their drivers do.
#[cfg(all(
    feature = "postgres",
    feature = "mysql",
    feature = "sqlite",
    feature = "sqlserver"
))]
#[test]
fn the_fake_driver_answers_as_the_real_ones() {
    let real: [Box<dyn Driver>; 4] = [
        Box::new(qd_driver_postgres::PostgresDriver::new()),
        Box::new(qd_driver_mysql::MySqlDriver::new()),
        Box::new(qd_driver_sqlite::SqliteDriver::new()),
        Box::new(qd_driver_sqlserver::SqlServerDriver::new()),
    ];
    let codes = [
        None,
        Some(""),
        Some("8"),
        Some("19"),
        Some("264"),
        Some("1032"),
        Some("1792"),
        Some("3906"),
        Some("25006"),
        Some("42601"),
    ];
    for real in real {
        let fake = FakeDriver::new(real.kind());
        let kind = real.kind();
        assert_eq!(fake.import_batch(), real.import_batch(), "{kind:?}");
        assert_eq!(fake.capabilities(), real.capabilities(), "{kind:?}");
        let refused = codes.map(|code| {
            let error = DbError {
                code: code.map(str::to_owned),
                message: String::new(),
                detail: None,
                hint: None,
                position: None,
            };
            let refused = real.refused_write(&error);
            assert_eq!(fake.refused_write(&error), refused, "{kind:?} {code:?}");
            refused
        });
        assert!(refused.contains(&true), "{kind:?}");
        assert!(refused.contains(&false), "{kind:?}");
    }
}
