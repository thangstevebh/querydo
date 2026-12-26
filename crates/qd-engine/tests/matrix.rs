//! On the other versions of the matrix: the canvases of `visual_db.rs`, where each statement gives
//! the rows of the one written by hand, and the saves of `document_save_db.rs`. Ignored by default: start them with
//! `docker compose -f docker/compose.yml --profile matrix up -d --wait` (one SQL Server at a time),
//! then run `cargo test --workspace --test matrix -- --ignored`.

#[allow(dead_code)]
#[path = "../../qd-driver-mongodb/tests/common/server.rs"]
mod server;

#[path = "common/saves.rs"]
mod saves;

mod visual_shop;

use qd_sql::Dialect;
use server::Server;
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

/// A server on its own, which has no transactions.
async fn save_documents(server: Server, version: &str) {
    let handle = saves::open(&server.config("qd")).await;
    let found = handle.server().version.clone();
    assert!(found.starts_with(version), "{found}, not {version}");
    handle.close().await.unwrap();
    tokio::join!(
        saves::a_change_by_someone_else_is_never_overwritten(server),
        saves::keys_nobody_edited_here_stay_as_others_left_them(server),
        saves::values_are_saved_with_the_kind_they_were_typed_in(server),
        saves::a_refusal_says_why_and_what_was_saved(server, false),
        saves::new_documents_arrive_as_they_were_made(server),
        saves::a_document_to_delete_is_compared_as_a_whole(server),
        saves::ten_thousand_documents_are_deleted_at_once(server),
        saves::a_cancelled_save_tells_the_truth(server),
        saves::two_saves_at_once_do_not_mix(server),
        saves::a_server_out_of_reach_leaves_the_save_open_until_it_answers(server, false),
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "version matrix"]
async fn save_documents_mongodb_7_0() {
    save_documents(Server::At(57070), "7.0.").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "version matrix"]
async fn save_documents_mongodb_8_0() {
    save_documents(Server::At(57080), "8.0.").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "version matrix"]
async fn save_documents_mongodb_8_3() {
    save_documents(Server::At(57083), "8.3.").await;
}
