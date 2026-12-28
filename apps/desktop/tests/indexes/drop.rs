//! Drop Index…, of Properties and of the tree.

use super::*;

/// Properties of a collection that has `by_status`.
async fn indexed(cx: &mut TestAppContext, name: &'static str, setup: Setup) -> Shop {
    let shop = Shop::before(cx, name, orders(20), setup);
    shop.has_index("by_status", doc! { "status": 1 });
    shop.show(cx, name).await;
    shop.properties(cx).await;
    shop
}

/// Drop Index… of the row of `index`, up to its commands.
async fn asked(cx: &mut TestAppContext, window: AnyWindowHandle, index: &str) {
    menu_of(cx, window, index).await;
    click(cx, window, "index-menu-drop");
    appears(cx, window, "drop-index-command").await;
}

const AGAIN: &str = "createIndex({status: 1}, {name: 'by_status'})";

#[gpui_kit::test]
async fn an_index_is_dropped_from_its_menu(cx: &mut TestAppContext) {
    let shop = indexed(cx, "dropped", Setup::default()).await;
    let window = shop.window;
    asked(cx, window, "by_status").await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "drop-index-title"),
            "Drop index by_status of qd_change_all_test.dropped?"
        );
        assert_eq!(label(window, "drop-index-place"), "on shop-dev");
        let facts = label(window, "drop-index-facts");
        assert!(facts.starts_with("Keys status ↑, Size "), "{facts}");
        assert_eq!(
            label(window, "drop-index-command"),
            "db.dropped.dropIndex('by_status')"
        );
        assert_eq!(
            label(window, "drop-index-lost"),
            "No documents are deleted, but searches on status will read the whole collection. To \
             bring the index back, the server has to read about 20 documents again."
        );
        assert_eq!(
            label(window, "drop-index-again"),
            format!("db.dropped.{AGAIN}")
        );
        assert_eq!(label(window, "drop-index-run"), "Drop Index");
        assert!(!shows(window, "drop-index-name"), "only on production");
        assert!(drop_dialog(window, cx).read(cx).name_field().is_none());
    });
    click(cx, window, "drop-index-copy");
    assert_eq!(clipboard(cx), "db.dropped.dropIndex('by_status')");
    // Enter drops nothing.
    press(cx, window, "enter");
    assert!(said(cx, window, "drop-index-dialog").is_some());
    assert_eq!(shop.index_names(), ["_id_", "by_status"]);

    click(cx, window, "drop-index-run");
    let line = line_starting(cx, window, "Dropped ").await;
    assert_eq!(line, "Dropped by_status.");
    assert_eq!(shop.index_names(), ["_id_"]);
    shop.is_listed(cx).await;
    assert_eq!(rows(cx, window).len(), 1);
    let entry = &recorded(cx, 1).await[0];
    assert_eq!(entry.status, Status::Ok);
    let command = format!("db.dropped.dropIndex('by_status') // was: db.dropped.{AGAIN}");
    assert_eq!(kept(entry), (command, false));
    shop.end();
}

#[gpui_kit::test]
async fn the_index_of_the_ids_stays(cx: &mut TestAppContext) {
    let shop = indexed(cx, "ids", Setup::default()).await;
    let window = shop.window;
    menu_of(cx, window, "_id_").await;
    act(cx, window, |window, _| {
        let drop = window.find("index-menu-drop");
        assert_eq!(drop.disabled(), Some(true));
        let label = drop.label().unwrap_or_default().to_owned();
        assert!(label.starts_with("Drop Index…"), "{label}");
    });
    // Copy Name is there for any.
    click(cx, window, "index-menu-copy");
    assert_eq!(clipboard(cx), "_id_");
    assert_eq!(said(cx, window, "toast").unwrap(), "Copied the name.");
    // The cell that was right-clicked is what ⌘C takes.
    act(cx, window, |window, cx| window.right_click(cell(1, 1), cx));
    appears(cx, window, "index-menu").await;
    press(cx, window, "escape");
    press(cx, window, "cmd-c");
    assert_eq!(clipboard(cx), "by_status");
    shop.end();
}

#[gpui_kit::test]
async fn production_asks_for_the_name_of_the_index(cx: &mut TestAppContext) {
    let [production, ..] = Environment::built_in();
    let setup = Setup {
        environment: Some(production),
        ..Setup::default()
    };
    let shop = indexed(cx, "live", setup).await;
    let window = shop.window;
    asked(cx, window, "by_status").await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "drop-index-type-name"),
            "Type by_status to confirm"
        );
        assert_eq!(label(window, "drop-index-run"), "Drop in Production");
        assert_eq!(window.find("drop-index-run").disabled(), Some(true));
    });
    // The field has the focus.
    act(cx, window, |window, cx| window.input("by_statu", cx));
    assert!(is_off(cx, window, "drop-index-run"));
    act(cx, window, |window, cx| window.input("s", cx));
    assert!(!is_off(cx, window, "drop-index-run"));
    press(cx, window, "enter");
    assert_eq!(shop.index_names(), ["_id_", "by_status"]);
    click(cx, window, "drop-index-run");
    line_starting(cx, window, "Dropped by_status.").await;
    assert_eq!(shop.index_names(), ["_id_"]);

    // Creating one asks for no name, and says where it goes.
    click(cx, window, "create-index");
    let place = said(cx, window, "index-place").unwrap();
    assert!(
        place.starts_with("on shop-dev Prod · about 20 documents"),
        "{place}"
    );
    shop.end();
}

#[gpui_kit::test]
async fn an_index_that_changed_since_is_not_dropped(cx: &mut TestAppContext) {
    let shop = indexed(cx, "changed", Setup::default()).await;
    let window = shop.window;
    asked(cx, window, "by_status").await;
    shop.ask(doc! { "dropIndexes": "changed", "index": "by_status" });
    shop.has_index("by_status", doc! { "status": -1 });
    click(cx, window, "drop-index-run");
    settle(cx, window, "a line", |window, _| !told(window).is_empty()).await;
    let line = said_first(cx, window);
    assert!(!line.starts_with("Dropped"), "{line}");
    assert_eq!(shop.index_names(), ["_id_", "by_status"]);

    // One that is gone is told of as gone, and leaves the list.
    shop.is_listed(cx).await;
    asked(cx, window, "by_status").await;
    shop.ask(doc! { "dropIndexes": "changed", "index": "by_status" });
    click(cx, window, "drop-index-run");
    settle(cx, window, "the row to go", |window, cx| {
        let table = view_of(window, cx, |view, _| view.shown_table());
        table.is_some_and(|table| table.read(cx).delegate().row_count() == 1)
    })
    .await;
    shop.end();
}

fn said_first(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    let lines = cx
        .update_window(window, |_, window, _| told(window))
        .unwrap();
    lines.first().cloned().unwrap_or_default()
}

/// Chooses `item` in the menu of a row of the tree.
async fn from_tree(cx: &mut TestAppContext, shop: &Shop, under: &[&str], item: &'static str) {
    let window = shop.window;
    let branch = ["shop-dev", SHOP, shop.name];
    act(cx, window, |window, cx| {
        if !is_open(window, cx, &branch) {
            open_node(window, &branch, cx);
        }
    });
    let mut path = branch.to_vec();
    path.push("Indexes");
    tree_shows(cx, window, &path).await;
    if !under.is_empty() {
        act(cx, window, |window, cx| {
            if !is_open(window, cx, &path) {
                open_node(window, &path, cx);
            }
        });
        path.extend(under);
        tree_shows(cx, window, &path).await;
    }
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &path);
        let id = reveal(window, ix, cx);
        window.right_click(id, cx);
        window.render_frame(cx);
        window.click(item, cx);
        window.render_frame(cx);
    });
    frame(cx, window);
}

#[gpui_kit::test]
async fn the_tree_creates_and_drops_over_properties(cx: &mut TestAppContext) {
    let shop = Shop::before(cx, "tree", orders(20), Setup::default());
    shop.has_index("by_status", doc! { "status": 1 });
    let window = shop.window;
    tree_shows(cx, window, &["shop-dev"]).await;
    act(cx, window, |window, cx| {
        open_node(window, &["shop-dev"], cx)
    });
    tree_shows(cx, window, &["shop-dev", SHOP, "tree"]).await;

    // No tab of the collection is open yet.
    from_tree(cx, &shop, &["by_status"], "menu-drop-index").await;
    appears(cx, window, "drop-index-command").await;
    act(cx, window, |window, _| {
        assert_eq!(window.find("page-properties").selected(), Some(true));
        assert!(tab_ix(window, "tree").is_some());
    });
    click(cx, window, "drop-index-run");
    line_starting(cx, window, "Dropped by_status.").await;
    settle(cx, window, "the tree without it", |window, cx| {
        find(
            window,
            cx,
            &["shop-dev", SHOP, "tree", "Indexes", "by_status"],
        )
        .is_none()
    })
    .await;

    from_tree(cx, &shop, &[], "menu-create-index").await;
    appears(cx, window, "index-dialog").await;
    type_key(cx, window, 0, "total");
    click(cx, window, "index-create");
    line_starting(cx, window, "Created total_1 in ").await;
    tree_shows(
        cx,
        window,
        &["shop-dev", SHOP, "tree", "Indexes", "total_1"],
    )
    .await;
    assert_eq!(shop.index_names(), ["_id_", "total_1"]);
    shop.end();
}

/// The rows of the tree that offer nothing say why.
#[gpui_kit::test]
async fn a_read_only_connection_drops_none(cx: &mut TestAppContext) {
    let setup = Setup {
        read_only: true,
        ..Setup::default()
    };
    let shop = indexed(cx, "kept", setup).await;
    let window = shop.window;
    menu_of(cx, window, "by_status").await;
    assert!(is_off(cx, window, "index-menu-drop"));
    press(cx, window, "escape");
    from_tree(cx, &shop, &["by_status"], "menu-drop-index").await;
    assert!(is_off(cx, window, "menu-drop-index"));
    assert!(said(cx, window, "drop-index-dialog").is_none());
    press(cx, window, "escape");
    from_tree(cx, &shop, &[], "menu-create-index").await;
    assert!(is_off(cx, window, "menu-create-index"));
    press(cx, window, "escape");
    assert_eq!(shop.index_names(), ["_id_", "by_status"]);
    shop.end();
}

#[gpui_kit::test]
async fn the_question_fits_the_smallest_window(cx: &mut TestAppContext) {
    let [production, ..] = Environment::built_in();
    let setup = Setup {
        environment: Some(production),
        ..Setup::default()
    };
    let shop = indexed(cx, "small", setup).await;
    let window = shop.window;
    asked(cx, window, "by_status").await;
    at_each_size(cx, window, |window, _| {
        let buttons = ["drop-index-run", "drop-index-cancel", "drop-index-copy"];
        fits(window, "drop-index-dialog", &buttons);
        holds(window, "drop-index-dialog", "drop-index-name");
    });
    press(cx, window, "escape");
    assert!(said(cx, window, "drop-index-dialog").is_none());
    shop.end();
}

#[gpui_kit::test]
async fn connecting_again_goes_on_to_the_question(cx: &mut TestAppContext) {
    let shop = indexed(cx, "parted_drop", Setup::default()).await;
    let window = shop.window;
    act(cx, window, |window, cx| {
        window.dispatch_action(Box::new(DisconnectConnection), cx)
    });
    label_starting(cx, window, "status-session", "Not connected").await;
    menu_of(cx, window, "by_status").await;
    click(cx, window, "index-menu-drop");
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "reconnect-explanation"),
            "You disconnected from shop-dev. Connect again to drop the index."
        );
    });
    // Cancel forgets which index it was.
    press(cx, window, "escape");
    assert!(said(cx, window, "drop-index-dialog").is_none());
    menu_of(cx, window, "by_status").await;
    click(cx, window, "index-menu-drop");
    click(cx, window, "reconnect");
    appears(cx, window, "drop-index-command").await;
    click(cx, window, "drop-index-run");
    line_starting(cx, window, "Dropped by_status.").await;
    assert_eq!(shop.index_names(), ["_id_"]);
    shop.end();
}
