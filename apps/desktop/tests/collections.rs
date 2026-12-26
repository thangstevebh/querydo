//! Collections of a Qdrant connection: the dialog, the tree and the tab of a collection, its
//! filter, its sort and one point, against a server that answers as Qdrant does and records what it
//! is asked. Whatever these tests do, the app sends only the eight reads the driver allows.

use std::path::Path;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

use gpui_kit::component::input::EditorState;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ElementId, Entity, Focusable as _, ScrollDelta,
    TestAppContext, Window, point, px,
};
use qd_desktop::collection_tab::CollectionView;
use qd_desktop::tree::NodeKey;
use qd_desktop::workspace::Workspaces;
use qd_store::PasswordStorage;
use serde_json::{Value as Json, json};
use tokio::runtime::Runtime;

#[allow(dead_code)]
mod common;
#[path = "collections/export.rs"]
mod export;
#[allow(dead_code)]
#[path = "../../../crates/qd-driver-qdrant/tests/common/fake.rs"]
mod fake;
#[path = "collections/history.rs"]
mod history;
#[path = "collections/properties.rs"]
mod properties;
#[path = "collections/similar.rs"]
mod similar;

use common::folders::outline;
use common::*;
use fake::{Data, Fake, Reply, Seen, assert_only_reads, ok, refused};

static SERVERS: LazyLock<Runtime> = LazyLock::new(|| Runtime::new().unwrap());

const ANSWERS: u8 = 0;
const HANGS: u8 = 1;
const GONE: u8 = 2;
const DROPS: u8 = 3;
/// Gives the points, then closes the connection, as Qdrant does after 5 s without a request.
const CLOSES: u8 = 4;

/// A filter with this key is not one Qdrant knows.
const REFUSED: &str = "musst";
/// A filter for this value matches no point.
const NOTHING: &str = "nothing";

/// A fake server whose answers to a read of points a test changes while the app runs.
#[derive(Clone)]
struct Server {
    fake: Arc<Fake>,
    points: Arc<AtomicU8>,
    count: Arc<AtomicU64>,
}

impl Server {
    fn start(count: u64) -> Self {
        Self::with(count, |_| {})
    }

    fn with(count: u64, change: impl Fn(&mut Data) + Send + Sync + 'static) -> Self {
        Self::answering(count, change, |_| None)
    }

    /// `first` answers a request before the collection does.
    fn answering(
        count: u64,
        change: impl Fn(&mut Data) + Send + Sync + 'static,
        first: impl Fn(&Seen) -> Option<Reply> + Send + Sync + 'static,
    ) -> Self {
        let points = Arc::new(AtomicU8::new(ANSWERS));
        let count = Arc::new(AtomicU64::new(count));
        let (how, how_many) = (points.clone(), count.clone());
        let fake = SERVERS.block_on(Fake::start(move |seen| {
            let mut data = Data::new(how_many.load(Ordering::SeqCst));
            change(&mut data);
            if let Some(reply) = first(seen) {
                return reply;
            }
            let of_points = seen.path.ends_with("/points/scroll");
            let filter = seen.json()["filter"].to_string();
            if of_points && filter.contains(REFUSED) {
                return refused(
                    400,
                    "Format error in JSON body: unknown field `musst`, expected one of \
                     `should`, `min_should`, `must`, `must_not` at line 1 column 52",
                );
            }
            if of_points && filter.contains(NOTHING) {
                return ok(r#"{"points":[],"next_page_offset":null}"#);
            }
            match how.load(Ordering::SeqCst) {
                HANGS if of_points => Reply::Hang,
                DROPS if of_points => Reply::Close,
                GONE if seen.path.starts_with("/collections/") => {
                    refused(404, "Not found: Collection `products` doesn't exist!")
                }
                CLOSES if of_points => match data.answer(seen) {
                    Reply::Json(status, body) => Reply::JsonThenClose(status, body),
                    other => other,
                },
                _ => data.answer(seen),
            }
        }));
        Self {
            fake: Arc::new(fake),
            points,
            count,
        }
    }

    fn set(&self, how: u8) {
        self.points.store(how, Ordering::SeqCst);
    }

    fn url(&self) -> String {
        format!("qdrant://127.0.0.1:{}", self.fake.port)
    }

    /// The paths asked for, and that each is a read.
    fn paths(&self) -> Vec<String> {
        let seen = self.fake.seen();
        assert_only_reads(&seen);
        seen.into_iter()
            .map(|Seen { method, path, .. }| format!("{method} {path}"))
            .collect()
    }

    fn reads(&self) -> usize {
        self.paths()
            .iter()
            .filter(|path| path.ends_with("/points/scroll"))
            .count()
    }
}

/// A window on one connection, `vectors`, to `server`, with its collections listed.
async fn tree(cx: &mut TestAppContext, server: &Server) -> (AnyWindowHandle, Saved) {
    let saved = store(&[("vectors", &server.url())]);
    let window = open(cx, &saved);
    list(cx, window).await;
    (window, saved)
}

async fn list(cx: &mut TestAppContext, window: AnyWindowHandle) {
    tree_shows(cx, window, &["vectors"]).await;
    act(cx, window, |window, cx| open_node(window, &["vectors"], cx));
    tree_shows(cx, window, &["vectors", "products"]).await;
}

fn double_click(cx: &mut TestAppContext, window: AnyWindowHandle, path: &[&str]) {
    act(cx, window, |window, cx| {
        let ix = place(window, cx, path);
        let id = reveal(window, ix, cx);
        window.double_click(id, cx);
    });
}

/// The tab of `products`, its first points shown.
async fn products(cx: &mut TestAppContext, server: &Server) -> (AnyWindowHandle, Saved) {
    let (window, saved) = tree(cx, server).await;
    double_click(cx, window, &["vectors", "products"]);
    settle(cx, window, "the points", |window, _| {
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

#[gpui_kit::test]
async fn the_tree_reads_each_part_when_it_opens(cx: &mut TestAppContext) {
    let server = Server::with(1200, |data| {
        data.vectors = json!({
            "text": { "size": 4, "distance": "Dot" },
            "colbert": {
                "size": 2,
                "distance": "Cosine",
                "multivector_config": { "comparator": "max_sim" }
            }
        });
    });
    let saved = store(&[("vectors", &server.url())]);
    let window = open(cx, &saved);
    tree_shows(cx, window, &["vectors"]).await;
    assert!(server.paths().is_empty(), "nothing opens by itself");

    list(cx, window).await;
    assert_eq!(
        server.paths(),
        ["GET /", "GET /collections", "GET /collections"]
    );
    act(cx, window, |window, cx| {
        assert_eq!(
            outline(window, cx),
            ["- vectors : Qdrant", "  + a b#", "  + products", "  + z"]
        );
        open_node(window, &["vectors", "products"], cx);
    });
    tree_shows(cx, window, &["vectors", "products", "Vectors"]).await;
    assert_eq!(server.paths()[3..], ["GET /collections/products"]);
    act(cx, window, |window, cx| {
        open_node(window, &["vectors", "products", "Vectors"], cx);
        open_node(window, &["vectors", "products", "Payload Indexes"], cx);
        assert_eq!(
            outline(window, cx),
            [
                "- vectors : Qdrant",
                "  + a b#",
                "  - products",
                "    - Vectors (2)",
                "      text : 4 · Dot",
                "      colbert : many × 2 · Cosine",
                "    - Payload Indexes (1)",
                "      rank : integer",
                "  + z",
            ]
        );
    });
    assert_eq!(
        server.paths().len(),
        4,
        "the parts came with the collection"
    );
}

/// It has no query tab to open, so a double click opens the tree.
#[gpui_kit::test]
async fn a_double_click_on_the_connection_opens_its_tree(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let saved = store(&[("vectors", &server.url())]);
    let window = open(cx, &saved);
    tree_shows(cx, window, &["vectors"]).await;
    double_click(cx, window, &["vectors"]);
    tree_shows(cx, window, &["vectors", "products"]).await;
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["Query 1"], "no tab opened");
    });
    server.paths();
}

/// The filter shows only what it finds, so opening a connection from it closes it.
#[gpui_kit::test]
async fn a_connection_found_by_the_filter_opens_its_tree(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let saved = store(&[("vectors", &server.url()), ("other", &server.url())]);
    for way in ["enter", "double click"] {
        let window = open(cx, &saved);
        tree_shows(cx, window, &["vectors"]).await;
        act(cx, window, |window, cx| {
            let ix = place(window, cx, &["vectors"]);
            let id = reveal(window, ix, cx);
            window.click(id, cx);
            keys(window, &["cmd-f"], cx);
            type_text(window, "vect", cx);
        });
        act(cx, window, |window, cx| {
            assert_eq!(outline(window, cx), ["+ vectors : Qdrant"], "{way}");
            let ix = place(window, cx, &["vectors"]);
            let id = reveal(window, ix, cx);
            match way {
                "enter" => {
                    window.click(id, cx);
                    keys(window, &["enter"], cx);
                }
                _ => window.double_click(id, cx),
            }
        });
        tree_shows(cx, window, &["vectors", "products"]).await;
        act(cx, window, |window, cx| {
            assert!(!shows(window, "tree-filter"), "{way}");
            assert_eq!(tabs(window), ["Query 1"], "{way}: no tab opened");
            keys(window, &["down"], cx);
        });
        server.paths();
    }
}

#[gpui_kit::test]
async fn a_server_that_refuses_the_list_says_so_and_retries(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let saved = store(&[("vectors", "qdrant://127.0.0.1:1")]);
    let window = open(cx, &saved);
    tree_shows(cx, window, &["vectors"]).await;
    act(cx, window, |window, cx| open_node(window, &["vectors"], cx));
    settle(cx, window, "the error", |window, cx| {
        outline(window, cx)
            .iter()
            .any(|line| line.contains("Could not connect: network error"))
    })
    .await;
    let mut to = saved.list()[0].clone();
    to.config.port = Some(server.fake.port);
    saved
        .store
        .update(
            "vectors",
            qd_store::Update {
                config: Some(&to.config),
                ..Default::default()
            },
            qd_store::Prompt::Never,
        )
        .unwrap();
    act(cx, window, |window, cx| {
        main_window(window, cx)
            .read(cx)
            .sidebar()
            .clone()
            .update(cx, |sidebar, cx| sidebar.reload(None, cx));
    });
    settle(cx, window, "the new port", |window, cx| {
        let sidebar = main_window(window, cx).read(cx).sidebar().clone();
        let id = saved.list()[0].id;
        sidebar.read(cx).connection(id).unwrap().config.port == Some(server.fake.port)
    })
    .await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.click("menu-refresh", cx);
    });
    tree_shows(cx, window, &["vectors", "products"]).await;
}

/// Refresh of the menu bar and its key read the collection picked, or a part of it, again.
#[gpui_kit::test]
async fn the_refresh_key_reads_the_collection_picked(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = tree(cx, &server).await;
    let part = ["vectors", "products", "Vectors"];
    act(cx, window, |window, cx| open_node(window, &part[..2], cx));
    tree_shows(cx, window, &part).await;
    for path in [&part[..2], &part[..]] {
        let before = server.paths().len();
        act(cx, window, |window, cx| {
            let ix = place(window, cx, path);
            let id = reveal(window, ix, cx);
            window.click(id, cx);
            window.press(&common::key("cmd-r"), cx);
        });
        settle(cx, window, "the read", |_, _| server.paths().len() > before).await;
        tree_shows(cx, window, &part).await;
        assert_eq!(server.paths()[before..], ["GET /collections/products"]);
    }
}

#[gpui_kit::test]
async fn a_collection_opens_its_first_points_and_scrolls_for_more(cx: &mut TestAppContext) {
    let server = Server::start(1200);
    let (window, _saved) = products(cx, &server).await;
    label_starting(
        cx,
        window,
        "result-rows",
        "200 points loaded · scroll for more",
    )
    .await;
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["products"]);
        assert_eq!(open_group(window), "vectors");
        assert_eq!(label(window, "page-data"), "Data");
        assert_eq!(label(window, "page-properties"), "Properties");
        assert!(!shows(window, "editor-area"));
        assert_eq!(label(window, "footer-export"), "Export…");
        assert_eq!(
            label(window, "status-connection"),
            format!("vectors Qdrant 1.20.4 · 127.0.0.1:{}", server.fake.port)
        );
        assert_eq!(label(window, "status-session"), "Connected");
        assert_eq!(label(window, "cursor-position"), "Read only · products");
        assert!(!shows(window, "status-mode"));
        assert!(!shows(window, "status-read-only"));
        assert_ne!(window.find("run").disabled(), Some(true));
        assert_eq!(window.find("run-script").disabled(), Some(true));
        assert_eq!(window.find("cancel").disabled(), Some(true));
        assert_eq!(window.find("connection").disabled(), Some(true));
    });
    let seen = server.fake.seen();
    let of_tab: Vec<_> = seen
        .iter()
        .filter(|seen| seen.connection != 0)
        .map(|seen| seen.path.as_str())
        .collect();
    assert_eq!(
        of_tab,
        [
            "/",
            "/collections",
            "/collections/products",
            "/collections/products/points/scroll"
        ],
        "the tab reads over a connection of its own"
    );
    assert_eq!(seen.last().unwrap().json()["limit"], json!(200));

    for _ in 0..40 {
        act(cx, window, |window, cx| {
            window.scroll(
                "result-grid",
                ScrollDelta::Pixels(point(px(0.), px(-4000.))),
                cx,
            );
            window.render_frame(cx);
        });
        let all = cx
            .update_window(window, |_, window, _| {
                label(window, "result-rows") == "1,200 points"
            })
            .unwrap();
        if all {
            break;
        }
        pause(cx).await;
    }
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "1,200 points")
    });
    assert!(server.reads() > 1);

    // Opened again from the tree, the tab comes back as it is, without a read.
    let reads = server.reads();
    double_click(cx, window, &["vectors", "products"]);
    double_click(cx, window, &["vectors", "z"]);
    settle(cx, window, "the second tab", |window, _| {
        tabs(window) == ["products", "z"]
    })
    .await;
    label_starting(cx, window, "result-rows", "200 points loaded").await;
    double_click(cx, window, &["vectors", "products"]);
    act(cx, window, |window, _| {
        assert_eq!(active_tab(window), 0);
        assert_eq!(label(window, "result-rows"), "1,200 points");
    });
    assert_eq!(server.reads(), reads + 1);
}

/// Cells, copies and the value panel work; nothing edits. Points do not sort by their id, so its
/// head does not sort, and its menu says why.
#[gpui_kit::test]
async fn cells_copy_and_the_id_head_does_not_sort(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "result-rows"), "3 points");
        window.click(cell(1, 1), cx);
        window.render_frame(cx);
        assert_eq!(label(window, "selected-cell"), "Row 2 · id");
        keys(window, &["cmd-c"], cx);
    });
    assert_eq!(clipboard(cx), "2");

    act(cx, window, |window, cx| {
        window.right_click(cell(1, 1), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "menu-copy"));
        assert!(!shows(window, "menu-edit-cell"));
        assert!(shows(window, "menu-export"));
        window.click("menu-copy-headers", cx);
    });
    assert_eq!(clipboard(cx), "id\n2");

    act(cx, window, |window, cx| {
        window.click(("column-head", 0usize), cx);
        window.render_frame(cx);
        assert_eq!(window.find(("column-head", 0usize)).description(), None);
        window.right_click(("column-head", 0usize), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, cx| {
        let off = "Without a sort, points come in id order.";
        for id in ["menu-sort-ascending", "menu-sort-descending"] {
            assert_eq!(window.find(id).disabled(), Some(true), "{id}");
            assert_eq!(window.find(id).description(), Some(off), "{id}");
        }
        assert_eq!(window.find("menu-clear-sort").disabled(), Some(true));
        assert!(shows(window, "menu-filter"));
        assert!(!shows(window, "menu-clear-filter"));
        assert!(shows(window, "menu-pin-column"));
        // The last row is Copy Name.
        keys(window, &["end", "enter"], cx);
    });
    assert_eq!(clipboard(cx), "id");

    act(cx, window, |window, cx| {
        window.click(cell(0, 1), cx);
        keys(window, &["space"], cx);
        window.render_frame(cx);
        assert!(shows(window, "value-panel-area"));
        keys(window, &["enter"], cx);
        keys(window, &["cmd-a"], cx);
        window.render_frame(cx);
        assert_eq!(label(window, "selection-rows"), "3 rows selected");
        assert!(shows(window, "selection-export"));
        assert!(!shows(window, "selection-delete"));
    });
    press(cx, window, "escape");
    press(cx, window, "cmd-f");
    act(cx, window, |window, _| {
        assert!(shows(window, "result-find-bar"), "Find finds in the points")
    });
    assert_eq!(server.reads(), 1);
}

#[gpui_kit::test]
async fn cancel_stops_the_first_read_and_run_reads_again(cx: &mut TestAppContext) {
    let server = Server::start(3);
    server.set(HANGS);
    let (window, _saved) = tree(cx, &server).await;
    double_click(cx, window, &["vectors", "products"]);
    let waiting = label_starting(cx, window, "collection-waiting", "Running · ").await;
    assert!(
        waiting.ends_with(" s\nWaiting for the first points.")
            || waiting.ends_with(" ms\nWaiting for the first points."),
        "{waiting}"
    );
    settle(cx, window, "the read", |_, _| server.reads() == 1).await;
    act(cx, window, |window, _| {
        assert_eq!(window.find("run").disabled(), Some(true));
        assert_ne!(window.find("cancel").disabled(), Some(true));
    });
    click(cx, window, "collection-cancel");
    let said = label_starting(cx, window, "collection-cancelled", "Cancelled after ").await;
    assert!(
        said.ends_with(".\nquerydo stopped waiting. The server may still finish this request."),
        "{said}"
    );

    server.set(ANSWERS);
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "result-rows", "3 points").await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "collection-problem"))
    });
}

#[gpui_kit::test]
async fn the_points_stay_while_a_run_again_waits_or_stops(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    server.set(HANGS);
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "run-progress", "Running · ").await;
    settle(cx, window, "the read", |_, _| server.reads() == 2).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "3 points");
        assert!(!shows(window, "collection-waiting"));
    });
    press(cx, window, "cmd-.");
    let said = label_starting(cx, window, "collection-problem", "Cancelled after ").await;
    assert!(
        said.ends_with(". The grid shows the points read before."),
        "{said}"
    );
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "3 points")
    });

    // More points than before, in their place, and the line goes.
    server.set(ANSWERS);
    server.count.store(4, Ordering::SeqCst);
    click(cx, window, "run");
    label_starting(cx, window, "result-rows", "4 points").await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "collection-problem"))
    });
}

/// The points on the screen stay until those of the next read come, which take their room too.
#[gpui_kit::test]
async fn a_full_tab_reads_again_as_far_as_before(cx: &mut TestAppContext) {
    let server = Server::start(200_000);
    let saved = store(&[("vectors", &server.url())]);
    let window = open_with_memory_cap(cx, &saved, 200_000);
    list(cx, window).await;
    double_click(cx, window, &["vectors", "products"]);
    label_starting(cx, window, "result-rows", "200 points loaded").await;
    let full = scrolled_to_the_cap(cx, window).await;
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "result-rows", "200 points loaded").await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "collection-capped"));
    });
    assert_eq!(scrolled_to_the_cap(cx, window).await, full);
}

/// Scrolls until the tab is full; the line under the points then.
async fn scrolled_to_the_cap(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    for _ in 0..60 {
        act(cx, window, |window, cx| {
            let down = ScrollDelta::Pixels(point(px(0.), px(-4000.)));
            window.scroll("result-grid", down, cx);
            window.render_frame(cx);
        });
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

#[gpui_kit::test]
async fn an_empty_collection_says_so(cx: &mut TestAppContext) {
    let server = Server::start(0);
    let (window, _saved) = products(cx, &server).await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "data-empty"),
            "This collection has no points."
        );
        assert_eq!(label(window, "result-rows"), "0 points");
    });
}

#[gpui_kit::test]
async fn a_deleted_collection_says_so_in_its_tab_and_the_tree(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    server.set(GONE);
    press(cx, window, "cmd-enter");
    let gone = "products no longer exists on vectors.";
    let note = "Refresh the connection to read the list again.";
    let said = label_starting(cx, window, "collection-problem", "products").await;
    assert_eq!(said, format!("{gone} {note}"));
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "result-rows"), "3 points");
        open_node(window, &["vectors", "products"], cx);
    });
    settle(cx, window, "the tree's line", |window, cx| {
        outline(window, cx)
            .iter()
            .any(|line| line.contains("products no longer exists"))
    })
    .await;
    double_click(cx, window, &["vectors", "z"]);
    let said = label_starting(cx, window, "collection-gone", "z").await;
    assert_eq!(said, format!("z no longer exists on vectors.\n{note}"));
}

/// The server closed the connection between two reads, or under one.
#[gpui_kit::test]
async fn a_dropped_connection_says_so_and_the_next_run_connects(cx: &mut TestAppContext) {
    let server = Server::start(3);
    server.set(DROPS);
    let (window, _saved) = tree(cx, &server).await;
    double_click(cx, window, &["vectors", "products"]);
    label_starting(cx, window, "collection-problem", "Connection lost: ").await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "collection-load"),
            "products is not loaded.\nLoad connects to vectors and reads it."
        );
        assert_eq!(label(window, "status-session"), "Not connected");
    });
    server.set(ANSWERS);
    click(cx, window, "collection-load-button");
    label_starting(cx, window, "result-rows", "3 points").await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "collection-problem"));
        assert_eq!(label(window, "status-session"), "Connected");
    });
}

/// The user never sees that Qdrant closes a connection left alone for 5 s.
#[gpui_kit::test]
async fn a_connection_closed_while_idle_opens_again_by_itself(cx: &mut TestAppContext) {
    let server = Server::start(1200);
    server.set(CLOSES);
    let (window, _saved) = products(cx, &server).await;
    for count in [3, 4] {
        // The connection's end reaches the app before the next request goes out.
        pause(cx).await;
        server.count.store(count, Ordering::SeqCst);
        press(cx, window, "cmd-enter");
        label_starting(cx, window, "result-rows", &format!("{count} points")).await;
        act(cx, window, |window, _| {
            assert!(!shows(window, "collection-problem"));
            assert_eq!(label(window, "status-session"), "Connected");
        });
    }
    let seen = server.fake.seen();
    let connections: std::collections::BTreeSet<_> =
        seen.iter().map(|seen| seen.connection).collect();
    assert_eq!(connections.len(), 4, "the tree's, then one a read");
    assert_only_reads(&seen);
}

fn workspace(dir: &Path) -> Workspaces {
    Workspaces::open(Some(dir.join("workspace")))
}

async fn again(cx: &mut TestAppContext, window: AnyWindowHandle, dir: &Path) -> AnyWindowHandle {
    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        cx.set_global(workspace(dir));
    });
    let window = open_window(cx);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    window
}

/// Reopened with the app, the tab waits for Load, among the tabs where it was.
#[gpui_kit::test]
async fn the_tabs_come_back_in_place_and_wait_for_load(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let dir = empty_dir();
    let lite = sqlite_file("collections-lite.sqlite");
    let saved = store(&[
        ("lite", &format!("sqlite://{}", lite.display())),
        ("vectors", &server.url()),
    ]);
    start(cx, &saved, Some(workspace(&dir)));
    let window = open_window(cx);
    list(cx, window).await;
    double_click(cx, window, &["vectors", "products"]);
    label_starting(cx, window, "result-rows", "3 points").await;
    double_click(cx, window, &["vectors", "z"]);
    label_starting(cx, window, "result-rows", "3 points").await;
    double_click(cx, window, &["lite"]);
    settle(cx, window, "the query", |window, _| {
        tabs(window).iter().any(|tab| tab.starts_with("Query"))
    })
    .await;
    act(cx, window, |window, cx| show_tab(window, "z", cx));
    let kept = cx
        .update_window(window, |_, window, _| {
            (groups(window), tabs(window), open_group(window))
        })
        .unwrap();
    let asked = server.paths().len();

    let window = again(cx, window, &dir).await;
    act(cx, window, |window, _| {
        assert_eq!(
            (groups(window), tabs(window), open_group(window)),
            kept,
            "the same groups, tabs and tab in front"
        );
        assert_eq!(tabs(window)[active_tab(window)], "z");
        assert_eq!(
            label(window, "collection-load"),
            "z is not loaded.\nLoad connects to vectors and reads it."
        );
        assert_eq!(label(window, "status-session"), "Not connected");
    });
    assert_eq!(server.paths().len(), asked, "nothing is read on its own");
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "result-rows", "3 points").await;

    // Its connection is open now: the other tab reads as it comes to the front.
    act(cx, window, |window, cx| show_tab(window, "products", cx));
    label_starting(cx, window, "result-rows", "3 points").await;
}

#[gpui_kit::test]
async fn disconnect_closes_every_connection_and_run_asks(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-disconnect", cx);
    });
    settle(cx, window, "both connections closed", |_, _| {
        server.fake.closed_by_client() == 2
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "3 points");
        assert_eq!(label(window, "status-session"), "Not connected");
    });
    let asked = server.paths().len();
    press(cx, window, "cmd-enter");
    act(cx, window, |window, _| {
        assert_eq!(label(window, "reconnect-title"), "Connect to vectors?");
        assert_eq!(
            label(window, "reconnect-explanation"),
            "You disconnected from vectors. Run connects again, then reads the collection."
        );
    });
    assert_eq!(server.paths().len(), asked);
    click(cx, window, "reconnect");
    settle(cx, window, "the read", |_, _| server.reads() == 2).await;
    label_starting(cx, window, "status-session", "Connected").await;
}

#[gpui_kit::test]
async fn closing_the_tab_closes_its_connection(cx: &mut TestAppContext) {
    let server = Server::start(1200);
    let (window, _saved) = products(cx, &server).await;
    press(cx, window, "cmd-w");
    settle(cx, window, "the tab's connection closed", |_, _| {
        server.fake.closed_by_client() == 1
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["Query 1"]);
        assert_eq!(label(window, "status-connection"), "No connection");
        // The tree keeps its own.
        assert!(find(window, cx, &["vectors", "products"]).is_some());
    });
}

/// A query never goes to a connection that takes no SQL.
#[gpui_kit::test]
async fn a_new_query_has_no_connection_that_takes_no_sql(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    press(cx, window, "cmd-t");
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["Query 1", "Query 2"]);
        assert_eq!(label(window, "status-connection"), "No connection");
    });
    click(cx, window, "connection");
    act(cx, window, |window, cx| {
        let pick = window.find(("pick", 0usize));
        assert_eq!(pick.label(), Some("vectors"));
        assert_eq!(pick.disabled(), Some(true));
        assert_eq!(
            pick.description(),
            Some("Qdrant has no SQL. Open a collection to read it.")
        );
        window.click(("pick", 0usize), cx);
        window.render_frame(cx);
        assert_eq!(label(window, "status-connection"), "No connection");
        window.press("escape", cx);
        window.render_frame(cx);
        window.right_click(row(0), cx);
        window.render_frame(cx);
        assert_eq!(window.find("menu-new-tab").disabled(), Some(true));
    });
}

#[gpui_kit::test]
async fn a_deleted_connection_leaves_the_points_and_is_not_kept(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let dir = empty_dir();
    let saved = store(&[("vectors", &server.url())]);
    start(cx, &saved, Some(workspace(&dir)));
    let window = open_window(cx);
    list(cx, window).await;
    double_click(cx, window, &["vectors", "products"]);
    label_starting(cx, window, "result-rows", "3 points").await;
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
        "vectors was deleted. This tab keeps what it read",
    )
    .await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "3 points");
        assert_eq!(window.find("run").disabled(), Some(true));
    });
    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        let kept = workspace(&dir);
        assert!(kept.index.collections.is_empty());
    });
}

fn new_connection(cx: &mut TestAppContext, window: AnyWindowHandle, port: u16) {
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        window.render_frame(cx);
        pick_type(window, "type-qdrant", cx);
        fill(window, "field-name", "vectors", cx);
        fill(window, "field-host", "127.0.0.1", cx);
        fill(window, "field-port", &port.to_string(), cx);
        fill(window, "field-password", "k3y", cx);
        assert!(!shows(window, "field-user"));
        assert!(!shows(window, "field-database"));
        window.click("test-connection", cx);
    });
}

/// The key goes to the server and the keychain, never to the file.
#[gpui_kit::test]
async fn a_new_connection_keeps_its_api_key_in_the_keychain(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let saved = store(&[]);
    let window = open(cx, &saved);
    settle(cx, window, "the first-run button", |window, _| {
        shows(window, "new-connection")
    })
    .await;
    new_connection(cx, window, server.fake.port);
    let text = message_starting(cx, window, "Connected to Qdrant 1.20.4 in ").await;
    assert!(text.ends_with(" ms."), "{text}");
    assert!(saved.list().is_empty(), "Test Connection saves nothing");
    let seen = server.fake.seen();
    assert_eq!(seen[1].headers["api-key"], "k3y");
    click(cx, window, "save");
    dialog_closed(cx, window).await;
    let list = saved.list();
    assert_eq!(list[0].config.kind, qd_core::Database::Qdrant);
    assert_eq!(list[0].config.user, None);
    assert_eq!(list[0].config.database, None);
    assert_eq!(list[0].password, PasswordStorage::Keychain);
    let file = std::fs::read_to_string(saved.store.path()).unwrap();
    assert!(!file.contains("k3y"), "{file}");

    // The saved key opens the tree, without asking.
    tree_shows(cx, window, &["vectors"]).await;
    act(cx, window, |window, cx| open_node(window, &["vectors"], cx));
    tree_shows(cx, window, &["vectors", "products"]).await;
    let seen = server.fake.seen();
    assert_eq!(seen.last().unwrap().headers["api-key"], "k3y");
    server.paths();
}

/// What a server that is too old, or is something else, gets for an answer.
#[gpui_kit::test]
async fn the_dialog_says_why_a_server_does_not_fit(cx: &mut TestAppContext) {
    for (version, said) in [
        (
            r#"{"title":"qdrant - vector search engine","version":"1.9.7"}"#,
            "Could not connect: this server runs Qdrant 1.9.7. querydo needs 1.10 or newer.",
        ),
        (
            r#"{"hello":"world"}"#,
            "Could not connect: the server at port PORT answers HTTP but is not Qdrant.",
        ),
    ] {
        let old = SERVERS.block_on(Fake::start(move |seen| match seen.path.as_str() {
            "/" => Reply::Json(200, version.into()),
            _ => refused(404, "no such path"),
        }));
        let saved = store(&[]);
        let window = open(cx, &saved);
        settle(cx, window, "the first-run button", |window, _| {
            shows(window, "new-connection")
        })
        .await;
        new_connection(cx, window, old.port);
        let text = message_starting(cx, window, "Could not connect: ").await;
        assert_eq!(text, said.replace("PORT", &old.port.to_string()));
        assert_only_reads(&old.seen());
        act(cx, window, |window, _| window.remove_window());
        cx.run_until_parked();
    }
}

/// The menus of a collection: it opens, its name copies, and nothing of SQL is offered.
#[gpui_kit::test]
async fn the_menus_of_the_tree_offer_what_a_collection_has(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = tree(cx, &server).await;
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &["vectors", "products"]);
        assert!(matches!(
            tree_rows(window, cx)[ix].key,
            NodeKey::Collection(..)
        ));
        let id = reveal(window, ix, cx);
        window.right_click(id, cx);
        window.render_frame(cx);
        for id in [
            "menu-open-table",
            "menu-select-rows",
            "menu-export-table",
            "menu-import-csv",
            "menu-view-ddl",
        ] {
            assert!(!shows(window, id), "{id}");
        }
        assert!(shows(window, "menu-open-properties"));
        window.click("menu-open-collection", cx);
    });
    label_starting(cx, window, "result-rows", "3 points").await;
}

/// The tab of the collection in front.
fn view(window: &Window, cx: &App) -> Entity<CollectionView> {
    main_window(window, cx)
        .read(cx)
        .active_collection()
        .expect("a collection in front")
        .clone()
}

/// The head of the column `name` of the points shown.
fn head(window: &Window, cx: &App, name: &str) -> ElementId {
    let table = view(window, cx).read(cx).shown_table().expect("points");
    let col = table
        .read(cx)
        .delegate()
        .columns()
        .iter()
        .position(|column| column.name == name)
        .unwrap_or_else(|| panic!("no column {name}"));
    ("column-head", col).into()
}

/// Copy of the value panel, with the toast of the copy before gone: it covers the button.
fn copied(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    toast_gone(cx);
    click_on(cx, window, "value-copy");
    let text = clipboard(cx);
    toast_gone(cx);
    text
}

fn toast_gone(cx: &mut TestAppContext) {
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    cx.run_until_parked();
}

fn panel_text(window: &Window, cx: &App) -> String {
    main_window(window, cx)
        .read(cx)
        .value_panel()
        .read(cx)
        .text(cx)
}

fn check<T>(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    f: impl FnOnce(&mut Window, &mut App) -> T,
) -> T {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        f(window, cx)
    })
    .unwrap()
}

fn click_on(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, move |window, cx| {
        window.click(id, cx);
        window.render_frame(cx);
    });
}

fn typed(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    act(cx, window, |window, cx| type_text(window, text, cx));
}

/// A read of one point: its payload, or its vectors.
fn of_one_point(seen: &Seen) -> bool {
    let body = seen.json();
    (seen.path.ends_with("/points/scroll") && body["filter"]["must"][0]["has_id"].is_array())
        || (seen.method == "GET" && seen.path.contains("/points/"))
}

/// The bodies of the reads of points, in the order they came, without those of one point.
fn point_reads(server: &Server) -> Vec<Json> {
    server
        .fake
        .seen()
        .iter()
        .filter(|seen| seen.path.ends_with("/points/scroll") && !of_one_point(seen))
        .map(Seen::json)
        .collect()
}

fn last_read(server: &Server) -> Json {
    point_reads(server).pop().expect("a read of points")
}

/// Waits for a read of points after the first `reads`, and for it to show.
async fn read_after(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    server: &Server,
    reads: usize,
) {
    settle(cx, window, "a read again", |window, _| {
        point_reads(server).len() > reads && !shows(window, "run-progress")
    })
    .await;
}

/// The connection the tab reads its points over.
fn tab_connection(server: &Server) -> usize {
    server
        .fake
        .seen()
        .iter()
        .find(|seen| seen.path.ends_with("/points/scroll"))
        .expect("a read")
        .connection
}

/// Add Condition, `key` chosen from the list, then `value` and `↵`.
async fn add_condition(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str, value: &str) {
    click_on(cx, window, "points-add-condition");
    settle(cx, window, "the box", |window, _| {
        shows(window, "point-filter-box")
    })
    .await;
    typed(cx, window, key);
    settle(cx, window, "the keys", |window, _| {
        shows(window, "point-filter-keys")
    })
    .await;
    press(cx, window, "enter");
    settle(cx, window, "the value", |window, _| {
        shows(window, "point-filter-value-0")
    })
    .await;
    typed(cx, window, value);
    press(cx, window, "enter");
}

/// A click on the head of a number key with an index sorts on the server, then the other way, then
/// not; the points without a number are counted beside the read, on a connection of their own, and
/// said. A key without an index does not sort, and its menu says why.
#[gpui_kit::test]
async fn a_head_sorts_by_a_key_with_an_index_and_says_what_it_leaves_out(cx: &mut TestAppContext) {
    let server = Server::start(300);
    let (window, _saved) = products(cx, &server).await;
    let rank = check(cx, window, |window, cx| head(window, cx, "rank"));
    let reads = point_reads(&server).len();
    click_on(cx, window, rank.clone());
    read_after(cx, window, &server, reads).await;
    let left_out = "150 points have no number in rank. Sorted by it, they are not in the list.";
    label_starting(cx, window, "points-left-out", left_out).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "150 points");
        assert_eq!(label(window, "point-sort"), "rank ascending");
    });
    assert_eq!(
        last_read(&server)["order_by"],
        json!({ "key": "rank", "direction": "asc" })
    );
    let tab = tab_connection(&server);
    let counts: Vec<Seen> = server
        .fake
        .seen()
        .into_iter()
        .filter(|seen| seen.path.ends_with("/points/count"))
        .collect();
    assert!(!counts.is_empty());
    assert!(
        counts.iter().all(|seen| seen.connection != tab),
        "the count does not close the read"
    );

    let reads = point_reads(&server).len();
    click_on(cx, window, rank.clone());
    read_after(cx, window, &server, reads).await;
    label_starting(cx, window, "point-sort", "rank descending").await;
    assert_eq!(last_read(&server)["order_by"]["direction"], "desc");

    let reads = point_reads(&server).len();
    click_on(cx, window, rank.clone());
    read_after(cx, window, &server, reads).await;
    label_starting(cx, window, "result-rows", "200 points loaded").await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "point-sort"));
        assert!(!shows(window, "points-left-out"));
    });
    assert_eq!(last_read(&server).get("order_by"), None);

    // Sort Descending of the menu, then Clear Sort of the line.
    act(cx, window, |window, cx| {
        window.right_click(rank.clone(), cx);
        window.render_frame(cx);
    });
    let reads = point_reads(&server).len();
    click_on(cx, window, "menu-sort-descending");
    read_after(cx, window, &server, reads).await;
    label_starting(cx, window, "points-left-out", left_out).await;
    let reads = point_reads(&server).len();
    click_on(cx, window, "points-clear-sort");
    read_after(cx, window, &server, reads).await;
    label_starting(cx, window, "result-rows", "200 points loaded").await;
    assert_eq!(last_read(&server).get("order_by"), None);

    // A key without an index.
    let name = check(cx, window, |window, cx| head(window, cx, "name"));
    let reads = point_reads(&server).len();
    click_on(cx, window, name.clone());
    pause(cx).await;
    assert_eq!(point_reads(&server).len(), reads, "nothing is read");
    act(cx, window, |window, cx| {
        window.right_click(name, cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, _| {
        let off = "Qdrant sorts only by a number or date key that has an index. name has no index.";
        assert_eq!(window.find("menu-sort-ascending").disabled(), Some(true));
        assert_eq!(window.find("menu-sort-ascending").description(), Some(off));
        assert_eq!(window.find("menu-sort-descending").description(), Some(off));
    });
    assert_only_reads(&server.fake.seen());
}

/// Add Condition finds the key among the columns, and Apply reads again with the filter in the
/// server's words. Its chip opens it; × takes it away. With two, All of becomes Any of; Clear All
/// takes the conditions and the sort.
#[gpui_kit::test]
async fn conditions_read_again_and_their_chips_edit_them(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    act(cx, window, |window, _| {
        assert!(shows(window, "points-add-condition"));
        assert!(!shows(window, "points-clear-all"));
        assert!(!shows(window, "points-any"));
        assert_eq!(label(window, "points-form"), "Form");
    });
    let reads = point_reads(&server).len();
    add_condition(cx, window, "ran", "0").await;
    read_after(cx, window, &server, reads).await;
    label_starting(cx, window, ("point-chip", 0usize), "rank = 0").await;
    assert_eq!(
        last_read(&server)["filter"],
        json!({ "must": [{ "key": "rank", "match": { "value": 0 } }] })
    );
    act(cx, window, |window, _| {
        assert!(!shows(window, "point-filter-box"));
        assert!(shows(window, "points-clear-all"));
        assert!(!shows(window, "points-any"), "one condition has no All of");
    });

    // The chip opens its condition; another value takes its place.
    click_on(cx, window, ("point-chip", 0usize));
    settle(cx, window, "the chip's box", |window, _| {
        shows(window, "point-filter-box")
    })
    .await;
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, "2", cx);
    });
    let reads = point_reads(&server).len();
    press(cx, window, "enter");
    read_after(cx, window, &server, reads).await;
    label_starting(cx, window, ("point-chip", 0usize), "rank = 2").await;
    act(cx, window, |window, _| {
        assert!(window.try_find(("point-chip", 1usize)).is_none())
    });

    // A value of the wrong kind is said, and nothing is sent.
    let reads = point_reads(&server).len();
    click_on(cx, window, "points-add-condition");
    typed(cx, window, "n");
    settle(cx, window, "the keys", |window, _| {
        shows(window, "point-filter-keys")
    })
    .await;
    press(cx, window, "enter");
    typed(cx, window, "5OO");
    press(cx, window, "enter");
    label_starting(cx, window, "point-filter-problem", "Not a whole number.").await;
    assert_eq!(point_reads(&server).len(), reads);
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, "1", cx);
    });
    press(cx, window, "enter");
    read_after(cx, window, &server, reads).await;
    label_starting(cx, window, "points-any", "All of").await;

    let reads = point_reads(&server).len();
    click_on(cx, window, "points-any");
    click_on(cx, window, "points-any-of");
    read_after(cx, window, &server, reads).await;
    label_starting(cx, window, "points-any", "Any of").await;
    assert_eq!(
        last_read(&server)["filter"],
        json!({ "should": [
            { "key": "rank", "match": { "value": 2 } },
            { "key": "n", "match": { "value": 1 } }
        ] })
    );

    let reads = point_reads(&server).len();
    click_on(cx, window, ("point-chip-remove", 0usize));
    read_after(cx, window, &server, reads).await;
    label_starting(cx, window, ("point-chip", 0usize), "n = 1").await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "points-any"))
    });

    let reads = point_reads(&server).len();
    click_on(cx, window, "points-clear-all");
    read_after(cx, window, &server, reads).await;
    label_starting(cx, window, "result-rows", "3 points").await;
    act(cx, window, |window, _| {
        assert!(window.try_find(("point-chip", 0usize)).is_none());
        assert!(!shows(window, "points-clear-all"));
    });
    assert_eq!(last_read(&server).get("filter"), None);
    assert_only_reads(&server.fake.seen());
}

/// A range typed as JSON with an end left out is not widened by a box that is only opened and
/// applied.
#[gpui_kit::test]
async fn a_chips_range_keeps_the_end_it_leaves_out(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    click_on(cx, window, "points-json");
    let field = check(cx, window, |window, cx| {
        view(window, cx).read(cx).json_field().clone()
    });
    write_at(
        cx,
        window,
        &field,
        r#"{"must":[{"key":"rank","range":{"gt":0,"lt":2}}]}|"#,
    );
    click_on(cx, window, "points-form");
    label_starting(cx, window, ("point-chip", 0usize), "rank > 0 and < 2").await;
    let open = async |cx: &mut TestAppContext| {
        click_on(cx, window, ("point-chip", 0usize));
        settle(cx, window, "the chip's box", |window, _| {
            shows(window, "point-filter-box")
        })
        .await;
    };
    let range = || last_read(&server)["filter"]["must"][0]["range"].clone();
    let note =
        |cx: &mut TestAppContext| check(cx, window, |window, _| label(window, "point-filter-note"));

    open(cx).await;
    assert_eq!(note(cx), "The first and the second value are not included.");
    let reads = point_reads(&server).len();
    click_on(cx, window, "point-filter-apply");
    read_after(cx, window, &server, reads).await;
    assert_eq!(range(), json!({ "gt": 0, "lt": 2 }));
    label_starting(cx, window, ("point-chip", 0usize), "rank > 0 and < 2").await;

    // Chosen again, it is the one of the menu.
    open(cx).await;
    click_on(cx, window, "point-filter-op");
    act(cx, window, |window, cx| {
        let row = |ix: usize| ElementId::from(("point-filter-op-item", ix));
        let mut items = (0usize..).map_while(|ix| window.try_find(row(ix)));
        let between = items.position(|item| item.label() == Some("is between"));
        window.click(row(between.expect("is between")), cx);
        window.render_frame(cx);
    });
    assert_eq!(note(cx), "Both ends included.");
    let reads = point_reads(&server).len();
    click_on(cx, window, "point-filter-apply");
    read_after(cx, window, &server, reads).await;
    assert_eq!(range(), json!({ "gte": 0, "lte": 2 }));
}

/// Filter… of a head opens a box under it with the key chosen.
#[gpui_kit::test]
async fn filter_of_a_head_opens_the_box_of_its_key(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    let name = check(cx, window, |window, cx| head(window, cx, "name"));
    act(cx, window, |window, cx| {
        window.right_click(name, cx);
        window.render_frame(cx);
    });
    click_on(cx, window, "menu-filter");
    settle(cx, window, "the box", |window, _| {
        shows(window, "point-filter-box")
    })
    .await;
    typed(cx, window, "p2");
    let reads = point_reads(&server).len();
    press(cx, window, "enter");
    read_after(cx, window, &server, reads).await;
    label_starting(cx, window, ("point-chip", 0usize), "name = 'p2'").await;
    assert_eq!(
        last_read(&server)["filter"],
        json!({ "must": [{ "key": "name", "match": { "value": "p2" } }] })
    );
}

/// The column of a payload key named `id` is `payload.id`, beside the point ids; its filter and its
/// sort go to the server by the key's own name, and mark that column.
#[gpui_kit::test]
async fn a_key_named_id_filters_and_sorts_by_its_own_name(cx: &mut TestAppContext) {
    let server = Server::with(3, |data| {
        data.more = json!({ "id": 7 });
        data.indexes = json!({ "id": { "data_type": "integer", "points": 3 } });
    });
    let (window, _saved) = products(cx, &server).await;
    let column = check(cx, window, |window, cx| head(window, cx, "payload.id"));
    let reads = point_reads(&server).len();
    act(cx, window, |window, cx| {
        let ElementId::NamedInteger(_, col) = &column else {
            panic!("{column:?}")
        };
        let col = *col as usize;
        view(window, cx).update(cx, |view, cx| view.open_filter(col, window, cx));
        window.render_frame(cx);
    });
    settle(cx, window, "the box", |window, _| {
        shows(window, "point-filter-value-0")
    })
    .await;
    typed(cx, window, "7");
    press(cx, window, "enter");
    read_after(cx, window, &server, reads).await;
    assert_eq!(
        last_read(&server)["filter"],
        json!({ "must": [{ "key": "id", "match": { "value": 7 } }] })
    );
    check(cx, window, |window, cx| {
        assert_eq!(label(window, ("point-chip", 0usize)), "payload.id = 7");
        let marked = |name: &str, window: &mut Window| {
            let head = head(window, cx, name);
            window.find(head).description().map(str::to_owned)
        };
        assert_eq!(marked("payload.id", window).as_deref(), Some("filtered"));
        assert_eq!(marked("id", window), None, "the point ids are not filtered");
    });

    click_on(cx, window, ("point-chip", 0usize));
    act(cx, window, |window, _| {
        assert!(
            shows(window, "point-filter-value-0"),
            "its chip opens its box"
        )
    });
    press(cx, window, "escape");

    let reads = point_reads(&server).len();
    click_on(cx, window, column.clone());
    read_after(cx, window, &server, reads).await;
    assert_eq!(
        last_read(&server)["order_by"],
        json!({ "key": "id", "direction": "asc" })
    );
    label_starting(cx, window, "point-sort", "payload.id ascending").await;
    let reads = point_reads(&server).len();
    let column = check(cx, window, |window, cx| head(window, cx, "payload.id"));
    click_on(cx, window, column);
    read_after(cx, window, &server, reads).await;
    assert_eq!(last_read(&server)["order_by"]["direction"], "desc");
    assert_only_reads(&server.fake.seen());
}

/// Form · JSON reads nothing again; the JSON field reads on `⌘↵`. JSON that does not parse is said
/// and not sent; what the server refuses is said in its words; a filter that matches nothing says
/// so, with Clear Filter.
#[gpui_kit::test]
async fn the_json_field_reads_on_cmd_enter_and_says_what_is_wrong(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    let reads = point_reads(&server).len();
    add_condition(cx, window, "ran", "0").await;
    read_after(cx, window, &server, reads).await;
    let reads = point_reads(&server).len();
    click_on(cx, window, "points-json");
    pause(cx).await;
    assert_eq!(
        point_reads(&server).len(),
        reads,
        "Form · JSON reads nothing"
    );
    let field = check(cx, window, |window, cx| {
        assert_eq!(label(window, "points-filter"), "FILTER");
        view(window, cx).read(cx).json_field().clone()
    });
    let text = |cx: &mut TestAppContext| cx.update(|cx| field.read(cx).value().to_string());
    assert_eq!(text(cx), r#"{"must":[{"key":"rank","match":{"value":0}}]}"#);

    let put = |cx: &mut TestAppContext, json: &str| {
        let json = json.to_owned();
        let field = field.clone();
        act(cx, window, move |window, cx| {
            field.update(cx, |editor, cx| {
                editor.focus(window, cx);
                let all = 0..editor.value().len();
                editor.set_selected_range(all, cx);
                editor.replace(json, window, cx);
            });
            window.render_frame(cx);
        });
    };
    put(cx, r#"{"must":[{"key":"name","match":{"value":"p3"}}]}"#);
    press(cx, window, "cmd-enter");
    read_after(cx, window, &server, reads).await;
    assert_eq!(
        last_read(&server)["filter"],
        json!({ "must": [{ "key": "name", "match": { "value": "p3" } }] })
    );
    check(cx, window, |window, cx| {
        assert_eq!(
            window.find(head(window, cx, "name")).description(),
            Some("filtered"),
            "a filter the form can show marks the heads of its keys"
        );
        assert_eq!(window.find(head(window, cx, "rank")).description(), None);
    });

    let reads = point_reads(&server).len();
    put(
        cx,
        r#"{"should":[{"must":[{"key":"name","match":{"value":"p3"}}]}]}"#,
    );
    press(cx, window, "cmd-enter");
    read_after(cx, window, &server, reads).await;
    check(cx, window, |window, cx| {
        assert_eq!(
            window.find(head(window, cx, "name")).description(),
            None,
            "one of two levels marks none"
        );
    });

    let reads = point_reads(&server).len();
    put(cx, r#"{"must": [{"key": "country" "match": 1}]}"#);
    press(cx, window, "cmd-enter");
    let said = label_starting(cx, window, "points-filter-problem", "Not valid JSON: ").await;
    assert!(
        said.ends_with("at character 29. Nothing was sent."),
        "{said}"
    );
    pause(cx).await;
    assert_eq!(point_reads(&server).len(), reads, "nothing was sent");
    typed(cx, window, " ");
    act(cx, window, |window, _| {
        assert!(
            !shows(window, "points-filter-problem"),
            "an edit takes it away"
        )
    });

    put(cx, r#"{"musst": []}"#);
    press(cx, window, "cmd-enter");
    label_starting(
        cx,
        window,
        "points-filter-problem",
        "Qdrant refused the filter: unknown field `musst`, expected one of `should`, \
         `min_should`, `must`, `must_not`.",
    )
    .await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "3 points", "the points stay")
    });

    let reads = point_reads(&server).len();
    put(
        cx,
        &format!(r#"{{"must":[{{"key":"name","match":{{"value":"{NOTHING}"}}}}]}}"#),
    );
    press(cx, window, "cmd-enter");
    read_after(cx, window, &server, reads).await;
    label_starting(
        cx,
        window,
        "collection-no-match",
        "No points match this filter.",
    )
    .await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "points-filter-problem"))
    });
    let reads = point_reads(&server).len();
    click_on(cx, window, "collection-clear-filter");
    read_after(cx, window, &server, reads).await;
    label_starting(cx, window, "result-rows", "3 points").await;
    assert_eq!(text(cx), "");
    assert_eq!(last_read(&server).get("filter"), None);

    // Back to the form, which shows what the field holds.
    put(cx, r#"{"must":[{"key":"rank","match":{"value":0}}]}"#);
    click_on(cx, window, "points-form");
    label_starting(cx, window, ("point-chip", 0usize), "rank = 0").await;
    click_on(cx, window, "points-json");
    put(
        cx,
        r#"{"must":[{"should":[{"key":"rank","match":{"value":0}},{"key":"n","match":{"value":1}}]}]}"#,
    );
    act(cx, window, |window, _| {
        assert_eq!(window.find("points-form").disabled(), Some(true))
    });
    assert_only_reads(&server.fake.seen());
}

/// The grid still has the points read without the filter the server refused, so the refusal stays
/// when the filter changes between Form and JSON; an edit or a read takes it away.
#[gpui_kit::test]
async fn a_refusal_stays_between_form_and_json(cx: &mut TestAppContext) {
    const SAID: &str = "Qdrant refused the filter: unknown field `musst`";
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    add_condition(cx, window, "name", REFUSED).await;
    label_starting(cx, window, "points-filter-problem", SAID).await;
    let reads = point_reads(&server).len();
    for form in ["points-json", "points-form", "points-json"] {
        click_on(cx, window, form);
        pause(cx).await;
        check(cx, window, |window, _| {
            assert!(shows(window, "points-filter-problem"), "after {form}");
            assert!(label(window, "points-filter-problem").starts_with(SAID));
            assert_eq!(label(window, "result-rows"), "3 points");
        });
    }
    assert_eq!(point_reads(&server).len(), reads, "nothing is read again");

    let field = check(cx, window, |window, cx| {
        view(window, cx).read(cx).json_field().clone()
    });
    act(cx, window, |window, cx| {
        field.update(cx, |editor, cx| {
            editor.focus(window, cx);
            let end = editor.value().len();
            editor.set_selected_range(end..end, cx);
        });
        type_text(window, " ", cx);
        window.render_frame(cx);
    });
    check(cx, window, |window, _| {
        assert!(!shows(window, "points-filter-problem"), "an edit")
    });
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "points-filter-problem", SAID).await;
}

/// A press on the FILTER field opens it laid out; `↵` writes a new line and `⌘↵` reads; a paste
/// keeps its lines; JSON that does not parse keeps its text and says its line; `Esc` and the button
/// close it to one line and take the caret out.
#[gpui_kit::test]
async fn the_json_field_opens_laid_out_and_closes_in_one_line(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    // Focus comes in and leaves only in a window that is active.
    act(cx, window, |window, _| window.activate_window());
    pause(cx).await;
    let reads = point_reads(&server).len();
    add_condition(cx, window, "ran", "0").await;
    read_after(cx, window, &server, reads).await;
    click_on(cx, window, "points-json");
    let field = check(cx, window, |window, cx| {
        assert!(!shows(window, "points-filter-box"));
        view(window, cx).read(cx).json_field().clone()
    });
    let text = |cx: &mut TestAppContext| cx.update(|cx| field.read(cx).value().to_string());
    let focused = |cx: &mut TestAppContext| {
        let field = field.clone();
        check(cx, window, move |window, cx| {
            field.read(cx).focus_handle(cx).is_focused(window)
        })
    };
    let focused_now = {
        let field = field.clone();
        move |window: &Window, cx: &App| field.read(cx).focus_handle(cx).is_focused(window)
    };
    let laid = "{\n  \"must\": [\n    {\"key\": \"rank\", \"match\": {\"value\": 0}}\n  ]\n}";

    click_on(cx, window, "points-filter");
    act(cx, window, |window, cx| {
        assert!(focused_now(window, cx), "a press puts the caret in it");
        window.render_frame(cx);
        assert!(shows(window, "points-filter-box"), "a press opens it")
    });
    assert_eq!(text(cx), laid);
    assert!(focused(cx));

    let reads = point_reads(&server).len();
    press(cx, window, "enter");
    pause(cx).await;
    assert_eq!(
        text(cx),
        laid.replace("}}\n", "}}\n    \n"),
        "a new line after the condition, in the object"
    );
    assert_eq!(point_reads(&server).len(), reads, "↵ reads nothing");
    press(cx, window, "cmd-enter");
    read_after(cx, window, &server, reads).await;
    assert_eq!(
        last_read(&server)["filter"],
        json!({ "must": [{ "key": "rank", "match": { "value": 0 } }] })
    );

    let pasted =
        "{\n  \"must\": [\n    {\"key\": \"name\", \"match\": {\"value\": \"p3\"}}\n  ]\n}";
    press(cx, window, "cmd-a");
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(pasted.into()));
    press(cx, window, "cmd-v");
    assert_eq!(text(cx), pasted, "a paste keeps its lines");

    press(cx, window, "escape");
    act(cx, window, |window, _| {
        assert!(!shows(window, "points-filter-box"), "Esc closes it")
    });
    assert_eq!(
        text(cx),
        r#"{"must":[{"key":"name","match":{"value":"p3"}}]}"#
    );
    assert!(!focused(cx), "the caret leaves with it");

    let bad = "{\n  \"must\": [\n    {\"key\": \"name\" \"match\": 1}\n  ]\n}";
    click_on(cx, window, "points-filter");
    assert_eq!(text(cx), pasted, "laid out again");
    click_on(cx, window, "result-rows");
    act(cx, window, |window, _| {
        assert!(
            !shows(window, "points-filter-box"),
            "a press outside closes it"
        )
    });
    assert_eq!(
        text(cx),
        r#"{"must":[{"key":"name","match":{"value":"p3"}}]}"#
    );
    assert!(!focused(cx));
    click_on(cx, window, "points-filter");
    press(cx, window, "cmd-a");
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(bad.into()));
    press(cx, window, "cmd-v");
    let reads = point_reads(&server).len();
    press(cx, window, "cmd-enter");
    let said = label_starting(cx, window, "points-filter-problem", "Not valid JSON: ").await;
    assert!(
        said.ends_with("at line 3, character 20. Nothing was sent."),
        "{said}"
    );
    assert_eq!(point_reads(&server).len(), reads, "nothing was sent");
    click_on(cx, window, "points-filter-collapse");
    assert_eq!(
        text(cx),
        bad.replace('\n', " "),
        "its characters stay in place"
    );
    act(cx, window, |window, _| {
        assert!(!shows(window, "points-filter-box"));
        assert!(
            shows(window, "points-filter-problem"),
            "what is wrong stays"
        );
    });
    assert!(!focused(cx));
    click_on(cx, window, "points-filter");
    assert_eq!(text(cx), bad.replace('\n', " "), "it is not laid out");
    assert_only_reads(&server.fake.seen());
}

/// The box opens with the caret after the last condition, in the object; what is typed outside the
/// object is marked as it is typed, and `⌘↵` sends nothing; a press that puts the caret outside an
/// object with nothing around it moves it in.
#[gpui_kit::test]
async fn the_json_field_holds_one_object(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    act(cx, window, |window, _| window.activate_window());
    pause(cx).await;
    let reads = point_reads(&server).len();
    add_condition(cx, window, "ran", "0").await;
    read_after(cx, window, &server, reads).await;
    click_on(cx, window, "points-json");
    let field = check(cx, window, |window, cx| {
        view(window, cx).read(cx).json_field().clone()
    });
    let text = |cx: &mut TestAppContext| cx.update(|cx| field.read(cx).value().to_string());
    let marked = |cx: &mut TestAppContext| {
        check(cx, window, |window, cx| {
            view(window, cx)
                .read(cx)
                .filter_problem()
                .map(|problem| problem.at.clone())
        })
    };

    click_on(cx, window, "points-filter");
    typed(cx, window, ",");
    press(cx, window, "enter");
    typed(cx, window, r#"{"key": "n", "match": {"value": 1}}"#);
    assert_eq!(
        text(cx),
        "{\n  \"must\": [\n    {\"key\": \"rank\", \"match\": {\"value\": 0}},\n    \
         {\"key\": \"n\", \"match\": {\"value\": 1}}\n  ]\n}",
        "what is typed lands in the object"
    );
    assert_eq!(marked(cx), None);
    let reads = point_reads(&server).len();
    press(cx, window, "cmd-enter");
    read_after(cx, window, &server, reads).await;
    assert_eq!(
        last_read(&server)["filter"],
        json!({ "must": [
            { "key": "rank", "match": { "value": 0 } },
            { "key": "n", "match": { "value": 1 } }
        ] })
    );

    press(cx, window, text_key("cmd-down"));
    press(cx, window, "enter");
    typed(cx, window, "abc");
    let after = text(cx);
    assert!(after.ends_with("]\n}\nabc"), "{after}");
    let abc = Some(std::iter::once(after.len() - 3..after.len()).collect::<Vec<_>>());
    assert_eq!(marked(cx), abc, "marked as it is typed");
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "points-filter-problem"),
            "The filter is one JSON object. Remove what is after its closing }."
        )
    });
    let reads = point_reads(&server).len();
    press(cx, window, "cmd-enter");
    let said = label_starting(cx, window, "points-filter-problem", "The filter is one").await;
    assert_eq!(
        said,
        "The filter is one JSON object. Remove what is after its closing }. Nothing was sent."
    );
    assert_eq!(point_reads(&server).len(), reads, "nothing was sent");
    assert_eq!(marked(cx), abc);

    press(cx, window, "escape");
    let closed = text(cx);
    assert!(closed.ends_with("] } abc"), "{closed}");
    assert_eq!(
        marked(cx).map(|at| at.iter().map(|at| closed[at.clone()].to_owned()).collect()),
        Some(vec!["abc".to_owned()]),
        "the mark stays on the text in one line"
    );
    click_on(cx, window, "points-filter");
    assert_eq!(text(cx), closed, "text outside the object is not laid out");
    press(cx, window, text_key("cmd-up"));
    typed(cx, window, "x ");
    let both = text(cx);
    let at = marked(cx).unwrap();
    assert_eq!(at.len(), 2);
    assert_eq!(&both[at[0].clone()], "x");
    assert_eq!(&both[at[1].clone()], "abc");
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "points-filter-problem"),
            "The filter is one JSON object. Remove what is before its opening { and after its \
             closing }."
        )
    });
    press(cx, window, text_key("cmd-down"));
    for _ in 0.."abc".len() {
        press(cx, window, "backspace");
    }
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "points-filter-problem"),
            "The filter is one JSON object. Remove what is before its opening {."
        )
    });
    press(cx, window, text_key("cmd-up"));
    press(cx, window, "delete");
    press(cx, window, "delete");
    assert_eq!(marked(cx), None, "nothing outside, nothing marked");
    act(cx, window, |window, _| {
        assert!(!shows(window, "points-filter-problem"))
    });

    press(cx, window, "escape");
    let compact = text(cx);
    assert!(compact.starts_with("{\"must\":"), "{compact}");
    click_on(cx, window, "points-filter");
    let opened = text(cx);
    let caret = cx.update(|cx| field.read(cx).cursor());
    assert!(
        opened[..caret].ends_with("{\"key\": \"n\", \"match\": {\"value\": 1}}"),
        "{opened:?} at {caret}"
    );

    press(cx, window, "cmd-a");
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("{}".into()));
    press(cx, window, "cmd-v");
    press(cx, window, "escape");
    click_on(cx, window, "points-filter");
    press(cx, window, text_key("cmd-down"));
    press(cx, window, "escape");
    click_on(cx, window, "points-filter");
    assert_eq!(
        cx.update(|cx| field.read(cx).cursor()),
        1,
        "an empty object opens with the caret between its braces"
    );
    assert_only_reads(&server.fake.seen());
}

/// The FILTER field open with the caret in it, and what it holds.
async fn filter_open(cx: &mut TestAppContext, window: AnyWindowHandle) -> Entity<EditorState> {
    act(cx, window, |window, _| window.activate_window());
    pause(cx).await;
    if !check(cx, window, |window, cx| view(window, cx).read(cx).is_json()) {
        click_on(cx, window, "points-json");
    }
    click_on(cx, window, "points-filter");
    check(cx, window, |window, cx| {
        assert!(shows(window, "points-filter-box"));
        view(window, cx).read(cx).json_field().clone()
    })
}

/// The text of the field, `|` at its caret.
fn at_caret(cx: &mut TestAppContext, field: &Entity<EditorState>) -> String {
    cx.update(|cx| {
        let field = field.read(cx);
        let mut text = field.value().to_string();
        text.insert(field.cursor(), '|');
        text
    })
}

/// `marked` in place of the field's text, the caret at `|`.
fn write_at(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    field: &Entity<EditorState>,
    marked: &str,
) {
    let caret = marked.find('|').expect("a caret");
    let text = marked.replacen('|', "", 1);
    let field = field.clone();
    act(cx, window, move |window, cx| {
        field.update(cx, |editor, cx| {
            let all = 0..editor.value().len();
            editor.set_selected_range(all, cx);
            editor.replace(text, window, cx);
            editor.set_selected_range(caret..caret, cx);
        });
        window.render_frame(cx);
    });
    act(cx, window, |window, _| {
        assert!(!shows(window, "suggest-menu"), "text put in opens nothing")
    });
}

/// The rows of the menu in sight: eight.
fn offered(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    check(cx, window, |window, _| suggestions(window))
}

fn note(cx: &mut TestAppContext, window: AnyWindowHandle, ix: usize) -> String {
    check(cx, window, |window, _| {
        window
            .find(suggestion(ix))
            .description()
            .unwrap_or_default()
            .to_owned()
    })
}

/// The first eight words of a condition; `must_not` is under them.
const CONDITION: [&str; 8] = [
    "key", "match", "range", "is_empty", "is_null", "has_id", "must", "should",
];

/// A filter written from the menu: `"` opens it, a chosen word brings its brackets and the caret
/// goes in them, `key` goes on to the keys. Nothing is read before `⌘↵`.
#[gpui_kit::test]
async fn the_json_field_suggests_words_and_keys(cx: &mut TestAppContext) {
    let server = Server::with(3, |data| {
        data.indexes = json!({ "size.w": { "data_type": "float", "points": 3 } });
    });
    let (window, _saved) = products(cx, &server).await;
    let field = filter_open(cx, window).await;
    let asked = server.paths().len();

    typed(cx, window, "{");
    assert!(offered(cx, window).is_empty(), "a bracket opens nothing");
    typed(cx, window, "\"");
    assert_eq!(offered(cx, window), ["must", "should", "must_not"]);
    assert_eq!(note(cx, window, 0), "keyword");
    press(cx, window, "enter");
    assert_eq!(at_caret(cx, &field), r#"{"must": [|]}"#);
    assert!(offered(cx, window).is_empty());

    typed(cx, window, "{\"");
    assert_eq!(offered(cx, window), CONDITION);
    for _ in 0..CONDITION.len() {
        press(cx, window, "down");
    }
    check(cx, window, |window, _| {
        assert_eq!(label(window, suggestion(8)), "must_not", "it scrolls")
    });
    typed(cx, window, "k");
    assert_eq!(offered(cx, window), ["key"]);
    press(cx, window, "tab");
    assert_eq!(at_caret(cx, &field), r#"{"must": [{"key": "|"}]}"#);
    let mut keys = offered(cx, window);
    keys.sort();
    assert_eq!(keys, ["n", "name", "rank", "size.w"], "not the point id");
    let at = |name: &str, list: &[String]| list.iter().position(|one| one == name).unwrap();
    let list = offered(cx, window);
    assert_eq!(note(cx, window, at("rank", &list)), "integer · index");
    assert_eq!(note(cx, window, at("name", &list)), "text");
    assert_eq!(note(cx, window, at("size.w", &list)), "float · index");
    typed(cx, window, "ra");
    assert_eq!(offered(cx, window), ["rank"]);
    press(cx, window, "enter");
    assert_eq!(at_caret(cx, &field), r#"{"must": [{"key": "rank"|}]}"#);

    typed(cx, window, ", \"");
    assert_eq!(offered(cx, window), ["match", "range"]);
    press(cx, window, "down");
    press(cx, window, "enter");
    typed(cx, window, "\"");
    assert_eq!(offered(cx, window), ["gt", "gte", "lt", "lte"]);
    typed(cx, window, "gte");
    assert_eq!(offered(cx, window), ["gte"], "a whole word can be taken");
    press(cx, window, "enter");
    typed(cx, window, "0");
    assert_eq!(
        at_caret(cx, &field),
        r#"{"must": [{"key": "rank", "range": {"gte": 0|}}]}"#
    );
    assert_eq!(server.paths().len(), asked, "suggestions ask for nothing");

    let reads = point_reads(&server).len();
    press(cx, window, "cmd-enter");
    read_after(cx, window, &server, reads).await;
    assert_eq!(
        last_read(&server)["filter"],
        json!({ "must": [{ "key": "rank", "range": { "gte": 0 } }] })
    );
    assert_only_reads(&server.fake.seen());
}

/// Every word brings the brackets of its value, unless it has one already.
#[gpui_kit::test]
async fn a_word_goes_in_with_its_brackets_or_alone(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    let field = filter_open(cx, window).await;
    for (before, word, after) in [
        ("{|}", "should", r#"{"should": [|]}"#),
        ("{|}", "must_not", r#"{"must_not": [|]}"#),
        (
            r#"{"must": [{|}]}"#,
            "has_id",
            r#"{"must": [{"has_id": [|]}]}"#,
        ),
        (
            r#"{"must": [{|}]}"#,
            "is_empty",
            r#"{"must": [{"is_empty": {"key": "|"}}]}"#,
        ),
        (
            r#"{"must": [{|}]}"#,
            "is_null",
            r#"{"must": [{"is_null": {"key": "|"}}]}"#,
        ),
        (
            r#"{"must": [{"key": "n", |}]}"#,
            "match",
            r#"{"must": [{"key": "n", "match": {|}}]}"#,
        ),
        (
            r#"{"must": [{"key": "n", "match": {|}}]}"#,
            "value",
            r#"{"must": [{"key": "n", "match": {"value": |}}]}"#,
        ),
        (
            r#"{"must": [{"key": "n", "match": {|}}]}"#,
            "any",
            r#"{"must": [{"key": "n", "match": {"any": [|]}}]}"#,
        ),
        (
            r#"{"must": [{"key": "n", "match": {|}}]}"#,
            "except",
            r#"{"must": [{"key": "n", "match": {"except": [|]}}]}"#,
        ),
        (
            r#"{"must": [{"key": "n", "match": {|}}]}"#,
            "text",
            r#"{"must": [{"key": "n", "match": {"text": "|"}}]}"#,
        ),
    ] {
        write_at(cx, window, &field, before);
        typed(cx, window, "\"");
        typed(cx, window, word);
        assert_eq!(offered(cx, window).first().unwrap(), word, "{before}");
        press(cx, window, "enter");
        assert_eq!(at_caret(cx, &field), after);
        let keys = after.contains(r#""key": "|""#);
        assert_eq!(!offered(cx, window).is_empty(), keys, "{after}");
        press(cx, window, "escape");
        if !keys {
            click_on(cx, window, "points-filter");
        }
    }

    // It has its value: the word alone changes, and the caret goes after it.
    write_at(cx, window, &field, r#"{"mus|": [{"key": "n"}]}"#);
    typed(cx, window, "t");
    press(cx, window, "down");
    press(cx, window, "enter");
    assert_eq!(at_caret(cx, &field), r#"{"must_not"|: [{"key": "n"}]}"#);
    write_at(
        cx,
        window,
        &field,
        r#"{"must": [{"key": "n|x", "match": {}}]}"#,
    );
    press(cx, window, "backspace");
    typed(cx, window, "n");
    let list = offered(cx, window);
    assert!(list.contains(&"name".to_owned()), "{list:?}");
    for _ in 0..list.iter().position(|one| one == "name").unwrap() {
        press(cx, window, "down");
    }
    press(cx, window, "tab");
    assert_eq!(
        at_caret(cx, &field),
        r#"{"must": [{"key": "name"|, "match": {}}]}"#
    );
}

/// A key goes in as Qdrant names it, and as JSON writes that; the menu says so.
#[gpui_kit::test]
async fn a_key_goes_in_as_the_server_names_it(cx: &mut TestAppContext) {
    let server = Server::with(3, |data| {
        data.more = json!({ "id": 7, "día hábil": 5, "a\"b": 1 });
    });
    let (window, _saved) = products(cx, &server).await;
    let field = filter_open(cx, window).await;
    write_at(cx, window, &field, r#"{"must": [{"key": |}]}"#);
    typed(cx, window, "\"");
    let mut keys = offered(cx, window);
    keys.sort();
    assert_eq!(
        keys,
        ["día hábil", "id", "n", "name", "rank"],
        "the key named id once, and none Qdrant cannot filter by"
    );
    typed(cx, window, "día h");
    assert_eq!(offered(cx, window), ["día hábil"], "a space goes on");
    assert_eq!(note(cx, window, 0), "integer · inserts \"día hábil\"");
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "suggest-footer"),
            "The name has characters a bare name cannot have, so it is quoted."
        )
    });
    press(cx, window, "enter");
    assert_eq!(
        at_caret(cx, &field),
        r#"{"must": [{"key": "\"día hábil\""|}]}"#
    );
    typed(cx, window, r#", "match": {"value": 5"#);
    let reads = point_reads(&server).len();
    press(cx, window, "cmd-enter");
    read_after(cx, window, &server, reads).await;
    assert_eq!(
        last_read(&server)["filter"],
        json!({ "must": [{ "key": "\"día hábil\"", "match": { "value": 5 } }] })
    );
}

/// While the menu is open its keys are its own; closed, the box has them back.
#[gpui_kit::test]
async fn the_menu_of_the_json_field_takes_its_keys_first(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    let field = filter_open(cx, window).await;
    let boxed =
        |cx: &mut TestAppContext| check(cx, window, |window, _| shows(window, "points-filter-box"));

    write_at(cx, window, &field, "{|}");
    typed(cx, window, "\"");
    assert_eq!(offered(cx, window).len(), 3);
    press(cx, window, "escape");
    assert!(offered(cx, window).is_empty());
    assert!(boxed(cx), "Esc closes the menu, then the box");
    press(cx, window, "escape");
    assert!(!boxed(cx));

    // Closed, `↵` is a new line and `Tab` an indent.
    click_on(cx, window, "points-filter");
    write_at(cx, window, &field, "{\"must\": [|]}");
    press(cx, window, "tab");
    assert_eq!(at_caret(cx, &field), "{\"must\": [  |]}");
    write_at(cx, window, &field, "{\"must\": []|}");
    press(cx, window, "enter");
    assert!(at_caret(cx, &field).contains('\n'));

    // A click takes a row, and is not a press outside the box.
    write_at(cx, window, &field, "{|}");
    typed(cx, window, "\"");
    click_on(cx, window, suggestion(1));
    assert_eq!(at_caret(cx, &field), r#"{"should": [|]}"#);
    assert!(boxed(cx));

    // Moving away, a value, and a paste leave it shut.
    write_at(cx, window, &field, "{|}");
    typed(cx, window, "\"");
    press(cx, window, "left");
    assert!(offered(cx, window).is_empty(), "the caret left the word");
    write_at(
        cx,
        window,
        &field,
        r#"{"must": [{"key": "n", "match": {"value": |}}]}"#,
    );
    typed(cx, window, "\"must");
    assert!(offered(cx, window).is_empty(), "a value is the user's");
    write_at(cx, window, &field, "{|}");
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("\"mu".into()));
    press(cx, window, "cmd-v");
    assert!(offered(cx, window).is_empty(), "a paste");

    // `⌘↵` reads with the menu open, and takes nothing from it.
    write_at(
        cx,
        window,
        &field,
        r#"{"must": [{"key": "ran|k", "match": {"value": 0}}]}"#,
    );
    press(cx, window, "backspace");
    typed(cx, window, "n");
    assert_eq!(offered(cx, window), ["rank"]);
    let reads = point_reads(&server).len();
    press(cx, window, "cmd-enter");
    read_after(cx, window, &server, reads).await;
    assert!(offered(cx, window).is_empty());
    assert_eq!(last_read(&server)["filter"]["must"][0]["key"], "rank");

    // A press outside closes both.
    write_at(cx, window, &field, "{|}");
    typed(cx, window, "\"");
    click_on(cx, window, "result-rows");
    assert!(offered(cx, window).is_empty());
    assert!(!boxed(cx));
}

/// `⌘I` opens the menu without a quote typed, which goes in with the word.
#[gpui_kit::test]
async fn cmd_i_suggests_in_the_json_field(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    press(cx, window, "cmd-i");
    assert!(offered(cx, window).is_empty(), "the caret is not in it");
    let field = filter_open(cx, window).await;
    write_at(cx, window, &field, "{|}");
    press(cx, window, "cmd-i");
    assert_eq!(offered(cx, window), ["must", "should", "must_not"]);
    press(cx, window, "down");
    press(cx, window, "tab");
    assert_eq!(at_caret(cx, &field), r#"{"should": [|]}"#);
    press(cx, window, "cmd-i");
    assert!(offered(cx, window).is_empty(), "no word goes in a list");
    write_at(cx, window, &field, r#"{"must": [{mat|}]}"#);
    press(cx, window, "cmd-i");
    assert_eq!(offered(cx, window), ["match"]);
    press(cx, window, "enter");
    assert_eq!(at_caret(cx, &field), r#"{"must": [{"match": {|}}]}"#);
    write_at(cx, window, &field, r#"{"must": [{"key": |}]}"#);
    press(cx, window, "cmd-i");
    typed(cx, window, "\"");
    typed(cx, window, "ra");
    assert_eq!(offered(cx, window), ["rank"]);
    press(cx, window, "enter");
    assert_eq!(at_caret(cx, &field), r#"{"must": [{"key": "rank"|}]}"#);
    assert_only_reads(&server.fake.seen());
}

/// A tab that waits for Load is suggested the words; for a key, `⌘I` says that the keys come with
/// the collection. Neither connects.
#[gpui_kit::test]
async fn before_load_the_json_field_suggests_words_only(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let saved = store(&[("vectors", &server.url())]);
    let dir = empty_dir();
    start(cx, &saved, Some(workspace(&dir)));
    let window = open_window(cx);
    list(cx, window).await;
    double_click(cx, window, &["vectors", "products"]);
    settle(cx, window, "the points", |window, _| {
        shows(window, "result-rows")
    })
    .await;
    let window = again(cx, window, &dir).await;
    let asked = server.paths().len();
    let field = filter_open(cx, window).await;
    write_at(cx, window, &field, "{|}");
    typed(cx, window, "\"");
    assert_eq!(offered(cx, window), ["must", "should", "must_not"]);
    write_at(cx, window, &field, r#"{"must": [{"key": |}]}"#);
    typed(cx, window, "\"");
    check(cx, window, |window, _| {
        assert!(!shows(window, "suggest-menu"), "nothing to offer yet")
    });
    press(cx, window, "cmd-i");
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "suggest-footer"),
            "The keys are known once points are read."
        )
    });
    pause(cx).await;
    assert_eq!(server.paths().len(), asked, "nothing connects");

    // A first filter the server refuses: the keys with an index are known, no point is read.
    write_at(
        cx,
        window,
        &field,
        r#"{"must": [{"key": "|"}], "musst": []}"#,
    );
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "points-filter-problem", "Qdrant refused").await;
    press(cx, window, "cmd-i");
    assert_eq!(offered(cx, window), ["rank"]);
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "suggest-footer"),
            "The keys are known once points are read."
        )
    });
}

/// The keys read stay suggested when a filter matches nothing, as that is when it is corrected.
#[gpui_kit::test]
async fn a_filter_without_a_match_keeps_the_keys_read_before_it(cx: &mut TestAppContext) {
    let server = Server::with(3, |data| data.more = json!({ "price": 5 }));
    let (window, _saved) = products(cx, &server).await;
    let field = filter_open(cx, window).await;
    write_at(cx, window, &field, r#"{"must": [{"key": |}]}"#);
    typed(cx, window, "\"");
    let before = offered(cx, window);
    assert!(before.contains(&"price".to_owned()), "{before:?}");
    write_at(
        cx,
        window,
        &field,
        &format!(r#"{{"must": [{{"key": "name", "match": {{"value": "{NOTHING}"}}}}|]}}"#),
    );
    let reads = point_reads(&server).len();
    press(cx, window, "cmd-enter");
    read_after(cx, window, &server, reads).await;
    label_starting(
        cx,
        window,
        "collection-no-match",
        "No points match this filter.",
    )
    .await;
    write_at(cx, window, &field, r#"{"must": [{"key": |}]}"#);
    typed(cx, window, "\"");
    assert_eq!(offered(cx, window), before);
    check(cx, window, |window, _| {
        assert!(!shows(window, "suggest-footer"))
    });
}

/// The keys Add Condition offers for `text`, by name.
fn condition_keys(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) -> Vec<String> {
    click_on(cx, window, "points-add-condition");
    typed(cx, window, text);
    let keys = check(cx, window, |window, _| {
        (0usize..)
            .map_while(|ix| window.try_find(("point-filter-key", ix)))
            .filter_map(|row| row.label().map(str::to_owned))
            .collect()
    });
    press(cx, window, "escape");
    keys
}

/// Add Condition too keeps the keys read before a filter that matches nothing, each with its kind:
/// a number key without an index still takes a number, and an array one of its values.
#[gpui_kit::test]
async fn add_condition_keeps_the_keys_read_before_a_filter_without_a_match(
    cx: &mut TestAppContext,
) {
    let server = Server::with(3, |data| {
        data.more = json!({ "price": 5, "tags": ["new", "sale"], "id": 7 });
    });
    let (window, _saved) = products(cx, &server).await;
    let before = ["a", "p"].map(|text| condition_keys(cx, window, text));
    for key in ["name", "tags", "rank", "payload.id"] {
        assert!(before[0].contains(&key.to_owned()), "{before:?}");
    }
    assert!(before[1].contains(&"price".to_owned()), "{before:?}");

    let reads = point_reads(&server).len();
    add_condition(cx, window, "name", NOTHING).await;
    read_after(cx, window, &server, reads).await;
    label_starting(cx, window, "collection-no-match", "No points match").await;
    let after = ["a", "p"].map(|text| condition_keys(cx, window, text));
    assert_eq!(after, before);

    for (key, value, sent) in [
        (
            "price",
            "5",
            json!({ "key": "price", "match": { "value": 5 } }),
        ),
        (
            "tags",
            "new",
            json!({ "key": "tags", "match": { "value": "new" } }),
        ),
    ] {
        let reads = point_reads(&server).len();
        add_condition(cx, window, key, value).await;
        read_after(cx, window, &server, reads).await;
        let filter = last_read(&server)["filter"]["must"].clone();
        assert_eq!(filter.as_array().and_then(|all| all.last()), Some(&sent));
    }
    assert_only_reads(&server.fake.seen());
}

/// A row picked on its number shows its point, read again without its vectors on a connection of
/// its own; Vectors reads them, once. Copy copies what the tab shows.
#[gpui_kit::test]
async fn a_row_picked_on_its_number_shows_its_point(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    act(cx, window, |window, cx| {
        window.click(cell(0, 1), cx);
        keys(window, &["space"], cx);
        window.render_frame(cx);
        window.click(cell(1, 0), cx);
        window.render_frame(cx);
    });
    label_starting(cx, window, "value-head", "Point 2 3 keys · 28 B").await;
    settle(cx, window, "the payload", |window, cx| {
        panel_text(window, cx).contains("\"rank\"")
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(
            panel_text(window, cx),
            "{\n  \"n\": 2,\n  \"name\": \"p2\",\n  \"rank\": 0\n}"
        );
        assert_eq!(label(window, "value-count"), "5 lines");
        assert!(shows(window, "value-wrap"));
    });
    let tab = tab_connection(&server);
    let seen = server.fake.seen();
    let payload: Vec<&Seen> = seen.iter().filter(|seen| of_one_point(seen)).collect();
    assert_eq!(payload.len(), 1);
    assert_eq!(
        payload[0].json(),
        json!({
            "limit": 1,
            "filter": { "must": [{ "has_id": [2] }] },
            "with_payload": true,
            "with_vector": false
        })
    );
    assert_ne!(
        payload[0].connection, tab,
        "the read of the points stays open"
    );
    assert_eq!(
        copied(cx, window),
        "{\n  \"n\": 2,\n  \"name\": \"p2\",\n  \"rank\": 0\n}"
    );

    click_on(cx, window, "point-view-vectors");
    label_starting(
        cx,
        window,
        ("point-vector", 0usize),
        "default 2 · Cosine\n[0.5, 0.25]",
    )
    .await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "point-cosine"),
            "Cosine vectors are stored at length 1."
        );
        assert!(!shows(window, "value-wrap"));
        assert!(!shows(window, "value-count"));
    });
    assert_eq!(copied(cx, window), "[0.5,0.25]");
    click_on(cx, window, "point-view-payload");
    click_on(cx, window, "point-view-vectors");
    pause(cx).await;
    let seen = server.fake.seen();
    let vectors: Vec<&Seen> = seen
        .iter()
        .filter(|seen| seen.method == "GET" && seen.path.contains("/points/"))
        .collect();
    assert_eq!(vectors.len(), 1, "the vectors are read once");
    assert_eq!(vectors[0].path, "/collections/products/points/2");
    assert_ne!(vectors[0].connection, tab);

    // The next row shows its payload; its vectors wait for Vectors.
    click_on(cx, window, cell(1, 0));
    press(cx, window, "down");
    label_starting(cx, window, "value-head", "Point 3 2 keys · 19 B").await;
    act(cx, window, |window, _| {
        assert_eq!(window.find("point-view-payload").selected(), Some(true))
    });
    let reads = server
        .fake
        .seen()
        .iter()
        .filter(|seen| of_one_point(seen))
        .count();
    assert_eq!(reads, 3, "two payloads and one read of vectors");

    // A cell shows its value again.
    click_on(cx, window, cell(0, 1));
    label_starting(cx, window, "value-head", "id").await;
    assert_only_reads(&server.fake.seen());
}

/// A point deleted after the read says so in the panel.
#[gpui_kit::test]
async fn a_point_gone_since_the_read_says_so(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = products(cx, &server).await;
    server.count.store(1, Ordering::SeqCst);
    act(cx, window, |window, cx| {
        window.click(cell(0, 1), cx);
        keys(window, &["space"], cx);
        window.render_frame(cx);
        window.click(cell(2, 0), cx);
        window.render_frame(cx);
    });
    label_starting(cx, window, "point-gone", "This point no longer exists.").await;
    click_on(cx, window, "point-view-vectors");
    label_starting(cx, window, "point-gone", "This point no longer exists.").await;
}

/// The filter and the sort come back with the tab, which waits for Load; the form shows the filter
/// once the collection is read. JSON is kept in one line.
#[gpui_kit::test]
async fn the_filter_and_the_sort_come_back_with_the_tab(cx: &mut TestAppContext) {
    let server = Server::start(300);
    let dir = empty_dir();
    let saved = store(&[("vectors", &server.url())]);
    start(cx, &saved, Some(workspace(&dir)));
    let window = open_window(cx);
    list(cx, window).await;
    double_click(cx, window, &["vectors", "products"]);
    label_starting(cx, window, "result-rows", "200 points").await;
    let reads = point_reads(&server).len();
    add_condition(cx, window, "ran", "0").await;
    read_after(cx, window, &server, reads).await;
    let rank = check(cx, window, |window, cx| head(window, cx, "rank"));
    let reads = point_reads(&server).len();
    click_on(cx, window, rank);
    read_after(cx, window, &server, reads).await;
    label_starting(cx, window, "point-sort", "rank ascending").await;
    label_starting(cx, window, "points-left-out", "150 points").await;
    let asked = server.paths().len();

    let window = again(cx, window, &dir).await;
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["products"]);
        assert_eq!(label(window, "point-sort"), "rank ascending");
        assert_eq!(
            view(window, cx)
                .read(cx)
                .json_field()
                .read(cx)
                .value()
                .to_string(),
            r#"{"must":[{"key":"rank","match":{"value":0}}]}"#
        );
        assert_eq!(window.find("points-form").disabled(), Some(true));
        assert!(shows(window, "collection-load"));
    });
    assert_eq!(server.paths().len(), asked, "nothing is read on its own");
    // A line break in the box before Load is no edit of the filter.
    act(cx, window, |window, _| window.activate_window());
    pause(cx).await;
    click_on(cx, window, "points-filter");
    act(cx, window, |window, cx| {
        window.render_frame(cx);
        assert!(shows(window, "points-filter-box"));
    });
    press(cx, window, "enter");
    press(cx, window, "cmd-enter");
    label_starting(cx, window, ("point-chip", 0usize), "rank = 0").await;
    act(cx, window, |window, _| {
        assert!(
            !shows(window, "points-filter-box"),
            "the form takes its place"
        )
    });
    let last = last_read(&server);
    assert_eq!(
        last["filter"],
        json!({ "must": [{ "key": "rank", "match": { "value": 0 } }] })
    );
    assert_eq!(
        last["order_by"],
        json!({ "key": "rank", "direction": "asc" })
    );

    // JSON is kept in one line, laid out and edited in its box though.
    click_on(cx, window, "points-json");
    act(cx, window, |window, _| window.activate_window());
    pause(cx).await;
    click_on(cx, window, "points-filter");
    act(cx, window, |window, cx| {
        window.render_frame(cx);
        assert!(shows(window, "points-filter-box"));
    });
    typed(cx, window, " ");
    let window = again(cx, window, &dir).await;
    act(cx, window, |window, cx| {
        assert_eq!(window.find("points-json").selected(), Some(true));
        assert_eq!(
            view(window, cx)
                .read(cx)
                .json_field()
                .read(cx)
                .value()
                .to_string(),
            r#"{"must":[{"key":"rank","match":{"value":0}}]}"#
        );
    });
}
