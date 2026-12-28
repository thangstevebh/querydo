//! Indexes made and dropped in a real MongoDB, and looked at by another client, the same on every
//! version. What the core refuses by itself is held against what the server refuses.

use std::sync::Arc;
use std::time::{Duration, Instant};

use bson::raw::CString;
use bson::{Bson, DateTime, Document, RawDocument, RawDocumentBuf, doc, rawdoc};
use qd_core::{CollectionName, DocumentBytes, IndexKey, IndexRefusal, KeyOrder, NewDocumentIndex};
use qd_driver::DocumentDriver;
use qd_driver_mongodb::MongoDbDriver;
use qd_engine::{
    AfterLoss, AskedDrop, AskedIndex, DocumentsHandle, DropError, IndexDone, IndexEnd, IndexPlan,
    IndexReady, IndexRun, IndexStop, IndexStopped,
};
use qd_tunnel::testing::Proxy;

use crate::bulks::{BULK, Shop};
use crate::saves::{open, places};
use crate::server::{DATABASE, Server};

/// `status` ascending, `-n` descending, and `at:2dsphere`.
fn keys(typed: &[&str]) -> NewDocumentIndex {
    let key = |typed: &&str| {
        let (path, order) = match (typed.strip_prefix('-'), typed.split_once(':')) {
            (Some(path), _) => (path, KeyOrder::Descending),
            (None, Some((path, kind))) => (path, KeyOrder::Special(kind.into())),
            (None, None) => (*typed, KeyOrder::Ascending),
        };
        IndexKey {
            path: path.into(),
            order,
        }
    };
    NewDocumentIndex {
        keys: typed.iter().map(key).collect(),
        ..NewDocumentIndex::default()
    }
}

fn bytes(document: &Document) -> DocumentBytes {
    DocumentBytes(document.to_vec().unwrap())
}

fn asked(shop: &Shop, index: NewDocumentIndex) -> AskedIndex {
    AskedIndex {
        name: shop.name(),
        collection: shop.collection.clone(),
        server: "shop-dev".into(),
        index,
    }
}

async fn plan(shop: &Shop, index: NewDocumentIndex) -> Arc<IndexPlan> {
    let plan = shop.handle.prepare_index(asked(shop, index)).await;
    plan.unwrap_or_else(|error| panic!("{error}"))
}

async fn start(shop: &Shop, index: NewDocumentIndex) -> IndexRun {
    let plan = plan(shop, index).await;
    shop.handle
        .create_index(&plan, plan.name_to_type())
        .unwrap()
}

async fn ended(run: &IndexRun) -> IndexEnd {
    let end = tokio::time::timeout(Duration::from_secs(120), run.end()).await;
    end.expect("the run came to an end").unwrap()
}

fn stopped(end: IndexEnd) -> IndexStopped {
    *end.expect_err("there is no index")
}

fn done(end: IndexEnd) -> IndexDone {
    end.unwrap_or_else(|stopped| panic!("{stopped}"))
}

/// The indexes as another client sees them.
async fn there(shop: &mut Shop) -> Vec<Document> {
    let list = doc! { "listIndexes": &shop.collection.name };
    let answer = shop.ask(list).await;
    let cursor = answer.get_document("cursor").unwrap();
    let found = cursor.get_array("firstBatch").unwrap().iter();
    found.map(|it| it.as_document().unwrap().clone()).collect()
}

async fn names(shop: &mut Shop) -> Vec<String> {
    let there = there(shop).await.into_iter();
    there
        .map(|it| it.get_str("name").unwrap().to_owned())
        .collect()
}

/// A collection whose index on `at` takes the server some seconds.
async fn slow(shop: &mut Shop) {
    let stages = places(&shop.collection.name);
    shop.ask(doc! { "aggregate": 1, "pipeline": stages, "cursor": {} })
        .await;
    assert_eq!(shop.count(doc! {}).await, 20_000);
}

async fn until_building(handle: &DocumentsHandle, name: &CollectionName) {
    let since = Instant::now();
    while handle.building(name).await.unwrap().is_empty() {
        assert!(since.elapsed() < Duration::from_secs(20), "it never began");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `tells`: the server says how far it is.
pub async fn an_index_is_followed_and_stopped(server: Server, tells: bool) {
    let mut shop = Shop::new(server, "followed", Vec::new()).await;
    slow(&mut shop).await;
    let run = start(&shop, keys(&["at:2dsphere"])).await;
    until_building(&shop.handle, &shop.name()).await;
    // The grid goes on.
    let changed = shop
        .run("{_id: {$lt: 5}}", "{$set: {seen: true}}")
        .await
        .unwrap();
    assert_eq!(changed.count.changed, 5);
    let mut progress = run.progress();
    if tells {
        let far = progress.wait_for(|it| it.percent.is_some_and(|percent| percent > 0));
        far.await.unwrap();
    } else {
        tokio::time::sleep(Duration::from_millis(1_200)).await;
        assert_eq!(progress.borrow().percent, None);
    }
    let building = shop.handle.building(&shop.name()).await.unwrap();
    assert_eq!(building.len(), 1);
    assert_eq!(building[0].name, "at_2dsphere");
    assert_eq!(building[0].percent.is_some(), tells);
    assert!(building[0].running > Duration::ZERO);

    let since = Instant::now();
    run.stop();
    let end = stopped(ended(&run).await);
    assert_eq!(end.why, IndexStop::Stopped);
    assert!(since.elapsed() < Duration::from_secs(3));
    assert_eq!(names(&mut shop).await, ["_id_"]);
    assert_eq!(shop.handle.building(&shop.name()).await.unwrap(), []);
    shop.end().await;
}

/// The server goes on without the connection, and another tab finds what it is making.
pub async fn a_lost_connection_leaves_the_server_at_work(server: Server) {
    let config = server.config("qd");
    let upstream = (config.host.clone().unwrap(), config.port.unwrap());
    let proxy = Proxy::start(upstream).await;
    let mut through = config.clone();
    through.port = Some(proxy.port());
    let mut shop = Shop::on(&through, server, "left_alone", Vec::new()).await;
    slow(&mut shop).await;
    let run = start(&shop, keys(&["at:2dsphere"])).await;
    let other = open(&config).await;
    until_building(&other, &shop.name()).await;
    proxy.cut();
    let end = stopped(ended(&run).await);
    assert_eq!(end.why, IndexStop::Lost(AfterLoss::GoesOn));
    assert_eq!(
        end.to_string(),
        "The connection was lost. The server goes on building at_2dsphere."
    );
    until_building(&other, &shop.name()).await;
    let name = shop.name();
    let since = Instant::now();
    while !other.building(&name).await.unwrap().is_empty() {
        assert!(since.elapsed() < Duration::from_secs(90));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(names(&mut shop).await, ["_id_", "at_2dsphere"]);

    // Once more, and the other tab stops it.
    let plan = other
        .prepare_drop(AskedDrop {
            name: name.clone(),
            collection: shop.collection.clone(),
            server: "shop-dev".into(),
            index: other.indexes(&name).await.unwrap()[1].clone(),
            production: false,
        })
        .unwrap();
    other.drop_index(&plan, None).await.unwrap();
    let run = start(&shop, keys(&["at:2dsphere"])).await;
    until_building(&other, &name).await;
    other
        .stop_index(&name, &shop.collection, "shop-dev", "at_2dsphere")
        .await
        .unwrap();
    assert_eq!(stopped(ended(&run).await).why, IndexStop::Dropped);
    assert_eq!(names(&mut shop).await, ["_id_"]);
    let nothing = other.stop_index(&name, &shop.collection, "shop-dev", "at_2dsphere");
    assert_eq!(
        nothing.await,
        Err(DropError::NotBuilding("at_2dsphere".into()))
    );
    other.close().await.unwrap();
    shop.end().await;
}

/// The collection goes away under an index being made. The server must not make a new one.
pub async fn a_collection_that_is_gone_gets_no_index(server: Server) {
    let mut shop = Shop::new(server, "going", vec![doc! { "_id": 1 }]).await;
    let old = plan(&shop, keys(&["a"])).await;
    shop.ask(doc! { "drop": "going" }).await;
    let gone = shop.handle.prepare_index(asked(&shop, keys(&["a"]))).await;
    assert_eq!(
        gone.unwrap_err().to_string(),
        "The collection qd_bulk_test.going no longer exists."
    );
    let replaced = IndexStop::Refused(IndexRefusal::Replaced);
    let run = shop.handle.create_index(&old, None).unwrap();
    assert_eq!(stopped(ended(&run).await).why, replaced);
    let list = doc! { "listCollections": 1, "filter": { "name": "going" } };
    let answer = shop.ask(list).await;
    let found = answer.get_document("cursor").unwrap();
    assert!(found.get_array("firstBatch").unwrap().is_empty());

    shop.ask(doc! { "create": "going" }).await;
    slow(&mut shop).await;
    let run = start(&shop, keys(&["at:2dsphere"])).await;
    until_building(&shop.handle, &shop.name()).await;
    shop.ask(doc! { "drop": "going" }).await;
    let end = stopped(ended(&run).await);
    assert_eq!(end.why, replaced, "{end}");
    shop.end().await;
}

pub async fn a_refusal_says_what_is_in_the_way(server: Server) {
    let order = |n: i32| doc! { "_id": n, "number": n % 17, "tags": ["a"], "more": ["b"] };
    let mut shop = Shop::new(server, "refused", (0..40).map(order).collect()).await;
    let unique = |typed: &[&str]| NewDocumentIndex {
        unique: true,
        ..keys(typed)
    };
    let end = stopped(ended(&start(&shop, unique(&["number"])).await).await);
    let text = end.to_string();
    let start_of = "The index was not created: it is unique, but at least two documents have \
                    number: ";
    assert!(text.starts_with(start_of), "{text}");
    let filter = end.duplicates().unwrap();
    let found = shop.plan(filter, "{$set: {seen: true}}").await.unwrap();
    assert!(found.count() > 1, "{filter}");

    let end = stopped(ended(&start(&shop, unique(&["none"])).await).await);
    assert!(end.to_string().ends_with("none: null or no none."), "{end}");
    let end = stopped(ended(&start(&shop, keys(&["tags", "more"])).await).await);
    let text = end.to_string();
    assert!(text.contains("cannot index parallel arrays"), "{text}");
    assert!(!text.contains("caused by"), "{text}");
    assert_eq!(names(&mut shop).await, ["_id_"]);

    // One who may only read.
    shop.admin
        .ask(DATABASE, doc! { "drop": "index_rights" })
        .await;
    let create =
        doc! { "createIndexes": "index_rights", "indexes": [{ "key": { "a": 1 }, "name": "a_1" }] };
    shop.admin.run(DATABASE, create).await;
    let reader = open(&server.config("qd_read")).await;
    let name = CollectionName::new(DATABASE, "index_rights");
    let mut of = asked(&shop, keys(&["b"]));
    of.name = name.clone();
    let plan = reader.prepare_index(of).await.unwrap();
    let run = reader.create_index(&plan, None).unwrap();
    assert_eq!(
        stopped(ended(&run).await).to_string(),
        "The index was not created: this user may not create indexes of qd_test.index_rights on \
         this server."
    );
    let plan = reader
        .prepare_drop(AskedDrop {
            index: reader.indexes(&name).await.unwrap()[1].clone(),
            name,
            collection: shop.collection.clone(),
            server: "shop-dev".into(),
            production: false,
        })
        .unwrap();
    assert_eq!(
        reader
            .drop_index(&plan, None)
            .await
            .unwrap_err()
            .to_string(),
        "The index was not dropped: this user may not drop indexes of qd_test.index_rights on \
         this server."
    );
    reader.close().await.unwrap();
    shop.admin
        .run(DATABASE, doc! { "drop": "index_rights" })
        .await;
    shop.end().await;
}

/// Every kind of index: made, read, dropped, and nothing else goes with it.
pub async fn indexes_are_made_and_dropped_one_by_one(server: Server) {
    let mut shop = Shop::new(server, "kinds", vec![doc! { "_id": 1, "n": 1 }]).await;
    let open = NewDocumentIndex {
        filter: Some(bytes(&doc! { "status": "open" })),
        unique: true,
        ..keys(&["status", "-placed_at"])
    };
    let old = NewDocumentIndex {
        expires_after_seconds: Some(63_072_000),
        ..keys(&["since"])
    };
    let named = NewDocumentIndex {
        name: "Größe 'x'".into(),
        ..keys(&["address.city", "n:hashed"])
    };
    let all = [
        open,
        old,
        named,
        keys(&["title:text", "body:text"]),
        keys(&["at:2dsphere"]),
    ];
    for index in all.clone() {
        let end = done(ended(&start(&shop, index).await).await);
        assert_eq!(end.how, IndexReady::Made);
    }
    let found = there(&mut shop).await;
    let wanted = [
        doc! { "v": 2, "key": { "_id": 1 }, "name": "_id_" },
        doc! {
            "v": 2, "key": { "status": 1, "placed_at": -1 }, "name": "status_1_placed_at_-1",
            "unique": true, "partialFilterExpression": { "status": "open" },
        },
        doc! {
            "v": 2, "key": { "since": 1 }, "name": "since_1", "expireAfterSeconds": 63_072_000,
        },
        doc! {
            "v": 2, "key": { "address.city": 1, "n": "hashed" }, "name": "Größe 'x'",
        },
    ];
    let sorted = |document: &Document| {
        let mut entries: Vec<_> = document.clone().into_iter().collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        entries
    };
    for (found, wanted) in found.iter().zip(&wanted) {
        assert_eq!(sorted(found), sorted(wanted));
    }
    // The same once more is in the way of itself.
    for index in all {
        let again = shop.handle.prepare_index(asked(&shop, index)).await;
        let said = again.unwrap_err().to_string();
        assert!(
            said.contains("is already an index on the same keys"),
            "{said}"
        );
    }

    let mut left = names(&mut shop).await;
    assert_eq!(left.len(), 6);
    for index in shop.handle.indexes(&shop.name()).await.unwrap() {
        let of = AskedDrop {
            name: shop.name(),
            collection: shop.collection.clone(),
            server: "shop-prod".into(),
            index: index.clone(),
            production: true,
        };
        let plan = match shop.handle.prepare_drop(of) {
            Ok(plan) => plan,
            Err(never) => {
                assert_eq!(index.name, "_id_", "{never}");
                continue;
            }
        };
        let dropped = shop.handle.drop_index(&plan, plan.name_to_type()).await;
        left.retain(|name| *name != index.name);
        let has: Vec<_> = dropped.unwrap().left.unwrap();
        let has: Vec<_> = has.into_iter().map(|it| it.name).collect();
        assert_eq!(has, left);
        assert_eq!(names(&mut shop).await, left);
    }
    assert_eq!(left, ["_id_"]);

    // A name that is every name to the server never gets there.
    shop.ask(doc! { "createIndexes": "kinds", "indexes": [{ "key": { "n": 1 }, "name": "n_1" }] })
        .await;
    let mut index = shop.handle.indexes(&shop.name()).await.unwrap().remove(1);
    index.name = "*".into();
    let every = shop.handle.prepare_drop(AskedDrop {
        name: shop.name(),
        collection: shop.collection.clone(),
        server: "shop-dev".into(),
        index,
        production: false,
    });
    assert!(matches!(every, Err(DropError::Never(_))));
    let stop = shop
        .handle
        .stop_index(&shop.name(), &shop.collection, "shop-dev", "*");
    assert_eq!(stop.await, Err(DropError::NotBuilding("*".into())));
    assert_eq!(names(&mut shop).await, ["_id_", "n_1"]);
    shop.end().await;
}

/// What the core refuses, the server refuses too or never does; what the core lets through, the
/// server takes.
pub async fn the_rules_are_those_of_the_server(server: Server) {
    let mut shop = Shop::new(server, "rules", vec![doc! { "_id": 1 }]).await;
    let driver = MongoDbDriver::default();
    let with = |filter: Document| NewDocumentIndex {
        filter: Some(bytes(&filter)),
        ..keys(&["a"])
    };
    let pattern = || bson::Regex {
        pattern: bson::cstr!("x").into(),
        options: bson::cstr!("").into(),
    };
    let area = doc! { "$geometry": {
        "type": "Polygon", "coordinates": [[[0, 0], [0, 1], [1, 1], [0, 0]]],
    } };
    let conditions = [
        doc! { "a": 1, "b.c": "x" },
        doc! { "a": Bson::Null },
        doc! { "a": { "b": 1 } },
        doc! { "a": [1, 2] },
        doc! { "a": {} },
        doc! {},
        doc! { "a": { "$eq": 1 } },
        doc! { "a": { "$gt": 1, "$gte": 1, "$lt": 9, "$lte": 9 } },
        doc! { "a": { "$in": [1, "x", null] } },
        doc! { "a": { "$in": [pattern()] } },
        doc! { "a": { "$nin": [1] } },
        doc! { "a": { "$ne": 1 } },
        doc! { "a": { "$not": { "$gt": 1 } } },
        doc! { "a": { "$exists": true } },
        doc! { "a": { "$exists": 1 } },
        doc! { "a": { "$exists": false } },
        doc! { "a": { "$exists": 0 } },
        doc! { "a": { "$type": "string" } },
        doc! { "a": { "$type": ["string", 16] } },
        doc! { "a": { "$size": 1 } },
        doc! { "a": { "$all": [1, 2] } },
        doc! { "a": { "$mod": [2, 0] } },
        doc! { "a": { "$elemMatch": { "b": 1 } } },
        doc! { "a": { "$regex": "x" } },
        doc! { "a": pattern() },
        doc! { "a": { "$geoWithin": area.clone() } },
        doc! { "a": { "$geoIntersects": area } },
        doc! { "a": { "$bitsAllSet": 1 } },
        doc! { "$and": [{ "a": 1 }, { "b": { "$gt": 1 } }] },
        doc! { "$or": [{ "a": 1 }, { "$and": [{ "b": 1 }, { "c": 1 }] }] },
        doc! { "$or": [{ "a": 1 }, { "b": { "$ne": 1 } }] },
        doc! { "$nor": [{ "a": 1 }] },
        doc! { "$expr": { "$gt": ["$a", 1] } },
        doc! { "$jsonSchema": { "required": ["a"] } },
        doc! { "$where": "true" },
        doc! { "$comment": "x" },
        doc! { "a": { "$ref": "customers", "$id": 1 } },
    ];
    let mut indexes: Vec<_> = conditions.map(with).into();
    for typed in [
        &["a"][..],
        &["a.b", "-c"],
        &["_id"],
        &["_id", "a"],
        &["-_id", "a"],
        &["a.$id"],
        &["a.0.b"],
        &["$a"],
        &["a.$b"],
        &["a..b"],
        &["a."],
        &[".a"],
        &["a", "-a"],
        &["a:hashed"],
        &["a", "b:hashed"],
        &["a:hashed", "b:hashed"],
        &["a:text", "b:text"],
        &["a:text", "b", "c:text"],
        &["a:text", "b:hashed"],
        &["a:2dsphere", "b:text"],
        &["a:2dsphere", "b:2dsphere"],
        &["a:2dsphere", "b:hashed"],
        &["_id:hashed"],
        &["_id:text"],
        &["-_id"],
    ] {
        for unique in [false, true] {
            indexes.push(NewDocumentIndex {
                unique,
                ..keys(typed)
            });
        }
    }
    for typed in [
        &["a"][..],
        &["-a"],
        &["a", "b"],
        &["_id"],
        &["a:hashed"],
        &["a:2dsphere"],
        &["a:text"],
    ] {
        for after in [0, 2_147_483_647, 2_147_483_648] {
            indexes.push(NewDocumentIndex {
                expires_after_seconds: Some(after),
                ..keys(typed)
            });
        }
    }
    let mut wrong = Vec::new();
    for index in indexes {
        let ours = driver.index_command("rules", &index);
        // As `mongosh` would send it.
        let mut key = RawDocumentBuf::new();
        for IndexKey { path, order } in &index.keys {
            let path = CString::try_from(path.as_str()).unwrap();
            match order {
                KeyOrder::Ascending => key.append(path, 1),
                KeyOrder::Descending => key.append(path, -1),
                KeyOrder::Special(kind) => key.append(path, kind.as_str()),
            }
        }
        let mut theirs = rawdoc! { "key": key, "name": "tried" };
        if index.unique {
            theirs.append(bson::cstr!("unique"), true);
        }
        if let Some(DocumentBytes(filter)) = &index.filter {
            let filter = RawDocument::from_bytes(filter).unwrap();
            theirs.append(bson::cstr!("partialFilterExpression"), filter);
        }
        if let Some(after) = index.expires_after_seconds {
            theirs.append(bson::cstr!("expireAfterSeconds"), after as i64);
        }
        let create = rawdoc! {
            "createIndexes": "rules", "indexes": [theirs.clone()], "$db": BULK,
        };
        let answer = shop.admin.send(create.as_bytes()).await;
        let takes = answer.get("errmsg").is_none();
        let expires = index.expires_after_seconds.is_some();
        let special = matches!(index.keys[0].order, KeyOrder::Special(_));
        let of_the_id = index.keys.len() == 1 && index.keys[0].path == "_id";
        // It takes these, and never deletes a document by them; the last is what is there.
        let useless = expires && special;
        let same = takes == ours.is_ok() || useless && ours.is_err();
        if !same && !(of_the_id && !expires) {
            wrong.push(format!("{theirs:?}: {:?}, {answer}", ours.err()));
        }
        let drop = doc! { "dropIndexes": "rules", "index": "*" };
        shop.ask(drop).await;
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    shop.end().await;
}

/// Whether an index is in the way of another: the server says so of every two of these.
pub async fn what_is_in_the_way_is_what_the_server_says(server: Server) {
    let mut shop = Shop::new(server, "in_the_way", vec![doc! { "_id": 1 }]).await;
    let filtered = |status: &str| NewDocumentIndex {
        filter: Some(bytes(&doc! { "status": status })),
        ..keys(&["a"])
    };
    let new = [
        keys(&["a"]),
        keys(&["-a"]),
        keys(&["a", "b"]),
        keys(&["a:hashed"]),
        keys(&["a:text"]),
        keys(&["b:text"]),
        keys(&["a:text", "b:text"]),
        keys(&["a:2dsphere"]),
        filtered("open"),
        filtered("paid"),
        NewDocumentIndex {
            unique: true,
            ..keys(&["a"])
        },
        NewDocumentIndex {
            expires_after_seconds: Some(5),
            ..keys(&["a"])
        },
        NewDocumentIndex {
            expires_after_seconds: Some(6),
            ..keys(&["a"])
        },
    ];
    let mut old: Vec<Document> = Vec::new();
    let driver = MongoDbDriver::default();
    for index in &new {
        let command = driver.index_command("in_the_way", index).unwrap();
        old.push(Document::from_reader(command.definition.0.as_slice()).unwrap());
    }
    old.push(doc! { "key": { "a": 1 }, "sparse": true });
    old.push(doc! { "key": { "a": 1 }, "hidden": true });
    old.push(doc! { "key": { "a": 1 }, "collation": { "locale": "vi" } });
    old.push(doc! { "key": { "a": 1.0 } });
    old.push(doc! { "key": { "a": "text" }, "weights": { "a": 5 } });
    let mut wrong = Vec::new();
    for (at, mut old) in old.into_iter().enumerate() {
        old.insert("name", "old");
        shop.ask(doc! { "createIndexes": "in_the_way", "indexes": [old.clone()] })
            .await;
        let there = shop.handle.indexes(&shop.name()).await.unwrap();
        for index in &new {
            for name in ["new", "old"].into_iter().take(if at < 2 { 2 } else { 1 }) {
                let index = NewDocumentIndex {
                    name: name.into(),
                    ..index.clone()
                };
                let command = driver.index_command("in_the_way", &index).unwrap();
                let clash = driver.index_clash(&command, &there);
                let sent = Document::from_reader(command.definition.0.as_slice()).unwrap();
                let create = doc! { "createIndexes": "in_the_way", "indexes": [sent.clone()] };
                let answer = shop.admin.ask(BULK, create).await;
                let made = answer
                    .get_i32("numIndexesAfter")
                    .is_ok_and(|count| count == 3);
                if made != clash.is_none() {
                    wrong.push(format!("{old} and {sent}: {clash:?}, {answer}"));
                }
                if made {
                    shop.ask(doc! { "dropIndexes": "in_the_way", "index": "new" })
                        .await;
                }
            }
        }
        shop.ask(doc! { "dropIndexes": "in_the_way", "index": "*" })
            .await;
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    shop.end().await;
}

/// Counts what the server would delete, has it make the index, and waits for its next round: a
/// minute.
pub async fn the_server_deletes_what_was_counted(server: Server) {
    let ago =
        |days: i64| DateTime::from_millis(DateTime::now().timestamp_millis() - days * 86_400_000);
    let values: Vec<(Bson, bool)> = vec![
        (ago(31).into(), true),
        (ago(29).into(), false),
        (ago(-900).into(), false),
        (DateTime::from_millis(-1_000_000_000_000).into(), true),
        (vec![Bson::from(ago(-9)), ago(31).into()].into(), true),
        (vec![Bson::from(ago(-9)), ago(3).into()].into(), false),
        (vec![Bson::from("x"), ago(31).into()].into(), true),
        (Vec::<Bson>::new().into(), false),
        ("2020-01-01".into(), false),
        (5_i64.into(), false),
        (Bson::Null, false),
        (doc! { "at": ago(31) }.into(), false),
        (bson::oid::ObjectId::from_bytes([0; 12]).into(), false),
        (
            bson::Timestamp {
                time: 1_500_000_000,
                increment: 1,
            }
            .into(),
            false,
        ),
    ];
    let of = |(id, (at, old)): (usize, &(Bson, bool))| {
        doc! { "_id": id as i32, "log": { "at": at.clone() }, "old": *old, "open": id % 2 == 0 }
    };
    let documents: Vec<_> = values.iter().enumerate().map(of).collect();
    let month = |filter: Option<Document>| NewDocumentIndex {
        filter: filter.as_ref().map(bytes),
        expires_after_seconds: Some(30 * 86_400),
        ..keys(&["log.at"])
    };
    for (name, filter) in [("all_old", None), ("open_old", Some(doc! { "open": true }))] {
        let mut shop = Shop::new(server, name, documents.clone()).await;
        let mut old = doc! { "old": true };
        old.extend(filter.clone().unwrap_or_default());
        let wanted = shop.count(old.clone()).await;
        assert!(wanted > 0);
        let plan = plan(&shop, month(filter)).await;
        assert_eq!(plan.expired(), Some(wanted));
        assert_eq!(plan.name_to_type(), Some(name));
        let run = shop.handle.create_index(&plan, Some(name)).unwrap();
        done(ended(&run).await);
        let since = Instant::now();
        while shop.count(old.clone()).await > 0 {
            assert!(since.elapsed() < Duration::from_secs(150));
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(shop.count(doc! {}).await, documents.len() as u64 - wanted);
        shop.end().await;
    }
}
