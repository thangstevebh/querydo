//! Import memory and time against SqlServer (`memory/mod.rs`).

mod common;
mod memory;

use std::time::Duration;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "imports 1,100,000 rows, up to minutes; run with --ignored"]
async fn import_peak_memory_stays_flat() {
    memory::assert_flat(common::Database::SqlServer, Duration::from_secs(150)).await;
}
