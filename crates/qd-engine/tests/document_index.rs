//! Making and dropping an index, on a server made here that can fail at every step. Time is that
//! of the test, so that waiting takes none.

#[path = "common/documents.rs"]
#[allow(dead_code)]
mod documents;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use documents::{Indexes, Server, Trouble, config, index, open, orders, secrets};
use qd_core::{
    CollectionKind, DocumentBytes, DocumentCollection, DocumentIndex, Error, IndexKey,
    IndexRefusal, KeyOrder, NewDocumentIndex,
};
use qd_engine::{
    AfterLoss, AskedDrop, AskedIndex, DeletedDocument, DocumentEdits, DocumentsHandle, DropError,
    DropPlan, Engine, IndexDone, IndexEnd, IndexError, IndexPlan, IndexReady, IndexRun, IndexStop,
    IndexStopped, Settings,
};

/// A collection with an index on the ids and one more.
fn shop() -> Arc<Server> {
    let mut server = Server::default();
    server.kept.indexes = Indexes::of(&["_id_", "customer_1"]);
    Arc::new(server)
}

fn collection(kind: CollectionKind) -> DocumentCollection {
    DocumentCollection {
        name: "orders".into(),
        kind,
        capped: false,
        raw: DocumentBytes(Vec::new()),
    }
}

fn asked(name: &str) -> AskedIndex {
    AskedIndex {
        name: orders(),
        collection: collection(CollectionKind::Collection),
        server: "shop-dev".into(),
        index: NewDocumentIndex {
            keys: vec![IndexKey {
                path: "status".into(),
                order: KeyOrder::Ascending,
            }],
            name: name.into(),
            ..NewDocumentIndex::default()
        },
    }
}

fn expiring() -> AskedIndex {
    let mut asked = asked("since_1");
    asked.index.expires_after_seconds = Some(3_600);
    asked
}

fn to_drop(name: &str, production: bool) -> AskedDrop {
    AskedDrop {
        name: orders(),
        collection: collection(CollectionKind::Collection),
        server: "shop-dev".into(),
        index: index(name),
        production,
    }
}

async fn plan(handle: &DocumentsHandle, asked: AskedIndex) -> Arc<IndexPlan> {
    handle.prepare_index(asked).await.unwrap()
}

async fn start(handle: &DocumentsHandle) -> IndexRun {
    let plan = plan(handle, asked("status_1")).await;
    handle.create_index(&plan, None).unwrap()
}

async fn ended(run: &IndexRun) -> IndexEnd {
    let end = tokio::time::timeout(Duration::from_secs(600), run.end()).await;
    end.expect("the run came to an end").unwrap()
}

fn stopped(end: IndexEnd) -> IndexStopped {
    *end.expect_err("there is no index")
}

fn done(end: IndexEnd) -> IndexDone {
    end.unwrap_or_else(|stopped| panic!("{stopped}"))
}

async fn after(millis: u64) {
    tokio::time::sleep(Duration::from_millis(millis)).await;
}

fn takes(server: &Server, millis: u64) {
    *server.kept.indexes.takes.lock().unwrap() = Duration::from_millis(millis);
}

/// What would change something on the server.
fn writes(server: &Server) -> Vec<String> {
    let heard = server.heard().into_iter();
    let writes = heard.filter(|it| it.starts_with("w create") || it.starts_with("w drop"));
    writes.collect()
}

async fn read_only(server: &Arc<Server>) -> DocumentsHandle {
    let engine = Engine::new(Vec::new(), Settings::default())
        .with_document_drivers(vec![Box::new(documents::Fake(Arc::clone(server)))]);
    let mut config = config();
    config.read_only = true;
    engine.open_documents(&config, &secrets()).await.unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_plan_says_what_is_sent_and_writes_nothing() {
    let server = shop();
    server.kept.indexes.expired.store(3, Ordering::SeqCst);
    let handle = open(&server).await;
    let plain = plan(&handle, asked("status_1")).await;
    assert_eq!(plain.command(), "orders + index status_1");
    assert_eq!((plain.index(), plain.collection()), ("status_1", &orders()));
    assert_eq!((plain.expired(), plain.name_to_type()), (None, None));
    let old = plan(&handle, expiring()).await;
    assert_eq!(
        (old.expired(), old.name_to_type()),
        (Some(3), Some("orders"))
    );
    server.kept.indexes.expired.store(0, Ordering::SeqCst);
    let young = plan(&handle, expiring()).await;
    assert_eq!((young.expired(), young.name_to_type()), (Some(0), None));
    assert_eq!(writes(&server), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn what_can_have_no_index_says_why() {
    let server = shop();
    let handle = open(&server).await;
    let refused = async |handle: &DocumentsHandle, asked: AskedIndex| {
        handle.prepare_index(asked).await.unwrap_err().to_string()
    };
    server.heard();
    for (kind, why) in [
        (CollectionKind::View { on: None }, "orders is a view"),
        (
            CollectionKind::TimeSeries,
            "orders is a time series collection",
        ),
    ] {
        let of = AskedIndex {
            collection: collection(kind),
            ..asked("status_1")
        };
        let said = refused(&handle, of).await;
        assert_eq!(said, format!("Can't create an index: {why}."));
    }
    assert_eq!(refused(&handle, asked("")).await, "Name this index.");
    assert_eq!(server.heard(), Vec::<String>::new(), "nothing was asked");
    assert_eq!(
        refused(&handle, asked("customer_1")).await,
        "The index was not created: customer_1 is already an index on the same keys. Drop it \
         first, or change the keys."
    );
    server.kept.dropped.store(true, Ordering::SeqCst);
    assert_eq!(
        refused(&handle, asked("status_1")).await,
        "The collection shop.orders no longer exists."
    );
    assert_eq!(writes(&server), Vec::<String>::new());

    let handle = read_only(&server).await;
    assert_eq!(
        refused(&handle, asked("status_1")).await,
        "Can't create an index: this connection is read-only in querydo."
    );
    let drop = handle.prepare_drop(to_drop("customer_1", false));
    assert_eq!(
        drop.unwrap_err().to_string(),
        "Can't drop an index: this connection is read-only in querydo."
    );
    let kind = collection(CollectionKind::Collection);
    let stop = handle.stop_index(&orders(), &kind, "shop-dev", "status_1");
    assert!(matches!(stop.await, Err(DropError::ReadOnly(_))));
    assert_eq!(server.kept.writers.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn an_index_that_deletes_documents_needs_the_name() {
    let server = shop();
    takes(&server, 20);
    server.kept.indexes.expired.store(3, Ordering::SeqCst);
    let handle = open(&server).await;
    let plan = plan(&handle, expiring()).await;
    for typed in [None, Some(""), Some("Orders"), Some("since_1")] {
        let refused = handle.create_index(&plan, typed).err().unwrap();
        assert_eq!(
            refused.to_string(),
            "The index was not created: type orders to go on."
        );
    }
    after(2_000).await;
    assert_eq!(writes(&server), Vec::<String>::new());
    let run = handle.create_index(&plan, Some("orders")).unwrap();
    assert_eq!(done(ended(&run).await).how, IndexReady::Made);
    let again = handle.create_index(&plan, Some("orders")).err().unwrap();
    assert_eq!(again, IndexError::AlreadyRun);
    assert_eq!(writes(&server), ["w create since_1"]);
}

#[tokio::test(start_paused = true)]
async fn documents_that_got_old_since_the_review_are_not_deleted() {
    let server = shop();
    let handle = open(&server).await;
    let plan = plan(&handle, expiring()).await;
    server.kept.indexes.expired.store(1, Ordering::SeqCst);
    let run = handle.create_index(&plan, None).unwrap();
    let end = stopped(ended(&run).await);
    assert_eq!(end.why, IndexStop::Expired(1));
    assert_eq!(
        end.to_string(),
        "The index was not created: 1 document would be deleted by it now, and none when you \
         reviewed it. Review the index again."
    );
    assert_eq!(writes(&server), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn the_grid_goes_on_while_an_index_is_made() {
    let server = shop();
    server.kept.write(7, "old");
    let handle = open(&server).await;
    let run = start(&handle).await;
    let mut progress = run.progress();
    assert_eq!(progress.borrow().percent, None);
    after(100).await;
    for (percent, told) in [(21, 21), (60, 60), (40, 60), (99, 99)] {
        server.kept.indexes.at(percent);
        let there = progress.wait_for(|it| it.percent == Some(told)).await;
        assert!(!there.unwrap().stopping);
        after(1_100).await;
        assert_eq!(progress.borrow().percent, Some(told));
    }
    let building = handle.building(&orders()).await.unwrap();
    assert_eq!(building[0].name, "status_1");

    let edits = DocumentEdits {
        name: orders(),
        collection: collection(CollectionKind::Collection),
        server: "shop-dev".into(),
        filter: None,
        documents: Vec::new(),
        deleted: vec![DeletedDocument {
            row: 0,
            document: DocumentBytes(b"7 old".to_vec()),
        }],
        inserted: Vec::new(),
    };
    let save = handle.prepare_save(edits).unwrap();
    handle.save(Arc::new(save)).await.unwrap();
    assert_eq!(server.kept.has(), Vec::<String>::new());

    assert!(run.elapsed() > Duration::from_secs(4));
    server.kept.indexes.ready();
    let end = done(ended(&run).await);
    assert!(end.elapsed > Duration::from_secs(4));
    assert_eq!(end.told("4.4 s"), "Created status_1 in 4.4 s.");
    assert_eq!(handle.building(&orders()).await.unwrap(), []);
}

#[tokio::test(start_paused = true)]
async fn an_index_is_made_though_nobody_waits_for_it() {
    let server = shop();
    let handle = open(&server).await;
    drop(start(&handle).await);
    drop(handle);
    after(5_000).await;
    server.kept.indexes.ready();
    after(1_000).await;
    assert_eq!(
        server.kept.indexes.names(),
        ["_id_", "customer_1", "status_1"]
    );
    assert_eq!(writes(&server), ["w create status_1"]);
}

#[tokio::test(start_paused = true)]
async fn a_plan_nobody_waits_for_ends() {
    let server = shop();
    let handle = open(&server).await;
    server
        .kept
        .expect([("expired", Trouble::Hangs { done: true })]);
    let look = tokio::spawn(handle.prepare_index(expiring()));
    server.arrived.notified().await;
    look.abort();
    assert!(look.await.unwrap_err().is_cancelled());
    after(10).await;
    // The next one is not held up.
    plan(&handle, expiring()).await;
}

#[tokio::test(start_paused = true)]
async fn a_stop_drops_the_one_being_made_and_no_other() {
    let server = shop();
    let handle = open(&server).await;
    let run = start(&handle).await;
    after(3_000).await;
    run.stop();
    let mut progress = run.progress();
    progress.wait_for(|it| it.stopping).await.unwrap();
    let end = stopped(ended(&run).await);
    assert_eq!(end.why, IndexStop::Stopped);
    assert_eq!(
        end.to_string(),
        "Building status_1 was stopped. No index was created."
    );
    assert_eq!(server.kept.indexes.names(), ["_id_", "customer_1"]);
    assert_eq!(writes(&server), ["w create status_1", "w drop status_1"]);

    // Before anything is sent.
    let plan = plan(&handle, asked("status_1")).await;
    server
        .kept
        .expect([("connect", Trouble::Hangs { done: true })]);
    let run = handle.create_index(&plan, None).unwrap();
    server.arrived.notified().await;
    run.stop();
    assert_eq!(stopped(ended(&run).await).why, IndexStop::Stopped);
    assert_eq!(writes(&server), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn a_stop_that_gets_no_answer_is_sent_again() {
    let server = shop();
    let handle = open(&server).await;
    let run = start(&handle).await;
    after(3_000).await;
    let lost = || ("drop", Trouble::Lost { done: false });
    server.kept.expect([lost(), lost()]);
    run.stop();
    assert_eq!(stopped(ended(&run).await).why, IndexStop::Stopped);
    assert_eq!(server.kept.indexes.names(), ["_id_", "customer_1"]);
    assert_eq!(writes(&server).len(), 4);
}

#[tokio::test(start_paused = true)]
async fn an_index_ready_before_the_stop_is_told_as_made() {
    let server = shop();
    takes(&server, 3_100);
    let handle = open(&server).await;
    let run = start(&handle).await;
    after(3_000).await;
    server
        .kept
        .expect([("drop", Trouble::Lost { done: false })]);
    run.stop();
    let end = done(ended(&run).await);
    assert_eq!(end.how, IndexReady::BeforeTheStop);
    assert_eq!(
        end.told("3.1 s"),
        "Created status_1 in 3.1 s: it was ready before it could be stopped."
    );
    assert!(server.kept.indexes.names().contains(&"status_1".into()));
}

#[tokio::test(start_paused = true)]
async fn an_index_that_someone_else_drops_is_not_called_stopped() {
    let server = shop();
    let handle = open(&server).await;
    let run = start(&handle).await;
    after(1_000).await;
    server.kept.indexes.remove("status_1");
    let end = stopped(ended(&run).await);
    assert_eq!(
        end.to_string(),
        "Someone else dropped status_1 while it was being built. No index was created."
    );
}

#[tokio::test(start_paused = true)]
async fn a_lost_connection_is_told_by_what_the_server_has() {
    for (done_there, ready, told) in [
        (
            true,
            false,
            "The connection was lost. The server goes on building status_1.",
        ),
        (
            true,
            true,
            "The connection was lost. The server has created status_1 by now.",
        ),
        (
            false,
            false,
            "The connection was lost. The server has no index status_1 and is not building it.",
        ),
    ] {
        let server = shop();
        let handle = open(&server).await;
        let plan = plan(&handle, asked("status_1")).await;
        let trouble = ("create", Trouble::Lost { done: done_there });
        // Asked for the first time, the server does not answer.
        let away = ("connect", Trouble::Lost { done: false });
        server
            .kept
            .expect([("connect", Trouble::None), trouble, away]);
        let run = handle.create_index(&plan, None).unwrap();
        after(50).await;
        if ready {
            server.kept.indexes.ready();
        }
        let said = match ended(&run).await {
            Ok(done) => done.told("0.1 s"),
            Err(stopped) => stopped.to_string(),
        };
        assert_eq!(said, told);
        assert_eq!(writes(&server), ["w create status_1"], "sent once");
    }
}

#[tokio::test(start_paused = true)]
async fn a_server_out_of_reach_leaves_it_open() {
    let server = shop();
    let handle = open(&server).await;
    let plan = plan(&handle, asked("status_1")).await;
    let create = ("create", Trouble::Lost { done: true });
    let away = (0..1_000).map(|_| ("connect", Trouble::Lost { done: false }));
    let first = [("connect", Trouble::None), create];
    server.kept.expect(first.into_iter().chain(away));
    let run = handle.create_index(&plan, None).unwrap();
    let end = stopped(ended(&run).await);
    assert_eq!(end.why, IndexStop::Lost(AfterLoss::NotKnown));
    assert_eq!(
        end.to_string(),
        "The connection was lost, and shop-dev does not answer. It is not known whether status_1 \
         was created."
    );
}

#[tokio::test(start_paused = true)]
async fn a_stop_after_the_connection_was_lost_still_stops() {
    let server = shop();
    let handle = open(&server).await;
    let plan = plan(&handle, asked("status_1")).await;
    let create = ("create", Trouble::Lost { done: true });
    let away = (0..20).map(|_| ("connect", Trouble::Lost { done: false }));
    let first = [("connect", Trouble::None), create];
    server.kept.expect(first.into_iter().chain(away));
    let run = handle.create_index(&plan, None).unwrap();
    after(500).await;
    run.stop();
    assert_eq!(stopped(ended(&run).await).why, IndexStop::Stopped);
    assert_eq!(server.kept.indexes.names(), ["_id_", "customer_1"]);
}

/// The network drops the answer and says nothing of it.
#[tokio::test(start_paused = true)]
async fn an_answer_that_never_comes_is_not_waited_for() {
    let server = shop();
    let handle = open(&server).await;
    let plan = plan(&handle, asked("status_1")).await;
    server
        .kept
        .expect([("create", Trouble::Hangs { done: true })]);
    let run = handle.create_index(&plan, None).unwrap();
    after(60_000).await;
    assert!(handle.building(&orders()).await.unwrap().len() == 1);
    server.kept.indexes.ready();
    let end = done(ended(&run).await);
    assert_eq!(end.how, IndexReady::AfterALoss);
}

#[tokio::test(start_paused = true)]
async fn a_refusal_says_what_is_in_the_way() {
    let server = shop();
    let handle = open(&server).await;
    let refused = async |refusal: IndexRefusal| {
        *server.kept.indexes.refuses.lock().unwrap() = Some(refusal);
        let run = start(&handle).await;
        let end = stopped(ended(&run).await);
        let said = end.to_string();
        let said = said.strip_prefix("The index was not created: ").unwrap();
        (said.to_owned(), end.duplicates().map(str::to_owned))
    };
    let twice = IndexRefusal::Duplicate {
        values: "number: 17".into(),
        filter: "{number: 17}".into(),
    };
    assert_eq!(
        refused(twice).await,
        (
            "it is unique, but at least two documents have number: 17.".into(),
            Some("{number: 17}".into())
        )
    );
    for (refusal, said) in [
        (
            IndexRefusal::NotAllowed,
            "this user may not create indexes of shop.orders on this server.",
        ),
        (
            IndexRefusal::Replaced,
            "shop.orders was dropped or replaced after you reviewed the index.",
        ),
        (
            IndexRefusal::Other("too many compound keys".into()),
            "too many compound keys.",
        ),
    ] {
        assert_eq!(refused(refusal).await, (said.into(), None));
    }
}

#[tokio::test(start_paused = true)]
async fn another_collection_of_the_name_gets_no_index() {
    let server = shop();
    let handle = open(&server).await;
    let replaced = "The index was not created: shop.orders was dropped or replaced after you \
                    reviewed the index.";
    for dropped in [true, false] {
        let plan = plan(&handle, asked("status_1")).await;
        server.kept.dropped.store(dropped, Ordering::SeqCst);
        server.kept.collection.store(1, Ordering::SeqCst);
        let run = handle.create_index(&plan, None).unwrap();
        assert_eq!(stopped(ended(&run).await).to_string(), replaced);
        server.kept.dropped.store(false, Ordering::SeqCst);
        server.kept.collection.store(0, Ordering::SeqCst);
    }
    // Someone made the same index after the review.
    let plan = plan(&handle, asked("status_1")).await;
    server
        .kept
        .indexes
        .all
        .lock()
        .unwrap()
        .push(index("status_1"));
    let run = handle.create_index(&plan, None).unwrap();
    let end = stopped(ended(&run).await).to_string();
    assert!(end.contains("status_1 is already an index"), "{end}");
    assert_eq!(writes(&server), Vec::<String>::new());
}

/// A server can say that it made an index when the collection was dropped as it began.
#[tokio::test(start_paused = true)]
async fn an_index_that_went_with_its_collection_is_not_called_made() {
    for dropped in [true, false] {
        let server = shop();
        let handle = open(&server).await;
        let run = start(&handle).await;
        after(1_000).await;
        server.kept.dropped.store(dropped, Ordering::SeqCst);
        server.kept.collection.store(1, Ordering::SeqCst);
        server.kept.indexes.ready();
        assert_eq!(
            stopped(ended(&run).await).to_string(),
            "The index was not created: shop.orders was dropped or replaced after you reviewed \
             the index."
        );
    }
}

fn drop_plan(handle: &DocumentsHandle, asked: AskedDrop) -> Arc<DropPlan> {
    handle.prepare_drop(asked).unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_drop_shows_the_way_back_and_on_production_needs_the_name() {
    let server = shop();
    let handle = open(&server).await;
    server.heard();
    let plan = drop_plan(&handle, to_drop("customer_1", false));
    assert_eq!(plan.command(), "orders - index customer_1");
    assert_eq!(plan.again(), "orders + index customer_1");
    assert_eq!(
        plan.for_history(),
        "orders - index customer_1 // was: orders + index customer_1"
    );
    assert_eq!(plan.name_to_type(), None);
    assert_eq!(server.heard(), Vec::<String>::new());

    let plan = drop_plan(&handle, to_drop("customer_1", true));
    assert_eq!(plan.name_to_type(), Some("customer_1"));
    for typed in [None, Some("orders"), Some("customer")] {
        let refused = handle.drop_index(&plan, typed).await.unwrap_err();
        assert_eq!(
            refused.to_string(),
            "The index was not dropped: type customer_1 to go on."
        );
    }
    assert_eq!(server.heard(), Vec::<String>::new());
    let dropped = handle.drop_index(&plan, Some("customer_1")).await.unwrap();
    assert_eq!(dropped.index, "customer_1");
    let left: Vec<DocumentIndex> = dropped.left.unwrap();
    assert_eq!(left, [index("_id_")]);
    let again = handle.drop_index(&plan, Some("customer_1")).await;
    assert_eq!(again.unwrap_err(), DropError::AlreadyRun);
    assert_eq!(writes(&server), ["w drop customer_1"]);

    let never = handle.prepare_drop(to_drop("_id_", false)).unwrap_err();
    assert_eq!(never.to_string(), "The _id_ index can't be dropped.");
}

#[tokio::test(start_paused = true)]
async fn an_index_that_is_not_the_reviewed_one_stays() {
    let server = shop();
    let handle = open(&server).await;
    let run = async |asked: AskedDrop| {
        let plan = drop_plan(&handle, asked);
        handle.drop_index(&plan, None).await.unwrap_err()
    };
    let gone = run(to_drop("status_1", false)).await;
    assert_eq!(
        gone.to_string(),
        "status_1 is gone already. Nothing was dropped."
    );
    let mut other = to_drop("customer_1", false);
    other.index.raw = DocumentBytes(b"other keys".to_vec());
    let changed = run(other).await;
    assert_eq!(changed, DropError::Changed("customer_1".into()));
    server.kept.dropped.store(true, Ordering::SeqCst);
    let none = run(to_drop("customer_1", false)).await;
    assert_eq!(none, DropError::NoCollection(orders()));
    server.kept.dropped.store(false, Ordering::SeqCst);
    assert_eq!(writes(&server), Vec::<String>::new());

    *server.kept.indexes.refuses.lock().unwrap() = Some(IndexRefusal::NotAllowed);
    let refused = run(to_drop("customer_1", false)).await;
    assert_eq!(
        refused.to_string(),
        "The index was not dropped: this user may not drop indexes of shop.orders on this server."
    );
    assert_eq!(server.kept.indexes.names(), ["_id_", "customer_1"]);
}

#[tokio::test(start_paused = true)]
async fn a_drop_without_an_answer_is_told_by_what_is_left() {
    for (done, settles) in [(true, true), (false, true), (true, false)] {
        let server = shop();
        let handle = open(&server).await;
        let plan = drop_plan(&handle, to_drop("customer_1", false));
        server.kept.expect([("drop", Trouble::Lost { done })]);
        if !settles {
            server
                .kept
                .expect([("settle", Trouble::Lost { done: false })]);
        }
        let end = handle.drop_index(&plan, None).await;
        match (done, settles) {
            (true, true) => assert_eq!(end.unwrap().left, Some(vec![index("_id_")])),
            (false, _) => assert_eq!(
                end.unwrap_err().to_string(),
                "The connection was lost. customer_1 was not dropped."
            ),
            (true, false) => assert_eq!(
                end.unwrap_err().to_string(),
                "The connection was lost, and shop-dev does not answer. It is not known whether \
                 customer_1 was dropped."
            ),
        }
        assert_eq!(writes(&server), ["w drop customer_1"], "sent once");
    }
}

#[tokio::test(start_paused = true)]
async fn an_index_found_being_made_can_be_stopped() {
    let server = shop();
    let handle = open(&server).await;
    let kind = collection(CollectionKind::Collection);
    let stop = |name: &str| handle.stop_index(&orders(), &kind, "shop-dev", name);
    // One that is ready is not dropped by a stop.
    assert_eq!(
        stop("customer_1").await.unwrap_err().to_string(),
        "The server is not building customer_1 any more."
    );
    let run = start(&handle).await;
    after(1_000).await;
    let other = open(&server).await;
    assert_eq!(other.building(&orders()).await.unwrap()[0].name, "status_1");
    other
        .stop_index(&orders(), &kind, "shop-dev", "status_1")
        .await
        .unwrap();
    assert_eq!(stopped(ended(&run).await).why, IndexStop::Dropped);
    assert_eq!(server.kept.indexes.names(), ["_id_", "customer_1"]);
    assert_eq!(writes(&server), ["w create status_1", "w drop status_1"]);

    server
        .kept
        .expect([("connect", Trouble::Lost { done: false })]);
    let away = stop("status_1").await.unwrap_err();
    let not_known = matches!(&away, DropError::NotKnown { .. });
    assert!(!not_known, "nothing was sent: {away}");
    let lost = matches!(away, DropError::Query(Error::ConnectionLost { .. }));
    assert!(lost);
}
