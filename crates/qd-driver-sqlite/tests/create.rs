//! A table made again in another database: the text SQLite keeps is the same in both.

mod common;

use common::{TempDir, create, run};
use qd_core::{Error, Value};
use qd_driver::conformance::copy::run_script;
use qd_driver::{Driver, Session};
use qd_driver_sqlite::SqliteDriver;

async fn exec(session: &mut dyn Session, sql: &str) {
    if let Err(error) = run(session, sql).await {
        panic!("{error}\n{sql}");
    }
}

#[tokio::test]
async fn the_kept_text_is_the_same() {
    let dir = TempDir::new("create");
    let mut session = create(&dir).await;
    let session = session.as_mut();
    let introspector = SqliteDriver::new().introspector();
    for sql in [
        "attach ':memory:' as \"in \"\"to\"",
        "create  table  if not exists main.\"a \"\"b\" (id integer primary key autoincrement, \
           t text default 'CREATE TABLE x' /* kept */, \
           p integer references parent (id) on delete cascade) strict",
        "create table [plain one](k text primary key, n int, g as (n * 2)) without rowid",
        "create table renamed (a, b unique)",
        "alter table renamed rename to \"now this\"",
        "create table as_select as select 1 as one, 'x' as two",
        "create unique index \"i \"\"1\" on \"a \"\"b\" (t collate nocase desc) where t <> ''",
        "create index i2 on \"A \"\"B\" (lower(t))",
        "create trigger tr after insert on \"a \"\"b\" begin select 1; end",
        "create virtual table words using fts5 (body)",
    ] {
        exec(session, sql).await;
    }
    for table in ["a \"b", "plain one", "now this", "as_select"] {
        let script = introspector
            .create_table(session, "main", table, "in \"to")
            .await
            .unwrap_or_else(|error| panic!("{table}: {error}"))
            .unwrap_or_else(|| panic!("{table} is not there"));
        assert!(script.foreign_keys.is_empty());
        run_script(session, &script).await;
    }
    let kept = |schema: &str| {
        format!(
            "select type, name, tbl_name, sql from {schema}.sqlite_schema \
             where type in ('table', 'index') and tbl_name not like 'words%' \
               and name not like 'sqlite_seq%' order by name"
        )
    };
    let (_, source) = run(session, &kept("main")).await.unwrap();
    let (_, copy) = run(session, &kept("\"in \"\"to\"")).await.unwrap();
    assert_eq!(source.len(), 7, "{source:?}");
    assert_eq!(copy, source);

    let facts = introspector.table_facts(session, "main").await.unwrap();
    assert_eq!(
        facts["words"].refused.as_deref(),
        Some("it is a virtual table")
    );
    assert_eq!(
        facts["words_data"].refused.as_deref(),
        Some("it belongs to a virtual table")
    );
    assert!(!facts.contains_key("a \"b"));
    let error = introspector
        .create_table(session, "main", "words", "in \"to")
        .await
        .expect_err("not a table of its own");
    assert!(matches!(error, Error::Unsupported(_)), "{error}");
    let (_, rows) = run(session, "select count(*) from \"in \"\"to\".\"a \"\"b\"")
        .await
        .unwrap();
    assert_eq!(rows[0][0], Value::Int(0));
}
