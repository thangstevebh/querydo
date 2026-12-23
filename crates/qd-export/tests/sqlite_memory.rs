//! Export memory against the bundled SQLite, in memory (`memory/mod.rs`).

mod common;
mod memory;
mod types;

fn rows_sql(rows: u32) -> String {
    format!(
        "with recursive r(n) as (select 1 union all select n + 1 from r where n < {rows}) \
         select n, 'row ' || n as label, n * 1.5 as amount, \
         datetime('2026-11-25 10:00:00', '+' || n || ' seconds') as at from r"
    )
}

#[tokio::test]
async fn export_peak_memory_stays_flat() {
    let session = types::open("sqlite::memory:").await;
    memory::assert_flat("SQLite", &session, rows_sql).await;
    let wide = format!(
        "select w.n, hex(zeroblob(32768)) as body from ({}) w",
        rows_sql(12_000)
    );
    memory::assert_wide("SQLite", &session, &wide, 12_000).await;
}
