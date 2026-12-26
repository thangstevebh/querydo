//! Typed text against a real server: what it finds, and not only what it looks like.

use bson::oid::ObjectId;
use bson::{Binary, Bson, DateTime, Document, JavaScriptCodeWithScope, Regex, Timestamp, doc};
use qd_core::DocumentTextOp::{Contains, EndsWith, StartsWith};
use qd_core::{
    CollectionName, DocumentColumn, DocumentComparison, DocumentQuery, DocumentRead,
    DocumentTextOp, Range,
};
use qd_driver::{DocumentDriver, DocumentSession};
use qd_driver_mongodb::MongoDbDriver;

use super::read_all;
use super::server::{DATABASE, Server};

fn decimal(text: &str) -> Bson {
    Bson::Decimal128(text.parse().unwrap())
}

fn binary(subtype: u8, bytes: &[u8]) -> Bson {
    Bson::Binary(Binary {
        subtype: subtype.into(),
        bytes: bytes.to_vec(),
    })
}

fn regex(pattern: &str, options: &str) -> Bson {
    Bson::RegularExpression(Regex {
        pattern: pattern.try_into().unwrap(),
        options: options.try_into().unwrap(),
    })
}

fn column(path: &[&str], type_name: &str) -> DocumentColumn {
    DocumentColumn {
        path: Some(path.iter().map(|key| (*key).to_owned()).collect()),
        type_name: type_name.to_owned(),
        indexed: false,
    }
}

/// The `_id` of what the typed filter finds, in order.
async fn found(session: &mut dyn DocumentSession, name: &CollectionName, text: &str) -> Vec<i32> {
    let filter = MongoDbDriver::default()
        .read_filter(text)
        .unwrap_or_else(|problem| panic!("{text}: {problem}"));
    let query = DocumentQuery {
        read: DocumentRead::Find {
            filter,
            order: Vec::new(),
        },
        limit: None,
    };
    let read = read_all(session, name, &query).await;
    let read = read.unwrap_or_else(|error| panic!("{text}: {error}"));
    let mut ids: Vec<_> = read.iter().map(|it| it.get_i32("_id").unwrap()).collect();
    ids.sort_unstable();
    ids
}

/// Copy the cell, paste it in the filter: each value of each kind finds its document.
pub async fn copied_values_find_their_document(server: Server, collection: &str) {
    let id = ObjectId::parse_str("650000000000000000007919").unwrap();
    let mut deep = doc! { "x": 1 };
    for _ in 0..60 {
        deep = doc! { "x": deep };
    }
    let values: Vec<Bson> = vec![
        "paid".into(),
        "".into(),
        "it's \\ \"x\"\n\t\0\u{7}é日本😀\u{2028}".into(),
        "/x/i".into(),
        5.into(),
        i32::MIN.into(),
        3_000_000_000_i64.into(),
        9_007_199_254_740_993_i64.into(),
        i64::MIN.into(),
        0.1.into(),
        21.5e10.into(),
        (-0.5).into(),
        1e300.into(),
        5e-324.into(),
        f64::NAN.into(),
        f64::INFINITY.into(),
        f64::NEG_INFINITY.into(),
        decimal("84.190"),
        decimal("0.1"),
        decimal("9.999999999999999999999999999999999E+6144"),
        decimal("-1E-6176"),
        true.into(),
        false.into(),
        id.into(),
        DateTime::from_millis(1_798_074_123_004).into(),
        DateTime::from_millis(-1).into(),
        DateTime::from_millis(253_402_300_800_000).into(),
        DateTime::from_millis(i64::MIN).into(),
        binary(4, &[7; 16]),
        binary(3, &[7; 16]),
        binary(4, &[7; 3]),
        binary(2, &[0, 1, 2]),
        binary(0, &[]),
        binary(200, &[1]),
        regex("^an/x[/]", "im"),
        regex("(?i)a b", "x"),
        regex("a/b", ""),
        Bson::Timestamp(Timestamp {
            time: 1,
            increment: 2,
        }),
        Bson::JavaScriptCode("f('a')".into()),
        Bson::JavaScriptCodeWithScope(JavaScriptCodeWithScope {
            code: "x".into(),
            scope: doc! { "x": 1 },
        }),
        Bson::Symbol("s".into()),
        Bson::MinKey,
        Bson::MaxKey,
        doc! { "b": 1, "a": 2, "c.d": { "": Bson::Null } }.into(),
        doc! { "a": 2, "b": 1 }.into(),
        doc! { "$ref": "customers", "$id": id }.into(),
        deep.into(),
        Bson::Array(vec![1.into(), "x".into(), Bson::Null]),
        Bson::Array(vec![Bson::Array(vec![doc! { "a": decimal("1") }.into()])]),
        Bson::Array(vec![]),
        doc! {}.into(),
    ];
    let documents: Vec<Document> = values
        .iter()
        .zip(0..)
        .map(|(value, n)| doc! { "_id": n, "v": value.clone(), "in": { "v": value.clone() } })
        .collect();
    let mut admin = server.admin("qd").await;
    let last = values.len() as i32;
    let null = doc! { "_id": last, "v": Bson::Null, "in": { "v": Bson::Null } };
    admin
        .fill(
            collection,
            documents.iter().cloned().chain([null]).collect(),
        )
        .await;

    let driver = MongoDbDriver::default();
    let name = CollectionName::new(DATABASE, collection);
    let mut session = server.connect().await;
    let columns = [column(&["v"], "mixed"), column(&["in", "v"], "mixed")];
    let every_key = [DocumentColumn {
        path: None,
        ..column(&[], "object")
    }];
    for (document, n) in documents.iter().zip(0..) {
        let cells = driver.typed_row(&document.to_vec().unwrap(), &columns);
        for (key, cell) in ["v", "'in.v'"].into_iter().zip(cells) {
            let text = format!("{{{key}: {}}}", cell.unwrap());
            let ids = found(&mut *session, &name, &text).await;
            assert!(ids.contains(&n), "{text}: {ids:?}");
            // Numbers of several kinds may be equal, and nothing else here is.
            assert_eq!(ids.len(), 1, "{text}: {ids:?}");
        }
        // A whole document is an object with every key.
        let whole = driver.typed_row(&document.to_vec().unwrap(), &every_key);
        let text = whole.into_iter().flatten().next().unwrap();
        let ids = found(&mut *session, &name, &text).await;
        assert_eq!(ids, [n], "{text}");
    }
    let cells = driver.typed_row(&doc! { "v": Bson::Null }.to_vec().unwrap(), &columns);
    assert_eq!(cells, [Some("null".into()), None]);
    let ids = found(&mut *session, &name, "{v: null}").await;
    assert!(ids.contains(&last), "{ids:?}");
    admin.drop(collection).await;
}

/// A value of each kind that can be an `_id` finds the document that has it, and an array of them
/// finds all.
pub async fn followed_ids_find_their_documents(server: Server, collection: &str) {
    let ids: Vec<Bson> = vec![
        ObjectId::parse_str("650000000000000000007919")
            .unwrap()
            .into(),
        "it's \\ \"x\"\n日本".into(),
        "/x/i".into(),
        7.into(),
        9_007_199_254_740_993_i64.into(),
        0.25.into(),
        decimal("84.190"),
        true.into(),
        DateTime::from_millis(1_798_074_123_004).into(),
        binary(4, &[7; 16]),
        binary(0, &[1, 2]),
        doc! { "shop": "a", "n": 1 }.into(),
        doc! { "n": 1, "shop": "a" }.into(),
        doc! {}.into(),
        Bson::MinKey,
    ];
    let documents = ids.iter().zip(0..);
    let documents = documents.map(|(id, n)| doc! { "_id": id.clone(), "n": n });
    let mut admin = server.admin("qd").await;
    admin.fill(collection, documents.collect()).await;

    let driver = MongoDbDriver::default();
    let name = CollectionName::new(DATABASE, collection);
    let mut session = server.connect().await;
    let from = doc! { "all": { "ids": ids.clone() } };
    let mut texts: Vec<(String, Vec<i32>)> = Vec::new();
    for (id, n) in ids.iter().zip(0..) {
        let from = doc! { "of": { "id": id.clone() } }.to_vec().unwrap();
        let filter = driver.id_filter(&from, &["of".into(), "id".into()]);
        texts.push((filter.unwrap().text, vec![n]));
    }
    let all = driver.id_filter(&from.to_vec().unwrap(), &["all".into(), "ids".into()]);
    texts.push((all.unwrap().text, (0..ids.len() as i32).collect()));
    for (text, expected) in texts {
        let filter = driver.read_filter(&text).unwrap();
        let read = DocumentRead::Find {
            filter,
            order: Vec::new(),
        };
        let query = DocumentQuery { read, limit: None };
        let found = read_all(&mut *session, &name, &query).await;
        let found = found.unwrap_or_else(|error| panic!("{text}: {error}"));
        let mut found: Vec<_> = found.iter().map(|it| it.get_i32("n").unwrap()).collect();
        found.sort_unstable();
        assert_eq!(found, expected, "{text}");
    }
    admin.drop(collection).await;
}

/// What Filter… writes, on documents that hold each kind, `null`, or no such key.
pub async fn conditions_find_what_they_say(server: Server, collection: &str) {
    use DocumentComparison as Is;
    let id = |n: u8| ObjectId::from_bytes([n; 12]);
    let documents = vec![
        doc! {
            "_id": 0, "s": "Hanoi", "n": 1, "d": decimal("84.19"), "o": id(0),
            "at": DateTime::from_millis(0), "b": true, "u": binary(4, &[1; 16]), "c": "WELCOME",
            "in": { "city": "Hue" }, "x": "5",
        },
        doc! {
            "_id": 1, "s": "hanoi.vn/", "n": 2.5, "d": decimal("100"), "o": id(1),
            "at": DateTime::from_millis(86_400_000), "b": false, "u": binary(4, &[2; 16]),
            "c": Bson::Null, "in": { "city": Bson::Null }, "x": 5,
        },
        doc! {
            "_id": 2, "s": "ÉCOLE\n(Hanoi)", "n": 9_007_199_254_740_993_i64, "d": 200,
            "o": id(2), "at": DateTime::from_millis(1_798_074_123_004), "in": 5, "x": ["5", 6],
        },
        doc! { "_id": 3, "s": Bson::Symbol("Hanoi".into()), "n": decimal("1"), "x": id(5) },
    ];
    let mut admin = server.admin("qd").await;
    admin.fill(collection, documents).await;
    let driver = MongoDbDriver::default();
    let name = CollectionName::new(DATABASE, collection);
    let mut session = server.connect().await;

    let equals = |text: &str| Is::Equals(text.into());
    let differs = |text: &str| Is::NotEquals(text.into());
    let words = |op: DocumentTextOp, text: &str, match_case: bool| Is::Text {
        op,
        text: text.into(),
        match_case,
    };
    let from = |text: &str| {
        Is::Range(Range {
            gte: Some(text.into()),
            ..Range::default()
        })
    };
    let below = |text: &str| {
        Is::Range(Range {
            lt: Some(text.into()),
            ..Range::default()
        })
    };
    let between = |low: &str, high: &str| {
        Is::Range(Range {
            gte: Some(low.into()),
            lte: Some(high.into()),
            ..Range::default()
        })
    };
    let zeros = "00".repeat(12);
    for (path, type_name, comparison, ids) in [
        (&["s"][..], "string", equals("Hanoi"), &[0, 3][..]),
        (&["s"], "string", differs("Hanoi"), &[1, 2]),
        (
            &["s"],
            "string",
            words(Contains, "hano", false),
            &[0, 1, 2, 3],
        ),
        (&["s"], "string", words(Contains, "hano", true), &[1]),
        (
            &["s"],
            "string",
            words(StartsWith, "HANO", false),
            &[0, 1, 3],
        ),
        (&["s"], "string", words(EndsWith, "noi", false), &[0, 3]),
        (&["s"], "string", words(Contains, ".vn/", true), &[1]),
        (&["s"], "string", words(Contains, "école\n(", false), &[2]),
        (&["s"], "string", words(Contains, ".", true), &[1]),
        (
            &["s"],
            "string",
            Is::OneOf(vec!["hanoi.vn/".into(), "ÉCOLE\n(Hanoi)".into()]),
            &[1, 2],
        ),
        (&["n"], "double", equals("1"), &[0, 3]),
        (&["n"], "double", equals("2.5"), &[1]),
        (&["n"], "long", equals("9007199254740993"), &[2]),
        (&["n"], "long", equals("9007199254740992"), &[]),
        (&["n"], "double", from("2"), &[1, 2]),
        (&["d"], "decimal", equals("84.19"), &[0]),
        (&["d"], "decimal", equals("100"), &[1]),
        (&["d"], "decimal", from("84.19"), &[0, 1, 2]),
        (&["d"], "decimal", between("84.2", "200"), &[1, 2]),
        (&["o"], "objectId", equals(&zeros), &[0]),
        (&["o"], "objectId", differs(&zeros), &[1, 2, 3]),
        (&["at"], "date", equals("1970-01-01"), &[0]),
        (&["at"], "date", from("1970-01-02"), &[1, 2]),
        (&["at"], "date", below("1970-01-01T00:00:01Z"), &[0]),
        (&["at"], "date", equals("2026-12-24T01:02:03.004Z"), &[2]),
        (&["b"], "bool", equals("false"), &[1]),
        (
            &["u"],
            "uuid",
            equals("02020202-0202-0202-0202-020202020202"),
            &[1],
        ),
        (&["c"], "string", Is::Null, &[1]),
        (&["c"], "string", Is::Missing, &[2, 3]),
        (&["c"], "string", Is::NullOrMissing, &[1, 2, 3]),
        (&["c"], "string", Is::NotNull, &[0]),
        (&["c"], "string", Is::NotMissing, &[0, 1]),
        (&["c"], "string", differs("WELCOME"), &[1, 2, 3]),
        (&["in", "city"], "string", equals("Hue"), &[0]),
        (&["in", "city"], "string", Is::Null, &[1]),
        (&["in", "city"], "string", Is::Missing, &[2, 3]),
        // An array is looked into.
        (&["x"], "mixed", equals("5"), &[1]),
        (&["x"], "mixed", equals("'5'"), &[0, 2]),
        (&["x"], "mixed", equals("['5', 6]"), &[2]),
        (
            &["x"],
            "mixed",
            equals("ObjectId('050505050505050505050505')"),
            &[3],
        ),
    ] {
        let column = column(path, type_name);
        for before in ["", "{_id: {$gte: 0}, // all\n}"] {
            let text = driver
                .write_condition(before, &column, &comparison)
                .unwrap();
            assert_eq!(found(&mut *session, &name, &text).await, ids, "{text}");
            assert_eq!(
                driver.read_condition(&text, &column).as_ref(),
                Some(&comparison),
                "{text}"
            );
        }
    }

    // A second condition on a key that has one Filter… cannot show.
    let n = column(&["n"], "double");
    let text = "{n: {$gte: 1, $type: 'double'}}";
    let text = driver.write_condition(text, &n, &from("2")).unwrap();
    assert_eq!(found(&mut *session, &name, &text).await, [1], "{text}");
    admin.drop(collection).await;
}
