//! Importing CSV files into the databases of `docker/compose.yml` and a SQLite file: sniff, match
//! columns, read, send. A refused row reports its line in the file, and nothing of the file stays;
//! Cancel and the read-only flag leave the table as it was.

mod common;

use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use common::{ALL, Database, Db, TempCsv, count, exec, rows};
use qd_core::Error;
use qd_engine::{
    ImportError, ImportProgress, RowError, RowSource, Settings, SourceBatch, SourceError,
};
use qd_import::{ColumnMap, CsvOptions, CsvSource};
use tokio::sync::watch;

fn orders_table(db: &Db) -> String {
    let table = db.table("orders");
    match db.server {
        Database::Sqlite => format!(
            "create table {table} (id integer primary key, customer_id integer not null, \
             status text, amount real, created_at text, note text, \
             source text not null default 'csv') strict"
        ),
        Database::SqlServer => format!(
            "create table {table} (id int primary key, customer_id int not null, \
             status nvarchar(20), amount numeric(12, 2), created_at datetime2, \
             note nvarchar(200), source nvarchar(20) not null default 'csv')"
        ),
        _ => {
            let at = match db.server {
                Database::Postgres => "timestamptz",
                _ => "datetime",
            };
            format!(
                "create table {table} (id int primary key, customer_id int not null, \
                 status varchar(20), amount numeric(12, 2), created_at {at}, \
                 note varchar(200), source varchar(20) not null default 'csv')"
            )
        }
    }
}

async fn with_orders(server: Database, name: &str, settings: Settings) -> Db {
    let db = Db::new(server, name, settings).await;
    let admin = db.open(true, false).await;
    exec(&admin, &orders_table(&db)).await;
    admin.close().await.unwrap();
    db
}

fn progress() -> watch::Sender<ImportProgress> {
    watch::channel(ImportProgress::default()).0
}

fn refused(server: Database, result: Result<qd_engine::ImportSummary, ImportError>) -> RowError {
    match result {
        Err(ImportError::Row(error)) => *error,
        other => panic!("{server:?}: expected a refused row, got {other:?}"),
    }
}

/// `count` rows of `id,customer_id,status,amount,created_at,note`, ids from 1; `change` edits
/// a row's cells by its index from 0.
fn orders_csv(count: usize, change: impl Fn(usize, &mut [String; 6])) -> String {
    let mut out = String::from("id,customer_id,status,amount,created_at,note\n");
    for index in 0..count {
        let mut cells = [
            (index + 1).to_string(),
            "4417".to_owned(),
            "paid".to_owned(),
            "64.50".to_owned(),
            "2026-12-01 08:14:22".to_owned(),
            format!("note {index}"),
        ];
        change(index, &mut cells);
        let _ = writeln!(out, "{}", cells.join(","));
    }
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_goes_in_with_nulls_empty_text_and_defaults() {
    // BOM, CRLF, a skipped column, quotes, a line break and a comma in a cell, text beyond
    // ASCII, the NULL text, and `""` that stays an empty string.
    let file = TempCsv::new(
        "round-trip",
        "\u{feff}id,customer_id,status,amount,created_at,note,extra\r\n\
         1,4417,paid,64.50,2026-12-01 08:14:22,gift wrap,x\r\n\
         2,982,,129.50,2026-12-01 08:15:03,\"\",y\r\n\
         3,4417,\"say \"\"hi\"\"\",284.25,2026-12-01 08:19:47,\"a,b\r\nc\",z\r\n\
         4,51,ẁ😀,,2026-12-01 08:21:10,NULL,w\r\n\
         5,52,back\\slash,1,,'quote',v\r\n"
            .as_bytes(),
    );
    for server in ALL {
        let db = with_orders(server, "import-round-trip", Settings::default()).await;
        let session = db.open(false, false).await;
        let summary = db
            .import_file(&session, "orders", &file.0, Some("NULL"), progress())
            .await
            .unwrap_or_else(|error| panic!("{server:?}: {error}"));
        assert_eq!(summary.rows_sent, 5, "{server:?}");
        assert_eq!(summary.rows_inserted, 5, "{server:?}");
        let found = rows(
            &session,
            &format!(
                "select id, status, note, source from {} order by id",
                db.table("orders")
            ),
        )
        .await;
        let text = |cells: &[Option<&str>]| -> Vec<Option<String>> {
            cells.iter().map(|cell| cell.map(str::to_owned)).collect()
        };
        assert_eq!(
            found,
            [
                text(&[Some("1"), Some("paid"), Some("gift wrap"), Some("csv")]),
                text(&[Some("2"), None, Some(""), Some("csv")]),
                text(&[Some("3"), Some("say \"hi\""), Some("a,b\r\nc"), Some("csv")]),
                text(&[Some("4"), Some("ẁ😀"), None, Some("csv")]),
                text(&[Some("5"), Some("back\\slash"), Some("'quote'"), Some("csv")]),
            ],
            "{server:?}"
        );
        let nulls = rows(
            &session,
            &format!(
                "select count(*) from {} where amount is null or created_at is null",
                db.table("orders")
            ),
        )
        .await;
        assert_eq!(nulls[0][0].as_deref(), Some("2"), "{server:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrongly_typed_row_reports_its_line_and_nothing_stays() {
    // A cell with two line breaks moves every later line down by two.
    let csv = orders_csv(2_500, |index, cells| {
        if index == 9 {
            cells[5] = "\"three\nline\nnote\"".to_owned();
        }
        if index == 1_699 {
            cells[3] = "\"12,50\"".to_owned();
        }
    });
    let file = TempCsv::new("wrong-type", csv.as_bytes());
    for server in ALL {
        let db = with_orders(server, "import-wrong-type", Settings::default()).await;
        let session = db.open(false, false).await;
        let error = refused(
            server,
            db.import_file(&session, "orders", &file.0, None, progress())
                .await,
        );
        eprintln!("{server:?}: {error}");
        assert_eq!(error.line, 1_703, "{server:?}: {error}");
        match server {
            // `Error converting data type nvarchar to numeric.` names neither.
            Database::SqlServer => assert_eq!(error.column, None, "{error}"),
            _ => {
                assert_eq!(error.column.as_deref(), Some("amount"), "{server:?}");
                assert_eq!(error.value.as_deref(), Some("12,50"), "{server:?}");
            }
        }
        assert_eq!(count(&session, &db.table("orders")).await, 0, "{server:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_duplicate_key_in_a_later_batch_reports_its_line() {
    let csv = orders_csv(2_500, |index, cells| {
        if index == 1_799 {
            cells[0] = "3".to_owned();
        }
    });
    let file = TempCsv::new("duplicate", csv.as_bytes());
    for server in ALL {
        let db = with_orders(server, "import-duplicate", Settings::default()).await;
        let session = db.open(false, false).await;
        let error = refused(
            server,
            db.import_file(&session, "orders", &file.0, None, progress())
                .await,
        );
        eprintln!("{server:?}: {error}");
        assert_eq!(error.line, 1_801, "{server:?}: {error}");
        assert_eq!(count(&session, &db.table("orders")).await, 0, "{server:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_null_in_a_not_null_column_names_the_column() {
    let csv = orders_csv(20, |index, cells| {
        if index == 4 {
            cells[1].clear();
        }
    });
    let file = TempCsv::new("not-null", csv.as_bytes());
    for server in ALL {
        let db = with_orders(server, "import-not-null", Settings::default()).await;
        let session = db.open(false, false).await;
        let error = refused(
            server,
            db.import_file(&session, "orders", &file.0, None, progress())
                .await,
        );
        eprintln!("{server:?}: {error}");
        assert_eq!(error.line, 6, "{server:?}");
        assert_eq!(error.column.as_deref(), Some("customer_id"), "{server:?}");
        assert_eq!(error.value, None, "{server:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_customer_reports_its_line() {
    let csv = orders_csv(30, |index, cells| {
        cells[1] = if index == 6 { "999" } else { "1" }.to_owned();
    });
    let file = TempCsv::new("foreign-key", csv.as_bytes());
    for server in ALL {
        let db = with_orders(server, "import-foreign-key", Settings::default()).await;
        let admin = db.open(true, false).await;
        let customers = db.table("customers");
        exec(
            &admin,
            &format!("create table {customers} (id int primary key)"),
        )
        .await;
        exec(&admin, &format!("insert into {customers} values (1)")).await;
        exec(&admin, &format!("drop table {}", db.table("orders"))).await;
        // MySQL ignores `references` on a column; a table constraint works everywhere.
        let table = orders_table(&db);
        let close = table.rfind(')').unwrap();
        let table = format!(
            "{}, foreign key (customer_id) references {customers} (id){}",
            &table[..close],
            &table[close..]
        );
        exec(&admin, &table).await;
        admin.close().await.unwrap();
        let session = db.open(false, false).await;
        if server == Database::Sqlite {
            exec(&session, "pragma foreign_keys = on").await;
        }
        let error = refused(
            server,
            db.import_file(&session, "orders", &file.0, None, progress())
                .await,
        );
        eprintln!("{server:?}: {error}");
        assert_eq!(error.line, 8, "{server:?}: {error}");
        assert_eq!(count(&session, &db.table("orders")).await, 0, "{server:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_without_a_header_goes_by_position() {
    let file = TempCsv::new(
        "no-header",
        b"1;4417;paid;64.50;2026-12-01 08:14:22;a\r\n2;982;new;1.25;2026-12-01 09:00:00;b\r\n",
    );
    for server in ALL {
        let db = with_orders(server, "import-no-header", Settings::default()).await;
        let session = db.open(false, false).await;
        let summary = db
            .import_file(&session, "orders", &file.0, None, progress())
            .await
            .unwrap_or_else(|error| panic!("{server:?}: {error}"));
        assert_eq!(summary.rows_sent, 2, "{server:?}");
        let found = rows(
            &session,
            &format!("select note from {} order by id", db.table("orders")),
        )
        .await;
        assert_eq!(
            found,
            [vec![Some("a".to_owned())], vec![Some("b".to_owned())]],
            "{server:?}"
        );
    }
}

/// MySQL reads `3.4028235e+38`, the shortest text of the largest single float, as a double beyond
/// it and refuses the row.
#[tokio::test(flavor = "multi_thread")]
async fn the_largest_single_floats_go_in() {
    let file = TempCsv::new(
        "largest-floats",
        b"id,f\n1,3.4028235e+38\n2,-3.4028235e+38\n3,0.1234567\n4,1.1754944e-38\n",
    );
    for server in ALL {
        let db = Db::new(server, "import-largest-floats", Settings::default()).await;
        let admin = db.open(true, false).await;
        let float = match server {
            Database::MySql | Database::MariaDb => "float",
            _ => "real",
        };
        exec(
            &admin,
            &format!(
                "create table {} (id int primary key, f {float})",
                db.table("floats")
            ),
        )
        .await;
        admin.close().await.unwrap();
        let session = db.open(false, false).await;
        let summary = db
            .import_file(&session, "floats", &file.0, None, progress())
            .await
            .unwrap_or_else(|error| panic!("{server:?}: {error}"));
        assert_eq!(summary.rows_inserted, 4, "{server:?}");
        let found = rows(
            &session,
            &format!("select f from {} order by id", db.table("floats")),
        )
        .await;
        let found: Vec<_> = found.into_iter().map(|mut row| row.remove(0)).collect();
        assert_eq!(
            found,
            [
                Some("3.4028235e+38".to_owned()),
                Some("-3.4028235e+38".to_owned()),
                Some("0.1234567".to_owned()),
                Some("1.1754944e-38".to_owned()),
            ],
            "{server:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_row_with_too_many_cells_stops_before_the_server() {
    let mut csv = orders_csv(1_500, |_, _| {});
    csv.push_str("1501,1,paid,1,2026-12-01 08:14:22,x,extra\n");
    let file = TempCsv::new("cells", csv.as_bytes());
    for server in ALL {
        let db = with_orders(server, "import-cells", Settings::default()).await;
        let session = db.open(false, false).await;
        let result = db
            .import_file(&session, "orders", &file.0, None, progress())
            .await;
        assert!(
            matches!(
                result,
                Err(ImportError::Read(SourceError::Cells {
                    line: 1_502,
                    cells: 7,
                    expected: 6
                }))
            ),
            "{server:?}: {result:?}"
        );
        assert_eq!(count(&session, &db.table("orders")).await, 0, "{server:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn read_only_sends_nothing() {
    let file = TempCsv::new("read-only", orders_csv(3, |_, _| {}).as_bytes());
    for server in ALL {
        let db = with_orders(server, "import-read-only", Settings::default()).await;
        let session = db.open(false, true).await;
        let result = db
            .import_file(&session, "orders", &file.0, None, progress())
            .await;
        assert!(
            matches!(result, Err(ImportError::ReadOnly)),
            "{server:?}: {result:?}"
        );
        let writer = db.open(false, false).await;
        assert_eq!(count(&writer, &db.table("orders")).await, 0, "{server:?}");
    }
}

/// Reads like `CsvSource`, slowly.
struct Slow(CsvSource);

impl RowSource for Slow {
    fn read(&mut self, max: usize) -> Result<SourceBatch, SourceError> {
        std::thread::sleep(Duration::from_millis(30));
        self.0.read(max)
    }
}

async fn slow_import(
    db: &Db,
    session: &qd_engine::SessionHandle,
    path: &Path,
    progress: watch::Sender<ImportProgress>,
) -> Result<qd_engine::ImportSummary, ImportError> {
    let columns = db.columns("orders").await;
    let header: Vec<String> = [
        "id",
        "customer_id",
        "status",
        "amount",
        "created_at",
        "note",
    ]
    .iter()
    .map(|name| (*name).to_owned())
    .collect();
    let map = ColumnMap::by_name(&header, &columns, db.kind()).unwrap();
    let source = CsvSource::open(path, &CsvOptions::default(), &map).unwrap();
    let target = map.target(db.schema(), "orders".to_owned());
    session
        .import(target, Box::new(Slow(source)), progress)
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_leaves_the_table_as_it_was() {
    let csv = orders_csv(5_000, |index, cells| cells[0] = (index + 100).to_string());
    let file = TempCsv::new("cancel", csv.as_bytes());
    let settings = Settings {
        import_batch: Some(100),
        ..Settings::default()
    };
    for server in ALL {
        let db = with_orders(server, "import-cancel", settings.clone()).await;
        let session = db.open(false, false).await;
        exec(
            &session,
            &format!(
                "insert into {} (id, customer_id) values (1, 1), (2, 1), (3, 1)",
                db.table("orders")
            ),
        )
        .await;
        let (sender, mut watching) = watch::channel(ImportProgress::default());
        let importing = {
            let session = session.clone();
            let path = file.0.clone();
            let db = &db;
            async move { slow_import(db, &session, &path, sender).await }
        };
        let cancel = async {
            watching
                .wait_for(|progress| progress.rows_sent >= 300)
                .await
                .unwrap();
            let started = Instant::now();
            session.cancel().await.unwrap();
            started
        };
        let (result, started) = tokio::join!(importing, cancel);
        assert!(
            matches!(result, Err(ImportError::Query(Error::Cancelled))),
            "{server:?}: {result:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5), "{server:?}");
        assert_eq!(count(&session, &db.table("orders")).await, 3, "{server:?}");
    }
}

/// A trigger that holds every insert into `slow` for 30 seconds; SQLite has no sleep.
fn slow_table(db: &Db) -> Option<Vec<String>> {
    let table = db.table("slow");
    let create = format!("create table {table} (n int)");
    let ns = &db.namespace;
    Some(match db.server {
        Database::Postgres => vec![
            create,
            format!(
                "create function {ns}.hold() returns trigger language plpgsql as \
                 $$ begin perform pg_sleep(30); return null; end $$"
            ),
            format!(
                "create trigger hold before insert on {table} \
                 for each statement execute function {ns}.hold()"
            ),
        ],
        // While a trigger runs, the thread has its definer's rights: a `KILL QUERY` from the
        // session's own user is refused (`1095`) when root defined it.
        Database::MySql | Database::MariaDb => vec![
            create,
            format!(
                "create definer = 'qd'@'%' trigger {ns}.hold before insert on {table} \
                 for each row set @qd_slept = sleep(30)"
            ),
        ],
        Database::SqlServer => vec![
            create,
            format!("create trigger {ns}.hold on {table} after insert as waitfor delay '00:00:30'"),
        ],
        Database::Sqlite => return None,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_stops_a_statement_on_the_server() {
    let file = TempCsv::new("slow", b"n\n1\n2\n3\n");
    for server in ALL {
        let db = Db::new(server, "import-slow", Settings::default()).await;
        let Some(statements) = slow_table(&db) else {
            continue;
        };
        let admin = db.open(true, false).await;
        for sql in statements {
            exec(&admin, &sql).await;
        }
        admin.close().await.unwrap();
        let session = db.open(false, false).await;
        let importing = db.import_file(&session, "slow", &file.0, None, progress());
        let cancel = async {
            tokio::time::sleep(Duration::from_millis(1_500)).await;
            let started = Instant::now();
            session.cancel().await.unwrap();
            started
        };
        let (result, started) = tokio::join!(importing, cancel);
        eprintln!("{server:?}: {result:?} after {:?}", started.elapsed());
        assert!(
            matches!(result, Err(ImportError::Query(Error::Cancelled))),
            "{server:?}: {result:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5), "{server:?}");
        assert_eq!(count(&session, &db.table("slow")).await, 0, "{server:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deferred_constraint_refused_at_commit_rolls_back() {
    let db = Db::new(Database::Postgres, "import-deferred", Settings::default()).await;
    let ns = &db.namespace;
    let admin = db.open(true, false).await;
    for sql in [
        format!("create table {ns}.customers (id int primary key)"),
        format!(
            "create table {ns}.orders (id int primary key, customer_id int references \
             {ns}.customers (id) deferrable initially deferred)"
        ),
    ] {
        exec(&admin, &sql).await;
    }
    admin.close().await.unwrap();
    let file = TempCsv::new("deferred", b"id,customer_id\n1,7\n");
    let session = db.open(false, false).await;
    let result = db
        .import_file(&session, "orders", &file.0, None, progress())
        .await;
    match &result {
        Err(ImportError::Query(Error::Database(error))) => {
            assert_eq!(error.code.as_deref(), Some("23503"), "{error}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(count(&session, &format!("{ns}.orders")).await, 0);
}
