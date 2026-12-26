//! What the tools say of a real MongoDB, the same on every release of the test stack.

#![allow(dead_code)]

#[path = "../../../qd-driver-mongodb/tests/common/server.rs"]
pub mod server;

use std::time::{Duration, Instant};

use bson::{Document, doc};
use qd_core::{CollectionName, DocumentQuery, DocumentRead};
use qd_engine::{Engine, Secrets, Settings};
use qd_mcp::{Answer, Outcome, Tools};
use serde_json::{Value, json};

use super::common::{Saved, ask, describe};
use server::{Admin, DATABASE, PASSWORD, Server};

const ORDERS: &str = "qd_mcp_orders";
const PAID: &str = "qd_mcp_paid";
const SLOW: &str = "qd_mcp_slow";
const TEMPS: &str = "qd_mcp_temps";
const COPY: &str = "qd_mcp_copy";
const FINE: &str = "The server found no error. Nothing was run, so this does not say whether the \
                    result is what you want.\nMongoDB does not report a key or a collection that \
                    does not exist: compare every name with describe_objects.";
const PRIVATE: [&str; 3] = ["hunter2", "an@shop.example", "Le Loi"];

fn order(n: i32) -> Document {
    let mut order = doc! {
        "_id": n, "customer": n % 7, "total": f64::from(n) + 0.5, "status": "paid",
        "address": { "street": "1 Le Loi", "city": "hunter2" },
        "items": [{ "sku": "hunter2" }, { "sku": 7 }],
        "balances": { "an@shop.example": 120 },
    };
    match n {
        ..100 => order.insert("early", true),
        100..400 => order.insert("middle", true),
        _ => order.insert("late", true),
    };
    order
}

async fn make(admin: &mut Admin) {
    for view in [PAID, SLOW, TEMPS, COPY] {
        admin.drop(view).await;
    }
    admin.fill(ORDERS, (0..500).map(order).collect()).await;
    let validator = doc! { "total": { "$gte": 0 } };
    let change = doc! { "collMod": ORDERS, "validator": validator, "validationAction": "warn" };
    admin.run(DATABASE, change).await;
    let index = doc! { "key": { "customer": 1, "total": -1 }, "name": "by_customer",
    "partialFilterExpression": { "total": { "$gt": 5 } } };
    admin.index(ORDERS, index).await;
    let index = doc! { "key": { "total": 1 }, "name": "by_total" };
    admin.index(ORDERS, index).await;
    let paid = doc! { "create": PAID, "viewOn": ORDERS,
    "pipeline": [{ "$match": { "status": "paid" } }] };
    admin.run(DATABASE, paid).await;
    // Some tenths of a second for each document, and it keeps none of them.
    let long = doc! { "$reduce": {
        "input": { "$range": [0, 1_000_000] }, "initialValue": 1, "in": { "$add": ["$$value", 1] },
    } };
    let slow = doc! { "create": SLOW, "viewOn": ORDERS,
    "pipeline": [{ "$match": { "$expr": { "$eq": [long, 0] } } }] };
    admin.run(DATABASE, slow).await;
    let temps =
        doc! { "create": TEMPS, "timeseries": { "timeField": "at", "metaField": "sensor" } };
    admin.run(DATABASE, temps).await;
    let now = bson::DateTime::from_millis(1_700_000_000_000);
    let reading = doc! { "at": now, "sensor": { "room": 1 }, "degrees": 21.5 };
    let insert = doc! { "insert": TEMPS, "documents": [reading] };
    admin.run(DATABASE, insert).await;
}

fn full(collection: &str) -> String {
    format!("{DATABASE}.{collection}")
}

async fn check(tools: &Tools, connection: &str, collection: &str, statement: &str) -> Answer {
    let given =
        json!({ "connection": connection, "collection": collection, "statement": statement });
    ask(tools, "check_query", given).await
}

/// What the server says when it is asked of the collection itself.
async fn asked_of_itself(server: Server, statement: &str) -> String {
    let engine = Engine::with_default_drivers(Settings::default());
    let secrets = Secrets::database(Some(PASSWORD.into()));
    let config = server.config("qd");
    let handle = engine.open_documents(&config, &secrets).await.unwrap();
    let texts = handle.texts();
    let read = if statement.starts_with('{') {
        DocumentRead::Find {
            filter: texts.read_filter(statement).unwrap(),
            order: Vec::new(),
        }
    } else {
        let stages = texts.read_pipeline(statement).stages.into_iter();
        DocumentRead::Pipeline(stages.map(|stage| stage.stage).collect())
    };
    let query = DocumentQuery { read, limit: None };
    let name = CollectionName::new(DATABASE, ORDERS);
    let error = handle.plan(&name, query).await.unwrap_err();
    handle.close().await.unwrap();
    error.to_string()
}

pub async fn works(server: Server) {
    let mut admin = server.admin("root").await;
    make(&mut admin).await;
    let saved = Saved::new();
    let password = PASSWORD.into();
    saved.add("shop", &server.config("qd"), Some(&password));
    let mut config = server.config("qd_read");
    config.database = Some(DATABASE.to_owned());
    saved.add("reader", &config, Some(&password));
    let engine = Engine::with_default_drivers(Settings::default());
    let tools = saved.tools(engine, &["shop", "reader"]);
    let mut said = Vec::new();

    let given = json!({ "connection": "reader", "name": "QD_MCP_" });
    let found = ask(&tools, "find_objects", given).await;
    assert_eq!(
        found.text,
        format!(
            "database {DATABASE}:\n{ORDERS}\n{PAID} (view)\n{SLOW} (view)\n{TEMPS} (time series)"
        )
    );
    let given = json!({ "connection": "shop" });
    let all = ask(&tools, "find_objects", given).await;
    for own in ["admin", "config", "local"] {
        assert!(!all.text.contains(&format!("database {own}:")), "{own}");
    }

    let as_reader = describe(&tools, "reader", &[ORDERS]).await;
    let as_writer = describe(&tools, "shop", &[&full(ORDERS)]).await;
    assert_eq!(as_reader, as_writer);
    let orders = as_reader.text.clone();
    for line in [
        "collection qd_test.qd_mcp_orders",
        "  about 500 documents",
        "  validator (documents that break it are written all the same) {\"total\":{\"$gte\":0}}",
        "  unique index _id_ (_id)",
        "  index by_customer (customer, total desc) partialFilterExpression: {total: {$gt: 5}}",
        "    _id: int",
        "    address: object",
        "    address.city: string",
        "    items: array of object",
        "    items.sku: string or int",
        "    balances.<key>: int",
        "    early: bool, 100/200",
        "    late: bool, 100/200",
    ] {
        assert!(orders.lines().any(|it| it == line), "{line}\n{orders}");
    }
    assert!(!orders.contains("middle"), "{orders}");
    said.push(as_reader);

    let started = Instant::now();
    let names = [PAID, SLOW, TEMPS].map(full);
    let names = names.each_ref().map(String::as_str);
    let others = describe(&tools, "shop", &names).await;
    let took = started.elapsed();
    assert!(took < Duration::from_secs(10), "{took:?}");
    for part in [
        "view qd_test.qd_mcp_paid on qd_test.qd_mcp_orders\n  pipeline [ {$match: {status: 'paid'}}",
        "  keys seen in 100 documents, the first ones:\n    _id: int\n",
        "view qd_test.qd_mcp_slow on qd_test.qd_mcp_orders\n",
        "  keys: not read, because the first 100 documents took too long to come\n",
        "time series qd_test.qd_mcp_temps\n  time field at, meta field sensor\n",
        "  keys seen in 1 document:\n",
        "\n    sensor.room: int",
        "\n    degrees: double",
    ] {
        assert!(others.text.contains(part), "{part}\n{}", others.text);
    }
    said.push(others);
    // The server notices that nobody listens some time after.
    let mut left = Vec::new();
    for _ in 0..100 {
        left = admin.running(SLOW).await;
        if left.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(left.is_empty(), "still on the server: {left:?}");

    let whole = format!(
        "{FINE}\nIt would read every document of the collection, because no index helps its \
         filter."
    );
    let forever = "[{$project: {a: {$function: {body: 'function() { while (true) {} }', args: [], \
                   lang: 'js'}}}}]";
    for connection in ["shop", "reader"] {
        for (statement, text) in [
            ("{_id: 5}", FINE),
            ("{status: 'paid'}", whole.as_str()),
            ("[{$match: {customer: 3, total: {$gt: 9}}}]", FINE),
            (
                "[{$match: {status: /^p/}}, {$sort: {status: 1}}, {$limit: 5}]",
                &whole,
            ),
            ("[{$match: {status: 'paid'}}, {$sort: {_id: -1}}]", FINE),
            (
                "[{$group: {_id: '$customer', n: {$sum: '$nowhere'}}}]",
                FINE,
            ),
            ("[{$unionWith: 'nowhere'}, {$sample: {size: 5}}]", FINE),
            ("[]", FINE),
            (forever, FINE),
        ] {
            let answer = check(&tools, connection, &full(ORDERS), statement).await;
            assert_eq!(answer.text, text, "{connection}: {statement}");
            assert_eq!(answer.outcome, Outcome::Ok);
        }
        for (statement, part) in [
            ("{total: {$gte2: 5}}", "unknown operator: $gte2"),
            ("{status: {$regex: '('}}", "missing closing parenthesis"),
            ("[{$group: {n: {$sum: 1}}}]", "must include an _id"),
            ("[{$project: {a: {$summ: '$total'}}}]", "$summ"),
            ("[{$group: {_id: null, a: {$summ: '$total'}}}]", "$summ"),
            ("[{$project: {a: {$divide: [1, 0]}}}]", "zero"),
            (
                "[{$unionWith: {coll: 'x', pipeline: [{$group: {}}]}}]",
                "must include an _id",
            ),
        ] {
            let answer = check(&tools, connection, &full(ORDERS), statement).await;
            assert_eq!(answer.outcome, Outcome::Ok, "{statement}: {}", answer.text);
            assert!(answer.text.starts_with("Error: "), "{}", answer.text);
            assert!(answer.text.contains(part), "{statement}: {}", answer.text);
        }
        for statement in [
            "{$text: {$search: 'x'}}",
            "[{$geoNear: {near: [1, 1], distanceField: 'd'}}]",
        ] {
            let answer = check(&tools, connection, &full(ORDERS), statement).await;
            assert_eq!(answer.outcome, Outcome::NotChecked, "{}", answer.text);
            let why = "only against the collection itself";
            assert!(answer.text.contains(why), "{}", answer.text);
        }
    }
    // Asked of the collection itself, each of these has the server say what `status` holds.
    let two = "customer: 3, total: {$gt: 9}";
    let failing = format!("{{{two}, $expr: {{$eq: [{{$toInt: '$status'}}, 1]}}}}");
    let throwing = format!("{{{two}, $where: 'throw new Error(this.status)'}}");
    let union = format!("{{$unionWith: {{coll: '{ORDERS}', pipeline: [{{$match: {failing}}}]}}}}");
    for statement in [
        failing.clone(),
        throwing,
        format!("[{{$match: {failing}}}]"),
        format!("[{union}]"),
        format!("[{{$facet: {{a: [{union}]}}}}]"),
    ] {
        for collection in [ORDERS, PAID] {
            let answer = check(&tools, "shop", &full(collection), &statement).await;
            assert_eq!(answer.text, FINE, "{collection}: {statement}");
        }
        let told = asked_of_itself(server, &statement).await;
        assert!(told.contains("paid"), "{statement} proves nothing: {told}");
    }
    let statement = format!("[{{$out: '{COPY}'}}]");
    let writes = check(&tools, "shop", &full(ORDERS), &statement).await;
    assert_eq!(writes.outcome, Outcome::NotChecked);
    let denied = check(&tools, "reader", "shop.orders", "{}").await;
    assert_ne!(denied.outcome, Outcome::Ok, "{}", denied.text);
    let there = doc! { "listCollections": 1, "filter": { "name": COPY } };
    let there = admin.run(DATABASE, there).await.to_string();
    assert!(there.contains("\"firstBatch\": []"), "{there}");

    let log = std::fs::read_to_string(saved.log_path()).unwrap();
    said.extend([found, denied]);
    for text in said.iter().map(|answer| &answer.text).chain([&log]) {
        for private in PRIVATE {
            assert!(!text.contains(private), "{private}: {text}");
        }
    }
    let entries: Vec<Value> = saved.log();
    assert!(entries.iter().all(|entry| entry["outcome"] != "cancelled"));
    tools.close().await;
    for name in [PAID, SLOW, TEMPS, ORDERS] {
        admin.drop(name).await;
    }
}
