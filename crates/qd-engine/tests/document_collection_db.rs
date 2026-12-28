//! Collections and views made and dropped in the MongoDB 9.0 of `docker/compose.yml`. `matrix.rs`
//! does the same on the other versions.

#[allow(dead_code)]
#[path = "../../qd-driver-mongodb/tests/common/server.rs"]
mod server;

#[allow(dead_code)]
#[path = "common/saves.rs"]
mod saves;

#[path = "common/collections.rs"]
mod collections;

use server::Server;

#[tokio::test(flavor = "multi_thread")]
async fn a_collection_is_made_and_dropped() {
    collections::a_collection_is_made_and_dropped(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_names_are_those_of_the_server() {
    collections::the_names_are_those_of_the_server(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn views_are_as_the_plan_said() {
    collections::views_are_as_the_plan_said(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_goes_with_its_last_collection() {
    collections::a_database_goes_with_its_last_collection(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn another_one_of_the_name_stays() {
    collections::another_one_of_the_name_stays(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_is_told_by_what_is_left() {
    collections::a_lost_connection_is_told_by_what_is_left(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_that_is_in_use_is_not_waited_for_long() {
    collections::one_that_is_in_use_is_not_waited_for_long(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_index_being_built_goes_too() {
    collections::an_index_being_built_goes_too(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn who_may_only_read_is_told() {
    collections::who_may_only_read_is_told(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_time_series_is_left_alone() {
    collections::a_time_series_is_left_alone(Server::Main).await;
}
