//! Changes of many documents in the MongoDB 9.0 of `docker/compose.yml`, which has transactions.
//! `matrix.rs` runs them on the versions without.

#[allow(dead_code)]
#[path = "../../qd-driver-mongodb/tests/common/server.rs"]
mod server;

#[allow(dead_code)]
#[path = "common/saves.rs"]
mod saves;

#[path = "common/bulks.rs"]
mod bulks;

use std::time::{Duration, Instant};

use bson::doc;
use bulks::{BULK, Shop};
use qd_engine::{BulkStop, BulkWay};
use server::Server;

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_in_the_middle_is_told_with_the_true_number() {
    bulks::a_refusal_in_the_middle_is_told_with_the_true_number(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_what_was_reviewed_is_changed() {
    bulks::only_what_was_reviewed_is_changed(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_is_told_with_the_true_number() {
    bulks::a_lost_connection_is_told_with_the_true_number(Server::Main, true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_out_of_reach_is_asked_again() {
    bulks::a_server_out_of_reach_is_asked_again(Server::Main, true).await;
}

/// A transaction can't write to a capped collection.
#[tokio::test(flavor = "multi_thread")]
async fn a_capped_collection_is_changed_one_document_after_another() {
    let mut shop = Shop::new(Server::Main, "capped", Vec::new()).await;
    shop.ask(doc! { "drop": "capped" }).await;
    let rules = doc! { "total": { "$lt": 100 } };
    let create = doc! { "create": "capped", "capped": true, "size": 1_000_000, "validator": rules };
    shop.ask(create).await;
    let order = |n: i32| doc! { "_id": n, "total": if n == 7 { 95 } else { 10 } };
    let documents: Vec<_> = (0..20).map(order).collect();
    shop.ask(doc! { "insert": "capped", "documents": documents })
        .await;
    let mut collections = shop.handle.collections(BULK).await.unwrap().into_iter();
    shop.collection = collections.find(|it| it.name == "capped").unwrap();
    assert!(shop.collection.capped);

    let plan = shop.plan("{total: {$gt: 0}}", "{$inc: {total: 5}}").await;
    let plan = plan.unwrap();
    assert_eq!(plan.way(), BulkWay::Each);
    let run = shop.handle.run_bulk(&plan, None).unwrap();
    let end = run.end().await.unwrap().unwrap_err();
    let start = "Updated 7 of 20 documents, then stopped. The server refused document 7: ";
    assert!(end.to_string().starts_with(start), "{end}");
    assert_eq!(shop.count(doc! { "total": 15 }).await, 7);
    shop.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_is_told_with_the_true_number() {
    bulks::a_cancel_is_told_with_the_true_number(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn another_collection_of_the_same_name_is_left_alone() {
    bulks::another_collection_of_the_same_name_is_left_alone(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_filter_finds_its_documents_again() {
    bulks::every_filter_finds_its_documents_again(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn samples_say_what_a_change_does() {
    bulks::samples_say_what_a_change_does(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn samples_say_when_they_do_not_know() {
    bulks::samples_say_when_they_do_not_know(Server::Main).await;
}

/// A transaction of another program holds one of the documents: for a while, then for longer than
/// a run waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_document_another_program_holds_is_waited_for() {
    let documents = (0..20).map(|n| doc! { "_id": n, "n": 0 }).collect();
    let mut shop = Shop::new(Server::Main, "held", documents).await;
    let session = bson::Uuid::new();
    let hold = |number: i64| {
        doc! {
            "update": "held", "updates": [{ "q": { "_id": 9 }, "u": { "$set": { "m": number } } }],
            "lsid": { "id": session }, "txnNumber": number, "autocommit": false,
            "startTransaction": true,
        }
    };
    let release = |number: i64| {
        doc! {
            "abortTransaction": 1, "lsid": { "id": session }, "txnNumber": number,
            "autocommit": false,
        }
    };
    let plan = shop.plan("{}", "{$inc: {n: 1}}").await.unwrap();
    assert_eq!(plan.way(), BulkWay::Together);
    shop.admin.run(BULK, hold(1)).await;
    let run = shop.handle.run_bulk(&plan, Some("held")).unwrap();
    tokio::time::sleep(Duration::from_millis(700)).await;
    shop.admin.run("admin", release(1)).await;
    let end = run.end().await.unwrap().unwrap();
    assert_eq!(end.count.changed, 20);
    assert!(end.elapsed >= Duration::from_millis(600));

    let plan = shop.plan("{}", "{$inc: {n: 1}}").await.unwrap();
    shop.admin.run(BULK, hold(2)).await;
    let asked = Instant::now();
    let run = shop.handle.run_bulk(&plan, Some("held")).unwrap();
    let end = run.end().await.unwrap().unwrap_err();
    assert_eq!(end.why, BulkStop::Busy);
    assert!(asked.elapsed() >= Duration::from_secs(5));
    shop.admin.run("admin", release(2)).await;
    assert_eq!(shop.count(doc! { "n": 1 }).await, 20);
    shop.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_user_who_may_only_read_changes_nothing() {
    // The one there is reads `qd_test`, where nothing may be changed either.
    let handle = saves::open(&Server::Main.config("qd_read")).await;
    let mut shop = saves::Shop::new(Server::Main, "qd_bulk_reader", doc! {}).await;
    shop.put(vec![doc! { "_id": 1, "n": 1 }]).await;
    let texts = handle.texts();
    let bulk = qd_engine::Bulk {
        name: shop.name.clone(),
        collection: shop.collection.clone(),
        server: "shop-dev".into(),
        filter: texts.read_filter("{n: 1}").unwrap(),
        work: qd_core::BulkWork::Update(texts.read_change("{$set: {n: 2}}").unwrap()),
        production: false,
    };
    let plan = handle.prepare_bulk(bulk).unwrap().plan().await.unwrap();
    let run = handle.run_bulk(&plan, None).unwrap();
    let end = run.end().await.unwrap().unwrap_err();
    assert_eq!(
        end.to_string(),
        "Nothing was changed. This user may not update qd_test.qd_bulk_reader on this server."
    );
    assert_eq!(shop.all().await[0].get_i32("n").unwrap(), 1);
    shop.end().await;
}

/// `QD_BULK_PORT` names a server of the matrix instead.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "timing; run in release"]
async fn a_million_documents() {
    let port = std::env::var("QD_BULK_PORT").ok();
    let server = port.map_or(Server::Main, |port| Server::At(port.parse().unwrap()));
    bulks::timings(server).await;
}
