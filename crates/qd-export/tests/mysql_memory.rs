//! Export memory against MySQL 8.4 and MariaDB 11.8 (`memory/mod.rs`), one after the other.

mod common;
mod memory;
mod types;

/// The rows of `postgres_memory.rs`, from digit tables crossed with each other.
fn rows_sql(rows: u32) -> String {
    let digits = "(select 0 d union all select 1 union all select 2 union all select 3 \
                  union all select 4 union all select 5 union all select 6 union all select 7 \
                  union all select 8 union all select 9)";
    let places = rows.to_string().len() as u32 - 1;
    let tables: Vec<String> = (0..places).map(|i| format!("{digits} t{i}")).collect();
    let sum: Vec<String> = (0..places)
        .map(|i| format!("t{i}.d * {}", 10_u32.pow(i)))
        .collect();
    format!(
        "select n, concat('row ', n) as label, n * 1.5 as amount, \
         timestamp '2026-11-25 10:00:00' + interval n second as at \
         from (select {} + 1 as n from {}) s",
        sum.join(" + "),
        tables.join(" cross join ")
    )
}

#[tokio::test]
async fn export_peak_memory_stays_flat() {
    for (name, url) in [
        ("MySQL", types::mysql::mysql_url()),
        ("MariaDB", types::mysql::mariadb_url()),
    ] {
        let session = types::open(&url).await;
        memory::assert_flat(name, &session, rows_sql).await;
        let wide = format!(
            "select w.n, repeat('x', 65536) as body from ({}) w where w.n <= 12000",
            rows_sql(100_000)
        );
        memory::assert_wide(name, &session, &wide, 12_000).await;
        session.close().await.unwrap();
    }
}
