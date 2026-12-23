//! The canvases of `visual_db.rs` on the older versions of the matrix: each statement gives the
//! rows of the one written by hand. Ignored by default: start them with
//! `docker compose -f docker/compose.yml --profile matrix up -d --wait` (one SQL Server at a time),
//! then run `cargo test --workspace --test matrix -- --ignored`.

mod visual_shop;

use qd_sql::Dialect;
use visual_shop::{Db, Shop};

async fn check(db: Db, version: &str) {
    let shop = Shop::new(&db).await;
    let found = &shop.session.server().version;
    assert!(found.starts_with(version), "{found}, not {version}");
    shop.run_all().await;
}

macro_rules! postgres {
    ($name:ident, $version:literal) => {
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "version matrix"]
        async fn $name() {
            check(
                Db::server(
                    Dialect::Postgres,
                    concat!("QD_TEST_POSTGRES_", $version, "_URL"),
                    concat!("postgres://qd:qd_test@127.0.0.1:554", $version, "/qd_test"),
                ),
                concat!($version, "."),
            )
            .await;
        }
    };
}

postgres!(visual_postgres_13, "13");
postgres!(visual_postgres_14, "14");
postgres!(visual_postgres_15, "15");
postgres!(visual_postgres_16, "16");
postgres!(visual_postgres_17, "17");

#[tokio::test(flavor = "multi_thread")]
#[ignore = "version matrix"]
async fn visual_mysql_8_0() {
    check(
        Db::server(
            Dialect::MySql,
            "QD_TEST_MYSQL_80_ROOT_URL",
            "mysql://root:qd_test@127.0.0.1:53308/qd_test",
        ),
        "8.0.",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "version matrix"]
async fn visual_mariadb_10_11() {
    check(
        Db::server(
            Dialect::MariaDb,
            "QD_TEST_MARIADB_1011_ROOT_URL",
            "mysql://root:qd_test@127.0.0.1:53309/qd_test",
        ),
        "10.11.",
    )
    .await;
}

/// The long form of equal-with-`NULL`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "version matrix"]
async fn visual_sqlserver_2019() {
    check(
        Db::server(
            Dialect::SqlServer,
            "QD_TEST_SQLSERVER_2019_URL",
            "sqlserver://qd:qd_test@127.0.0.1:51419/qd_test",
        ),
        "15.0.",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "version matrix"]
async fn visual_sqlserver_2025() {
    check(
        Db::server(
            Dialect::SqlServer,
            "QD_TEST_SQLSERVER_2025_URL",
            "sqlserver://qd:qd_test@127.0.0.1:51425/qd_test",
        ),
        "17.0.",
    )
    .await;
}
