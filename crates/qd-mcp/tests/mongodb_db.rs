//! The tools on the MongoDB 9.0 of `docker/compose.yml`: what they show is what is there, a checked
//! query is not run, and no value of a document is in an answer or in the log.

mod common;
#[path = "common/mongodb.rs"]
mod mongodb;

use mongodb::server::Server;

#[tokio::test(flavor = "multi_thread")]
async fn the_real_server_shows_the_same() {
    mongodb::works(Server::Main).await;
}
