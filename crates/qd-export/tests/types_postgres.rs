//! The type conversion suite against PostgreSQL 18 (`types/mod.rs`).

mod common;
mod types;

use types::postgres::{SUITE, url};

#[tokio::test]
async fn every_type_exports_as_the_server_writes_it() {
    let session = types::open(&url()).await;
    types::prepare(&session, &SUITE).await;
    let (csv, jsonl) = types::export_checked(&session, &SUITE).await;
    insta::assert_snapshot!("csv", csv);
    insta::assert_snapshot!("jsonl", jsonl);
}
