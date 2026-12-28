//! Many documents changed at once in a real MongoDB, and counted again by another client. In a
//! database of its own: what goes wrong here must not reach the documents of other tests.

use std::sync::Arc;
use std::time::{Duration, Instant};

use bson::{Bson, DateTime, Decimal128, Document, RawDocument, doc};
use qd_core::{
    BulkWork, CollectionName, ConnectionConfig, DocumentCollection, DocumentNode, SampledAfter,
};
use qd_driver::DocumentDriver;
use qd_driver_mongodb::MongoDbDriver;
use qd_engine::{
    Bulk, BulkDone, BulkEnd, BulkError, BulkPlan, BulkRun, BulkStop, BulkStopped, BulkWay,
    DocumentsHandle, Doubt,
};
use qd_tunnel::testing::Proxy;

use crate::saves::open;
use crate::server::{Admin, Server};

pub const BULK: &str = "qd_bulk_test";

pub struct Shop {
    pub handle: DocumentsHandle,
    pub admin: Admin,
    pub collection: DocumentCollection,
}

impl Shop {
    pub async fn new(server: Server, name: &str, documents: Vec<Document>) -> Self {
        Self::on(&server.config("qd"), server, name, documents).await
    }

    /// Opens `config`, which leads to `server`.
    pub async fn on(
        config: &ConnectionConfig,
        server: Server,
        name: &str,
        documents: Vec<Document>,
    ) -> Self {
        let mut admin = server.admin("root").await;
        admin.ask(BULK, doc! { "drop": name }).await;
        admin.run(BULK, doc! { "create": name }).await;
        for some in documents.chunks(10_000) {
            let insert = doc! { "insert": name, "documents": some.to_vec() };
            let answer = admin.run(BULK, insert).await;
            assert!(!answer.contains_key("writeErrors"), "{answer}");
        }
        let handle = open(config).await;
        let mut collections = handle.collections(BULK).await.unwrap().into_iter();
        Self {
            handle,
            admin,
            collection: collections.find(|it| it.name == name).unwrap(),
        }
    }

    pub fn name(&self) -> CollectionName {
        CollectionName::new(BULK, &self.collection.name)
    }

    /// `change` as it is typed; an empty one deletes.
    pub fn bulk(&self, filter: &str, change: &str) -> Bulk {
        let texts = self.handle.texts();
        let read = |change| {
            texts
                .read_change(change)
                .unwrap_or_else(|it| panic!("{it}"))
        };
        Bulk {
            name: self.name(),
            collection: self.collection.clone(),
            server: "shop-dev".into(),
            filter: texts.read_filter(filter).unwrap(),
            work: match change {
                "" => BulkWork::Delete,
                change => BulkWork::Update(read(change)),
            },
            production: false,
        }
    }

    pub async fn plan(&self, filter: &str, change: &str) -> Result<Arc<BulkPlan>, BulkError> {
        let look = self.handle.prepare_bulk(self.bulk(filter, change))?;
        look.plan().await
    }

    pub async fn start(&self, filter: &str, change: &str) -> BulkRun {
        let plan = self.plan(filter, change).await.unwrap();
        self.handle.run_bulk(&plan, plan.name_to_type()).unwrap()
    }

    pub async fn run(&self, filter: &str, change: &str) -> BulkEnd {
        self.start(filter, change).await.end().await.unwrap()
    }

    pub async fn go_on(&self) -> BulkEnd {
        self.handle.continue_bulk().unwrap().end().await.unwrap()
    }

    pub async fn ask(&mut self, command: Document) -> Document {
        let answer = self.admin.run(BULK, command).await;
        assert!(!answer.contains_key("writeErrors"), "{answer}");
        answer
    }

    /// Another program changes the documents that `filter` finds.
    pub async fn theirs(&mut self, filter: Document, update: Document) {
        let update = doc! { "q": filter, "u": update, "multi": true };
        let name = self.collection.name.clone();
        self.ask(doc! { "update": name, "updates": [update] }).await;
    }

    pub async fn count(&mut self, filter: Document) -> u64 {
        let stages = vec![doc! { "$match": filter }, doc! { "$count": "n" }];
        let name = self.collection.name.clone();
        let count = doc! { "aggregate": name, "pipeline": stages, "cursor": {} };
        let answer = self.ask(count).await;
        let first = answer.get_document("cursor").unwrap();
        let first = first.get_array("firstBatch").unwrap().first();
        let n = first.map(|it| it.as_document().unwrap().get("n").unwrap().clone());
        n.map_or(0, |n| n.as_i32().unwrap() as u64)
    }

    pub async fn all(&mut self) -> Vec<Document> {
        let name = self.collection.name.clone();
        let find = doc! { "find": name, "sort": { "_id": 1 }, "batchSize": 1_000 };
        let answer = self.ask(find).await;
        let cursor = answer.get_document("cursor").unwrap();
        let found = cursor.get_array("firstBatch").unwrap().iter();
        found.map(|it| it.as_document().unwrap().clone()).collect()
    }

    pub async fn end(mut self) {
        let name = self.collection.name.clone();
        self.admin.run(BULK, doc! { "drop": name }).await;
        self.handle.close().await.unwrap();
    }
}

fn stopped(end: BulkEnd) -> BulkStopped {
    *end.expect_err("the run stopped")
}

fn done(end: BulkEnd) -> BulkDone {
    end.unwrap_or_else(|stopped| panic!("{stopped}"))
}

/// `n` from 0, `total` 100, and a `code` that leaves room after it.
fn orders(count: i32) -> Vec<Document> {
    let order = |n: i32| doc! { "_id": n, "n": n, "status": "open", "total": 100, "code": n * 10 };
    (0..count).map(order).collect()
}

/// A document in the middle that the server refuses, for three reasons: the number told is the
/// number that is there, and going on changes each of the others once.
pub async fn a_refusal_in_the_middle_is_told_with_the_true_number(server: Server) {
    for (name, of, bad) in [("small", 1_000, 600), ("large", 12_000, 5_500)] {
        for why in ["rules", "unique", "number"] {
            let collection = format!("refused_{name}_{why}");
            let mut shop = Shop::new(server, &collection, orders(of)).await;
            let one = doc! { "_id": bad };
            let (mend, said) = match why {
                "rules" => {
                    shop.theirs(one.clone(), doc! { "$unset": { "code": 1 } })
                        .await;
                    let rules = doc! { "$jsonSchema": { "required": ["code"] } };
                    shop.ask(doc! { "collMod": &collection, "validator": rules })
                        .await;
                    // Whole, so that the rules take it.
                    (
                        doc! { "$set": { "code": 5 } },
                        "the rules of this collection need the key code.",
                    )
                }
                "unique" => {
                    let index = doc! { "key": { "other": 1 }, "name": "other_1", "unique": true, "sparse": true };
                    shop.ask(doc! { "createIndexes": &collection, "indexes": [index] })
                        .await;
                    shop.theirs(one.clone(), doc! { "$set": { "other": 41 } })
                        .await;
                    shop.theirs(doc! { "_id": bad + 1 }, doc! { "$set": { "other": 51 } })
                        .await;
                    (
                        doc! { "$set": { "other": 1 } },
                        "another document already has other: 51 (unique index other_1).",
                    )
                }
                _ => {
                    shop.theirs(one.clone(), doc! { "$set": { "total": "100" } })
                        .await;
                    (doc! { "$set": { "total": 100 } }, "")
                }
            };
            let change = match why {
                "unique" => {
                    "[{$set: {total: {$add: ['$total', 10]}, \
                     other: {$cond: [{$isNumber: '$other'}, {$add: ['$other', 10]}, '$$REMOVE']}}}]"
                }
                _ => "{$inc: {total: 10}}",
            };
            let plan = shop.plan("{status: 'open'}", change).await.unwrap();
            assert_eq!(plan.count() as i32, of);
            let run = shop.handle.run_bulk(&plan, None).unwrap();
            let end = stopped(run.end().await.unwrap());
            let changed = shop.count(doc! { "total": 110 }).await;
            let text = end.to_string();
            assert_eq!(end.count.changed, changed, "{collection}: {text}");
            assert_eq!(end.doubt, Doubt::None);
            let start = match changed {
                0 => "Nothing was changed. ".to_owned(),
                _ if of == 1_000 => format!("Updated {changed} of 1,000 documents, then stopped. "),
                _ => format!(
                    "Updated {},{:03} of 12,000 documents, then stopped. ",
                    changed / 1_000,
                    changed % 1_000
                ),
            };
            let start = format!("{start}The server refused document {bad}: {said}");
            assert!(text.starts_with(&start), "{collection}: {text}");
            match plan.way() {
                BulkWay::Together => assert_eq!(changed, 0),
                BulkWay::Groups => assert!((1_000..=5_000).contains(&changed), "{changed}"),
                BulkWay::Each => assert_eq!(changed as i32, bad),
            }
            assert_eq!(end.can_continue, changed > 0);

            shop.theirs(one, mend).await;
            if end.can_continue {
                let end = done(shop.go_on().await);
                assert_eq!(end.count.changed as i32, of, "{collection}");
                let all = shop.count(doc! { "total": 110 }).await;
                assert_eq!(all as i32, of, "{collection}: each of them once");
            }
            shop.end().await;
        }
    }
}

/// What a run leaves alone: what another program changed after the review.
pub async fn only_what_was_reviewed_is_changed(server: Server) {
    let mut shop = Shop::new(server, "reviewed", orders(1_200)).await;
    let filter = "{status: 'open', n: {$lt: 1000}}";
    let plan = shop.plan(filter, "{$inc: {total: 10}}").await.unwrap();
    assert_eq!(plan.count(), 1_000);
    assert_eq!(
        plan.command(),
        "db.reviewed.updateMany(\n  {status: 'open', n: {$lt: 1000}},\n  {$inc: {total: 10}})"
    );
    let paid = doc! { "$set": { "status": "paid" } };
    shop.theirs(doc! { "n": { "$lt": 7 } }, paid).await;
    shop.theirs(doc! { "n": 1_100 }, doc! { "$set": { "n": 500 } })
        .await;
    let gone = doc! { "delete": "reviewed", "deletes": [{ "q": { "_id": 8 }, "limit": 1 }] };
    shop.ask(gone).await;
    let run = shop.handle.run_bulk(&plan, None).unwrap();
    let end = done(run.end().await.unwrap());
    assert_eq!(
        end.told("0.1 s"),
        "Updated 992 documents in 0.1 s. 8 no longer matched the filter and were left alone."
    );
    assert_eq!(shop.count(doc! { "total": 110 }).await, 992);

    // The same values once more.
    let end = done(
        shop.run("{status: 'open'}", "{$set: {status: 'open'}}")
            .await,
    );
    assert_eq!((end.count.changed, end.count.same), (0, 1_192));
    let end = done(shop.run("{status: 'open'}", "").await);
    assert_eq!(end.told("0.1 s"), "Deleted 1,192 documents in 0.1 s.");
    assert_eq!(shop.count(doc! {}).await, 7);
    shop.end().await;
}

/// Adds 10 to the total of 40,000 orders, and does `stop` once some of them are changed.
async fn interrupted(shop: &mut Shop, stop: impl AsyncFn(&BulkRun)) -> BulkStopped {
    for _ in 0..10 {
        let run = shop.start("{status: 'open'}", "{$inc: {total: 10}}").await;
        let mut progress = run.progress();
        progress.wait_for(|it| it.done >= 1_000).await.unwrap();
        stop(&run).await;
        // On a busy computer the run may be through before this test goes on.
        match run.end().await.unwrap() {
            Err(stopped) => return *stopped,
            Ok(done) => assert_eq!(done.count.changed, 40_000),
        }
        assert_eq!(shop.count(doc! { "total": 110 }).await, 40_000);
        shop.theirs(doc! {}, doc! { "$set": { "total": 100 } })
            .await;
    }
    panic!("each run was through before it was stopped");
}

/// The connection ends in the middle of a run: the number told is the true one, or a range that
/// has it.
pub async fn a_lost_connection_is_told_with_the_true_number(server: Server, transactions: bool) {
    let config = server.config("qd");
    let upstream = (config.host.clone().unwrap(), config.port.unwrap());
    let proxy = Proxy::start(upstream).await;
    let mut through = config.clone();
    through.port = Some(proxy.port());
    let mut shop = Shop::on(&through, server, "lost", orders(40_000)).await;
    let cut = async |_: &BulkRun| {
        tokio::time::sleep(Duration::from_millis(20)).await;
        proxy.cut();
    };
    let end = interrupted(&mut shop, cut).await;
    let changed = shop.count(doc! { "total": 110 }).await;
    let text = end.to_string();
    let start = "The connection was lost while updating. ";
    assert!(text.starts_with(start), "{text}");
    if transactions {
        assert_eq!(end.count.changed, changed, "{text}");
        assert_eq!(end.doubt, Doubt::None);
        let end = done(shop.go_on().await);
        assert_eq!(end.count.changed, 40_000);
        assert_eq!(shop.count(doc! { "total": 110 }).await, 40_000);
    } else {
        let Doubt::UpTo(more) = end.doubt else {
            panic!("{text}");
        };
        let range = end.count.changed..=end.count.changed + more;
        assert!(range.contains(&changed), "{changed}: {text}");
        assert!(!end.can_continue);
        // Nothing goes on after that.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(shop.count(doc! { "total": 110 }).await, changed);
    }
    shop.end().await;
}

/// The server is out of reach in the middle of a run, also for the question what became of it.
pub async fn a_server_out_of_reach_is_asked_again(server: Server, transactions: bool) {
    let mut config = server.config("qd");
    let upstream = (config.host.clone().unwrap(), config.port.unwrap());
    let proxy = Proxy::start(upstream).await;
    config.port = Some(proxy.port());
    config.options.insert("connect_timeout".into(), "1".into());
    let mut shop = Shop::on(&config, server, "out_of_reach", orders(40_000)).await;
    let freeze = async |run: &BulkRun| {
        proxy.freeze();
        tokio::time::sleep(Duration::from_millis(300)).await;
        // Nothing tells a server that is slow from one that is gone.
        run.cancel();
        if run.progress().borrow().done == 40_000 {
            proxy.thaw();
        }
    };
    let mut end = interrupted(&mut shop, freeze).await;
    // A group that never came to its commit is known not to be there.
    assert!(end.can_check() || transactions, "{end}");
    proxy.thaw();
    if end.can_check() {
        assert!(!end.can_continue, "{end}");
        let start = "The update was cancelled, and shop-dev does not answer. At least ";
        assert!(end.to_string().starts_with(start), "{end}");
        end = stopped(shop.handle.check_bulk().await.unwrap());
    }
    let changed = shop.count(doc! { "total": 110 }).await;
    let known = match end.doubt {
        Doubt::None => end.count.changed..=end.count.changed,
        Doubt::UpTo(more) if !transactions => end.count.changed..=end.count.changed + more,
        _ => panic!("{end}"),
    };
    assert!(known.contains(&changed), "{changed}: {end}");
    assert_eq!(end.can_continue, transactions, "{end}");
    if transactions {
        let end = done(shop.go_on().await);
        assert_eq!(end.count.changed, 40_000);
        assert_eq!(shop.count(doc! { "total": 110 }).await, 40_000);
    }
    shop.end().await;
}

pub async fn a_cancel_is_told_with_the_true_number(server: Server) {
    let mut shop = Shop::new(server, "cancelled", orders(40_000)).await;
    let end = interrupted(&mut shop, async |run: &BulkRun| run.cancel()).await;
    assert_eq!(end.why, BulkStop::Cancelled);
    let changed = shop.count(doc! { "total": 110 }).await;
    assert_eq!(end.count.changed, changed);
    assert!((1_000..40_000).contains(&changed), "{changed}");
    let end = done(shop.go_on().await);
    assert_eq!(end.count.changed, 40_000);
    assert_eq!(shop.count(doc! { "total": 110 }).await, 40_000);
    shop.end().await;
}

/// The collection is dropped after the review, and made again with the same ids.
pub async fn another_collection_of_the_same_name_is_left_alone(server: Server) {
    let mut shop = Shop::new(server, "replaced", orders(10)).await;
    let plan = shop.plan("{}", "").await.unwrap();
    assert_eq!(plan.name_to_type(), Some("replaced"));
    shop.ask(doc! { "drop": "replaced" }).await;
    shop.ask(doc! { "insert": "replaced", "documents": orders(10) })
        .await;
    let run = shop.handle.run_bulk(&plan, Some("replaced")).unwrap();
    let end = stopped(run.end().await.unwrap());
    assert_eq!(
        end.to_string(),
        "Nothing was deleted. qd_bulk_test.replaced was dropped or replaced after you reviewed the \
         delete."
    );
    assert_eq!(shop.count(doc! {}).await, 10);
    shop.end().await;
}

/// Filters that need an index of their own, and the operators that reach into arrays.
pub async fn every_filter_finds_its_documents_again(server: Server) {
    let place = |n: i32| {
        doc! {
            "_id": n, "name": if n % 2 == 0 { "coffee beans" } else { "green tea" },
            "at": { "type": "Point", "coordinates": [f64::from(n) / 1_000.0, 10.0] },
            "items": [{ "sku": "S1", "quantity": 1 }, { "sku": "S2", "quantity": n }],
        }
    };
    let mut shop = Shop::new(server, "filters", (0..100).map(place).collect()).await;
    let indexes = vec![
        doc! { "key": { "name": "text" }, "name": "name_text" },
        doc! { "key": { "at": "2dsphere" }, "name": "at_2dsphere" },
    ];
    shop.ask(doc! { "createIndexes": "filters", "indexes": indexes })
        .await;
    for (at, (filter, change, count)) in [
        ("{$text: {$search: 'coffee'}}", "{$set: {seen: 0}}", 50),
        (
            "{at: {$near: {$geometry: {type: 'Point', coordinates: [0, 10]}, $maxDistance: 5000}}}",
            "{$set: {seen: 1}}",
            46,
        ),
        ("{$where: 'this._id < 30'}", "{$set: {seen: 2}}", 30),
        (
            "{items: {$elemMatch: {sku: 'S2', quantity: {$gte: 90}}}}",
            "{$set: {'items.$.quantity': 0, seen: 3}}",
            10,
        ),
        (
            "{_id: {$gt: 97}}",
            "{$inc: {'items.$[].quantity': 5}, $set: {seen: 4}}",
            2,
        ),
        (
            "",
            "[{$set: {seen: 5, first: {$first: '$items.sku'}}}, {$unset: 'at'}]",
            100,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let end = done(shop.run(filter, change).await);
        assert_eq!(end.count.changed, count, "{filter}");
        assert_eq!(shop.count(doc! { "seen": at as i32 }).await, count);
    }
    let last = &shop.all().await[99];
    let quantity = |at: usize| {
        let item = last.get_array("items").unwrap()[at].as_document().unwrap();
        item.get_i32("quantity").unwrap()
    };
    assert_eq!((quantity(0), quantity(1)), (6, 5));
    assert_eq!(last.get_str("first").unwrap(), "S1");
    shop.end().await;
}

fn decimal(text: &str) -> Bson {
    text.parse::<Decimal128>().unwrap().into()
}

/// Every kind of value that a change can meet.
fn kinds() -> Vec<Document> {
    let values: Vec<Bson> = vec![
        5.into(),
        (-3).into(),
        0.into(),
        i32::MAX.into(),
        5_i64.into(),
        i64::MAX.into(),
        1.5.into(),
        0.1.into(),
        0.0.into(),
        1e300.into(),
        f64::INFINITY.into(),
        f64::NAN.into(),
        decimal("1.50"),
        decimal("0.00"),
        Bson::Null,
        "x".into(),
        "".into(),
        vec![1, 2].into(),
        Vec::<Bson>::new().into(),
        doc! { "a": 1 }.into(),
        doc! { "a": { "b": 1 } }.into(),
        doc! {}.into(),
        DateTime::from_millis(0).into(),
        true.into(),
        vec![Bson::from(doc! { "a": 1, "b": 2 }), 5.into()].into(),
    ];
    let with = |(id, v): (usize, Bson)| doc! { "_id": id as i32, "v": v, "w": "kept" };
    let mut all: Vec<_> = values.into_iter().enumerate().map(with).collect();
    all.push(doc! { "_id": all.len() as i32, "w": "kept" });
    all
}

const CHANGES: [&str; 34] = [
    "{$inc: {v: 2}}",
    "{$inc: {v: -7}}",
    "{$inc: {v: Long('2')}}",
    "{$inc: {v: 0.5}}",
    "{$inc: {v: Decimal128('0.10')}}",
    "{$inc: {v: 0}}",
    "{$mul: {v: 2}}",
    "{$mul: {v: -7}}",
    "{$mul: {v: Long('2')}}",
    "{$mul: {v: 0.5}}",
    "{$mul: {v: 1}}",
    "{$mul: {v: Decimal128('0.10')}}",
    "{$min: {v: 2}}",
    "{$min: {v: 'm'}}",
    "{$min: {v: null}}",
    "{$max: {v: 2}}",
    "{$max: {v: Decimal128('0.10')}}",
    "{$max: {v: {a: 5}}}",
    "{$max: {v: ISODate('2024-02-01')}}",
    "{$set: {v: 5}}",
    "{$set: {'v.a': 5}}",
    "{$set: {'v.a.b': 5, new: [1]}}",
    "{$set: {'v.0': 5}}",
    "{$set: {'v.4': 5}}",
    "{$unset: {v: ''}}",
    "{$unset: {'v.a': '', none: ''}}",
    "{$unset: {'v.0': ''}}",
    "{$inc: {'v.a': 1}}",
    "{$rename: {v: 'x'}}",
    "{$rename: {v: 'w'}}",
    "{$rename: {'v.a': 'y'}}",
    "{$rename: {w: 'v.a'}}",
    "{$rename: {'v.0': 'y'}}",
    "[{$set: {v: {$ifNull: ['$v', 'none']}, 'n.m': '$w'}}, {$unset: 'w'}]",
];

fn at<'a>(document: &'a Document, path: &str) -> Option<&'a Bson> {
    let mut steps = path.split('.');
    let mut value = document.get(steps.next()?)?;
    for step in steps {
        value = match value {
            Bson::Document(inner) => inner.get(step)?,
            Bson::Array(items) => items.get(step.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(value)
}

/// The value as the samples show it.
fn shown(value: Option<&Bson>) -> Option<DocumentNode> {
    let document = doc! { "v": value?.clone() }.to_vec().unwrap();
    let mut nodes = MongoDbDriver::default().nodes(&document, &[], 0..1).nodes;
    nodes[0].key = None;
    nodes.pop()
}

/// What the samples say of a change is what the change does then, value by value and byte by byte.
/// A document at a time, so that one that is refused does not keep the others from being changed.
pub async fn samples_say_what_a_change_does(server: Server) {
    let mut shop = Shop::new(server, "samples", Vec::new()).await;
    let mut wrong = Vec::new();
    let mut compared = 0;
    for change in CHANGES {
        shop.ask(doc! { "delete": "samples", "deletes": [{ "q": {}, "limit": 0 }] })
            .await;
        shop.ask(doc! { "insert": "samples", "documents": kinds() })
            .await;
        let mut said = Vec::new();
        for ids in (0..kinds().len()).collect::<Vec<_>>().chunks(5) {
            let filter = format!("{{_id: {{$in: {ids:?}}}}}");
            let plan = shop.plan(&filter, change).await.unwrap();
            assert_eq!(plan.samples().len(), ids.len());
            said.extend_from_slice(plan.samples());
        }
        assert_eq!(shop.all().await.len(), kinds().len());
        for (before, sample) in kinds().iter().zip(&said) {
            let id = before.get_i32("_id").unwrap();
            let read = RawDocument::from_bytes(&sample.document.0).unwrap();
            assert_eq!(read.get_i32("_id").unwrap(), id);
            let update = shop.handle.texts().read_change(change).unwrap();
            let mut command = doc! {
                "update": "samples", "updates": [{ "q": { "_id": id }, "multi": true }],
            };
            let update = RawDocument::from_bytes(&update.update.0).unwrap();
            let update = Document::try_from(update).unwrap();
            let update: Bson = match change.starts_with('[') {
                true => update
                    .into_iter()
                    .map(|(_, it)| it)
                    .collect::<Vec<_>>()
                    .into(),
                false => update.into(),
            };
            let updates = command.get_array_mut("updates").unwrap();
            updates[0].as_document_mut().unwrap().insert("u", update);
            let refused = shop
                .admin
                .run(BULK, command)
                .await
                .contains_key("writeErrors");
            let find = doc! { "find": "samples", "filter": { "_id": id } };
            let answer = shop.ask(find).await;
            let cursor = answer.get_document("cursor").unwrap();
            let after = cursor.get_array("firstBatch").unwrap()[0]
                .as_document()
                .unwrap();
            compared += 1;
            let mut problem = |what: String| {
                wrong.push(format!("{change} on {before}: {what}; server: {after}"));
            };
            if refused != sample.refusal().is_some() {
                problem(format!("refused {refused}, said {:?}", sample.refusal()));
                continue;
            }
            for key in &sample.keys {
                if shown(at(before, &key.path)) != key.before {
                    problem(format!("{} before: {:?}", key.path, key.before));
                }
                match &key.after {
                    SampledAfter::Is(is) if !refused => {
                        if shown(at(after, &key.path)) != *is {
                            problem(format!("{} after: {is:?}", key.path));
                        }
                    }
                    SampledAfter::NotShown => problem(format!("{} is not shown", key.path)),
                    _ => {}
                }
            }
            // No key is changed that the sample does not name.
            for (key, value) in after.iter().filter(|_| !refused) {
                let named = |it: &str| it == key || it.starts_with(&format!("{key}."));
                let is_other = format!("{:?}", before.get(key)) != format!("{:?}", Some(value));
                if is_other && !sample.keys.iter().any(|it| named(&it.path)) {
                    problem(format!("{key} is not named"));
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {compared}:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    shop.end().await;
}

/// Operators whose result nobody computes, and a pipeline that the server does not take.
pub async fn samples_say_when_they_do_not_know(server: Server) {
    let order = doc! { "_id": 1, "tags": ["a"], "total": "10" };
    let shop = Shop::new(server, "unsure", vec![order]).await;
    for change in [
        "{$push: {tags: 'b'}}",
        "{$addToSet: {tags: 'b'}}",
        "{$pull: {tags: 'a'}}",
        "{$pullAll: {tags: ['a']}}",
        "{$pop: {tags: 1}}",
        "{$set: {'tags.$[]': 'b'}}",
        "{$currentDate: {tags: true}}",
        "{$bit: {tags: {or: 1}}}",
    ] {
        let plan = shop.plan("", change).await.unwrap();
        let key = &plan.samples()[0].keys[0];
        assert_eq!(key.after, SampledAfter::NotShown, "{change}");
        let is_shown = key.path == "tags";
        assert_eq!(
            key.before.as_ref().and_then(|it| it.inside),
            is_shown.then_some(1)
        );
        assert_eq!(plan.refused_samples(), None);
    }
    let plan = shop.plan("", "{$inc: {total: 1}}").await.unwrap();
    assert_eq!(
        plan.refused_samples().unwrap(),
        "This document would be refused: $inc needs a number."
    );
    let plan = shop
        .plan("", "[{$set: {total: {$add: ['$total', 1]}}}]")
        .await;
    let refused = plan.unwrap().refused_samples().unwrap();
    assert!(
        refused.starts_with("This document would be refused: "),
        "{refused}"
    );
    let plan = shop.plan("", "[{$replaceWith: {_id: 2}}]").await.unwrap();
    assert_eq!(
        plan.refused_samples().unwrap(),
        "This document would be refused: _id can't be changed."
    );
    let wrong = shop.plan("", "[{$set: {total: {$toUper: '$tags'}}}]").await;
    let wrong = wrong.unwrap_err().to_string();
    assert!(
        wrong.starts_with("The server refused this change: "),
        "{wrong}"
    );
    assert!(wrong.contains("$toUper"), "{wrong}");
    // Only the server knows, and it says so before it has changed anything.
    let end = stopped(shop.run("", "{$bit: {tags: {no: 1}}}").await);
    let said = end.to_string();
    let start = "Nothing was changed. The server refused the update: ";
    assert!(said.starts_with(start), "{said}");
    shop.end().await;
}

/// How much memory this process has, in MB.
fn resident() -> u64 {
    let id = std::process::id().to_string();
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &id])
        .output();
    let out = String::from_utf8(out.unwrap().stdout).unwrap();
    out.trim().parse::<u64>().unwrap() / 1024
}

/// Prints how long a million orders take, next to one command for all of them, and what the ids
/// of five million documents take in memory.
pub async fn timings(server: Server) {
    let mut shop = Shop::new(server, "timed", Vec::new()).await;
    let numbers = |thousands: i32| {
        vec![
            doc! { "$documents": [{ "k": { "$range": [0, thousands] } }] },
            doc! { "$unwind": "$k" },
            doc! { "$set": { "n": { "$range": [0, 1_000] } } },
            doc! { "$unwind": "$n" },
            doc! { "$set": { "n": { "$add": [{ "$multiply": ["$k", 1_000] }, "$n"] } } },
        ]
    };
    let id = doc! { "$toObjectId": { "$concat": [
        "660000000000", { "$substrBytes": [
            { "$toString": { "$add": [1_000_000_000_000_i64, "$n"] } }, 1, 12,
        ] },
    ] } };
    let make = async |shop: &mut Shop, thousands, project: Document| {
        let mut stages = numbers(thousands);
        stages.extend([doc! { "$project": project }, doc! { "$out": "timed" }]);
        shop.ask(doc! { "aggregate": 1, "pipeline": stages, "cursor": {} })
            .await;
        let mut collections = shop.handle.collections(BULK).await.unwrap().into_iter();
        shop.collection = collections.find(|it| it.name == "timed").unwrap();
    };
    let order = doc! {
        "_id": id.clone(), "number": "$n", "customer": { "$mod": ["$n", 50_000] },
        "status": { "$literal": "open" }, "total": { "$toDecimal": { "$mod": ["$n", 9_000] } },
        "placed": { "$add": [DateTime::from_millis(0), { "$multiply": ["$n", 60_000] }] },
        "note": { "$concat": ["x".repeat(200), { "$toString": "$n" }] },
    };
    make(&mut shop, 1_000, order).await;
    let index = |key: &str| doc! { "key": { key: 1 }, "name": key };
    let indexes = vec![index("customer"), index("placed")];
    shop.ask(doc! { "createIndexes": "timed", "indexes": indexes })
        .await;

    let begun = Instant::now();
    shop.theirs(doc! { "status": "open" }, doc! { "$inc": { "total": 1 } })
        .await;
    println!("one updateMany by hand: {:.1?}", begun.elapsed());
    for (filter, change) in [
        (
            "{status: 'open', number: {$lt: 10000}}",
            "{$inc: {total: 1}}",
        ),
        ("{status: 'open'}", "{$inc: {total: 1}}"),
        ("{status: 'open'}", ""),
    ] {
        let begun = Instant::now();
        let plan = shop.plan(filter, change).await.unwrap();
        let read = begun.elapsed();
        let run = shop.handle.run_bulk(&plan, plan.name_to_type()).unwrap();
        let end = done(run.end().await.unwrap());
        let changed = end.count.changed;
        println!(
            "{change:20} {:?} {changed}: found in {read:.1?}, written in {:.1?}",
            plan.way(),
            end.elapsed
        );
    }

    make(&mut shop, 5_000, doc! { "_id": id }).await;
    let (before, begun) = (resident(), Instant::now());
    let plan = shop.plan("", "").await.unwrap();
    println!(
        "{} ids: read in {:.1?}, {} MB; the process went from {before} to {} MB",
        plan.count(),
        begun.elapsed(),
        plan.memory() >> 20,
        resident()
    );
    shop.end().await;
}
