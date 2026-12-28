//! Documents edited and saved in a real MongoDB while another program changes them, the same on
//! every version.

use std::sync::Arc;
use std::time::Duration;

use bson::oid::ObjectId;
use bson::{Bson, Document, RawDocument, doc};
use qd_core::{
    CollectionName, ConnectionConfig, DocumentBytes, DocumentChange, DocumentCollection,
    DocumentQuery, DocumentStep, Error, NewDocument,
};
use qd_engine::{
    DeletedDocument, DocumentEdits, DocumentRow, DocumentSaveError, DocumentsHandle,
    DocumentsSaved, EditedDocument, Engine, Secrets, Settings,
};
use qd_tunnel::testing::Proxy;

use crate::server::{Admin, DATABASE, PASSWORD, Server};

pub fn secrets() -> Secrets {
    Secrets::database(Some(PASSWORD.into()))
}

pub async fn open(config: &ConnectionConfig) -> DocumentsHandle {
    let engine = Engine::with_default_drivers(Settings::default());
    let handle = engine.open_documents(config, &secrets()).await;
    handle.unwrap_or_else(|error| panic!("{error}; start MongoDB with docker compose"))
}

/// One collection of the test database, and what a grid that shows it edits.
pub struct Shop {
    pub handle: DocumentsHandle,
    pub admin: Admin,
    pub name: CollectionName,
    pub collection: DocumentCollection,
}

pub fn steps(path: &str) -> Vec<DocumentStep> {
    let step = |step: &str| match step.parse() {
        Ok(place) => DocumentStep::Item(place),
        Err(_) => DocumentStep::Key(step.to_owned()),
    };
    path.split('.').map(step).collect()
}

impl Shop {
    pub async fn new(server: Server, name: &str, options: Document) -> Self {
        Self::on(&server.config("qd"), server, name, options).await
    }

    /// Opens `config`, which leads to `server`.
    pub async fn on(
        config: &ConnectionConfig,
        server: Server,
        name: &str,
        options: Document,
    ) -> Self {
        let mut admin = server.admin("root").await;
        admin.drop(name).await;
        let mut create = doc! { "create": name };
        create.extend(options);
        admin.run(DATABASE, create).await;
        let handle = open(config).await;
        let mut collections = handle.collections(DATABASE).await.unwrap().into_iter();
        Self {
            handle,
            admin,
            name: CollectionName::new(DATABASE, name),
            collection: collections.find(|it| it.name == name).unwrap(),
        }
    }

    pub async fn put(&mut self, documents: Vec<Document>) {
        let name = self.name.collection.as_str();
        let empty = doc! { "delete": name, "deletes": [{ "q": {}, "limit": 0 }] };
        self.admin.run(DATABASE, empty).await;
        let insert = doc! { "insert": name, "documents": documents };
        let answer = self.admin.run(DATABASE, insert).await;
        assert!(!answer.contains_key("writeErrors"), "{answer}");
    }

    /// Another program.
    pub async fn theirs(&mut self, id: impl Into<Bson>, update: impl Into<Bson>) {
        let update = doc! { "q": { "_id": id.into() }, "u": update.into() };
        let update = doc! { "update": self.name.collection.as_str(), "updates": [update] };
        let answer = self.admin.run(DATABASE, update).await;
        assert!(!answer.contains_key("writeErrors"), "{answer}");
    }

    pub async fn all(&mut self) -> Vec<Document> {
        let find = doc! {
            "find": self.name.collection.as_str(), "sort": { "_id": 1 }, "batchSize": 1_000,
        };
        let answer = self.admin.run(DATABASE, find).await;
        let cursor = answer.get_document("cursor").unwrap();
        let found = cursor.get_array("firstBatch").unwrap().iter();
        found.map(|it| it.as_document().unwrap().clone()).collect()
    }

    /// The documents as the grid has them, by `_id`.
    pub async fn read(&self) -> Vec<DocumentBytes> {
        let mut run = self
            .handle
            .read(&self.name, DocumentQuery::default(), Vec::new());
        run.load_all();
        run.finished().await;
        let documents = (0..run.buffer().len()).map(|row| run.buffer().document(row).unwrap());
        let mut documents: Vec<_> = documents.collect();
        documents.sort_by_key(numbered);
        documents
    }

    /// `text` typed as `kind` at `path`; no kind removes the key.
    pub fn change(&self, path: &str, typed: Option<(&str, &str)>) -> DocumentChange {
        let texts = self.handle.texts();
        let value = typed.map(|(kind, text)| texts.read_value(text, kind).unwrap());
        DocumentChange {
            at: steps(path),
            to: value,
        }
    }

    pub fn typed(&self, path: &str, kind: &str, text: &str) -> DocumentChange {
        self.change(path, Some((kind, text)))
    }

    pub fn edits(&self, documents: Vec<(DocumentBytes, Vec<DocumentChange>)>) -> DocumentEdits {
        let edited = |(row, (document, changes))| EditedDocument {
            row,
            document,
            changes,
        };
        DocumentEdits {
            name: self.name.clone(),
            collection: self.collection.clone(),
            server: "shop-dev".into(),
            filter: None,
            documents: documents.into_iter().enumerate().map(edited).collect(),
            deleted: Vec::new(),
            inserted: Vec::new(),
        }
    }

    pub fn deletes(&self, documents: Vec<DocumentBytes>) -> DocumentEdits {
        let deleted = |(row, document)| DeletedDocument { row, document };
        DocumentEdits {
            deleted: documents.into_iter().enumerate().map(deleted).collect(),
            ..self.edits(Vec::new())
        }
    }

    /// A new document, made of `from` when there is one.
    pub fn new_document(
        &self,
        from: Option<&DocumentBytes>,
        changes: Vec<DocumentChange>,
    ) -> NewDocument {
        NewDocument {
            id: self.handle.texts().new_id(),
            from: from.cloned(),
            changes,
        }
    }

    pub fn inserts(&self, inserted: Vec<NewDocument>) -> DocumentEdits {
        DocumentEdits {
            inserted,
            ..self.edits(Vec::new())
        }
    }

    pub async fn save_edits(
        &self,
        edits: DocumentEdits,
    ) -> Result<DocumentsSaved, DocumentSaveError> {
        let plan = self.handle.prepare_save(edits)?;
        let save = self.handle.save(Arc::new(plan));
        let save = tokio::time::timeout(Duration::from_secs(60), save).await;
        save.expect("the save ended in time")
    }

    /// Documents with a number for an `_id` get this `n`, the others go, and `new` ones come.
    fn mixed(&self, read: Vec<DocumentBytes>, n: i32, new: usize) -> DocumentEdits {
        let change = self.change("n", Some(("int", &n.to_string())));
        let mut edits = self.inserts(vec![self.new_document(None, vec![change.clone()]); new]);
        for new in &mut edits.inserted {
            new.id = self.handle.texts().new_id();
        }
        for (row, document) in read.into_iter().enumerate() {
            match numbered(&document) {
                Some(_) => edits.documents.push(EditedDocument {
                    row,
                    document,
                    changes: vec![change.clone()],
                }),
                None => edits.deleted.push(DeletedDocument { row, document }),
            }
        }
        edits
    }

    pub async fn save(
        &self,
        documents: Vec<(DocumentBytes, Vec<DocumentChange>)>,
    ) -> Result<DocumentsSaved, DocumentSaveError> {
        self.save_edits(self.edits(documents)).await
    }

    /// Every document read gets the same changes.
    pub async fn save_all(
        &self,
        documents: Vec<DocumentBytes>,
        change: &DocumentChange,
    ) -> Result<DocumentsSaved, DocumentSaveError> {
        let edited = documents.into_iter().map(|it| (it, vec![change.clone()]));
        self.save(edited.collect()).await
    }

    pub async fn end(mut self) {
        self.admin.drop(&self.name.collection).await;
        self.handle.close().await.unwrap();
    }
}

fn numbered(document: &DocumentBytes) -> Option<i32> {
    let document = RawDocument::from_bytes(&document.0).unwrap();
    document.get("_id").unwrap().and_then(|id| id.as_i32())
}

/// Which commands of [`Shop::mixed`] the documents `now` there show to be done.
fn done(edits: &DocumentEdits, now: &[Document], n: i32) -> Vec<DocumentRow> {
    let id = |document: &DocumentBytes| {
        let document = Document::from_reader(&document.0[..]).unwrap();
        document.get("_id").unwrap().clone()
    };
    let there = |id: Bson| now.iter().find(|it| it.get("_id") == Some(&id));
    let is_new = |it: &&Document| it.get_object_id("_id").is_ok();
    let deleted = edits.deleted.iter();
    let deleted = deleted.filter(|it| there(id(&it.document)).is_none());
    let changed = edits.documents.iter().filter(|it| {
        let now = there(id(&it.document)).unwrap();
        now.get_i32("n").unwrap() == n
    });
    let new = now.iter().filter(is_new);
    let new = new.filter(|it| it.get_i32("n").unwrap() == n).count();
    deleted
        .map(|it| DocumentRow::Deleted(it.row))
        .chain(changed.map(|it| DocumentRow::Changed(it.row)))
        .chain((0..new).map(DocumentRow::New))
        .collect()
}

fn decimal(text: &str) -> Bson {
    Bson::Decimal128(text.parse().unwrap())
}

/// The bytes tell `5` from `5.0`, which comparing documents of this library does as well.
fn same(left: &Document, right: &Document) -> bool {
    left.to_vec().unwrap() == right.to_vec().unwrap()
}

/// Every way another program can change the value that is edited here, those too that a condition
/// with the old value does not see.
pub async fn a_change_by_someone_else_is_never_overwritten(server: Server) {
    let set = |key: &str, value: Bson| -> Bson { doc! { "$set": { key: value } }.into() };
    let sku = |sku: &str, n: i32| doc! { "sku": sku, "n": n };
    let long = "x".repeat(70_000);
    let cases: Vec<(&str, Document, &str, Bson, &str)> = vec![
        (
            "another text",
            doc! { "status": "paid" },
            "status",
            set("status", "lost".into()),
            "status is now 'lost'",
        ),
        (
            "an array with the old value in it",
            doc! { "status": "paid" },
            "status",
            set("status", vec!["paid", "x"].into()),
            "status is now ['paid', 'x']",
        ),
        (
            "an int as a double",
            doc! { "status": 5 },
            "status",
            set("status", 5.0.into()),
            "status is now Double(5)",
        ),
        (
            "an int as a decimal",
            doc! { "status": 5 },
            "status",
            set("status", decimal("5.00")),
            "status is now NumberDecimal('5.00')",
        ),
        (
            "an int as a long",
            doc! { "status": 5 },
            "status",
            set("status", 5_i64.into()),
            "status is now NumberLong('5')",
        ),
        (
            "another zero",
            doc! { "status": 0.0 },
            "status",
            set("status", (-0.0).into()),
            "status is now -0",
        ),
        (
            "null removed",
            doc! { "status": null },
            "status",
            doc! { "$unset": { "status": "" } }.into(),
            "status is no longer there",
        ),
        (
            "a missing key set to null",
            doc! {},
            "status",
            set("status", Bson::Null),
            "status is now null",
        ),
        (
            "an item put before",
            doc! { "items": [sku("x", 1), sku("y", 2)] },
            "items.0.sku",
            doc! { "$push": { "items": { "$each": [sku("x", 9)], "$position": 0 } } }.into(),
            "items is now [{sku: 'x', n: 9}, {sku: 'x', n: 1}, {sku: 'y', n: 2}]",
        ),
        (
            "a key more in the object",
            doc! { "at": { "city": "Hue", "country": "VN" } },
            "at",
            set("at.zip", "49".into()),
            "at is now {city: 'Hue', country: 'VN', zip: '49'}",
        ),
        (
            "the keys of the object in another order",
            doc! { "at": { "city": "Hue", "country": "VN" } },
            "at",
            set("at", doc! { "country": "VN", "city": "Hue" }.into()),
            "at is now {country: 'VN', city: 'Hue'}",
        ),
        (
            "the object above it gone",
            doc! { "at": { "city": "Hue" } },
            "at.city",
            set("at", "Hue".into()),
            "at.city is no longer there",
        ),
        (
            "a letter of a long text",
            doc! { "status": format!("{long}a") },
            "status",
            set("status", format!("{long}b").into()),
            "status is now 'xxx",
        ),
    ];
    let mut shop = Shop::new(server, "qd_save_theirs", doc! {}).await;
    for (what, before, path, theirs, said) in cases {
        let mut document = doc! { "_id": 1 };
        document.extend(before);
        shop.put(vec![document, doc! { "_id": 2, "status": "paid" }])
            .await;
        let read = shop.read().await;
        shop.theirs(1, theirs).await;
        let now = shop.all().await;
        let mine = shop.change(path, Some(("string", "mine")));
        let other = shop.change("status", Some(("string", "mine")));
        // The document they did not touch comes first, and is not saved either.
        let edited = vec![
            (read[1].clone(), vec![other]),
            (read[0].clone(), vec![mine]),
        ];
        let error = shop.save(edited).await.expect_err(what).to_string();
        let start = format!("Nothing was saved. Row 2 changed since it was read: {said}");
        assert!(error.starts_with(&start), "{what}: {error}");
        assert!(error.ends_with(". Your edits are kept."), "{what}: {error}");
        assert!(error.len() < 400, "{what}: {} characters", error.len());
        let after = shop.all().await;
        assert!(after.iter().zip(&now).all(|(a, b)| same(a, b)), "{what}");

        // With the value of theirs read, it is saved.
        let again = shop.handle.read_again(&shop.name, &read[0]).await;
        let again = again.unwrap().expect("it is there");
        if what != "the object above it gone" {
            let mine = shop.change(path, Some(("string", "mine")));
            shop.save(vec![(again, vec![mine])]).await.expect(what);
        }
    }
    shop.end().await;

    // Where the collection does not tell letters from capitals, querydo does.
    let collation = doc! { "collation": { "locale": "en", "strength": 2 } };
    let mut shop = Shop::new(server, "qd_save_collation", collation).await;
    shop.put(vec![doc! { "_id": 1, "status": "paid" }]).await;
    let read = shop.read().await;
    shop.theirs(1, set("status", "PAID".into())).await;
    let mine = shop.change("status", Some(("string", "mine")));
    let error = shop.save_all(read.clone(), &mine).await.unwrap_err();
    let said = "Row 1 changed since it was read: status is now 'PAID'.";
    assert!(error.to_string().contains(said), "{error}");

    // Gone, with another of the same id in its place, and gone for good.
    let name = shop.name.collection.clone();
    let delete = doc! { "delete": &name, "deletes": [{ "q": {}, "limit": 0 }] };
    shop.admin.run(DATABASE, delete).await;
    let error = shop.save_all(read.clone(), &mine).await.unwrap_err();
    let gone = "Nothing was saved. Row 1 was deleted by someone else. Your edits are kept.";
    assert_eq!(error.to_string(), gone);
    assert_eq!(shop.handle.read_again(&shop.name, &read[0]).await, Ok(None));
    shop.admin.drop(&name).await;
    let new = shop.new_document(None, vec![mine.clone()]);
    for edits in [
        shop.edits(vec![(read[0].clone(), vec![mine])]),
        shop.deletes(read),
        shop.inserts(vec![new]),
    ] {
        let error = shop.save_edits(edits).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "Nothing was saved. The collection qd_test.qd_save_collation no longer exists. Your \
             edits are kept."
        );
        let names = shop.handle.collections(DATABASE).await.unwrap();
        assert!(
            !names.iter().any(|it| it.name == name),
            "no save makes a collection"
        );
    }
    shop.end().await;
}

/// What others did to the same document elsewhere stays.
pub async fn keys_nobody_edited_here_stay_as_others_left_them(server: Server) {
    let mut shop = Shop::new(server, "qd_save_beside", doc! {}).await;
    let address = doc! { "city": "Hue", "street": "1 Le Loi" };
    shop.put(vec![doc! { "_id": 1, "address": address, "n": 1 }])
        .await;
    let read = shop.read().await;
    let theirs = doc! { "$set": { "address.street": "2 Le Loi", "n": 2, "new": true } };
    shop.theirs(1, theirs).await;
    let city = shop.change("address.city", Some(("string", "Hanoi")));
    let saved = shop.save_all(read, &city).await.unwrap();
    let after = doc! {
        "_id": 1, "address": { "city": "Hanoi", "street": "2 Le Loi" }, "n": 2, "new": true,
    };
    assert!(same(&shop.all().await[0], &after));
    // The grid gets the document as it is now, with their changes too.
    let shown = saved.documents[0].document.clone().unwrap();
    assert_eq!(shown.0, after.to_vec().unwrap());
    shop.end().await;
}

/// Every kind of value arrives as it was typed, and is found again as it was read.
pub async fn values_are_saved_with_the_kind_they_were_typed_in(server: Server) {
    let mut shop = Shop::new(server, "qd_save_kinds", doc! {}).await;
    let typed = [
        ("string", "refunded", Bson::from("refunded")),
        ("string", "5", Bson::from("5")),
        (
            "string",
            "it's $5.00\nor \"so\"",
            Bson::from("it's $5.00\nor \"so\""),
        ),
        ("int", "399", Bson::from(399)),
        ("long", "399", Bson::from(399_i64)),
        ("long", "9223372036854775807", Bson::from(i64::MAX)),
        ("double", "399", Bson::from(399.0)),
        ("double", "NaN", Bson::from(f64::NAN)),
        ("double", "-0", Bson::from(-0.0)),
        ("decimal", "420.00", decimal("420.00")),
        ("decimal", "NaN", decimal("NaN")),
        ("bool", "false", Bson::from(false)),
        (
            "date",
            "2026-12-25T09:30:00.123Z",
            bson::DateTime::parse_rfc3339_str("2026-12-25T09:30:00.123Z")
                .unwrap()
                .into(),
        ),
        (
            "objectId",
            "650000000000000000007919",
            bson::oid::ObjectId::parse_str("650000000000000000007919")
                .unwrap()
                .into(),
        ),
        (
            "regex",
            "/^a/i",
            Bson::RegularExpression(bson::Regex {
                pattern: bson::raw::CString::try_from("^a").unwrap(),
                options: bson::raw::CString::try_from("i").unwrap(),
            }),
        ),
        (
            "object",
            "{city: 'Hanoi', tags: [1, NumberLong(2)], '$weird': null}",
            doc! { "city": "Hanoi", "tags": [1, 2_i64], "$weird": null }.into(),
        ),
        ("array", "[]", Vec::<Bson>::new().into()),
        ("null", "null", Bson::Null),
        ("minKey", "MinKey", Bson::MinKey),
        (
            "timestamp",
            "Timestamp(1, 2)",
            Bson::Timestamp(bson::Timestamp {
                time: 1,
                increment: 2,
            }),
        ),
        (
            "binData",
            "BinData(0, 'AAEC')",
            Bson::Binary(bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes: vec![0, 1, 2],
            }),
        ),
    ];
    // Each value takes the place of the one before, so that each is an old value once.
    shop.put(vec![doc! { "_id": 1, "deep": { "list": [0, { "v": 0 }] } }])
        .await;
    for path in ["v", "deep.v", "deep.list.1.v"] {
        for (kind, text, value) in &typed {
            let what = format!("{path}: {kind} {text}");
            let read = shop.read().await;
            let change = shop.change(path, Some((kind, text)));
            let saved = shop.save_all(read, &change).await;
            let saved = saved.unwrap_or_else(|error| panic!("{what}: {error}"));
            let shown = saved.documents[0].document.clone().unwrap();
            let texts = shop.handle.texts();
            let all = shop.all().await;
            assert_eq!(shown.0, all[0].to_vec().unwrap(), "{what}");
            let mut at = &Bson::Document(all[0].clone());
            for step in steps(path) {
                at = match (step, at) {
                    (DocumentStep::Key(key), Bson::Document(it)) => it.get(key).unwrap(),
                    (DocumentStep::Item(place), Bson::Array(it)) => &it[place],
                    _ => panic!("{what}: {all:?}"),
                };
            }
            assert!(
                same(&doc! { "v": at }, &doc! { "v": value }),
                "{what}: {at:?}"
            );
            assert_eq!(texts.read_value(text, kind).unwrap(), change.to.unwrap());
        }
    }
    // A key goes, and one that was there with null is not one that is missing.
    for (path, left) in [
        ("deep.list.1.v", doc! { "list": [0, {}] }),
        ("deep.list", doc! {}),
    ] {
        let mut left = left;
        let last = shop.all().await[0].get_document("deep").unwrap().clone();
        if let Some(v) = last.get("v") {
            left.insert("v", v.clone());
        }
        let read = shop.read().await;
        shop.save_all(read, &shop.change(path, None)).await.unwrap();
        let now = shop.all().await[0].get_document("deep").unwrap().clone();
        assert!(same(&now, &left), "{path}: {now}");
    }
    shop.end().await;
}

/// Three orders of which the server refuses the second.
pub async fn a_refusal_says_why_and_what_was_saved(server: Server, transactions: bool) {
    let rules = doc! { "validator": { "total": { "$gte": 0 } } };
    let mut shop = Shop::new(server, "qd_save_refused", rules).await;
    let unique = doc! { "name": "code_1", "key": { "code": 1 }, "unique": true };
    let name = shop.name.collection.clone();
    shop.admin.index(&name, unique).await;
    let documents = || {
        let document = |n: i32| doc! { "_id": n, "total": n, "code": format!("C{n}") };
        (1..=3).map(document).collect::<Vec<_>>()
    };
    for (path, wrong, why) in [
        (
            "total",
            ("int", "-5"),
            "Row 2: the rules of this collection refuse total: -5, it must be 0 or more.",
        ),
        (
            "code",
            ("string", "C3"),
            "Row 2: another document already has code: 'C3' (unique index code_1).",
        ),
    ] {
        shop.put(documents()).await;
        let read = shop.read().await;
        let good = shop.change("note", Some(("string", "mine")));
        let edited = vec![
            (read[0].clone(), vec![good.clone()]),
            (
                read[1].clone(),
                vec![shop.change(path, Some(wrong)), good.clone()],
            ),
            (read[2].clone(), vec![good]),
        ];
        let error = shop.save(edited).await.unwrap_err();
        let mut left = documents();
        let said = if transactions {
            format!("Nothing was saved. {why} Your edits are kept.")
        } else {
            left[0].insert("note", "mine");
            let first = DocumentBytes(left[0].to_vec().unwrap());
            assert_eq!(error.saved()[0].document, Some(first));
            format!(
                "Saved 1 of 3 documents, then stopped. {why} Rows 2 and 3 are not saved and keep \
                 your edits."
            )
        };
        assert_eq!(error.to_string(), said);
        assert_eq!(shop.all().await, left);
    }

    // One to delete, one to change, and a new one that the server refuses.
    for (path, wrong, why) in [
        (
            "total",
            ("int", "-5"),
            "New row 1: the rules of this collection refuse total: -5, it must be 0 or more.",
        ),
        (
            "code",
            ("string", "C3"),
            "New row 1: another document already has code: 'C3' (unique index code_1).",
        ),
        (
            "_id",
            ("int", "3"),
            "New row 1: another document already has _id: 3 (unique index _id_).",
        ),
        (
            "_id",
            ("array", "[1]"),
            "New row 1: The '_id' value cannot be of type array.",
        ),
    ] {
        shop.put(documents()).await;
        let read = shop.read().await;
        let good = shop.change("note", Some(("string", "mine")));
        let mut changes = vec![shop.change("total", Some(("int", "9")))];
        changes.retain(|_| path != "total");
        changes.push(shop.change(path, Some(wrong)));
        let edits = DocumentEdits {
            deleted: shop.deletes(vec![read[0].clone()]).deleted,
            inserted: vec![shop.new_document(None, changes)],
            documents: vec![EditedDocument {
                row: 1,
                document: read[1].clone(),
                changes: vec![good],
            }],
            ..shop.edits(Vec::new())
        };
        let error = shop.save_edits(edits).await.unwrap_err();
        let mut left = documents();
        let said = if transactions {
            format!("Nothing was saved. {why} Your edits are kept.")
        } else {
            left[1].insert("note", "mine");
            left.remove(0);
            format!(
                "Saved 2 of 3 changes, then stopped. {why} New row 1 is not saved and keeps your \
                 edits."
            )
        };
        assert_eq!(error.to_string(), said);
        assert_eq!(shop.all().await, left);
    }
    shop.end().await;

    // A capped collection takes no write in a transaction.
    let capped = doc! { "capped": true, "size": 100_000 };
    let mut shop = Shop::new(server, "qd_save_capped", capped).await;
    let insert = doc! { "insert": "qd_save_capped", "documents": documents() };
    shop.admin.run(DATABASE, insert).await;
    let read = shop.read().await;
    let change = shop.change("total", Some(("int", "7")));
    let edited = read.iter().map(|it| (it.clone(), vec![change.clone()]));
    let plan = shop.handle.prepare_save(shop.edits(edited.collect()));
    assert!(!plan.unwrap().together());
    let saved = shop.save_all(read, &change).await.unwrap();
    assert_eq!(saved.documents.len(), 3);
    let totals = shop.all().await;
    assert!(totals.iter().all(|it| it.get_i32("total").ok() == Some(7)));
    let edits = DocumentEdits {
        inserted: vec![shop.new_document(None, vec![shop.change("_id", Some(("int", "4")))])],
        ..shop.deletes(shop.read().await[..2].to_vec())
    };
    shop.save_edits(edits).await.unwrap();
    let ids = shop.all().await;
    let ids: Vec<_> = ids.iter().map(|it| it.get_i32("_id").unwrap()).collect();
    assert_eq!(ids, [3, 4]);
    shop.end().await;
}

/// What the server has is what was typed, or what the document it is a duplicate of has.
pub async fn new_documents_arrive_as_they_were_made(server: Server) {
    let mut shop = Shop::new(server, "qd_save_new", doc! {}).await;
    let from = doc! {
        "_id": 1, "zeta": 1, "alpha": decimal("420.00"), "coupon": null, "n": 5.0, "big": 5_i64,
        "address": { "city": "Hue", "geo": { "lat": f64::NAN } }, "a.b": "a dot", "$weird": 1,
        "items": [{ "sku": "S1", "quantity": 2 }, null, []], "": "no name",
        "customer": { "$ref": "customers", "$id": 9 }, "long": "x".repeat(200_000),
    };
    shop.put(vec![from.clone()]).await;
    let read = shop.read().await;
    let new = vec![
        shop.new_document(Some(&read[0]), Vec::new()),
        shop.new_document(
            Some(&read[0]),
            vec![
                shop.typed("_id", "string", "copy"),
                shop.typed("address.city", "string", "Hanoi"),
                shop.typed("items.0.quantity", "int", "6"),
                shop.typed("note", "null", "null"),
                shop.change("coupon", None),
            ],
        ),
        shop.new_document(
            None,
            vec![
                shop.typed("status", "string", "open"),
                shop.typed("address.city", "string", "Osaka"),
                shop.typed("total", "decimal", "242.50"),
                shop.typed("address.country", "string", "JP"),
            ],
        ),
        shop.new_document(None, Vec::new()),
    ];
    let ids: Vec<Bson> = new
        .iter()
        .map(|it| {
            let id = Document::from_reader(&it.id.0.0[..]).unwrap();
            id.into_iter().next().unwrap().1
        })
        .collect();
    let saved = shop.save_edits(shop.inserts(new)).await.unwrap();
    let mut same_keys = doc! { "_id": &ids[0] };
    same_keys.extend(from.clone().into_iter().filter(|(key, _)| key != "_id"));
    let mut changed = doc! { "_id": "copy" };
    let rest = from.clone().into_iter();
    changed.extend(rest.filter(|(key, _)| !["_id", "coupon"].contains(&key.as_str())));
    changed.insert(
        "address",
        doc! { "city": "Hanoi", "geo": { "lat": f64::NAN } },
    );
    changed.insert(
        "items",
        vec![
            Bson::from(doc! { "sku": "S1", "quantity": 6 }),
            Bson::Null,
            Bson::Array(Vec::new()),
        ],
    );
    changed.insert("note", Bson::Null);
    let wanted = [
        same_keys,
        changed,
        doc! {
            "_id": &ids[2], "status": "open", "address": { "city": "Osaka", "country": "JP" },
            "total": decimal("242.50"),
        },
        doc! { "_id": &ids[3] },
    ];
    let all = shop.all().await;
    assert_eq!(all.len(), 5);
    for (at, wanted) in wanted.iter().enumerate() {
        let found = all.iter().find(|it| it.get("_id") == wanted.get("_id"));
        assert!(same(found.unwrap(), wanted), "{at}: {found:?}");
        let saved = &saved.documents[at];
        assert_eq!(saved.row, DocumentRow::New(at));
        let shown = saved.document.clone().unwrap();
        assert_eq!(shown.0, wanted.to_vec().unwrap(), "{at}");
    }

    // Beside a filter, which may ask for an id itself.
    let filter = r#"{status: 'paid', _id: {$ne: 1}}"#;
    let new = ["open", "paid"].map(|status| {
        let status = shop.typed("status", "string", status);
        shop.new_document(None, vec![status])
    });
    let edits = DocumentEdits {
        filter: shop.handle.texts().read_filter(filter).unwrap(),
        ..shop.inserts(new.into())
    };
    let saved = shop.save_edits(edits).await.unwrap().documents;
    let outside: Vec<bool> = saved.iter().map(|it| it.outside_filter).collect();
    assert_eq!(outside, [true, false]);

    // Larger than a document may be.
    let huge = "y".repeat(9 << 20);
    let changes = vec![
        shop.typed("one", "string", &huge),
        shop.typed("two", "string", &huge),
    ];
    let edits = shop.inserts(vec![shop.new_document(None, changes)]);
    let error = shop.save_edits(edits).await.unwrap_err().to_string();
    assert!(error.starts_with("Nothing was saved"), "{:.300}", error);
    assert!(error.len() < 400, "{:.300}", error);
    println!("{server:?}: {error}");
    assert_eq!(shop.all().await.len(), 7);
    shop.end().await;
}

/// Any change by another program keeps a document from being deleted.
pub async fn a_document_to_delete_is_compared_as_a_whole(server: Server) {
    let mut shop = Shop::new(server, "qd_save_delete", doc! {}).await;
    let order = |id: i32| doc! { "_id": id, "status": "paid", "n": 5, "at": { "a": 1, "b": 2 } };
    let set = |key: &str, value: Bson| -> Bson { doc! { "$set": { key: value } }.into() };
    let cases: Vec<(Bson, &str)> = vec![
        (
            set("status", "sent".into()),
            "changed since it was read: status is now 'sent'.",
        ),
        (
            set("n", 5.0.into()),
            "changed since it was read: n is now Double(5).",
        ),
        (
            set("new", 1.into()),
            "changed since it was read: new is now 1.",
        ),
        (
            doc! { "$unset": { "n": "" } }.into(),
            "changed since it was read: n is no longer there.",
        ),
        (
            set("at", doc! { "b": 2, "a": 1 }.into()),
            "changed since it was read: at is now {b: 2, a: 1}.",
        ),
        (
            doc! { "n": 5, "status": "paid", "at": { "a": 1, "b": 2 } }.into(),
            "changed since it was read.",
        ),
    ];
    for (theirs, said) in cases {
        shop.put((1..=3).map(order).collect()).await;
        let read = shop.read().await;
        shop.theirs(2, theirs).await;
        let now = shop.all().await;
        let error = shop.save_edits(shop.deletes(read)).await.unwrap_err();
        let said = format!("Nothing was saved. Row 2 {said} Your edits are kept.");
        assert_eq!(error.to_string(), said);
        let after = shop.all().await;
        assert!(after.iter().zip(&now).all(|(a, b)| same(a, b)), "{said}");
        assert_eq!(after.len(), 3);
        // As it is now it can go.
        let read = shop.read().await;
        shop.save_edits(shop.deletes(read)).await.unwrap();
        assert!(shop.all().await.is_empty());
    }

    // Gone already, and one with an `_id` of every kind.
    let ids: Vec<Bson> = vec![
        1.into(),
        2_i64.into(),
        2.5.into(),
        "a".into(),
        ObjectId::new().into(),
        doc! { "day": 1, "shop": "x" }.into(),
        Bson::Null,
        decimal("7.10"),
    ];
    let documents = ids.iter().map(|id| doc! { "_id": id, "n": 1 });
    shop.put(documents.collect()).await;
    let read = shop.read().await;
    let name = shop.name.collection.clone();
    let delete = doc! { "delete": &name, "deletes": [{ "q": { "_id": 1 }, "limit": 0 }] };
    shop.admin.run(DATABASE, delete).await;
    let saved = shop.save_edits(shop.deletes(read)).await.unwrap();
    assert_eq!(saved.documents.len(), ids.len());
    assert!(shop.all().await.is_empty());

    // Another one in its place, whose id is the same to the server.
    shop.put(vec![order(1), order(2)]).await;
    let read = shop.read().await;
    let other = doc! { "_id": 2.0, "status": "never seen" };
    shop.put(vec![order(1), other.clone()]).await;
    let error = shop.save_edits(shop.deletes(read)).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Nothing was saved. Row 2 was deleted by someone else. Your edits are kept."
    );
    assert!(same(&shop.all().await[1], &other));

    // The id is free for a new document in the same save.
    shop.put(vec![order(1)]).await;
    let id = shop.change("_id", Some(("int", "1")));
    let edits = DocumentEdits {
        inserted: vec![shop.new_document(None, vec![id])],
        ..shop.deletes(shop.read().await)
    };
    shop.save_edits(edits).await.unwrap();
    assert_eq!(shop.all().await, [doc! { "_id": 1 }]);
    shop.end().await;
}

/// As many as one save may delete.
pub async fn ten_thousand_documents_are_deleted_at_once(server: Server) {
    const COUNT: i32 = 10_000;
    let mut shop = Shop::new(server, "qd_save_many", doc! {}).await;
    let text = "x".repeat(300);
    let order = |id: i32| doc! { "_id": id, "text": &text };
    shop.put((0..=COUNT).map(order).collect()).await;
    let mut read = shop.read().await;
    let kept = read.pop().unwrap();
    let saved = shop.save_edits(shop.deletes(read)).await.unwrap();
    println!(
        "{server:?}: 10,000 documents deleted in {:?}",
        saved.elapsed
    );
    assert_eq!(saved.documents.len(), COUNT as usize);
    let left = shop.all().await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].to_vec().unwrap(), kept.0);
    shop.end().await;
}

/// Cancelled after any time, a save says what the server has.
pub async fn a_cancelled_save_tells_the_truth(server: Server) {
    const NEW: usize = 4;
    let mut shop = Shop::new(server, "qd_save_cancel", doc! {}).await;
    let mut documents: Vec<_> = (0..6).map(|n| doc! { "_id": n, "n": -1 }).collect();
    documents.extend((0..NEW).map(|_| doc! { "_id": ObjectId::new(), "n": -1 }));
    shop.put(documents).await;
    let first = shop.mixed(shop.read().await, -2, NEW);
    let mut wait = shop.save_edits(first).await.unwrap().elapsed;
    let (mut whole, mut parts, mut none) = (0, 0, 0);
    for round in 0..60_i32 {
        let edits = shop.mixed(shop.read().await, round, NEW);
        let plan = shop.handle.prepare_save(edits.clone()).unwrap();
        let commands = plan.commands().len();
        let save = shop.handle.save(Arc::new(plan));
        let cancel = async {
            tokio::time::sleep(wait).await;
            shop.handle.cancel_save().await.unwrap();
        };
        let (saved, ()) = tokio::join!(save, cancel);
        let rows: Vec<DocumentRow> = match &saved {
            Ok(saved) => saved.documents.iter().map(|it| it.row).collect(),
            Err(DocumentSaveError::Unknown { .. }) => panic!("{saved:?}"),
            Err(error) => error.saved().iter().map(|it| it.row).collect(),
        };
        let there = done(&edits, &shop.all().await, round);
        assert_eq!(rows, there, "after {wait:?}: {saved:?}");
        // Around the end of a save, however long one takes at the moment.
        match there.len() {
            0 => {
                none += 1;
                wait = wait.mul_f64(1.1);
            }
            n if n == commands => {
                whole += 1;
                wait = wait.mul_f64(0.9);
            }
            _ => parts += 1,
        }
    }
    println!("{server:?}: {whole} saved whole, {parts} in part, {none} not at all");
    assert!(none > 0, "no cancel came in time");
    assert!(whole > 0, "no save was over in time");
    shop.end().await;
}

/// Two programs save the same orders at the same time: each save holds what it says.
pub async fn two_saves_at_once_do_not_mix(server: Server) {
    let mut shop = Shop::new(server, "qd_save_two", doc! {}).await;
    let other = open(&server.config("qd")).await;
    for round in 0..15_i32 {
        shop.put((0..5).map(|n| doc! { "_id": n, "by": "nobody" }).collect())
            .await;
        let read = shop.read().await;
        let plan = |handle: &DocumentsHandle, by: &str| {
            let change = shop.change("by", Some(("string", by)));
            let mut edited: Vec<_> = read
                .iter()
                .map(|it| (it.clone(), vec![change.clone()]))
                .collect();
            if round % 2 == 1 && by == "you" {
                edited.reverse();
            }
            Arc::new(handle.prepare_save(shop.edits(edited)).unwrap())
        };
        let (me, you) = (plan(&shop.handle, "me"), plan(&other, "you"));
        let (me, you) = tokio::join!(shop.handle.save(me), other.save(you));
        let count = |saved: &Result<DocumentsSaved, DocumentSaveError>| match saved {
            Ok(saved) => saved.documents.len(),
            Err(DocumentSaveError::Query(Error::Database(error))) => panic!("{error}"),
            Err(error) => error.saved().len(),
        };
        let all = shop.all().await;
        let by = |who: &str| {
            let theirs = all.iter().filter(|it| it.get_str("by").ok() == Some(who));
            theirs.count()
        };
        assert_eq!(
            (count(&me), count(&you)),
            (by("me"), by("you")),
            "{me:?} {you:?}"
        );
    }
    other.close().await.unwrap();
    shop.end().await;
}

/// The network goes away in the middle of a save, and comes back.
pub async fn a_server_out_of_reach_leaves_the_save_open_until_it_answers(
    server: Server,
    transactions: bool,
) {
    let mut config = server.config("qd");
    let upstream = (config.host.clone().unwrap(), config.port.unwrap());
    let proxy = Proxy::start(upstream).await;
    config.port = Some(proxy.port());
    config.options.insert("connect_timeout".into(), "1".into());
    let mut shop = Shop::on(&config, server, "qd_save_frozen", doc! {}).await;
    shop.put((0..3).map(|n| doc! { "_id": n, "n": 0 }).collect())
        .await;
    let first = shop.mixed(shop.read().await, -1, 1);
    let mut wait = shop.save_edits(first).await.unwrap().elapsed;
    let (mut unknown, mut round) = (0, 0);
    // The commit is where the saves that were over meet those that saved nothing.
    while unknown < 2 {
        round += 1;
        assert!(round < 60, "the commit was never what got no answer");
        let edits = shop.mixed(shop.read().await, round, 1);
        let plan = shop.handle.prepare_save(edits.clone()).unwrap();
        let save = shop.handle.save(Arc::new(plan));
        let cut = async {
            tokio::time::sleep(wait).await;
            proxy.freeze();
            proxy.cut();
        };
        let (saved, ()) = tokio::join!(save, cut);
        proxy.thaw();
        // What a save before this one left open there is not another program's.
        let said = saved.as_ref().map_err(ToString::to_string);
        assert!(!said.is_err_and(|it| it.contains("Another program")));
        let saved = match saved {
            Err(error @ DocumentSaveError::Unknown { .. }) => {
                unknown += 1;
                let said = error.to_string();
                let start = "The connection was lost while saving, and shop-dev does not answer.";
                assert!(said.starts_with(start), "{said}");
                let all = "It is not known whether the 5 changes were saved.";
                assert_eq!(said.contains(all), transactions, "{said}");
                shop.handle.check_save().await
            }
            Ok(saved) => {
                wait = wait.mul_f64(0.97);
                Ok(saved)
            }
            Err(error) => {
                wait = wait.mul_f64(1.02);
                Err(error)
            }
        };
        let rows: Vec<DocumentRow> = match &saved {
            Ok(saved) => saved.documents.iter().map(|it| it.row).collect(),
            Err(DocumentSaveError::Unknown { .. }) => panic!("it answers again: {saved:?}"),
            Err(error) => error.saved().iter().map(|it| it.row).collect(),
        };
        let there = done(&edits, &shop.all().await, round);
        assert_eq!(rows, there, "{saved:?}");
    }
    println!("{round} saves for {unknown} without an answer to the commit");
    shop.end().await;
}

/// The stages that write 20,000 documents to `into`, whose index on `at` takes the server some
/// seconds, and hardly any memory.
pub fn places(into: &str) -> Vec<Document> {
    let around = |of_angle: &str, middle: i32| {
        let angle = doc! { "$multiply": ["$$i", std::f64::consts::TAU / 48.0] };
        let place = doc! { "$subtract": [{ "$mod": ["$n", 2 * middle] }, middle] };
        doc! { "$add": [place, { "$multiply": [3, { of_angle: angle }] }] }
    };
    let point = vec![around("$cos", 170), around("$sin", 70)];
    let ring = doc! { "$map": { "input": { "$range": [0, 48] }, "as": "i", "in": point } };
    let closed = doc! { "$concatArrays": ["$r", [{ "$first": "$r" }]] };
    vec![
        doc! { "$documents": [{ "n": { "$range": [0, 20_000] } }] },
        doc! { "$unwind": "$n" },
        doc! { "$set": { "r": ring } },
        doc! { "$project": {
            "_id": "$n", "n": 1, "at": { "type": "Polygon", "coordinates": [closed] },
        } },
        doc! { "$merge": into },
    ]
}
