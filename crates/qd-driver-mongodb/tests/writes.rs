//! What a writer sends, and what it makes of the answers, on a server made here that can fail at
//! every step. The saves themselves are tested with the engine, on real servers.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use bson::spec::BinarySubtype;
use bson::{Binary, Bson, DateTime, Document, doc};
use common::bytes;
use common::fake::{
    Fake, Login, NOW, Reply, Seen, Shop, fake, index_look, is_index_look, is_look, list, number_of,
    refused,
};
use qd_core::{
    BulkCommand, BulkWork, CollectionId, CollectionKind, CollectionName, CollectionRefusal,
    ConnectionConfig, DocumentIds, DocumentUpdate, DocumentValue, Error, GroupRefusal,
    GroupWritten, IndexBuilding, IndexCommand, IndexKey, IndexMade, IndexRefusal, KeyOrder,
    NewDocumentIndex, RefusedWrites, Result, WriteRefusal, Written,
};
use qd_driver::{Direct, DocumentDriver, DocumentWriter, Settled};
use qd_driver_mongodb::MongoDbDriver;

const PASSWORD: &str = "never-shown";

/// What a writer may send besides what makes the connection.
const WRITES: [(&str, &[&str]); 16] = [
    ("find", &["filter", "projection", "limit", "batchSize"]),
    ("getMore", &["collection", "batchSize"]),
    ("aggregate", &["pipeline", "cursor"]),
    ("update", &["updates", "ordered", "collectionUUID"]),
    ("insert", &["documents"]),
    ("delete", &["deletes", "ordered", "collectionUUID"]),
    (
        "listCollections",
        &["filter", "nameOnly", "authorizedCollections"],
    ),
    ("listIndexes", &["cursor"]),
    ("count", &["query"]),
    ("createIndexes", &["indexes", "collectionUUID"]),
    ("dropIndexes", &["index", "collectionUUID"]),
    ("create", &["maxTimeMS"]),
    ("drop", &["maxTimeMS", "collectionUUID"]),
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
            let info = doc! { "readOnly": false, "uuid": uuid() };
            let found = doc! { "name": "orders", "type": "collection", "info": info };
            Some(list("shop.$cmd.listCollections", vec![found]))
        }
        "createIndexes" => {
            Some(doc! { "numIndexesBefore": 1, "numIndexesAfter": 2, "ok": 1.0 }.into())
        }
        "dropIndexes" => Some(doc! { "nIndexesWas": 2, "ok": 1.0 }.into()),
        "aggregate" if seen.command.get("aggregate") == Some(&Bson::Int32(1)) => {
            (!is_look(&seen.command)).then(|| list("admin.$cmd.aggregate", Vec::new()))
        }
        "aggregate" => Some(list("shop.orders", vec![doc! { "_id": 1_i64, "r": [8] }])),
        "create" | "drop" | "commitTransaction" | "abortTransaction" | "endSessions" => {
            Some(doc! { "ok": 1.0 }.into())
        }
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

fn uuid() -> Binary {
    Binary {
        subtype: BinarySubtype::Uuid,
        bytes: vec![7; 16],
    }
}

/// `change` as it is typed; an empty one deletes.
fn bulk(filter: Option<Document>, change: &str) -> BulkCommand {
    let read = |text| MongoDbDriver::default().read_change(text).unwrap();
    BulkCommand {
        name: orders(),
        id: CollectionId(Some([7; 16])),
        filter: filter.map(|filter| bytes(&filter)),
        work: match change {
            "" => BulkWork::Delete,
            change => BulkWork::Update(read(change)),
        },
    }
}

const ID: CollectionId = CollectionId(Some([7; 16]));

/// An index that deletes documents of more than two years.
fn old_ones() -> IndexCommand {
    let index = NewDocumentIndex {
        keys: vec![IndexKey {
            path: "since".into(),
            order: KeyOrder::Ascending,
        }],
        filter: Some(bytes(&doc! { "status": "done" })),
        expires_after_seconds: Some(63_072_000),
        ..NewDocumentIndex::default()
    };
    MongoDbDriver::default()
        .index_command("orders", &index)
        .unwrap()
}

async fn all_ids(writer: &mut dyn DocumentWriter) -> DocumentIds {
    writer.ids(&orders(), None, 1_000, &|_| {}).await.unwrap()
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
        "aggregate",
        "update",
        "insert",
        "delete",
        "listCollections",
        "listIndexes",
        "count",
        "createIndexes",
        "dropIndexes",
        "create",
        "drop",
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
            let _ = writer.collection(&orders()).await;
            let filter = bytes(&doc! { "status": "paid" });
            let some = writer.ids(&orders(), Some(&filter), 3, &|_| {}).await;
            let some = some.unwrap_or_default();
            let bulks = ["{$inc: {n: 1}}", "[{$set: {n: 1}}]", ""];
            let bulks = bulks.map(|change| bulk(Some(doc! { "status": "paid" }), change));
            for bulk in &bulks {
                let change = match &bulk.work {
                    BulkWork::Update(change) => Some(change),
                    BulkWork::Delete => None,
                };
                let _ = writer.samples(&orders(), &some, 2, change).await;
            }
            let index = old_ones();
            let _ = writer.indexes(&orders()).await;
            let _ = writer.building(&orders()).await;
            let _ = writer.expired(&orders(), &index).await;
            let _ = writer.create_index(&orders(), ID, &index).await;
            let _ = writer.drop_index(&orders(), ID, &index.name).await;
            let _ = writer.found(&orders()).await;
            let _ = writer.create_collection(&orders()).await;
            let _ = writer.drop_collection(&orders(), ID).await;
            if together {
                writer.begin().unwrap();
            }
            for bulk in &bulks {
                for (range, each) in [(0..0, false), (0..3, false), (0..3, true)] {
                    let _ = writer.write_group(bulk, &some, range, each).await;
                }
            }
            let _ = writer.documents(&orders(), &ids(1..2), Some(&filter)).await;
            let _ = writer.delete(&orders(), &ids(1..3)).await;
            let _ = writer.update(&orders(), &update()).await;
            let _ = writer.insert(&orders(), &filter).await;
            if together {
                let _ = writer.commit().await;
            }
            let _ = writer.settle().await;
            writer.rest().await;
            let mut greeted = BTreeSet::new();
            for seen in fake.seen() {
                if seen.name() == "hello" {
                    // The server closes the door on one who says twice who it is.
                    let first = greeted.insert(seen.connection);
                    assert_eq!(seen.command.contains_key("client"), first);
                }
                let known = matches!(seen.name(), "hello" | "explain" | "killOp");
                if known || is_look(&seen.command) || is_index_look(&seen.command) {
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

/// The server is asked for things before the next transaction: they are not of the one that is
/// left, which it may never have heard of.
#[tokio::test]
async fn nothing_new_is_part_of_a_transaction_that_is_left() {
    let (fake, mut writer) = after_a_lost_commit(|| Reply::Close).await;
    lost(writer.settle().await);
    writer.rest().await;
    let before = fake.seen().len();
    writer.connect().await.unwrap();
    let ids = all_ids(&mut *writer).await;
    let bulk = bulk(None, "{$inc: {n: 1}}");
    let BulkWork::Update(change) = &bulk.work else {
        unreachable!();
    };
    let name = orders();
    let samples = writer.samples(&name, &ids, 1, Some(change));
    samples.await.unwrap().unwrap();
    let looked = writer.write_group(&bulk, &ids, 0..0, false);
    looked.await.unwrap();
    writer.update(&orders(), &update()).await.unwrap();
    let new = fake.seen().split_off(before);
    let new = new
        .iter()
        .filter(|it| !matches!(it.name(), "hello" | "explain"));
    let new: Vec<_> = new.collect();
    let names: Vec<_> = new.iter().map(|it| it.name()).collect();
    assert_eq!(names, ["find", "find", "aggregate", "update", "update"]);
    for seen in new {
        assert!(!seen.command.contains_key("lsid"), "{}", seen.command);
    }

    writer.begin().unwrap();
    let group = writer.write_group(&bulk, &ids, 0..1, false);
    group.await.unwrap();
    let updates = sent(&fake, "update");
    let [first, .., last] = &updates[..] else {
        unreachable!();
    };
    assert_eq!(first.get("lsid"), last.get("lsid"));
    assert_eq!(last.get_i64("txnNumber").unwrap(), 2);
    assert!(last.get_bool("startTransaction").unwrap());

    // Without a next one it is given up once the server is there again.
    let mut lost_once = Some(());
    let fake = server(set(1), move |seen| match seen.name() {
        "commitTransaction" => Some(Reply::Close),
        "abortTransaction" => lost_once.take().map(|()| Reply::Close),
        _ => None,
    })
    .await;
    let mut writer = connected(&fake).await;
    writer.begin().unwrap();
    writer.update(&orders(), &update()).await.unwrap();
    lost(writer.commit().await);
    lost(writer.settle().await);
    writer.connect().await.unwrap();
    writer.exists(&orders()).await.unwrap();
    writer.rest().await;
    let names = fake.commands();
    let names = &names[names.len() - 3..];
    assert_eq!(
        names,
        ["listCollections", "abortTransaction", "endSessions"]
    );
    let aborted = sent(&fake, "abortTransaction");
    assert_eq!(aborted[0], aborted[1]);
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

#[tokio::test]
async fn the_ids_are_all_that_is_read_of_the_documents() {
    let fake = server(set(120_000), |_| None).await;
    let mut writer = connected(&fake).await;
    let heard = std::sync::Mutex::new(Vec::new());
    let found = |count| heard.lock().unwrap().push(count);
    let filter = bytes(&doc! { "status": "paid" });
    let ids = writer.ids(&orders(), Some(&filter), 110_000, &found).await;
    let ids = ids.unwrap();
    assert_eq!(ids.len(), 110_000);
    let bytes = |id: i64| [&[0x12], &id.to_le_bytes()[..]].concat();
    assert_eq!(ids.get(109_999).unwrap(), bytes(110_000));
    assert_eq!(*heard.lock().unwrap(), [50_000, 100_000, 110_000]);
    assert_eq!(fake.commands(), ["find", "getMore", "getMore"]);
    assert_eq!(
        sent(&fake, "find")[0],
        doc! {
            "find": "orders", "filter": { "status": "paid" }, "projection": { "_id": 1 },
            "limit": 110_000_i64, "batchSize": 50_000_i64, "$db": "shop",
        }
    );
}

#[tokio::test]
async fn a_group_is_one_command_with_its_ids_and_the_filter() {
    let fake = server(set(5), |_| None).await;
    let mut writer = connected(&fake).await;
    let ids = all_ids(&mut *writer).await;
    let paid = doc! { "status": "paid" };
    writer.begin().unwrap();
    let mut group = async |bulk: BulkCommand, range, each| {
        let group = writer.write_group(&bulk, &ids, range, each).await;
        group.unwrap().sent
    };
    let change = "{$inc: {n: 1}}";
    assert_eq!(
        group(bulk(Some(paid.clone()), change), 1..3, false).await,
        2
    );
    assert_eq!(group(bulk(None, "[{$set: {n: 1}}]"), 3..9, false).await, 2);
    assert_eq!(group(bulk(Some(paid.clone()), change), 0..2, true).await, 2);
    assert_eq!(group(bulk(None, change), 0..0, false).await, 0);
    assert_eq!(group(bulk(Some(paid.clone()), ""), 1..3, false).await, 2);
    assert_eq!(group(bulk(None, ""), 0..2, true).await, 2);

    let of = |ids: &[i64], filter: Option<&Document>| {
        let ids = doc! { "_id": { "$in": ids } };
        match filter {
            Some(filter) => doc! { "$and": [ids, filter.clone()] },
            None => ids,
        }
    };
    let and = |id: i64| doc! { "$and": [{ "_id": id }, paid.clone()] };
    let first = &sent(&fake, "update")[0];
    let session = first.get("lsid").cloned();
    let command = |name: &str, all: &str, statements: Vec<Document>, is_first: bool| {
        let mut command = doc! {
            name: "orders", all: statements, "ordered": true, "collectionUUID": uuid(),
            "lsid": session.clone(), "txnNumber": 1_i64, "autocommit": false,
        };
        if is_first {
            command.insert("startTransaction", true);
        }
        command.insert("$db", "shop");
        command
    };
    let update = |q: Document, u: Bson, multi: bool| {
        doc! { "q": q, "u": u, "multi": multi, "upsert": false, "hint": { "_id": 1 } }
    };
    let inc = || Bson::from(doc! { "$inc": { "n": 1 } });
    let stages = Bson::from(vec![doc! { "$set": { "n": 1 } }]);
    let each = vec![update(and(1), inc(), false), update(and(2), inc(), false)];
    let wanted = [
        vec![update(of(&[2, 3], Some(&paid)), inc(), true)],
        vec![update(of(&[4, 5], None), stages, true)],
        each,
        vec![update(of(&[], None), inc(), true)],
    ];
    for (at, statements) in wanted.into_iter().enumerate() {
        let wanted = command("update", "updates", statements, at == 0);
        assert_eq!(sent(&fake, "update")[at], wanted);
    }
    let delete = |q: Document, limit: i32| doc! { "q": q, "limit": limit, "hint": { "_id": 1 } };
    let whole = vec![delete(of(&[2, 3], Some(&paid)), 0)];
    let each = vec![
        delete(doc! { "_id": 1_i64 }, 1),
        delete(doc! { "_id": 2_i64 }, 1),
    ];
    for (at, statements) in [whole, each].into_iter().enumerate() {
        let wanted = command("delete", "deletes", statements, false);
        assert_eq!(sent(&fake, "delete")[at], wanted);
    }
}

/// A condition that only its own index answers is refused beside a hint, and servers before 7.0
/// are not sent the id of the collection.
#[tokio::test]
async fn a_group_names_no_index_where_the_filter_needs_another() {
    let near = doc! { "at": { "$near": [0, 0] } };
    let text = doc! { "$and": [{ "$text": { "$search": "tea" } }, { "n": 1 }] };
    // A key by that name, not a condition.
    let plain = doc! { "near": "$near" };
    for (filter, wire, has_hint) in [(near, 29, false), (text, 21, false), (plain, 20, true)] {
        let mut shop = set(2);
        shop.wire = wire;
        let fake = server(shop, |_| None).await;
        let mut writer = connected(&fake).await;
        let ids = all_ids(&mut *writer).await;
        let bulk = bulk(Some(filter.clone()), "");
        writer.write_group(&bulk, &ids, 0..2, true).await.unwrap();
        let sent = &sent(&fake, "delete")[0];
        let statements = sent.get_array("deletes").unwrap();
        let statement = statements[1].as_document().unwrap();
        assert_eq!(statement.contains_key("hint"), has_hint, "{filter}");
        assert_eq!(sent.contains_key("collectionUUID"), wire >= 21, "{filter}");
    }
}

/// 16 MB is the most that a server takes at once.
#[tokio::test]
async fn a_group_takes_as_many_documents_as_fit() {
    let long = "x".repeat(1 << 20);
    let name = long.clone();
    let fake = server(set(1), move |seen| {
        (seen.name() == "find").then(|| {
            let ids = (0..14).map(|n| doc! { "_id": format!("{n}{name}") });
            list("shop.orders", ids.collect())
        })
    })
    .await;
    let mut writer = connected(&fake).await;
    let ids = all_ids(&mut *writer).await;
    assert_eq!(ids.len(), 14);
    let small = bulk(None, "");
    let mut group = async |bulk: &BulkCommand, range, each| {
        let group = writer.write_group(bulk, &ids, range, each).await;
        group.unwrap().sent
    };
    assert_eq!(group(&small, 0..14, false).await, 11);
    assert_eq!(group(&small, 11..14, false).await, 3);
    assert_eq!(group(&small, 0..14, true).await, 11);
    // The filter goes with each of them, or once for all.
    let large = bulk(Some(doc! { "note": long.repeat(4) }), "");
    assert_eq!(group(&large, 0..14, true).await, 2);
    assert_eq!(group(&large, 0..14, false).await, 7);
    let too_large = bulk(Some(doc! { "note": long.repeat(14) }), "");
    assert_eq!(group(&too_large, 0..14, false).await, 1);
}

#[tokio::test]
async fn an_answer_to_a_group_is_read() {
    let refusal = |busy, keys: &[&str], said: &str| WriteRefusal {
        busy,
        keys: keys.iter().map(|key| key.to_string()).collect(),
        said: said.into(),
    };
    let written = |matched, changed, refused| GroupWritten {
        sent: 5,
        matched,
        changed,
        refused,
    };
    let error = |error: Document| {
        doc! { "n": 3, "nModified": 2, "writeErrors": [error], "ok": 1.0 }
    };
    let twice = doc! {
        "index": 3, "code": 11_000, "errmsg": "E11000 duplicate key error collection: shop.orders \
        index: number_1 dup key: { number: 17 }", "keyPattern": { "number": 1 },
        "keyValue": { "number": 17 },
    };
    let is_twice = refusal(
        false,
        &["number"],
        "another document already has number: 17 (unique index number_1)",
    );
    let document = |at, refusal: &WriteRefusal| {
        let refusal = refusal.clone();
        Some(GroupRefusal::Document { at, refusal })
    };
    let whole = |code: i32, said: &str| doc! { "ok": 0.0, "code": code, "errmsg": said };
    for (answer, each, group) in [
        (
            doc! { "n": 5, "nModified": 4, "ok": 1.0 },
            false,
            written(5, 4, None),
        ),
        (
            error(twice.clone()),
            true,
            written(3, 2, document(Some(3), &is_twice)),
        ),
        // One statement for all of them: its place says nothing of the document.
        (
            error(twice),
            false,
            written(3, 2, document(None, &is_twice)),
        ),
        (
            error(doc! { "index": 0, "code": 112, "errmsg": "WriteConflict" }),
            false,
            written(3, 2, document(None, &refusal(true, &[], "WriteConflict"))),
        ),
        (
            error(doc! { "index": 0, "code": 361, "errmsg": "Collection UUID does not match" }),
            true,
            written(3, 2, Some(GroupRefusal::Replaced)),
        ),
        (
            error(doc! { "index": 0, "code": 13, "errmsg": "not authorized" }),
            true,
            written(3, 2, Some(GroupRefusal::NotAllowed)),
        ),
        (
            whole(361, "Collection UUID"),
            true,
            written(0, 0, Some(GroupRefusal::Replaced)),
        ),
        (
            whole(26, "ns not found"),
            true,
            written(0, 0, Some(GroupRefusal::Replaced)),
        ),
        (
            whole(13, "not authorized"),
            true,
            written(0, 0, Some(GroupRefusal::NotAllowed)),
        ),
        (
            whole(9, "Unknown modifier: $no."),
            true,
            written(
                0,
                0,
                Some(GroupRefusal::Command(refusal(
                    false,
                    &[],
                    "Unknown modifier: $no",
                ))),
            ),
        ),
    ] {
        let told = answer.to_string();
        let fake = server(set(5), move |seen| {
            (seen.name() == "update").then(|| answer.clone().into())
        })
        .await;
        let mut writer = connected(&fake).await;
        let ids = all_ids(&mut *writer).await;
        let bulk = bulk(None, "{$inc: {n: 1}}");
        let found = writer.write_group(&bulk, &ids, 0..5, each).await;
        assert_eq!(found.unwrap(), group, "{told}");
    }
    // A delete has no `nModified`.
    let fake = server(set(5), |seen| {
        (seen.name() == "delete").then(|| doc! { "n": 4, "ok": 1.0 }.into())
    })
    .await;
    let mut writer = connected(&fake).await;
    let ids = all_ids(&mut *writer).await;
    let found = writer.write_group(&bulk(None, ""), &ids, 0..5, false).await;
    assert_eq!(found.unwrap(), written(4, 4, None));
}

#[tokio::test]
async fn a_group_without_an_answer_is_not_sent_again() {
    let not_primary = || refused(10_107, "NotWritablePrimary", "not primary");
    let answers: [fn() -> Reply; 2] = [|| Reply::Close, not_primary];
    for answer in answers {
        for (name, change) in [("update", "{$inc: {n: 1}}"), ("delete", "")] {
            let fake = server(set(5), move |seen| (seen.name() == name).then(answer)).await;
            let mut writer = connected(&fake).await;
            let ids = all_ids(&mut *writer).await;
            let bulk = bulk(None, change);
            lost(writer.write_group(&bulk, &ids, 0..5, true).await);
            assert_eq!(sent(&fake, name).len(), 1);
        }
    }
}

#[tokio::test]
async fn groups_after_one_another_are_transactions_of_one_session() {
    let fake = server(set(6), |_| None).await;
    let mut writer = connected(&fake).await;
    let ids = all_ids(&mut *writer).await;
    let bulk = bulk(None, "{$inc: {n: 1}}");
    for at in 0..3 {
        writer.begin().unwrap();
        let group = writer.write_group(&bulk, &ids, at * 2..at * 2 + 2, false);
        group.await.unwrap();
        assert_eq!(writer.commit().await.unwrap(), Written::Saved);
    }
    writer.rest().await;
    let updates = sent(&fake, "update");
    let numbers: Vec<_> = updates
        .iter()
        .map(|it| it.get_i64("txnNumber").unwrap())
        .collect();
    assert_eq!(numbers, [1, 2, 3]);
    let session = |it: &Document| it.get("lsid").cloned().unwrap();
    assert!(updates.iter().all(|it| session(it) == session(&updates[0])));
    assert!(
        updates
            .iter()
            .all(|it| it.get_bool("startTransaction").unwrap())
    );
    let ended = sent(&fake, "endSessions");
    let wanted = doc! { "endSessions": [session(&updates[0])], "$db": "admin" };
    assert_eq!(ended, [wanted]);
}

#[tokio::test]
async fn a_collection_is_known_by_its_id() {
    let fake = server(set(1), |_| None).await;
    let mut writer = connected(&fake).await;
    let found = writer.collection(&orders()).await.unwrap();
    assert_eq!(found, Some(CollectionId(Some([7; 16]))));
    let wanted = doc! { "listCollections": 1, "filter": { "name": "orders" }, "$db": "shop" };
    assert_eq!(sent(&fake, "listCollections"), [wanted]);

    // A user who may only write there may ask for its name.
    for there in [true, false] {
        let fake = server(set(1), move |seen| {
            if seen.name() != "listCollections" {
                return None;
            }
            if !seen.command.contains_key("nameOnly") {
                return Some(refused(13, "Unauthorized", "not authorized"));
            }
            let found = doc! { "name": "orders", "type": "collection" };
            let found = there.then_some(found).into_iter().collect();
            Some(list("shop.$cmd.listCollections", found))
        })
        .await;
        let mut writer = connected(&fake).await;
        let found = writer.collection(&orders()).await.unwrap();
        assert_eq!(found, there.then_some(CollectionId(None)));
    }
    let fake = server(set(1), |seen| {
        (seen.name() == "listCollections").then(|| refused(6, "HostUnreachable", "no shard"))
    })
    .await;
    let mut writer = connected(&fake).await;
    assert!(writer.collection(&orders()).await.is_err());
}

/// What the server computes for the samples, it computes in commands that read.
#[tokio::test]
async fn samples_are_computed_by_a_command_that_reads() {
    let fake = server(set(1), |_| None).await;
    let mut writer = connected(&fake).await;
    let ids = all_ids(&mut *writer).await;
    let of = |change: &str| match bulk(None, change).work {
        BulkWork::Update(change) => Some(change),
        BulkWork::Delete => None,
    };
    let change = of("{$inc: {n: 7}, $set: {status: 'paid'}}");
    let samples = writer.samples(&orders(), &ids, 1, change.as_ref()).await;
    assert_eq!(samples.unwrap().unwrap()[0].keys.len(), 2);
    let change = of("[{$set: {n: 7}}]");
    let samples = writer.samples(&orders(), &ids, 1, change.as_ref()).await;
    samples.unwrap().unwrap();
    let samples = writer.samples(&orders(), &ids, 3, None).await;
    assert!(samples.unwrap().unwrap()[0].keys.is_empty());
    let asked = &sent(&fake, "aggregate")[0];
    let stages = asked.get_array("pipeline").unwrap();
    assert_eq!(stages[0], doc! { "$limit": 1 }.into());
    assert_eq!(stages.len(), 2);
    let project = stages[1].as_document().unwrap();
    let project = project.get_document("$project").unwrap();
    assert_eq!(project.keys().collect::<Vec<_>>(), ["_id", "r"]);
    let with = |filter: Document| doc! { "$match": filter };
    let of_stages: Vec<_> = sent(&fake, "aggregate").split_off(1);
    let wanted = [
        doc! { "_id": { "$in": [] } },
        doc! { "_id": { "$in": [1_i64] } },
    ];
    assert_eq!(of_stages.len(), 2);
    for (asked, filter) in of_stages.iter().zip(wanted) {
        let wanted: Vec<Bson> = vec![with(filter).into(), doc! { "$set": { "n": 7 } }.into()];
        assert_eq!(asked.get_array("pipeline").unwrap(), &wanted);
    }
    let names = fake.commands();
    assert!(
        names.iter().all(|it| it == "find" || it == "aggregate"),
        "{names:?}"
    );
}

#[tokio::test]
async fn an_index_is_made_and_dropped_by_the_commands_the_user_read() {
    for (wire, by_id) in [(29, true), (21, true), (20, false)] {
        let mut shop = set(1);
        shop.wire = wire;
        let fake = server(shop, |_| None).await;
        let mut writer = connected(&fake).await;
        let index = old_ones();
        let made = writer.create_index(&orders(), ID, &index).await;
        assert_eq!(made.unwrap(), IndexMade::Made);
        let dropped = writer.drop_index(&orders(), ID, "since_1").await;
        assert_eq!(dropped.unwrap(), Ok(()));

        let mut create = doc! {
            "createIndexes": "orders",
            "indexes": [{
                "key": { "since": 1 }, "name": "since_1",
                "partialFilterExpression": { "status": "done" }, "expireAfterSeconds": 63_072_000,
            }],
        };
        let mut drop = doc! { "dropIndexes": "orders", "index": "since_1" };
        for (name, wanted) in [("createIndexes", &mut create), ("dropIndexes", &mut drop)] {
            if by_id {
                wanted.insert("collectionUUID", uuid());
            }
            wanted.insert("$db", "shop");
            assert_eq!(
                sent(&fake, name).as_slice(),
                std::slice::from_ref(wanted),
                "{wire}"
            );
        }
    }
}

#[tokio::test]
async fn a_name_that_stands_for_every_index_is_never_sent() {
    let fake = server(set(1), |_| None).await;
    let mut writer = connected(&fake).await;
    for name in ["*", "_id_", "", "a\0b"] {
        let dropped = writer.drop_index(&orders(), ID, name).await;
        assert!(matches!(dropped, Err(Error::Unsupported(_))), "{name:?}");
    }
    assert!(fake.commands().is_empty());
}

#[tokio::test]
async fn an_answer_to_an_index_is_read() {
    let beside_a_dropped_one = || {
        let note = "all indexes already exist";
        doc! { "numIndexesBefore": 2, "numIndexesAfter": 2, "note": note, "ok": 1.0 }.into()
    };
    let twice = || {
        let answer = doc! {
            "ok": 0.0, "code": 11_000, "codeName": "DuplicateKey",
            "errmsg": "Index build failed: 6ad8: Collection shop.orders ( 1f ) :: caused by :: \
                       E11000 duplicate key error collection: shop.orders index: a_1",
            "keyPattern": { "a": 1 }, "keyValue": { "a": 7 },
        };
        answer.into()
    };
    let duplicate = IndexRefusal::Duplicate {
        values: "a: 7".into(),
        filter: "{a: 7}".into(),
    };
    let own = "Index build failed: 6ad8: Collection shop.orders ( 1f ) :: caused by :: ";
    let refusal = move |code, name: &'static str, message: &str| {
        let message = format!("{own}{message}");
        move || refused(code, name, &message)
    };
    let answers: Vec<(Box<dyn Fn() -> Reply + Send>, IndexMade)> = vec![
        (Box::new(beside_a_dropped_one), IndexMade::Made),
        (Box::new(twice), IndexMade::Refused(duplicate)),
        (
            Box::new(refusal(276, "IndexBuildAborted", "dropIndexes command")),
            IndexMade::Refused(IndexRefusal::Stopped),
        ),
        (
            Box::new(refusal(361, "CollectionUUIDMismatch", "UUID")),
            IndexMade::Refused(IndexRefusal::Replaced),
        ),
        (
            Box::new(refusal(13, "Unauthorized", "not authorized")),
            IndexMade::Refused(IndexRefusal::NotAllowed),
        ),
        (
            Box::new(refusal(171, "CannotIndexParallelArrays", "two arrays")),
            IndexMade::Refused(IndexRefusal::Other("two arrays".into())),
        ),
    ];
    for (answer, wanted) in answers {
        let fake = server(set(1), move |seen| {
            (seen.name() == "createIndexes").then(&answer)
        })
        .await;
        let mut writer = connected(&fake).await;
        let made = writer.create_index(&orders(), ID, &old_ones()).await;
        assert_eq!(made.unwrap(), wanted);
    }
    let fake = server(set(1), |seen| {
        (seen.name() == "dropIndexes").then(|| refused(27, "IndexNotFound", "index not found"))
    })
    .await;
    let mut writer = connected(&fake).await;
    let dropped = writer.drop_index(&orders(), ID, "since_1").await;
    assert_eq!(dropped.unwrap(), Err(IndexRefusal::NotThere));
}

#[tokio::test]
async fn an_index_without_an_answer_is_not_asked_for_again() {
    let not_primary = || refused(10_107, "NotWritablePrimary", "not primary");
    let stepped_down = || refused(11_602, "InterruptedDueToReplStateChange", "stepped down");
    let answers: [fn() -> Reply; 3] = [|| Reply::Close, not_primary, stepped_down];
    for answer in answers {
        for name in ["createIndexes", "dropIndexes"] {
            let fake = server(set(1), move |seen| (seen.name() == name).then(answer)).await;
            let mut writer = connected(&fake).await;
            match name {
                "createIndexes" => {
                    lost(writer.create_index(&orders(), ID, &old_ones()).await);
                }
                _ => lost(writer.drop_index(&orders(), ID, "since_1").await),
            }
            assert_eq!(sent(&fake, name).len(), 1);
        }
    }
}

/// The documents that would go are counted by the server's clock and not by that of this computer.
#[tokio::test]
async fn what_an_index_would_delete_is_counted_by_the_time_of_the_server() {
    let fake = server(set(3), |_| None).await;
    let mut writer = connected(&fake).await;
    let expired = writer.expired(&orders(), &old_ones()).await;
    assert_eq!(expired.unwrap(), 3);
    let before = DateTime::from_millis(NOW - 63_072_000_000);
    let wanted = doc! {
        "count": "orders",
        "query": { "$and": [{ "since": { "$lt": before } }, { "status": "done" }] },
        "$db": "shop",
    };
    assert_eq!(sent(&fake, "count"), [wanted]);
}

#[tokio::test]
async fn an_index_that_is_being_made_is_looked_for() {
    let fake = server(set(1), |seen| {
        (is_index_look(&seen.command)).then(|| {
            let running = doc! {
                "command": { "indexes": [{ "name": "since_1" }] },
                "microsecs_running": 41_000_000_i64,
                "msg": "Index Build: scanning collection",
                "progress": { "done": 50, "total": 100 },
            };
            list("admin.$cmd.aggregate", vec![running])
        })
    })
    .await;
    let mut writer = connected(&fake).await;
    let since = IndexBuilding {
        name: "since_1".into(),
        percent: Some(25),
        running: Duration::from_secs(41),
    };
    assert_eq!(writer.building(&orders()).await.unwrap(), [since]);
    assert_eq!(sent(&fake, "aggregate"), [index_look("orders")]);
}

#[tokio::test]
async fn a_collection_is_made_and_dropped_by_the_commands_the_user_read() {
    for (wire, by_id) in [(29, true), (21, true), (20, false)] {
        let mut shop = set(1);
        shop.wire = wire;
        let fake = server(shop, |_| None).await;
        let mut writer = connected(&fake).await;
        let made = writer.create_collection(&orders()).await;
        assert_eq!(made.unwrap(), Ok(()));
        let dropped = writer.drop_collection(&orders(), ID).await;
        assert_eq!(dropped.unwrap(), Ok(()));
        let view = CollectionName::new("shop", "paid");
        let dropped = writer.drop_collection(&view, CollectionId(None)).await;
        assert_eq!(dropped.unwrap(), Ok(()));

        let create = doc! { "create": "orders", "maxTimeMS": 5_000_i64, "$db": "shop" };
        assert_eq!(sent(&fake, "create"), [create]);
        let mut drop = doc! { "drop": "orders", "maxTimeMS": 5_000_i64 };
        if by_id {
            drop.insert("collectionUUID", uuid());
        }
        drop.insert("$db", "shop");
        let of_the_view = doc! { "drop": "paid", "maxTimeMS": 5_000_i64, "$db": "shop" };
        assert_eq!(sent(&fake, "drop"), [drop, of_the_view], "{wire}");
    }
}

#[tokio::test]
async fn what_the_server_keeps_for_itself_is_never_made_or_dropped() {
    let fake = server(set(1), |_| None).await;
    let mut writer = connected(&fake).await;
    for (database, collection) in [
        ("admin", "orders"),
        ("config", "orders"),
        ("local", "orders"),
        ("shop", "system.views"),
        ("shop", "system.buckets.visits"),
        ("shop", ""),
    ] {
        let name = CollectionName::new(database, collection);
        let made = writer.create_collection(&name).await;
        assert!(matches!(made, Err(Error::Unsupported(_))), "{name}");
        let dropped = writer.drop_collection(&name, ID).await;
        assert!(matches!(dropped, Err(Error::Unsupported(_))), "{name}");
    }
    assert!(fake.commands().is_empty());
}

#[tokio::test]
async fn a_collection_without_an_answer_is_not_asked_for_again() {
    let not_primary = || refused(10_107, "NotWritablePrimary", "not primary");
    let stepped_down = || refused(11_602, "InterruptedDueToReplStateChange", "stepped down");
    let answers: [fn() -> Reply; 3] = [|| Reply::Close, not_primary, stepped_down];
    for answer in answers {
        for name in ["create", "drop"] {
            let fake = server(set(1), move |seen| (seen.name() == name).then(answer)).await;
            let mut writer = connected(&fake).await;
            match name {
                "create" => lost(writer.create_collection(&orders()).await),
                _ => lost(writer.drop_collection(&orders(), ID).await),
            }
            assert_eq!(sent(&fake, name).len(), 1);
        }
    }
    let busy = || refused(50, "MaxTimeMSExpired", "operation exceeded time limit");
    let fake = server(set(1), move |seen| (seen.name() == "drop").then(busy)).await;
    let mut writer = connected(&fake).await;
    let held = writer.drop_collection(&orders(), ID).await;
    assert_eq!(held.unwrap(), Err(CollectionRefusal::Busy));
}

#[tokio::test]
async fn what_has_a_name_is_found_by_whoever_may_ask() {
    let fake = server(set(1), |_| None).await;
    let mut writer = connected(&fake).await;
    let found = writer.found(&orders()).await.unwrap().unwrap();
    assert_eq!(
        (found.collection.kind, found.id),
        (CollectionKind::Collection, ID)
    );
    // The names only, for a user without the right to list.
    let fake = server(set(1), |seen| {
        if seen.name() != "listCollections" {
            return None;
        }
        if !seen.command.contains_key("nameOnly") {
            return Some(refused(13, "Unauthorized", "not authorized"));
        }
        let view = doc! { "name": "orders", "type": "view" };
        Some(list("shop.$cmd.listCollections", vec![view]))
    })
    .await;
    let mut writer = connected(&fake).await;
    let found = writer.found(&orders()).await.unwrap().unwrap();
    assert_eq!(found.collection.kind, CollectionKind::View { on: None });
    assert_eq!(found.id, CollectionId(None));
}
