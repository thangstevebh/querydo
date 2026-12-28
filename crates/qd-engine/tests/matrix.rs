//! On the other versions of the matrix: the canvases of `visual_db.rs`, where each statement gives
//! the rows of the one written by hand, and with MongoDB the saves of `document_save_db.rs`, the
//! bulk writes of `document_bulk_db.rs`, the indexes of `document_index_db.rs` and the collections
//! of `document_collection_db.rs`. Ignored by default: start them with
//! `docker compose -f docker/compose.yml --profile matrix up -d --wait` (one SQL Server at a time),
//! then run `cargo test --workspace --test matrix -- --ignored`.

#[allow(dead_code)]
#[path = "../../qd-driver-mongodb/tests/common/server.rs"]
mod server;

#[path = "common/saves.rs"]
mod saves;

#[allow(dead_code)]
#[path = "common/bulks.rs"]
mod bulks;

#[path = "common/indexes.rs"]
mod indexes;

#[path = "common/collections.rs"]
mod collections;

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

macro_rules! bulk_writes {
    ($module:ident, $port:literal) => {
        mod $module {
            use super::bulks;
            use crate::server::Server;

            const SERVER: Server = Server::At($port);

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn a_refusal_in_the_middle_is_told_with_the_true_number() {
                bulks::a_refusal_in_the_middle_is_told_with_the_true_number(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn only_what_was_reviewed_is_changed() {
                bulks::only_what_was_reviewed_is_changed(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn a_lost_connection_is_told_with_the_true_number() {
                bulks::a_lost_connection_is_told_with_the_true_number(SERVER, false).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn a_server_out_of_reach_is_asked_again() {
                bulks::a_server_out_of_reach_is_asked_again(SERVER, false).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn a_cancel_is_told_with_the_true_number() {
                bulks::a_cancel_is_told_with_the_true_number(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn another_collection_of_the_same_name_is_left_alone() {
                bulks::another_collection_of_the_same_name_is_left_alone(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn every_filter_finds_its_documents_again() {
                bulks::every_filter_finds_its_documents_again(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn samples_say_what_a_change_does() {
                bulks::samples_say_what_a_change_does(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn samples_say_when_they_do_not_know() {
                bulks::samples_say_when_they_do_not_know(SERVER).await;
            }
        }
    };
}

bulk_writes!(bulk_mongodb_7_0, 57070);
bulk_writes!(bulk_mongodb_8_0, 57080);
bulk_writes!(bulk_mongodb_8_3, 57083);

/// `$tells`: whether the server says how far an index is.
macro_rules! indexes {
    ($module:ident, $port:literal, $tells:literal) => {
        mod $module {
            use super::indexes;
            use crate::server::Server;

            const SERVER: Server = Server::At($port);

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn an_index_is_followed_and_stopped() {
                indexes::an_index_is_followed_and_stopped(SERVER, $tells).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn a_lost_connection_leaves_the_server_at_work() {
                indexes::a_lost_connection_leaves_the_server_at_work(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn a_collection_that_is_gone_gets_no_index() {
                indexes::a_collection_that_is_gone_gets_no_index(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn a_refusal_says_what_is_in_the_way() {
                indexes::a_refusal_says_what_is_in_the_way(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn indexes_are_made_and_dropped_one_by_one() {
                indexes::indexes_are_made_and_dropped_one_by_one(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn the_rules_are_those_of_the_server() {
                indexes::the_rules_are_those_of_the_server(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn what_is_in_the_way_is_what_the_server_says() {
                indexes::what_is_in_the_way_is_what_the_server_says(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn the_server_deletes_what_was_counted() {
                indexes::the_server_deletes_what_was_counted(SERVER).await;
            }
        }
    };
}

indexes!(indexes_mongodb_7_0, 57070, false);
indexes!(indexes_mongodb_8_0, 57080, false);
indexes!(indexes_mongodb_8_3, 57083, true);

macro_rules! collections {
    ($module:ident, $port:literal) => {
        mod $module {
            use super::collections;
            use crate::server::Server;

            const SERVER: Server = Server::At($port);

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn a_collection_is_made_and_dropped() {
                collections::a_collection_is_made_and_dropped(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn the_names_are_those_of_the_server() {
                collections::the_names_are_those_of_the_server(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn views_are_as_the_plan_said() {
                collections::views_are_as_the_plan_said(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn a_database_goes_with_its_last_collection() {
                collections::a_database_goes_with_its_last_collection(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn another_one_of_the_name_stays() {
                collections::another_one_of_the_name_stays(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn a_lost_connection_is_told_by_what_is_left() {
                collections::a_lost_connection_is_told_by_what_is_left(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn one_that_is_in_use_is_not_waited_for_long() {
                collections::one_that_is_in_use_is_not_waited_for_long(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn an_index_being_built_goes_too() {
                collections::an_index_being_built_goes_too(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn who_may_only_read_is_told() {
                collections::who_may_only_read_is_told(SERVER).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn a_time_series_is_left_alone() {
                collections::a_time_series_is_left_alone(SERVER).await;
            }
        }
    };
}

collections!(collections_mongodb_7_0, 57070);
collections!(collections_mongodb_8_0, 57080);
collections!(collections_mongodb_8_3, 57083);
