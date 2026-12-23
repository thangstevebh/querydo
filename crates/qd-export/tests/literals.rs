//! Each cell of the type tables saved back as it was read, on the main version of each database
//! (`types/literals.rs`).

mod common;
mod types;

use std::env;
use std::fs;

use types::literals::{self, MARIADB, MYSQL, POSTGRES, SQLITE, SQLSERVER};
use types::{mysql, postgres, sqlite, sqlserver};

#[tokio::test]
async fn postgres_cells_save_back() {
    literals::check(&postgres::url(), &postgres::SUITE, POSTGRES).await;
}

#[tokio::test]
async fn mysql_cells_save_back() {
    literals::check(&mysql::mysql_url(), &mysql::SUITE, MYSQL).await;
}

#[tokio::test]
async fn mariadb_cells_save_back() {
    literals::check(&mysql::mariadb_url(), &mysql::SUITE, MARIADB).await;
}

#[tokio::test]
async fn sqlserver_cells_save_back() {
    literals::check(&sqlserver::url_2022(), &sqlserver::SUITE, SQLSERVER).await;
}

#[tokio::test]
async fn sqlite_cells_save_back() {
    let dir = env::temp_dir().join(format!("qd-literals-sqlite-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let url = format!("sqlite://{}?mode=rwc", dir.join("literals.db").display());
    literals::check(&url, &sqlite::SUITE, SQLITE).await;
    fs::remove_dir_all(&dir).unwrap();
}
