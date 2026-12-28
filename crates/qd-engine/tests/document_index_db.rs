//! Indexes made and dropped in the MongoDB 9.0 of `docker/compose.yml`. `matrix.rs` does the same
//! on the other versions.

#[allow(dead_code)]
#[path = "../../qd-driver-mongodb/tests/common/server.rs"]
mod server;

#[allow(dead_code)]
#[path = "common/saves.rs"]
mod saves;

#[allow(dead_code)]
#[path = "common/bulks.rs"]
mod bulks;

#[path = "common/indexes.rs"]
mod indexes;

use server::Server;

#[tokio::test(flavor = "multi_thread")]
async fn an_index_is_followed_and_stopped() {
    indexes::an_index_is_followed_and_stopped(Server::Main, true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_leaves_the_server_at_work() {
    indexes::a_lost_connection_leaves_the_server_at_work(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_collection_that_is_gone_gets_no_index() {
    indexes::a_collection_that_is_gone_gets_no_index(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_says_what_is_in_the_way() {
    indexes::a_refusal_says_what_is_in_the_way(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn indexes_are_made_and_dropped_one_by_one() {
    indexes::indexes_are_made_and_dropped_one_by_one(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rules_are_those_of_the_server() {
    indexes::the_rules_are_those_of_the_server(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_in_the_way_is_what_the_server_says() {
    indexes::what_is_in_the_way_is_what_the_server_says(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "waits up to two minutes for the server"]
async fn the_server_deletes_what_was_counted() {
    indexes::the_server_deletes_what_was_counted(Server::Main).await;
}
