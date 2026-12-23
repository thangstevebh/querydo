//! The type conversion suite against SQL Server 2022 (`types/mod.rs`).

mod common;
mod types;

use types::sqlserver::{SUITE, url_2022};

#[tokio::test]
async fn every_type_exports_on_sqlserver() {
    let session = types::open(&url_2022()).await;
    types::prepare(&session, &SUITE).await;
    let (csv, jsonl) = types::export_checked(&session, &SUITE).await;
    insta::assert_snapshot!("csv", csv);
    insta::assert_snapshot!("jsonl", jsonl);
}
