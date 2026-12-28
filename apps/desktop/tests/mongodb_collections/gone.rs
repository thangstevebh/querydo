//! The tab of a collection that is gone: the documents it had read stay.

use super::*;

/// The line over the documents, without the time in it.
fn line(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    let line = title(cx, window, "gone");
    match line.split_once(" was dropped at ") {
        Some((name, rest)) => format!("{name} was dropped at …{}", &rest[5..]),
        None => line,
    }
}

fn rows_loaded(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    title(cx, window, "result-rows")
}

/// Nothing of the tab reads or writes any more.
fn only_keeps(cx: &mut TestAppContext, window: AnyWindowHandle) {
    act(cx, window, |window, cx| {
        assert_eq!(window.find("run").disabled(), Some(true), "Run");
        let view = view(window, cx);
        assert!(view.read(cx).is_over() && view.read(cx).outlives());
        assert!(!view.read(cx).is_running());
    });
    // The keys come past the buttons.
    for keys in ["cmd-enter", "cmd-r", "cmd-shift-enter"] {
        press(cx, window, keys);
        act(cx, window, |window, cx| {
            assert!(!view_of(window, cx, |view, _| view.is_running()), "{keys}")
        });
    }
}

#[gpui_kit::test]
async fn the_documents_stay_to_be_copied_and_exported(cx: &mut TestAppContext) {
    let shop = Shop::with(cx, "orders", orders(20), own("qd_app_kept_tab")).await;
    let window = shop.window;
    shop.dropped(cx, "orders").await;
    assert_eq!(
        line(cx, window),
        "qd_app_kept_tab.orders was dropped at …. These 20 documents were read before that, and \
         are only in this tab."
    );
    assert_eq!(rows_loaded(cx, window), "20 documents loaded");
    let state = title(cx, window, "edit-state");
    assert_eq!(state, "Read-only: the collection is gone");
    only_keeps(cx, window);
    act(cx, window, |window, _| {
        assert_eq!(window.find("change-all").disabled(), Some(true));
        assert!(!shows(window, "collection-gone"));
        assert_eq!(tab_ix(window, "orders"), Some(active_tab(window)));
    });
    // No editor opens in a cell, no sort is taken, and a filter is not sent.
    act(cx, window, |window, cx| {
        window.double_click(cell(0, STATUS), cx)
    });
    assert_eq!(said(cx, window, "cell-editor"), None);
    shop.type_filter(cx, "{status: 'sent'}");
    press(cx, window, "cmd-enter");
    pause(cx).await;
    assert_eq!(rows_loaded(cx, window), "20 documents loaded");

    click(cx, window, cell(3, 1));
    press(cx, window, "cmd-c");
    assert_eq!(clipboard(cx), "3");
    click(cx, window, "gone-export");
    appears(cx, window, "export-dialog").await;
    press(cx, window, "enter");
    settle(cx, window, "the dialog gone", |window, _| {
        !shows(window, "export-dialog")
    })
    .await;
    let path = empty_dir().join("orders.csv");
    let chosen = path.clone();
    cx.simulate_new_path_selection(|_| Some(chosen));
    toast(cx, window, "Exported 20 documents").await;
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.lines().count(), 21, "{text}");

    click(cx, window, "gone-close");
    act(cx, window, |window, _| {
        assert_eq!(tab_ix(window, "orders"), None, "it asks nothing")
    });
    shop.end();
}

/// The server has more documents than the tab read, and those are lost.
#[gpui_kit::test]
async fn only_those_read_are_exported(cx: &mut TestAppContext) {
    let shop = Shop::with(cx, "orders", orders(500), own("qd_app_part")).await;
    let window = shop.window;
    let loaded = "200 of about 500 documents loaded · scroll for more";
    assert_eq!(rows_loaded(cx, window), loaded);
    shop.dropped(cx, "orders").await;
    assert!(line(cx, window).contains("These 200 documents were read before that"));
    assert_eq!(rows_loaded(cx, window), "200 documents loaded");
    // A scroll asks for no more.
    act(cx, window, |window, cx| {
        for _ in 0..40 {
            wheel(window, "result-grid", true, cx);
        }
        window.render_frame(cx);
    });
    pause(cx).await;
    assert_eq!(rows_loaded(cx, window), "200 documents loaded");
    assert!(line(cx, window).contains("These 200 documents"));
    click(cx, window, "gone-export");
    appears(cx, window, "export-dialog").await;
    assert_eq!(
        title(cx, window, "export-source"),
        "The collection is gone, so querydo can't read its other documents. Export writes the \
         200 documents loaded."
    );
    press(cx, window, "escape");
    shop.end();
}

#[gpui_kit::test]
async fn one_document_is_told_as_one(cx: &mut TestAppContext) {
    let shop = Shop::with(cx, "orders", orders(1), own("qd_app_one")).await;
    let window = shop.window;
    shop.dropped(cx, "orders").await;
    assert_eq!(
        line(cx, window),
        "qd_app_one.orders was dropped at …. This document was read before that, and is only in \
         this tab."
    );
    assert_eq!(rows_loaded(cx, window), "1 document");
    shop.end();
}

/// With nothing to keep the tab says that the collection is gone, and can look again.
#[gpui_kit::test]
async fn a_tab_without_documents_has_nothing_to_keep(cx: &mut TestAppContext) {
    let shop = Shop::with(cx, "orders", Vec::new(), own("qd_app_empty")).await;
    let window = shop.window;
    shop.ask(doc! { "create": "other" });
    shop.dropped(cx, "orders").await;
    appears(cx, window, "collection-gone").await;
    assert_eq!(
        title(cx, window, "collection-gone"),
        "orders no longer exists on shop-dev.\nRefresh the connection to read the list again."
    );
    assert_eq!(said(cx, window, "gone"), None);
    assert_eq!(said(cx, window, "result-rows"), None);

    shop.ask(doc! { "insert": "orders", "documents": orders(2) });
    press(cx, window, "cmd-enter");
    shop.is_read(cx).await;
    assert_eq!(rows_loaded(cx, window), "2 documents");
    assert_eq!(said(cx, window, "collection-gone"), None);
    shop.end();
}

/// The tab hears of it when it reads next, or when the user asks to drop what is gone.
#[gpui_kit::test]
async fn one_that_another_program_dropped_is_found_out(cx: &mut TestAppContext) {
    let shop = Shop::with(cx, "orders", orders(6), own("qd_app_theirs")).await;
    let window = shop.window;
    let theirs = "qd_app_theirs.orders is no longer on shop-dev. These 6 documents were read \
                  before that, and are only in this tab.";
    shop.ask(doc! { "create": "other" });
    shop.ask(doc! { "drop": "orders" });
    assert_eq!(said(cx, window, "gone"), None, "nobody has asked yet");
    press(cx, window, "cmd-enter");
    appears(cx, window, "gone").await;
    assert_eq!(line(cx, window), theirs);
    assert_eq!(said(cx, window, "collection-problem"), None);
    assert_eq!(rows_loaded(cx, window), "6 documents loaded");
    only_keeps(cx, window);
    click(cx, window, "gone-close");

    shop.ask(doc! { "insert": "orders", "documents": orders(6) });
    // The keys above read the tree again.
    tree_shows(cx, window, &["shop-dev", "qd_app_theirs"]).await;
    shop.menu(cx, &["qd_app_theirs"]);
    click(cx, window, "menu-refresh");
    shop.show(cx, "orders").await;
    shop.ask(doc! { "drop": "orders" });
    shop.drop_of(cx, "orders").await;
    press(cx, window, "escape");
    assert_eq!(line(cx, window), theirs);
    shop.end();
}

/// A change that was typed and never saved is still there to be copied.
#[gpui_kit::test]
async fn a_cell_typed_into_keeps_what_was_typed(cx: &mut TestAppContext) {
    let shop = Shop::with(cx, "orders", orders(3), own("qd_app_typed")).await;
    let window = shop.window;
    edit(cx, window, 1, STATUS, "sent");
    shop.dropped(cx, "orders").await;
    assert_eq!(cell_text(cx, window, 1, STATUS), "sent");
    act(cx, window, |window, cx| {
        assert!(!view_of(window, cx, |view, cx| view.has_edits(cx)));
        let ix = tab_ix(window, "orders").unwrap();
        assert!(window.try_find(unsaved(ix)).is_none(), "no yellow dot");
    });
    press(cx, window, "cmd-s");
    pause(cx).await;
    assert_eq!(said(cx, window, "documents-review"), None);
    assert_eq!(cell_text(cx, window, 1, STATUS), "sent");
    // Quitting asks about nothing either.
    act(cx, window, |window, cx| {
        window.dispatch_action(Box::new(CloseTab), cx)
    });
    act(cx, window, |window, _| {
        assert_eq!(tab_ix(window, "orders"), None)
    });
    shop.end();
}

#[gpui_kit::test]
async fn properties_and_pipeline_say_the_same(cx: &mut TestAppContext) {
    let shop = Shop::with(cx, "orders", orders(8), own("qd_app_pages")).await;
    let window = shop.window;
    click(cx, window, "page-properties");
    settle(cx, window, "the indexes", |window, cx| {
        !view_of(window, cx, |view, _| view.is_running()) && shows(window, "part-grid")
    })
    .await;
    shop.dropped(cx, "orders").await;
    assert_eq!(
        line(cx, window),
        "qd_app_pages.orders was dropped at …. What you see here was read before that."
    );
    act(cx, window, |window, _| {
        for off in ["create-index", "read-again"] {
            assert_eq!(window.find(off).disabled(), Some(true), "{off}");
        }
        assert!(!shows(window, "gone-export"), "no documents here");
        window.find("gone-close");
    });
    only_keeps(cx, window);
    click(cx, window, "page-data");
    assert!(line(cx, window).contains("These 8 documents were read before that"));
    click(cx, window, "page-pipeline");
    only_keeps(cx, window);
    act(cx, window, |window, cx| {
        assert!(!view_of(window, cx, |view, cx| view.can_run_to_stage(cx)));
    });
    shop.end();
}

/// The one that is there again has a tab of its own, beside the one that was kept.
#[gpui_kit::test]
async fn one_made_again_opens_beside_the_kept_tab(cx: &mut TestAppContext) {
    let shop = Shop::with(cx, "orders", orders(6), own("qd_app_again")).await;
    let window = shop.window;
    shop.ask(doc! { "create": "other" });
    shop.dropped(cx, "orders").await;
    shop.new_collection(cx).await;
    type_into(cx, window, "new-collection-name", "orders");
    press(cx, window, "enter");
    toast(cx, window, "Created qd_app_again.orders.").await;
    shop.ask(doc! { "insert": "orders", "documents": orders(2) });
    let of_it = |window: &Window| {
        let tabs = tabs(window);
        tabs.iter().filter(|tab| tab.starts_with("orders")).count()
    };
    act(cx, window, |window, _| assert_eq!(of_it(window), 1));
    shop.show(cx, "orders").await;
    assert_eq!(rows_loaded(cx, window), "2 documents");
    assert_eq!(said(cx, window, "gone"), None);
    act(cx, window, |window, _| assert_eq!(of_it(window), 2));
    // The tree opens the new one again, not the kept one.
    shop.show(cx, "orders").await;
    act(cx, window, |window, _| assert_eq!(of_it(window), 2));

    // A second drop leaves what the first one left as it was.
    let first = shop.dropped(cx, "orders");
    first.await;
    assert!(line(cx, window).contains("These 2 documents"));
    click(cx, window, "gone-close");
    assert!(line(cx, window).contains("These 6 documents"));
    shop.end();
}

/// The documents are not on the disk: after a restart the tab only says that it is gone.
#[gpui_kit::test]
async fn a_restart_leaves_only_the_word(cx: &mut TestAppContext) {
    let mut shop = Shop::with(cx, "orders", orders(6), own("qd_app_restart")).await;
    let window = shop.window;
    let dir = empty_dir();
    let workspace = || Workspaces::open(Some(dir.join("workspace")));
    cx.update(|cx| cx.set_global(workspace()));
    let window = {
        act(cx, window, |window, _| window.remove_window());
        cx.run_until_parked();
        open_window(cx)
    };
    shop.window = window;
    shop.show(cx, "orders").await;
    shop.ask(doc! { "create": "other" });
    shop.dropped(cx, "orders").await;
    assert!(line(cx, window).contains("These 6 documents"));

    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();
    cx.update(|cx| {
        std::mem::drop(cx.remove_global::<Workspaces>());
        cx.set_global(workspace());
    });
    let window = open_window(cx);
    shop.window = window;
    tree_shows(cx, window, &["shop-dev"]).await;
    act(cx, window, |window, _| window.activate_window());
    assert_eq!(
        title(cx, window, "collection-gone"),
        "orders no longer exists on shop-dev.\nRefresh the connection to read the list again."
    );
    assert_eq!(said(cx, window, "gone"), None);
    assert_eq!(said(cx, window, "status-session").unwrap(), "Not connected");

    // It may be there by now: Run looks.
    shop.ask(doc! { "insert": "orders", "documents": orders(3) });
    press(cx, window, "cmd-enter");
    shop.is_read(cx).await;
    assert_eq!(rows_loaded(cx, window), "3 documents");
    shop.end();
}

/// Both are in the history, which says what they were and not how many documents.
#[gpui_kit::test]
async fn the_history_lists_both(cx: &mut TestAppContext) {
    let shop = listed(cx, orders(2), own("qd_app_past")).await;
    let window = shop.window;
    shop.new_collection(cx).await;
    type_into(cx, window, "new-collection-name", "returns");
    press(cx, window, "enter");
    toast(cx, window, "Created qd_app_past.returns.").await;
    tree_shows(cx, window, &["shop-dev", "qd_app_past", "returns"]).await;
    shop.dropped(cx, "returns").await;
    recorded(cx, 2).await;
    press(cx, window, "cmd-y");
    settle(cx, window, "the history", |window, _| {
        window.try_find(("history-entry", 1usize)).is_some()
    })
    .await;
    for (ix, command) in [
        (0usize, "db.returns.drop()"),
        (1, "db.createCollection('returns')"),
    ] {
        click(cx, window, ("history-entry", ix));
        act(cx, window, |window, _| {
            assert_eq!(label(window, ("history-entry", ix)), command);
            let detail = label(window, "history-detail");
            assert!(detail.contains("qd_app_past.returns"), "{detail}");
            assert!(!detail.contains("document"), "{detail}");
            assert!(detail.ends_with("ms"), "{detail}");
        });
        click(cx, window, "history-copy");
        assert_eq!(clipboard(cx), command);
    }
    shop.end();
}

#[gpui_kit::test]
async fn the_line_fits_the_smallest_window(cx: &mut TestAppContext) {
    let shop = Shop::with(cx, "orders", orders(20), own("qd_app_line")).await;
    let window = shop.window;
    shop.dropped(cx, "orders").await;
    at_each_size(cx, window, |window, _| {
        for inner in ["gone-export", "gone-close"] {
            holds(window, "gone", inner);
        }
    });
    shop.end();
}

/// The next page is a read, too, and finds the collection gone.
#[gpui_kit::test]
async fn a_scroll_for_more_finds_it_gone(cx: &mut TestAppContext) {
    let shop = Shop::with(cx, "orders", orders(9_000), own("qd_app_scrolled")).await;
    let window = shop.window;
    shop.ask(doc! { "create": "other" });
    shop.ask(doc! { "drop": "orders" });
    settle(cx, window, "the next page", |window, cx| {
        wheel(window, "result-grid", true, cx);
        window.render_frame(cx);
        shows(window, "gone")
    })
    .await;
    let kept = "were read before that, and are only in this tab.";
    let line = line(cx, window);
    let start = "qd_app_scrolled.orders is no longer on shop-dev. These ";
    assert!(line.starts_with(start) && line.ends_with(kept), "{line}");
    assert_eq!(said(cx, window, "collection-problem"), None);
    assert!(rows_loaded(cx, window).ends_with(" documents loaded"));
    only_keeps(cx, window);
    shop.end();
}
