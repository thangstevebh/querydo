//! The keyword list and quoting of `qd-sql` against the bundled SQLite.

mod common;

use std::collections::BTreeSet;

use common::{TempDir, create, run};
use qd_core::DbKind;
use qd_driver::Outcome;
use rusqlite::ffi;

#[test]
fn the_keyword_list_matches_the_bundled_sqlite() {
    let count = unsafe { ffi::sqlite3_keyword_count() };
    let live: BTreeSet<String> = (0..count)
        .map(|index| {
            let mut name = std::ptr::null();
            let mut len = 0;
            let code = unsafe { ffi::sqlite3_keyword_name(index, &mut name, &mut len) };
            assert_eq!(code, ffi::SQLITE_OK);
            let bytes = unsafe { std::slice::from_raw_parts(name.cast::<u8>(), len as usize) };
            String::from_utf8(bytes.to_vec())
                .unwrap()
                .to_ascii_uppercase()
        })
        .collect();
    let ours: BTreeSet<String> = qd_sql::keywords(DbKind::Sqlite)
        .iter()
        .map(|word| (*word).to_owned())
        .collect();
    assert!(
        live == ours,
        "update KEYWORDS in crates/qd-sql/src/keywords/sqlite.rs; new: {:?}, gone: {:?}",
        live.difference(&ours).collect::<Vec<_>>(),
        ours.difference(&live).collect::<Vec<_>>()
    );
}

const ODD_NAMES: [&str; 17] = [
    "Orders",
    "_x1",
    "1x",
    "1e3",
    "$x",
    "a$b",
    "é",
    "říz_káva",
    "名前",
    "with space",
    "say \"hi\"",
    "back`tick",
    "[x]",
    "it's",
    "a.b",
    "x-y",
    r"a\b",
];

/// Every keyword and odd name, quoted by `quote_identifier`, names a column that reads back as itself.
#[tokio::test]
async fn quoted_names_read_back_as_written() {
    let dir = TempDir::new("quoted");
    let mut session = create(&dir).await;
    let names: Vec<&str> = qd_sql::keywords(DbKind::Sqlite)
        .iter()
        .copied()
        .chain(ODD_NAMES)
        .collect();
    let columns: Vec<String> = names
        .iter()
        .map(|name| format!("{} int", qd_sql::quote_identifier(name, DbKind::Sqlite)))
        .collect();
    run(
        session.as_mut(),
        &format!("create table qd_quoted ({})", columns.join(", ")),
    )
    .await
    .unwrap();
    let (outcome, _) = run(session.as_mut(), "select * from qd_quoted")
        .await
        .unwrap();
    let Outcome::Rows { columns } = outcome else {
        panic!("no columns");
    };
    let read: Vec<&str> = columns.iter().map(|column| column.name.as_str()).collect();
    assert_eq!(read, names);
    session.close().await.unwrap();
}
