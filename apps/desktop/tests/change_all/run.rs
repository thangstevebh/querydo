//! The run in the tab: what the grid shows after it, and going on with one that stopped.

use super::*;

#[gpui_kit::test]
async fn an_update_leaves_the_rows_in_their_places(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "updated", orders(20)).await;
    let window = shop.window;
    shop.filter(cx, "{status: 'open', _id: {$gte: 8}}").await;
    click(cx, window, cell(5, STATUS));
    review(cx, window, "{$set: {status: 'sent'}, $inc: {total: 10}}").await;
    click(cx, window, "bulk-run");
    assert_eq!(said(cx, window, "bulk-dialog"), None);
    let text = told(cx, window).await;
    assert!(text.starts_with("Updated 12 documents in "), "{text}");
    let changed = doc! { "status": "sent", "total": 110, "_id": { "$gte": 8 } };
    assert_eq!(shop.count(changed), 12);
    assert_eq!(shop.count(doc! { "status": "open", "total": 100 }), 8);
    // The filter keeps none of them now, and the user still sees what became of them.
    for row in [0, 5, 11] {
        assert_eq!(cell_text(cx, window, row, ID), (row + 8).to_string());
        assert_eq!(cell_text(cx, window, row, STATUS), "sent");
        assert_eq!(cell_text(cx, window, row, TOTAL), "110");
    }
    assert_eq!(copied(cx, window), "sent", "still selected");

    let [entry] = &recorded(cx, 1).await[..] else {
        unreachable!()
    };
    assert_eq!((entry.status, entry.row_count), (Status::Ok, Some(12)));
    let sql = entry.sql.as_deref().unwrap();
    assert!(sql.contains("db.updated.updateMany("), "{sql}");

    // Run Again asks the server with the same filter.
    click(cx, window, "bulk-run-again");
    shop.is_read(cx).await;
    settle(cx, window, "no documents", |window, _| {
        window.try_find(cell(0, ID)).is_none()
    })
    .await;
    assert_eq!(said(cx, window, "bulk-told"), None);
    shop.end();
}

/// Those that another client changed since the review no longer match, and stay.
#[gpui_kit::test]
async fn a_delete_takes_the_rows_out_of_the_grid(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "deleted", orders(10)).await;
    let window = shop.window;
    shop.filter(cx, "{status: 'open', _id: {$lt: 6}}").await;
    choose(cx, window, "change-all-delete");
    reviewed(cx, window).await;
    assert_eq!(
        said(cx, window, "bulk-title").unwrap(),
        "Delete 6 documents from qd_change_all_test.deleted?"
    );
    assert_eq!(said(cx, window, "bulk-run").unwrap(), "Delete 6 Documents");
    shop.theirs(doc! { "_id": 2 }, doc! { "$set": { "status": "sent" } });
    click(cx, window, "bulk-run");
    let text = told(cx, window).await;
    assert!(text.starts_with("Deleted 5 documents in "), "{text}");
    let left = "1 no longer matched the filter and was left alone.";
    assert!(text.ends_with(left), "{text}");
    assert_eq!(cell_text(cx, window, 0, ID), "2");
    assert_eq!(cell_text(cx, window, 0, STATUS), "sent");
    act(cx, window, |window, _| {
        assert!(window.try_find(cell(1, ID)).is_none());
    });
    assert_eq!(shop.count(doc! {}), 5);
    let [entry] = &recorded(cx, 1).await[..] else {
        unreachable!()
    };
    assert_eq!((entry.status, entry.row_count), (Status::Ok, Some(5)));
    shop.end();
}

#[gpui_kit::test]
async fn an_update_that_changes_nothing_says_so(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "same", orders(3)).await;
    let window = shop.window;
    shop.filter(cx, "{status: 'open'}").await;
    review(cx, window, "{$set: {total: 100}}").await;
    click(cx, window, "bulk-run");
    assert_eq!(
        told(cx, window).await,
        "Nothing changed: all 3 documents already had these values."
    );
    // The line goes with the next Run.
    shop.filter(cx, "{}").await;
    assert_eq!(said(cx, window, "bulk-told"), None);
    shop.end();
}

/// In one transaction nothing is changed when one document can't be.
#[gpui_kit::test]
async fn a_document_that_is_refused_keeps_all_as_they_were(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "refused", orders(40)).await;
    let window = shop.window;
    let rules = doc! { "$expr": { "$ne": ["$total", 7] } };
    shop.theirs(doc! { "_id": 30 }, doc! { "$set": { "total": 6 } });
    shop.ask(doc! { "collMod": shop.name, "validator": rules });
    shop.filter(cx, "{status: 'open'}").await;
    review(cx, window, "{$inc: {total: 1}}").await;
    click(cx, window, "bulk-run");
    let text = told(cx, window).await;
    let start = "Nothing was changed. The server refused document 30: ";
    assert!(text.starts_with(start), "{text}");
    act(cx, window, |window, _| {
        assert!(
            window.try_find("bulk-continue").is_none(),
            "nothing to go on from"
        );
        assert!(window.try_find("bulk-run-again").is_none());
    });
    assert_eq!(shop.count(doc! { "total": 100 }), 39);
    // The document, by its id; the line stays until it is closed.
    click(cx, window, "bulk-show");
    shop.is_read(cx).await;
    assert_eq!(cell_text(cx, window, 0, ID), "30");
    act(cx, window, |window, cx| {
        assert!(window.try_find(cell(1, ID)).is_none());
        let filter = view_of(window, cx, |view, cx| view.filter_text().text(cx));
        assert_eq!(filter, "{_id: 30}");
    });
    assert_eq!(said(cx, window, "bulk-told").unwrap(), text);
    click(cx, window, "bulk-close");
    assert_eq!(said(cx, window, "bulk-told"), None);
    let [entry] = &recorded(cx, 1).await[..] else {
        unreachable!()
    };
    assert_eq!((entry.status, entry.row_count), (Status::Error, Some(0)));
    shop.end();
}

/// Show It, the document put right, Continue: the count is of both parts.
#[gpui_kit::test]
async fn a_run_in_groups_goes_on_after_a_refusal(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "groups", orders(12_000)).await;
    let window = shop.window;
    shop.theirs(doc! { "_id": 7_000 }, doc! { "$set": { "total": 6 } });
    let rules = doc! { "$expr": { "$ne": ["$total", 7] } };
    shop.ask(doc! { "collMod": shop.name, "validator": rules });
    shop.filter(cx, "{status: 'open'}").await;
    review(cx, window, "{$inc: {total: 1}}").await;
    click(cx, window, "bulk-run");
    let text = told(cx, window).await;
    assert!(
        text.starts_with(
            "Updated 7,000 of 12,000 documents, then stopped. The server refused document 7000: "
        ),
        "{text}"
    );
    assert_eq!(shop.count(doc! { "total": 101 }), 7_000);
    // How many the collection has says nothing of a filter.
    pause(cx).await;
    let footer = said(cx, window, "result-rows").unwrap();
    assert_eq!(footer, "200 documents loaded · scroll for more");
    click(cx, window, "bulk-show");
    shop.is_read(cx).await;
    assert_eq!(cell_text(cx, window, 0, ID), "7000");
    shop.theirs(doc! { "_id": 7_000 }, doc! { "$set": { "total": 100 } });
    click(cx, window, "bulk-continue");
    let text = told(cx, window).await;
    assert!(text.starts_with("Updated 12,000 documents in "), "{text}");
    assert_eq!(shop.count(doc! { "total": 101 }), 12_000);
    assert_eq!(cell_text(cx, window, 0, TOTAL), "101", "read again");
    let entries = recorded(cx, 2).await;
    let shown = entries.iter().map(|entry| (entry.status, entry.row_count));
    let shown: Vec<_> = shown.collect();
    let through = [(Status::Ok, Some(12_000)), (Status::Error, Some(7_000))];
    assert_eq!(shown, through);
    shop.end();
}

/// Cells are read-only meanwhile, reading goes on, and Cancel stops after the group.
#[gpui_kit::test]
async fn a_run_shows_how_far_it_is_and_can_be_cancelled(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "cancelled", orders(12_000)).await;
    let window = shop.window;
    shop.filter(cx, "{status: 'open'}").await;
    let held = shop.hold(5_500);
    review(cx, window, "{$set: {status: 'sent'}}").await;
    click(cx, window, "bulk-run");
    let done = stands(cx, window).await;
    assert!((1_000..=5_500).contains(&done), "{done}");
    let far = format!(
        "Updating qd_change_all_test.cancelled · {},000 of 12,000 documents",
        done / 1_000
    );
    assert_eq!(said(cx, window, "bulk-bar").unwrap(), far);
    let lock = said(cx, window, "edit-state").unwrap();
    assert_eq!(lock, "Read-only until the update ends");
    act(cx, window, |window, cx| {
        assert!(!window.is_action_available(&UpdateAll, cx));
        assert_eq!(window.find("change-all").disabled(), Some(true));
        window.double_click(cell(0, STATUS), cx);
    });
    act(cx, window, |window, cx| {
        assert!(!view_of(window, cx, |view, cx| view.has_edits(cx)));
        assert!(window.try_find("cell-editor").is_none());
    });
    press(cx, window, "cmd-.");
    let text = told(cx, window).await;
    let start = format!("Cancelled. {},000 of 12,000 documents", done / 1_000);
    assert!(text.starts_with(&start), "{text}");
    assert!(text.ends_with(" were changed before it stopped."), "{text}");
    assert_eq!(shop.count(doc! { "status": "sent" }), done);
    held.let_go();

    click(cx, window, "bulk-continue");
    let text = told(cx, window).await;
    assert!(text.starts_with("Updated 12,000 documents in "), "{text}");
    assert_eq!(shop.count(doc! { "status": "sent" }), 12_000);
    assert_eq!(cell_text(cx, window, 0, STATUS), "sent");
    let entries = recorded(cx, 2).await;
    let shown: Vec<_> = entries
        .iter()
        .map(|entry| (entry.status, entry.row_count))
        .collect();
    let through = [
        (Status::Ok, Some(12_000)),
        (Status::Cancelled, Some(done as u64)),
    ];
    assert_eq!(shown, through);
    shop.end();
}

#[gpui_kit::test]
async fn a_run_in_one_transaction_is_cancelled_whole(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "together", orders(20)).await;
    let window = shop.window;
    shop.filter(cx, "{status: 'open'}").await;
    let held = shop.hold(15);
    choose(cx, window, "change-all-delete");
    reviewed(cx, window).await;
    click(cx, window, "bulk-run");
    appears(cx, window, "bulk-bar").await;
    let bar = said(cx, window, "bulk-bar").unwrap();
    let start = "Deleting 20 documents from qd_change_all_test.together · ";
    assert!(bar.starts_with(start), "{bar}");
    let lock = said(cx, window, "edit-state").unwrap();
    assert_eq!(lock, "Read-only until the delete ends");
    click(cx, window, "bulk-cancel");
    assert_eq!(told(cx, window).await, "Cancelled. Nothing was deleted.");
    held.let_go();
    assert_eq!(shop.count(doc! {}), 20);
    assert_eq!(cell_text(cx, window, 19, ID), "19");
    // Nothing is left of it: the cells take edits again.
    assert_eq!(off(cx, window), None);
    shop.end();
}

fn off(cx: &mut TestAppContext, window: AnyWindowHandle) -> Option<gpui_kit::SharedString> {
    cx.update_window(window, |_, window, cx| {
        view_of(window, cx, |view, cx| view.bulk_off(false, cx))
    })
    .unwrap()
}

/// What is typed after a run stopped is saved or discarded before it goes on.
#[gpui_kit::test]
async fn continue_waits_for_the_edits(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "waits", orders(10_500)).await;
    let window = shop.window;
    shop.theirs(doc! { "_id": 9_000 }, doc! { "$set": { "total": 6 } });
    let rules = doc! { "$expr": { "$ne": ["$total", 7] } };
    shop.ask(doc! { "collMod": shop.name, "validator": rules });
    shop.filter(cx, "{status: 'open'}").await;
    review(cx, window, "{$inc: {total: 1}}").await;
    click(cx, window, "bulk-run");
    told(cx, window).await;
    assert!(!is_off(cx, window, "bulk-continue"));
    edit(cx, window, 0, TOTAL, "5");
    act(cx, window, |window, cx| {
        assert!(view_of(window, cx, |view, cx| view.has_edits(cx)))
    });
    assert!(is_off(cx, window, "bulk-continue"));
    click(cx, window, "discard-edits");
    settle(cx, window, "no edits", |window, cx| {
        !view_of(window, cx, |view, cx| view.has_edits(cx))
    })
    .await;
    assert!(!is_off(cx, window, "bulk-continue"));

    // The connection was made read-only since.
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &["shop-dev"]);
        let id = reveal(window, ix, cx);
        window.right_click(id, cx);
        window.render_frame(cx);
        window.click("menu-edit", cx);
    });
    click(cx, window, "field-read-only");
    click(cx, window, "save");
    dialog_closed(cx, window).await;
    let before = shop.count(doc! { "total": 101 });
    click(cx, window, "bulk-continue");
    let refusal =
        "Read-only connection. Turn off Read-only in Edit Connection to change documents.";
    assert_eq!(said(cx, window, "status-message").unwrap(), refusal);
    pause(cx).await;
    assert_eq!(shop.count(doc! { "total": 101 }), before);

    // Close: nothing goes on after that.
    click(cx, window, "bulk-close");
    assert_eq!(said(cx, window, "bulk-told"), None);
    assert_eq!(off(cx, window), None);
    shop.end();
}

/// A tab that is not in front says how its run ended in a toast.
#[gpui_kit::test]
async fn the_end_is_told_from_another_tab(cx: &mut TestAppContext) {
    let shop = Shop::open(cx, "behind", orders(20)).await;
    let window = shop.window;
    shop.filter(cx, "{status: 'open'}").await;
    let held = shop.hold(15);
    review(cx, window, "{$set: {status: 'sent'}}").await;
    click(cx, window, "bulk-run");
    appears(cx, window, "bulk-bar").await;
    act(cx, window, |window, cx| keys(window, &["cmd-t"], cx));
    frame(cx, window);
    held.let_go();
    let toast = label_starting(cx, window, "toast", "behind").await;
    let start = "behind: Updated 20 documents in ";
    assert!(toast.starts_with(start), "{toast}");
    assert_eq!(shop.count(doc! { "status": "sent" }), 20);
    shop.end();
}
