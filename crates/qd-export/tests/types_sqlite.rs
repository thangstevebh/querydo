//! The type conversion suite against the bundled SQLite (`types/mod.rs`).

mod common;
mod types;

use std::env;
use std::fs;

use types::sqlite::SUITE;

#[tokio::test]
async fn every_type_exports_as_stored() {
    let dir = env::temp_dir().join(format!("qd-types-sqlite-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let url = format!("sqlite://{}?mode=rwc", dir.join("types.db").display());
    let session = types::open(&url).await;
    types::prepare(&session, &SUITE).await;
    let (csv, jsonl) = types::export_checked(&session, &SUITE).await;
    insta::assert_snapshot!("csv", csv);
    insta::assert_snapshot!("jsonl", jsonl);
    session.close().await.unwrap();
    fs::remove_dir_all(&dir).unwrap();
}
