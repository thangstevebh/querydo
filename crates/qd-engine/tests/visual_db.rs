//! Visual Query statements run on the databases of `docker/compose.yml` and a SQLite file, and give
//! the rows of the same statements written by hand. The older versions are in `matrix.rs`.

mod visual_shop;

use qd_sql::Dialect;
use visual_shop::{Db, Shop};

async fn check(db: Db) {
    Shop::new(&db).await.run_all().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres() {
    check(Db::server(
        Dialect::Postgres,
        "QD_TEST_POSTGRES_URL",
        "postgres://qd:qd_test@127.0.0.1:55432/qd_test",
    ))
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql() {
    check(Db::server(
        Dialect::MySql,
        "QD_TEST_MYSQL_ROOT_URL",
        "mysql://root:qd_test@127.0.0.1:53306/qd_test",
    ))
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mariadb() {
    check(Db::server(
        Dialect::MariaDb,
        "QD_TEST_MARIADB_ROOT_URL",
        "mysql://root:qd_test@127.0.0.1:53307/qd_test",
    ))
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite() {
    check(Db::sqlite("main")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlserver() {
    check(Db::server(
        Dialect::SqlServer,
        "QD_TEST_SQLSERVER_URL",
        "sqlserver://qd:qd_test@127.0.0.1:51433/qd_test",
    ))
    .await;
}
