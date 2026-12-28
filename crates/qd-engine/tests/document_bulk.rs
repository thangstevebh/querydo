//! A change of many documents, on a server made here that can fail at every step.

#[path = "common/documents.rs"]
#[allow(dead_code)]
mod documents;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use documents::{Server, Trouble, config, open, orders, secrets};
use qd_core::{
    BulkChange, BulkWork, CollectionKind, DocumentBytes, DocumentCollection, WriteRefusal,
};
use qd_engine::{
    Bulk, BulkCount, BulkDone, BulkEnd, BulkError, BulkPlan, BulkRun, BulkStop, BulkStopped,
    BulkWay, DeletedDocument, DocumentEdits, DocumentsHandle, Doubt, MOST_READ_AGAIN, Verb,
};

/// So many documents with the word `paid`, on a server with transactions or without.
fn shop(paid: i64, alone: bool) -> Arc<Server> {
    let server = Server::of(0);
    server.kept.put_paid(paid);
    server.kept.alone.store(alone, Ordering::SeqCst);
    server
}

fn collection() -> DocumentCollection {
    DocumentCollection {
        name: "orders".into(),
        kind: CollectionKind::Collection,
        capped: false,
        raw: DocumentBytes(Vec::new()),
    }
}

/// `paid` to `sent`.
fn update() -> Bulk {
    Bulk {
        name: orders(),
        collection: collection(),
        server: "shop-dev".into(),
        filter: Some(DocumentBytes(b"paid".to_vec())),
        work: BulkWork::Update(BulkChange {
            update: DocumentBytes(b"sent".to_vec()),
            stages: false,
        }),
        production: false,
    }
}

fn delete() -> Bulk {
    Bulk {
        work: BulkWork::Delete,
        ..update()
    }
}

async fn plan(handle: &DocumentsHandle, bulk: Bulk) -> Result<Arc<BulkPlan>, BulkError> {
    handle.prepare_bulk(bulk)?.plan().await
}

async fn ended(run: &BulkRun) -> BulkEnd {
    let end = tokio::time::timeout(Duration::from_secs(60), run.end()).await;
    end.expect("the run came to an end").unwrap()
}

async fn ran(handle: &DocumentsHandle, bulk: Bulk) -> BulkEnd {
    let plan = plan(handle, bulk).await.unwrap();
    let run = handle.run_bulk(&plan, plan.name_to_type()).unwrap();
    ended(&run).await
}

fn stopped(end: BulkEnd) -> BulkStopped {
    *end.expect_err("the run stopped")
}

fn done(end: BulkEnd) -> BulkDone {
    end.unwrap_or_else(|stopped| panic!("{stopped}"))
}

/// How many documents have this word.
fn having(server: &Server, word: &str) -> usize {
    let has = server.kept.has();
    has.iter().filter(|it| it.ends_with(word)).count()
}

fn refusal(said: &str) -> WriteRefusal {
    WriteRefusal {
        busy: false,
        keys: Vec::new(),
        said: said.into(),
    }
}

fn busy() -> WriteRefusal {
    WriteRefusal {
        busy: true,
        ..refusal("WriteConflict")
    }
}

/// Saves something else in the same tab.
async fn save(handle: &DocumentsHandle, server: &Server) {
    server.kept.write(99_999, "old");
    let edits = DocumentEdits {
        name: orders(),
        collection: collection(),
        server: "shop-dev".into(),
        filter: None,
        documents: Vec::new(),
        deleted: vec![DeletedDocument {
            row: 0,
            document: DocumentBytes(b"99999 old".to_vec()),
        }],
        inserted: Vec::new(),
    };
    let plan = handle.prepare_save(edits).unwrap();
    handle.save(Arc::new(plan)).await.unwrap();
    assert_eq!(having(server, "old"), 0);
}

/// The groups that were sent with documents in them.
fn groups(server: &Server) -> Vec<String> {
    let heard = server.heard().into_iter();
    let groups = heard.filter_map(|it| Some(it.strip_prefix("w group ")?.to_owned()));
    groups.filter(|it| it != "0..0").collect()
}

#[tokio::test]
async fn a_plan_says_what_a_run_would_do_and_writes_nothing() {
    let server = shop(7, false);
    server.kept.fill(&[(1, "paid"), (2, "open"), (3, "paid")]);
    let handle = open(&server).await;
    let look = handle.prepare_bulk(update()).unwrap();
    let found = look.found();
    let plan = look.plan().await.unwrap();
    assert_eq!(*found.borrow(), 2);
    assert_eq!(plan.count(), 2);
    assert_eq!(plan.command(), "orders: paid = sent");
    assert_eq!((plan.way(), plan.verb()), (BulkWay::Together, Verb::Update));
    assert_eq!(plan.collection(), &orders());
    let samples = plan.samples().iter().map(|it| &it.document.0[..]);
    assert_eq!(samples.collect::<Vec<_>>(), [b"1 paid", b"3 paid"]);
    assert_eq!(plan.refused_samples(), None);
    assert!(plan.memory() > 0);
    assert_eq!(format!("{plan:?}"), "BulkPlan(shop.orders, DocumentIds(2))");
    assert_eq!(
        server.heard(),
        [
            "w connect",
            "w collection",
            "w ids",
            "w samples 5",
            "w rest"
        ]
    );
    assert_eq!(server.kept.has(), ["1 paid", "2 open", "3 paid"]);
}

#[tokio::test]
async fn few_documents_are_changed_together() {
    let server = shop(2_500, false);
    let handle = open(&server).await;
    let plan = plan(&handle, update()).await.unwrap();
    server.heard();
    // What matches only after the review is left alone.
    server.kept.write(9_000, "paid");
    let run = handle.run_bulk(&plan, None).unwrap();
    let end = done(ended(&run).await);
    assert_eq!(
        end.count,
        BulkCount {
            of: 2_500,
            changed: 2_500,
            ..BulkCount::default()
        }
    );
    assert_eq!(end.told("0.4 s"), "Updated 2,500 documents in 0.4 s.");
    assert_eq!(
        server.heard(),
        [
            "w connect",
            "w collection",
            "w group 0..0",
            "w begin",
            "w group 0..2500",
            "w commit",
            "w rest"
        ]
    );
    assert_eq!(
        (having(&server, "sent"), having(&server, "paid")),
        (2_500, 1)
    );
    let progress = *run.progress().borrow();
    assert_eq!((progress.done, progress.of), (2_500, 2_500));
}

#[tokio::test]
async fn many_documents_go_in_groups_that_grow() {
    let server = shop(12_000, false);
    let handle = open(&server).await;
    let found = plan(&handle, delete()).await.unwrap();
    assert_eq!(found.way(), BulkWay::Groups);
    server.heard();
    let run = handle.run_bulk(&found, None).unwrap();
    let end = done(ended(&run).await);
    assert_eq!(end.count.changed, 12_000);
    assert_eq!(
        groups(&server),
        ["0..1000", "1000..3000", "3000..7000", "7000..12000"]
    );
    assert!(server.kept.has().is_empty());
}

#[tokio::test(start_paused = true)]
async fn groups_that_take_long_stay_small() {
    let server = shop(10_001, false);
    *server.kept.slow.lock().unwrap() = Duration::from_millis(300);
    let handle = open(&server).await;
    done(ran(&handle, update()).await);
    let groups = groups(&server);
    assert_eq!(groups.len(), 11);
    assert_eq!(groups[10], "10000..10001");
}

#[tokio::test]
async fn without_transactions_each_document_is_a_write_of_its_own() {
    for capped in [false, true] {
        let server = shop(2_100, !capped);
        let handle = open(&server).await;
        let mut bulk = update();
        bulk.collection.capped = capped;
        let plan = plan(&handle, bulk).await.unwrap();
        assert_eq!(plan.way(), BulkWay::Each);
        server.heard();
        let run = handle.run_bulk(&plan, None).unwrap();
        assert_eq!(done(ended(&run).await).count.changed, 2_100);
        let heard = server.heard();
        assert!(!heard.iter().any(|it| it == "w begin" || it == "w commit"));
        assert_eq!(
            heard[3..6],
            [
                "w group 0..1000 each",
                "w group 1000..2000 each",
                "w group 2000..2100 each"
            ]
        );
    }
}

#[tokio::test]
async fn what_changed_meanwhile_is_counted_and_left_alone() {
    let server = shop(100, false);
    let handle = open(&server).await;
    let found = plan(&handle, update()).await.unwrap();
    server.kept.write(5, "open");
    server.kept.write(6, "open");
    let run = handle.run_bulk(&found, None).unwrap();
    let end = done(ended(&run).await);
    assert_eq!((end.count.changed, end.count.left_alone), (98, 2));
    assert_eq!(having(&server, "open"), 2);

    // The same change twice, without a filter that keeps the changed ones out.
    let server = shop(100, false);
    let handle = open(&server).await;
    let all = || Bulk {
        filter: None,
        ..update()
    };
    assert_eq!(done(ran(&handle, all()).await).count.changed, 100);
    let again = done(ran(&handle, all()).await);
    assert_eq!((again.count.changed, again.count.same), (0, 100));
    assert_eq!(
        again.told("0.1 s"),
        "Nothing changed: all 100 documents already had these values."
    );
}

#[tokio::test]
async fn a_document_found_twice_is_changed_once() {
    let server = shop(5, false);
    server.kept.twin.store(true, Ordering::SeqCst);
    let handle = open(&server).await;
    assert_eq!(plan(&handle, update()).await.unwrap().count(), 5);
}

#[tokio::test]
async fn there_is_no_plan_for_what_cannot_be_written() {
    let server = shop(3, false);
    let handle = open(&server).await;
    let error = async |bulk: Bulk| plan(&handle, bulk).await.unwrap_err().to_string();
    let mut view = update();
    view.collection.kind = CollectionKind::View { on: None };
    assert_eq!(error(view).await, "Can't update: orders is a view.");
    let mut series = delete();
    series.collection.kind = CollectionKind::TimeSeries;
    assert_eq!(
        error(series).await,
        "Can't delete: orders is a time series collection."
    );
    let nobody = |bulk: Bulk| Bulk {
        filter: Some(DocumentBytes(b"lost".to_vec())),
        ..bulk
    };
    assert_eq!(
        error(nobody(update())).await,
        "No documents match this filter, so there is nothing to update."
    );
    server.kept.expect([(
        "samples",
        Trouble::Refused(refusal("Unknown expression $x")),
    )]);
    assert_eq!(
        error(update()).await,
        "The server refused this change: Unknown expression $x."
    );
    server.kept.expect([("ids", Trouble::Lost { done: false })]);
    assert!(error(update()).await.contains("the cable is out"));
    server.kept.dropped.store(true, Ordering::SeqCst);
    assert_eq!(
        error(update()).await,
        "The collection shop.orders no longer exists."
    );
    let server = shop(0, false);
    let empty = Bulk {
        filter: None,
        ..delete()
    };
    let handle = open(&server).await;
    let empty = plan(&handle, empty).await.unwrap_err().to_string();
    assert_eq!(
        empty,
        "The collection is empty, so there is nothing to delete."
    );

    // None of them kept the next one from being made.
    assert!(!server.heard().iter().any(|it| it.starts_with("w group")));
}

#[tokio::test]
async fn a_read_only_connection_gets_no_plan() {
    let server = shop(3, false);
    let engine = qd_engine::Engine::new(Vec::new(), qd_engine::Settings::default())
        .with_document_drivers(vec![Box::new(documents::Fake(Arc::clone(&server)))]);
    let mut config = config();
    config.read_only = true;
    let handle = engine.open_documents(&config, &secrets()).await.unwrap();
    let refused = plan(&handle, update()).await.unwrap_err();
    assert_eq!(
        refused.to_string(),
        "Can't update: this connection is read-only in querydo."
    );
    assert_eq!(server.kept.writers.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_name_is_typed_where_a_mistake_costs_most() {
    let all = |bulk: Bulk| Bulk {
        filter: None,
        ..bulk
    };
    let on_production = |bulk: Bulk| Bulk {
        production: true,
        ..bulk
    };
    for (bulk, typed) in [
        (update(), false),
        (delete(), false),
        (all(update()), true),
        (all(delete()), true),
        (on_production(update()), true),
        (on_production(delete()), true),
    ] {
        let server = shop(3, false);
        let handle = open(&server).await;
        let plan = plan(&handle, bulk).await.unwrap();
        assert_eq!(plan.name_to_type(), typed.then_some("orders"));
        server.heard();
        if typed {
            for wrong in [
                None,
                Some(""),
                Some("order"),
                Some("Orders"),
                Some("shop.orders"),
            ] {
                let refused = handle.run_bulk(&plan, wrong).err().unwrap();
                let done = if plan.verb() == Verb::Update {
                    "changed"
                } else {
                    "deleted"
                };
                assert_eq!(
                    refused.to_string(),
                    format!("Nothing was {done}: type orders to go on.")
                );
            }
            assert!(server.heard().is_empty(), "nothing was sent");
        }
        let run = handle.run_bulk(&plan, typed.then_some("orders")).unwrap();
        assert_eq!(done(ended(&run).await).count.changed, 3);
    }
}

#[tokio::test]
async fn a_plan_runs_once_and_one_at_a_time() {
    let server = shop(3, false);
    let handle = open(&server).await;
    let first = plan(&handle, update()).await.unwrap();
    server
        .kept
        .expect([("group", Trouble::Hangs { done: false })]);
    let run = handle.run_bulk(&first, None).unwrap();
    server.arrived.notified().await;
    assert_eq!(handle.prepare_bulk(delete()).err(), Some(BulkError::Busy));
    let again = handle.run_bulk(&first, None).err();
    assert_eq!(again, Some(BulkError::AlreadyRun(Verb::Update)));
    run.cancel();
    stopped(ended(&run).await);
    let again = handle.run_bulk(&first, None).err();
    assert_eq!(again, Some(BulkError::AlreadyRun(Verb::Update)));
    assert_eq!(handle.continue_bulk().err(), Some(BulkError::NothingLeft));
    assert!(plan(&handle, delete()).await.is_ok());
}

#[tokio::test]
async fn a_refused_document_undoes_a_small_run_and_is_named() {
    let server = shop(2_000, false);
    *server.kept.refuses.lock().unwrap() = Some((1_500, refusal("the rules need total")));
    let handle = open(&server).await;
    let found = plan(&handle, update()).await.unwrap();
    server.heard();
    let run = handle.run_bulk(&found, None).unwrap();
    let end = stopped(ended(&run).await);
    // Its cell shows a hundred times the number and one.
    assert_eq!(
        end.to_string(),
        "Nothing was changed. The server refused document 150001: the rules need total."
    );
    let BulkStop::Document(Some(which), _) = &end.why else {
        panic!("{:?}", end.why);
    };
    assert_eq!(which.filter, "{_id: typed Int(150001)}");
    assert!(!end.can_continue && !end.can_check());
    assert_eq!(having(&server, "paid"), 2_000);
    // The second look for the document is given up too.
    assert_eq!(
        server.heard()[3..],
        [
            "w begin",
            "w group 0..2000",
            "w begin",
            "w group 0..1000 each",
            "w group 1000..2000 each",
            "w rest"
        ]
    );
}

#[tokio::test]
async fn a_large_run_stops_before_the_group_that_is_refused_and_goes_on_after_a_save() {
    let server = shop(12_000, false);
    *server.kept.refuses.lock().unwrap() = Some((4_321, refusal("the rules need total")));
    let handle = open(&server).await;
    let end = stopped(ran(&handle, update()).await);
    assert_eq!(
        end.to_string(),
        "Updated 3,000 of 12,000 documents, then stopped. The server refused document 432101: \
         the rules need total."
    );
    assert_eq!(having(&server, "sent"), 3_000);
    assert!(end.can_continue);

    // Refused again: nothing is lost of what is left.
    let run = handle.continue_bulk().unwrap();
    let again = stopped(ended(&run).await);
    assert_eq!(again.count.changed, 4_000);
    assert!(again.can_continue);

    // The user mends the document meanwhile, and has it saved.
    *server.kept.refuses.lock().unwrap() = None;
    server.heard();
    save(&handle, &server).await;
    let run = handle.continue_bulk().unwrap();
    assert_eq!(run.progress().borrow().done, 4_000);
    let end = done(ended(&run).await);
    assert_eq!(end.count.changed, 12_000);
    assert_eq!(end.told("9.0 s"), "Updated 12,000 documents in 9.0 s.");
    assert_eq!(groups(&server)[0], "4000..5000");
    assert_eq!(having(&server, "sent"), 12_000);
    assert_eq!(handle.continue_bulk().err(), Some(BulkError::NothingLeft));
}

#[tokio::test]
async fn without_transactions_a_refusal_says_the_document_itself() {
    let server = shop(3_000, true);
    *server.kept.refuses.lock().unwrap() = Some((1_600, refusal("the rules need total")));
    let handle = open(&server).await;
    let end = stopped(ran(&handle, update()).await);
    assert_eq!(
        end.to_string(),
        "Updated 1,600 of 3,000 documents, then stopped. The server refused document 160001: the \
         rules need total."
    );
    assert_eq!(having(&server, "sent"), 1_600);
    *server.kept.refuses.lock().unwrap() = None;
    let run = handle.continue_bulk().unwrap();
    assert_eq!(done(ended(&run).await).count.changed, 3_000);
    assert_eq!(having(&server, "sent"), 3_000);
}

#[tokio::test]
async fn what_is_left_can_be_let_go() {
    let server = shop(3_000, true);
    *server.kept.refuses.lock().unwrap() = Some((1_600, refusal("no")));
    let handle = open(&server).await;
    assert!(stopped(ran(&handle, update()).await).can_continue);
    handle.forget_bulk();
    assert_eq!(handle.continue_bulk().err(), Some(BulkError::NothingLeft));
}

#[tokio::test]
async fn a_change_the_server_does_not_take_is_refused_before_any_document() {
    let server = shop(3, false);
    let handle = open(&server).await;
    server
        .kept
        .expect([("group", Trouble::Refused(refusal("Unknown modifier: $x")))]);
    let end = stopped(ran(&handle, update()).await);
    assert_eq!(
        end.to_string(),
        "Nothing was changed. The server refused the update: Unknown modifier: $x."
    );
    assert!(groups(&server).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_document_that_another_program_holds_is_waited_for() {
    for alone in [false, true] {
        let server = shop(3, alone);
        let handle = open(&server).await;
        let held = |times| (0..times).map(|_| ("group", Trouble::Refused(busy())));
        let looked = [("group", Trouble::None)];
        server.kept.expect(looked.into_iter().chain(held(10)));
        let end = done(ran(&handle, update()).await);
        assert_eq!(end.count.changed, 3);
        assert!(end.elapsed >= Duration::from_secs(1), "{:?}", end.elapsed);

        let looked = [("group", Trouble::None)];
        server.kept.put_paid(3);
        server.kept.expect(looked.into_iter().chain(held(100)));
        let end = stopped(ran(&handle, update()).await);
        assert_eq!(
            end.to_string(),
            "Nothing was changed. Another program kept a document locked for 5 seconds."
        );
        assert_eq!(having(&server, "paid"), 3);
    }
}

#[tokio::test]
async fn another_collection_of_the_same_name_is_left_alone() {
    let server = shop(3, false);
    let handle = open(&server).await;
    let found = plan(&handle, update()).await.unwrap();
    server.kept.collection.store(9, Ordering::SeqCst);
    let run = handle.run_bulk(&found, None).unwrap();
    let end = stopped(ended(&run).await);
    assert_eq!(
        end.to_string(),
        "Nothing was changed. shop.orders was dropped or replaced after you reviewed the update."
    );
    assert_eq!(having(&server, "paid"), 3);

    let found = plan(&handle, delete()).await.unwrap();
    server.kept.dropped.store(true, Ordering::SeqCst);
    let run = handle.run_bulk(&found, None).unwrap();
    let end = stopped(ended(&run).await);
    assert!(matches!(end.why, BulkStop::Replaced(_)));
    assert!(!end.can_continue);
}

#[tokio::test]
async fn a_server_that_lost_its_transactions_is_reviewed_again() {
    let server = shop(3, false);
    let handle = open(&server).await;
    let found = plan(&handle, update()).await.unwrap();
    server.kept.alone.store(true, Ordering::SeqCst);
    let run = handle.run_bulk(&found, None).unwrap();
    assert_eq!(
        stopped(ended(&run).await).to_string(),
        "Nothing was changed. The server changed since the review. Review the update again."
    );
    assert_eq!(having(&server, "paid"), 3);
}

#[tokio::test]
async fn a_lost_commit_is_asked_about() {
    for committed in [false, true] {
        let server = shop(12_000, false);
        let handle = open(&server).await;
        let found = plan(&handle, update()).await.unwrap();
        server.kept.expect([
            ("commit", Trouble::None),
            ("commit", Trouble::Lost { done: committed }),
        ]);
        let run = handle.run_bulk(&found, None).unwrap();
        let end = stopped(ended(&run).await);
        let changed = if committed { 3_000 } else { 1_000 };
        assert_eq!(
            end.to_string(),
            format!(
                "The connection was lost while updating. querydo connected again and asked the \
                 server: {},000 of 12,000 documents were changed.",
                changed / 1_000
            )
        );
        assert_eq!(having(&server, "sent"), changed);
        assert!(end.can_continue);
        let run = handle.continue_bulk().unwrap();
        assert_eq!(done(ended(&run).await).count.changed, 12_000);
        assert_eq!(having(&server, "sent"), 12_000);
    }
    // The last group went through: nothing is left to say but that.
    let server = shop(3, false);
    let handle = open(&server).await;
    server
        .kept
        .expect([("commit", Trouble::Lost { done: true })]);
    assert_eq!(done(ran(&handle, update()).await).count.changed, 3);
}

#[tokio::test]
async fn a_group_that_never_came_to_its_commit_is_known_without_the_server() {
    let server = shop(12_000, false);
    let handle = open(&server).await;
    let found = plan(&handle, update()).await.unwrap();
    server.kept.expect([
        ("commit", Trouble::None),
        ("group", Trouble::Lost { done: true }),
        ("settle", Trouble::Lost { done: false }),
    ]);
    let run = handle.run_bulk(&found, None).unwrap();
    let end = stopped(ended(&run).await);
    assert_eq!(
        end.to_string(),
        "The connection was lost while updating. 1,000 of 12,000 documents were changed."
    );
    assert_eq!(having(&server, "sent"), 1_000);
    assert!(end.can_continue && !end.can_check());
}

#[tokio::test]
async fn without_transactions_a_lost_group_is_a_range() {
    let server = shop(2_500, true);
    let handle = open(&server).await;
    let found = plan(&handle, update()).await.unwrap();
    server.kept.expect([
        ("group", Trouble::None),
        ("group", Trouble::None),
        ("group", Trouble::Lost { done: false }),
    ]);
    let run = handle.run_bulk(&found, None).unwrap();
    let end = stopped(ended(&run).await);
    assert_eq!(
        end.to_string(),
        "The connection was lost while updating. Between 1,000 and 2,000 of 2,500 documents were \
         changed."
    );
    assert_eq!(end.doubt, Doubt::UpTo(1_000));
    // A change that adds could add twice.
    assert!(!end.can_continue && !end.can_check());
    assert_eq!(handle.continue_bulk().err(), Some(BulkError::NothingLeft));
}

#[tokio::test]
async fn a_server_that_does_not_answer_is_asked_once_more() {
    for committed in [false, true] {
        let server = shop(3, false);
        let handle = open(&server).await;
        server.kept.expect([
            ("commit", Trouble::Lost { done: committed }),
            ("settle", Trouble::Lost { done: false }),
            ("settle", Trouble::Lost { done: false }),
        ]);
        let end = stopped(ran(&handle, update()).await);
        assert_eq!(
            end.to_string(),
            "The connection was lost, and shop-dev does not answer. It is not known whether the 3 \
             documents were changed."
        );
        assert!(end.can_check() && !end.can_continue);

        // A look at something else, and a save, leave the question alone.
        assert_eq!(plan(&handle, delete()).await.is_ok(), !committed);
        save(&handle, &server).await;
        let again = handle.check_bulk().await.unwrap();
        assert!(stopped(again).can_check());
        let known = handle.check_bulk().await.unwrap();
        match committed {
            true => assert_eq!(done(known).count.changed, 3),
            false => assert_eq!(
                stopped(known).to_string(),
                "The connection was lost while updating. querydo connected again and asked the \
                 server: nothing was changed."
            ),
        }
        let none = handle.check_bulk().await.err();
        assert_eq!(none, Some(BulkError::NothingLeft));
    }
}

#[tokio::test]
async fn a_cancel_waits_for_the_group_under_way() {
    let server = shop(12_000, false);
    *server.kept.slow.lock().unwrap() = Duration::from_millis(300);
    let handle = open(&server).await;
    let found = plan(&handle, update()).await.unwrap();
    let run = handle.run_bulk(&found, None).unwrap();
    let mut progress = run.progress();
    progress.wait_for(|it| it.done >= 1_000).await.unwrap();
    run.cancel();
    progress.wait_for(|it| it.stopping).await.unwrap();
    let end = stopped(ended(&run).await);
    let changed = having(&server, "sent");
    assert_eq!(end.count.changed as usize, changed);
    assert!((1_000..=3_000).contains(&changed), "{changed}");
    assert_eq!(end.why, BulkStop::Cancelled);
    assert_eq!(end.doubt, Doubt::None);
    assert!(end.can_continue);
    *server.kept.slow.lock().unwrap() = Duration::ZERO;
    let run = handle.continue_bulk().unwrap();
    assert_eq!(done(ended(&run).await).count.changed, 12_000);
}

#[tokio::test]
async fn a_cancel_closes_the_connection_when_the_group_does_not_end() {
    for (alone, said) in [
        (false, "Cancelled. Nothing was changed."),
        (
            true,
            "Cancelled. Between 0 and 3 of 3 documents were changed before it stopped.",
        ),
    ] {
        let server = shop(3, alone);
        let handle = open(&server).await;
        let found = plan(&handle, update()).await.unwrap();
        server.kept.expect([
            ("group", Trouble::None),
            ("group", Trouble::Hangs { done: false }),
        ]);
        let run = handle.run_bulk(&found, None).unwrap();
        server.arrived.notified().await;
        let asked = std::time::Instant::now();
        run.cancel();
        assert_eq!(stopped(ended(&run).await).to_string(), said);
        assert!(asked.elapsed() >= Duration::from_secs(1));
    }
}

#[tokio::test]
async fn a_look_that_nobody_waits_for_stops() {
    let server = shop(3, false);
    let handle = open(&server).await;
    server
        .kept
        .expect([("ids", Trouble::Hangs { done: false })]);
    let look = handle.prepare_bulk(update()).unwrap();
    server.arrived.notified().await;
    drop(look);
    let free = async {
        while handle.prepare_bulk(update()).is_err() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let free = tokio::time::timeout(Duration::from_secs(5), free).await;
    free.expect("the handle is free again");
}

#[tokio::test]
async fn the_documents_of_the_grid_are_read_again() {
    let server = shop(3_000, false);
    let handle = open(&server).await;
    let shown: Vec<_> = (0..2_500)
        .map(|n| DocumentBytes(format!("{n} paid").into_bytes()))
        .collect();
    server.kept.write(7, "sent");
    server.kept.remove(8);
    server.heard();
    let now = handle.read_all_again(&orders(), &shown).await.unwrap();
    assert_eq!(server.heard(), ["documents"; 3]);
    assert_eq!(now.len(), 2_500);
    assert_eq!(now[7], Some(DocumentBytes(b"7 sent".to_vec())));
    assert_eq!(now[8], None);
    assert_eq!(now[2_499], Some(shown[2_499].clone()));
    let many = vec![shown[0].clone(); MOST_READ_AGAIN + 5];
    let now = handle.read_all_again(&orders(), &many).await.unwrap();
    assert_eq!(now.len(), MOST_READ_AGAIN);
}
