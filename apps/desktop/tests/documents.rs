//! A MongoDB connection: the dialog, an address pasted into it, and the tree, against a server that
//! answers as MongoDB does and records what it is asked. Whatever these tests do, the app sends only
//! the commands the driver allows.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use bson::doc;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, ClipboardItem, ScrollDelta, TestAppContext, Window, point, px,
};
use qd_core::{ConnectionConfig, Database, HostPort, ServerSet, TlsMode};
use qd_desktop::tree::NodeKey;
use qd_store::{AddOptions, PasswordStorage, Prompt, SecretStore as _};
use secrecy::{ExposeSecret as _, SecretString};
use tokio::runtime::Runtime;

#[allow(dead_code)]
mod common;
#[allow(dead_code)]
#[path = "../../../crates/qd-driver-mongodb/tests/common/fake.rs"]
mod fake;

use common::folders::{menu_items, outline};
use common::*;
use fake::{Fake, Login, Reply, Seen, Shop, fake as serve, list, only_reads, refused};

static SERVERS: LazyLock<Runtime> = LazyLock::new(|| Runtime::new().unwrap());

const PASSWORD: &str = "s3cret";

/// A server with `shop`, `zoo` and its own databases; `change` answers before it does.
fn server_with(
    mut shop: Shop,
    mut change: impl FnMut(&Seen) -> Option<Reply> + Send + 'static,
) -> Fake {
    SERVERS.block_on(serve(move |seen| {
        if let Some(reply) = change(seen) {
            return reply;
        }
        let database = seen.command.get_str("$db").unwrap_or_default();
        match (seen.name(), database) {
            // A login first, as the server wants it.
            _ if shop.login.is_some() => {}
            ("listDatabases", _) => return databases(),
            ("listCollections", database) => return collections(database),
            ("listIndexes", database) => return indexes(seen, database),
            _ => {}
        }
        shop.answer(seen)
    }))
}

fn server() -> Fake {
    server_with(Shop::new(3), |_| None)
}

fn databases() -> Reply {
    let names = ["shop", "local", "admin", "zoo", "config"];
    let databases: Vec<_> = names.iter().map(|name| doc! { "name": *name }).collect();
    doc! { "databases": databases, "ok": 1.0 }.into()
}

fn collections(database: &str) -> Reply {
    let found = match database {
        "shop" => vec![
            doc! { "name": "paid_orders", "type": "view", "options": { "viewOn": "orders" } },
            doc! { "name": "orders", "type": "collection", "options": {} },
            doc! { "name": "system.views", "type": "collection", "options": {} },
            doc! { "name": "door_visits", "type": "timeseries", "options": {} },
        ],
        "zoo" => vec![doc! { "name": "cats", "type": "collection", "options": {} }],
        _ => Vec::new(),
    };
    list("a.$cmd.listCollections", found)
}

fn indexes(seen: &Seen, database: &str) -> Reply {
    match (seen.command.get_str("listIndexes").unwrap(), database) {
        ("orders", "shop") => list(
            "shop.orders",
            vec![
                doc! { "v": 2, "key": { "_id": 1 }, "name": "_id_" },
                doc! { "v": 2, "key": { "number": 1 }, "name": "number_1", "unique": true },
                doc! {
                    "v": 2, "key": { "seen_at": 1 }, "name": "seen_at_1", "expireAfterSeconds": 60,
                },
            ],
        ),
        _ => list("a.b", Vec::new()),
    }
}

/// The commands after the login, `name database`, and that each only reads.
fn commands(server: &Fake) -> Vec<String> {
    let seen = server.seen();
    only_reads(&seen);
    let asked = |seen: &Seen| {
        let database = seen.command.get_str("$db").unwrap();
        match seen.name() {
            "listIndexes" => {
                let of = seen.command.get_str("listIndexes").unwrap();
                format!("listIndexes {database}.{of}")
            }
            name => format!("{name} {database}"),
        }
    };
    seen.iter()
        .filter(|seen| seen.name().starts_with("list"))
        .map(asked)
        .collect()
}

async fn tree_of(cx: &mut TestAppContext, url: &str) -> (AnyWindowHandle, Saved) {
    let saved = store(&[("shop-dev", url)]);
    let window = open(cx, &saved);
    tree_shows(cx, window, &["shop-dev"]).await;
    (window, saved)
}

fn open_path(cx: &mut TestAppContext, window: AnyWindowHandle, path: &[&str]) {
    act(cx, window, |window, cx| open_node(window, path, cx));
}

fn shown(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    let rows = Mutex::new(Vec::new());
    act(cx, window, |window, cx| {
        *rows.lock().unwrap() = outline(window, cx);
    });
    rows.into_inner().unwrap()
}

#[gpui_kit::test]
async fn the_tree_reads_each_part_when_it_opens(cx: &mut TestAppContext) {
    let server = server();
    let (window, _saved) = tree_of(cx, &server.url()).await;
    assert!(server.seen().is_empty(), "nothing opens by itself");

    open_path(cx, window, &["shop-dev"]);
    tree_shows(cx, window, &["shop-dev", "shop"]).await;
    assert_eq!(
        shown(cx, window),
        [
            "- shop-dev : MongoDB",
            "  + shop",
            "  + zoo",
            "  + admin : system",
            "  + config : system",
            "  + local : system",
        ]
    );
    open_path(cx, window, &["shop-dev", "shop"]);
    tree_shows(cx, window, &["shop-dev", "shop", "orders"]).await;
    let before = commands(&server);
    assert_eq!(before.last().unwrap(), "listCollections shop");
    open_path(cx, window, &["shop-dev", "shop", "orders"]);
    let branch = ["shop-dev", "shop", "orders", "Indexes"];
    tree_shows(cx, window, &branch).await;
    open_path(cx, window, &branch);
    assert_eq!(
        shown(cx, window)[1..9],
        [
            "  - shop",
            "    + door_visits : time series",
            "    - orders",
            "      - Indexes (3)",
            "        _id_ : unique",
            "        number_1 : unique",
            "        seen_at_1 : TTL",
            "    paid_orders : view on orders",
            "  + zoo",
        ][..8]
    );
    assert_eq!(
        commands(&server)[before.len()..],
        ["listIndexes shop.orders"],
        "one question for each part"
    );
}

#[gpui_kit::test]
async fn the_database_of_the_connection_opens_by_itself_once(cx: &mut TestAppContext) {
    let server = server();
    let (window, _saved) = tree_of(cx, &format!("{}/shop", server.url())).await;
    open_path(cx, window, &["shop-dev"]);
    tree_shows(cx, window, &["shop-dev", "shop", "orders"]).await;
    act(cx, window, |window, cx| {
        assert!(is_open(window, cx, &["shop-dev", "shop"]));
        assert!(!is_open(window, cx, &["shop-dev", "zoo"]));
        // Closed by hand, it stays closed after Refresh.
        open_node(window, &["shop-dev", "shop"], cx);
        assert!(!is_open(window, cx, &["shop-dev", "shop"]));
    });
    let before = commands(&server).len();
    menu(cx, window, &["shop-dev"], "menu-refresh");
    settle(cx, window, "the names again", |window, cx| {
        find(window, cx, &["shop-dev", "shop"]).is_some() && commands(&server).len() > before
    })
    .await;
    act(cx, window, |window, cx| {
        assert!(!is_open(window, cx, &["shop-dev", "shop"]))
    });
    assert_eq!(commands(&server)[before..], ["listDatabases admin"]);
}

/// A name typed wrong shows with nothing in it, not as an error.
#[gpui_kit::test]
async fn a_database_the_server_does_not_have_is_empty(cx: &mut TestAppContext) {
    let server = server();
    let (window, _saved) = tree_of(cx, &format!("{}/shopp", server.url())).await;
    open_path(cx, window, &["shop-dev"]);
    settle(cx, window, "no collections", |window, cx| {
        outline(window, cx).contains(&"    No collections.".to_owned())
    })
    .await;
    assert_eq!(
        shown(cx, window)[1..5],
        ["  + shop", "  - shopp", "    No collections.", "  + zoo"]
    );
}

fn menu(cx: &mut TestAppContext, window: AnyWindowHandle, path: &[&str], item: &'static str) {
    act(cx, window, |window, cx| {
        let ix = place(window, cx, path);
        let id = reveal(window, ix, cx);
        window.right_click(id, cx);
        window.render_frame(cx);
        window.click(item, cx);
        window.render_frame(cx);
    });
}

const MENU: [&str; 14] = [
    "menu-new-tab",
    "menu-open-table",
    "menu-open-collection",
    "menu-open-pipeline",
    "menu-open-properties",
    "menu-select-rows",
    "menu-export-collection",
    "menu-export-tables",
    "menu-export-table",
    "menu-copy-tables",
    "menu-import-csv",
    "menu-view-ddl",
    "menu-copy-name",
    "menu-refresh",
];

/// Only what works is offered; Refresh reads that part again, and Copy Name copies the plain name.
#[gpui_kit::test]
async fn the_menus_offer_what_a_database_and_a_collection_have(cx: &mut TestAppContext) {
    let server = server();
    let (window, _saved) = tree_of(cx, &format!("{}/shop", server.url())).await;
    open_path(cx, window, &["shop-dev"]);
    tree_shows(cx, window, &["shop-dev", "shop", "orders"]).await;
    open_path(cx, window, &["shop-dev", "shop", "orders"]);
    let branch = ["shop-dev", "shop", "orders", "Indexes"];
    tree_shows(cx, window, &branch).await;
    open_path(cx, window, &branch);
    let index = ["shop-dev", "shop", "orders", "Indexes", "number_1"];
    for (path, items) in [
        (&index[..2], &["menu-refresh", "menu-copy-name"][..]),
        (
            &index[..3],
            &[
                "menu-open-collection",
                "menu-open-pipeline",
                "menu-open-properties",
                "menu-export-collection",
                "menu-copy-name",
                "menu-refresh",
            ],
        ),
        (&index[..4], &["menu-refresh"]),
        (&index[..5], &["menu-copy-name"]),
    ] {
        act(cx, window, |window, cx| {
            let ix = place(window, cx, path);
            let id = reveal(window, ix, cx);
            window.right_click(id, cx);
            window.render_frame(cx);
            assert_eq!(menu_items(window, &MENU), items, "{path:?}");
            window.press("escape", cx);
            window.render_frame(cx);
        });
    }
    menu(cx, window, &index[..3], "menu-copy-name");
    assert_eq!(clipboard(cx), "orders");
    menu(cx, window, &index[..5], "menu-copy-name");
    assert_eq!(clipboard(cx), "number_1");

    let before = commands(&server).len();
    menu(cx, window, &index[..3], "menu-refresh");
    tree_shows(cx, window, &index).await;
    assert_eq!(commands(&server)[before..], ["listIndexes shop.orders"]);
    menu(cx, window, &index[..2], "menu-refresh");
    tree_shows(cx, window, &index).await;
    assert_eq!(
        commands(&server)[before + 1..],
        ["listCollections shop", "listIndexes shop.orders"]
    );

    // Refresh of the menu bar and its key do the same on the row picked.
    for (path, reads) in [
        (
            &index[..2],
            &["listCollections shop", "listIndexes shop.orders"][..],
        ),
        (&index[..3], &["listIndexes shop.orders"]),
        (&index[..4], &["listIndexes shop.orders"]),
        (&index[..5], &[]),
    ] {
        let before = commands(&server).len();
        act(cx, window, |window, cx| {
            let ix = place(window, cx, path);
            let id = reveal(window, ix, cx);
            window.click(id, cx);
            window.press(&common::key("cmd-r"), cx);
        });
        tree_shows(cx, window, &index).await;
        assert_eq!(commands(&server)[before..], *reads, "{path:?}");
    }
}

/// The menu of the connection says why it has no query tab.
#[gpui_kit::test]
async fn a_connection_without_sql_has_no_query_tab(cx: &mut TestAppContext) {
    let server = server();
    let (window, _saved) = tree_of(cx, &server.url()).await;
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &["shop-dev"]);
        let id = reveal(window, ix, cx);
        window.right_click(id, cx);
        window.render_frame(cx);
        assert_eq!(window.find("menu-new-tab").disabled(), Some(true));
        window.press("escape", cx);
        window.render_frame(cx);
        let ix = place(window, cx, &["shop-dev"]);
        let id = reveal(window, ix, cx);
        window.double_click(id, cx);
    });
    tree_shows(cx, window, &["shop-dev", "shop"]).await;
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["Query 1"], "no tab opened");
    });
    commands(&server);
}

/// A double click on a collection or a view opens its tab, and leaves its branch closed.
#[gpui_kit::test]
async fn a_double_click_on_a_collection_opens_its_tab(cx: &mut TestAppContext) {
    let server = server();
    let (window, _saved) = tree_of(cx, &format!("{}/shop", server.url())).await;
    open_path(cx, window, &["shop-dev"]);
    tree_shows(cx, window, &["shop-dev", "shop", "orders"]).await;
    for name in ["orders", "paid_orders"] {
        act(cx, window, |window, cx| {
            let ix = place(window, cx, &["shop-dev", "shop", name]);
            assert!(matches!(
                tree_rows(window, cx)[ix].key,
                NodeKey::Documents(..)
            ));
            let id = reveal(window, ix, cx);
            window.double_click(id, cx);
            window.render_frame(cx);
        });
        label_starting(cx, window, "result-rows", "3 documents").await;
    }
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["orders", "paid_orders"]);
        assert!(!is_open(window, cx, &["shop-dev", "shop", "orders"]));
    });
    commands(&server);
}

#[gpui_kit::test]
async fn the_filter_says_which_databases_it_cannot_search(cx: &mut TestAppContext) {
    let server = server();
    let (window, _saved) = tree_of(cx, &format!("{}/shop", server.url())).await;
    open_path(cx, window, &["shop-dev"]);
    tree_shows(cx, window, &["shop-dev", "shop", "orders"]).await;
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &["shop-dev"]);
        let id = reveal(window, ix, cx);
        window.click(id, cx);
        window.press(&common::key("cmd-f"), cx);
        window.render_frame(cx);
        window.input("orders", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            outline(window, cx),
            [
                "- shop-dev : MongoDB",
                "  - shop",
                "    + orders",
                "    paid_orders : view on orders",
            ]
        );
        assert_eq!(
            label(window, "tree-filter-note"),
            "Searching loaded databases only. 1 database is not loaded yet."
        );
    });
    act(cx, window, |window, cx| {
        window.press("escape", cx);
        window.render_frame(cx);
    });
    open_path(cx, window, &["shop-dev", "zoo"]);
    tree_shows(cx, window, &["shop-dev", "zoo", "cats"]).await;
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-f"), cx);
        window.render_frame(cx);
        window.input("orders", cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "tree-filter-note"),
            "Searching loaded databases only."
        );
    });
    commands(&server);
}

/// A refused read shows under its node, and Retry reads it again.
#[gpui_kit::test]
async fn a_read_that_fails_is_tried_again(cx: &mut TestAppContext) {
    let refuse = Arc::new(AtomicBool::new(true));
    let refusing = refuse.clone();
    let server = server_with(Shop::new(3), move |seen| {
        let refuses = seen.name() == "listCollections" && refusing.load(Ordering::SeqCst);
        refuses.then(|| refused(13, "Unauthorized", "not authorized on shop"))
    });
    let (window, _saved) = tree_of(cx, &format!("{}/shop", server.url())).await;
    open_path(cx, window, &["shop-dev"]);
    settle(cx, window, "the error", |window, cx| {
        outline(window, cx)
            .iter()
            .any(|row| row.contains("not authorized on shop"))
    })
    .await;
    refuse.store(false, Ordering::SeqCst);
    act(cx, window, |window, cx| {
        let ix = tree_rows(window, cx)
            .iter()
            .position(|row| !row.is_node())
            .expect("the error's row");
        window.click(("tree-retry", ix), cx);
    });
    tree_shows(cx, window, &["shop-dev", "shop", "orders"]).await;
    commands(&server);
}

/// The server went away between two reads: the driver opens its connection again by itself.
#[gpui_kit::test]
async fn a_connection_closed_while_idle_opens_again(cx: &mut TestAppContext) {
    let server = server_with(Shop::new(3), |seen| {
        let last = seen.name() == "listDatabases" && seen.connection == 0;
        last.then(|| match databases() {
            Reply::Document(document) => Reply::Last(document),
            other => other,
        })
    });
    let (window, _saved) = tree_of(cx, &server.url()).await;
    open_path(cx, window, &["shop-dev"]);
    tree_shows(cx, window, &["shop-dev", "shop"]).await;
    open_path(cx, window, &["shop-dev", "shop"]);
    tree_shows(cx, window, &["shop-dev", "shop", "orders"]).await;
    commands(&server);
}

#[gpui_kit::test]
async fn disconnect_closes_the_connection_of_the_tree(cx: &mut TestAppContext) {
    let server = server();
    let (window, _saved) = tree_of(cx, &format!("{}/shop", server.url())).await;
    open_path(cx, window, &["shop-dev"]);
    tree_shows(cx, window, &["shop-dev", "shop", "orders"]).await;
    let connections = |server: &Fake| {
        let seen = server.seen();
        seen.iter().map(|seen| seen.connection).max().unwrap() + 1
    };
    let before = connections(&server);
    menu(cx, window, &["shop-dev"], "menu-disconnect");
    settle(cx, window, "the closed tree", |window, cx| {
        outline(window, cx) == ["+ shop-dev : MongoDB"]
    })
    .await;
    open_path(cx, window, &["shop-dev"]);
    tree_shows(cx, window, &["shop-dev", "shop", "orders"]).await;
    assert!(connections(&server) > before, "a new connection");
    commands(&server);
}

fn new_dialog(window: &mut Window, cx: &mut App) {
    window.press(&common::key("cmd-n"), cx);
    window.render_frame(cx);
}

/// The dialog hears of the change once the window is done with the keys.
fn paste(cx: &mut TestAppContext, window: AnyWindowHandle, field: &'static str, text: &str) {
    cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
    act(cx, window, |window, cx| {
        window.click(field, cx);
        window.press(&common::key("cmd-v"), cx);
    });
}

/// A message scrolls the fields down to it.
fn to_top(window: &mut Window, cx: &mut App) {
    let up = ScrollDelta::Pixels(point(px(0.), px(2000.)));
    window.scroll("connection-dialog-body", up, cx);
    window.render_frame(cx);
}

fn value(window: &Window, id: &'static str) -> String {
    window.find(id).value().unwrap_or_default().to_owned()
}

async fn dialog(cx: &mut TestAppContext) -> (AnyWindowHandle, Saved) {
    let saved = store(&[]);
    let window = open(cx, &saved);
    settle(cx, window, "the first-run button", |window, _| {
        shows(window, "new-connection")
    })
    .await;
    act(cx, window, new_dialog);
    (window, saved)
}

/// The Host field starts with `localhost`; the paste goes behind it, and Type follows the address.
#[gpui_kit::test]
async fn an_address_pasted_into_host_fills_the_fields(cx: &mut TestAppContext) {
    let (window, saved) = dialog(cx).await;
    act(cx, window, |window, cx| {
        fill(window, "field-name", "shop-atlas", cx);
    });
    paste(
        cx,
        window,
        "field-host",
        "mongodb+srv://app:s3cret@cluster0.ab1cd.example.com/shop?retryWrites=true&w=majority\
         &replicaSet=atlas-1&connect_timeout=5",
    );
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "field-type"), "MongoDB");
        assert_eq!(value(window, "field-host"), "cluster0.ab1cd.example.com");
        assert_eq!(value(window, "field-port"), "DNS");
        window.click("field-port", cx);
        window.input("27018", cx);
        assert_eq!(value(window, "field-port"), "DNS");
        assert_eq!(window.find("field-dns").checked(), Some(true));
        assert!(!shows(window, "field-this-server"), "DNS names several");
        assert_eq!(value(window, "field-database"), "shop");
        assert_eq!(value(window, "field-user"), "app");
        assert_eq!(value(window, "field-login-database"), "");
        assert_eq!(
            window.find("field-login-database").placeholder(),
            Some("admin")
        );
        assert_eq!(
            label(window, "address-filled"),
            "Filled in from the address you pasted. Left out, because they do not change reading: \
             retryWrites, w."
        );
        assert_eq!(label(window, "page-tls"), "TLS, Verify CA and host name");
        // Undo does not bring the address back.
        window.click("field-host", cx);
        window.press(&common::key("cmd-z"), cx);
        window.render_frame(cx);
        assert_eq!(value(window, "field-host"), "cluster0.ab1cd.example.com");
    });
    save_untested(cx, window).await;
    let list = saved.list();
    let config = &list[0].config;
    assert_eq!(config.kind, Database::MongoDb);
    assert_eq!(config.host.as_deref(), Some("cluster0.ab1cd.example.com"));
    assert_eq!(config.port, None);
    assert_eq!(
        config.set,
        ServerSet {
            srv: true,
            name: Some("atlas-1".into()),
            ..ServerSet::default()
        }
    );
    assert_eq!(config.options["connect_timeout"], "5");
    assert_eq!(config.tls.mode, Some(TlsMode::VerifyFull));
    assert_eq!(list[0].password, PasswordStorage::Keychain);
    let file = std::fs::read_to_string(saved.store.path()).unwrap();
    assert!(!file.contains(PASSWORD), "{file}");
    assert!(!file.contains("retryWrites"), "{file}");
}

/// Saves without a server to try: the connection of the first Save fails or is refused by DNS.
async fn save_untested(cx: &mut TestAppContext, window: AnyWindowHandle) {
    act(cx, window, |window, cx| window.click("save", cx));
    message_starting(cx, window, "Could not connect: ").await;
    act(cx, window, |window, cx| {
        window.click("save-without-testing", cx)
    });
    dialog_closed(cx, window).await;
}

/// What cannot be read leaves Host as it was, and no password in sight.
#[gpui_kit::test]
async fn an_address_that_cannot_be_read_is_not_kept(cx: &mut TestAppContext) {
    let (window, _saved) = dialog(cx).await;
    for (address, said) in [
        (
            "mongodb://app:s3cret@db1/?authMechanism=MONGODB-AWS",
            "querydo cannot log in with MONGODB-AWS yet. It can use a password or a client \
             certificate.",
        ),
        (
            "mongodb://app:s3cret?x@db1/shop",
            "The address cannot be read. In a password, write / as %2F, ? as %3F and # as %23.",
        ),
    ] {
        paste(cx, window, "field-host", address);
        act(cx, window, |window, _| {
            assert_eq!(label(window, "dialog-message"), said);
            assert_eq!(value(window, "field-host"), "localhost");
            assert_eq!(value(window, "field-password"), "");
            assert_eq!(label(window, "field-type"), "PostgreSQL");
        });
    }
    // The address of a database with one server is left alone, as before.
    paste(cx, window, "field-host", "postgres://db1");
    act(cx, window, |window, _| {
        assert!(value(window, "field-host").contains("postgres://db1"));
    });
}

/// Typed by hand, the address goes into the fields when the user leaves Host, or tests at once.
#[gpui_kit::test]
async fn an_address_typed_by_hand_fills_the_fields_too(cx: &mut TestAppContext) {
    let server = server();
    let (window, _saved) = dialog(cx).await;
    let address = format!("mongodb://127.0.0.1:{}/zoo", server.port);
    act(cx, window, |window, cx| {
        pick_type(window, "type-mongodb", cx);
        fill(window, "field-name", "shop-dev", cx);
        fill(window, "field-host", "", cx);
        window.click("field-host", cx);
        for letter in address.chars() {
            window.input(&letter.to_string(), cx);
        }
        window.render_frame(cx);
        assert_eq!(value(window, "field-host"), address);
        window.click("test-connection", cx);
        window.render_frame(cx);
        assert_eq!(value(window, "field-host"), "127.0.0.1");
        assert_eq!(value(window, "field-port"), server.port.to_string());
        assert_eq!(value(window, "field-database"), "zoo");
    });
    message_starting(cx, window, "Connected to MongoDB 9.0.9 in ").await;
    commands(&server);
}

/// The password goes to the keychain, never to the file, and opens the tree without asking.
#[gpui_kit::test]
async fn a_new_connection_keeps_its_password_in_the_keychain(cx: &mut TestAppContext) {
    let mut shop = Shop::new(3);
    let mut login = Login::new("app", PASSWORD);
    login.database = "shop";
    shop.login = Some(login);
    let server = server_with(shop, |_| None);
    let (window, saved) = dialog(cx).await;
    act(cx, window, |window, cx| {
        pick_type(window, "type-mongodb", cx);
        assert_eq!(value(window, "field-port"), "27017");
        fill(window, "field-name", "shop-dev", cx);
        fill(window, "field-host", "127.0.0.1", cx);
        fill(window, "field-port", &server.port.to_string(), cx);
        fill(window, "field-user", "app", cx);
        fill(window, "field-password", PASSWORD, cx);
        assert!(!shows(window, "field-read-only-always"));
        assert_eq!(window.find("field-read-only").checked(), Some(false));
        window.click("test-connection", cx);
    });
    // The user is in `shop`, not in `admin`.
    let text = message_starting(cx, window, "Could not connect: ").await;
    assert_eq!(
        text,
        "Could not connect: the server did not accept this user and password. The user may have \
         been created in a database other than admin."
    );
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "fix-error"), "Edit Login Database");
        window.click("fix-error", cx);
        window.render_frame(cx);
        assert_eq!(window.find("field-login-database").focused(), Some(true));
        window.input("shop", cx);
        window.click("test-connection", cx);
    });
    let text = message_starting(cx, window, "Connected to MongoDB 9.0.9 in ").await;
    assert!(text.ends_with(" ms."), "{text}");
    act(cx, window, |window, cx| {
        assert!(!shows(window, "dialog-warning"));
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    let list = saved.list();
    assert_eq!(list[0].config.set.auth_database.as_deref(), Some("shop"));
    assert_eq!(list[0].password, PasswordStorage::Keychain);
    let file = std::fs::read_to_string(saved.store.path()).unwrap();
    assert!(!file.contains(PASSWORD), "{file}");

    tree_shows(cx, window, &["shop-dev"]).await;
    open_path(cx, window, &["shop-dev"]);
    tree_shows(cx, window, &["shop-dev", "Zoo"]).await;
    commands(&server);
}

/// What a server that does not fit answers, word for word, and the button that puts it right.
#[gpui_kit::test]
async fn the_dialog_says_why_a_server_does_not_fit(cx: &mut TestAppContext) {
    let needs_user = {
        let mut shop = Shop::new(3);
        shop.login = Some(Login::new("app", PASSWORD));
        server_with(shop, |_| None)
    };
    let closes = server_with(Shop::new(3), |_| Some(Reply::Close));
    let old = {
        let mut shop = Shop::new(3);
        shop.wire = 8;
        server_with(shop, |_| None)
    };
    let mut servers = VecDeque::from([
        (
            &needs_user,
            "Could not connect: this server needs a user and password.",
            None,
        ),
        (
            &closes,
            "Could not connect: the server closed the connection. It may need TLS.",
            Some("Open TLS Tab"),
        ),
        (
            &old,
            "Could not connect: this server runs MongoDB 4.2. querydo needs 4.4 or newer.",
            None,
        ),
    ]);
    while let Some((server, said, button)) = servers.pop_front() {
        let (window, _saved) = dialog(cx).await;
        paste(cx, window, "field-host", &server.url());
        act(cx, window, |window, cx| {
            fill(window, "field-name", "shop-dev", cx);
            assert_eq!(
                label(window, "address-filled"),
                "Filled in from the address you pasted."
            );
            window.click("test-connection", cx);
        });
        let text = message_starting(cx, window, "Could not connect: ").await;
        assert_eq!(text, said);
        act(cx, window, |window, _| {
            let shown = shows(window, "fix-error").then(|| label(window, "fix-error"));
            assert_eq!(shown.as_deref(), button);
            window.remove_window();
        });
        cx.run_until_parked();
        only_reads(&server.seen());
    }
}

/// The primary it names cannot be reached: reading from this server only is one click away.
#[gpui_kit::test]
async fn a_primary_out_of_reach_offers_this_server_only(cx: &mut TestAppContext) {
    let mut shop = Shop::new(3);
    shop.hello = doc! {
        "isWritablePrimary": false, "secondary": true, "setName": "rs0",
        "primary": "127.0.0.1:1", "hosts": ["127.0.0.1:1"],
    };
    let server = server_with(shop, |_| None);
    let (window, saved) = dialog(cx).await;
    paste(cx, window, "field-host", &server.url());
    act(cx, window, |window, cx| {
        fill(window, "field-name", "shop-dev", cx);
        window.click("test-connection", cx);
    });
    let text = message_starting(cx, window, "Could not connect: ").await;
    assert_eq!(
        text,
        "Could not connect: the server named 127.0.0.1:1 as the primary, and that address cannot \
         be reached from here."
    );
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "fix-error"), "Connect to This Server Only");
        assert_eq!(window.find("field-this-server").checked(), Some(false));
        window.click("fix-error", cx);
    });
    message_starting(cx, window, "Connected to MongoDB 9.0.9 in ").await;
    act(cx, window, |window, cx| {
        assert_eq!(window.find("field-this-server").checked(), Some(true));
        assert_eq!(
            label(window, "field-host-hint"),
            "Reads from this server even when it is not the primary. Its data can be a little \
             behind."
        );
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    assert!(saved.list()[0].config.set.direct);
    commands(&server);
}

/// A server older than those querydo is tested with connects, and the second line says so.
#[gpui_kit::test]
async fn an_old_server_connects_with_a_warning(cx: &mut TestAppContext) {
    let mut shop = Shop::new(3);
    shop.wire = 17;
    let server = server_with(shop, |seen| {
        (seen.name() == "explain")
            .then(|| doc! { "serverInfo": { "version": "6.0.28" }, "ok": 1.0 }.into())
    });
    let (window, _saved) = dialog(cx).await;
    paste(cx, window, "field-host", &server.url());
    act(cx, window, |window, cx| {
        fill(window, "field-name", "shop-dev", cx);
        window.click("test-connection", cx);
    });
    message_starting(cx, window, "Connected to MongoDB 6.0.28 in ").await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "dialog-warning"),
            "querydo is tested with MongoDB 7.0 and newer. Reading from 6.0 should work, but it \
             is not in the tests."
        );
        to_top(window, cx);
        pick_type(window, "type-qdrant", cx);
        assert!(!shows(window, "dialog-warning"));
    });
}

/// Several servers go into one field; Edit shows them again and keeps what it has no field for.
#[gpui_kit::test]
async fn several_servers_are_saved_and_edited(cx: &mut TestAppContext) {
    let (window, saved) = dialog(cx).await;
    paste(
        cx,
        window,
        "field-host",
        "mongodb://app@127.0.0.1:1,127.0.0.1:2/shop?replicaSet=rs0",
    );
    act(cx, window, |window, cx| {
        fill(window, "field-name", "shop-dev", cx);
        assert_eq!(value(window, "field-host"), "127.0.0.1, 127.0.0.1:2");
        assert_eq!(value(window, "field-port"), "1");
        assert_eq!(value(window, "field-login-database"), "shop");
        assert_eq!(window.find("field-this-server").disabled(), Some(true));
        assert_eq!(
            label(window, "field-host-hint"),
            "Several servers of one replica set. querydo connects to the first one that answers, \
             then to the primary it names."
        );
    });
    save_untested(cx, window).await;
    assert!(!saved.list()[0].read_only);
    let set = saved.list()[0].config.set.clone();
    let second = HostPort {
        host: "127.0.0.1".into(),
        port: Some(2),
    };
    assert_eq!(
        set,
        ServerSet {
            more: vec![second.clone()],
            name: Some("rs0".into()),
            auth_database: Some("shop".into()),
            ..ServerSet::default()
        }
    );

    tree_shows(cx, window, &["shop-dev"]).await;
    menu(cx, window, &["shop-dev"], "menu-edit");
    act(cx, window, |window, cx| {
        assert_eq!(value(window, "field-host"), "127.0.0.1, 127.0.0.1:2");
        assert_eq!(value(window, "field-port"), "1");
        fill(window, "field-name", "shop-two", cx);
    });
    save_untested(cx, window).await;
    assert_eq!(saved.list()[0].config.set, set, "nothing lost");
    assert!(!saved.list()[0].read_only);

    // Other servers are another replica set.
    tree_shows(cx, window, &["shop-two"]).await;
    menu(cx, window, &["shop-two"], "menu-edit");
    act(cx, window, |window, cx| {
        fill(window, "field-host", "127.0.0.1:3", cx);
    });
    save_untested(cx, window).await;
    let config = saved.list()[0].config.clone();
    assert_eq!((config.port, config.set.name), (Some(3), None));
    assert!(config.set.more.is_empty());
}

/// A copy asks the same servers for the same user, with a password of its own.
#[gpui_kit::test]
async fn a_copy_has_the_servers_and_the_password(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let url = "mongodb://app@127.0.0.1:1,127.0.0.1:2/shop?replicaSet=rs0";
    let config = ConnectionConfig::read_url(url).unwrap().config;
    let password = SecretString::from(PASSWORD);
    let first = saved
        .store
        .add(
            "shop",
            &config,
            AddOptions::default(),
            Some(&password),
            Prompt::Never,
        )
        .unwrap();
    let window = open(cx, &saved);
    tree_shows(cx, window, &["shop"]).await;
    menu(cx, window, &["shop"], "menu-duplicate");
    settle(cx, window, "the copy's dialog", |window, _| {
        shows(window, "connection-dialog")
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(value(window, "field-host"), "127.0.0.1, 127.0.0.1:2");
        assert_eq!(value(window, "field-login-database"), "shop");
        fill(window, "field-name", "shop copy", cx);
    });
    save_untested(cx, window).await;
    let list = saved.list();
    let copy = list.iter().find(|saved| saved.name == "shop copy").unwrap();
    assert_eq!(copy.config.set, config.set);
    assert_ne!(copy.id, first.id);
    let kept = saved
        .secrets
        .get(&copy.id.password_account(), Prompt::Never)
        .unwrap();
    assert_eq!(kept.unwrap().expose_secret(), PASSWORD);
}

/// With the user gone the certificate logs in, and a password kept for that user goes too.
#[gpui_kit::test]
async fn a_connection_without_its_user_forgets_the_password(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let config = ConnectionConfig::read_url("mongodb://app@127.0.0.1:1/shop")
        .unwrap()
        .config;
    let password = SecretString::from(PASSWORD);
    let id = saved
        .store
        .add(
            "shop",
            &config,
            AddOptions::default(),
            Some(&password),
            Prompt::Never,
        )
        .unwrap()
        .id;
    let kept = || {
        saved
            .secrets
            .get(&id.password_account(), Prompt::Never)
            .unwrap()
            .is_some()
    };
    assert!(kept());
    let window = open(cx, &saved);
    tree_shows(cx, window, &["shop"]).await;
    menu(cx, window, &["shop"], "menu-edit");
    act(cx, window, |window, cx| fill(window, "field-user", "", cx));
    save_untested(cx, window).await;
    assert_eq!(saved.list()[0].config.user, None);
    assert_eq!(saved.list()[0].password, PasswordStorage::None);
    assert!(!kept());
}

/// What cannot be connected to is refused at its field before anything is tried.
#[gpui_kit::test]
async fn what_does_not_fit_is_refused_in_the_form(cx: &mut TestAppContext) {
    let (window, saved) = dialog(cx).await;
    act(cx, window, |window, cx| {
        pick_type(window, "type-mongodb", cx);
        fill(window, "field-name", "shop-dev", cx);
        let refused = |window: &mut Window, cx: &mut App, said: &str| {
            window.click("save", cx);
            window.render_frame(cx);
            assert_eq!(label(window, "dialog-message"), said);
            to_top(window, cx);
        };
        fill(window, "field-host", "db1:port", cx);
        refused(
            window,
            cx,
            "Each server is written host or host:port, with a comma between two.",
        );
        fill(window, "field-host", "db1, db2", cx);
        window.click("field-dns", cx);
        window.render_frame(cx);
        refused(
            window,
            cx,
            "Enter one host name without a port. DNS names the servers.",
        );
        fill(window, "field-host", "db1:27017", cx);
        refused(
            window,
            cx,
            "Enter one host name without a port. DNS names the servers.",
        );
        window.click("field-dns", cx);
        window.render_frame(cx);
        fill(window, "field-host", "127.0.0.1", cx);
        fill(window, "field-password", PASSWORD, cx);
        window.click("page-tls", cx);
        window.render_frame(cx);
        window.click("save", cx);
        window.render_frame(cx);
        assert_eq!(
            label(window, "dialog-message"),
            "Enter the user this password is for."
        );
        assert_eq!(window.find("field-user").focused(), Some(true));
    });
    assert!(saved.list().is_empty());
}

/// The TLS tab has no Prefer, and says that a certificate also logs in.
#[gpui_kit::test]
async fn the_tls_tab_of_a_server_with_client_certificates(cx: &mut TestAppContext) {
    let (window, _saved) = dialog(cx).await;
    act(cx, window, |window, cx| {
        pick_type(window, "type-mongodb", cx);
        // One server elsewhere is enough for TLS that checks.
        fill(window, "field-host", "localhost", cx);
        assert_eq!(label(window, "page-tls"), "TLS, Off");
        fill(window, "field-host", "localhost, db1.example.com", cx);
        assert_eq!(label(window, "page-tls"), "TLS, Verify CA and host name");
        fill(window, "field-host", "localhost", cx);
        window.click("field-dns", cx);
        window.render_frame(cx);
        assert_eq!(label(window, "page-tls"), "TLS, Verify CA and host name");
        window.click("page-tls", cx);
        window.render_frame(cx);
        assert_eq!(
            label(window, "field-client-cert-hint"),
            "With User and Password empty, the certificate also logs you in (X.509)."
        );
        window.click("field-tls-mode", cx);
        window.render_frame(cx);
        let modes: Vec<String> = (0..4_usize)
            .map(|ix| label(window, ("tls-mode", ix)))
            .collect();
        assert_eq!(
            modes,
            ["Off", "Require", "Verify CA", "Verify CA and host name"]
        );
    });
}
