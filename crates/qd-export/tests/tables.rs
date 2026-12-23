//! Many tables to files, through the engine: the fake driver of `qd-driver`, and an SQLite
//! database in memory, which only the session that made it can read.

use std::fs;
use std::io::Read;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use flate2::read::MultiGzDecoder;
use qd_core::{Column, ConnectionConfig, DbKind, Value};
use qd_driver::testing::{FakeAnswer, FakeDriver, FakeServer};
use qd_engine::{
    Engine, MoreConnections, Secrets, Settings, TableState, TablesEnd, TablesExport, TablesSummary,
};
use qd_export::{
    CsvOptions, FileOptions, JsonLayout, RowFormat, TableFile, TableFiles, table_file_names,
};
use qd_sql::TableQuery;

fn dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("qd-tables-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn tables(names: &[&str]) -> Vec<TableQuery> {
    names
        .iter()
        .map(|name| TableQuery {
            relation: (*name).to_owned(),
            ..TableQuery::default()
        })
        .collect()
}

fn files(
    dir: &Path,
    tables: &[TableQuery],
    format: &RowFormat,
    options: FileOptions,
) -> TableFiles {
    let names = table_file_names(tables, format.extension());
    let files = names.into_iter().map(|name| TableFile {
        path: dir.join(name),
        format: format.clone(),
    });
    TableFiles::new(files.collect(), options)
}

fn fake(names: &[&str], rows: i64) -> (Engine, Arc<FakeServer>) {
    let driver = FakeDriver::new(DbKind::Postgres);
    let server = driver.server();
    for name in names {
        server.answer(
            &format!("select * from \"{name}\""),
            FakeAnswer::Rows {
                columns: vec![Column {
                    name: "n".to_owned(),
                    type_name: "int8".to_owned(),
                    nullable: None,
                    origin: None,
                }],
                rows: (0..rows).map(|n| vec![Value::Int(n)]).collect(),
            },
        );
    }
    (
        Engine::new(vec![Box::new(driver)], Settings::default()),
        server,
    )
}

async fn run(engine: &Engine, export: &TablesExport, files: &Arc<TableFiles>) -> TablesSummary {
    let config = ConnectionConfig::new(DbKind::Postgres);
    let secrets = Secrets::default();
    let options = engine.session_options();
    let session = engine
        .open(&config, &secrets, options.clone())
        .await
        .unwrap();
    let more = MoreConnections {
        config: &config,
        secrets: &secrets,
        options: &options,
        total: 4,
    };
    let summary = engine
        .export_tables(export, &session, Some(more), Arc::clone(files) as _)
        .await;
    session.close().await.unwrap();
    summary
}

#[tokio::test]
async fn each_table_gets_its_own_compressed_numbered_files() {
    let dir = dir("split");
    let names = ["orders", "Orders", "items"];
    let (engine, _) = fake(&["orders", "items"], 25);
    let tables = tables(&names);
    let options = FileOptions {
        gzip: true,
        split_rows: NonZeroU64::new(10),
    };
    let files = Arc::new(files(
        &dir,
        &tables,
        &RowFormat::Json(JsonLayout::Array),
        options,
    ));
    let export = TablesExport::new(tables);
    let summary = run(&engine, &export, &files).await;
    assert!(matches!(summary.end, TablesEnd::Finished));
    let expected: Vec<String> = ["Orders 2", "items", "orders"]
        .iter()
        .flat_map(|name| (1..=3).map(move |n| format!("{name}-00{n}.json.gz")))
        .collect();
    assert_eq!(entries(&dir), expected);
    let mut rows = 0;
    for path in files.kept(0) {
        let mut text = String::new();
        MultiGzDecoder::new(fs::File::open(path).unwrap())
            .read_to_string(&mut text)
            .unwrap();
        let array: serde_json::Value = serde_json::from_str(&text).unwrap();
        rows += array.as_array().unwrap().len();
    }
    assert_eq!(rows, 25);
    let status = export.status(0);
    let size: u64 = files
        .kept(0)
        .iter()
        .map(|path| fs::metadata(path).unwrap().len())
        .sum();
    assert_eq!((status.rows, status.files, status.bytes), (25, 3, size));
}

#[tokio::test]
async fn tables_that_fail_or_stop_leave_no_file_and_keep_the_old_one() {
    let dir = dir("stop");
    let names = ["a", "gone", "way", "slow", "z"];
    let (engine, server) = fake(&["a", "way", "z"], 5);
    server.answer(
        "select * from \"slow\"",
        FakeAnswer::Slow(Duration::from_secs(600)),
    );
    for name in ["a.csv", "gone.csv", "slow.csv"] {
        fs::write(dir.join(name), "old").unwrap();
    }
    fs::create_dir(dir.join("way.csv")).unwrap();
    let tables = tables(&names);
    let format = RowFormat::Csv(CsvOptions::default());
    let files = Arc::new(files(&dir, &tables, &format, FileOptions::default()));
    let export = TablesExport::new(tables);
    let mut ended = export.ended();
    let (summary, _) = tokio::join!(run(&engine, &export, &files), async {
        let _ = ended.wait_for(|ended| ended.len() == 4).await;
        export.cancel();
    });
    assert!(matches!(summary.end, TablesEnd::Cancelled));
    let failed = |index| match export.status(index).state {
        TableState::Failed(error) => error.to_string(),
        state => panic!("{state:?}"),
    };
    assert!(failed(1).contains("syntax error"), "{}", failed(1));
    assert!(failed(2).ends_with("way.csv is a folder"), "{}", failed(2));
    assert!(matches!(export.status(3).state, TableState::Stopped));
    assert_eq!(
        entries(&dir),
        ["a.csv", "gone.csv", "slow.csv", "way.csv", "z.csv"]
    );
    let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap();
    assert_eq!(read("a.csv"), "n\n0\n1\n2\n3\n4\n");
    assert_eq!(
        (read("gone.csv"), read("slow.csv")),
        ("old".into(), "old".into())
    );
    assert_eq!(files.kept(0), [dir.join("a.csv")]);
    assert!(files.kept(3).is_empty());
}

#[tokio::test]
async fn a_database_in_memory_goes_through_its_own_session() {
    let dir = dir("memory");
    let engine = Engine::with_default_drivers(Settings::default());
    let (config, _) = ConnectionConfig::from_url("sqlite::memory:").unwrap();
    let session = engine
        .open(&config, &Secrets::default(), engine.session_options())
        .await
        .unwrap();
    for sql in [
        "create table a (n integer)",
        "insert into a values (1), (2)",
        "create table b (t text)",
    ] {
        let mut run = session.run(sql).await.unwrap();
        run.finished().await;
    }
    let tables = tables(&["a", "b"]);
    let format = RowFormat::Csv(CsvOptions::default());
    let files = Arc::new(files(&dir, &tables, &format, FileOptions::default()));
    let export = TablesExport::new(tables);
    let summary = engine
        .export_tables(&export, &session, None, Arc::clone(&files) as _)
        .await;
    assert!(matches!(summary.end, TablesEnd::Finished));
    assert_eq!(fs::read_to_string(dir.join("a.csv")).unwrap(), "n\n1\n2\n");
    assert_eq!(fs::read_to_string(dir.join("b.csv")).unwrap(), "t\n");
    session.close().await.unwrap();
}
