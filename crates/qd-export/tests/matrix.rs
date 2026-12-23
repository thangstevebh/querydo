//! The type conversion suite against the older versions of the matrix: each exports the same CSV
//! and JSON as the main version of its database, passes the same check against the server's text,
//! saves each cell back with the same misses (`types/literals.rs`), and loads its own `INSERT`s
//! (`types/inserts.rs`). Ignored by default: start them with
//! `docker compose -f docker/compose.yml --profile matrix up -d --wait`, then run
//! `cargo test --workspace --test matrix -- --ignored`.

mod common;
mod types;

use types::literals::{self, MARIADB, MYSQL, POSTGRES, SQLSERVER};
use types::{Suite, inserts, mysql, postgres, sqlserver};

async fn exports_as_the_main_version(url: &str, main_url: &str, suite: &Suite) {
    let main = types::open(main_url).await;
    types::prepare(&main, suite).await;
    let expected_csv = types::csv(&main, &types::select(suite)).await;
    let expected_jsonl = types::jsonl(&main, &types::select(suite)).await;
    main.close().await.unwrap();

    let session = types::open(url).await;
    types::prepare(&session, suite).await;
    let (csv, jsonl) = types::export_checked(&session, suite).await;
    session.close().await.unwrap();
    assert_eq!(csv, expected_csv, "CSV of {url}");
    assert_eq!(jsonl, expected_jsonl, "JSON Lines of {url}");
}

macro_rules! postgres {
    ($name:ident, $version:literal) => {
        #[tokio::test]
        #[ignore = "version matrix"]
        async fn $name() {
            exports_as_the_main_version(
                &postgres::matrix_url($version),
                &postgres::url(),
                &postgres::SUITE,
            )
            .await;
            literals::check(&postgres::matrix_url($version), &postgres::SUITE, POSTGRES).await;
            inserts::check_suite(&postgres::matrix_url($version), &postgres::SUITE).await;
        }
    };
}

postgres!(postgres_13, 13);
postgres!(postgres_14, 14);
postgres!(postgres_15, 15);
postgres!(postgres_16, 16);
postgres!(postgres_17, 17);

/// 1200 random `FLOAT` and `DOUBLE` numbers on each MySQL and MariaDB, the main versions too
/// (`types/literals.rs`, `random_floats`), with `exact_floats` on and off.
const RANDOM_FLOATS: usize = 1200;
const SEED: u64 = 0x5eed_0d89;

async fn random_floats(url: &str) {
    literals::random_floats(url, RANDOM_FLOATS, SEED).await;
    literals::random_floats(&format!("{url}?exact_floats=off"), RANDOM_FLOATS, SEED).await;
}

#[tokio::test]
#[ignore = "random floats, run with the version matrix"]
async fn mysql_random_floats() {
    random_floats(&mysql::mysql_url()).await;
    random_floats(&mysql::mysql_80_url()).await;
}

#[tokio::test]
#[ignore = "random floats, run with the version matrix"]
async fn mariadb_random_floats() {
    random_floats(&mysql::mariadb_url()).await;
    random_floats(&mysql::mariadb_1011_url()).await;
}

#[tokio::test]
#[ignore = "version matrix"]
async fn mysql_8_0() {
    exports_as_the_main_version(&mysql::mysql_80_url(), &mysql::mysql_url(), &mysql::SUITE).await;
    literals::check(&mysql::mysql_80_url(), &mysql::SUITE, MYSQL).await;
    inserts::check_suite(&mysql::mysql_80_url(), &mysql::SUITE).await;
}

#[tokio::test]
#[ignore = "version matrix"]
async fn mariadb_10_11() {
    exports_as_the_main_version(
        &mysql::mariadb_1011_url(),
        &mysql::mariadb_url(),
        &mysql::SUITE,
    )
    .await;
    literals::check(&mysql::mariadb_1011_url(), &mysql::SUITE, MARIADB).await;
    inserts::check_suite(&mysql::mariadb_1011_url(), &mysql::SUITE).await;
}

#[tokio::test]
#[ignore = "version matrix"]
async fn sqlserver_2019() {
    let url = sqlserver::url_2019();
    exports_as_the_main_version(&url, &sqlserver::url_2022(), &sqlserver::SUITE).await;
    literals::check(&url, &sqlserver::SUITE, SQLSERVER).await;
    inserts::check_suite(&url, &sqlserver::SUITE).await;
}

#[tokio::test]
#[ignore = "version matrix"]
async fn sqlserver_2025() {
    let url = sqlserver::url_2025();
    exports_as_the_main_version(&url, &sqlserver::url_2022(), &sqlserver::SUITE).await;
    literals::check(&url, &sqlserver::SUITE, SQLSERVER).await;
    inserts::check_suite(&url, &sqlserver::SUITE).await;
}
