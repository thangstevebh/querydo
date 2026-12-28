//! What the user fills in, and what the server has then.

use super::*;

/// Create Index… over Properties of a collection.
async fn asking(cx: &mut TestAppContext, name: &'static str, documents: Vec<Document>) -> Shop {
    let shop = Shop::open(cx, name, documents).await;
    shop.properties(cx).await;
    click(cx, shop.window, "create-index");
    shop
}

/// Create Index, up to the line about its end.
async fn created(cx: &mut TestAppContext, window: AnyWindowHandle, index: &str) -> String {
    click(cx, window, "index-create");
    line_starting(cx, window, &format!("Created {index} in ")).await
}

#[gpui_kit::test]
async fn an_index_is_created_from_properties(cx: &mut TestAppContext) {
    let shop = asking(cx, "created", orders(50)).await;
    let window = shop.window;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "index-title"),
            "Create an index on qd_change_all_test.created"
        );
        assert_eq!(
            label(window, "index-place"),
            "on shop-dev · about 50 documents"
        );
        assert_eq!(label(window, "index-create"), "Create Index");
        assert_eq!(window.find("index-create").disabled(), Some(true));
        assert_eq!(window.find("index-copy").disabled(), Some(true));
        assert!(!shows(window, "index-command"), "nothing to show yet");
        assert_eq!(
            window.find(("index-key-remove", 0usize)).disabled(),
            Some(true)
        );
    });
    type_key(cx, window, 0, "status");
    assert_eq!(
        command(cx, window),
        "db.created.createIndex({status: 1}, {name: 'status_1'})"
    );
    act(cx, window, |window, cx| {
        let usual = index_dialog(window, cx).read(cx).usual_name(cx);
        assert_eq!(usual.as_deref(), Some("status_1"));
        assert_ne!(window.find("index-create").disabled(), Some(true));
    });
    click(cx, window, "index-add-key");
    assert!(
        is_off(cx, window, "index-create"),
        "the new key has no name"
    );
    type_key(cx, window, 1, "total");
    pick_order(cx, window, 1, 1);
    assert_eq!(
        command(cx, window),
        "db.created.createIndex({status: 1, total: -1}, {name: 'status_1_total_-1'})"
    );
    let shown = said(cx, window, "index-command").unwrap();
    click(cx, window, "index-copy");
    assert_eq!(clipboard(cx), shown);

    let line = created(cx, window, "status_1_total_-1").await;
    assert!(line.ends_with('.'), "{line}");
    assert!(said(cx, window, "index-dialog").is_none());
    shop.is_listed(cx).await;
    let rows = rows(cx, window);
    let row = rows
        .iter()
        .find(|row| row[0] == "status_1_total_-1")
        .unwrap();
    assert_eq!(row[1], "status ↑, total ↓");
    assert_eq!(row[3], "");
    assert_eq!(rows.len(), 2);
    let index = shop.index("status_1_total_-1");
    let keys = index.get_document("key").unwrap();
    assert_eq!(keys, &doc! { "status": 1, "total": -1 });
    assert!(!index.contains_key("unique"));

    let entry = &recorded(cx, 1).await[0];
    assert_eq!(entry.status, Status::Ok);
    assert_eq!(kept(entry), (shown, false));
    shop.end();
}

#[gpui_kit::test]
async fn enter_goes_on_and_the_name_may_be_ones_own(cx: &mut TestAppContext) {
    let shop = asking(cx, "named", orders(5)).await;
    let window = shop.window;
    // The key has the focus as the dialog opens.
    act(cx, window, |window, cx| window.input("customer", cx));
    frame(cx, window);
    type_in(cx, window, "index-name", "by_customer");
    assert_eq!(
        command(cx, window),
        "db.named.createIndex({customer: 1}, {name: 'by_customer'})"
    );
    press(cx, window, "enter");
    line_starting(cx, window, "Created by_customer in ").await;
    assert_eq!(shop.index_names(), ["_id_", "by_customer"]);

    // The line about the last one goes with the next.
    click(cx, window, "create-index");
    type_key(cx, window, 0, "status");
    created(cx, window, "status_1").await;
    act(cx, window, |window, _| assert_eq!(told(window).len(), 1));
    let close = cx
        .update_window(window, |_, window, _| {
            line_button(window, "index-line-close")
        })
        .unwrap();
    click(cx, window, close);
    act(cx, window, |window, _| assert!(told(window).is_empty()));
    shop.end();
}

#[gpui_kit::test]
async fn escape_and_cancel_create_nothing(cx: &mut TestAppContext) {
    let shop = asking(cx, "left", orders(5)).await;
    let window = shop.window;
    type_key(cx, window, 0, "status");
    press(cx, window, "escape");
    if said(cx, window, "index-dialog").is_some() {
        press(cx, window, "escape");
    }
    assert!(said(cx, window, "index-dialog").is_none());
    click(cx, window, "create-index");
    type_key(cx, window, 0, "status");
    click(cx, window, "index-cancel");
    assert!(said(cx, window, "index-dialog").is_none());
    assert_eq!(shop.index_names(), ["_id_"]);
    assert!(recorded(cx, 0).await.is_empty());
    shop.end();
}

/// Waits for what is said once the typing stops.
async fn problem(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) -> String {
    assert_eq!(said(cx, window, id), None, "too early");
    cx.executor().advance_clock(Duration::from_secs(1));
    appears(cx, window, id).await;
    said(cx, window, id).unwrap()
}

#[gpui_kit::test]
async fn what_is_wrong_is_said_under_its_field(cx: &mut TestAppContext) {
    let shop = asking(cx, "wrong", orders(5)).await;
    let window = shop.window;
    type_key(cx, window, 0, "status");
    let last = command(cx, window);
    type_key(cx, window, 0, "$**");
    let why = problem(cx, window, "index-key-problem").await;
    assert!(
        why.starts_with("querydo makes no index on every key"),
        "{why}"
    );
    assert!(is_off(cx, window, "index-create"));
    // The last command stays to look at, and is not copied.
    assert_eq!(command(cx, window), last);
    assert!(is_off(cx, window, "index-copy"));

    type_key(cx, window, 0, "status");
    click(cx, window, "index-add-key");
    type_key(cx, window, 1, "status");
    problem(cx, window, "index-key-problem").await;
    act(cx, window, |window, cx| {
        window.click(("index-key-remove", 1usize), cx)
    });
    frame(cx, window);
    assert_eq!(said(cx, window, "index-key-problem"), None);
    assert!(!is_off(cx, window, "index-create"));

    pick_order(cx, window, 0, 4);
    assert_eq!(
        command(cx, window),
        "db.wrong.createIndex({status: 'hashed'}, {name: 'status_hashed'})"
    );
    click(cx, window, "index-unique");
    let why = problem(cx, window, "index-unique-problem").await;
    assert_eq!(why, "An index with a hashed key can't be unique.");
    click(cx, window, "index-unique");

    click(cx, window, "index-filters");
    assert!(is_off(cx, window, "index-create"), "the condition is empty");
    type_condition(cx, window, "{status: ");
    problem(cx, window, "index-condition-problem").await;
    type_condition(cx, window, "{}");
    let why = problem(cx, window, "index-condition-problem").await;
    assert!(
        why.starts_with("This condition keeps every document."),
        "{why}"
    );
    type_condition(cx, window, "{status: {$ne: 'open'}}");
    let why = problem(cx, window, "index-condition-problem").await;
    assert!(
        why.starts_with("The condition of an index can't have $ne"),
        "{why}"
    );
    click(cx, window, "index-filters");

    click(cx, window, "index-expires");
    type_in(cx, window, "index-after", "a week");
    let why = problem(cx, window, "index-after-problem").await;
    assert_eq!(why, "Write a whole number.");
    type_in(cx, window, "index-after", "7");
    problem(cx, window, "index-after-problem").await;
    pick_order(cx, window, 0, 0);
    assert!(!is_off(cx, window, "index-create"));
    assert!(
        is_off(cx, window, "index-add-key"),
        "a time goes with one key"
    );
    assert_eq!(shop.index_names(), ["_id_"]);
    shop.end();
}

#[gpui_kit::test]
async fn an_index_has_the_condition_it_is_given(cx: &mut TestAppContext) {
    let shop = asking(cx, "part", orders(5)).await;
    let window = shop.window;
    type_key(cx, window, 0, "total");
    click(cx, window, "index-filters");
    type_condition(cx, window, "{status: 'open',\n total: {$gt: 5}}");
    // A paste of two lines is one line.
    act(cx, window, |window, cx| {
        let editor = index_dialog(window, cx).read(cx).condition_editor().clone();
        assert_eq!(
            editor.read(cx).value(),
            "{status: 'open',  total: {$gt: 5}}"
        );
    });
    created(cx, window, "total_1").await;
    let index = shop.index("total_1");
    let condition = index.get_document("partialFilterExpression").unwrap();
    assert_eq!(condition, &doc! { "status": "open", "total": { "$gt": 5 } });
    shop.end();
}

#[gpui_kit::test]
async fn documents_with_the_same_values_are_shown(cx: &mut TestAppContext) {
    let documents = vec![
        doc! { "_id": 1, "email": "an@example.com" },
        doc! { "_id": 2, "email": "binh@example.com" },
        doc! { "_id": 3, "email": "an@example.com" },
    ];
    let shop = asking(cx, "twice", documents).await;
    let window = shop.window;
    type_key(cx, window, 0, "email");
    click(cx, window, "index-unique");
    click(cx, window, "index-create");
    let line = line_starting(cx, window, "The index was not created: ").await;
    assert!(line.contains("at least two documents have"), "{line}");
    assert!(line.contains("an@example.com"), "{line}");
    assert_eq!(shop.index_names(), ["_id_"]);
    let entry = &recorded(cx, 1).await[0];
    assert_eq!(entry.status, Status::Error);

    let show = cx
        .update_window(window, |_, window, _| line_button(window, "index-show"))
        .unwrap();
    click(cx, window, show);
    shop.is_read(cx).await;
    settle(cx, window, "the two documents", |window, cx| {
        let table = view_of(window, cx, |view, _| view.shown_table());
        table.is_some_and(|table| table.read(cx).delegate().row_count() == 2)
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(window.find("page-data").selected(), Some(true));
        let filter = view_of(window, cx, |view, cx| view.filter_text().text(cx));
        assert!(filter.contains("an@example.com"), "{filter}");
    });
    shop.end();
}

#[gpui_kit::test]
async fn the_same_index_again_is_there_already(cx: &mut TestAppContext) {
    let shop = asking(cx, "again", orders(5)).await;
    let window = shop.window;
    type_key(cx, window, 0, "status");
    created(cx, window, "status_1").await;
    click(cx, window, "create-index");
    type_key(cx, window, 0, "status");
    click(cx, window, "index-create");
    settle(cx, window, "an answer", |window, _| {
        shows(window, "index-error") || told(window).iter().any(|it| it.contains("already"))
    })
    .await;
    // Another name for the same keys, and other keys for the same name.
    if said(cx, window, "index-dialog").is_none() {
        click(cx, window, "create-index");
        type_key(cx, window, 0, "status");
    }
    type_in(cx, window, "index-name", "other");
    click(cx, window, "index-create");
    appears(cx, window, "index-error").await;
    let why = said(cx, window, "index-error").unwrap();
    assert!(why.contains("status_1"), "{why}");
    // The form is as it was.
    act(cx, window, |window, cx| {
        let editor = index_dialog(window, cx).read(cx).key_editor(0).cloned();
        assert_eq!(editor.unwrap().read(cx).value(), "status");
        assert_ne!(window.find("index-create").disabled(), Some(true));
    });
    assert_eq!(shop.index_names(), ["_id_", "status_1"]);
    shop.end();
}

fn placed(days_ago: &[i64]) -> Vec<Document> {
    let now = DateTime::now().timestamp_millis();
    let of = |(id, days): (usize, &i64)| {
        let at = DateTime::from_millis(now - days * 86_400_000);
        doc! { "_id": id as i32, "placed_at": at }
    };
    days_ago.iter().enumerate().map(of).collect()
}

fn expiring(cx: &mut TestAppContext, window: AnyWindowHandle, days: &str) {
    type_key(cx, window, 0, "placed_at");
    click(cx, window, "index-expires");
    type_in(cx, window, "index-after", days);
}

#[gpui_kit::test]
async fn documents_that_would_go_are_agreed_to_first(cx: &mut TestAppContext) {
    let shop = asking(cx, "expiring", placed(&[900, 800, 10, 1, 0])).await;
    let window = shop.window;
    expiring(cx, window, "730");
    act(cx, window, |window, _| {
        assert_eq!(label(window, "index-create"), "Create Index…");
        assert_eq!(label(window, "index-after-hint"), "after placed_at");
        assert_eq!(label(window, "index-unit"), "days");
    });
    click(cx, window, "index-create");
    appears(cx, window, "index-agree").await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "index-title"),
            "Create this index and delete 2 documents?"
        );
        assert_eq!(label(window, "index-place"), "on shop-dev");
        assert_eq!(
            label(window, "index-expired"),
            "2 of about 5 documents of qd_change_all_test.expiring are older than 730 days. The \
             server starts to delete them as soon as the index is ready, and they can't be brought \
             back."
        );
        assert_eq!(label(window, "index-type-name"), "Type expiring to confirm");
        assert_eq!(label(window, "index-create"), "Create Index and Delete");
        assert_eq!(window.find("index-create").disabled(), Some(true));
        assert!(label(window, "index-command").contains("expireAfterSeconds: 63072000"));
    });
    // Back has the form as it was.
    click(cx, window, "index-back");
    assert_eq!(said(cx, window, "index-create").unwrap(), "Create Index…");
    click(cx, window, "index-create");
    appears(cx, window, "index-agree").await;
    type_in(cx, window, "index-agree", "expirin");
    assert!(is_off(cx, window, "index-create"));
    type_in(cx, window, "index-agree", "expiring");
    // Enter creates nothing.
    press(cx, window, "enter");
    assert!(said(cx, window, "index-dialog").is_some());
    assert_eq!(shop.index_names(), ["_id_"]);
    created(cx, window, "placed_at_1").await;
    let index = shop.index("placed_at_1");
    let after = index.get("expireAfterSeconds").unwrap();
    assert_eq!(
        after.as_i32().map(i64::from).or(after.as_i64()),
        Some(63_072_000)
    );
    shop.end();
}

#[gpui_kit::test]
async fn an_index_that_deletes_nothing_yet_is_created_at_once(cx: &mut TestAppContext) {
    let shop = asking(cx, "fresh", placed(&[10, 1, 0])).await;
    let window = shop.window;
    expiring(cx, window, "730");
    created(cx, window, "placed_at_1").await;
    act(cx, window, |window, _| {
        let lines = told(window);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0], "No document is older than 730 days now.");
    });
    shop.end();
}

#[gpui_kit::test]
async fn the_unit_of_the_time_is_picked(cx: &mut TestAppContext) {
    let shop = asking(cx, "units", placed(&[0])).await;
    let window = shop.window;
    expiring(cx, window, "48");
    click(cx, window, "index-unit");
    click(cx, window, ("index-unit-item", 2usize));
    frame(cx, window);
    assert_eq!(said(cx, window, "index-unit").unwrap(), "hours");
    let command = said(cx, window, "index-command").unwrap();
    assert!(command.contains("expireAfterSeconds: 172800"), "{command}");
    click(cx, window, "index-create");
    line_starting(cx, window, "No document is older than 2 days now.").await;
    line_starting(cx, window, "Created ").await;
    shop.end();
}

#[gpui_kit::test]
async fn keys_are_suggested(cx: &mut TestAppContext) {
    let documents = vec![doc! { "_id": 1, "customer": { "name": "An" }, "status": "open" }];
    let shop = asking(cx, "suggested", documents).await;
    let window = shop.window;
    act(cx, window, |window, cx| window.input("sta", cx));
    settle(cx, window, "a suggestion", |window, _| {
        suggestions(window)
            .first()
            .is_some_and(|name| name == "status")
    })
    .await;
    // Enter takes the name, and the next one is for the form.
    press(cx, window, "enter");
    act(cx, window, |window, cx| {
        let editor = index_dialog(window, cx).read(cx).key_editor(0).cloned();
        assert_eq!(editor.unwrap().read(cx).value(), "status");
        assert!(suggestions(window).is_empty());
    });
    press(cx, window, "enter");
    line_starting(cx, window, "Created status_1 in ").await;
    assert_eq!(shop.index_names(), ["_id_", "status_1"]);
    shop.end();
}

#[gpui_kit::test]
async fn a_read_only_connection_says_why_it_creates_none(cx: &mut TestAppContext) {
    let setup = Setup {
        read_only: true,
        ..Setup::default()
    };
    let shop = Shop::with(cx, "guarded", orders(3), setup).await;
    let window = shop.window;
    shop.properties(cx).await;
    let why = off_because(cx, window, "create-index", "create-index-tooltip").await;
    assert_eq!(
        why,
        "Read-only connection. Turn off Read-only in Edit Connection to create or drop indexes."
    );
    shop.end();
}

#[gpui_kit::test]
async fn connecting_again_goes_on_to_the_dialog(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "back", orders(3)).await;
    let window = shop.window;
    shop.properties(cx).await;
    act(cx, window, |window, cx| {
        window.dispatch_action(Box::new(DisconnectConnection), cx)
    });
    label_starting(cx, window, "status-session", "Not connected").await;
    click(cx, window, "create-index");
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "reconnect-explanation"),
            "You disconnected from shop-dev. Connect again to create an index."
        );
        assert_eq!(label(window, "reconnect"), "Connect");
    });
    click(cx, window, "reconnect");
    appears(cx, window, "index-dialog").await;
    type_key(cx, window, 0, "status");
    created(cx, window, "status_1").await;
    shop.end();
}

#[gpui_kit::test]
async fn views_and_time_series_take_none(cx: &mut TestAppContext) {
    let shop = Shop::before(cx, "of_time", orders(3), Setup::default());
    for name in ["of_time_series", "of_time_view"] {
        let mut admin = shop.admin.lock().unwrap();
        CLIENTS.block_on(admin.ask(SHOP, doc! { "drop": name }));
    }
    let at = doc! { "timeField": "at" };
    shop.ask(doc! { "create": "of_time_series", "timeseries": at });
    let now = DateTime::now();
    let some = vec![doc! { "at": now, "n": 1 }];
    shop.ask(doc! { "insert": "of_time_series", "documents": some });
    shop.ask(doc! { "create": "of_time_view", "viewOn": "of_time", "pipeline": [] });
    let window = shop.window;

    shop.show(cx, "of_time_series").await;
    click(cx, window, "page-properties");
    appears(cx, window, "properties-title").await;
    let why = off_because(cx, window, "create-index", "create-index-tooltip").await;
    assert_eq!(
        why,
        "of_time_series is a time series. querydo does not create or drop its indexes."
    );
    shop.show(cx, "of_time_view").await;
    click(cx, window, "page-properties");
    appears(cx, window, "properties-title").await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "create-index"), "a view has no indexes")
    });
    shop.ask(doc! { "drop": "of_time_view" });
    shop.ask(doc! { "drop": "of_time_series" });
    shop.end();
}

/// In the smallest window the fields scroll, and the buttons are there.
#[gpui_kit::test]
async fn the_dialogs_fit_the_smallest_window(cx: &mut TestAppContext) {
    let shop = asking(cx, "low", placed(&[900, 0])).await;
    let window = shop.window;
    expiring(cx, window, "730");
    click(cx, window, "index-filters");
    type_condition(cx, window, "{placed_at: {$exists: true}}");
    at_each_size(cx, window, |window, _| {
        fits(
            window,
            "index-dialog",
            &["index-create", "index-cancel", "index-copy"],
        );
        holds(window, "index-dialog", "index-form");
    });
    click(cx, window, "index-create");
    appears(cx, window, "index-agree").await;
    at_each_size(cx, window, |window, _| {
        let buttons = ["index-create", "index-cancel", "index-back", "index-copy"];
        fits(window, "index-dialog", &buttons);
        holds(window, "index-dialog", "index-expired");
        holds(window, "index-dialog", "index-agree");
    });
    press(cx, window, "escape");
    shop.end();
}
