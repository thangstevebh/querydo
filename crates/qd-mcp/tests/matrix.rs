//! The tools on the other versions of MongoDB: 7.0, 8.0 and 8.3 of the matrix profile, off unless
//! started with `docker compose -f docker/compose.yml --profile matrix up -d --wait mongodb-7.0
//! mongodb-8.0 mongodb-8.3`, run with `cargo test --workspace --test matrix -- --ignored`.

mod common;
#[path = "common/mongodb.rs"]
mod mongodb;

use mongodb::server::Server;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "version matrix: needs mongodb-7.0 of the matrix profile"]
async fn mongodb_7_0() {
    mongodb::works(Server::At(57070)).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "version matrix: needs mongodb-8.0 of the matrix profile"]
async fn mongodb_8_0() {
    mongodb::works(Server::At(57080)).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "version matrix: needs mongodb-8.3 of the matrix profile"]
async fn mongodb_8_3() {
    mongodb::works(Server::At(57083)).await;
}
