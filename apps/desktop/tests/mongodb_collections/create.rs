//! New Collection… of a database.

use super::*;

#[gpui_kit::test]
async fn a_collection_is_made_in_the_database_of_the_menu(cx: &mut TestAppContext) {
    let shop = listed(cx, orders(1), own("qd_app_made")).await;
    let window = shop.window;
    shop.menu(cx, &["qd_app_made"]);
    act(cx, window, |window, _| {
        let items = ["menu-new-collection", "menu-refresh", "menu-copy-name"];
        assert_eq!(menu_items(window, &items), items);
        assert_eq!(label(window, "menu-new-collection"), "New Collection…");
    });
    click(cx, window, "menu-new-collection");
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "new-collection-title"),
            "New collection in qd_app_made"
        );
        assert_eq!(label(window, "new-collection-place"), "on shop-dev");
        assert!(!shows(window, "new-collection-command"));
        assert!(!shows(window, "new-collection-copy"));
        assert_eq!(window.find("new-collection-run").disabled(), Some(true));
    });
    // The field has the focus.
    act(cx, window, |window, cx| window.input("returns", cx));
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "new-collection-command"),
            "db.createCollection('returns')"
        );
        assert_eq!(label(window, "new-collection-run"), "Create Collection");
        assert_ne!(window.find("new-collection-run").disabled(), Some(true));
    });
    click(cx, window, "new-collection-copy");
    assert_eq!(clipboard(cx), "db.createCollection('returns')");
    assert_eq!(shop.there(), ["orders"], "nothing is sent before Create");

    click(cx, window, "new-collection-run");
    let told = toast(cx, window, "Created ").await;
    assert_eq!(told, "Created qd_app_made.returns.");
    no_dialog(cx, window);
    assert_eq!(shop.there(), ["orders", "returns"]);
    tree_shows(cx, window, &["shop-dev", "qd_app_made", "returns"]).await;
    let row = Some(("qd_app_made".to_owned(), "returns".to_owned()));
    assert_eq!(row_of(cx, window), row);
    act(cx, window, |window, _| {
        assert_eq!(tab_ix(window, "returns"), None, "no tab opens by itself")
    });
    let entry = &recorded(cx, 1).await[0];
    assert_eq!((entry.status, entry.row_count), (Status::Ok, None));
    assert_eq!(command_of(entry), "db.createCollection('returns')");
    shop.end();
}

#[gpui_kit::test]
async fn a_wrong_name_is_told_at_the_field(cx: &mut TestAppContext) {
    let shop = listed(cx, orders(1), own("qd_app_named")).await;
    let window = shop.window;
    shop.new_collection(cx).await;
    let long = "a".repeat(300);
    for name in ["a$b", "system.mine", ".orders", &long] {
        type_into(cx, window, "new-collection-name", name);
        let why = title(cx, window, "new-collection-problem");
        assert!(why.ends_with('.'), "{name}: {why}");
        assert!(is_off(cx, window, "new-collection-run"), "{name}");
        assert_eq!(said(cx, window, "new-collection-command"), None, "{name}");
        press(cx, window, "enter");
        assert_eq!(said(cx, window, "new-collection-waiting"), None, "{name}");
    }
    // An empty field is no mistake yet.
    type_into(cx, window, "new-collection-name", "");
    assert_eq!(said(cx, window, "new-collection-problem"), None);
    assert!(is_off(cx, window, "new-collection-run"));
    press(cx, window, "enter");
    assert_eq!(shop.there(), ["orders"]);

    // Names that need another way to write them are fine.
    type_into(cx, window, "new-collection-name", "it's mine");
    assert_eq!(said(cx, window, "new-collection-problem"), None);
    press(cx, window, "enter");
    toast(cx, window, "Created qd_app_named.it's mine.").await;
    assert_eq!(shop.there(), ["it's mine", "orders"]);
    shop.end();
}

#[gpui_kit::test]
async fn a_name_that_is_taken_is_told_at_the_field(cx: &mut TestAppContext) {
    let shop = listed(cx, orders(1), own("qd_app_taken")).await;
    let window = shop.window;
    shop.has_view("paid", "orders", Vec::new());
    shop.new_collection(cx).await;
    for (name, why) in [
        (
            "orders",
            "qd_app_taken already has a collection named orders.",
        ),
        ("paid", "qd_app_taken already has a view named paid."),
    ] {
        type_into(cx, window, "new-collection-name", name);
        click(cx, window, "new-collection-run");
        appears(cx, window, "new-collection-problem").await;
        assert_eq!(title(cx, window, "new-collection-problem"), why);
        assert!(is_off(cx, window, "new-collection-run"));
        assert_eq!(said(cx, window, "new-collection-error"), None);
    }
    // Another client made it since the tree was read: its row comes, too.
    tree_shows(cx, window, &["shop-dev", "qd_app_taken", "paid"]).await;
    let field = cx.update_window(window, |_, window, cx| {
        let field = new_dialog(window, cx).read(cx).name_field().clone();
        field.read(cx).value().to_string()
    });
    assert_eq!(field.unwrap(), "paid", "the name stays to be changed");
    // The field has the focus again, and Enter creates.
    act(cx, window, |window, cx| window.input("_orders", cx));
    assert_eq!(said(cx, window, "new-collection-problem"), None);
    press(cx, window, "enter");
    toast(cx, window, "Created qd_app_taken.paid_orders.").await;
    let entries = recorded(cx, 1).await;
    assert_eq!(
        command_of(&entries[0]),
        "db.createCollection('paid_orders')",
        "a name that was taken sent no command"
    );
    shop.end();
}

#[gpui_kit::test]
async fn escape_creates_nothing(cx: &mut TestAppContext) {
    let shop = listed(cx, orders(1), own("qd_app_escaped")).await;
    let window = shop.window;
    for leaves in ["escape", "button"] {
        shop.new_collection(cx).await;
        type_into(cx, window, "new-collection-name", "returns");
        match leaves {
            "button" => click(cx, window, "new-collection-cancel"),
            key => press(cx, window, key),
        }
        no_dialog(cx, window);
        let row = Some(("qd_app_escaped".to_owned(), String::new()));
        assert_eq!(row_of(cx, window), row, "the keys go on at the database");
    }
    pause(cx).await;
    assert_eq!(shop.there(), ["orders"]);
    recorded(cx, 0).await;
    shop.end();
}

/// The tree opens the database to show the row.
#[gpui_kit::test]
async fn a_closed_database_opens_at_the_new_row(cx: &mut TestAppContext) {
    let shop = listed(cx, orders(1), own("qd_app_closed")).await;
    let window = shop.window;
    let branch = ["shop-dev", "qd_app_closed"];
    act(cx, window, |window, cx| {
        open_node(window, &branch, cx);
        assert!(!is_open(window, cx, &branch));
    });
    shop.new_collection(cx).await;
    type_into(cx, window, "new-collection-name", "returns");
    press(cx, window, "enter");
    tree_shows(cx, window, &["shop-dev", "qd_app_closed", "returns"]).await;
    let row = Some(("qd_app_closed".to_owned(), "returns".to_owned()));
    assert_eq!(row_of(cx, window), row);
    shop.end();
}

/// The row of one among many comes into view.
#[gpui_kit::test]
async fn the_new_row_is_scrolled_to(cx: &mut TestAppContext) {
    let shop = Shop::before(cx, "orders", orders(1), own("qd_app_many"));
    let window = shop.window;
    for n in 0..60 {
        shop.ask(doc! { "create": format!("c{n:02}") });
    }
    tree_shows(cx, window, &["shop-dev"]).await;
    act(cx, window, |window, cx| {
        open_node(window, &["shop-dev"], cx)
    });
    tree_shows(cx, window, &["shop-dev", "qd_app_many", "orders"]).await;
    shop.new_collection(cx).await;
    type_into(cx, window, "new-collection-name", "zz_last");
    press(cx, window, "enter");
    let path = ["shop-dev", "qd_app_many", "zz_last"];
    tree_shows(cx, window, &path).await;
    frame(cx, window);
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &path);
        let row = window.try_find(("tree-row", ix)).expect("a row in view");
        let list = window.find("connections").bounds();
        assert!(row.bounds().bottom() <= list.bottom(), "in view whole");
        assert_eq!(row.selected(), Some(true));
    });
    shop.end();
}

/// A name that the server would not have in its own databases, or on a connection that only reads.
#[gpui_kit::test]
async fn where_none_can_be_made_the_menu_says_why(cx: &mut TestAppContext) {
    let shop = listed(cx, orders(1), own("qd_app_system")).await;
    let window = shop.window;
    for database in ["admin", "config", "local"] {
        tree_shows(cx, window, &["shop-dev", database]).await;
        shop.menu(cx, &[database]);
        let why = why_off(cx, window, "menu-new-collection");
        assert!(why.contains(database), "{why}");
        press(cx, window, "escape");
    }
    no_dialog(cx, window);
    shop.end();

    let setup = Setup {
        read_only: true,
        ..own("qd_app_kept")
    };
    let shop = listed(cx, orders(1), setup).await;
    shop.menu(cx, &["qd_app_kept"]);
    assert!(is_off(cx, shop.window, "menu-new-collection"));
    shop.end();
}

/// The dialog goes, the command goes on, and a toast says what came of it.
#[gpui_kit::test]
async fn the_end_is_told_when_the_dialog_is_closed(cx: &mut TestAppContext) {
    let shop = listed(cx, orders(1), own("qd_app_away")).await;
    let window = shop.window;
    for (name, told) in [
        ("returns", "Created qd_app_away.returns."),
        (
            "orders",
            "qd_app_away already has a collection named orders.",
        ),
    ] {
        shop.new_collection(cx).await;
        type_into(cx, window, "new-collection-name", name);
        // The answer can't come between the two.
        act(cx, window, |window, cx| {
            window.click("new-collection-run", cx);
            window.render_frame(cx);
            assert_eq!(
                label(window, "new-collection-waiting"),
                format!("Creating {name}")
            );
            assert_eq!(label(window, "new-collection-cancel"), "Close");
            assert_eq!(window.find("new-collection-run").disabled(), Some(true));
            window.click("new-collection-cancel", cx);
        });
        no_dialog(cx, window);
        assert_eq!(toast(cx, window, &told[..7]).await, told);
        let row = Some(("qd_app_away".to_owned(), String::new()));
        assert_eq!(row_of(cx, window), row, "the tree stays where the user is");
    }
    tree_shows(cx, window, &["shop-dev", "qd_app_away", "returns"]).await;
    shop.end();
}

/// The connection drops with the command on its way: the server is asked what became of it.
#[gpui_kit::test]
async fn a_lost_connection_is_told_and_the_name_stays(cx: &mut TestAppContext) {
    let proxy = proxy();
    let setup = Setup {
        port: Some(proxy.port()),
        ..own("qd_app_lost")
    };
    let shop = listed(cx, orders(1), setup).await;
    let window = shop.window;
    shop.new_collection(cx).await;
    type_into(cx, window, "new-collection-name", "returns");
    proxy.freeze();
    click(cx, window, "new-collection-run");
    // The app does not reach the server again either.
    std::mem::drop(proxy);
    appears(cx, window, "new-collection-error").await;
    let why = title(cx, window, "new-collection-error");
    assert!(why.ends_with('.'), "{why}");
    act(cx, window, |window, _| {
        assert!(!shows(window, "new-collection-waiting"));
        assert_eq!(
            label(window, "new-collection-command"),
            "db.createCollection('returns')"
        );
        assert_ne!(window.find("new-collection-run").disabled(), Some(true));
    });
    assert_eq!(shop.there(), ["orders"]);
    shop.end();
}

#[gpui_kit::test]
async fn the_dialog_fits_the_smallest_window(cx: &mut TestAppContext) {
    let shop = listed(cx, orders(1), production("qd_app_fits")).await;
    let window = shop.window;
    shop.new_collection(cx).await;
    let place = title(cx, window, "new-collection-place");
    assert_eq!(place, "on shop-dev Prod");
    let long = "a_name_of_a_collection_".repeat(9);
    for name in [&*long, "orders"] {
        type_into(cx, window, "new-collection-name", name);
        if name == "orders" {
            click(cx, window, "new-collection-run");
            appears(cx, window, "new-collection-problem").await;
        }
        at_each_size(cx, window, |window, _| {
            let buttons = ["new-collection-run", "new-collection-cancel"];
            fits(window, "new-collection-dialog", &buttons);
            holds(window, "new-collection-dialog", "new-collection-name");
        });
    }
    shop.end();
}
