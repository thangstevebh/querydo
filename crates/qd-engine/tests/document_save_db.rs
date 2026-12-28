//! Edited documents saved in the MongoDB 9.0 of `docker/compose.yml`, which has transactions.
//! `matrix.rs` saves on the versions without.

#[allow(dead_code)]
#[path = "../../qd-driver-mongodb/tests/common/server.rs"]
mod server;

#[allow(dead_code)]
#[path = "common/saves.rs"]
mod saves;

use bson::doc;
use qd_core::{DocumentRead, Error};
use qd_engine::{DocumentSaveError, DocumentsReadOnly, Engine, Settings};
use saves::{Shop, secrets};
use server::{DATABASE, Server};

#[tokio::test(flavor = "multi_thread")]
async fn a_change_by_someone_else_is_never_overwritten() {
    saves::a_change_by_someone_else_is_never_overwritten(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_nobody_edited_here_stay_as_others_left_them() {
    saves::keys_nobody_edited_here_stay_as_others_left_them(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn values_are_saved_with_the_kind_they_were_typed_in() {
    saves::values_are_saved_with_the_kind_they_were_typed_in(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_says_why_and_undoes_the_whole_save() {
    saves::a_refusal_says_why_and_what_was_saved(Server::Main, true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn new_documents_arrive_as_they_were_made() {
    saves::new_documents_arrive_as_they_were_made(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_document_to_delete_is_compared_as_a_whole() {
    saves::a_document_to_delete_is_compared_as_a_whole(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ten_thousand_documents_are_deleted_at_once() {
    saves::ten_thousand_documents_are_deleted_at_once(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_save_tells_the_truth() {
    saves::a_cancelled_save_tells_the_truth(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_saves_at_once_do_not_mix() {
    saves::two_saves_at_once_do_not_mix(Server::Main).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_document_another_transaction_holds_is_not_waited_for() {
    let mut shop = Shop::new(Server::Main, "qd_save_busy", doc! {}).await;
    shop.put(vec![doc! { "_id": 1, "n": 1 }, doc! { "_id": 2, "n": 1 }])
        .await;
    let read = shop.read().await;
    let session = bson::Uuid::new();
    let open = |command: bson::Document, start: bool| {
        let mut command = command;
        command.insert("lsid", doc! { "id": session });
        command.insert("txnNumber", 1_i64);
        command.insert("autocommit", false);
        if start {
            command.insert("startTransaction", true);
        }
        command
    };
    let update = doc! { "q": { "_id": 2 }, "u": { "$set": { "n": 2 } } };
    let update = open(doc! { "update": "qd_save_busy", "updates": [update] }, true);
    shop.admin.run(DATABASE, update).await;

    let mine = shop.change("n", Some(("int", "3")));
    let error = shop.save_all(read.clone(), &mine).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Nothing was saved. Another program is changing row 2 right now. Save again in a moment. \
         Your edits are kept."
    );
    // One to delete is held as well.
    let delete = shop.save_edits(shop.deletes(read.clone())).await;
    let said = delete.unwrap_err().to_string();
    let one_of_them = "is changing one of these documents right now";
    assert!(said.contains(one_of_them), "{said}");
    let delete = shop.save_edits(shop.deletes(vec![read[1].clone()])).await;
    let said = delete.unwrap_err().to_string();
    assert!(said.contains("is changing row 1 right now"), "{said}");
    let abort = open(doc! { "abortTransaction": 1 }, false);
    shop.admin.run("admin", abort).await;
    shop.save_all(read, &mine).await.unwrap();
    assert!(
        shop.all()
            .await
            .iter()
            .all(|it| it.get_i32("n").ok() == Some(3))
    );
    shop.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_out_of_reach_leaves_the_save_open_until_it_answers() {
    saves::a_server_out_of_reach_leaves_the_save_open_until_it_answers(Server::Main, true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_that_may_not_write_does_not() {
    let mut shop = Shop::new(Server::Main, "qd_save_reader", doc! {}).await;
    shop.put(vec![doc! { "_id": 1, "status": "a secret" }])
        .await;
    let read = shop.read().await;
    let change = shop.change("status", Some(("string", "mine")));

    let mut config = Server::Main.config("qd");
    config.read_only = true;
    let engine = Engine::with_default_drivers(Settings::default());
    let handle = engine.open_documents(&config, &secrets()).await.unwrap();
    let find = DocumentRead::default();
    let why = handle.editable(&shop.collection, &find);
    assert_eq!(why, Err(DocumentsReadOnly::Connection));
    let edits = shop.edits(vec![(read[0].clone(), vec![change.clone()])]);
    let refused = handle.prepare_save(edits.clone()).unwrap_err();
    let why = DocumentsReadOnly::Connection;
    assert_eq!(refused, DocumentSaveError::ReadOnly(why));
    // Not even with a plan from elsewhere.
    let plan = shop.handle.prepare_save(edits.clone()).unwrap();
    let refused = handle.save(std::sync::Arc::new(plan)).await.unwrap_err();
    let why = Error::ReadOnlyConnection;
    assert_eq!(refused, DocumentSaveError::Query(why));

    let reader = saves::open(&Server::Main.config("qd_read")).await;
    let plan = reader.prepare_save(edits).unwrap();
    let refused = reader.save(std::sync::Arc::new(plan)).await.unwrap_err();
    assert_eq!(
        refused.to_string(),
        "Nothing was saved. Row 1: not authorized on qd_test to change documents. Your edits are \
         kept."
    );
    for (row, edits) in [
        ("Row 1", shop.deletes(read)),
        (
            "New row 1",
            shop.inserts(vec![shop.new_document(None, Vec::new())]),
        ),
    ] {
        let plan = reader.prepare_save(edits).unwrap();
        let refused = reader.save(std::sync::Arc::new(plan)).await.unwrap_err();
        let said = format!("{row}: not authorized on qd_test to change documents.");
        assert!(refused.to_string().contains(&said), "{refused}");
    }
    let all = shop.all().await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].get_str("status").unwrap(), "a secret");
    shop.end().await;
}
