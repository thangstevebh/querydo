//! The driver against servers that record every command: only those of the closed list go out,
//! whatever is called, and a connection survives what servers do.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use bson::{Document, doc};
use common::dns::{Zone, dns};
use common::fake::{
    ALLOWED, Fake, Login, Reply, Seen, Shop, fake, is_look, list, message, number_of, only_reads,
    refused, shop,
};
use common::{Names, find, pipeline, read_all, sorted};
use qd_core::{
    CollectionName, ConnectErrorKind, ConnectionConfig, DocumentQuery, DocumentRead, Error, Result,
    StageProblemKind, TlsMode,
};
use qd_driver::{Direct, DocumentDriver, DocumentSession, Paths};
use qd_driver_mongodb::MongoDbDriver;

const PASSWORD: &str = "never-shown";

fn config(url: &str) -> ConnectionConfig {
    ConnectionConfig::from_url(url).unwrap().0
}

async fn open(url: &str, paths: Arc<dyn Paths>) -> Result<Box<dyn DocumentSession>> {
    let (config, secret) = ConnectionConfig::from_url(url).unwrap();
    MongoDbDriver::default()
        .connect(&config, secret.as_ref(), paths)
        .await
}

async fn connect(fake: &Fake) -> Box<dyn DocumentSession> {
    open(&fake.url(), Arc::new(Direct)).await.unwrap()
}

fn failure<T>(result: Result<T>) -> Error {
    match result {
        Err(error) => error,
        Ok(_) => panic!("no error"),
    }
}

fn orders() -> CollectionName {
    CollectionName::new("shop", "orders")
}

fn numbers(documents: &[Document]) -> Vec<i64> {
    documents
        .iter()
        .map(|it| it.get_i64("n").unwrap())
        .collect()
}

fn with_login(mut shop: Shop) -> Shop {
    shop.login = Some(Login::new("ann", PASSWORD));
    shop
}

#[tokio::test]
async fn every_call_sends_only_the_commands_of_the_list() {
    let (fake, _) = shop(with_login(Shop::new(2_500))).await;
    let url = fake
        .url()
        .replacen("127", &format!("ann:{PASSWORD}@127"), 1);
    let mut session = open(&url, Arc::new(Direct)).await.unwrap();
    let server = session.server();
    assert_eq!(
        (server.product.as_str(), server.version.as_str()),
        ("MongoDB", "9.0.9")
    );
    assert_eq!(session.databases().await.unwrap(), ["Zoo", "admin", "shop"]);
    let collections = session.collections("shop").await.unwrap();
    assert_eq!(collections[0].name, "orders");
    let name = orders();
    let indexes = session.indexes(&name).await.unwrap();
    assert_eq!(indexes.len(), 2);

    let all = read_all(&mut *session, &name, &DocumentQuery::default()).await;
    assert_eq!(numbers(&all.unwrap()), (1..=2_500).collect::<Vec<_>>());
    let order = sorted(
        doc! { "n": { "$gt": 0 } },
        &[(&["n"], true), (&["a", "b"], false)],
    );
    read_all(&mut *session, &name, &order).await.unwrap();
    let every_stage: Vec<_> = qd_driver_mongodb::READ_STAGES
        .iter()
        .map(|stage| doc! { *stage: {} })
        .collect();
    let stages = pipeline(&every_stage);
    read_all(&mut *session, &name, &stages).await.unwrap();
    session.read(&name, &order, 200).await.unwrap();
    assert_eq!(session.next_batch(200).await.unwrap().len(), 200);
    session.end_read().await.unwrap();
    assert_eq!(session.about(&name).await.unwrap(), 2_500);
    session.documents(&name, &[]).await.unwrap();
    for read in [&DocumentRead::default(), &order.read, &stages.read] {
        assert_eq!(session.count(&name, read).await.unwrap(), 2_500);
    }
    let where_ = find(doc! { "$where": "this.n > 1" });
    session.count(&name, &where_.read).await.unwrap();
    for query in [&order, &stages] {
        let plan = session.plan(&name, query).await.unwrap();
        assert_eq!(plan.indexes, ["n_1"]);
        session.check("shop", &query.read).await.unwrap();
    }
    session.building(&name).await.unwrap();
    assert!(session.uses(&name).await.unwrap().unwrap().last);
    session.canceller().cancel().await.unwrap();
    session.close().await.unwrap();

    // Two are left. One logs in with the certificate TLS has shown.
    let mut certificate = config(&fake.url());
    certificate.tls.mode = Some(TlsMode::Disable);
    certificate.tls.client_cert = Some("/client.pem".into());
    let _ = MongoDbDriver::default()
        .connect(&certificate, None, Arc::new(Direct))
        .await;
    // The other stops JavaScript that a cancel finds running.
    let stopped = cancel_javascript(with_login(Shop::new(3).of_process(1)), |_| None).await;

    let mut seen = fake.seen();
    seen.extend(stopped.fake.seen());
    let allowed: BTreeSet<_> = ALLOWED.iter().map(|(name, _)| (*name).to_owned()).collect();
    assert_eq!(only_reads(&seen), allowed);
    let sent = format!("{seen:?}");
    assert!(!sent.contains(PASSWORD));
}

#[tokio::test]
async fn a_stage_that_does_not_read_is_never_sent() {
    let (fake, _) = shop(Shop::new(3)).await;
    let mut session = connect(&fake).await;
    let before = fake.seen().len();
    let name = orders();
    for (stages, at, writes) in [
        (vec![doc! { "$out": "x" }], "0", true),
        (
            vec![doc! { "$match": {} }, doc! { "$merge": "x" }],
            "1",
            true,
        ),
        (
            vec![doc! { "$facet": { "a": [{ "$count": "n" }, { "$out": "x" }] } }],
            "0.$facet.a.1",
            true,
        ),
        (vec![doc! { "$changeStream": {} }], "0", false),
        (vec![doc! { "$delete": {} }], "0", false),
        (vec![doc! { "$currentOp": {} }], "0", false),
    ] {
        let query = pipeline(&stages);
        for error in [
            failure(session.read(&name, &query, 10).await.map(|_| ())),
            failure(session.count(&name, &query.read).await),
            failure(session.plan(&name, &query).await),
        ] {
            let Error::Stage(problem) = error else {
                panic!("{error}");
            };
            assert_eq!(problem.path.join("."), at);
            let is_write = matches!(problem.kind, StageProblemKind::Writes(_));
            assert_eq!(is_write, writes, "{problem}");
        }
    }
    assert_eq!(fake.seen().len(), before);
}

#[tokio::test]
async fn batches_end_with_the_result_or_the_limit() {
    let (fake, shop) = shop(Shop::new(2_500)).await;
    let mut session = connect(&fake).await;
    let name = orders();
    for (limit, sent) in [
        (None, vec!["find", "getMore", "getMore", "getMore"]),
        (Some(0), vec![]),
        (Some(150), vec!["find"]),
        (Some(200), vec!["find"]),
        (Some(1_300), vec!["find", "getMore", "getMore"]),
    ] {
        let before = fake.commands().len();
        let query = DocumentQuery {
            limit,
            ..DocumentQuery::default()
        };
        let read = read_all(&mut *session, &name, &query).await.unwrap();
        assert_eq!(read.len() as u64, limit.unwrap_or(2_500), "{limit:?}");
        assert_eq!(fake.commands()[before..], sent, "{limit:?}");
        assert_eq!(shop.lock().unwrap().open_cursors(), 0, "{limit:?}");
    }
    // The server knows no limit of a pipeline, so the rest is dropped.
    let before = fake.commands().len();
    let query = DocumentQuery {
        limit: Some(1_300),
        ..pipeline(&[doc! { "$match": {} }])
    };
    let read = read_all(&mut *session, &name, &query).await.unwrap();
    assert_eq!(numbers(&read), (1..=1_300).collect::<Vec<_>>());
    assert_eq!(
        fake.commands()[before..],
        ["aggregate", "getMore", "getMore", "killCursors"]
    );
    assert_eq!(shop.lock().unwrap().open_cursors(), 0);
}

#[tokio::test]
async fn a_reader_asks_for_more_only_when_it_has_none_left() {
    let (fake, _) = shop(Shop::new(2_500)).await;
    let mut session = connect(&fake).await;
    let name = orders();
    let query = DocumentQuery::default();
    session.read(&name, &query, 200).await.unwrap();
    let mut sizes = Vec::new();
    for max in [50, 150, 0, 1_000, 5_000] {
        let batch = session.next_batch(max).await.unwrap();
        sizes.push((batch.len(), session.is_read_out()));
    }
    let more = [50, 150, 1, 1_000].map(|size| (size, false));
    assert_eq!(sizes, [&more[..], &[(1_299, true)]].concat());
    assert!(session.next_batch(10).await.unwrap().is_empty());
    assert_eq!(fake.commands(), ["find", "getMore", "getMore", "getMore"]);
}

#[tokio::test]
async fn a_server_may_answer_with_nothing_and_go_on_looking() {
    let mut shop = Shop::new(0);
    let mut asked = 0;
    let fake = fake(move |seen| match seen.name() {
        "find" => {
            doc! { "cursor": { "firstBatch": [], "id": 7_i64, "ns": "shop.orders" }, "ok": 1 }
                .into()
        }
        "getMore" => {
            asked += 1;
            let (batch, id) = match asked {
                3 => (vec![doc! { "n": 1_i64 }], 0_i64),
                _ => (Vec::new(), 7),
            };
            doc! { "cursor": { "nextBatch": batch, "id": id, "ns": "shop.orders" }, "ok": 1 }.into()
        }
        _ => shop.answer(seen),
    })
    .await;
    let mut session = connect(&fake).await;
    let read = read_all(&mut *session, &orders(), &DocumentQuery::default()).await;
    assert_eq!(numbers(&read.unwrap()), [1]);
}

#[tokio::test]
async fn long_lists_come_in_batches_and_a_user_with_few_rights_sees_names() {
    let mut shop = Shop::new(0);
    let fake = fake(move |seen| match seen.name() {
        "listCollections" if !seen.command.contains_key("nameOnly") => refused(
            13,
            "Unauthorized",
            "not authorized on shop to execute command",
        ),
        "listCollections" => doc! {
            "cursor": {
                "firstBatch": [{ "name": "z", "type": "view" }], "id": 5_i64,
                "ns": "shop.$cmd.listCollections",
            },
            "ok": 1,
        }
        .into(),
        "getMore" => {
            let name = seen.command.get_str("collection").unwrap();
            assert_eq!(name, "$cmd.listCollections");
            assert_eq!(seen.command.get_str("$db").unwrap(), "shop");
            doc! { "cursor": { "nextBatch": [{ "name": "a" }], "id": 0_i64, "ns": "" }, "ok": 1 }
                .into()
        }
        "listIndexes" => refused(166, "CommandNotSupportedOnView", "Namespace is a view"),
        _ => shop.answer(seen),
    })
    .await;
    let mut session = connect(&fake).await;
    let found = session.collections("shop").await.unwrap();
    let names: Vec<_> = found.iter().map(|it| it.name.as_str()).collect();
    assert_eq!(names, ["a", "z"]);
    let last = fake.seen();
    let list = &last[last.len() - 2].command;
    assert!(list.get_bool("authorizedCollections").unwrap());
    let view = CollectionName::new("shop", "z");
    assert!(session.indexes(&view).await.unwrap().is_empty());
}

/// What the reader is told, and what the server hears afterwards.
#[tokio::test]
async fn a_result_the_server_dropped_says_so_and_is_not_asked_for_again() {
    for (code, message, expected) in [
        (43, "cursor id 101 not found", Error::ResultDropped),
        (
            175,
            "collection dropped. UUID 1a2b",
            Error::NoSuchCollection("orders".into()),
        ),
    ] {
        let mut shop = Shop::new(2_500);
        let fake = fake(move |seen| match seen.name() {
            "getMore" => refused(code, "Gone", message),
            _ => shop.answer(seen),
        })
        .await;
        let mut session = connect(&fake).await;
        let name = orders();
        let query = DocumentQuery::default();
        session.read(&name, &query, 200).await.unwrap();
        assert_eq!(session.next_batch(200).await.unwrap().len(), 200);
        let error = failure(session.next_batch(200).await);
        assert_eq!(error.to_string(), expected.to_string());
        session.end_read().await.unwrap();
        assert_eq!(session.about(&name).await.unwrap(), 2_500);
        assert_eq!(fake.commands(), ["find", "getMore", "count"]);
    }
}

#[tokio::test]
async fn a_result_stays_open_until_the_next_one_or_the_end_of_the_session() {
    let (fake, shop) = shop(Shop::new(2_500)).await;
    let mut session = connect(&fake).await;
    let name = orders();
    let query = DocumentQuery::default();
    session.read(&name, &query, 200).await.unwrap();
    session.about(&name).await.unwrap();
    session.plan(&name, &query).await.unwrap();
    assert_eq!(session.next_batch(200).await.unwrap().len(), 200);
    session.count(&name, &query.read).await.unwrap();
    assert_eq!(session.next_batch(300).await.unwrap().len(), 300);
    let between = ["count", "explain", "aggregate", "getMore"];
    assert_eq!(fake.commands()[1..], between);

    session.read(&name, &query, 200).await.unwrap();
    assert_eq!(fake.commands()[5..], ["killCursors", "find"]);
    assert_eq!(shop.lock().unwrap().open_cursors(), 1);
    session.close().await.unwrap();
    assert_eq!(shop.lock().unwrap().open_cursors(), 0);
}

#[tokio::test]
async fn a_result_goes_on_after_another_command_was_cancelled() {
    let mut shop = Shop::new(2_500);
    let mut hangs = true;
    let fake = fake(move |seen| match seen.name() {
        "aggregate" if std::mem::take(&mut hangs) => Reply::Hang,
        _ => shop.answer(seen),
    })
    .await;
    let mut session = connect(&fake).await;
    let canceller = session.canceller();
    let name = orders();
    let query = DocumentQuery::default();
    session.read(&name, &query, 200).await.unwrap();
    let everything = DocumentRead::Pipeline(Vec::new());
    let (counted, ()) = tokio::join!(session.count(&name, &everything), async {
        while !fake.commands().contains(&"aggregate".to_owned()) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        canceller.cancel().await.unwrap();
    });
    assert!(matches!(counted, Err(Error::Cancelled)));
    assert_eq!(session.next_batch(200).await.unwrap().len(), 200);
    assert_eq!(session.next_batch(200).await.unwrap().len(), 200);
}

struct Stopped {
    fake: Fake,
    session: Box<dyn DocumentSession>,
    /// From the cancel to its answer.
    after: Duration,
}

/// Cancels a pipeline with a function while the server runs it. `other` may answer in place of
/// `shop` from then on.
async fn cancel_javascript<F>(mut shop: Shop, mut other: F) -> Stopped
where
    F: FnMut(&Seen) -> Option<Reply> + Send + 'static,
{
    let needs_login = shop.login.is_some();
    let mut hangs = true;
    let fake = fake(move |seen| {
        if hangs {
            hangs = seen.name() != "aggregate";
            return if hangs {
                shop.answer(seen)
            } else {
                Reply::Hang
            };
        }
        other(seen).unwrap_or_else(|| shop.answer(seen))
    })
    .await;
    let url = match needs_login {
        true => fake
            .url()
            .replacen("127", &format!("ann:{PASSWORD}@127"), 1),
        false => fake.url(),
    };
    let url = format!("{url}/?connect_timeout=1");
    let mut session = open(&url, Arc::new(Direct)).await.unwrap();
    let canceller = session.canceller();
    let function = doc! { "$function": { "body": "function() {}", "args": [], "lang": "js" } };
    let query = pipeline(&[doc! { "$set": { "a": function } }]);
    let name = orders();
    let (read, cancelled) = tokio::join!(session.read(&name, &query, 200), async {
        while fake.commands().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let cancelled = Instant::now();
        canceller.cancel().await.unwrap();
        cancelled
    });
    let after = cancelled.elapsed();
    assert!(matches!(read, Err(Error::Cancelled)), "{read:?}");
    Stopped {
        fake,
        session,
        after,
    }
}

#[tokio::test]
async fn a_cancel_of_javascript_stops_the_command_of_that_connection() {
    for login in [false, true] {
        let shop = Shop::new(3).of_process(1);
        let shop = if login { with_login(shop) } else { shop };
        let mut stopped = cancel_javascript(shop, |_| None).await;
        let sent = stopped.fake.commands();
        assert_eq!(sent, ["aggregate", "aggregate", "killOp"]);
        let seen = stopped.fake.seen();
        let [.., look, kill] = &seen[..] else {
            panic!("{seen:?}");
        };
        assert!(is_look(&look.command), "{}", look.command);
        let looked = look.command.to_string();
        let number = format!(r#""connectionId": {} "#, number_of(0));
        assert!(looked.contains(&number), "{looked}");
        assert_eq!(kill.command.get_i64("op").unwrap(), 4_321);
        assert_eq!((look.connection, kill.connection), (1, 1));

        // The next command goes over a connection of its own, and not over the one that stopped.
        assert_eq!(stopped.session.about(&orders()).await.unwrap(), 3);
        assert_eq!(stopped.fake.seen().last().unwrap().connection, 2);
    }
}

/// The command that reads a view does not show what the view itself runs.
#[tokio::test]
async fn a_cancel_of_a_view_looks_for_what_goes_on() {
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Learned {
        FromIndexes,
        FromCollections,
        NoLonger,
        Never,
    }
    for learned in [
        Learned::FromIndexes,
        Learned::FromCollections,
        Learned::NoLonger,
        Learned::Never,
    ] {
        let mut shop = Shop::new(2_500).of_process(1);
        let mut lists = 0;
        let fake = fake(move |seen| match seen.name() {
            "listIndexes" if learned != Learned::Never => {
                refused(166, "CommandNotSupportedOnView", "it is a view")
            }
            "listCollections" => {
                lists += 1;
                let kind = match learned {
                    Learned::NoLonger if lists == 2 => "collection",
                    _ => "view",
                };
                let entry = doc! { "name": "orders", "type": kind, "options": {} };
                list("shop.$cmd.listCollections", vec![entry])
            }
            "getMore" => Reply::Hang,
            _ => shop.answer(seen),
        })
        .await;
        let mut session = connect(&fake).await;
        let name = orders();
        match learned {
            Learned::FromIndexes | Learned::Never => {
                session.indexes(&name).await.unwrap();
            }
            Learned::FromCollections => {
                session.collections("shop").await.unwrap();
            }
            Learned::NoLonger => {
                session.collections("shop").await.unwrap();
                session.collections("shop").await.unwrap();
            }
        }
        session
            .read(&name, &DocumentQuery::default(), 200)
            .await
            .unwrap();
        session.next_batch(200).await.unwrap();
        let canceller = session.canceller();
        let (more, ()) = tokio::join!(session.next_batch(200), async {
            while fake.last().keys().next().unwrap() != "getMore" {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            canceller.cancel().await.unwrap();
        });
        assert!(matches!(more, Err(Error::Cancelled)), "{more:?}");
        let looked = fake.seen().iter().any(|seen| is_look(&seen.command));
        let is_view = matches!(learned, Learned::FromIndexes | Learned::FromCollections);
        assert_eq!(looked, is_view, "{learned:?}");
    }
}

/// A proxy may lead to another server, where the same number is of somebody else's connection.
#[tokio::test]
async fn a_cancel_stops_nothing_on_another_server_or_on_one_it_cannot_tell() {
    let other = |seen: &Seen| {
        (seen.name() == "hello").then(|| with_login(Shop::new(3).of_process(2)).answer(seen))
    };
    let stopped = cancel_javascript(with_login(Shop::new(3).of_process(1)), other).await;
    let seen = stopped.fake.seen();
    let last = seen.last().unwrap();
    assert_eq!((last.name(), last.connection), ("hello", 1), "no login");

    let stopped = cancel_javascript(Shop::new(3), |_| None).await;
    let seen = stopped.fake.seen();
    assert_eq!(seen.last().unwrap().connection, 0);
}

#[tokio::test]
async fn a_cancel_stops_only_what_the_server_itself_is_running() {
    // As a `mongos` names the commands of the servers behind it.
    let shard = |seen: &Seen| {
        is_look(&seen.command)
            .then(|| list("admin.$cmd.aggregate", vec![doc! { "opid": "shard1:4321" }]))
    };
    let stopped = cancel_javascript(Shop::new(3).of_process(1), shard).await;
    assert_eq!(stopped.fake.commands(), ["aggregate", "aggregate"]);

    // It has ended by itself.
    let nothing =
        |seen: &Seen| is_look(&seen.command).then(|| list("admin.$cmd.aggregate", Vec::new()));
    let stopped = cancel_javascript(Shop::new(3).of_process(1), nothing).await;
    assert_eq!(stopped.fake.commands(), ["aggregate", "aggregate"]);
}

#[tokio::test]
async fn a_cancel_of_javascript_waits_for_no_server_that_fails() {
    let refuses =
        |seen: &Seen| is_look(&seen.command).then(|| refused(13, "Unauthorized", "not allowed"));
    let mut stopped = cancel_javascript(Shop::new(3).of_process(1), refuses).await;
    assert_eq!(stopped.session.about(&orders()).await.unwrap(), 3);

    let closes = |seen: &Seen| (seen.connection == 1).then_some(Reply::Close);
    let mut stopped = cancel_javascript(Shop::new(3).of_process(1), closes).await;
    assert!(stopped.after < Duration::from_millis(500));
    assert_eq!(stopped.session.about(&orders()).await.unwrap(), 3);

    // No longer than it waits for a connection.
    let silent = |seen: &Seen| (seen.connection == 1).then_some(Reply::Hang);
    let mut stopped = cancel_javascript(Shop::new(3).of_process(1), silent).await;
    let after = stopped.after;
    assert!(
        after >= Duration::from_millis(900) && after < Duration::from_secs(2),
        "{after:?}"
    );
    assert_eq!(stopped.session.about(&orders()).await.unwrap(), 3);
}

#[tokio::test]
async fn a_cancel_closes_the_connection_and_the_next_command_opens_another() {
    let mut shop = Shop::new(2_500).of_process(1);
    let mut hangs = true;
    let fake = fake(move |seen| match seen.name() {
        "getMore" if std::mem::take(&mut hangs) => Reply::Hang,
        _ => shop.answer(seen),
    })
    .await;
    let mut session = connect(&fake).await;
    let name = orders();
    let canceller = session.canceller();
    canceller.cancel().await.unwrap();
    let query = DocumentQuery::default();
    session.read(&name, &query, 200).await.unwrap();
    session.next_batch(200).await.unwrap();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        canceller.cancel().await.unwrap();
    });
    let start = Instant::now();
    assert!(matches!(
        failure(session.next_batch(200).await),
        Error::Cancelled
    ));
    assert!(start.elapsed() < Duration::from_secs(1));
    session.end_read().await.unwrap();
    for _ in 0..100 {
        if fake.closed.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(fake.closed.load(Ordering::SeqCst), 1);
    assert_eq!(session.about(&name).await.unwrap(), 2_500);
    assert_eq!(fake.commands(), ["find", "getMore", "killCursors", "count"]);
    let seen = fake.seen();
    assert_eq!(seen.last().unwrap().connection, 1);
}

#[tokio::test]
async fn dropping_a_call_half_way_closes_the_connection_too() {
    let mut shop = Shop::new(3);
    let mut hangs = true;
    let fake = fake(move |seen| match seen.name() {
        "count" if std::mem::take(&mut hangs) => Reply::Hang,
        _ => shop.answer(seen),
    })
    .await;
    let mut session = connect(&fake).await;
    let name = orders();
    let waited = tokio::time::timeout(Duration::from_millis(100), session.about(&name)).await;
    assert!(waited.is_err());
    assert_eq!(session.about(&name).await.unwrap(), 3);
}

#[tokio::test]
async fn a_connection_closed_while_it_waited_is_opened_again() {
    let mut shop = Shop::new(2_500);
    let fake = fake(move |seen| match shop.answer(seen) {
        Reply::Document(answer) if matches!(seen.name(), "find" | "getMore" | "count") => {
            Reply::Last(answer)
        }
        other => other,
    })
    .await;
    let mut session = connect(&fake).await;
    // A cursor outlives its connection, so a result goes on over a new one.
    let read = read_all(&mut *session, &orders(), &DocumentQuery::default()).await;
    assert_eq!(numbers(&read.unwrap()), (1..=2_500).collect::<Vec<_>>());
    session.about(&orders()).await.unwrap();
    session.about(&orders()).await.unwrap();
    let last = fake.seen().last().unwrap().connection;
    assert_eq!(last, 5);
}

#[tokio::test]
async fn a_server_that_is_gone_is_an_error_and_not_a_loop() {
    let mut shop = Shop::new(3);
    let fake = fake(move |seen| match seen.name() {
        "find" => Reply::Close,
        _ => shop.answer(seen),
    })
    .await;
    let mut session = connect(&fake).await;
    let error = failure(read_all(&mut *session, &orders(), &DocumentQuery::default()).await);
    let Error::ConnectionLost { message } = error else {
        panic!("{error}");
    };
    assert_eq!(message, "the server closed the connection");
    assert_eq!(fake.commands(), ["find", "find"]);
    assert_eq!(session.about(&orders()).await.unwrap(), 3);
}

fn secondary(names: &str) -> Shop {
    let mut shop = Shop::new(3);
    shop.hello = doc! {
        "isWritablePrimary": false, "secondary": true, "setName": "qd",
        "me": "db1.internal:27017", "primary": names,
    };
    shop
}

fn primary() -> Shop {
    let mut shop = Shop::new(3);
    let me = "db2.internal:27017";
    shop.hello = doc! { "setName": "qd", "me": me, "primary": me };
    shop
}

#[tokio::test]
async fn a_secondary_leads_to_the_primary_by_the_way_the_engine_knows() {
    let (first, _) = shop(secondary("db2.internal:27017")).await;
    let (second, _) = shop(primary()).await;
    let names = Names::new([("db2.internal", second.port)]);
    let mut session = open(&first.url(), names.clone()).await.unwrap();
    session.about(&orders()).await.unwrap();
    assert_eq!(first.seen().len(), 1);
    assert_eq!(second.commands(), ["count"]);
    assert!(!second.last().contains_key("$readPreference"));
    let asked = names.asked.lock().unwrap().clone();
    assert_eq!(
        asked,
        [
            format!("127.0.0.1:{}", first.port),
            "db2.internal:27017".into()
        ]
    );
}

#[tokio::test]
async fn a_primary_out_of_reach_is_named_and_the_server_itself_can_be_read() {
    let (fake, _) = shop(secondary("db2.internal:27017")).await;
    let names = Names::new([]);
    let error = failure(open(&fake.url(), names.clone()).await);
    assert_eq!(
        error.to_string(),
        "cannot connect: the server named db2.internal:27017 as the primary, and that address \
         cannot be reached from here (no address found)"
    );
    let direct = format!("{}/?directConnection=true", fake.url());
    let mut session = open(&direct, names).await.unwrap();
    session.about(&orders()).await.unwrap();
    let last = fake.last();
    let preference = last.get_document("$readPreference").unwrap();
    assert_eq!(*preference, doc! { "mode": "primaryPreferred" });
}

#[tokio::test]
async fn servers_of_one_address_are_tried_at_once() {
    let (second, _) = shop(secondary("db2.internal:27017")).await;
    let (third, _) = shop(primary()).await;
    // The way to the named primary is not known, and it is one of the servers written.
    let names = Names::new([("db1", second.port), ("db3", third.port)]);
    let mut session = open("mongodb://gone,db1,db3", names.clone()).await.unwrap();
    session.about(&orders()).await.unwrap();
    assert_eq!(third.commands(), ["count"]);

    let error = failure(open("mongodb://gone,gone2", names.clone()).await);
    assert_eq!(
        error.to_string(),
        "network error: cannot reach gone:27017: no address found"
    );
    let error = failure(open("mongodb://gone,db1/?replicaSet=other", names).await);
    assert_eq!(
        error.to_string(),
        "cannot connect: the server at db1:27017 is in the replica set `qd`, not `other`"
    );
}

#[tokio::test]
async fn a_set_without_a_primary_says_what_to_do() {
    let mut alone = secondary("");
    alone.hello.remove("primary");
    let (fake, _) = shop(alone).await;
    let error = failure(open(&fake.url(), Arc::new(Direct)).await);
    assert!(
        error.to_string().ends_with("connect to this server only"),
        "{error}"
    );
    let (single, _) = shop(Shop::new(1)).await;
    let error = failure(
        open(
            &format!("{}/?replicaSet=qd", single.url()),
            Arc::new(Direct),
        )
        .await,
    );
    assert!(
        error.to_string().contains("is in no replica set"),
        "{error}"
    );
}

#[tokio::test]
async fn secondaries_that_name_each_other_end_somewhere() {
    let (first, _) = shop(secondary("db2.internal:27017")).await;
    let (second, _) = shop(secondary("db1.internal:27017")).await;
    let names = Names::new([("db1.internal", first.port), ("db2.internal", second.port)]);
    let error = failure(open(&first.url(), names).await);
    assert!(
        error
            .to_string()
            .contains("none of the servers reached is the primary"),
        "{error}"
    );
}

#[tokio::test]
async fn a_primary_that_steps_down_is_left_for_the_new_one() {
    let (second, _) = shop(primary()).await;
    let mut before = primary();
    let mut after = secondary("db2.internal:27017");
    let mut down = false;
    let first = fake(move |seen| match seen.name() {
        "count" => {
            down = true;
            refused(10107, "NotWritablePrimary", "not primary")
        }
        _ if down => after.answer(seen),
        _ => before.answer(seen),
    })
    .await;
    let names = Names::new([("db2.internal", second.port)]);
    let mut session = open(&first.url(), names).await.unwrap();
    assert_eq!(session.about(&orders()).await.unwrap(), 3);
    assert_eq!(first.commands(), ["count"]);
    assert_eq!(second.commands(), ["count"]);
}

#[tokio::test]
async fn servers_too_old_say_their_version() {
    for (wire, said) in [
        (
            8,
            "this server runs MongoDB 4.2; querydo needs 4.4 or newer",
        ),
        (
            6,
            "this server runs MongoDB 3.6; querydo needs 4.4 or newer",
        ),
        (
            2,
            "this server runs MongoDB older than 3.6; querydo needs 4.4 or newer",
        ),
    ] {
        let mut old = Shop::new(1);
        old.wire = wire;
        let (fake, _) = shop(old).await;
        let error = failure(open(&fake.url(), Arc::new(Direct)).await);
        assert_eq!(error.to_string(), format!("cannot connect: {said}"));
    }
    let fake = fake(|_| refused(59, "CommandNotFound", "no such command: 'hello'")).await;
    let error = failure(open(&fake.url(), Arc::new(Direct)).await);
    assert_eq!(
        error.to_string(),
        "cannot connect: this server runs a MongoDB older than 4.4.2; querydo needs 4.4.2 or newer"
    );
}

#[tokio::test]
async fn the_version_comes_from_the_release_when_the_server_does_not_say() {
    for (wire, version, disk) in [(9, "4.4", true), (13, "5.0", true), (28, "8.3", false)] {
        let mut shop = Shop::new(1);
        shop.wire = wire;
        let fake = fake(move |seen| match seen.name() {
            "explain" => refused(8000, "AtlasError", "not allowed in this tier"),
            _ => shop.answer(seen),
        })
        .await;
        let mut session = connect(&fake).await;
        assert_eq!(session.server().version, version);
        read_all(&mut *session, &orders(), &find(doc! {}))
            .await
            .unwrap();
        assert_eq!(fake.last().get_bool("allowDiskUse").is_ok(), disk);
        only_reads(&fake.seen());
    }
}

#[tokio::test]
async fn logins_that_fail_say_why() {
    let login = |url: String| async move { open(&url, Arc::new(Direct)).await.map(|_| ()) };
    let (fake, _) = shop(with_login(Shop::new(1))).await;
    let at = |user: &str| fake.url().replace("//", &format!("//{user}@"));
    login(at(&format!("ann:{PASSWORD}"))).await.unwrap();
    for (url, said) in [
        (
            at("ann:wrong"),
            "the server did not accept this user and password; the user may have been created in \
             a database other than admin",
        ),
        (
            format!("{}/?authSource=shop", at(&format!("ann:{PASSWORD}"))),
            "the server did not accept this user and password; the user may have been created in \
             a database other than shop",
        ),
        (fake.url(), "this server needs a user and password"),
    ] {
        let Error::Connect { kind, message } = failure(login(url).await) else {
            panic!("another kind");
        };
        assert_eq!((kind, message.as_str()), (ConnectErrorKind::Auth, said));
    }

    let mut lying = with_login(Shop::new(1));
    lying.login.as_mut().unwrap().lies = true;
    let (fake, _) = shop(lying).await;
    let error = failure(login(fake.url().replace("//", "//ann:x@")).await);
    assert!(
        error.to_string().contains("did not prove that it knows"),
        "{error}"
    );
}

#[tokio::test]
async fn a_server_that_names_no_way_to_log_in_is_asked_twice() {
    for named in [bson::Bson::Null, bson::Bson::Array(Vec::new())] {
        let mut quiet = with_login(Shop::new(1));
        quiet.hello = doc! { "saslSupportedMechs": named };
        let (fake, _) = shop(quiet).await;
        let url = fake.url().replace("//", &format!("//ann:{PASSWORD}@"));
        open(&url, Arc::new(Direct)).await.unwrap();
        let tried: Vec<_> = fake
            .seen()
            .iter()
            .filter_map(|seen| Some(seen.command.get_str("mechanism").ok()?.to_owned()))
            .collect();
        assert_eq!(tried, ["SCRAM-SHA-1", "SCRAM-SHA-256"]);
    }
}

#[tokio::test]
async fn what_is_no_mongodb_is_told_apart() {
    let direct =
        |url: String| async move { failure(open(&url, Arc::new(Direct)).await).to_string() };
    let closing = fake(|_| Reply::Close).await;
    assert_eq!(
        direct(closing.url()).await,
        "cannot connect: the server closed the connection; it may need TLS"
    );
    let web = fake(|_| Reply::Raw(b"HTTP/1.1 400 Bad Request\r\n\r\n".to_vec())).await;
    assert_eq!(
        direct(web.url()).await,
        format!(
            "cannot connect: the server at 127.0.0.1:{} does not answer as MongoDB",
            web.port
        )
    );
    let other = fake(|_| doc! { "ok": 1.0 }.into()).await;
    assert!(
        direct(other.url())
            .await
            .ends_with("does not answer as MongoDB")
    );
    let answers_another = fake(|_| Reply::Raw(message(77, &doc! { "ok": 1 }))).await;
    assert!(
        direct(answers_another.url())
            .await
            .ends_with("does not answer as MongoDB")
    );

    let silent = fake(|_| Reply::Hang).await;
    let start = Instant::now();
    assert_eq!(
        direct(format!("{}/?connect_timeout=1", silent.url())).await,
        format!(
            "network error: cannot reach 127.0.0.1:{}: no answer within 1 s",
            silent.port
        )
    );
    assert!(start.elapsed() < Duration::from_secs(3));

    // It reads the first bytes of TLS as a message of absurd length.
    let plain = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = plain.local_addr().unwrap().port();
    tokio::spawn(async move { while plain.accept().await.is_ok() {} });
    assert_eq!(
        direct(format!("mongodb://127.0.0.1:{port}/?tlsInsecure=true")).await,
        "TLS: the server does not accept TLS connections"
    );
}

#[tokio::test]
async fn an_answer_that_breaks_off_is_a_lost_connection() {
    let mut shop = Shop::new(3);
    let fake = fake(move |seen| match seen.name() {
        "count" => {
            let mut cut = message(0, &doc! { "n": 3 });
            cut.truncate(30);
            Reply::Raw(cut)
        }
        "find" => list("shop.orders", Vec::new()),
        _ => shop.answer(seen),
    })
    .await;
    let mut session = connect(&fake).await;
    let error = failure(session.about(&orders()).await);
    assert!(matches!(error, Error::ConnectionLost { .. }), "{error}");
    assert!(
        read_all(&mut *session, &orders(), &find(doc! {}))
            .await
            .unwrap()
            .is_empty()
    );
}

async fn through_dns(url: &str, zone: Zone, paths: Arc<dyn Paths>) -> (Result<()>, Vec<String>) {
    let server = dns(zone).await;
    let (config, secret) = ConnectionConfig::from_url(url).unwrap();
    let found = MongoDbDriver::with_name_servers(vec![server.addr])
        .connect(&config, secret.as_ref(), paths)
        .await
        .map(|_| ());
    let asked = server.asked.lock().unwrap().clone();
    (found, asked)
}

const CLUSTER: &str = "c0.ab1cd.example.net";
const ONE: (&str, u16) = ("db1.ab1cd.example.net", 27017);

#[tokio::test]
async fn dns_names_the_servers_the_login_database_and_the_set() {
    let mut second = primary();
    let mut login = Login::new("ann", PASSWORD);
    login.database = "people";
    second.login = Some(login);
    let (fake, _) = shop(second).await;
    let two = ("db2.ab1cd.example.net", 27017);
    let names = || Names::new([(two.0, fake.port)]);
    let url = format!("mongodb+srv://ann:{PASSWORD}@{CLUSTER}/?tls=false");
    let zone = Zone::new(CLUSTER, &[ONE, two], &["authSource=people&replicaSet=qd"]);
    let (found, asked) = through_dns(&url, zone.clone(), names()).await;
    found.unwrap();
    let service = format!("SRV _mongodb._tcp.{CLUSTER}");
    let text = format!("TXT {CLUSTER}");
    assert_eq!(asked, [service.clone(), text.clone()]);

    let long = Zone {
        too_long: true,
        ..zone.clone()
    };
    let (found, asked) = through_dns(&url, long, names()).await;
    found.unwrap();
    assert_eq!(
        asked,
        [
            service.clone(),
            format!("{service} tcp"),
            text.clone(),
            format!("{text} tcp")
        ]
    );
    // What the address says itself counts more.
    let said = format!("{url}&authSource=admin");
    let (found, _) = through_dns(&said, zone, names()).await;
    assert!(failure(found).to_string().ends_with("other than admin"));
}

#[tokio::test]
async fn dns_that_does_not_help_is_told_apart() {
    let url = format!("mongodb+srv://{CLUSTER}/?tls=false&connect_timeout=2");
    let options = ["authSource=a", "replicaSet=b"];
    for (zone, said) in [
        (
            Zone::default(),
            format!("network error: DNS has no servers for {CLUSTER}; check the host name"),
        ),
        (
            Zone::new(CLUSTER, &[("db1.evil.example", 27017)], &[]),
            format!(
                "cannot connect: DNS names db1.evil.example as a server of {CLUSTER}, which is \
                 not in the same domain; querydo does not connect there"
            ),
        ),
        (
            Zone::new(CLUSTER, &[ONE], &["tls=false"]),
            "cannot connect: DNS sets the option `tls` for this address, which querydo does not \
             take from there"
                .into(),
        ),
        (
            Zone::new(CLUSTER, &[ONE], &options),
            format!(
                "cannot connect: DNS has 2 records with options for {CLUSTER}, and there may be one"
            ),
        ),
        (
            Zone {
                failing: Some(2),
                ..Zone::default()
            },
            format!(
                "network error: DNS did not say which servers _mongodb._tcp.{CLUSTER} has: error 2"
            ),
        ),
    ] {
        let (found, _) = through_dns(&url, zone, Names::new([])).await;
        assert_eq!(failure(found).to_string(), said);
    }
}

#[tokio::test]
async fn the_next_name_server_is_asked_when_one_cannot_tell() {
    let (fake, _) = shop(Shop::new(1)).await;
    let failing = dns(Zone {
        failing: Some(5),
        ..Zone::default()
    })
    .await;
    let good = dns(Zone::new(CLUSTER, &[ONE], &[])).await;
    let config = config(&format!("mongodb+srv://{CLUSTER}/?tls=false"));
    MongoDbDriver::with_name_servers(vec![failing.addr, good.addr])
        .connect(&config, None, Names::new([(ONE.0, fake.port)]))
        .await
        .unwrap();
    assert_eq!(good.asked.lock().unwrap().len(), 2);
}
