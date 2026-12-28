//! Making and dropping a collection, on a server made here that can fail at every step.

#[path = "common/documents.rs"]
#[allow(dead_code)]
mod documents;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use documents::{Server, Trouble, config, open, orders, secrets};
use qd_core::{CollectionKind, CollectionName, CollectionRefusal, Error, IndexBuilding, ViewsOn};
use qd_engine::{
    AskedCollection, CollectionDropError, CollectionDropPlan, CollectionError, DocumentsHandle,
    Engine, Settings,
};

fn asked(name: &str) -> AskedCollection {
    AskedCollection {
        name: CollectionName::new("shop", name),
        server: "shop-dev".into(),
    }
}

fn view() -> CollectionKind {
    CollectionKind::View {
        on: Some("sales".into()),
    }
}

async fn review(handle: &DocumentsHandle) -> Arc<CollectionDropPlan> {
    let plan = handle.prepare_drop_collection(asked("orders")).await;
    plan.unwrap_or_else(|error| panic!("{error}"))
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
async fn a_collection_is_made_once_after_its_command_was_read() {
    let server = Arc::new(Server::default());
    let handle = open(&server).await;
    server.heard();
    let plan = handle.prepare_collection(asked("returns")).unwrap();
    assert_eq!(plan.command(), "+ shop.returns");
    assert_eq!(server.heard(), Vec::<String>::new());

    let made = handle.create_collection(&plan).await.unwrap();
    assert_eq!(made.told(), "Created shop.returns.");
    let again = handle.create_collection(&plan).await;
    assert_eq!(again.unwrap_err(), CollectionError::AlreadyRun);
    assert_eq!(writes(&server), ["w create shop.returns"]);

    let wrong = handle.prepare_collection(asked("")).unwrap_err();
    assert_eq!(wrong.to_string(), "Name this collection.");
}

/// The server would say that it made one.
#[tokio::test(start_paused = true)]
async fn a_name_that_is_taken_is_said_before_anything_is_sent() {
    for (kind, said) in [
        (None, "shop already has a collection named orders."),
        (Some(view()), "shop already has a view named orders."),
    ] {
        let server = Arc::new(Server::default());
        *server.kept.collections.kind.lock().unwrap() = kind;
        let handle = open(&server).await;
        let plan = handle.prepare_collection(asked("orders")).unwrap();
        let taken = handle.create_collection(&plan).await.unwrap_err();
        assert_eq!(taken.to_string(), said);
        assert_eq!(writes(&server), Vec::<String>::new());
    }
}

#[tokio::test(start_paused = true)]
async fn a_new_collection_without_an_answer_is_told_by_what_is_there() {
    for (done, settles, said) in [
        (
            true,
            true,
            "The connection was lost. The server has shop.returns now.",
        ),
        (
            false,
            true,
            "The connection was lost. shop.returns was not created.",
        ),
        (
            true,
            false,
            "The connection was lost, and shop-dev does not answer. It is not known whether \
             shop.returns was created.",
        ),
    ] {
        let server = Arc::new(Server::default());
        let handle = open(&server).await;
        server.kept.expect([("create", Trouble::Lost { done })]);
        if !settles {
            let lost = ("settle", Trouble::Lost { done: false });
            server.kept.expect([lost]);
        }
        let plan = handle.prepare_collection(asked("returns")).unwrap();
        let end = handle.create_collection(&plan).await;
        let told = end.map_or_else(|error| error.to_string(), |made| made.told());
        assert_eq!(told, said);
        assert_eq!(writes(&server), ["w create shop.returns"], "sent once");
    }
}

#[tokio::test(start_paused = true)]
async fn a_refusal_says_why() {
    let of_create = |refusal: &str| format!("The collection was not created: {refusal}");
    let of_drop = |refusal: &str| format!("shop.orders was not dropped: {refusal}");
    for (refusal, create, drop) in [
        (
            CollectionRefusal::NotAllowed,
            "this user may not create collections of shop on this server.",
            "this user may not drop collections of shop on this server.",
        ),
        (
            CollectionRefusal::Busy,
            "another program is using it. Try again later.",
            "another program is using it. Try again later.",
        ),
        (
            CollectionRefusal::Other("the disk is full".into()),
            "the disk is full.",
            "the disk is full.",
        ),
    ] {
        let server = Arc::new(Server::default());
        *server.kept.collections.refuses.lock().unwrap() = Some(refusal);
        let handle = open(&server).await;
        let plan = handle.prepare_collection(asked("returns")).unwrap();
        let error = handle.create_collection(&plan).await.unwrap_err();
        assert_eq!(error.to_string(), of_create(create));
        let plan = review(&handle).await;
        let error = handle.drop_collection(&plan, Some("orders")).await;
        assert_eq!(error.unwrap_err().to_string(), of_drop(drop));
    }
}

/// The time that a command may take can be up when its work is done.
#[tokio::test(start_paused = true)]
async fn what_was_done_in_the_last_moment_counts() {
    let server = Arc::new(Server::default());
    let collections = &server.kept.collections;
    *collections.refuses.lock().unwrap() = Some(CollectionRefusal::Busy);
    collections.late.store(true, Ordering::SeqCst);
    let handle = open(&server).await;
    let plan = handle.prepare_collection(asked("returns")).unwrap();
    let made = handle.create_collection(&plan).await.unwrap();
    assert_eq!(made.told(), "Created shop.returns.");
    let plan = review(&handle).await;
    let dropped = handle.drop_collection(&plan, Some("orders")).await.unwrap();
    assert_eq!(dropped.told(), "Dropped shop.orders.");
}

#[tokio::test(start_paused = true)]
async fn a_drop_shows_what_goes_and_needs_the_name() {
    let server = Arc::new(Server::default());
    let views = ViewsOn {
        emptied: vec!["paid_orders".into()],
        reading: vec!["customers_with_orders".into()],
    };
    *server.kept.collections.views.lock().unwrap() = Some(views.clone());
    let making = IndexBuilding {
        name: "status_1".into(),
        percent: Some(36),
        running: Duration::from_secs(2),
    };
    *server.kept.indexes.making.lock().unwrap() = Some(making.clone());
    let handle = open(&server).await;
    server.heard();
    let plan = review(&handle).await;
    assert_eq!(plan.building(), [making]);
    assert_eq!(plan.command(), "- shop.orders");
    assert_eq!(plan.sizes().unwrap().data, 4_096);
    assert_eq!(plan.views(), Some(&views));
    assert!(plan.takes_the_database());
    assert!(!plan.is_view());
    assert_eq!(plan.name_to_type(), Some("orders"));
    assert_eq!(server.heard(), ["uses", "sizes", "building"]);

    for typed in [None, Some(""), Some("Orders"), Some("shop.orders")] {
        let refused = handle.drop_collection(&plan, typed).await.unwrap_err();
        assert_eq!(
            refused.to_string(),
            "The collection was not dropped: type orders to go on."
        );
    }
    assert_eq!(server.heard(), Vec::<String>::new());
    let dropped = handle.drop_collection(&plan, Some("orders")).await.unwrap();
    assert_eq!(dropped.told(), "Dropped shop.orders.");
    let again = handle.drop_collection(&plan, Some("orders")).await;
    assert_eq!(again.unwrap_err(), CollectionDropError::AlreadyRun);
    assert_eq!(writes(&server), ["w drop shop.orders"]);

    let gone = handle.prepare_drop_collection(asked("orders")).await;
    assert_eq!(
        gone.unwrap_err().to_string(),
        "shop.orders is gone already. Nothing was dropped."
    );
}

#[tokio::test(start_paused = true)]
async fn a_view_is_dropped_without_its_name() {
    let server = Arc::new(Server::default());
    *server.kept.collections.kind.lock().unwrap() = Some(view());
    let handle = open(&server).await;
    server.heard();
    let plan = review(&handle).await;
    assert!(plan.is_view());
    assert_eq!((plan.name_to_type(), plan.sizes()), (None, None));
    assert_eq!(server.heard(), ["uses"]);
    handle.drop_collection(&plan, None).await.unwrap();
    assert_eq!(writes(&server), ["w drop shop.orders"]);
}

/// A view may be dropped without its name, so nothing else may be in its place.
#[tokio::test(start_paused = true)]
async fn what_is_not_the_reviewed_one_stays() {
    for (kind, now) in [(None, None), (None, Some(view())), (Some(view()), None)] {
        for (number, dropped) in [(1, false), (0, true)] {
            let server = Arc::new(Server::default());
            *server.kept.collections.kind.lock().unwrap() = kind.clone();
            let handle = open(&server).await;
            let plan = review(&handle).await;
            *server.kept.collections.kind.lock().unwrap() = now.clone();
            server.kept.collection.store(number, Ordering::SeqCst);
            server.kept.dropped.store(dropped, Ordering::SeqCst);
            let end = handle.drop_collection(&plan, plan.name_to_type()).await;
            let wanted = match dropped {
                true => "shop.orders is gone already. Nothing was dropped.",
                false => {
                    "shop.orders is not as you reviewed it: someone replaced it. Nothing was \
                     dropped."
                }
            };
            assert_eq!(end.unwrap_err().to_string(), wanted);
            assert_eq!(writes(&server), Vec::<String>::new());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_drop_without_an_answer_is_told_by_what_is_left() {
    for (done, settles, said) in [
        (
            true,
            true,
            "The connection was lost. The server has dropped shop.orders by now.",
        ),
        (
            false,
            true,
            "The connection was lost. shop.orders was not dropped.",
        ),
        (
            true,
            false,
            "The connection was lost, and shop-dev does not answer. It is not known whether \
             shop.orders was dropped.",
        ),
    ] {
        let server = Arc::new(Server::default());
        let handle = open(&server).await;
        let plan = review(&handle).await;
        server.kept.expect([("drop", Trouble::Lost { done })]);
        if !settles {
            let lost = ("settle", Trouble::Lost { done: false });
            server.kept.expect([lost]);
        }
        let end = handle.drop_collection(&plan, Some("orders")).await;
        let told = end.map_or_else(|error| error.to_string(), |dropped| dropped.told());
        assert_eq!(told, said);
        assert_eq!(writes(&server), ["w drop shop.orders"], "sent once");
    }
}

#[tokio::test(start_paused = true)]
async fn what_this_user_may_not_see_is_not_made_up() {
    let server = Arc::new(Server::default());
    let hides = &server.kept.collections.hides_sizes;
    hides.store(true, Ordering::SeqCst);
    let others = &server.kept.collections.others;
    others.lock().unwrap().push("customers".into());
    let handle = open(&server).await;
    let plan = review(&handle).await;
    assert_eq!((plan.sizes(), plan.views()), (None, None));
    assert!(!plan.takes_the_database());
    handle.drop_collection(&plan, Some("orders")).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn what_is_never_dropped_says_why() {
    let server = Arc::new(Server::default());
    let handle = open(&server).await;
    let mut of = asked("orders");
    of.name.database = "admin".into();
    let never = handle.prepare_drop_collection(of).await.unwrap_err();
    assert_eq!(never.to_string(), "Nothing is dropped in admin.");
    *server.kept.collections.kind.lock().unwrap() = Some(CollectionKind::TimeSeries);
    let series = handle.prepare_drop_collection(asked("orders")).await;
    assert_eq!(
        series.unwrap_err().to_string(),
        "Can't drop a collection: orders is a time series collection."
    );

    let reader = read_only(&server).await;
    server.heard();
    let create = reader.prepare_collection(asked("returns")).unwrap_err();
    assert_eq!(
        create.to_string(),
        "Can't create a collection: this connection is read-only in querydo."
    );
    let drop = reader.prepare_drop_collection(asked("orders")).await;
    assert_eq!(
        drop.unwrap_err().to_string(),
        "Can't drop a collection: this connection is read-only in querydo."
    );
    // A plan of another connection does not open the way.
    let plan = handle.prepare_collection(asked("returns")).unwrap();
    let create = reader.create_collection(&plan).await.unwrap_err();
    assert!(matches!(create, CollectionError::ReadOnly(_)));
    *server.kept.collections.kind.lock().unwrap() = None;
    let plan = review(&handle).await;
    let drop = reader.drop_collection(&plan, Some("orders")).await;
    assert!(matches!(drop, Err(CollectionDropError::ReadOnly(_))));
    assert_eq!(writes(&server), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn a_server_out_of_reach_leaves_everything_as_it_is() {
    let server = Arc::new(Server::default());
    let handle = open(&server).await;
    let plan = review(&handle).await;
    let away = || [("connect", Trouble::Lost { done: false })];
    server.kept.expect(away());
    let end = handle.drop_collection(&plan, Some("orders")).await;
    let lost = matches!(
        end,
        Err(CollectionDropError::Query(Error::ConnectionLost { .. }))
    );
    assert!(lost);
    server.kept.expect(away());
    let plan = handle.prepare_collection(asked("returns")).unwrap();
    let end = handle.create_collection(&plan).await;
    let lost = matches!(
        end,
        Err(CollectionError::Query(Error::ConnectionLost { .. }))
    );
    assert!(lost);
    assert_eq!(writes(&server), Vec::<String>::new());
    assert_eq!(
        server.kept.found(&orders()).unwrap().collection.name,
        "orders"
    );
}

/// Whoever closes the dialog after the button still gets what the button said.
#[tokio::test(start_paused = true)]
async fn a_drop_goes_on_when_nobody_waits_for_it() {
    let server = Arc::new(Server::default());
    let handle = open(&server).await;
    let plan = review(&handle).await;
    let end = handle.drop_collection(&plan, Some("orders"));
    let polled = tokio::time::timeout(std::time::Duration::ZERO, end).await;
    drop(polled);
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert_eq!(writes(&server), ["w drop shop.orders"]);
}
