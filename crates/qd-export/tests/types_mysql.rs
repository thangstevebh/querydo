//! The type conversion suite against MySQL 8.4 and MariaDB 11.8 (`types/mod.rs`).

mod common;
mod types;

use types::mysql::{SUITE, mariadb_url, mysql_url};

#[tokio::test]
async fn every_type_exports_on_mysql() {
    let session = types::open(&mysql_url()).await;
    types::prepare(&session, &SUITE).await;
    let (csv, jsonl) = types::export_checked(&session, &SUITE).await;
    insta::assert_snapshot!("csv", csv);
    insta::assert_snapshot!("jsonl", jsonl);
}

/// The same CSV as MySQL. In JSON, `js` is a string: MariaDB's JSON is an alias of LONGTEXT and the
/// server does not say a column is JSON.
#[tokio::test]
async fn every_type_exports_on_mariadb() {
    let session = types::open(&mariadb_url()).await;
    types::prepare(&session, &SUITE).await;
    let (csv, jsonl) = types::export_checked(&session, &SUITE).await;
    insta::assert_snapshot!("csv", csv);
    insta::assert_snapshot!("jsonl_mariadb", jsonl);
}
