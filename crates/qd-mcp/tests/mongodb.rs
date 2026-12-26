//! The tools on MongoDB, against the fake server of the driver's tests, which writes down every
//! command: what is sent, and that nothing a document holds gets out. `mongodb_db.rs` asks real
//! servers.

mod common;
#[allow(dead_code)]
#[path = "../../qd-driver-mongodb/tests/common/fake.rs"]
mod fake;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bson::{Bson, Document, doc};
use common::{Saved, ask, describe};
use fake::{Fake, Login, Reply, Seen, Shop, fake as fake_server, list, only_reads, refused};
use qd_core::ConnectionConfig;
use qd_engine::{Engine, Settings};
use qd_mcp::{Answer, MAX_ANSWER_CHARS, Outcome, Tools};
use serde_json::{Value, json};

const FINE: &str = "The server found no error. Nothing was run, so this does not say whether the \
                    result is what you want.\nMongoDB does not report a key or a collection that \
                    does not exist: compare every name with describe_objects.";

fn tools_at(url: &str) -> (Saved, Tools) {
    let saved = Saved::new();
    let (config, password) = ConnectionConfig::from_url(url).unwrap();
    saved.add("shop", &config, password.as_ref());
    let engine = Engine::with_default_drivers(Settings::default());
    let tools = saved.tools(engine, &["shop"]);
    (saved, tools)
}

/// What `answer` leaves out, a [`Shop`] of 1,000 orders answers.
async fn server(answer: impl Fn(&Seen) -> Option<Reply> + Send + 'static) -> Fake {
    let mut shop = Shop::new(1_000);
    fake_server(move |seen| answer(seen).unwrap_or_else(|| shop.answer(seen))).await
}

/// One batch is all the server has.
fn batch(name: &str, documents: Vec<Document>) -> Option<Reply> {
    Some(list(name, documents))
}

fn with(more: Value) -> Value {
    let mut given = json!({ "connection": "shop" });
    let more = more.as_object().unwrap().clone();
    given.as_object_mut().unwrap().extend(more);
    given
}

async fn find(tools: &Tools, more: Value) -> Answer {
    ask(tools, "find_objects", with(more)).await
}

async fn check(tools: &Tools, collection: &str, statement: &str) -> Answer {
    let given = with(json!({ "collection": collection, "statement": statement }));
    ask(tools, "check_query", given).await
}

/// `find` as it was sent: its limit and its sort.
fn finds(fake: &Fake) -> Vec<(i64, Option<i32>)> {
    let seen = fake.seen();
    let finds = seen.iter().filter(|seen| seen.name() == "find");
    finds
        .map(|seen| {
            let limit = match seen.command.get("limit") {
                Some(Bson::Int64(limit)) => *limit,
                Some(Bson::Int32(limit)) => i64::from(*limit),
                other => panic!("{other:?}"),
            };
            let sort = seen.command.get_document("sort");
            (limit, sort.ok().map(|sort| sort.get_i32("_id").unwrap()))
        })
        .collect()
}

fn catalog(seen: &Seen) -> Option<Reply> {
    match seen.name() {
        "listDatabases" => Some(
            doc! {
                "databases": [{ "name": "shop" }, { "name": "admin" }, { "name": "crm" }], "ok": 1.0,
            }
            .into(),
        ),
        "listCollections" => match seen.command.get_str("$db").unwrap() {
            "shop" => batch(
                "shop.$cmd.listCollections",
                vec![
                    doc! { "name": "orders", "type": "collection", "options": {
                        "validator": { "$jsonSchema": { "required": ["total"] } },
                        "validationAction": "warn",
                    } },
                    doc! { "name": "paid", "type": "view", "options": {
                        "viewOn": "orders", "pipeline": [{ "$match": { "status": "paid" } }],
                    } },
                    doc! { "name": "temps", "type": "timeseries", "options": {
                        "timeseries": { "timeField": "at", "metaField": "sensor" },
                    } },
                    doc! { "name": "system.views", "type": "collection", "options": {} },
                ],
            ),
            "crm" => batch(
                "crm.$cmd.listCollections",
                vec![
                    doc! { "name": "calls.2026", "type": "collection", "options": { "capped": true } },
                    doc! { "name": "customers", "type": "collection", "options": {} },
                ],
            ),
            "admin" => batch(
                "admin.$cmd.listCollections",
                vec![doc! { "name": "keys", "type": "collection", "options": {} }],
            ),
            _ => batch("none.$cmd.listCollections", Vec::new()),
        },
        _ => None,
    }
}

const PRIVATE: [&str; 4] = ["hunter2", "an@shop.example", "0901234567", "Le Loi"];

fn orders(from: i32, to: i32) -> Vec<Document> {
    let order = |n: i32| {
        let mut order = doc! {
            "_id": n, "total": if n % 2 == 0 { Bson::Int32(n) } else { Bson::Double(0.5) },
            "note": "hunter2", "address": { "street": "1 Le Loi" },
            "items": [{ "sku": "hunter2" }],
            "balances": { "an@shop.example": 120, "0901234567": 7 },
        };
        if n % 4 == 0 {
            order.insert("coupon", "hunter2");
        }
        order
    };
    (from..to).map(order).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn collections_are_found_by_database() {
    let fake = server(catalog).await;
    let (_saved, tools) = tools_at(&format!("{}/shop", fake.url()));
    let listed = ask(&tools, "list_connections", json!({})).await;
    assert_eq!(listed.text, "shop (MongoDB)");
    assert!(fake.seen().is_empty(), "it opens no connection");

    let all = find(&tools, json!({})).await;
    let crm = "database crm:\ncalls.2026\ncustomers";
    let shop = "database shop:\norders\npaid (view)\ntemps (time series)";
    assert_eq!(all.text, format!("{crm}\n{shop}"));
    let one = find(&tools, json!({ "schema": "shop" })).await;
    assert_eq!(one.text, shop);
    let own = find(&tools, json!({ "schema": "admin" })).await;
    assert_eq!(own.text, "database admin:\nkeys");
    for part in ["ORD", "shop.ord"] {
        let some = find(&tools, json!({ "name": part })).await;
        assert_eq!(some.text, "database shop:\norders", "{part}");
    }

    let none = find(&tools, json!({ "name": "ordrs" })).await;
    assert_eq!(none.outcome, Outcome::Ok);
    assert_eq!(
        none.text,
        "no collection has \"ordrs\" in its name; the nearest: shop.orders"
    );
    let none = find(&tools, json!({ "schema": "shop", "name": "zzz" })).await;
    assert_eq!(
        none.text,
        "no collection has \"zzz\" in its name; find_objects lists them"
    );
    let no_database = find(&tools, json!({ "schema": "shopp" })).await;
    assert_eq!(no_database.outcome, Outcome::Error);
    assert_eq!(no_database.text, "no database `shopp`; the nearest: shop");
    only_reads(&fake.seen());
    tools.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_collection_shows_its_structure_and_no_value() {
    let fake = server(|seen| match seen.name() {
        "find" => {
            let documents = match seen.command.get_document("sort") {
                Ok(sort) if matches!(sort.get_i32("_id"), Ok(-1)) => orders(500, 600),
                _ => orders(0, 100),
            };
            batch("shop.orders", documents)
        }
        "listIndexes" => batch(
            "shop.orders",
            vec![
                doc! { "v": 2, "key": { "_id": 1 }, "name": "_id_" },
                doc! { "v": 2, "key": { "note": 1, "total": -1 }, "name": "by_note", "unique": true,
                "sparse": true },
                doc! { "v": 2, "key": { "_fts": "text", "_ftsx": 1 }, "name": "words",
                "weights": { "address.street": 1 } },
            ],
        ),
        _ => catalog(seen),
    })
    .await;
    let (saved, tools) = tools_at(&format!("{}/shop", fake.url()));
    let answer = describe(&tools, "shop", &["shop.orders"]).await;
    assert_eq!(answer.outcome, Outcome::Ok);
    assert_eq!(
        answer.text,
        "collection shop.orders\n\
         \x20 about 1000 documents\n\
         \x20 validator (documents that break it are written all the same) \
         {\"$jsonSchema\":{\"required\":[\"total\"]}}\n\
         \x20 unique index _id_ (_id)\n\
         \x20 unique index by_note (note, total desc) sparse: true\n\
         \x20 index words (address.street text) weights: {'address.street': 1}\n\
         \x20 keys seen in 200 documents, the first 100 and the last 100 by _id; n/200 is how many \
         have a key that not all have:\n\
         \x20   _id: int\n\
         \x20   total: int or double\n\
         \x20   note: string\n\
         \x20   address: object\n\
         \x20   address.street: string\n\
         \x20   items: array of object\n\
         \x20   items.sku: string\n\
         \x20   balances: object\n\
         \x20   balances.<key>: int\n\
         \x20   coupon: string, 50/200\n\
         \x20   <key> stands for names that look like data, such as an email or a code: querydo \
         does not show them"
    );
    assert_eq!(finds(&fake), [(100, Some(1)), (100, Some(-1))]);
    // The database of the connection is where a name without one is looked for.
    let short = describe(&tools, "shop", &[" orders "]).await;
    assert_eq!(short, answer);

    let log = std::fs::read_to_string(saved.log_path()).unwrap();
    for private in PRIVATE {
        assert!(!answer.text.contains(private), "{private}");
        assert!(!log.contains(private), "{private}");
    }
    only_reads(&fake.seen());
    tools.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_view_and_a_time_series_are_read_from_the_start_only() {
    let fake = server(|seen| match seen.name() {
        "find" if seen.command.get_str("find").unwrap() == "paid" => {
            batch("shop.paid", orders(0, 100))
        }
        "find" => batch("shop.temps", vec![doc! { "at": 1, "sensor": "x" }]),
        "listIndexes" => batch(
            "shop.temps",
            vec![doc! { "v": 2, "key": { "_id": 1 }, "name": "of_a_time_series" }],
        ),
        _ => catalog(seen),
    })
    .await;
    let (_saved, tools) = tools_at(&fake.url());
    let answer = describe(&tools, "shop", &["shop.paid", "shop.temps", "shop.tmeps"]).await;
    assert!(
        answer.text.starts_with(
            "view shop.paid on shop.orders\n  pipeline [ {$match: {status: 'paid'}}, ]\n  \
             keys seen in 100 documents, the first ones; n/100 is how many have a key that not \
             all have:\n    _id: int\n"
        ),
        "{}",
        answer.text
    );
    assert!(
        answer.text.ends_with(
            "\ntime series shop.temps\n  time field at, meta field sensor\n  index \
             of_a_time_series (_id)\n  keys seen in 1 document:\n    at: int\n    sensor: \
             string\nno collection `shop.tmeps`; the nearest: shop.temps"
        ),
        "{}",
        answer.text
    );
    assert_eq!(finds(&fake), [(100, None), (100, None)]);
    assert!(!fake.commands().contains(&"count".to_owned()));
    only_reads(&fake.seen());
    tools.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_is_looked_for_where_it_may_be() {
    let fake = server(|seen| match seen.name() {
        "find" => batch("crm.x", Vec::new()),
        _ => catalog(seen),
    })
    .await;
    let (_saved, tools) = tools_at(&format!("{}/crm", fake.url()));
    // A collection with a dot, whose first word is no database.
    let dotted = describe(&tools, "shop", &["calls.2026"]).await;
    assert!(
        dotted.text.starts_with(
            "collection crm.calls.2026\n  about 1000 documents\n  capped: the oldest documents \
             go when it is full\n"
        ),
        "{}",
        dotted.text
    );
    assert!(
        dotted
            .text
            .ends_with("\n  no documents, so no keys are known"),
        "{}",
        dotted.text
    );
    for (wanted, near) in [
        ("orders", "; the nearest: shop.orders"),
        ("crm.custmers", "; the nearest: crm.customers"),
        ("shpo.orders", "; the nearest: shop.orders"),
        ("zzz", "; find_objects lists them"),
        ("shop.", "; the nearest: shop.paid, shop.temps, shop.orders"),
        ("", "; find_objects lists them"),
    ] {
        let missing = describe(&tools, "shop", &[wanted]).await;
        assert_eq!(missing.outcome, Outcome::Error, "{wanted}");
        assert_eq!(missing.text, format!("no collection `{wanted}`{near}"));
    }
    tools.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_server_says_of_a_document_stays_here() {
    let fake = server(|seen| match seen.name() {
        "find" => Some(refused(
            241,
            "ConversionFailure",
            "Failed to parse number 'hunter2' in $convert with no onError value",
        )),
        "count" | "listIndexes" => Some(refused(
            13,
            "Unauthorized",
            "not authorized on shop to execute command",
        )),
        _ => catalog(seen),
    })
    .await;
    let (saved, tools) = tools_at(&fake.url());
    let answer = describe(&tools, "shop", &["shop.orders", "shop.paid"]).await;
    assert_eq!(answer.outcome, Outcome::Ok);
    let keys = "  keys cannot be read: the server refused (ConversionFailure)";
    assert_eq!(
        answer.text,
        format!(
            "collection shop.orders\n  validator (documents that break it are written all the \
             same) {{\"$jsonSchema\":{{\"required\":[\"total\"]}}}}\n  indexes cannot be read: \
             not authorized on shop to execute command (Unauthorized)\n{keys}\nview shop.paid on shop.orders\n  \
             pipeline [ {{$match: {{status: 'paid'}}}}, ]\n{keys}"
        )
    );
    // It is not known that the server has an index to read the end by.
    assert_eq!(finds(&fake), [(100, None), (100, None)]);
    let log = std::fs::read_to_string(saved.log_path()).unwrap();
    assert!(!log.contains("hunter2"), "{log}");
    tools.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_view_that_does_not_come_does_not_hold_the_others() {
    let fake = server(|seen| match seen.name() {
        "find" if seen.command.get_str("find").unwrap() == "paid" => Some(Reply::Hang),
        _ => catalog(seen),
    })
    .await;
    let (_saved, tools) = tools_at(&fake.url());
    let names = ["shop.paid", "shop.orders"];
    let answer = tokio::time::timeout(Duration::from_secs(9), describe(&tools, "shop", &names));
    let answer = answer.await.expect("a look has an end");
    let slow = "  keys: not read, because the first 100 documents took too long to come\n";
    assert!(answer.text.contains(slow), "{}", answer.text);
    assert!(
        answer.text.ends_with("\n    _id: long\n    n: long"),
        "{}",
        answer.text
    );
    assert_eq!(fake.closed.load(Ordering::SeqCst), 1);
    only_reads(&fake.seen());
    tools.close().await;
}

/// The collections the server was asked about by `explain`, the version question aside.
fn explained(fake: &Fake) -> Vec<String> {
    let seen = fake.seen();
    let explained = seen
        .iter()
        .filter_map(|seen| seen.command.get_document("explain").ok());
    explained
        .filter_map(|asked| asked.get_str("find").or(asked.get_str("aggregate")).ok())
        .map(str::to_owned)
        .collect()
}

const NOWHERE: &str = "querydo.no-such-collection";

#[tokio::test(flavor = "multi_thread")]
async fn a_query_is_checked_away_from_the_documents() {
    let fake = server(|seen| {
        if seen.name() != "explain" {
            return catalog(seen);
        }
        let asked = seen.command.to_string();
        if asked.contains("nowhere") && !asked.contains(NOWHERE) {
            let plan = doc! { "winningPlan": { "stage": "COLLSCAN" } };
            return Some(doc! { "queryPlanner": plan, "ok": 1.0 }.into());
        }
        let refusal = if asked.contains("$gte2") {
            (2, "BadValue", "unknown operator: $gte2".to_owned())
        } else if asked.contains("$text") {
            let message = format!("text index required (no such collection 'shop.{NOWHERE}')");
            (27, "IndexNotFound", message)
        } else if asked.contains("denied") {
            (
                13,
                "Unauthorized",
                format!("not authorized on shop to explain {NOWHERE}"),
            )
        } else {
            return None;
        };
        Some(refused(refusal.0, refusal.1, &refusal.2))
    })
    .await;
    let (saved, tools) = tools_at(&format!("{}/shop", fake.url()));
    let fine = |text: &str| Answer {
        text: text.to_owned(),
        outcome: Outcome::Ok,
    };
    let by_index = check(
        &tools,
        "shop.orders",
        "{_id: ObjectId('65f0c2a1b3d4e5f601234567')}",
    );
    assert_eq!(by_index.await, fine(FINE));
    let pipeline = "// paid ones\n[{$match: {nowhere: 'paid'}}, {$group: {_id: '$customer'}}]";
    let whole = format!(
        "{FINE}\nIt would read every document of the collection, because no index helps its \
         filter."
    );
    assert_eq!(check(&tools, "orders", pipeline).await, fine(&whole));
    // A view brings stages that may fail on a document, so only the server's word is asked.
    assert_eq!(check(&tools, "paid", pipeline).await, fine(FINE));
    let sent = [NOWHERE, "orders", NOWHERE, "orders", NOWHERE];
    assert_eq!(explained(&fake), sent);

    let failing = "[{$match: {a: 1, b: 2, $expr: {$toInt: '$note'}}}, {$unionWith: 'paid'}]";
    assert_eq!(check(&tools, "orders", failing).await, fine(FINE));
    assert_eq!(explained(&fake)[sent.len()..], [NOWHERE]);
    let last = fake.last().to_string();
    assert!(!last.contains("\"paid\""), "{last}");

    assert_eq!(
        check(&tools, "orders", "{total: {$gte2: 5}}").await,
        fine("Error: unknown operator: $gte2 (BadValue)")
    );
    for (statement, why) in [
        (
            "{$text: {$search: 'x'}}",
            "not supported: the server checks this only against the collection itself, which \
             might show what is in a document",
        ),
        (
            "{denied: 1}",
            "not authorized on shop to explain querydo.no-such-collection (Unauthorized)",
        ),
    ] {
        let answer = check(&tools, "orders", statement).await;
        assert_eq!(answer.outcome, Outcome::NotChecked);
        let right = "This does not mean the statement is right.";
        assert_eq!(answer.text, format!("NOT CHECKED: {why}. {right}"));
    }
    let sent = fake.commands();
    assert!(
        sent.iter()
            .all(|name| ["listCollections", "explain"].contains(&name.as_str())),
        "{sent:?}"
    );

    let log = saved.log();
    assert_eq!(log[1]["arguments"]["collection"], json!("orders"));
    assert_eq!(log[1]["arguments"]["statement"], json!(pipeline));
    tools.close().await;
}

/// To choose between two indexes the server tries both, and an error it meets then holds the value.
#[tokio::test(flavor = "multi_thread")]
async fn an_error_about_a_document_is_never_told() {
    let fake = server(|seen| {
        let asked = seen.command.to_string();
        let on_documents = seen.name() == "explain" && !asked.contains(NOWHERE);
        let error = "Failed to parse number 'hunter2' in $convert";
        (on_documents && asked.contains("filter"))
            .then(|| refused(241, "ConversionFailure", error))
            .or_else(|| catalog(seen))
    })
    .await;
    let (saved, tools) = tools_at(&fake.url());
    let answer = check(&tools, "shop.orders", "{a: 1, b: 2}").await;
    assert_eq!((answer.text.as_str(), answer.outcome), (FINE, Outcome::Ok));
    let log = std::fs::read_to_string(saved.log_path()).unwrap();
    assert!(!log.contains("hunter2"), "{log}");
    tools.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_text_that_cannot_be_sent_is_answered_here() {
    let fake = server(catalog).await;
    let (_saved, tools) = tools_at(&fake.url());
    let right = "This does not mean the statement is right.";
    for (text, outcome, said) in [
        (
            "[{$match: {a: 1}},\n {$out: 'copy'}]",
            Outcome::NotChecked,
            format!(
                "NOT CHECKED: line 2, column 3: $out writes to a collection, and querydo only \
                 reads from MongoDB; nothing was sent to the server. {right}"
            ),
        ),
        (
            "[{$lookup: {from: 'a', as: 'b', pipeline: [{$merge: 'c'}]}}]",
            Outcome::NotChecked,
            "$merge writes to a collection".to_owned(),
        ),
        (
            "[{$someNewStage: {}}]",
            Outcome::NotChecked,
            "querydo does not know $someNewStage; nothing was sent".to_owned(),
        ),
        (
            "[{$matchh: {}}]",
            Outcome::Ok,
            "Line 1, column 3: error: querydo does not know $matchh (did you mean $match?); \
             nothing was sent to the server"
                .to_owned(),
        ),
        (
            "{total: }",
            Outcome::Ok,
            "Line 1, column 9: error: ".to_owned(),
        ),
        (
            "db.orders.find({})",
            Outcome::Error,
            "give a filter `{…}` or a pipeline `[…]` as mongosh takes it, without the call around \
             it, and the collection in `collection`"
                .to_owned(),
        ),
        (
            " // later",
            Outcome::Error,
            "there is no filter or pipeline to check".to_owned(),
        ),
    ] {
        let answer = check(&tools, "shop.orders", text).await;
        assert_eq!(answer.outcome, outcome, "{text}: {}", answer.text);
        assert!(answer.text.contains(&said), "{text}: {}", answer.text);
    }
    assert!(fake.commands().is_empty(), "{:?}", fake.commands());

    let missing = check(&tools, "shop.ordrs", "{}").await;
    assert_eq!(missing.outcome, Outcome::Error);
    assert_eq!(
        missing.text,
        "no collection `shop.ordrs`; the nearest: shop.orders"
    );
    let given = with(json!({ "statement": "{}" }));
    let nowhere = ask(&tools, "check_query", given).await;
    assert_eq!(nowhere.outcome, Outcome::Error);
    assert!(
        nowhere.text.starts_with("`collection` is missing: "),
        "{}",
        nowhere.text
    );
    only_reads(&fake.seen());
    tools.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_is_opened_again_by_the_next_call() {
    let loses = Arc::new(AtomicBool::new(true));
    let now = Arc::clone(&loses);
    let fake = server(move |seen| {
        let of_ours = matches!(seen.name(), "explain" | "find")
            && !seen.command.to_string().contains("\"aggregate\": 1,");
        (of_ours && now.load(Ordering::SeqCst)).then_some(Reply::Close)
    })
    .await;
    let (_saved, tools) = tools_at(&fake.url());
    let lost = check(&tools, "shop.orders", "{a: 1}").await;
    assert_eq!(lost.outcome, Outcome::NotChecked);
    assert_eq!(
        lost.text,
        "NOT CHECKED: the connection was lost. This does not mean the statement is right. Call \
         again: querydo opens the connection again."
    );
    let lost = describe(&tools, "shop", &["shop.orders"]).await;
    assert_eq!(lost.outcome, Outcome::Error);
    assert!(
        lost.text
            .ends_with(". Call again: querydo opens the connection again."),
        "{}",
        lost.text
    );
    loses.store(false, Ordering::SeqCst);
    assert_eq!(check(&tools, "shop.orders", "{a: 1}").await.text, FINE);
    let there = describe(&tools, "shop", &["shop.orders"]).await;
    assert!(there.text.ends_with("\n    n: long"), "{}", there.text);
    tools.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn more_collections_than_fit_are_counted() {
    let fake = server(|seen| match seen.name() {
        "listDatabases" => {
            Some(doc! { "databases": [{ "name": "big" }, { "name": "small" }], "ok": 1.0 }.into())
        }
        "listCollections" => {
            let many = match seen.command.get_str("$db").unwrap() {
                "big" => 1_500,
                _ => 2,
            };
            let made = |n| doc! { "name": format!("collection_{n:05}"), "type": "collection" };
            batch("x.$cmd.listCollections", (0..many).map(made).collect())
        }
        _ => None,
    })
    .await;
    let (_saved, tools) = tools_at(&fake.url());
    let all = find(&tools, json!({})).await;
    assert_eq!(
        all.text,
        "1,502 collections; too many to list. By database: big 1,500, small 2\nGive a database, \
         or a part of the name."
    );
    let small = find(&tools, json!({ "schema": "small" })).await;
    assert_eq!(
        small.text,
        "database small:\ncollection_00000\ncollection_00001"
    );
    tools.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_give_way_to_the_rest_of_the_answer() {
    let fake = server(|seen| match seen.name() {
        "find" => {
            let mut wide = doc! {};
            for n in 0..2_000 {
                wide.insert(format!("a_rather_long_name_of_a_key_{n}"), 1);
            }
            batch("shop.orders", vec![wide])
        }
        _ => catalog(seen),
    })
    .await;
    let (_saved, tools) = tools_at(&fake.url());
    let names = ["shop.orders", "crm.customers"];
    let answer = describe(&tools, "shop", &names).await;
    assert!(answer.text.chars().count() <= MAX_ANSWER_CHARS);
    assert!(answer.text.contains(" more keys\n"), "{}", answer.text);
    assert!(
        answer.text.ends_with(
            "Not shown, because the answer would be too long: crm.customers. Ask for them in \
             another call."
        ),
        "{}",
        answer.text
    );
    tools.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_password_is_said_without_it() {
    let mut shop = Shop::new(3);
    shop.login = Some(Login::new("ann", "right-one"));
    let fake = fake_server(move |seen| shop.answer(seen)).await;
    let url = fake.url().replacen("127", "ann:hunter2@127", 1);
    let (saved, tools) = tools_at(&url);
    let refused = find(&tools, json!({})).await;
    assert_eq!(refused.outcome, Outcome::Error);
    assert!(
        refused
            .text
            .contains("The server refused the saved password. Ask the user to save a new one"),
        "{}",
        refused.text
    );
    let log = std::fs::read_to_string(saved.log_path()).unwrap();
    assert!(!refused.text.contains("hunter2") && !log.contains("hunter2"));
    tools.close().await;
}
