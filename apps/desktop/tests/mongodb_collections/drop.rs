//! Drop Collection… and Drop View….

use super::*;

const LOSES: &str = "All of its documents and indexes are deleted and can't be brought back.";

#[gpui_kit::test]
async fn a_collection_is_dropped_once_its_name_is_typed(cx: &mut TestAppContext) {
    let shop = listed(cx, orders(20), own("qd_app_dropped")).await;
    let window = shop.window;
    shop.ask(doc! { "create": "other" });
    shop.menu(cx, &["qd_app_dropped", "orders"]);
    act(cx, window, |window, _| {
        let items = ["menu-refresh", "menu-drop-collection"];
        assert_eq!(menu_items(window, &items), items, "the last one");
        assert_eq!(label(window, "menu-drop-collection"), "Drop Collection…");
    });
    press(cx, window, "escape");
    shop.drop_of(cx, "orders").await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "drop-collection-title"),
            "Drop collection orders of qd_app_dropped?"
        );
        assert_eq!(label(window, "drop-collection-place"), "on shop-dev");
        let facts = label(window, "drop-collection-facts");
        assert!(facts.starts_with("Documents about 20, "), "{facts}");
        assert!(facts.contains("Indexes 1, "), "{facts}");
        assert!(!facts.contains("Views"), "{facts}");
        assert_eq!(label(window, "drop-collection-command"), "db.orders.drop()");
        assert_eq!(label(window, "drop-collection-lost"), LOSES);
        for none in ["kept", "building", "unsaved", "database"] {
            let id = format!("drop-collection-{none}").leak();
            assert!(!shows(window, id), "{none}");
        }
        assert_eq!(
            label(window, "drop-collection-type-name"),
            "Type orders to confirm"
        );
        assert_eq!(label(window, "drop-collection-run"), "Drop Collection");
        assert_eq!(window.find("drop-collection-run").disabled(), Some(true));
    });
    click(cx, window, "drop-collection-copy");
    assert_eq!(clipboard(cx), "db.orders.drop()");
    // The field has the focus.
    act(cx, window, |window, cx| window.input("Orders", cx));
    assert!(is_off(cx, window, "drop-collection-run"));
    type_into(cx, window, "drop-collection-name", "orders ");
    assert!(is_off(cx, window, "drop-collection-run"));
    type_into(cx, window, "drop-collection-name", "orders");
    assert!(!is_off(cx, window, "drop-collection-run"));
    // Enter drops nothing.
    press(cx, window, "enter");
    pause(cx).await;
    assert!(said(cx, window, "drop-collection-dialog").is_some());
    assert_eq!(shop.there(), ["orders", "other"]);

    click(cx, window, "drop-collection-run");
    let told = toast(cx, window, "Dropped ").await;
    assert_eq!(told, "Dropped qd_app_dropped.orders.");
    no_dialog(cx, window);
    assert_eq!(shop.there(), ["other"]);
    shop.tree_loses(cx, &["shop-dev", "qd_app_dropped", "orders"])
        .await;
    // The one of another client came with it.
    tree_shows(cx, window, &["shop-dev", "qd_app_dropped", "other"]).await;
    let row = Some(("qd_app_dropped".to_owned(), String::new()));
    assert_eq!(row_of(cx, window), row);
    let entry = &recorded(cx, 1).await[0];
    assert_eq!((entry.status, entry.row_count), (Status::Ok, None));
    assert_eq!(command_of(entry), "db.orders.drop()");
    shop.end();
}

/// The server does not say that they are there.
#[gpui_kit::test]
async fn the_views_that_read_it_are_named(cx: &mut TestAppContext) {
    let shop = listed(cx, orders(3), own("qd_app_viewed")).await;
    let window = shop.window;
    shop.ask(doc! { "create": "names" });
    shop.has_view("paid", "orders", vec![doc! { "$match": { "total": 100 } }]);
    let join = doc! { "$lookup": {
        "from": "orders", "localField": "_id", "foreignField": "_id", "as": "orders",
    } };
    shop.has_view("joined", "names", vec![join]);
    shop.has_view("apart", "names", Vec::new());
    shop.drop_of(cx, "orders").await;
    act(cx, window, |window, _| {
        let facts = label(window, "drop-collection-facts");
        assert!(facts.ends_with("Views on it paid and joined"), "{facts}");
        assert_eq!(
            label(window, "drop-collection-lost"),
            format!(
                "{LOSES} The view paid stays, but will be empty. The view joined stays, without \
                 what it reads from orders."
            )
        );
        assert!(!shows(window, "drop-collection-database"));
    });
    shop.agree(cx, "orders");
    toast(cx, window, "Dropped qd_app_viewed.orders.").await;
    assert_eq!(shop.there(), ["apart", "joined", "names", "paid"]);
    tree_shows(cx, window, &["shop-dev", "qd_app_viewed", "paid"]).await;
    shop.end();
}

#[gpui_kit::test]
async fn a_view_goes_without_its_name_typed(cx: &mut TestAppContext) {
    let shop = Shop::before(cx, "orders", orders(3), production("qd_app_view"));
    let window = shop.window;
    shop.has_view("paid", "orders", Vec::new());
    shop.show(cx, "orders").await;
    shop.menu(cx, &["qd_app_view", "paid"]);
    act(cx, window, |window, _| {
        assert_eq!(label(window, "menu-drop-collection"), "Drop View…")
    });
    press(cx, window, "escape");
    shop.drop_of(cx, "paid").await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "drop-collection-title"),
            "Drop view paid of qd_app_view?"
        );
        assert_eq!(
            label(window, "drop-collection-kept"),
            "A view has no documents of its own. Those of orders stay."
        );
        assert_eq!(label(window, "drop-collection-command"), "db.paid.drop()");
        for none in ["facts", "lost", "type-name", "name"] {
            let id = format!("drop-collection-{none}").leak();
            assert!(!shows(window, id), "{none}");
        }
        assert!(drop_dialog(window, cx).read(cx).name_field().is_none());
        assert_eq!(label(window, "drop-collection-run"), "Drop in Production");
        assert_ne!(window.find("drop-collection-run").disabled(), Some(true));
    });
    press(cx, window, "enter");
    pause(cx).await;
    assert_eq!(shop.there(), ["orders", "paid"], "Enter drops nothing");
    click(cx, window, "drop-collection-run");
    toast(cx, window, "Dropped qd_app_view.paid.").await;
    assert_eq!(shop.there(), ["orders"]);
    assert_eq!(shop.count(doc! {}), 3);
    // The tab of what it read is as it was.
    assert_eq!(said(cx, window, "gone"), None);
    shop.end();
}

/// What it read was dropped before it.
#[gpui_kit::test]
async fn a_view_of_nothing_says_nothing_of_what_it_read(cx: &mut TestAppContext) {
    let shop = Shop::before(cx, "orders", orders(3), own("qd_app_orphan"));
    let window = shop.window;
    shop.has_view("paid", "orders", Vec::new());
    shop.show(cx, "orders").await;
    shop.dropped(cx, "orders").await;
    shop.drop_of(cx, "paid").await;
    assert_eq!(
        title(cx, window, "drop-collection-kept"),
        "A view has no documents of its own."
    );
    click(cx, window, "drop-collection-run");
    toast(cx, window, "Dropped qd_app_orphan.paid.").await;
    assert_eq!(shop.there(), Vec::<String>::new());
    shop.end();
}

#[gpui_kit::test]
async fn the_database_goes_with_its_last_collection(cx: &mut TestAppContext) {
    let mut shop = listed(cx, Vec::new(), own("qd_app_default")).await;
    let window = shop.window;
    shop.drop_of(cx, "orders").await;
    let gone = "qd_app_default has no other collection, so the database qd_app_default \
                disappears too.";
    assert_eq!(title(cx, window, "drop-collection-database"), gone);
    shop.agree(cx, "orders");
    toast(cx, window, "Dropped qd_app_default.orders.").await;
    shop.tree_loses(cx, &["shop-dev", "qd_app_default", "orders"])
        .await;
    // The one that the connection names is always listed: a collection can be made in it.
    shop.new_collection(cx).await;
    press(cx, window, "escape");

    shop.database = "qd_app_last";
    shop.ask(doc! { "create": "orders" });
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &["shop-dev"]);
        let id = reveal(window, ix, cx);
        window.right_click(id, cx);
        window.render_frame(cx);
        window.click("menu-refresh", cx);
    });
    tree_shows(cx, window, &["shop-dev", "qd_app_last"]).await;
    act(cx, window, |window, cx| {
        open_node(window, &["shop-dev", "qd_app_last"], cx)
    });
    tree_shows(cx, window, &["shop-dev", "qd_app_last", "orders"]).await;
    shop.drop_of(cx, "orders").await;
    act(cx, window, |window, _| {
        let facts = label(window, "drop-collection-facts");
        assert!(facts.starts_with("Documents none"), "{facts}");
        assert!(!shows(window, "drop-collection-lost"), "it has none");
        assert_eq!(
            label(window, "drop-collection-database"),
            "qd_app_last has no other collection, so the database qd_app_last disappears too."
        );
    });
    shop.agree(cx, "orders");
    toast(cx, window, "Dropped qd_app_last.orders.").await;
    shop.tree_loses(cx, &["shop-dev", "qd_app_last"]).await;
    let picked = cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        matches!(selected(window, cx), Some(NodeKey::Connection(_)))
    });
    assert!(picked.unwrap(), "the row above it is picked");
    shop.end();
}

/// The server gives up the index, and both dialogs of the app say so.
#[gpui_kit::test]
async fn an_index_being_built_stops_with_it(cx: &mut TestAppContext) {
    let shop = listed(cx, Vec::new(), own("qd_app_building")).await;
    let window = shop.window;
    has_places(&shop);
    let index = doc! { "key": { "at": "2dsphere" }, "name": "by_place" };
    let create = doc! { "createIndexes": "orders", "indexes": [index] };
    // The server names the builds of others only to an administrator.
    let other = std::thread::spawn(move || {
        CLIENTS.block_on(async {
            let mut admin = Server::Main.admin("qd").await;
            admin.ask("qd_app_building", create).await
        })
    });
    let since = Instant::now();
    let is_building = || {
        let asked = doc! { "currentOp": true, "command.createIndexes": "orders" };
        let mut admin = shop.admin.lock().unwrap();
        let answer = CLIENTS.block_on(admin.run("admin", asked));
        !answer.get_array("inprog").unwrap().is_empty()
    };
    while !is_building() {
        assert!(since.elapsed() < Duration::from_secs(60), "it never began");
        std::thread::sleep(Duration::from_millis(50));
    }
    shop.drop_of(cx, "orders").await;
    assert_eq!(
        title(cx, window, "drop-collection-building"),
        "The server is building the index by_place on it now. That stops too."
    );
    shop.agree(cx, "orders");
    toast(cx, window, "Dropped qd_app_building.orders.").await;
    let refused = other.join().unwrap();
    assert!(refused.get_f64("ok").is_ok_and(|ok| ok < 1.0), "{refused}");
    shop.end();
}

#[gpui_kit::test]
async fn edits_not_saved_are_told_before(cx: &mut TestAppContext) {
    let shop = Shop::with(cx, "orders", orders(5), own("qd_app_edited")).await;
    let window = shop.window;
    for (row, told) in [
        (0, "The tab orders has unsaved changes in 1 document."),
        (1, "The tab orders has unsaved changes in 2 documents."),
    ] {
        edit(cx, window, row, STATUS, "sent");
        shop.drop_of(cx, "orders").await;
        let unsaved = title(cx, window, "drop-collection-unsaved");
        assert_eq!(unsaved, format!("{told} They can't be saved any more."));
        press(cx, window, "escape");
        no_dialog(cx, window);
    }
    // Cancel leaves them as they were.
    let title = said(cx, window, "edit-bar");
    assert!(title.is_some(), "still to be saved");
    shop.dropped(cx, "orders").await;
    act(cx, window, |window, cx| {
        assert!(!view_of(window, cx, |view, cx| view.has_edits(cx)));
        assert!(shows(window, "gone"));
    });
    // Nothing asks about them any more.
    act(cx, window, |window, cx| {
        window.dispatch_action(Box::new(CloseTab), cx)
    });
    act(cx, window, |window, _| {
        assert_eq!(tab_ix(window, "orders"), None)
    });
    shop.end();
}

/// What the app is writing would go into a collection made anew by the write itself.
#[gpui_kit::test]
async fn none_is_dropped_while_the_app_writes_to_it(cx: &mut TestAppContext) {
    let shop = Shop::with(cx, "orders", orders(20), own("qd_app_busy")).await;
    let window = shop.window;
    shop.filter(cx, "{status: 'open'}").await;
    let held = shop.hold(15);
    click(cx, window, "change-all");
    click(cx, window, "change-all-update");
    act(cx, window, |window, cx| {
        let main = main_window(window, cx).read(cx);
        let editor = main.bulk_dialog().unwrap().read(cx).editor().unwrap();
        let editor = editor.clone();
        put(window, cx, &editor, "{$set: {status: 'sent'}}");
    });
    press(cx, window, "cmd-enter");
    appears(cx, window, "bulk-run").await;
    click(cx, window, "bulk-run");
    appears(cx, window, "bulk-bar").await;
    shop.menu(cx, &["qd_app_busy", "orders"]);
    let why = why_off(cx, window, "menu-drop-collection");
    assert!(
        why.contains("querydo is writing to orders. Wait until that is done."),
        "{why}"
    );
    press(cx, window, "escape");
    held.let_go();
    appears(cx, window, "bulk-told").await;
    shop.menu(cx, &["qd_app_busy", "orders"]);
    assert!(!is_off(cx, window, "menu-drop-collection"));
    press(cx, window, "escape");
    shop.end();
}

#[gpui_kit::test]
async fn one_that_is_gone_already_leaves_the_tree(cx: &mut TestAppContext) {
    let shop = listed(cx, orders(2), own("qd_app_before")).await;
    let window = shop.window;
    shop.ask(doc! { "create": "other" });
    // Before the review, and after it.
    shop.ask(doc! { "drop": "orders" });
    shop.drop_of(cx, "orders").await;
    let gone = "qd_app_before.orders is gone already. Nothing was dropped.";
    act(cx, window, |window, _| {
        assert_eq!(label(window, "drop-collection-error"), gone);
        assert!(!shows(window, "drop-collection-name"));
        assert!(!shows(window, "drop-collection-run"));
    });
    shop.tree_loses(cx, &["shop-dev", "qd_app_before", "orders"])
        .await;
    press(cx, window, "enter");
    no_dialog(cx, window);

    tree_shows(cx, window, &["shop-dev", "qd_app_before", "other"]).await;
    shop.ask(doc! { "create": "third" });
    shop.drop_of(cx, "other").await;
    shop.ask(doc! { "drop": "other" });
    shop.agree(cx, "other");
    appears(cx, window, "drop-collection-error").await;
    assert_eq!(
        title(cx, window, "drop-collection-error"),
        "qd_app_before.other is gone already. Nothing was dropped."
    );
    click(cx, window, "drop-collection-close");
    no_dialog(cx, window);
    shop.tree_loses(cx, &["shop-dev", "qd_app_before", "other"])
        .await;
    recorded(cx, 0).await;
    shop.end();
}

/// The documents of the new one are none that the user agreed to lose.
#[gpui_kit::test]
async fn one_that_was_replaced_since_is_kept(cx: &mut TestAppContext) {
    let shop = listed(cx, orders(2), own("qd_app_replaced")).await;
    let window = shop.window;
    shop.drop_of(cx, "orders").await;
    shop.ask(doc! { "drop": "orders" });
    shop.ask(doc! { "insert": "orders", "documents": orders(7) });
    shop.agree(cx, "orders");
    appears(cx, window, "drop-collection-error").await;
    assert_eq!(
        title(cx, window, "drop-collection-error"),
        "qd_app_replaced.orders is not as you reviewed it: someone replaced it. Nothing was \
         dropped."
    );
    assert_eq!(shop.count(doc! {}), 7);
    // Another look is one of the new one.
    press(cx, window, "escape");
    shop.drop_of(cx, "orders").await;
    let facts = title(cx, window, "drop-collection-facts");
    assert!(facts.starts_with("Documents about 7, "), "{facts}");
    shop.agree(cx, "orders");
    toast(cx, window, "Dropped qd_app_replaced.orders.").await;
    shop.end();
}

/// The server waits for the other client, the app five seconds; it says so where the user is.
#[gpui_kit::test]
async fn one_in_use_is_told_in_the_dialog_or_by_a_toast(cx: &mut TestAppContext) {
    let shop = listed(cx, orders(20), own("qd_app_held")).await;
    let window = shop.window;
    let held = shop.hold(3);
    let start = "qd_app_held.orders was not dropped: ";
    shop.drop_of(cx, "orders").await;
    shop.agree(cx, "orders");
    act(cx, window, |window, _| {
        assert_eq!(label(window, "drop-collection-waiting"), "Dropping orders");
        assert_eq!(label(window, "drop-collection-cancel"), "Close");
        assert_eq!(window.find("drop-collection-run").disabled(), Some(true));
    });
    appears(cx, window, "drop-collection-error").await;
    let why = title(cx, window, "drop-collection-error");
    assert!(why.starts_with(start), "{why}");
    press(cx, window, "enter");
    no_dialog(cx, window);

    shop.drop_of(cx, "orders").await;
    shop.agree(cx, "orders");
    click(cx, window, "drop-collection-cancel");
    no_dialog(cx, window);
    assert_eq!(toast(cx, window, start).await, why);
    held.let_go();
    assert_eq!(shop.count(doc! {}), 20);
    let entries = recorded(cx, 2).await;
    for entry in &entries {
        assert_eq!(entry.status, Status::Error);
        assert_eq!(command_of(entry), "db.orders.drop()");
        assert!(entry.error.is_some());
    }
    tree_shows(cx, window, &["shop-dev", "qd_app_held", "orders"]).await;
    shop.end();
}

/// The dialog is closed while the server drops it: the tab, the tree and a toast say so.
#[gpui_kit::test]
async fn the_end_is_told_when_the_dialog_is_closed(cx: &mut TestAppContext) {
    let shop = Shop::with(cx, "orders", orders(4), own("qd_app_left")).await;
    let window = shop.window;
    shop.ask(doc! { "create": "other" });
    shop.drop_of(cx, "orders").await;
    type_into(cx, window, "drop-collection-name", "orders");
    act(cx, window, |window, cx| {
        window.click("drop-collection-run", cx);
        window.render_frame(cx);
        window.click("drop-collection-cancel", cx);
    });
    no_dialog(cx, window);
    toast(cx, window, "Dropped qd_app_left.orders.").await;
    shop.tree_loses(cx, &["shop-dev", "qd_app_left", "orders"])
        .await;
    assert!(said(cx, window, "gone").is_some());
    shop.end();
}

#[gpui_kit::test]
async fn what_can_not_be_dropped_says_why(cx: &mut TestAppContext) {
    let shop = listed(cx, orders(1), own("qd_app_refused")).await;
    let window = shop.window;
    shop.ask(doc! { "create": "times", "timeseries": { "timeField": "at" } });
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &["shop-dev", "qd_app_refused"]);
        reveal(window, ix, cx);
    });
    shop.menu(cx, &["qd_app_refused"]);
    click(cx, window, "menu-refresh");
    tree_shows(cx, window, &["shop-dev", "qd_app_refused", "times"]).await;
    shop.menu(cx, &["qd_app_refused", "times"]);
    let why = why_off(cx, window, "menu-drop-collection");
    assert!(
        why.contains("times is a time series, which querydo does not drop."),
        "{why}"
    );
    press(cx, window, "escape");
    no_dialog(cx, window);
    shop.end();

    let setup = Setup {
        read_only: true,
        ..own("qd_app_reads")
    };
    let shop = listed(cx, orders(1), setup).await;
    shop.menu(cx, &["qd_app_reads", "orders"]);
    assert!(is_off(cx, shop.window, "menu-drop-collection"));
    shop.end();
}

/// A command on its way when the connection drops: the server is asked, and the dialog says it.
#[gpui_kit::test]
async fn a_lost_connection_is_told(cx: &mut TestAppContext) {
    let proxy = proxy();
    let setup = Setup {
        port: Some(proxy.port()),
        ..own("qd_app_parted")
    };
    let shop = listed(cx, orders(3), setup).await;
    let window = shop.window;
    shop.drop_of(cx, "orders").await;
    let held = shop.hold(1);
    shop.agree(cx, "orders");
    pause(cx).await;
    proxy.cut();
    appears(cx, window, "drop-collection-error").await;
    let why = title(cx, window, "drop-collection-error");
    assert!(why.starts_with("The connection was lost"), "{why}");
    assert!(why.contains("qd_app_parted.orders"), "{why}");
    press(cx, window, "enter");
    held.let_go();
    shop.end();
}

/// The question goes before the server has said what goes with the collection.
#[gpui_kit::test]
async fn escape_does_not_wait_for_the_server(cx: &mut TestAppContext) {
    let proxy = proxy();
    let setup = Setup {
        port: Some(proxy.port()),
        ..own("qd_app_slow")
    };
    let shop = listed(cx, orders(3), setup).await;
    let window = shop.window;
    proxy.freeze();
    shop.menu(cx, &["qd_app_slow", "orders"]);
    click(cx, window, "menu-drop-collection");
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "drop-collection-waiting"),
            "Asking the server what goes with it"
        );
        assert_eq!(window.find("drop-collection-copy").disabled(), Some(true));
    });
    // The name typed meanwhile agrees to nothing yet.
    type_into(cx, window, "drop-collection-name", "orders");
    assert!(is_off(cx, window, "drop-collection-run"));
    press(cx, window, "escape");
    no_dialog(cx, window);
    proxy.thaw();
    pause(cx).await;
    no_dialog(cx, window);
    assert_eq!(shop.there(), ["orders"]);
    shop.end();
}

#[gpui_kit::test]
async fn the_question_fits_the_smallest_window(cx: &mut TestAppContext) {
    let shop = listed(cx, orders(9), production("qd_app_small")).await;
    let window = shop.window;
    for n in 0..12 {
        shop.has_view(&format!("a_view_of_the_orders_{n}"), "orders", Vec::new());
    }
    shop.drop_of(cx, "orders").await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "drop-collection-place"), "on shop-dev Prod");
        assert_eq!(label(window, "drop-collection-run"), "Drop in Production");
        let lost = label(window, "drop-collection-lost");
        assert!(
            lost.contains("and 7 more stay, but will be empty."),
            "{lost}"
        );
    });
    at_each_size(cx, window, |window, _| {
        let buttons = [
            "drop-collection-run",
            "drop-collection-cancel",
            "drop-collection-copy",
        ];
        fits(window, "drop-collection-dialog", &buttons);
        holds(window, "drop-collection-dialog", "drop-collection-name");
    });
    press(cx, window, "escape");
    no_dialog(cx, window);
    assert_eq!(shop.there().len(), 13);
    shop.end();
}
