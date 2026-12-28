//! The tab of a collection of documents, against a server that answers as MongoDB does and records
//! what it is asked. Whatever these tests do, the app sends only the commands the driver allows.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use bson::{Bson, Document, doc};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ScrollDelta, TestAppContext, Window, point, px,
};
use qd_desktop::documents_tab::Problem;
use qd_desktop::workspace::Workspaces;
use qd_desktop::{CloseTab, DisconnectConnection};
use tokio::runtime::Runtime;

#[path = "documents_tab/columns.rs"]
mod columns;
#[allow(dead_code)]
mod common;
#[path = "documents_tab/edit.rs"]
mod edit;
#[path = "documents_tab/export.rs"]
mod export;
#[allow(dead_code)]
#[path = "../../../crates/qd-driver-mongodb/tests/common/fake.rs"]
mod fake;
#[path = "documents_tab/filter.rs"]
mod filter;
#[path = "documents_tab/history.rs"]
mod history;
#[path = "documents_tab/links.rs"]
mod links;
#[path = "documents_tab/pipeline.rs"]
mod pipeline;
#[path = "documents_tab/pipeline_names.rs"]
mod pipeline_names;
#[path = "documents_tab/properties.rs"]
mod properties;
#[path = "documents_tab/rows.rs"]
mod rows;
#[path = "documents_tab/save.rs"]
mod save;
#[path = "documents_tab/sort.rs"]
mod sort;
#[path = "documents_tab/tree_edit.rs"]
mod tree_edit;

use common::*;
use fake::{Fake, Reply, Seen, Shop, fake as serve, is_index_look, list, only_reads, refused};

static SERVERS: LazyLock<Runtime> = LazyLock::new(|| Runtime::new().unwrap());

/// What the server does with the command `Server::on` names.
const ANSWERS: u8 = 0;
const HANGS: u8 = 1;
const CLOSES: u8 = 2;
const REFUSES: u8 = 3;
/// The cursor is gone, as after ten minutes without a read.
const FORGETS: u8 = 4;

struct Server {
    fake: Fake,
    how: Arc<AtomicU8>,
    dropped: Arc<AtomicBool>,
}

impl Server {
    /// `shop` with `orders` of `count` documents `{_id: 1, n: 1}`, `old`, the view `paid`, and
    /// `mixed`, whose documents do not have the same keys, `sales` ([`filter::sales`]); `zoo`
    /// with an `orders` of its own. `command` is answered as [`Server::set`] says.
    fn on(command: &'static str, shop: Shop) -> Self {
        Self::of_version("9.0.9", command, shop)
    }

    fn of_version(version: &'static str, command: &'static str, mut shop: Shop) -> Self {
        let how = Arc::new(AtomicU8::new(ANSWERS));
        let dropped = Arc::new(AtomicBool::new(false));
        let (mode, gone) = (how.clone(), dropped.clone());
        let fake = SERVERS.block_on(serve(move |seen: &Seen| {
            let name = seen.name();
            let of = seen.command.get_str(name).unwrap_or_default();
            // The tree asks these too, over the first connection.
            if name == command && (seen.connection > 0 || name == "getMore") {
                match mode.load(Ordering::SeqCst) {
                    HANGS => return Reply::Hang,
                    CLOSES => return Reply::Close,
                    REFUSES => return refused(13, "Unauthorized", "not authorized on shop"),
                    FORGETS => return refused(43, "CursorNotFound", "cursor id 101 not found"),
                    _ => {}
                }
            }
            match (name, of) {
                ("explain", _) => plan(seen.command.get_document("explain").unwrap(), version),
                ("listDatabases", _) => {
                    doc! { "databases": [{ "name": "shop" }, { "name": "zoo" }], "ok": 1.0 }.into()
                }
                ("listCollections", _) => {
                    let database = seen.command.get_str("$db").unwrap();
                    collections(database, gone.load(Ordering::SeqCst))
                }
                ("listIndexes", "orders") if !gone.load(Ordering::SeqCst) => list(
                    "shop.orders",
                    vec![
                        doc! { "v": 2, "key": { "_id": 1 }, "name": "_id_" },
                        doc! { "v": 2, "key": { "n": 1 }, "name": "n_1" },
                    ],
                ),
                ("listIndexes", "sales") => list(
                    "shop.sales",
                    vec![
                        doc! { "v": 2, "key": { "_id": 1 }, "name": "_id_" },
                        doc! { "v": 2, "key": { "customer_id": 1 }, "name": "customer_id_1" },
                    ],
                ),
                ("listIndexes", "long") => list("shop.long", properties::indexes_of_long()),
                ("listIndexes", _) => list("shop.other", Vec::new()),
                ("aggregate", of) if properties::asks_sizes(&seen.command) => {
                    properties::sizes(of, gone.load(Ordering::SeqCst))
                }
                ("find", "sales") => filter::find_sales(&seen.command),
                ("aggregate", "sales") => pipeline::aggregate_sales(&seen.command),
                ("find", "mixed") => list("shop.mixed", mixed()),
                ("find", "long") => {
                    let items: Vec<i32> = (0..1_200).collect();
                    list("shop.long", vec![doc! { "_id": 1, "items": items }])
                }
                ("find", "orders") if gone.load(Ordering::SeqCst) => {
                    list("shop.orders", Vec::new())
                }
                _ => shop.answer(seen),
            }
        }));
        Self { fake, how, dropped }
    }

    fn start(count: i64) -> Self {
        Self::on("find", Shop::new(count))
    }

    fn set(&self, how: u8) {
        self.how.store(how, Ordering::SeqCst);
    }

    /// `orders` is dropped.
    fn drop_orders(&self) {
        self.dropped.store(true, Ordering::SeqCst);
    }

    /// `name collection` of each command sent for a tab, once its connection was open; and that
    /// every command only reads.
    fn asked(&self) -> Vec<String> {
        let seen = self.fake.seen();
        only_reads(&seen);
        seen.iter()
            .filter(|seen| seen.connection > 0)
            .filter(|seen| !matches!(seen.name(), "hello" | "explain"))
            .map(|seen| {
                if is_index_look(&seen.command) {
                    return "currentOp -".into();
                }
                let of = match seen.name() {
                    "getMore" => seen.command.get_str("collection"),
                    name => seen.command.get_str(name),
                };
                format!("{} {}", seen.name(), of.unwrap_or("-"))
            })
            .collect()
    }

    fn count(&self, command: &str) -> usize {
        let of = |asked: &&String| asked.split(' ').next() == Some(command);
        self.asked().iter().filter(of).count()
    }
}

/// How the server would do a find: an index serves a filter that begins with its key, or else a sort
/// by its key alone.
fn plan(explained: &Document, version: &str) -> Reply {
    let keys = |of: &str| -> Vec<String> {
        let of = explained.get_document(of);
        of.map_or_else(|_| Vec::new(), |of| of.keys().cloned().collect())
    };
    let indexed = |key: &String| matches!(key.as_str(), "_id" | "n" | "customer_id");
    let sort = keys("sort");
    let filtered = keys("filter").iter().any(indexed);
    let sorted = !filtered && matches!(&sort[..], [key] if indexed(key));
    let mut stage = match filtered || sorted {
        true => doc! { "stage": "FETCH", "inputStage": { "stage": "IXSCAN", "indexName": "a_1" } },
        false => doc! { "stage": "COLLSCAN" },
    };
    if !sort.is_empty() && !sorted {
        stage = doc! { "stage": "SORT", "inputStage": stage };
    }
    doc! {
        "queryPlanner": { "winningPlan": stage },
        "serverInfo": { "version": version },
        "ok": 1.0,
    }
    .into()
}

fn collections(database: &str, dropped: bool) -> Reply {
    let table = |name: &str| doc! { "name": name, "type": "collection", "options": {} };
    let found = match database {
        "shop" if dropped => vec![table("mixed")],
        "shop" => vec![
            table("orders"),
            table("old"),
            table("mixed"),
            table("long"),
            table("sales"),
            doc! { "name": "paid", "type": "view", "options": {
                "viewOn": "orders",
                "pipeline": [{ "$match": { "status": "paid" } }, { "$limit": 5 }],
            } },
        ],
        _ => vec![table("orders")],
    };
    list("a.$cmd.listCollections", found)
}

fn mixed() -> Vec<Document> {
    vec![
        doc! {
            "_id": 1, "status": "paid", "coupon": "WELCOME",
            "address": { "city": "Hue", "geo": { "lat": 7.5 } },
            "items": [{ "sku": "S1", "quantity": 2 }, { "sku": "S2", "quantity": 1 }],
        },
        doc! {
            "_id": 2, "status": "", "coupon": Bson::Null,
            "address": { "city": "Turin", "geo": { "lat": 8.5 } }, "items": [],
        },
        doc! { "_id": 3, "status": "sent" },
    ]
}

async fn tree(cx: &mut TestAppContext, server: &Server) -> (AnyWindowHandle, Saved) {
    let url = format!("{}/shop", server.fake.url());
    let saved = store(&[("shop-dev", &url)]);
    let window = open(cx, &saved);
    open_tree(cx, window).await;
    (window, saved)
}

async fn open_tree(cx: &mut TestAppContext, window: AnyWindowHandle) {
    tree_shows(cx, window, &["shop-dev"]).await;
    act(cx, window, |window, cx| {
        open_node(window, &["shop-dev"], cx)
    });
    tree_shows(cx, window, &["shop-dev", "shop", "paid"]).await;
}

fn double_click(cx: &mut TestAppContext, window: AnyWindowHandle, path: &[&str]) {
    act(cx, window, |window, cx| {
        let ix = place(window, cx, path);
        let id = reveal(window, ix, cx);
        window.double_click(id, cx);
    });
}

fn open_shop(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    double_click(cx, window, &["shop-dev", "shop", name]);
}

/// The tab of `name` with its first documents.
async fn tab_of(cx: &mut TestAppContext, server: &Server, name: &str) -> (AnyWindowHandle, Saved) {
    let (window, saved) = tree(cx, server).await;
    open_shop(cx, window, name);
    settle(cx, window, "the documents", |window, _| {
        shows(window, "result-rows")
    })
    .await;
    (window, saved)
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    act(cx, window, |window, cx| {
        window.click(id, cx);
        window.render_frame(cx);
    });
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    act(cx, window, |window, cx| {
        keys(window, &[key], cx);
        window.render_frame(cx);
    });
}

fn scroll_down(cx: &mut TestAppContext, window: AnyWindowHandle) {
    act(cx, window, |window, cx| {
        window.scroll(
            "result-grid",
            ScrollDelta::Pixels(point(px(0.), px(-4000.))),
            cx,
        );
        window.render_frame(cx);
    });
}

/// The rows of the document in the panel: `+` a branch closed, `-` one open.
fn document(window: &Window, cx: &App) -> Vec<String> {
    let main = main_window(window, cx).read(cx);
    let panel = main.value_panel().read(cx);
    let rows = panel.tree().iter().map(|row| {
        let label = row.label();
        let mark = match (row.is_branch(), row.is_open()) {
            (true, true) => "- ",
            (true, false) => "+ ",
            (false, _) => "",
        };
        format!("{}{mark}{label}", "  ".repeat(row.depth()))
    });
    rows.collect()
}

fn press_row(cx: &mut TestAppContext, window: AnyWindowHandle, ix: usize) {
    act(cx, window, |window, cx| {
        window.click(("document-row", ix), cx);
        window.render_frame(cx);
    });
    cx.run_until_parked();
}

/// A click on the number of a row, with the panel open.
async fn pick_row(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize) {
    act(cx, window, |window, cx| {
        window.click(cell(row, 0), cx);
        window.render_frame(cx);
    });
    let title = format!("Row {} ", row + 1);
    label_starting(cx, window, "value-head", &title).await;
}

#[gpui_kit::test]
async fn a_collection_opens_its_first_documents_and_scrolls_for_more(cx: &mut TestAppContext) {
    let server = Server::start(1_200);
    let (window, _saved) = tab_of(cx, &server, "orders").await;
    label_starting(
        cx,
        window,
        "result-rows",
        "200 of about 1,200 documents loaded · scroll for more",
    )
    .await;
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["orders"]);
        assert_eq!(open_group(window), "shop-dev");
        assert_eq!(label(window, "page-data"), "Data");
        assert_eq!(label(window, "page-properties"), "Properties");
        assert!(!shows(window, "editor-area"));
        assert_ne!(window.find("footer-export").disabled(), Some(true));
        assert_eq!(
            label(window, "status-connection"),
            format!("shop-dev MongoDB 9.0.9 · 127.0.0.1:{}", server.fake.port)
        );
        assert_eq!(label(window, "status-session"), "Connected");
        assert_eq!(label(window, "cursor-position"), "shop.orders");
        assert!(!shows(window, "status-untested"));
        assert!(!shows(window, "status-mode"));
        assert!(!shows(window, "status-read-only"));
        assert_ne!(window.find("run").disabled(), Some(true));
        assert_eq!(window.find("run-script").disabled(), Some(true));
        assert_eq!(window.find("cancel").disabled(), Some(true));
        assert_eq!(window.find("connection").disabled(), Some(true));
    });
    assert_eq!(
        server.asked(),
        [
            "listIndexes orders",
            "listCollections -",
            "find orders",
            "count orders"
        ],
        "over a connection of its own"
    );
    let seen = server.fake.seen();
    let find = seen.iter().find(|seen| seen.name() == "find").unwrap();
    assert!(!find.command.contains_key("limit"), "{}", find.command);

    for _ in 0..40 {
        scroll_down(cx, window);
        let all = cx
            .update_window(window, |_, window, _| {
                label(window, "result-rows") == "1,200 documents"
            })
            .unwrap();
        if all {
            break;
        }
        pause(cx).await;
    }
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "1,200 documents");
        assert!(!shows(window, "collection-problem"));
    });

    // Opened again from the tree, the tab comes back as it is, without a read.
    let asked = server.asked().len();
    open_shop(cx, window, "orders");
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["orders"]);
        assert_eq!(label(window, "result-rows"), "1,200 documents");
    });
    pause(cx).await;
    assert_eq!(server.asked().len(), asked);
}

/// `Enter` opens it too, and Open Collection of the menu. A view reads the same way, and is not
/// counted: the server would have to read all of it.
#[gpui_kit::test]
async fn the_tree_opens_collections_and_views(cx: &mut TestAppContext) {
    let server = Server::start(300);
    let (window, _saved) = tree(cx, &server).await;
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &["shop-dev", "shop", "paid"]);
        let id = reveal(window, ix, cx);
        window.right_click(id, cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "menu-copy-name"));
        assert!(shows(window, "menu-open-properties"));
        window.click("menu-open-collection", cx);
    });
    let loaded = "200 documents loaded · scroll for more";
    label_starting(cx, window, "result-rows", loaded).await;
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "result-rows"), loaded);
        assert!(documents(window, cx, |view| view.is_view()));
        let ix = place(window, cx, &["shop-dev", "shop", "old"]);
        let id = reveal(window, ix, cx);
        window.click(id, cx);
        keys(window, &["enter"], cx);
    });
    label_starting(cx, window, "result-rows", "200 of about 300").await;
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["paid", "old"]);
    });
    assert_eq!(server.count("count"), 1);
}

fn documents<T>(
    window: &Window,
    cx: &App,
    read: impl FnOnce(&qd_desktop::documents_tab::DocumentsView) -> T,
) -> T {
    let main = main_window(window, cx).read(cx);
    read(
        main.active_documents()
            .expect("a tab of documents")
            .read(cx),
    )
}

#[gpui_kit::test]
async fn a_missing_key_is_not_a_null(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = tab_of(cx, &server, "mixed").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "result-rows"), "3 documents");
        let coupons: Vec<_> = (0..3).map(|row| cell_text(window, row, 3)).collect();
        assert_eq!(coupons, ["WELCOME", "NULL", "—"]);
        assert_eq!(cell_text(window, 1, 2), "", "an empty text is a blank cell");
        window.click(cell(2, 3), cx);
        window.render_frame(cx);
        assert_eq!(label(window, "selected-cell"), "Row 3 · coupon");
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("before".into()));
        keys(window, &["cmd-c"], cx);
    });
    assert_eq!(clipboard(cx), "", "a dash copies as nothing");
    press(cx, window, "cmd-a");
    press(cx, window, "cmd-c");
    let copied = clipboard(cx);
    let rows: Vec<Vec<&str>> = copied
        .lines()
        .map(|line| line.split('\t').collect())
        .collect();
    assert_eq!(rows[0][..3], ["1", "paid", "WELCOME"]);
    assert_eq!(rows[1][..3], ["2", "", ""]);
    assert_eq!(rows[2][..3], ["3", "sent", ""]);
    act(cx, window, |window, _| {
        assert_eq!(label(window, "selection-rows"), "3 rows selected");
        assert!(shows(window, "selection-copy"));
        assert!(shows(window, "selection-export"));
    });
    press(cx, window, "escape");

    // The pointer over a cell without a value says which it is.
    for (row, said) in [(1, "coupon is NULL."), (2, "This document has no coupon.")] {
        act(cx, window, |window, cx| {
            window.hover(cell(row, 3), cx);
        });
        cx.executor().advance_clock(Duration::from_secs(1));
        settle(cx, window, "the tooltip", |window, _| {
            window
                .try_find("absent-tip")
                .is_some_and(|tip| tip.label() == Some(said))
        })
        .await;
    }
}

/// Only what works is in the menus.
#[gpui_kit::test]
async fn the_menus_offer_what_a_tab_of_documents_does(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = tab_of(cx, &server, "orders").await;
    act(cx, window, |window, cx| {
        window.click(cell(1, 2), cx);
        window.right_click(cell(1, 2), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "menu-copy-headers"));
        assert!(!shows(window, "menu-find-similar"));
        for edits in [
            "menu-edit-cell",
            "menu-set-null",
            "menu-remove-key",
            "menu-add-row",
            "menu-duplicate-row",
            "menu-delete-row",
        ] {
            assert_ne!(window.find(edits).disabled(), Some(true), "{edits}");
        }
        assert_eq!(window.find("menu-revert").disabled(), Some(true));
        assert_ne!(window.find("menu-export").disabled(), Some(true));
        assert_eq!(label(window, "menu-copy-notation"), "Copy for mongosh");
        assert_eq!(label(window, "menu-follow-link"), "Follow Link…");
        // Copy with Headers, by the keys.
        keys(window, &["end", "up", "up", "up", "enter"], cx);
    });
    assert_eq!(clipboard(cx), "n\n2");
    act(cx, window, |window, cx| {
        window.right_click(("column-head", 1usize), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "menu-sort-ascending"));
        for not in ["menu-clear-filter", "menu-remove-column"] {
            assert!(!shows(window, not), "{not}");
        }
        window.click("menu-pin-column", cx);
        window.render_frame(cx);
    });
    // The pin stays for the documents of the next Run.
    press(cx, window, "cmd-enter");
    settle(cx, window, "the second read", |_, _| {
        server.count("find") == 2
    })
    .await;
    act(cx, window, |window, cx| {
        window.click(cell(1, 2), cx);
        window.render_frame(cx);
        assert!(shows(window, "pinned-edge"));
        let head = window.find(("column-head", 1usize));
        assert_eq!(head.description(), Some("pinned"));
        assert_eq!(cell_text(window, 1, 2), "2");
    });
    press(cx, window, "cmd-f");
    act(cx, window, |window, cx| {
        assert!(shows(window, "result-find-bar"));
        window.input("3", cx);
    });
    label_starting(cx, window, "result-find-count", "1 of ").await;
    assert_eq!(server.count("find"), 2, "nothing of this asked the server");
}

#[gpui_kit::test]
async fn a_row_shows_its_document_as_a_tree(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = tab_of(cx, &server, "mixed").await;
    act(cx, window, |window, cx| {
        window.click(cell(0, 1), cx);
        keys(window, &["space"], cx);
        window.render_frame(cx);
        assert!(shows(window, "value-panel-area"));
    });
    pick_row(cx, window, 0).await;
    act(cx, window, |window, cx| {
        let head = label(window, "value-head");
        assert!(
            head.starts_with("Row 1 5 keys · ") && head.ends_with(" B"),
            "{head}"
        );
        assert_eq!(
            document(window, cx),
            [
                "_id 1 int",
                "status paid string",
                "coupon WELCOME string",
                r#"+ address {"city":"Hue","geo":{"lat":7.5}} object"#,
                r#"+ items [{"sku":"S1","quantity":2},{"sku":"S2","quantity":1}] array · 2"#,
            ]
        );
        assert_eq!(label(window, "value-count"), "Copy writes Extended JSON.");
        assert!(!shows(window, "value-wrap"));
    });
    press_row(cx, window, 4);
    press_row(cx, window, 3);
    press_row(cx, window, 7);
    let shown = [
        "_id 1 int",
        "status paid string",
        "coupon WELCOME string",
        "- address object",
        "  city Hue string",
        r#"  + geo {"lat":7.5} object"#,
        "- items array · 2",
        "  - 0 object",
        "    sku S1 string",
        "    quantity 2 int",
        r#"  + 1 {"sku":"S2","quantity":1} object"#,
    ];
    act(cx, window, |window, cx| {
        assert_eq!(document(window, cx), shown);
        window.right_click(("document-row", 8usize), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, cx| {
        window.click("menu-copy-path", cx);
        window.render_frame(cx);
        assert!(!shows(window, "document-menu"));
    });
    assert_eq!(clipboard(cx), "items.0.sku");
    act(cx, window, |window, cx| {
        window.right_click(("document-row", 3usize), cx);
        window.render_frame(cx);
    });
    click(cx, window, "menu-copy-value");
    cx.run_until_parked();
    assert_eq!(clipboard(cx), r#"{"city":"Hue","geo":{"lat":7.5}}"#);

    // The branches stay open in the next document, by the names of their keys.
    pick_row(cx, window, 1).await;
    act(cx, window, |window, cx| {
        assert_eq!(
            document(window, cx),
            [
                "_id 2 int",
                "status string",
                "coupon NULL null",
                "- address object",
                "  city Turin string",
                r#"  + geo {"lat":8.5} object"#,
                "items [] array · 0",
            ]
        );
        // There is nothing to copy of a NULL.
        window.right_click(("document-row", 2usize), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(window.find("menu-copy-value").disabled(), Some(true));
        keys(window, &["escape"], cx);
        window.render_frame(cx);
        assert!(!shows(window, "document-menu"));
    });

    // JSON stays chosen, and Copy takes it whole either way.
    click(cx, window, "value-view-json");
    settle(cx, window, "the JSON", |window, cx| {
        panel_text(window, cx).starts_with("{\n")
    })
    .await;
    pick_row(cx, window, 2).await;
    act(cx, window, |window, cx| {
        assert_eq!(
            panel_text(window, cx),
            "{\n  \"_id\": 3,\n  \"status\": \"sent\"\n}"
        );
        assert_eq!(label(window, "value-count"), "4 lines");
        assert!(shows(window, "value-wrap"));
    });
    // The toast of the last copy lies over the foot of the panel.
    cx.executor().advance_clock(Duration::from_secs(10));
    click(cx, window, "value-copy");
    cx.run_until_parked();
    assert_eq!(clipboard(cx), "{\n  \"_id\": 3,\n  \"status\": \"sent\"\n}");
    click(cx, window, "value-view-tree");
    settle(cx, window, "the tree", |window, cx| {
        document(window, cx) == ["_id 3 int", "status sent string"]
    })
    .await;

    // A cell shows its value, and one of a missing key says so.
    act(cx, window, |window, cx| {
        window.click(cell(2, 3), cx);
        window.render_frame(cx);
    });
    label_starting(cx, window, "value-missing", "—").await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "value-missing"),
            "—\nThis document has no coupon."
        );
        window.click(cell(1, 3), cx);
        window.render_frame(cx);
    });
    label_starting(cx, window, "value-null", "NULL").await;
    assert_eq!(server.count("find"), 1, "all of it from the documents read");
}

/// An array of many items comes in parts, and a tab does not open what another one had open.
#[gpui_kit::test]
async fn a_long_array_opens_in_parts(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = tab_of(cx, &server, "long").await;
    act(cx, window, |window, cx| {
        window.click(cell(0, 1), cx);
        keys(window, &["space"], cx);
    });
    pick_row(cx, window, 0).await;
    press_row(cx, window, 1);
    act(cx, window, |window, cx| {
        let rows = document(window, cx);
        assert_eq!(rows.len(), 2 + 500 + 1);
        assert_eq!(rows[1], "- items array · 1,200");
        assert_eq!(rows[501], "  499 499 int");
        assert_eq!(rows[502], "  Show 500 more of 700");
        window.scroll(
            "document-tree",
            ScrollDelta::Pixels(point(px(0.), px(-500. * 22.))),
            cx,
        );
        window.render_frame(cx);
    });
    press_row(cx, window, 502);
    act(cx, window, |window, cx| {
        let rows = document(window, cx);
        assert_eq!(rows.len(), 2 + 1_000 + 1);
        assert_eq!(rows[1_002], "  Show 200 more of 200");
    });
    open_shop(cx, window, "mixed");
    label_starting(cx, window, "result-rows", "3 documents").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "value-head"), "Value", "nothing is picked");
        window.click(cell(0, 0), cx);
        window.render_frame(cx);
    });
    settle(cx, window, "the other document", |window, cx| {
        document(window, cx).len() == 5
    })
    .await;
    act(cx, window, |window, cx| {
        let rows = document(window, cx);
        assert!(rows[4].starts_with("+ items "), "{rows:?}");
    });
}

fn panel_text(window: &Window, cx: &App) -> String {
    let main = main_window(window, cx).read(cx);
    main.value_panel().read(cx).text(cx)
}

#[gpui_kit::test]
async fn an_empty_collection_and_one_that_is_gone_differ(cx: &mut TestAppContext) {
    let server = Server::start(0);
    let (window, _saved) = tab_of(cx, &server, "orders").await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "data-empty"),
            "This collection has no documents."
        );
        assert_eq!(label(window, "result-rows"), "0 documents");
    });
    open_shop(cx, window, "old");
    label_starting(cx, window, "result-rows", "0 documents").await;

    // The server answers a read of a collection that is gone with no documents.
    server.drop_orders();
    let gone = "orders no longer exists on shop-dev.";
    let note = "Refresh the connection to read the list again.";
    act(cx, window, |window, cx| show_tab(window, "orders", cx));
    press(cx, window, "cmd-enter");
    let said = label_starting(cx, window, "collection-problem", "orders").await;
    assert_eq!(said, format!("{gone} {note}"));
    press(cx, window, "cmd-w");
    open_shop(cx, window, "orders");
    let said = label_starting(cx, window, "collection-gone", "orders").await;
    assert_eq!(said, format!("{gone}\n{note}"));
}

#[gpui_kit::test]
async fn cancel_stops_the_first_read_and_run_reads_again(cx: &mut TestAppContext) {
    let server = Server::start(3);
    server.set(HANGS);
    let (window, _saved) = tree(cx, &server).await;
    open_shop(cx, window, "orders");
    let waiting = label_starting(cx, window, "collection-waiting", "Running · ").await;
    assert!(
        waiting.ends_with("s\nWaiting for the first documents."),
        "{waiting}"
    );
    settle(cx, window, "the read", |_, _| server.count("find") == 1).await;
    act(cx, window, |window, _| {
        assert_eq!(window.find("run").disabled(), Some(true));
        assert_ne!(window.find("cancel").disabled(), Some(true));
    });
    click(cx, window, "collection-cancel");
    let said = label_starting(cx, window, "collection-cancelled", "Cancelled after ").await;
    assert!(
        said.ends_with(".\nquerydo closed the connection, so the server stops too."),
        "{said}"
    );
    settle(cx, window, "the connection closed", |_, _| {
        server.fake.closed.load(Ordering::SeqCst) == 1
    })
    .await;

    server.set(ANSWERS);
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "result-rows", "3 documents").await;

    // The documents stay while a Run waits, or stops.
    server.set(HANGS);
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "run-progress", "Running · ").await;
    settle(cx, window, "the read", |_, _| server.count("find") == 3).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "3 documents")
    });
    press(cx, window, "cmd-.");
    let said = label_starting(cx, window, "documents-cancelled", "Cancelled after ").await;
    assert!(
        said.ends_with(". The grid shows the documents read before."),
        "{said}"
    );
    server.set(ANSWERS);
    click(cx, window, "run");
    settle(cx, window, "the line to go", |window, _| {
        !shows(window, "documents-cancelled") && !shows(window, "run-progress")
    })
    .await;
}

/// More documents that take long can be stopped; those there stay, and Run starts again.
#[gpui_kit::test]
async fn cancel_stops_the_documents_on_their_way(cx: &mut TestAppContext) {
    let server = Server::on("getMore", Shop::new(5_000));
    let (window, _saved) = tab_of(cx, &server, "orders").await;
    server.set(HANGS);
    scroll_down(cx, window);
    label_starting(cx, window, "run-progress", "Running · ").await;
    act(cx, window, |window, _| {
        assert_eq!(window.find("run").disabled(), Some(true));
        assert_ne!(window.find("cancel").disabled(), Some(true));
    });
    press(cx, window, "cmd-.");
    label_starting(cx, window, "documents-cancelled", "Cancelled after ").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "result-rows"), "200 documents · cancelled");
        assert!(!shows(window, "run-progress"));
        assert!(documents(window, cx, |view| view.is_connected()));
    });
    server.set(ANSWERS);
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "result-rows", "200 of about 5,000").await;
}

/// A scroll answered at once shows no progress, and leaves Run on.
#[gpui_kit::test]
async fn a_quick_scroll_shows_no_progress(cx: &mut TestAppContext) {
    let server = Server::start(5_000);
    let (window, _saved) = tab_of(cx, &server, "orders").await;
    scroll_down(cx, window);
    act(cx, window, |window, cx| {
        assert!(!shows(window, "run-progress"));
        assert!(!documents(window, cx, |view| view.is_running()));
    });
    settle(cx, window, "more documents", |window, _| {
        !label(window, "result-rows").starts_with("200 ")
    })
    .await;
}

#[gpui_kit::test]
async fn a_result_the_server_dropped_says_so_and_runs_again(cx: &mut TestAppContext) {
    let server = Server::on("getMore", Shop::new(5_000));
    let (window, _saved) = tab_of(cx, &server, "orders").await;
    server.set(FORGETS);
    scroll_down(cx, window);
    let said = label_starting(cx, window, "documents-dropped", "The server").await;
    assert!(
        said.starts_with(
            "The server dropped this result after 10 minutes without scrolling. The 200 loaded \
             documents stay here."
        ),
        "{said}"
    );
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "result-rows"), "200 documents loaded");
        assert_eq!(label(window, "status-session"), "Connected");
        assert!(documents(window, cx, |view| {
            view.problem() == Some(&Problem::Dropped)
        }));
    });
    server.set(ANSWERS);
    click(cx, window, "documents-run-again");
    label_starting(cx, window, "result-rows", "200 of about 5,000").await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "documents-dropped"))
    });
}

#[gpui_kit::test]
async fn a_dropped_connection_says_so_and_the_next_run_connects(cx: &mut TestAppContext) {
    let server = Server::on("getMore", Shop::new(5_000));
    let (window, _saved) = tab_of(cx, &server, "orders").await;
    server.set(CLOSES);
    scroll_down(cx, window);
    label_starting(cx, window, "collection-problem", "Connection lost: ").await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "200 documents loaded");
        assert_eq!(label(window, "status-session"), "Not connected");
    });
    server.set(ANSWERS);
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "result-rows", "200 of about 5,000").await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "collection-problem"));
        assert_eq!(label(window, "status-session"), "Connected");
    });
}

/// A user may read a collection and not list the indexes, or the collections, of its database.
#[gpui_kit::test]
async fn a_user_who_may_only_read_still_reads(cx: &mut TestAppContext) {
    for command in ["listIndexes", "listCollections"] {
        let server = Server::on(command, Shop::new(3));
        server.set(REFUSES);
        let (window, _saved) = tab_of(cx, &server, "orders").await;
        act(cx, window, |window, _| {
            assert_eq!(label(window, "result-rows"), "3 documents", "{command}");
            assert!(!shows(window, "collection-problem"));
            window.remove_window();
        });
        cx.run_until_parked();
    }
}

#[gpui_kit::test]
async fn a_refused_read_says_why(cx: &mut TestAppContext) {
    let server = Server::start(3);
    server.set(REFUSES);
    let (window, _saved) = tree(cx, &server).await;
    open_shop(cx, window, "orders");
    settle(cx, window, "the reason", |window, _| {
        window
            .try_find("collection-problem")
            .is_some_and(|line| line.label().unwrap_or_default().contains("not authorized"))
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "collection-load"),
            "orders is not loaded.\nLoad connects to shop-dev and reads it."
        );
        assert_eq!(label(window, "status-session"), "Connected");
    });
    server.set(ANSWERS);
    click(cx, window, "collection-load-button");
    label_starting(cx, window, "result-rows", "3 documents").await;
}

#[gpui_kit::test]
async fn a_full_tab_stops_and_says_so(cx: &mut TestAppContext) {
    let server = Server::start(200_000);
    let url = format!("{}/shop", server.fake.url());
    let saved = store(&[("shop-dev", &url)]);
    let window = open_with_memory_cap(cx, &saved, 40_000);
    open_tree(cx, window).await;
    open_shop(cx, window, "orders");
    settle(cx, window, "the documents", |window, _| {
        shows(window, "result-rows")
    })
    .await;
    for _ in 0..60 {
        scroll_down(cx, window);
        let full = cx
            .update_window(window, |_, window, _| shows(window, "collection-capped"))
            .unwrap();
        if full {
            break;
        }
        pause(cx).await;
    }
    act(cx, window, |window, _| {
        let said = label(window, "collection-capped");
        assert!(
            said.starts_with("Stopped at this tab's 256 MB memory limit, with "),
            "{said}"
        );
        let hint = " documents loaded. Add a filter to read fewer documents.";
        assert!(said.ends_with(hint), "{said}");
        assert!(label(window, "result-rows").ends_with(" documents · memory limit reached"));
    });
}

/// The documents on the screen stay until those of the next read come, which take their room too.
#[gpui_kit::test]
async fn a_full_tab_reads_again_as_far_as_before(cx: &mut TestAppContext) {
    let server = Server::start(200_000);
    let url = format!("{}/shop", server.fake.url());
    let saved = store(&[("shop-dev", &url)]);
    let window = open_with_memory_cap(cx, &saved, 40_000);
    open_tree(cx, window).await;
    open_shop(cx, window, "orders");
    settle(cx, window, "the documents", |window, _| {
        shows(window, "result-rows")
    })
    .await;
    let full = scrolled_to_the_cap(cx, window).await;
    // A read that was stopped leaves them there for the one after it.
    server.set(HANGS);
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "run-progress", "Running · ").await;
    press(cx, window, "cmd-.");
    label_starting(cx, window, "documents-cancelled", "Cancelled after ").await;
    server.set(ANSWERS);
    press(cx, window, "cmd-enter");
    label_starting(
        cx,
        window,
        "result-rows",
        "200 of about 200,000 documents loaded",
    )
    .await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "collection-capped"));
    });
    assert_eq!(scrolled_to_the_cap(cx, window).await, full);
}

/// Scrolls until the tab is full; the line under the documents then.
async fn scrolled_to_the_cap(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    for _ in 0..60 {
        scroll_down(cx, window);
        let full = cx
            .update_window(window, |_, window, _| {
                shows(window, "collection-capped").then(|| label(window, "result-rows"))
            })
            .unwrap();
        if let Some(full) = full {
            return full;
        }
        pause(cx).await;
    }
    panic!("the tab is not full");
}

fn workspace(dir: &Path) -> Workspaces {
    Workspaces::open(Some(dir.join("workspace")))
}

/// Reopened with the app, each tab waits for Load, also once the connection is open. Two
/// collections of one name say their databases.
#[gpui_kit::test]
async fn the_tabs_come_back_and_each_waits_for_load(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let dir = empty_dir();
    let url = format!("{}/shop", server.fake.url());
    let saved = store(&[("shop-dev", &url)]);
    start(cx, &saved, Some(workspace(&dir)));
    let window = open_window(cx);
    open_tree(cx, window).await;
    open_shop(cx, window, "orders");
    label_starting(cx, window, "result-rows", "3 documents").await;
    act(cx, window, |window, _| assert_eq!(tabs(window), ["orders"]));
    act(cx, window, |window, cx| {
        open_node(window, &["shop-dev", "zoo"], cx)
    });
    tree_shows(cx, window, &["shop-dev", "zoo", "orders"]).await;
    double_click(cx, window, &["shop-dev", "zoo", "orders"]);
    label_starting(cx, window, "result-rows", "3 documents").await;
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["orders · shop", "orders · zoo"]);
        assert_eq!(label(window, "cursor-position"), "zoo.orders");
    });
    let asked = server.asked().len();

    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        cx.set_global(workspace(&dir));
    });
    let window = open_window(cx);
    tree_shows(cx, window, &["shop-dev"]).await;
    let waits = "orders is not loaded.\nLoad connects to shop-dev and reads it.";
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["orders · shop", "orders · zoo"]);
        assert_eq!(active_tab(window), 1);
        assert_eq!(label(window, "collection-load"), waits);
        assert_eq!(label(window, "status-session"), "Not connected");
    });
    pause(cx).await;
    assert_eq!(server.asked().len(), asked, "nothing is read on its own");
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "result-rows", "3 documents").await;
    let asked = server.asked().len();
    act(cx, window, |window, cx| {
        show_tab(window, "orders · shop", cx)
    });
    pause(cx).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "collection-load"), waits)
    });
    assert_eq!(server.asked().len(), asked);
    click(cx, window, "collection-load-button");
    label_starting(cx, window, "result-rows", "3 documents").await;
}

#[gpui_kit::test]
async fn disconnect_closes_every_connection_and_run_asks(cx: &mut TestAppContext) {
    let server = Server::start(1_200);
    let (window, _saved) = tab_of(cx, &server, "orders").await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-disconnect", cx);
    });
    label_starting(cx, window, "status-session", "Not connected").await;
    label_starting(cx, window, "result-rows", "200 documents · closed").await;
    let asked = server.asked().len();
    press(cx, window, "cmd-enter");
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "reconnect-explanation"),
            "You disconnected from shop-dev. Run connects again, then reads the collection."
        );
    });
    assert_eq!(server.asked().len(), asked);
    click(cx, window, "reconnect");
    label_starting(cx, window, "result-rows", "200 of about 1,200").await;
}

#[gpui_kit::test]
async fn the_menu_bar_acts_on_a_tab_just_opened(cx: &mut TestAppContext) {
    let server = Server::start(1_200);
    let (window, _saved) = tree(cx, &server).await;
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &["shop-dev", "shop", "orders"]);
        let id = reveal(window, ix, cx);
        window.click(id, cx);
        keys(window, &["enter"], cx);
    });
    label_starting(cx, window, "result-rows", "200 of about 1,200").await;
    act(cx, window, |window, cx| {
        window.render_frame(cx);
        assert!(window.is_action_available(&CloseTab, cx));
        assert!(window.is_action_available(&DisconnectConnection, cx));
        window.dispatch_action(Box::new(DisconnectConnection), cx);
    });
    label_starting(cx, window, "status-session", "Not connected").await;
    label_starting(cx, window, "result-rows", "200 documents · closed").await;
}

#[gpui_kit::test]
async fn a_deleted_connection_leaves_the_documents_and_is_not_kept(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let dir = empty_dir();
    let url = format!("{}/shop", server.fake.url());
    let saved = store(&[("shop-dev", &url)]);
    start(cx, &saved, Some(workspace(&dir)));
    let window = open_window(cx);
    open_tree(cx, window).await;
    open_shop(cx, window, "orders");
    label_starting(cx, window, "result-rows", "3 documents").await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-delete", cx);
    });
    act(cx, window, |window, cx| window.click("confirm-delete", cx));
    label_starting(
        cx,
        window,
        "deleted-notice",
        "shop-dev was deleted. This tab keeps what it read",
    )
    .await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "3 documents");
        assert_eq!(window.find("run").disabled(), Some(true));
        window.remove_window();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        assert!(workspace(&dir).index.documents.is_empty());
    });
}

/// The panel does not hold the documents of a tab that closed: their memory goes back.
#[gpui_kit::test]
async fn closing_the_tab_lets_the_documents_go(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = tab_of(cx, &server, "mixed").await;
    act(cx, window, |window, cx| {
        window.click(cell(0, 1), cx);
        keys(window, &["space"], cx);
    });
    pick_row(cx, window, 0).await;
    let kept = cx
        .update_window(window, |_, window, cx| {
            documents(window, cx, |view| {
                let table = view.shown_table().unwrap();
                Arc::downgrade(&table.read(cx).delegate().buffer().unwrap())
            })
        })
        .unwrap();
    assert!(kept.upgrade().is_some());
    press(cx, window, "cmd-w");
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["Query 1"]);
        assert_eq!(label(window, "status-connection"), "No connection");
        assert!(!shows(window, "document-tree"));
    });
    settle(cx, window, "the documents to go", |_, _| {
        kept.upgrade().is_none()
    })
    .await;
}

#[gpui_kit::test]
async fn an_older_server_is_read_and_the_status_line_says_so(cx: &mut TestAppContext) {
    let mut shop = Shop::new(3);
    shop.wire = 17;
    let server = Server::of_version("6.0.28", "find", shop);
    let (window, _saved) = tab_of(cx, &server, "orders").await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "3 documents");
        assert_eq!(label(window, "status-untested"), "not in querydo's tests");
    });
}

/// A read that ends in a tab behind another says so.
#[gpui_kit::test]
async fn a_read_that_ends_out_of_view_says_so(cx: &mut TestAppContext) {
    let server = Server::start(3);
    server.set(REFUSES);
    let (window, _saved) = tree(cx, &server).await;
    open_shop(cx, window, "orders");
    open_shop(cx, window, "old");
    settle(cx, window, "both reads", |_, _| server.count("find") == 2).await;
    settle(cx, window, "the toast", |window, _| {
        window.try_find("toast").is_some_and(|toast| {
            let text = toast.label().unwrap_or_default();
            text.starts_with("orders") && text.contains("not authorized")
        })
    })
    .await;
}

fn cell_text(window: &Window, row: usize, col: usize) -> String {
    window
        .find(cell(row, col))
        .label()
        .unwrap_or_default()
        .to_owned()
}

/// Each column with what its head says under the name.
fn heads(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<(String, String)> {
    cx.update_window(window, |_, window, cx| {
        documents(window, cx, |view| {
            let table = view.shown_table().unwrap();
            let grid = table.read(cx).delegate();
            (0..grid.columns().len())
                .map(|col| (grid.columns()[col].name.clone(), grid.under_name(col)))
                .collect()
        })
    })
    .unwrap()
}

#[gpui_kit::test]
async fn the_heads_say_the_type_and_the_index(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = tab_of(cx, &server, "orders").await;
    assert_eq!(
        heads(cx, window),
        [
            ("_id".to_owned(), "long · index".to_owned()),
            ("n".to_owned(), "long · index".to_owned()),
            ("other keys".to_owned(), "object".to_owned())
        ]
    );
}
