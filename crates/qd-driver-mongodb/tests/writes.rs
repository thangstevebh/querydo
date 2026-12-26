//! What a writer sends, and what it makes of the answers, on a server made here that can fail at
//! every step. The saves themselves are tested with the engine, on real servers.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use bson::{Bson, Document, doc};
use common::bytes;
use common::fake::{Fake, Login, Reply, Seen, Shop, fake, is_look, list, number_of, refused};
use qd_core::{
    CollectionName, ConnectionConfig, DocumentUpdate, DocumentValue, Error, RefusedWrites, Result,
    WriteRefusal, Written,
};
use qd_driver::{Direct, DocumentDriver, DocumentWriter, Settled};
use qd_driver_mongodb::MongoDbDriver;

const PASSWORD: &str = "never-shown";

/// What a writer may send besides what makes the connection.
const WRITES: [(&str, &[&str]); 9] = [
    ("find", &["filter", "batchSize"]),
    ("getMore", &["collection", "batchSize"]),
    ("update", &["updates"]),
    ("insert", &["documents"]),
    ("delete", &["deletes", "ordered"]),
    (
        "listCollections",
        &["filter", "nameOnly", "authorizedCollections"],
    ),
    ("commitTransaction", &[]),
    ("abortTransaction", &[]),
    ("endSessions", &[]),
];
const TOGETHER: [&str; 3] = ["lsid", "txnNumber", "autocommit"];

fn orders() -> CollectionName {
    CollectionName::new("shop", "orders")
}

/// A replica set of one, which says who asks.
fn set(count: i64) -> Shop {
    let mut shop = Shop::new(count).of_process(1);
    shop.hello.insert("setName", "rs0");
    shop
}

fn done(seen: &Seen) -> Option<Reply> {
    match seen.name() {
        "update" => Some(doc! { "n": 1, "nModified": 1, "ok": 1.0 }.into()),
        "insert" | "delete" => Some(doc! { "n": 1, "ok": 1.0 }.into()),
        "listCollections" => {
            let found = doc! { "name": "orders", "type": "collection" };
            Some(list("shop.$cmd.listCollections", vec![found]))
        }
        "commitTransaction" | "abortTransaction" | "endSessions" => Some(doc! { "ok": 1.0 }.into()),
        _ => None,
    }
}

/// `special` answers first, then the writes are done, and `shop` answers the rest. What runs is
/// stopped at once.
async fn server<F>(mut shop: Shop, mut special: F) -> Fake
where
    F: FnMut(&Seen) -> Option<Reply> + Send + 'static,
{
    let mut running = true;
    fake(move |seen| {
        if let Some(answer) = special(seen) {
            return answer;
        }
        if is_look(&seen.command) && !std::mem::take(&mut running) {
            return list("admin.$cmd.aggregate", Vec::new());
        }
        let login = shop.login.as_ref();
        let known = login.is_none_or(|login| login.done.contains(&seen.connection));
        let answer = done(seen).filter(|_| known);
        answer.unwrap_or_else(|| shop.answer(seen))
    })
    .await
}

fn writer(url: &str) -> Result<Box<dyn DocumentWriter>> {
    let (config, secret) = ConnectionConfig::from_url(url).unwrap();
    MongoDbDriver::default().writer(&config, secret.as_ref(), Arc::new(Direct))
}

async fn connected(fake: &Fake) -> Box<dyn DocumentWriter> {
    let mut writer = writer(&format!("{}/?connect_timeout=1", fake.url())).unwrap();
    writer.connect().await.unwrap();
    writer
}

fn update() -> DocumentUpdate {
    DocumentUpdate {
        filter: bytes(&doc! { "_id": 1, "status": "paid" }),
        update: bytes(&doc! { "$set": { "status": "sent" } }),
        text: "db.orders.updateOne(…)".into(),
    }
}

fn ids(ids: std::ops::Range<i32>) -> Vec<DocumentValue> {
    ids.map(|id| DocumentValue(bytes(&doc! { "v": id })))
        .collect()
}

fn sent(fake: &Fake, name: &str) -> Vec<Document> {
    let seen = fake.seen().into_iter();
    seen.filter(|seen| seen.name() == name)
        .map(|seen| seen.command)
        .collect()
}

fn lost<T: std::fmt::Debug>(answer: Result<T>) {
    let lost = matches!(answer, Err(Error::ConnectionLost { .. }));
    assert!(lost, "{answer:?}");
}

#[tokio::test]
async fn a_save_sends_only_the_commands_of_its_list() {
    let mut shop = set(250);
    shop.login = Some(Login::new("ann", PASSWORD));
    let fake = server(shop, |_| None).await;
    let url = fake
        .url()
        .replacen("127", &format!("ann:{PASSWORD}@127"), 1);
    let mut writer = writer(&url).unwrap();
    writer.connect().await.unwrap();
    assert!(writer.has_transactions());
    writer.begin().unwrap();
    let name = orders();
    let ids = ids(0..100);
    let read = writer.documents(&name, &ids, None).await.unwrap();
    assert_eq!(read.iter().map(|it| it.len()).sum::<usize>(), 250);
    for _ in 0..2 {
        let written = writer.update(&name, &update()).await.unwrap();
        assert_eq!(written, Written::Saved);
    }
    assert_eq!(writer.commit().await.unwrap(), Written::Saved);
    writer.documents(&name, &ids, None).await.unwrap();
    writer.rest().await;

    assert_eq!(
        fake.commands(),
        [
            "find",
            "getMore",
            "getMore",
            "update",
            "update",
            "commitTransaction",
            "find",
            "getMore",
            "getMore",
            "endSessions"
        ]
    );

    let first = &sent(&fake, "find")[0];
    let mut wanted = doc! {
        "find": "orders",
        "filter": { "_id": { "$in": (0..100).collect::<Vec<i32>>() } },
        "batchSize": 100_i64,
        "lsid": first.get("lsid").cloned(), "txnNumber": 1_i64, "autocommit": false,
        "startTransaction": true, "$db": "shop",
    };
    assert_eq!(first, &wanted);
    let updated = &sent(&fake, "update")[0];
    wanted = doc! {
        "update": "orders",
        "updates": [{
            "q": { "_id": 1, "status": "paid" }, "u": { "$set": { "status": "sent" } },
            "multi": false, "upsert": false,
        }],
        "lsid": first.get("lsid").cloned(), "txnNumber": 1_i64, "autocommit": false, "$db": "shop",
    };
    assert_eq!(updated, &wanted);
    assert_eq!(
        sent(&fake, "commitTransaction")[0],
        doc! {
            "commitTransaction": 1,
            "lsid": first.get("lsid").cloned(), "txnNumber": 1_i64, "autocommit": false,
            "$db": "admin",
        }
    );
    let after = &sent(&fake, "find")[1];
    assert!(!after.contains_key("lsid"), "{after}");
    let ended = &sent(&fake, "endSessions")[0];
    let session = first.get("lsid").cloned().unwrap();
    assert_eq!(ended, &doc! { "endSessions": [session], "$db": "admin" });
    assert!(!format!("{:?}", fake.seen()).contains(PASSWORD));
}

#[tokio::test]
async fn what_the_writer_sends_is_a_closed_list() {
    // Every way through the writer there is, on a server that loses one answer of each kind.
    let mut all = BTreeSet::new();
    for loses in [
        "",
        "find",
        "update",
        "insert",
        "delete",
        "listCollections",
        "commitTransaction",
        "abortTransaction",
    ] {
        for together in [false, true] {
            let mut loses = Some(loses).filter(|it| !it.is_empty());
            let fake = server(set(3), move |seen| {
                (loses == Some(seen.name())).then(|| {
                    loses = None;
                    Reply::Close
                })
            })
            .await;
            let mut writer = connected(&fake).await;
            let _ = writer.exists(&orders()).await;
            if together {
                writer.begin().unwrap();
            }
            let filter = bytes(&doc! { "status": "paid" });
            let _ = writer.documents(&orders(), &ids(1..2), Some(&filter)).await;
            let _ = writer.delete(&orders(), &ids(1..3)).await;
            let _ = writer.update(&orders(), &update()).await;
            let _ = writer.insert(&orders(), &filter).await;
            if together {
                let _ = writer.commit().await;
            }
            let _ = writer.settle().await;
            writer.rest().await;
            for seen in fake.seen() {
                let known = matches!(seen.name(), "hello" | "explain" | "killOp");
                if known || is_look(&seen.command) {
                    continue;
                }
                let (name, allowed) = WRITES
                    .iter()
                    .find(|(name, _)| *name == seen.name())
                    .unwrap_or_else(|| panic!("{} was sent", seen.command));
                for key in seen.command.keys().skip(1) {
                    let key = key.as_str();
                    let fits = allowed.contains(&key)
                        || key == "$db"
                        || together && (TOGETHER.contains(&key) || key == "startTransaction");
                    assert!(fits, "`{key}` in {}", seen.command);
                }
                all.insert(*name);
            }
        }
    }
    let known: BTreeSet<_> = WRITES.iter().map(|(name, _)| *name).collect();
    assert_eq!(all, known);
}

#[tokio::test]
async fn a_read_only_connection_has_no_writer() {
    let mut config = ConnectionConfig::from_url("mongodb://127.0.0.1").unwrap().0;
    config.read_only = true;
    let writer = MongoDbDriver::default().writer(&config, None, Arc::new(Direct));
    let refused = writer.err().unwrap();
    assert_eq!(refused, Error::ReadOnlyConnection);
}

#[tokio::test]
async fn a_server_says_whether_it_has_transactions() {
    for (hello, has) in [
        (doc! {}, false),
        (doc! { "setName": "rs0" }, true),
        (doc! { "msg": "isdbgrid" }, true),
    ] {
        let mut shop = Shop::new(1);
        shop.hello.extend(hello.clone());
        let fake = server(shop, |_| None).await;
        let writer = connected(&fake).await;
        assert_eq!(writer.has_transactions(), has, "{hello}");
        let config = ConnectionConfig::from_url(&fake.url()).unwrap().0;
        let driver = MongoDbDriver::default();
        let session = driver.connect(&config, None, Arc::new(Direct));
        assert_eq!(session.await.unwrap().has_transactions(), has, "{hello}");
    }
}

#[tokio::test]
async fn only_a_primary_is_written_to() {
    let mut shop = set(1);
    shop.hello
        .extend(doc! { "isWritablePrimary": false, "secondary": true });
    let fake = server(shop, |_| None).await;
    let mut writer = writer(&fake.url()).unwrap();
    let refused = writer.connect().await.unwrap_err();
    writer.rest().await;
    assert!(refused.to_string().contains("primary"), "{refused}");
    assert!(sent(&fake, "update").is_empty());
}

#[tokio::test]
async fn an_answer_to_an_update_is_read() {
    let refused_with =
        |error: Document| doc! { "n": 0, "nModified": 0, "writeErrors": [error], "ok": 1.0 };
    let refusal = |busy, said: &str| {
        Written::Refused(WriteRefusal {
            busy,
            keys: Vec::new(),
            said: said.into(),
        })
    };
    for (answer, written) in [
        (doc! { "n": 1, "nModified": 1, "ok": 1.0 }, Written::Saved),
        // Another program had set the same value.
        (doc! { "n": 1, "nModified": 0, "ok": 1.0 }, Written::Saved),
        (
            doc! { "n": 0, "nModified": 0, "ok": 1.0 },
            Written::NotFound,
        ),
        (
            refused_with(doc! { "index": 0, "code": 10_334, "errmsg": "too large." }),
            refusal(false, "too large"),
        ),
        (
            refused_with(doc! { "index": 0, "code": 112, "errmsg": "WriteConflict" }),
            refusal(true, "WriteConflict"),
        ),
        (
            doc! {
                "ok": 0.0, "code": 112, "codeName": "WriteConflict", "errmsg": "yielding is off",
                "errorLabels": ["TransientTransactionError"],
            },
            refusal(true, "yielding is off"),
        ),
        (
            doc! {
                "ok": 0.0, "code": 13, "codeName": "Unauthorized",
                "errmsg": "not authorized on shop to execute command { update: \"orders\", q: 1 }",
            },
            refusal(false, "not authorized on shop to change documents"),
        ),
    ] {
        let told = answer.to_string();
        let fake = server(set(1), move |seen| {
            (seen.name() == "update").then(|| answer.clone().into())
        })
        .await;
        let mut writer = connected(&fake).await;
        let found = writer.update(&orders(), &update()).await;
        assert_eq!(found.unwrap(), written, "{told}");
    }
    // A server that is not the primary any more may have passed it on, or not.
    let fake = server(set(1), |seen| {
        (seen.name() == "update").then(|| refused(10_107, "NotWritablePrimary", "not primary"))
    })
    .await;
    let mut writer = connected(&fake).await;
    lost(writer.update(&orders(), &update()).await);
}

#[tokio::test]
async fn documents_are_inserted_and_deleted_by_the_commands_the_user_read() {
    let fake = server(set(1), |_| None).await;
    let mut writer = connected(&fake).await;
    writer.begin().unwrap();
    let new = bytes(&doc! { "_id": 7, "status": "new" });
    let inserted = writer.insert(&orders(), &new).await.unwrap();
    assert_eq!(inserted, Written::Saved);
    // One of them was gone: that is what was asked for.
    assert_eq!(writer.delete(&orders(), &ids(1..3)).await.unwrap(), None);
    let filter = bytes(&doc! { "status": "paid" });
    let (name, ids) = (orders(), ids(1..3));
    let kept = writer.documents(&name, &ids, Some(&filter));
    kept.await.unwrap();
    writer.commit().await.unwrap();

    let insert = &sent(&fake, "insert")[0];
    let mut wanted = doc! {
        "insert": "orders", "documents": [{ "_id": 7, "status": "new" }],
        "lsid": insert.get("lsid").cloned(), "txnNumber": 1_i64, "autocommit": false,
        "startTransaction": true, "$db": "shop",
    };
    assert_eq!(insert, &wanted);
    wanted = doc! {
        "delete": "orders",
        "deletes": [{ "q": { "_id": 1 }, "limit": 1 }, { "q": { "_id": 2 }, "limit": 1 }],
        "ordered": true,
        "lsid": insert.get("lsid").cloned(), "txnNumber": 1_i64, "autocommit": false, "$db": "shop",
    };
    assert_eq!(sent(&fake, "delete")[0], wanted);
    let find = &sent(&fake, "find")[0];
    assert_eq!(
        find.get_document("filter").unwrap(),
        &doc! { "$and": [{ "_id": { "$in": [1, 2] } }, { "status": "paid" }] }
    );
}

#[tokio::test]
async fn a_refused_insert_or_delete_says_which_and_why() {
    let refusal = |busy, keys: &[&str], said: &str| WriteRefusal {
        busy,
        keys: keys.iter().map(|key| key.to_string()).collect(),
        said: said.into(),
    };
    let fake = server(set(1), |seen| match seen.name() {
        "insert" => Some(
            doc! {
                "n": 0, "ok": 1.0, "writeErrors": [{
                    "index": 0, "code": 11_000, "keyPattern": { "number": 1 },
                    "keyValue": { "number": 17 },
                    "errmsg": "E11000 duplicate key error collection: shop.orders index: number_1 \
                               dup key: { number: 17 }",
                }],
            }
            .into(),
        ),
        "delete" => Some(
            doc! {
                "n": 2, "ok": 1.0,
                "writeErrors": [{ "index": 2, "code": 112, "errmsg": "WriteConflict" }],
            }
            .into(),
        ),
        _ => None,
    })
    .await;
    let mut writer = connected(&fake).await;
    let new = bytes(&doc! { "_id": 7, "number": 17 });
    assert_eq!(
        writer.insert(&orders(), &new).await.unwrap(),
        Written::Refused(refusal(
            false,
            &["number"],
            "another document already has number: 17 (unique index number_1)"
        ))
    );
    assert_eq!(
        writer.delete(&orders(), &ids(0..5)).await.unwrap(),
        Some(RefusedWrites {
            from: Some(2),
            refusal: refusal(true, &[], "WriteConflict"),
        })
    );

    // The command as a whole.
    let fake = server(set(1), |seen| {
        matches!(seen.name(), "insert" | "delete").then(|| {
            let said = "not authorized on shop to execute command { delete: \"orders\", q: 1 }";
            refused(13, "Unauthorized", said)
        })
    })
    .await;
    let mut writer = connected(&fake).await;
    let said = refusal(false, &[], "not authorized on shop to change documents");
    assert_eq!(
        writer.insert(&orders(), &new).await.unwrap(),
        Written::Refused(said.clone())
    );
    assert_eq!(
        writer.delete(&orders(), &ids(0..5)).await.unwrap(),
        Some(RefusedWrites {
            from: None,
            refusal: said,
        })
    );
}

#[tokio::test]
async fn a_collection_is_asked_about_outside_the_transaction() {
    let mut there = false;
    let fake = server(set(1), move |seen| {
        (seen.name() == "listCollections" && !std::mem::replace(&mut there, true))
            .then(|| list("shop.$cmd.listCollections", Vec::new()))
    })
    .await;
    let mut writer = connected(&fake).await;
    assert!(!writer.exists(&orders()).await.unwrap());
    assert!(writer.exists(&orders()).await.unwrap());
    let wanted = doc! {
        "listCollections": 1, "filter": { "name": "orders" }, "nameOnly": true,
        "authorizedCollections": true, "$db": "shop",
    };
    assert_eq!(sent(&fake, "listCollections"), [wanted.clone(), wanted]);

    // A transaction that a save before could not end is none of its business.
    let (fake, mut writer) = after_a_lost_commit(|| Reply::Close).await;
    lost(writer.settle().await);
    writer.connect().await.unwrap();
    assert!(writer.exists(&orders()).await.unwrap());
    assert!(!sent(&fake, "listCollections")[0].contains_key("lsid"));

    let fake = server(set(1), |seen| {
        (seen.name() == "listCollections").then(|| refused(13, "Unauthorized", "not authorized"))
    })
    .await;
    let mut writer = connected(&fake).await;
    let refused = writer.exists(&orders()).await.unwrap_err();
    assert!(refused.to_string().contains("not authorized"), "{refused}");
}

#[tokio::test]
async fn nothing_is_sent_twice_when_no_answer_comes() {
    for (name, together) in [
        ("update", false),
        ("update", true),
        ("insert", false),
        ("insert", true),
        ("delete", false),
        ("delete", true),
        ("commitTransaction", true),
    ] {
        let fake = server(set(1), move |seen| {
            (seen.name() == name).then_some(Reply::Close)
        })
        .await;
        let mut writer = connected(&fake).await;
        if together {
            writer.begin().unwrap();
        }
        match name {
            "update" => lost(writer.update(&orders(), &update()).await),
            "insert" => lost(writer.insert(&orders(), &update().filter).await),
            "delete" => lost(writer.delete(&orders(), &ids(1..3)).await),
            _ => {
                writer.update(&orders(), &update()).await.unwrap();
                lost(writer.commit().await);
            }
        }
        assert_eq!(sent(&fake, name).len(), 1, "{name}");
    }
}

/// Answers the commit with the end of the connection, and the question after it with `answer`.
async fn after_a_lost_commit(answer: fn() -> Reply) -> (Fake, Box<dyn DocumentWriter>) {
    let fake = server(set(1), move |seen| match seen.name() {
        "commitTransaction" => Some(Reply::Close),
        "abortTransaction" => Some(answer()),
        _ => None,
    })
    .await;
    let mut writer = connected(&fake).await;
    writer.begin().unwrap();
    writer.update(&orders(), &update()).await.unwrap();
    lost(writer.commit().await);
    (fake, writer)
}

#[tokio::test]
async fn an_abort_tells_what_became_of_a_commit() {
    let cases: [(fn() -> Reply, Settled); 3] = [
        (
            || {
                refused(
                    256,
                    "TransactionCommitted",
                    "Transaction 1 has been committed.",
                )
            },
            Settled::Committed,
        ),
        (
            || refused(251, "NoSuchTransaction", "Transaction 1 has been aborted."),
            Settled::GivenUp,
        ),
        (|| doc! { "ok": 1.0 }.into(), Settled::GivenUp),
    ];
    for (answer, settled) in cases {
        let (fake, mut writer) = after_a_lost_commit(answer).await;
        assert_eq!(writer.settle().await.unwrap(), settled);
        writer.rest().await;
        let committed = &sent(&fake, "commitTransaction")[0];
        let aborted = sent(&fake, "abortTransaction");
        assert_eq!(
            aborted.len(),
            1,
            "it is over, and `rest` has nothing to give up"
        );
        for key in TOGETHER {
            assert_eq!(aborted[0].get(key), committed.get(key));
        }
        assert_eq!(sent(&fake, "endSessions").len(), 1);
    }
}

#[tokio::test]
async fn a_transaction_the_server_never_ended_makes_room_for_the_next() {
    let (fake, mut writer) = after_a_lost_commit(|| Reply::Close).await;
    lost(writer.settle().await);
    lost(writer.settle().await);
    writer.rest().await;
    assert_eq!(sent(&fake, "abortTransaction").len(), 3);
    assert!(sent(&fake, "endSessions").is_empty());

    writer.connect().await.unwrap();
    writer.begin().unwrap();
    writer.update(&orders(), &update()).await.unwrap();
    let updates = sent(&fake, "update");
    let number = |update: &Document| update.get_i64("txnNumber").unwrap();
    assert_eq!(updates[0].get("lsid"), updates[1].get("lsid"));
    assert_eq!((number(&updates[0]), number(&updates[1])), (1, 2));
    assert!(updates[1].get_bool("startTransaction").unwrap());
}

#[tokio::test]
async fn one_that_is_over_leaves_the_next_a_session_of_its_own() {
    let fake = server(set(1), |_| None).await;
    let mut writer = connected(&fake).await;
    for _ in 0..2 {
        writer.connect().await.unwrap();
        writer.begin().unwrap();
        writer.update(&orders(), &update()).await.unwrap();
        writer.commit().await.unwrap();
        writer.rest().await;
    }
    let updates = sent(&fake, "update");
    assert_ne!(updates[0].get("lsid"), updates[1].get("lsid"));
    assert!(
        updates
            .iter()
            .all(|it| it.get_i64("txnNumber").unwrap() == 1)
    );

    // One given up on the way, with the server there.
    writer.connect().await.unwrap();
    writer.begin().unwrap();
    writer.update(&orders(), &update()).await.unwrap();
    writer.rest().await;
    let names = fake.commands();
    assert_eq!(
        names[names.len() - 2..],
        ["abortTransaction", "endSessions"]
    );
}

#[tokio::test]
async fn a_commit_the_server_is_not_sure_of_is_not_taken_for_refused() {
    let unsure = || {
        doc! {
            "ok": 0.0, "code": 91, "codeName": "ShutdownInProgress", "errmsg": "shutting down",
            "errorLabels": ["UnknownTransactionCommitResult"],
        }
    };
    let fake = server(set(1), move |seen| {
        (seen.name() == "commitTransaction").then(|| unsure().into())
    })
    .await;
    let mut writer = connected(&fake).await;
    writer.begin().unwrap();
    writer.update(&orders(), &update()).await.unwrap();
    lost(writer.commit().await);

    let fake = server(set(1), |seen| {
        let gone = || refused(251, "NoSuchTransaction", "Transaction 1 has been aborted.");
        (seen.name() == "commitTransaction").then(gone)
    })
    .await;
    let mut writer = connected(&fake).await;
    writer.begin().unwrap();
    writer.update(&orders(), &update()).await.unwrap();
    let Written::Refused(refusal) = writer.commit().await.unwrap() else {
        panic!("it was refused");
    };
    assert_eq!(refusal.said, "Transaction 1 has been aborted");
    assert!(!refusal.busy);
}

#[tokio::test]
async fn a_write_without_an_answer_is_stopped_before_anyone_looks() {
    let mut looks = 0;
    let fake = server(set(1), move |seen| {
        if seen.name() == "update" {
            return Some(Reply::Close);
        }
        // It takes the server a moment to stop.
        is_look(&seen.command).then(|| {
            looks += 1;
            let running = vec![doc! { "opid": 4_321 }];
            list(
                "admin.$cmd.aggregate",
                if looks < 3 { running } else { Vec::new() },
            )
        })
    })
    .await;
    let mut writer = connected(&fake).await;
    lost(writer.update(&orders(), &update()).await);
    assert_eq!(writer.settle().await.unwrap(), Settled::Read);
    let names = fake.commands();
    let stopping = ["aggregate", "killOp", "aggregate", "killOp", "aggregate"];
    assert_eq!(names[1..], stopping);
    let look = &sent(&fake, "aggregate")[0];
    let number = format!(r#""connectionId": {} "#, number_of(0));
    assert!(look.to_string().contains(&number), "{look}");
    writer.documents(&orders(), &ids(1..2), None).await.unwrap();

    // One that does not say who asks cannot tell.
    let mut shop = Shop::new(1);
    shop.hello.insert("setName", "rs0");
    let fake = server(shop, |seen| {
        (seen.name() == "update").then_some(Reply::Close)
    })
    .await;
    let mut writer = connected(&fake).await;
    lost(writer.update(&orders(), &update()).await);
    assert!(writer.settle().await.is_err());
}

#[tokio::test]
async fn a_cancel_counts_for_the_save_it_was_meant_for() {
    let mut hangs = true;
    let fake = server(set(1), move |seen| {
        (seen.name() == "update" && std::mem::take(&mut hangs)).then_some(Reply::Hang)
    })
    .await;
    let mut writer = writer(&fake.url()).unwrap();
    // Before the connection is there.
    let canceller = writer.canceller();
    canceller.cancel().await.unwrap();
    assert_eq!(writer.connect().await, Err(Error::Cancelled));
    assert!(fake.seen().is_empty());

    let canceller = writer.canceller();
    writer.connect().await.expect("the cancel before is over");
    let (name, update) = (orders(), update());
    let (updated, ()) = tokio::join!(writer.update(&name, &update), async {
        while fake.commands().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        canceller.cancel().await.unwrap();
    });
    assert_eq!(updated, Err(Error::Cancelled));
    assert_eq!(
        writer.settle().await,
        Ok(Settled::Read),
        "and not cancelled too"
    );

    // Pressed after a save was over.
    canceller.cancel().await.unwrap();
    writer.canceller();
    writer.connect().await.unwrap();
    assert_eq!(writer.update(&name, &update).await, Ok(Written::Saved));
}

#[tokio::test]
async fn an_id_of_any_kind_is_asked_for_as_it_is() {
    let fake = server(set(1), |_| None).await;
    let mut writer = connected(&fake).await;
    let kinds: Vec<Bson> = vec![1_i64.into(), "a".into(), doc! { "a": 1, "b": 2 }.into()];
    let ids: Vec<_> = kinds
        .iter()
        .map(|id| DocumentValue(bytes(&doc! { "v": id })))
        .collect();
    writer.documents(&orders(), &ids, None).await.unwrap();
    let filter = &sent(&fake, "find")[0];
    let filter = filter.get_document("filter").unwrap();
    assert_eq!(filter, &doc! { "_id": { "$in": kinds } });
}
