//! The button, the text of a change, and what the user agrees to.

use gpui_kit::OwnedMenuItem;

use super::*;

fn tooltip(cx: &mut TestAppContext, window: AnyWindowHandle) -> Option<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let id = "change-all-tooltip";
        window.try_find(id).is_some().then(|| label(window, id))
    })
    .unwrap()
}

/// Why the button is off, as the mouse over it finds out.
async fn off_because(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    act(cx, window, |window, cx| {
        assert_eq!(window.find("change-all").disabled(), Some(true));
        assert!(!window.is_action_available(&UpdateAll, cx));
        assert!(!window.is_action_available(&DeleteAll, cx));
        window.hover("result-rows", cx);
        window.hover("change-all", cx);
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(why) = tooltip(cx, window) {
            return why;
        }
        assert!(Instant::now() < deadline, "no tooltip");
        cx.executor().timer(Duration::from_millis(20)).await;
    }
}

#[gpui_kit::test]
async fn the_button_offers_what_the_filter_found(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "button", orders(3)).await;
    let window = shop.window;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "change-all"), "Change All");
        assert!(window.is_action_available(&UpdateAll, cx));
        assert!(window.is_action_available(&DeleteAll, cx));
        let field = window.find("documents-filter").bounds();
        let button = window.find("change-all").bounds();
        assert!(button.left() > field.right(), "after the field it is about");
    });
    click(cx, window, "change-all");
    act(cx, window, |window, _| {
        assert_eq!(label(window, "change-all-update"), "Update All Documents…");
        assert_eq!(label(window, "change-all-delete"), "Delete All Documents…");
    });
    press(cx, window, "escape");
    assert_eq!(said(cx, window, "change-all-menu"), None);
    shop.filter(cx, "{_id: {$gt: 0}}").await;
    click(cx, window, "change-all");
    act(cx, window, |window, _| {
        assert_eq!(label(window, "change-all-update"), "Update All Matching…");
        assert_eq!(label(window, "change-all-delete"), "Delete All Matching…");
    });
    press(cx, window, "escape");

    // The Edit menu does the same, in the same words.
    let menus = cx.update(|cx| cx.get_menus()).unwrap();
    let edit = menus.iter().find(|menu| menu.name == "Edit").unwrap();
    let items = edit.items.iter().filter_map(|item| match item {
        OwnedMenuItem::Action { name, .. } => Some(name.as_str()),
        _ => None,
    });
    let items: Vec<&str> = items.filter(|name| name.contains(" All ")).collect();
    assert_eq!(items, ["Update All Matching…", "Delete All Matching…"]);
    act(cx, window, |window, cx| {
        window.dispatch_action(Box::new(UpdateAll), cx)
    });
    let title = said(cx, window, "bulk-title").unwrap();
    assert_eq!(title, "Update documents in qd_change_all_test.button");
    act(cx, window, |window, cx| {
        assert!(!window.is_action_available(&UpdateAll, cx), "it is open")
    });
    press(cx, window, "escape");
    assert_eq!(said(cx, window, "bulk-dialog"), None);

    // Only Data has what the button is about.
    for page in ["page-pipeline", "page-properties"] {
        click(cx, window, page);
        act(cx, window, |window, cx| {
            assert!(window.try_find("change-all").is_none(), "{page}");
            assert!(!window.is_action_available(&DeleteAll, cx));
        });
    }
    shop.end();
}

#[gpui_kit::test]
async fn edits_not_saved_come_first(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "edited", orders(3)).await;
    let window = shop.window;
    for (row, why) in [
        (0, "1 document is not saved. Save or discard it first."),
        (1, "2 documents are not saved. Save or discard them first."),
    ] {
        edit(cx, window, row, STATUS, "sent");
        assert_eq!(off_because(cx, window).await, why);
    }
    shop.end();
}

#[gpui_kit::test]
async fn a_read_only_connection_changes_nothing(cx: &mut TestAppContext) {
    let setup = Setup {
        read_only: true,
        ..Setup::default()
    };
    let shop = Shop::with(cx, "read_only", orders(3), setup).await;
    assert_eq!(
        off_because(cx, shop.window).await,
        "Read-only connection. Turn off Read-only in Edit Connection to change documents."
    );
    shop.end();
}

#[gpui_kit::test]
async fn views_and_time_series_are_not_changed_here(cx: &mut TestAppContext) {
    let shop = Shop::before(cx, "viewed", orders(3), Setup::default());
    let window = shop.window;
    for extra in ["viewed_open", "viewed_times"] {
        let mut admin = shop.admin.lock().unwrap();
        CLIENTS.block_on(admin.ask(SHOP, doc! { "drop": extra }));
    }
    shop.ask(doc! {
        "create": "viewed_open", "viewOn": "viewed",
        "pipeline": [{ "$match": { "status": "open" } }],
    });
    shop.ask(doc! { "create": "viewed_times", "timeseries": { "timeField": "at" } });
    let at = bson::DateTime::from_millis(0);
    shop.ask(doc! { "insert": "viewed_times", "documents": [{ "at": at, "n": 1 }] });
    shop.show(cx, "viewed_open").await;
    assert_eq!(
        off_because(cx, window).await,
        "viewed_open is a view. Open viewed to change its documents."
    );
    shop.show(cx, "viewed_times").await;
    assert_eq!(
        off_because(cx, window).await,
        "viewed_times is a time series. The server does not let its documents be changed this way."
    );
    for extra in ["viewed_open", "viewed_times"] {
        shop.ask(doc! { "drop": extra });
    }
    shop.end();
}

/// The text is read while it is typed, and nothing is asked of the server.
#[gpui_kit::test]
async fn a_change_that_cannot_be_read_says_why(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "composed", orders(3)).await;
    let window = shop.window;
    shop.filter(cx, "{status: 'open'}").await;
    choose(cx, window, "change-all-update");
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "bulk-place"), "on shop-dev");
        assert_eq!(label(window, "bulk-filter"), "{status: 'open'}");
        assert_eq!(
            label(window, "bulk-filter-hint"),
            "The filter that ran in this tab."
        );
        assert!(window.try_find("bulk-other-typed").is_none());
        let dialog = dialog(window, cx);
        let editor = dialog.read(cx).editor().unwrap().read(cx);
        assert_eq!(editor.value(), "{$set: {}}");
        assert_eq!(editor.cursor(), 8, "inside the braces");
        assert!(editor.focus_handle(cx).is_focused(window));
    });
    // The text it starts with changes nothing, which is no mistake yet.
    assert!(is_off(cx, window, "bulk-review-button"));
    press(cx, window, "cmd-enter");
    assert_eq!(said(cx, window, "bulk-problem"), None);
    assert!(said(cx, window, "bulk-title").is_some());

    // A mistake is said once the typing stops, or when ⌘↵ asks to go on.
    write_change(cx, window, "{status: 'cancelled'}");
    assert!(is_off(cx, window, "bulk-review-button"));
    assert_eq!(said(cx, window, "bulk-problem"), None);
    cx.executor().advance_clock(Duration::from_millis(750));
    let wrong = "This would replace whole documents. Put the keys in $set, as in {$set: {status: \
                 'cancelled'}}.";
    assert_eq!(said(cx, window, "bulk-problem").unwrap(), wrong);
    write_change(cx, window, "{$set: {_id: 5}}");
    assert_eq!(said(cx, window, "bulk-problem"), None, "typed again");
    press(cx, window, "cmd-enter");
    let problem = said(cx, window, "bulk-problem").unwrap();
    assert_eq!(problem, "_id can't be changed.");

    write_change(cx, window, "{$set: {status: 'sent'}}");
    assert_eq!(said(cx, window, "bulk-problem"), None);
    assert!(!is_off(cx, window, "bulk-review-button"));
    // A new line is a new line.
    press(cx, window, "enter");
    act(cx, window, |window, cx| {
        assert!(window.try_find("bulk-review-button").is_some());
        let editor = dialog(window, cx).read(cx).editor().unwrap().clone();
        assert!(editor.read(cx).value().contains('\n'));
    });
    press(cx, window, "escape");
    assert_eq!(said(cx, window, "bulk-dialog"), None);
    assert_eq!(shop.count(doc! { "status": "open" }), 3);
    shop.end();
}

/// `Tab` leaves the editor for the buttons; with the menu of suggestions open it takes an item.
#[gpui_kit::test]
async fn operators_and_keys_are_suggested(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "suggested", orders(3)).await;
    let window = shop.window;
    choose(cx, window, "change-all-update");
    let offered = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            suggestions(window)
        })
        .unwrap()
    };
    act(cx, window, |window, cx| type_text(window, "st", cx));
    settle(cx, window, "the keys", |window, _| {
        suggestions(window).contains(&"status".to_owned())
    })
    .await;
    press(cx, window, "tab");
    let text = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| {
            let editor = dialog(window, cx).read(cx).editor().unwrap().clone();
            editor.read(cx).value().to_string()
        })
        .unwrap()
    };
    assert!(text(cx).starts_with("{$set: {status"), "{}", text(cx));

    act(cx, window, |window, cx| {
        let editor = dialog(window, cx).read(cx).editor().unwrap().clone();
        put(window, cx, &editor, "{");
        type_text(window, "$", cx);
    });
    settle(cx, window, "the operators", |window, _| {
        suggestions(window).contains(&"$set".to_owned())
    })
    .await;
    let operators = offered(cx);
    assert!(operators.contains(&"$unset".to_owned()), "{operators:?}");
    // Esc shuts the menu first, then the dialog.
    press(cx, window, "escape");
    assert_eq!(offered(cx), [""; 0]);
    assert!(said(cx, window, "bulk-dialog").is_some());
    let before = text(cx);
    press(cx, window, "tab");
    act(cx, window, |window, cx| {
        let editor = dialog(window, cx).read(cx).editor().unwrap().clone();
        assert!(!editor.focus_handle(cx).is_focused(window));
    });
    assert_eq!(text(cx), before);
    press(cx, window, "escape");
    assert_eq!(said(cx, window, "bulk-dialog"), None);
    shop.end();
}

/// What is typed in FILTER and has not run found nothing that the user saw.
#[gpui_kit::test]
async fn the_filter_that_ran_is_the_one_used(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "ran", orders(10)).await;
    let window = shop.window;
    shop.filter(cx, "{_id: {$lt: 4}}").await;
    shop.type_filter(cx, "{}");
    choose(cx, window, "change-all-update");
    assert_eq!(said(cx, window, "bulk-filter").unwrap(), "{_id: {$lt: 4}}");
    assert_eq!(
        said(cx, window, "bulk-other-typed").unwrap(),
        "The FILTER box has other text that has not run. It is not used here."
    );
    write_change(cx, window, "{$set: {status: 'sent'}}");
    click(cx, window, "bulk-review-button");
    reviewed(cx, window).await;
    let title = said(cx, window, "bulk-title").unwrap();
    assert_eq!(title, "Update 4 documents in qd_change_all_test.ran?");
    assert_eq!(
        said(cx, window, "bulk-command").unwrap(),
        "db.ran.updateMany(\n  {_id: {$lt: 4}},\n  {$set: {status: 'sent'}})"
    );
    press(cx, window, "escape");
    shop.end();
}

#[gpui_kit::test]
async fn an_update_is_read_before_it_runs(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "reviewed", orders(20)).await;
    let window = shop.window;
    shop.filter(cx, "{_id: {$gte: 8}}").await;
    let change = "{$set: {status: 'sent'}, $inc: {total: 10, coupon: 1}}";
    review(cx, window, change).await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "bulk-title"),
            "Update 12 documents in qd_change_all_test.reviewed?"
        );
        assert_eq!(
            label(window, "bulk-place"),
            "on shop-dev, in one transaction: all of them are changed, or none."
        );
        assert_eq!(label(window, "bulk-sample-title"), "First 5 documents");
        assert_eq!(label(window, "bulk-run"), "Update 12 Documents");
        assert_ne!(window.find("bulk-run").disabled(), Some(true));
        for warning in [
            "bulk-refused",
            "bulk-every",
            "bulk-production",
            "bulk-no-transactions",
            "bulk-type-name",
        ] {
            assert!(window.try_find(warning).is_none(), "{warning}");
        }
    });
    let rows = samples(cx, window);
    assert_eq!(rows.len(), 15, "three keys of five documents");
    assert_eq!(rows[0], "8 · status · 'open' · 'sent'");
    assert_eq!(rows[1..3], ["total · 100 · 110", "coupon · no key · 1"]);
    assert_eq!(rows[3], "9 · status · 'open' · 'sent'");
    assert_eq!(shop.count(doc! { "status": "sent" }), 0);

    // Enter runs nothing here, and Back finds the text as it was.
    press(cx, window, "enter");
    pause(cx).await;
    assert!(said(cx, window, "bulk-run").is_some());
    click(cx, window, "bulk-copy");
    let command = clipboard(cx);
    assert_eq!(command, said(cx, window, "bulk-command").unwrap());
    click(cx, window, "bulk-back");
    act(cx, window, |window, cx| {
        let editor = dialog(window, cx).read(cx).editor().unwrap().clone();
        assert_eq!(editor.read(cx).value(), change);
        assert!(editor.focus_handle(cx).is_focused(window));
    });
    press(cx, window, "cmd-enter");
    reviewed(cx, window).await;
    assert_eq!(shop.count(doc! { "status": "sent" }), 0);
    press(cx, window, "escape");
    assert_eq!(said(cx, window, "bulk-dialog"), None);
    assert_eq!(shop.count(doc! { "status": "sent" }), 0);
    shop.end();
}

/// What the server would refuse is said before anything is written.
#[gpui_kit::test]
async fn samples_say_what_would_be_refused(cx: &mut TestAppContext) {
    let documents = vec![
        doc! { "_id": 1, "total": 10, "items": [1, 2], "address": { "city": "Hue" } },
        doc! { "_id": 2, "total": "ten", "items": [], "address": { "city": "Hue", "zip": 7 } },
    ];
    let shop = Shop::open(cx, "refusals", documents).await;
    let window = shop.window;
    shop.filter(cx, "{_id: {$gt: 0}}").await;
    review(cx, window, "{$inc: {total: 1}}").await;
    assert_eq!(
        samples(cx, window),
        [
            "1 · total · 10 · 11",
            "2 · total · 'ten' · refused: not a number"
        ]
    );
    let title = said(cx, window, "bulk-sample-title").unwrap();
    assert_eq!(title, "All 2 documents");
    assert_eq!(
        said(cx, window, "bulk-refused").unwrap(),
        "1 of these 2 documents would be refused: $inc needs a number."
    );
    click(cx, window, "bulk-back");
    write_change(cx, window, "{$push: {items: 3}, $set: {address: {}}}");
    press(cx, window, "cmd-enter");
    reviewed(cx, window).await;
    let rows = samples(cx, window);
    assert!(
        rows.contains(&"1 · items · array · 2 · not shown before the update".to_owned())
            || rows.contains(&"items · array · 2 · not shown before the update".to_owned()),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.ends_with("address · object · 2 · object · 0")),
        "{rows:?}"
    );
    press(cx, window, "escape");
    shop.end();
}

#[gpui_kit::test]
async fn nothing_that_matches_is_nothing_to_agree_to(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "none", orders(3)).await;
    let window = shop.window;
    shop.filter(cx, "{status: 'open'}").await;
    shop.theirs(doc! {}, doc! { "$set": { "status": "sent" } });
    review(cx, window, "{$set: {total: 0}}").await;
    let none = "No documents match this filter, so there is nothing to update.";
    assert_eq!(said(cx, window, "bulk-said").unwrap(), none);
    assert!(said(cx, window, "bulk-run").is_none());
    click(cx, window, "bulk-back");
    press(cx, window, "cmd-enter");
    reviewed(cx, window).await;
    press(cx, window, "enter");
    assert_eq!(said(cx, window, "bulk-dialog"), None, "Close is its button");

    choose(cx, window, "change-all-delete");
    reviewed(cx, window).await;
    let none = "No documents match this filter, so there is nothing to delete.";
    assert_eq!(said(cx, window, "bulk-said").unwrap(), none);
    assert!(said(cx, window, "bulk-back").is_none(), "nothing was typed");
    click(cx, window, "bulk-dialog-close");
    assert_eq!(shop.count(doc! {}), 3);
    shop.end();
}

/// Without a filter the name is typed, wherever the server is.
#[gpui_kit::test]
async fn every_document_takes_the_name(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "every", orders(7)).await;
    let window = shop.window;
    choose(cx, window, "change-all-update");
    assert_eq!(
        said(cx, window, "bulk-filter").unwrap(),
        "No filter ran in this tab, so every document is updated."
    );
    press(cx, window, "escape");
    choose(cx, window, "change-all-delete");
    reviewed(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "bulk-title"),
            "Delete all 7 documents of qd_change_all_test.every?"
        );
        assert_eq!(label(window, "bulk-command"), "db.every.deleteMany({})");
        assert_eq!(
            label(window, "bulk-every"),
            "No filter ran in this tab, so every document is deleted and can't be brought back. \
             The collection and its indexes stay."
        );
        assert!(window.try_find("bulk-sample-title").is_none());
        assert_eq!(label(window, "bulk-type-name"), "Type every to confirm");
        let field = dialog(window, cx).read(cx).name_field().unwrap().clone();
        assert!(field.focus_handle(cx).is_focused(window));
    });
    for wrong in ["", "ever", "Every", "every ", "qd_change_all_test.every"] {
        type_name(cx, window, wrong);
        assert!(is_off(cx, window, "bulk-run"), "{wrong:?}");
        press(cx, window, "enter");
    }
    type_name(cx, window, "every");
    assert!(!is_off(cx, window, "bulk-run"));
    // Enter in the field is not the button.
    press(cx, window, "enter");
    pause(cx).await;
    assert!(said(cx, window, "bulk-run").is_some());
    assert_eq!(shop.count(doc! {}), 7);
    click(cx, window, "bulk-run");
    let text = told(cx, window).await;
    assert!(text.starts_with("Deleted 7 documents in "), "{text}");
    assert_eq!(shop.count(doc! {}), 0);
    shop.end();
}

/// Production is asked twice: the name, whatever the filter, and a button that says where.
#[gpui_kit::test]
async fn production_takes_the_name(cx: &mut TestAppContext) {
    let [production, ..] = Environment::built_in();
    let setup = Setup {
        environment: Some(production),
        ..Setup::default()
    };
    let shop = Shop::with(cx, "production", orders(7), setup).await;
    let window = shop.window;
    shop.filter(cx, "{_id: {$lt: 3}}").await;
    review(cx, window, "{$set: {status: 'sent'}}").await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "bulk-place"),
            "on shop-dev Prod, in one transaction: all of them are changed, or none."
        );
        assert_eq!(
            label(window, "bulk-production"),
            "This writes to Production at once and can't be undone."
        );
        assert_eq!(label(window, "bulk-run"), "Update in Production");
        assert_eq!(window.find("bulk-run").disabled(), Some(true));
    });
    type_name(cx, window, "production");
    click(cx, window, "bulk-run");
    let text = told(cx, window).await;
    assert!(text.starts_with("Updated 3 documents in "), "{text}");
    assert_eq!(shop.count(doc! { "status": "sent" }), 3);

    choose(cx, window, "change-all-delete");
    reviewed(cx, window).await;
    assert_eq!(
        said(cx, window, "bulk-run").unwrap(),
        "Delete in Production"
    );
    let rows = samples(cx, window);
    assert_eq!(rows, ["0 · sent · 100", "1 · sent · 100", "2 · sent · 100"]);
    press(cx, window, "escape");
    shop.end();
}

/// In the smallest window the command and the samples scroll; what is warned about, the name and
/// the buttons are there.
#[gpui_kit::test]
async fn the_dialogs_fit_the_smallest_window(cx: &mut TestAppContext) {
    let [production, ..] = Environment::built_in();
    let setup = Setup {
        environment: Some(production),
        ..Setup::default()
    };
    let shop = Shop::with(cx, "low", orders(10_001), setup).await;
    let window = shop.window;
    shop.filter(cx, "{status: 'open'}").await;
    choose(cx, window, "change-all-update");
    write_change(cx, window, "{status: 'sent'}");
    press(cx, window, "cmd-enter");
    at_each_size(cx, window, |window, _| {
        fits(
            window,
            "bulk-dialog",
            &["bulk-review-button", "bulk-cancel"],
        );
    });
    write_change(
        cx,
        window,
        "{$set: {status: 'sent', a: 1, b: 2, c: 3, d: 4}, $inc: {total: 10}}",
    );
    press(cx, window, "cmd-enter");
    reviewed(cx, window).await;
    at_each_size(cx, window, |window, _| {
        fits(
            window,
            "bulk-dialog",
            &["bulk-copy", "bulk-back", "bulk-run", "bulk-production"],
        );
        holds(window, "bulk-dialog", "bulk-name");
        holds(window, "bulk-dialog", "bulk-review");
        let read = window.find("bulk-review").bounds();
        assert!(read.size.height > gpui_kit::px(40.), "{read:?}");
    });
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "bulk-place"),
            "on shop-dev Prod, in groups. If the server refuses a document, querydo stops, says \
             how many were changed, and can go on with the rest."
        );
    });
    press(cx, window, "escape");
    shop.end();
}
