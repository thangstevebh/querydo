//! Export memory against PostgreSQL 18 (`memory/mod.rs`).

mod common;
mod memory;
mod types;

fn rows_sql(rows: u32) -> String {
    format!(
        "select n, 'row ' || n as label, n * 1.5 as amount, \
         timestamptz '2026-11-25 10:00:00+00' + n * interval '1 second' as at \
         from generate_series(1, {rows}) n"
    )
}

#[tokio::test]
async fn export_peak_memory_stays_flat() {
    let session = types::open(&types::postgres::url()).await;
    memory::assert_flat("PostgreSQL", &session, rows_sql).await;
    let wide = "select n, repeat('x', 65536) as body from generate_series(1, 12000) n";
    memory::assert_wide("PostgreSQL", &session, wide, 12_000).await;
}
