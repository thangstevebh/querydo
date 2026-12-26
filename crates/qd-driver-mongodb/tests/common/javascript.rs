//! Commands that run JavaScript of the user's and never end, cancelled.

use std::time::{Duration, Instant};

use bson::{Bson, Document, doc};
use qd_core::{CollectionName, DocumentQuery, Error, Result};
use qd_driver::DocumentSession;
use tokio::task::JoinHandle;

use super::server::{Admin, DATABASE, Server, connect};
use super::{find, pipeline, read_all};

fn endless(words: &str) -> String {
    format!("function() {{ /* {words} */ while (true) {{}} }}")
}

fn function(body: String, argument: &str) -> Bson {
    doc! { "$function": { "body": body, "args": [argument], "lang": "js" } }.into()
}

fn accumulator(words: &str) -> Bson {
    doc! { "$accumulator": {
        "init": "function() { return 0 }", "accumulate": endless(words), "accumulateArgs": ["$n"],
        "merge": "function(a, b) { return a }", "lang": "js",
    } }
    .into()
}

enum Asked {
    Read(DocumentQuery),
    /// Of a view, whose own pipeline has the JavaScript.
    ReadView(DocumentQuery),
    CountView,
}

/// Every place the user's JavaScript can stand in, by name.
fn queries(words: &str) -> Vec<(&'static str, Asked)> {
    let set = view_stage(words);
    let late = format!("function(n) {{ /* {words} */ while (n > 1000) {{}} return n }}");
    let of_collection = [
        ("$function", pipeline(std::slice::from_ref(&set))),
        (
            "$accumulator",
            pipeline(&[doc! { "$group": { "_id": null, "x": accumulator(words) } }]),
        ),
        (
            "$function in a $facet",
            pipeline(&[doc! { "$facet": { "a": [set] } }]),
        ),
        (
            "$function in a filter",
            find(doc! { "$expr": { "$eq": [function(endless(words), "$n"), 1] } }),
        ),
        ("$where", find(doc! { "$where": endless(words) })),
        (
            "$function of a later batch",
            pipeline(&[doc! { "$set": { "x": function(late, "$n") } }]),
        ),
    ];
    let of_view = [
        ("a view", DocumentQuery::default()),
        ("a filter on a view", find(doc! { "x": 1 })),
        (
            "a pipeline on a view",
            pipeline(&[doc! { "$sort": { "x": 1 } }]),
        ),
    ];
    let of_collection = of_collection.map(|(what, query)| (what, Asked::Read(query)));
    let of_view = of_view.map(|(what, query)| (what, Asked::ReadView(query)));
    let mut all: Vec<_> = of_collection.into_iter().chain(of_view).collect();
    all.push(("a view counted", Asked::CountView));
    all
}

fn view_stage(words: &str) -> Document {
    doc! { "$set": { "x": function(endless(words), "$n") } }
}

type Read = JoinHandle<(Box<dyn DocumentSession>, Result<()>)>;

/// Asks in the background, until the server is seen running it.
async fn start(
    mut session: Box<dyn DocumentSession>,
    admin: &mut Admin,
    name: &CollectionName,
    asked: Asked,
    words: &str,
) -> Read {
    let over = match asked {
        Asked::Read(_) => name.clone(),
        _ => {
            let view = doc! {
                "create": words, "viewOn": &name.collection, "pipeline": [view_stage(words)],
            };
            admin.run(DATABASE, view).await;
            let view = CollectionName::new(DATABASE, words);
            // As every caller does before it reads.
            assert!(session.indexes(&view).await.unwrap().is_empty());
            view
        }
    };
    let read = tokio::spawn(async move {
        let result = match &asked {
            Asked::Read(query) | Asked::ReadView(query) => {
                read_all(&mut *session, &over, query).await.map(|_| ())
            }
            Asked::CountView => session.about(&over).await.map(|_| ()),
        };
        (session, result)
    });
    let start = Instant::now();
    let mut seen = 0;
    // A batch that ends quickly is seen now and then; one that does not end, every time.
    while seen < 3 {
        seen = match admin.running(words).await.is_empty() {
            true => 0,
            false => seen + 1,
        };
        assert!(start.elapsed() < Duration::from_secs(5), "it never ran");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    read
}

/// How long the server goes on with it from now: `None` when it still did after 3 s, and then it is
/// stopped here.
async fn gone(admin: &mut Admin, words: &str) -> Option<Duration> {
    let start = Instant::now();
    loop {
        let left = admin.running(words).await;
        if left.is_empty() {
            return Some(start.elapsed());
        }
        if start.elapsed() > Duration::from_secs(3) {
            for id in left.iter().filter_map(|op| op.get("opid")) {
                let stop = doc! { "killOp": 1, "op": id.clone() };
                admin.run("admin", stop).await;
            }
            return None;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// As a user with no right but to read, who runs one more all the while.
pub async fn a_cancel_stops_javascript(server: Server, collection: &str) {
    let mut admin = server.admin("root").await;
    let documents = (0..3_000).map(|n| doc! { "_id": n, "n": n });
    admin.fill(collection, documents.collect()).await;
    let name = CollectionName::new(DATABASE, collection);
    let reader = server.config("qd_read");
    let marker = |at: &str| format!("{collection}_{}_{at}_", std::process::id());

    let other = connect(&reader).await.unwrap();
    let cancel_other = other.canceller();
    let others = marker("other");
    let query = queries(&others).swap_remove(0).1;
    let other = start(other, &mut admin, &name, query, &others).await;

    let mut session = connect(&reader).await.unwrap();
    let mut went_on = Vec::new();
    for at in 0..queries("").len() {
        let words = marker(&at.to_string());
        let (what, query) = queries(&words).swap_remove(at);
        let canceller = session.canceller();
        let read = start(session, &mut admin, &name, query, &words).await;
        let cancelled = Instant::now();
        canceller.cancel().await.unwrap();
        let result;
        (session, result) = read.await.unwrap();
        let answered = cancelled.elapsed();
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert!(answered < Duration::from_secs(1), "{what}: {answered:?}");
        let gone = gone(&mut admin, &words).await;
        println!("{what}: answered after {answered:?}, then gone after {gone:?}");
        if gone.is_none() {
            went_on.push(what);
        }
        admin.drop(&words).await;
        assert_eq!(session.about(&name).await.unwrap(), 3_000);
        assert_eq!(admin.running(&others).await.len(), 1, "after {what}");
    }

    cancel_other.cancel().await.unwrap();
    let (_, result) = other.await.unwrap();
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    if gone(&mut admin, &others).await.is_none() {
        went_on.push("the other");
    }
    admin.drop(collection).await;
    assert!(went_on.is_empty(), "still running: {went_on:?}");
}
