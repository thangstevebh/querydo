//! Visualize of a collection tab, against a server that answers as Qdrant does and records what it
//! is asked. Whatever these tests do, the app sends only the eight reads the driver allows, and
//! nothing until Run.

use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, LazyLock};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, InputEvent as _, Modifiers, MouseButton,
    PinchEvent, Point, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext, Window, point,
    px,
};
use qd_desktop::collection_tab::CollectionView;
use qd_desktop::point_map::{DOT, Group, Ink, Legend};
use qd_desktop::visualize::{MapChart, MapStop};
use qd_desktop::workspace::Workspaces;
use serde_json::{Value as Json, json};
use tokio::runtime::Runtime;

#[allow(dead_code)]
mod common;
#[allow(dead_code)]
#[path = "../../../crates/qd-driver-qdrant/tests/common/fake.rs"]
mod fake;

use common::*;
use fake::{Data, Fake, Reply, Seen, assert_only_reads, refused};

static SERVERS: LazyLock<Runtime> = LazyLock::new(|| Runtime::new().unwrap());

const ANSWERS: u8 = 0;
/// The matrix never comes.
const HANGS: u8 = 1;
/// The server fails the matrix.
const FAILS: u8 = 2;

const MATRIX: &str = "/points/search/matrix/offsets";

#[derive(Clone)]
struct Server {
    fake: Arc<Fake>,
    how: Arc<AtomicU8>,
}

impl Server {
    fn with(count: u64, change: impl Fn(&mut Data) + Send + Sync + 'static) -> Self {
        Self::of_version(count, "1.20.4", change)
    }

    fn of_version(
        count: u64,
        version: &'static str,
        change: impl Fn(&mut Data) + Send + Sync + 'static,
    ) -> Self {
        let how = Arc::new(AtomicU8::new(ANSWERS));
        let asked = how.clone();
        let fake = SERVERS.block_on(Fake::start(move |seen| {
            let mut data = Data::new(count);
            change(&mut data);
            let matrix = seen.path.ends_with(MATRIX);
            match asked.load(Ordering::SeqCst) {
                HANGS if matrix => return Reply::Hang,
                FAILS if matrix => return refused(500, "Service internal error: out of memory"),
                _ => {}
            }
            if seen.method == "GET" && seen.path == "/" {
                let body = json!({ "title": "qdrant - vector search engine", "version": version });
                return Reply::Json(200, body.to_string());
            }
            data.answer(seen)
        }));
        Self {
            fake: Arc::new(fake),
            how,
        }
    }

    fn set(&self, how: u8) {
        self.how.store(how, Ordering::SeqCst);
    }

    fn url(&self) -> String {
        format!("qdrant://127.0.0.1:{}", self.fake.port)
    }

    /// What was asked, after checking that each is a read.
    fn seen(&self) -> Vec<Seen> {
        let seen = self.fake.seen();
        assert_only_reads(&seen);
        seen
    }

    fn asked(&self) -> usize {
        self.seen().len()
    }

    fn matrices(&self) -> Vec<Json> {
        self.seen()
            .iter()
            .filter(|seen| seen.path.ends_with(MATRIX))
            .map(Seen::json)
            .collect()
    }
}

async fn products(cx: &mut TestAppContext, server: &Server) -> AnyWindowHandle {
    let saved = store(&[("vectors", &server.url())]);
    let window = open(cx, &saved);
    opened(cx, window).await;
    window
}

/// The tree listed, then the tab of `products` with its first points.
async fn opened(cx: &mut TestAppContext, window: AnyWindowHandle) {
    tree_shows(cx, window, &["vectors"]).await;
    act(cx, window, |window, cx| open_node(window, &["vectors"], cx));
    tree_shows(cx, window, &["vectors", "products"]).await;
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &["vectors", "products"]);
        let id = reveal(window, ix, cx);
        window.double_click(id, cx);
    });
    settle(cx, window, "the points", |window, _| {
        shows(window, "result-rows")
    })
    .await;
}

/// Visualize in front, then Run, and the map drawn.
async fn drawn(cx: &mut TestAppContext, window: AnyWindowHandle) {
    click(cx, window, "page-visualize");
    press(cx, window, "cmd-enter");
    settle(cx, window, "the map", |window, _| {
        shows(window, "map-chart")
    })
    .await;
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

fn view(window: &Window, cx: &App) -> Entity<CollectionView> {
    main_window(window, cx)
        .read(cx)
        .active_collection()
        .expect("a collection in front")
        .clone()
}

fn chart(window: &Window, cx: &App) -> Entity<MapChart> {
    view(window, cx)
        .read(cx)
        .map_chart()
        .expect("a map")
        .clone()
}

fn panel_text(window: &Window, cx: &App) -> String {
    main_window(window, cx)
        .read(cx)
        .value_panel()
        .read(cx)
        .text(cx)
}

fn panel_open(window: &Window, cx: &App) -> bool {
    main_window(window, cx).read(cx).value_panel_open()
}

/// A choice of a picker's menu, by the id of its item.
fn choose(cx: &mut TestAppContext, window: AnyWindowHandle, picker: &'static str, item: Item) {
    click(cx, window, picker);
    act(cx, window, |window, cx| {
        window.click(item.id(), cx);
        window.render_frame(cx);
    });
}

enum Item {
    Named(&'static str),
    At(&'static str, usize),
}

impl Item {
    fn id(&self) -> gpui_kit::ElementId {
        match self {
            Self::Named(name) => (*name).into(),
            Self::At(name, at) => (*name, *at).into(),
        }
    }
}

/// Visualize reads nothing until Run, then a sample of 1,000 with its nearest over a connection of
/// its own, and says what it drew.
#[gpui_kit::test]
async fn visualize_waits_for_run_then_draws_over_its_own_connection(cx: &mut TestAppContext) {
    let server = Server::with(1200, |data| data.missing = 12);
    let window = products(cx, &server).await;
    let data_connection = server
        .seen()
        .iter()
        .find(|seen| seen.path.ends_with("/points/scroll"))
        .unwrap()
        .connection;
    let asked = server.asked();
    click(cx, window, "page-visualize");
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "page-data"), "Data");
        assert_eq!(label(window, "page-visualize"), "Visualize");
        assert_eq!(
            label(window, "map-not-drawn"),
            "products is not drawn yet.\nRun draws up to 1,000 points. Points with near vectors \
             land near each other."
        );
        assert!(shows(window, "map-run"));
        assert_eq!(label(window, "map-points"), "1,000");
        assert_eq!(label(window, "map-vector"), "default");
        assert_eq!(
            window.find("map-vector").disabled(),
            Some(true),
            "one vector, nothing to choose"
        );
        assert_eq!(label(window, "map-color-by"), "None");
        assert!(
            !shows(window, "result-rows"),
            "the grid of Data is not shown"
        );
        assert_eq!(window.find("cancel").disabled(), Some(true));
        assert!(view(window, cx).read(cx).map_chart().is_none());
    });
    pause(cx).await;
    assert_eq!(server.asked(), asked, "nothing is read on its own");

    press(cx, window, "cmd-enter");
    settle(cx, window, "the map", |window, _| {
        shows(window, "map-chart")
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "map-points-text"),
            "1,000 of 1,200 points · 15 nearest each"
        );
        assert_eq!(
            label(window, "map-without"),
            "12 points have no default vector"
        );
        assert!(label(window, "map-times").starts_with("read "));
        assert!(label(window, "map-times").contains(" · placed "));
        assert!(!shows(window, "map-lowered"));
        assert_eq!(label(window, "map-chart"), "1,000 points of products");
        assert_eq!(label(window, "status-session"), "Connected");
        assert_eq!(window.find("cancel").disabled(), Some(true));
        assert_ne!(window.find("run").disabled(), Some(true));
        let chart = chart(window, cx);
        let chart = chart.read(cx);
        assert_eq!(chart.map().places.len(), 1_000);
        assert_eq!(chart.legend(), &Legend::One);
        assert!(chart.inks().iter().all(|ink| *ink == Ink::One));
        assert_eq!(
            chart.keys(),
            ["n", "name", "rank"],
            "Color by lists the keys read"
        );
    });
    let seen = server.seen();
    let of_map: Vec<&Seen> = seen[asked..].iter().collect();
    let connection = of_map[0].connection;
    assert_ne!(connection, data_connection, "a connection of its own");
    assert!(of_map.iter().all(|seen| seen.connection == connection));
    let paths: Vec<String> = of_map
        .iter()
        .map(|seen| format!("{} {}", seen.method, seen.path))
        .collect();
    assert_eq!(
        paths[..4],
        [
            "GET /",
            "GET /collections",
            "GET /collections/products",
            "POST /collections/products/points/search/matrix/offsets"
        ],
        "the connection opens as Data's does, then the collection, then the matrix"
    );
    assert_eq!(paths.len(), 7, "{paths:?}");
    let matrix = &server.matrices()[0];
    assert_eq!(matrix, &json!({ "sample": 1000, "limit": 15 }));
    let payloads: Vec<Json> = of_map
        .iter()
        .filter(|seen| seen.path.ends_with("/points/scroll"))
        .map(|seen| seen.json())
        .collect();
    assert_eq!(payloads.len(), 1);
    assert_eq!(
        payloads[0]["filter"]["must"][0]["has_id"]
            .as_array()
            .unwrap()
            .len(),
        1_000
    );
    assert_eq!(payloads[0]["with_vector"], json!(false));

    // Run again: the same connection, nothing opened.
    press(cx, window, "cmd-enter");
    settle(cx, window, "the second map", |_, _| {
        server.matrices().len() == 2
    })
    .await;
    settle(cx, window, "the map", |window, _| {
        shows(window, "map-chart")
    })
    .await;
    assert!(
        server.seen()[asked..]
            .iter()
            .all(|seen| seen.connection == connection)
    );
    assert_eq!(
        server.seen().iter().filter(|seen| seen.path == "/").count(),
        3,
        "the tree, Data, and Visualize each connected once"
    );
}

/// A dot says its id under the pointer; a click opens the panel on its point, from the payload read
/// with the map. Vectors reads as in Data.
#[gpui_kit::test]
async fn a_dot_shows_its_point_from_what_was_read(cx: &mut TestAppContext) {
    let server = Server::with(30, |_| {});
    let window = products(cx, &server).await;
    drawn(cx, window).await;
    let (at, ix, id) = check(cx, window, |window, cx| {
        assert!(!panel_open(window, cx));
        let chart = chart(window, cx);
        let chart = chart.read(cx);
        let at = chart.dot_position(7).unwrap();
        let ix = chart.dot_at(at).unwrap();
        (at, ix, chart.map().ids()[ix].to_string())
    });
    let asked = server.asked();
    let mut events = VisualTestContext::from_window(window, cx);
    events.simulate_mouse_move(at, None, Modifiers::none());
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "map-tip"), format!("Point {id}"));
        assert_eq!(chart(window, cx).read(cx).hovered(), Some(ix));
    });
    let mut events = VisualTestContext::from_window(window, cx);
    events.simulate_click(at, Modifiers::none());
    settle(cx, window, "the point", |window, cx| {
        panel_text(window, cx).contains("\"name\"")
    })
    .await;
    act(cx, window, |window, cx| {
        assert!(panel_open(window, cx), "the click opens the panel");
        assert_eq!(chart(window, cx).read(cx).picked(), Some(ix));
        assert!(label(window, "value-head").starts_with(&format!("Point {id} ")));
        assert_eq!(
            panel_text(window, cx),
            format!("{{\n  \"n\": {id},\n  \"name\": \"p{id}\"{}\n}}", rank(&id))
        );
    });
    pause(cx).await;
    assert_eq!(server.asked(), asked, "the payload came with the map");

    click(cx, window, "point-view-vectors");
    label_starting(
        cx,
        window,
        ("point-vector", 0usize),
        "default 2 · Cosine\n[0.5, 0.25]",
    )
    .await;
    let reads: Vec<String> = server.seen()[asked..]
        .iter()
        .map(|seen| format!("{} {}", seen.method, seen.path))
        .filter(|path| path.contains("/points/"))
        .collect();
    assert_eq!(reads, [format!("GET /collections/products/points/{id}")]);

    // Data and back: the panel follows the part in front.
    click(cx, window, "page-data");
    click(cx, window, "page-visualize");
    settle(cx, window, "the point again", |window, _| {
        label(window, "value-head").starts_with(&format!("Point {id} "))
    })
    .await;

    // A click away from the dots: nothing picked, the panel empty.
    let away = check(cx, window, |window, _| {
        let bounds = window.find("map-chart").bounds();
        bounds.origin + point(px(4.), bounds.size.height - px(4.))
    });
    let mut events = VisualTestContext::from_window(window, cx);
    events.simulate_click(away, Modifiers::none());
    act(cx, window, |window, cx| {
        assert_eq!(chart(window, cx).read(cx).picked(), None);
        assert!(
            main_window(window, cx)
                .read(cx)
                .value_panel()
                .read(cx)
                .is_empty()
        );
    });
}

/// With no dot picked the open panel asks for a point: there is no cell or row on the map.
#[gpui_kit::test]
async fn the_empty_panel_asks_for_what_the_page_has(cx: &mut TestAppContext) {
    let server = Server::with(30, |_| {});
    let window = products(cx, &server).await;
    act(cx, window, |window, cx| {
        window.click("value-panel-button", cx)
    });
    let of_grid = "Select a cell or a row to see its value.\nA row picked on its number shows as \
                   JSON. Several rows show no value.";
    label_starting(cx, window, "value-select", of_grid).await;
    drawn(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "value-select"),
            "Select a point to see its values."
        );
    });
    click(cx, window, "page-data");
    label_starting(cx, window, "value-select", of_grid).await;
}

/// The fake's `rank` of an even id, as the payload writes it.
fn rank(id: &str) -> String {
    let id: u64 = id.parse().unwrap();
    if id.is_multiple_of(2) {
        format!(",\n  \"rank\": {}", id / 1000)
    } else {
        String::new()
    }
}

/// Color by colors the dots again from the payloads in memory: text by its eight values with most
/// points, the rest Other; a number along the gradient.
#[gpui_kit::test]
async fn color_by_colors_again_without_a_read(cx: &mut TestAppContext) {
    let server = Server::with(1200, |data| {
        data.rank = |id| (id % 2 == 0).then_some(id % 7);
    });
    let window = products(cx, &server).await;
    drawn(cx, window).await;
    let asked = server.asked();
    choose(cx, window, "map-color-by", Item::At("map-color-item", 1));
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "map-color-by"), "name");
        assert_eq!(
            view(window, cx).read(cx).map_choices().color_by.as_deref(),
            Some("name")
        );
        let chart = chart(window, cx);
        let Legend::Values {
            values,
            other,
            missing,
        } = chart.read(cx).legend().clone()
        else {
            panic!("by value");
        };
        assert_eq!(values.len(), 8);
        assert_eq!((other, missing), (992, 0));
        assert_eq!(label(window, "map-legend-other"), "Other 992");
        assert!(shows(window, "map-legend-7"));
        assert!(!shows(window, "map-legend-missing"));
    });

    choose(cx, window, "map-color-by", Item::At("map-color-item", 2));
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "map-color-by"), "rank");
        assert_eq!(
            chart(window, cx).read(cx).legend(),
            &Legend::Numbers {
                least: 0.,
                most: 6.,
                missing: 500
            }
        );
        assert_eq!(label(window, "map-legend-key"), "rank");
        assert_eq!(label(window, "map-legend-least"), "0");
        assert_eq!(label(window, "map-legend-most"), "6");
        assert_eq!(label(window, "map-legend-missing"), "no rank 500");
        assert!(shows(window, "map-legend-gradient"));
    });

    choose(cx, window, "map-color-by", Item::Named("map-color-none"));
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "map-color-by"), "None");
        assert!(!shows(window, "map-legend-key"));
        assert_eq!(chart(window, cx).read(cx).legend(), &Legend::One);
    });
    pause(cx).await;
    assert_eq!(server.asked(), asked, "Color by reads nothing");
}

fn workspace(dir: &Path) -> Workspaces {
    Workspaces::open(Some(dir.join("workspace")))
}

/// Points and Vector take the next Run; the tab comes back with its part and its three choices, and
/// waits for Run.
#[gpui_kit::test]
async fn the_choices_wait_for_run_and_come_back_with_the_tab(cx: &mut TestAppContext) {
    let server = Server::with(3_000, |data| {
        data.vectors = json!({
            "text": { "size": 4, "distance": "Dot" },
            "image": { "size": 2, "distance": "Euclid" }
        });
    });
    let dir = empty_dir();
    let saved = store(&[("vectors", &server.url())]);
    start(cx, &saved, Some(workspace(&dir)));
    let window = open_window(cx);
    opened(cx, window).await;
    drawn(cx, window).await;
    assert_eq!(
        server.matrices()[0]["using"],
        json!("text"),
        "the first vector"
    );
    let asked = server.asked();
    choose(cx, window, "map-points", Item::At("map-points-item", 500));
    choose(cx, window, "map-vector", Item::At("map-vector-item", 1));
    choose(cx, window, "map-color-by", Item::At("map-color-item", 0));
    act(cx, window, |window, _| {
        assert_eq!(label(window, "map-points"), "500");
        assert_eq!(label(window, "map-vector"), "image");
        assert_eq!(label(window, "map-color-by"), "n");
        assert_eq!(
            label(window, "map-points-text"),
            "1,000 of 3,000 points · 15 nearest each",
            "the map stays as it was read"
        );
    });
    pause(cx).await;
    assert_eq!(server.asked(), asked, "nothing is read before Run");
    press(cx, window, "cmd-enter");
    settle(cx, window, "the second map", |_, _| {
        server.matrices().len() == 2
    })
    .await;
    assert_eq!(
        server.matrices()[1],
        json!({ "sample": 500, "limit": 15, "using": "image" })
    );
    settle(cx, window, "the map", |window, _| {
        shows(window, "map-chart") && label(window, "map-points-text").starts_with("500 ")
    })
    .await;

    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        cx.set_global(workspace(&dir));
    });
    let asked = server.asked();
    let window = open_window(cx);
    settle(cx, window, "the tree", |window, _| {
        window.try_find(row(0)).is_some() && shows(window, "map-not-drawn")
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["products"]);
        assert_eq!(
            label(window, "map-not-drawn"),
            "products is not drawn yet.\nRun draws up to 500 points. Points with near vectors \
             land near each other."
        );
        let choices = view(window, cx).read(cx).map_choices().clone();
        assert_eq!(choices.points, 500);
        assert_eq!(choices.vector.as_deref(), Some("image"));
        assert_eq!(choices.color_by.as_deref(), Some("n"));
        assert_eq!(label(window, "map-points"), "500");
        assert_eq!(label(window, "map-color-by"), "n");
    });
    pause(cx).await;
    assert_eq!(
        server.asked(),
        asked,
        "a tab reopened on Visualize reads nothing"
    );
}

/// What a Run that draws nothing says, in place of the map.
#[gpui_kit::test]
async fn a_run_that_draws_nothing_says_why(cx: &mut TestAppContext) {
    let few = Server::with(5, |_| {});
    let window = products(cx, &few).await;
    drawn_or(cx, window, "map-too-few").await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "map-too-few"),
            "Only 5 points of products have the default vector.\nVisualize needs at least 10."
        );
        assert!(matches!(
            view(window, cx).read(cx).map_stop(),
            Some(MapStop::TooFew {
                found: 5,
                filtered: false,
                ..
            })
        ));
    });
    act(cx, window, |window, _| window.remove_window());

    let old = Server::of_version(1200, "1.11.2", |_| {});
    let window = products(cx, &old).await;
    drawn_or(cx, window, "map-old-server").await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "map-old-server"),
            "Visualize needs Qdrant 1.12 or later.\nvectors runs Qdrant 1.11.2. Data and Similar \
             Points still work."
        );
        assert!(!shows(window, "map-run"));
    });
    assert!(old.matrices().is_empty(), "an old server is asked nothing");
    act(cx, window, |window, _| window.remove_window());

    let bare = Server::with(1200, |data| data.vectors = json!({}));
    let window = products(cx, &bare).await;
    drawn_or(cx, window, "map-no-vectors").await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "map-no-vectors"),
            "products has no vectors to draw.\nIts points have a payload only."
        );
    });
    assert!(bare.matrices().is_empty());
    act(cx, window, |window, _| window.remove_window());

    let strict = Server::with(1200, |data| data.max_limit = Some(100));
    let window = products(cx, &strict).await;
    drawn_or(cx, window, "map-limit").await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "map-limit"),
            "products allows 100 points a request, too few to place 10 points with their 15 \
             nearest."
        );
    });
    assert!(strict.matrices().is_empty());
    act(cx, window, |window, _| window.remove_window());

    let lowered = Server::with(1200, |data| data.max_limit = Some(4_500));
    let window = products(cx, &lowered).await;
    drawn(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "map-points-text"),
            "300 of 1,200 points · 15 nearest each"
        );
        assert_eq!(
            label(window, "map-lowered"),
            "Lowered from 1,000 to 300 points: products allows 4,500 a request"
        );
        assert!(!shows(window, "map-without"), "no point without the vector");
    });
    assert_eq!(lowered.matrices()[0]["sample"], json!(300));
}

/// Run on Visualize, then wait for `id` in place of the map.
async fn drawn_or(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    click(cx, window, "page-visualize");
    press(cx, window, "cmd-enter");
    settle(cx, window, id, |window, _| shows(window, id)).await;
}

/// `⌘.` stops a Run; a cancel or a failure keeps the map shown, and the next Run replaces it.
/// A filter changed on Visualize reads Data again, not the map.
#[gpui_kit::test]
async fn cancel_and_failures_keep_the_map_and_a_filter_waits_for_run(cx: &mut TestAppContext) {
    let server = Server::with(1200, |_| {});
    let window = products(cx, &server).await;
    server.set(HANGS);
    click(cx, window, "page-visualize");
    press(cx, window, "cmd-enter");
    settle(cx, window, "the read", |window, _| {
        shows(window, "map-working")
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "map-working"),
            "Reading 1,000 points…\nThe server finds the 15 nearest points of each one."
        );
        assert_ne!(window.find("cancel").disabled(), Some(true));
        assert_eq!(window.find("run").disabled(), Some(true));
    });
    press(cx, window, "cmd-.");
    settle(cx, window, "the cancel", |window, _| {
        shows(window, "map-cancelled")
    })
    .await;
    act(cx, window, |window, _| {
        assert!(label(window, "map-cancelled").starts_with("Cancelled after "));
        assert!(shows(window, "map-run"));
    });

    server.set(ANSWERS);
    press(cx, window, "cmd-enter");
    settle(cx, window, "the map", |window, _| {
        shows(window, "map-chart")
    })
    .await;
    server.set(FAILS);
    press(cx, window, "cmd-enter");
    settle(cx, window, "the failure", |window, _| {
        shows(window, "map-problem")
    })
    .await;
    act(cx, window, |window, cx| {
        assert!(label(window, "map-problem").contains("out of memory"));
        assert!(shows(window, "map-chart"), "the map stays");
        assert!(view(window, cx).read(cx).map_stop().is_none());
    });
    server.set(HANGS);
    press(cx, window, "cmd-enter");
    settle(cx, window, "the read", |window, _| {
        shows(window, "map-working")
    })
    .await;
    press(cx, window, "cmd-.");
    settle(cx, window, "the map", |window, _| {
        shows(window, "map-chart")
    })
    .await;
    act(cx, window, |window, _| {
        assert!(label(window, "map-problem").starts_with("Cancelled after "));
        assert!(label(window, "map-problem").ends_with("The map shows the points placed before."));
    });

    server.set(ANSWERS);
    let matrices = server.matrices().len();
    let scrolls = |server: &Server| {
        server
            .seen()
            .iter()
            .filter(|seen| {
                seen.path.ends_with("/points/scroll")
                    && !seen.json()["filter"]["must"][0]["has_id"].is_array()
            })
            .count()
    };
    let reads = scrolls(&server);
    add_condition(cx, window, "rank", "1").await;
    settle(cx, window, "Data read again", |_, _| {
        scrolls(&server) == reads + 1
    })
    .await;
    pause(cx).await;
    assert_eq!(server.matrices().len(), matrices, "the map waits for Run");
    act(cx, window, |window, _| assert!(shows(window, "map-chart")));
    press(cx, window, "cmd-enter");
    settle(cx, window, "the map with the filter", |_, _| {
        server.matrices().len() == matrices + 1
    })
    .await;
    let filter = &server.matrices()[matrices]["filter"];
    assert_eq!(filter["must"][0]["key"], json!("rank"), "{filter}");
}

/// Ctrl + wheel and a pinch zoom around the pointer, the wheel and a drag move, Fit brings
/// everything back; the dots keep their size.
#[gpui_kit::test]
async fn the_map_zooms_around_the_pointer_and_fits(cx: &mut TestAppContext) {
    let server = Server::with(200, |_| {});
    let window = products(cx, &server).await;
    drawn(cx, window).await;
    let (fit, at, dot) = check(cx, window, |window, cx| {
        let chart = chart(window, cx);
        let chart = chart.read(cx);
        (chart.view(), chart.dot_position(3).unwrap(), 3)
    });
    let wheel = |cx: &mut TestAppContext, at: Point<gpui_kit::Pixels>, by: f32, control: bool| {
        check(cx, window, |window, cx| {
            let event = ScrollEvent {
                position: at,
                delta: ScrollDelta::Pixels(point(px(0.), px(by))),
                modifiers: Modifiers {
                    control,
                    ..Default::default()
                },
                ..Default::default()
            };
            window.dispatch_event(event.to_platform_input(), cx);
            window.render_frame(cx);
        });
    };
    let near = |a: f32, b: f32, by: f32| (a - b).abs() <= by;
    let position = |cx: &mut TestAppContext| {
        check(cx, window, |window, cx| {
            chart(window, cx).read(cx).dot_position(dot).unwrap()
        })
    };

    wheel(cx, at, 100., true);
    let zoomed = check(cx, window, |window, cx| chart(window, cx).read(cx).view());
    assert!(
        near(zoomed.zoom, fit.zoom * (100f32 * 0.005).exp(), 1e-3),
        "{zoomed:?}"
    );
    let kept = position(cx);
    assert!(
        near(f32::from(kept.x), f32::from(at.x), 0.5)
            && near(f32::from(kept.y), f32::from(at.y), 0.5)
    );

    // A pinch goes where the pointer is, and the last input was a key.
    VisualTestContext::from_window(window, cx).simulate_mouse_move(at, None, Modifiers::none());
    check(cx, window, |window, cx| {
        let event = PinchEvent {
            position: at,
            delta: 0.5,
            ..Default::default()
        };
        window.dispatch_event(event.to_platform_input(), cx);
        window.render_frame(cx);
    });
    let pinched = check(cx, window, |window, cx| chart(window, cx).read(cx).view());
    assert!(
        near(pinched.zoom, zoomed.zoom * 1.5, 1e-3),
        "{pinched:?} after {zoomed:?}"
    );
    let kept = position(cx);
    assert!(near(f32::from(kept.x), f32::from(at.x), 0.5));

    wheel(cx, at, 1e6, true);
    let most = check(cx, window, |window, cx| chart(window, cx).read(cx).view());
    assert!(near(most.zoom, fit.zoom * 40., 1e-2), "{most:?}");

    wheel(cx, at, -30., false);
    let moved = position(cx);
    assert!(
        near(f32::from(moved.y), f32::from(at.y) - 30., 0.5),
        "the wheel moves the map"
    );
    let zoom = check(cx, window, |window, cx| {
        chart(window, cx).read(cx).view().zoom
    });
    assert_eq!(zoom, most.zoom);

    let start = position(cx);
    act(cx, window, |window, cx| {
        window.drag(start, start + point(px(40.), px(10.)), cx);
        window.render_frame(cx);
    });
    let dragged = position(cx);
    assert!(near(f32::from(dragged.x), f32::from(start.x) + 40., 0.5));
    assert!(
        check(cx, window, |window, cx| chart(window, cx)
            .read(cx)
            .picked()
            .is_none()),
        "a drag picks nothing"
    );

    click(cx, window, "map-fit");
    let back = check(cx, window, |window, cx| chart(window, cx).read(cx).view());
    assert_eq!(back, fit);
}

/// Add Condition, `key` chosen from the list, then `value` and `↵`.
async fn add_condition(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str, value: &str) {
    click(cx, window, "points-add-condition");
    settle(cx, window, "the box", |window, _| {
        shows(window, "point-filter-box")
    })
    .await;
    act(cx, window, |window, cx| type_text(window, key, cx));
    settle(cx, window, "the keys", |window, _| {
        shows(window, "point-filter-keys")
    })
    .await;
    press(cx, window, "enter");
    settle(cx, window, "the value", |window, _| {
        shows(window, "point-filter-value-0")
    })
    .await;
    act(cx, window, |window, cx| type_text(window, value, cx));
    press(cx, window, "enter");
}

/// Disconnect closes Visualize's connection with the others and keeps the map; Run asks first.
/// Closing the tab closes it too.
#[gpui_kit::test]
async fn disconnect_and_closing_the_tab_close_the_map_connection(cx: &mut TestAppContext) {
    let server = Server::with(200, |_| {});
    let window = products(cx, &server).await;
    drawn(cx, window).await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-disconnect", cx);
    });
    settle(cx, window, "the three connections closed", |_, _| {
        server.fake.closed_by_client() == 3
    })
    .await;
    act(cx, window, |window, cx| {
        assert!(shows(window, "map-chart"), "the map stays");
        assert!(!view(window, cx).read(cx).has_map_connection());
        assert_eq!(label(window, "status-session"), "Not connected");
    });
    let asked = server.asked();
    press(cx, window, "cmd-enter");
    act(cx, window, |window, _| {
        assert_eq!(label(window, "reconnect-title"), "Connect to vectors?");
    });
    assert_eq!(server.asked(), asked);
    click(cx, window, "reconnect");
    settle(cx, window, "the map again", |_, _| {
        server.matrices().len() == 2
    })
    .await;
    settle(cx, window, "the map", |window, _| {
        shows(window, "map-chart") && label(window, "status-session") == "Connected"
    })
    .await;
    // Run on Visualize opened the map's connection alone; Data stays closed until it reads.
    let closed = server.fake.closed_by_client();
    press(cx, window, "cmd-w");
    settle(cx, window, "the map's connection closed", |_, _| {
        server.fake.closed_by_client() == closed + 1
    })
    .await;
    pause(cx).await;
    assert_eq!(server.fake.closed_by_client(), closed + 1);
}

/// With a filter, fewer than 10 points say so, and how to get more.
#[gpui_kit::test]
async fn a_filter_that_leaves_too_few_points_says_so(cx: &mut TestAppContext) {
    let server = Server::with(5, |_| {});
    let window = products(cx, &server).await;
    click(cx, window, "page-visualize");
    add_condition(cx, window, "rank", "1").await;
    press(cx, window, "cmd-enter");
    settle(cx, window, "the answer", |window, _| {
        shows(window, "map-too-few")
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "map-too-few"),
            "5 points match the filter.\nVisualize needs at least 10 to place them. Remove a \
             condition and Run again."
        );
    });
    let filter = &server.matrices()[0]["filter"];
    assert_eq!(filter["must"][0]["key"], json!("rank"), "{filter}");
}

/// A dot is one quad of the scene, not a middle and four strips that each cost as much. The layer
/// the dots paint in shows in no quad.
#[gpui_kit::test]
async fn a_dot_is_one_quad_of_the_scene(cx: &mut TestAppContext) {
    let server = Server::with(1200, |_| {});
    let window = products(cx, &server).await;
    drawn(cx, window).await;
    check(cx, window, |window, _| {
        let side = 2. * DOT * window.scale_factor();
        let dots: Vec<_> = window
            .painted_quads()
            .into_iter()
            .filter(|quad| {
                let size = quad.bounds.size;
                (size.width.as_f32() - side).abs() < 0.5
                    && (size.height.as_f32() - side).abs() < 0.5
                    && quad.corner_radii.top_left.as_f32() > 0.
            })
            .collect();
        assert_eq!(dots.len(), 1000, "one quad for each point placed");
    });
    // Faded dots, lines and rings leave each dot one quad.
    let at = check(cx, window, |window, cx| {
        chart(window, cx).read(cx).dot_position(9).unwrap()
    });
    VisualTestContext::from_window(window, cx).simulate_click(at, Modifiers::none());
    check(cx, window, |window, cx| {
        assert_eq!(chart(window, cx).read(cx).nearest().len(), 15);
        let side = 2. * DOT * window.scale_factor();
        let dots = window
            .painted_quads()
            .into_iter()
            .filter(|quad| {
                let size = quad.bounds.size;
                (size.width.as_f32() - side).abs() < 0.5
                    && (size.height.as_f32() - side).abs() < 0.5
                    && quad.corner_radii.top_left.as_f32() > 0.
            })
            .count();
        assert_eq!(dots, 1000);
    });
}

fn alphas(window: &Window, cx: &App) -> Vec<f32> {
    let chart = chart(window, cx);
    let chart = chart.read(cx);
    (0..chart.map().places.len())
        .map(|ix| chart.alpha(ix))
        .collect()
}

/// A click on a dot draws lines to the nearest the server gave, without a read; the other dots dim;
/// a click away or `Esc` takes it off.
#[gpui_kit::test]
async fn a_picked_dot_shows_its_nearest_and_esc_takes_it_off(cx: &mut TestAppContext) {
    let server = Server::with(30, |_| {});
    let window = products(cx, &server).await;
    drawn(cx, window).await;
    let asked = server.asked();
    let (at, ix, id) = check(cx, window, |window, cx| {
        let chart = chart(window, cx);
        let chart = chart.read(cx);
        assert!(chart.nearest().is_empty());
        let at = chart.dot_position(7).unwrap();
        let ix = chart.dot_at(at).unwrap();
        (at, ix, chart.map().ids()[ix].to_string())
    });
    VisualTestContext::from_window(window, cx).simulate_click(at, Modifiers::none());
    act(cx, window, |window, cx| {
        let chart = chart(window, cx);
        let chart = chart.read(cx);
        assert_eq!(chart.picked(), Some(ix));
        let nearest = chart.nearest().to_vec();
        assert_eq!(nearest.len(), 15, "the 15 the server gave");
        assert_eq!(
            nearest,
            qd_desktop::point_map::nearest(&chart.map().neighbours, ix)
        );
        assert!(!nearest.contains(&ix));
        let mut distinct = nearest.clone();
        distinct.sort();
        distinct.dedup();
        assert_eq!(distinct.len(), 15);
        let alphas = alphas(window, cx);
        assert_eq!(alphas[ix], 1.);
        assert!(nearest.iter().all(|near| alphas[*near] == 1.));
        let far = (0..30).filter(|other| *other != ix && !nearest.contains(other));
        assert!(far.into_iter().all(|other| alphas[other] == 0.35));
        assert_eq!(label(window, "map-tip"), format!("Point {id} · 15 nearest"));
    });
    // The pointer off the dots: the picked dot keeps its line.
    let away = check(cx, window, |window, _| {
        let bounds = window.find("map-chart").bounds();
        bounds.origin + point(px(4.), bounds.size.height - px(4.))
    });
    VisualTestContext::from_window(window, cx).simulate_mouse_move(away, None, Modifiers::none());
    act(cx, window, |window, _| {
        assert_eq!(label(window, "map-tip"), format!("Point {id} · 15 nearest"));
    });
    press(cx, window, "escape");
    act(cx, window, |window, cx| {
        let chart = chart(window, cx);
        assert_eq!(chart.read(cx).picked(), None);
        assert!(chart.read(cx).nearest().is_empty());
        assert!(alphas(window, cx).iter().all(|alpha| *alpha == 1.));
        assert!(!shows(window, "map-tip"));
        assert!(
            main_window(window, cx)
                .read(cx)
                .value_panel()
                .read(cx)
                .is_empty()
        );
    });
    pause(cx).await;
    assert_eq!(server.asked(), asked, "the nearest came with the map");
}

/// With 12 points the server gives each 11, and the tip says so.
#[gpui_kit::test]
async fn a_dot_of_a_small_map_has_fewer_nearest(cx: &mut TestAppContext) {
    let server = Server::with(12, |_| {});
    let window = products(cx, &server).await;
    drawn(cx, window).await;
    let at = check(cx, window, |window, cx| {
        chart(window, cx).read(cx).dot_position(0).unwrap()
    });
    VisualTestContext::from_window(window, cx).simulate_click(at, Modifiers::none());
    act(cx, window, |window, cx| {
        let chart = chart(window, cx);
        assert_eq!(chart.read(cx).nearest().len(), 11);
        assert!(label(window, "map-tip").ends_with(" · 11 nearest"));
    });
}

/// A click on a value, Other or the points without the key fades the other groups; a second click
/// shows them all; the gradient of a number takes no click.
#[gpui_kit::test]
async fn a_group_of_the_legend_fades_the_others(cx: &mut TestAppContext) {
    let server = Server::with(1200, |data| {
        data.rank = |id| (id % 2 == 0).then_some(id % 7);
    });
    let window = products(cx, &server).await;
    drawn(cx, window).await;
    let asked = server.asked();
    choose(cx, window, "map-color-by", Item::At("map-color-item", 1));
    click(cx, window, "map-legend-2");
    act(cx, window, |window, cx| {
        let chart = chart(window, cx);
        assert_eq!(chart.read(cx).focused(), Some(Group::Value(2)));
        let inks = chart.read(cx).inks().to_vec();
        let alphas = alphas(window, cx);
        for (ink, alpha) in inks.iter().zip(&alphas) {
            let expected = if *ink == Ink::Value(2) { 1. } else { 0.14 };
            assert_eq!(*alpha, expected, "{ink:?}");
        }
        assert_eq!(alphas.iter().filter(|alpha| **alpha == 1.).count(), 1);
    });
    click(cx, window, "map-legend-other");
    act(cx, window, |window, cx| {
        assert_eq!(chart(window, cx).read(cx).focused(), Some(Group::Other));
        let lit = alphas(window, cx)
            .iter()
            .filter(|alpha| **alpha == 1.)
            .count();
        assert_eq!(lit, 992);
    });
    click(cx, window, "map-legend-other");
    act(cx, window, |window, cx| {
        assert_eq!(chart(window, cx).read(cx).focused(), None);
        assert!(alphas(window, cx).iter().all(|alpha| *alpha == 1.));
    });

    click(cx, window, "map-legend-0");
    choose(cx, window, "map-color-by", Item::At("map-color-item", 2));
    act(cx, window, |window, cx| {
        assert_eq!(
            chart(window, cx).read(cx).focused(),
            None,
            "another key has other groups"
        );
    });
    for id in [
        "map-legend-key",
        "map-legend-least",
        "map-legend-gradient",
        "map-legend-most",
        "map-legend-missing",
    ] {
        click(cx, window, id);
        act(cx, window, |window, cx| {
            assert_eq!(chart(window, cx).read(cx).focused(), None, "{id}");
            assert!(alphas(window, cx).iter().all(|alpha| *alpha == 1.));
        });
    }
    pause(cx).await;
    assert_eq!(server.asked(), asked, "the legend reads nothing");
}

/// `⌘F` finds in the id and the payload's text and numbers, in any case; `↵` opens the next dot
/// found in the panel; `Esc` closes the field and keeps its text. `⌘F` in Data is still the grid's.
#[gpui_kit::test]
async fn find_lights_the_dots_and_enter_opens_the_next(cx: &mut TestAppContext) {
    let server = Server::with(30, |_| {});
    let window = products(cx, &server).await;
    drawn(cx, window).await;
    let asked = server.asked();
    press(cx, window, "cmd-f");
    act(cx, window, |window, cx| {
        assert!(shows(window, "map-find-input"));
        assert!(
            !shows(window, "map-legend"),
            "the field takes the legend's place"
        );
        assert!(!shows(window, "map-find-count"), "nothing to count yet");
        assert!(alphas(window, cx).iter().all(|alpha| *alpha == 1.));
        type_text(window, "P1", cx);
    });
    let ids_of = |window: &Window, cx: &App, found: &[usize]| -> Vec<String> {
        let chart = chart(window, cx);
        let ids = chart.read(cx).map().ids().to_vec();
        found.iter().map(|ix| ids[*ix].to_string()).collect()
    };
    let found = check(cx, window, |window, cx| {
        let found = chart(window, cx).read(cx).found().to_vec();
        let mut ids = ids_of(window, cx, &found);
        ids.sort();
        let mut wanted: Vec<String> = [1, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19]
            .iter()
            .map(u64::to_string)
            .collect();
        wanted.sort();
        assert_eq!(ids, wanted, "p1 and p10 to p19, in any case");
        assert_eq!(label(window, "map-find-count"), "11 of 30");
        let alphas = alphas(window, cx);
        for (ix, alpha) in alphas.iter().enumerate() {
            let expected = if found.contains(&ix) { 1. } else { 0.14 };
            assert_eq!(*alpha, expected);
        }
        found
    });
    press(cx, window, "enter");
    settle(cx, window, "the first found", |window, cx| {
        panel_open(window, cx) && chart(window, cx).read(cx).picked() == Some(found[0])
    })
    .await;
    let first = check(cx, window, |window, cx| {
        ids_of(window, cx, &found[..1]).remove(0)
    });
    act(cx, window, |window, _| {
        assert!(label(window, "value-head").starts_with(&format!("Point {first} ")));
    });
    press(cx, window, "enter");
    act(cx, window, |window, cx| {
        assert_eq!(chart(window, cx).read(cx).picked(), Some(found[1]));
    });
    press(cx, window, "shift-enter");
    press(cx, window, "shift-enter");
    act(cx, window, |window, cx| {
        assert_eq!(
            chart(window, cx).read(cx).picked(),
            Some(found[10]),
            "back past the first"
        );
    });
    press(cx, window, "cmd-g");
    act(cx, window, |window, cx| {
        assert_eq!(chart(window, cx).read(cx).picked(), Some(found[0]));
    });

    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "zzz", cx);
    });
    act(cx, window, |window, cx| {
        assert!(chart(window, cx).read(cx).found().is_empty());
        assert_eq!(label(window, "map-find-count"), "0 of 30");
        let picked = chart(window, cx).read(cx).picked().unwrap();
        let alphas = alphas(window, cx);
        assert!(
            alphas
                .iter()
                .enumerate()
                .all(|(ix, alpha)| ix == picked || *alpha == 0.14)
        );
    });
    press(cx, window, "enter");
    act(cx, window, |window, cx| {
        assert_eq!(
            chart(window, cx).read(cx).picked(),
            Some(found[0]),
            "nothing to go to"
        );
    });

    press(cx, window, "escape");
    act(cx, window, |window, cx| {
        assert!(!shows(window, "map-find-input"));
        assert!(!chart(window, cx).read(cx).is_finding());
        assert!(chart(window, cx).read(cx).found().is_empty());
        assert!(
            chart(window, cx).read(cx).picked().is_some(),
            "Esc in the field closes only the field"
        );
    });
    press(cx, window, "cmd-f");
    act(cx, window, |window, cx| {
        assert_eq!(
            chart(window, cx).read(cx).find_text(cx).as_deref(),
            Some("zzz")
        );
        type_text(window, "p2", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            chart(window, cx).read(cx).find_text(cx).as_deref(),
            Some("p2"),
            "the text came back selected"
        );
        assert_eq!(label(window, "map-find-count"), "11 of 30");
    });
    press(cx, window, "escape");

    click(cx, window, "page-data");
    press(cx, window, "cmd-f");
    act(cx, window, |window, _| {
        assert!(shows(window, "result-find-input"), "Data finds in its grid");
        assert!(!shows(window, "map-find-input"));
    });
    pause(cx).await;
    assert_eq!(server.asked(), asked, "Find reads nothing");
}

/// `−`, `+` and `⌘+` `⌘−` step the zoom around the middle, from 50% to 4,000% of the fit; `⌘0` and
/// Fit bring everything back.
#[gpui_kit::test]
async fn zoom_buttons_and_keys_step_around_the_middle(cx: &mut TestAppContext) {
    let server = Server::with(200, |_| {});
    let window = products(cx, &server).await;
    drawn(cx, window).await;
    let fit = check(cx, window, |window, cx| {
        assert_eq!(label(window, "map-zoom"), "100%");
        chart(window, cx).read(cx).view()
    });
    let percent = |cx: &mut TestAppContext| {
        check(cx, window, |window, cx| {
            let chart = chart(window, cx);
            let chart = chart.read(cx);
            assert_eq!(chart.view().middle, fit.middle, "around the middle");
            assert_eq!(
                label(window, "map-zoom"),
                format!("{}%", chart.zoom_percent())
            );
            chart.zoom_percent()
        })
    };
    press(cx, window, "cmd-=");
    assert_eq!(percent(cx), 125);
    press(cx, window, "cmd-+");
    assert_eq!(percent(cx), 150);
    click(cx, window, "map-zoom-in");
    assert_eq!(percent(cx), 200);
    press(cx, window, "cmd--");
    assert_eq!(percent(cx), 150);
    for _ in 0..6 {
        click(cx, window, "map-zoom-out");
    }
    assert_eq!(percent(cx), 50, "no farther than half");
    for _ in 0..20 {
        press(cx, window, "cmd-=");
    }
    assert_eq!(percent(cx), 4000, "no closer than forty times");
    press(cx, window, "cmd-0");
    let back = check(cx, window, |window, cx| chart(window, cx).read(cx).view());
    assert_eq!(back, fit);
    click(cx, window, "map-zoom-in");
    click(cx, window, "map-fit");
    let back = check(cx, window, |window, cx| chart(window, cx).read(cx).view());
    assert_eq!(back, fit);
    act(cx, window, |window, _| {
        assert!(
            !shows(window, "map-points-fit"),
            "Fit is over the map, not in the footer"
        );
    });
}

/// While the core places, the dots show where they are, Fit, colored once the payloads came; they
/// take no click; Cancel drops them and the old map stays. The matrix hangs and the stage comes
/// from the test: a placing in a test build ends between two frames.
#[gpui_kit::test]
async fn the_dots_move_while_placed_and_cancel_keeps_the_old_map(cx: &mut TestAppContext) {
    let server = Server::with(1200, |data| {
        data.rank = |id| (id % 2 == 0).then_some(id % 7);
    });
    let window = products(cx, &server).await;
    drawn(cx, window).await;
    choose(cx, window, "map-color-by", Item::At("map-color-item", 2));
    server.set(HANGS);
    let matrices = server.matrices().len();
    press(cx, window, "cmd-enter");
    settle(cx, window, "the matrix asked", |_, _| {
        server.matrices().len() == matrices + 1
    })
    .await;
    // The tab follows the stages of the run by now: the one it saw stays until the test's.
    pause(cx).await;
    let places: Arc<[[f32; 2]]> = (0..1000)
        .map(|i| {
            let turn = i as f32 / 1000. * std::f32::consts::TAU;
            [0.5 + 0.4 * turn.cos(), 0.5 + 0.2 * turn.sin()]
        })
        .collect();
    let stage = |percent: u8, payloads: Option<Arc<[String]>>| qd_engine::MapStage::Placing {
        percent,
        places: Some(places.clone()),
        payloads,
    };
    act(cx, window, |window, cx| {
        view(window, cx).update(cx, |view, cx| view.map_stage(stage(30, None), cx));
    });
    act(cx, window, |window, _| {
        assert_eq!(label(window, "map-placing"), "Placing 1,000 points… 30%");
        assert!(!shows(window, "map-working"));
        assert!(!shows(window, "map-chart"));
        assert!(
            !shows(window, "map-legend"),
            "no colors before the payloads"
        );
        assert!(!shows(window, "map-zoom"), "no zoom while placing");
    });
    let payloads: Arc<[String]> = (0..1000)
        .map(|i| format!(r#"{{"n":{i},"rank":{}}}"#, i % 5))
        .collect();
    act(cx, window, |window, cx| {
        view(window, cx).update(cx, |view, cx| {
            view.map_stage(stage(40, Some(payloads.clone())), cx)
        });
    });
    settle(cx, window, "the colors", |window, _| {
        shows(window, "map-legend-gradient")
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "map-placing"), "Placing 1,000 points… 40%");
        assert_eq!(label(window, "map-legend-least"), "0");
        assert_eq!(label(window, "map-legend-most"), "4");
        view(window, cx).update(cx, |view, cx| {
            view.map_stage(stage(50, Some(payloads.clone())), cx)
        });
    });
    choose(cx, window, "map-color-by", Item::Named("map-color-none"));
    act(cx, window, |window, _| {
        assert!(
            !shows(window, "map-legend"),
            "Color by colors the placing too"
        );
    });
    choose(cx, window, "map-color-by", Item::At("map-color-item", 2));
    act(cx, window, |window, _| {
        assert!(shows(window, "map-legend-gradient"))
    });
    let middle = check(cx, window, |window, _| {
        window.find("map-placing").bounds().center()
    });
    VisualTestContext::from_window(window, cx).simulate_click(middle, Modifiers::none());
    act(cx, window, |window, cx| {
        assert!(!panel_open(window, cx), "the dots take no click");
        assert_eq!(chart(window, cx).read(cx).picked(), None);
    });
    press(cx, window, "cmd-.");
    settle(cx, window, "the old map", |window, _| {
        shows(window, "map-chart")
    })
    .await;
    act(cx, window, |window, cx| {
        assert!(!shows(window, "map-placing"));
        assert_eq!(chart(window, cx).read(cx).map().places.len(), 1000);
        assert!(label(window, "map-problem").starts_with("Cancelled after "));
    });
}

/// A Shift + drag round the rectangle `from`–`to`, a corner at each step.
fn lasso(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    from: Point<gpui_kit::Pixels>,
    to: Point<gpui_kit::Pixels>,
) {
    let shift = Modifiers::shift();
    let corners = [point(to.x, from.y), to, point(from.x, to.y)];
    let mut events = VisualTestContext::from_window(window, cx);
    events.simulate_mouse_down(from, MouseButton::Left, shift);
    for corner in corners {
        events.simulate_mouse_move(corner, Some(MouseButton::Left), shift);
    }
    events.simulate_mouse_up(point(from.x, to.y), MouseButton::Left, shift);
}

/// The dots strictly inside the rectangle `from`–`to`, in id order.
fn inside(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    from: Point<gpui_kit::Pixels>,
    to: Point<gpui_kit::Pixels>,
) -> Vec<usize> {
    check(cx, window, |window, cx| {
        let chart = chart(window, cx);
        let chart = chart.read(cx);
        (0..chart.map().places.len())
            .filter(|ix| {
                let at = chart.dot_position(*ix).unwrap();
                at.x > from.x && at.x < to.x && at.y > from.y && at.y < to.y
            })
            .collect()
    })
}

/// A rectangle round dots `ixs`, `by` pixels out.
fn around(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    ixs: &[usize],
    by: f32,
) -> (Point<gpui_kit::Pixels>, Point<gpui_kit::Pixels>) {
    check(cx, window, |window, cx| {
        let chart = chart(window, cx);
        let chart = chart.read(cx);
        let at: Vec<_> = ixs
            .iter()
            .map(|ix| chart.dot_position(*ix).unwrap())
            .collect();
        let least =
            |f: fn(&Point<gpui_kit::Pixels>) -> f32| at.iter().map(f).fold(f32::MAX, f32::min);
        let most =
            |f: fn(&Point<gpui_kit::Pixels>) -> f32| at.iter().map(f).fold(f32::MIN, f32::max);
        let (x, y) = (
            |p: &Point<gpui_kit::Pixels>| f32::from(p.x),
            |p: &Point<gpui_kit::Pixels>| f32::from(p.y),
        );
        (
            point(px(least(x) - by), px(least(y) - by)),
            point(px(most(x) + by), px(most(y) + by)),
        )
    })
}

/// Shift + drag selects what it goes round, a second one adds; a drag still moves the map; Copy IDs
/// copies them with commas; Filter puts `has_id` in the strip as JSON, Data reads them again, and
/// the map waits for Run, which asks only for them.
#[gpui_kit::test]
async fn shift_drag_selects_and_filter_puts_the_ids_in_the_strip(cx: &mut TestAppContext) {
    let server = Server::with(30, |_| {});
    let window = products(cx, &server).await;
    drawn(cx, window).await;
    let (from, to) = around(cx, window, &[3, 4], 4.);
    let first = inside(cx, window, from, to);
    assert!(first.contains(&3) && first.contains(&4));
    lasso(cx, window, from, to);
    act(cx, window, |window, cx| {
        let chart = chart(window, cx);
        assert_eq!(chart.read(cx).selected(), first);
        assert_eq!(chart.read(cx).picked(), None, "a lasso picks nothing");
        assert_eq!(
            label(window, "map-selection"),
            format!("{} selected", first.len())
        );
        let alphas = alphas(window, cx);
        for (ix, alpha) in alphas.iter().enumerate() {
            let expected = if first.contains(&ix) { 1. } else { 0.35 };
            assert_eq!(*alpha, expected);
        }
    });
    let (from, to) = around(cx, window, &[20], 4.);
    let mut both = inside(cx, window, from, to);
    assert!(both.contains(&20));
    both.extend(&first);
    both.sort();
    both.dedup();
    lasso(cx, window, from, to);
    let ids = check(cx, window, |window, cx| {
        let chart = chart(window, cx);
        let chart = chart.read(cx);
        assert_eq!(chart.selected(), both, "a second lasso adds");
        let ids = chart.map().ids().to_vec();
        both.iter()
            .map(|ix| ids[*ix].to_string())
            .collect::<Vec<_>>()
    });

    // A plain drag moves the map and keeps the selection.
    let start = check(cx, window, |window, cx| {
        chart(window, cx).read(cx).dot_position(10).unwrap()
    });
    act(cx, window, |window, cx| {
        window.drag(start, start + point(px(30.), px(0.)), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(chart(window, cx).read(cx).selected(), both);
    });

    click(cx, window, "map-copy-ids");
    assert_eq!(clipboard(cx), ids.join(", "));

    let asked = server.asked();
    let matrices = server.matrices().len();
    click(cx, window, "map-filter-ids");
    let wanted = format!(r#"{{"must":[{{"has_id":[{}]}}]}}"#, ids.join(","));
    act(cx, window, |window, cx| {
        let view = view(window, cx);
        let view = view.read(cx);
        assert!(view.is_json(), "the strip shows JSON");
        assert_eq!(view.json_field().read(cx).value().to_string(), wanted);
        assert!(shows(window, "map-chart"), "the map stays until Run");
    });
    let numbers: Vec<Json> = ids
        .iter()
        .map(|id| json!(id.parse::<u64>().unwrap()))
        .collect();
    let has = |seen: &Seen| seen.json()["filter"]["must"][0]["has_id"] == json!(numbers);
    settle(cx, window, "Data read again", |_, _| {
        server.seen()[asked..]
            .iter()
            .any(|seen| seen.path.ends_with("/points/scroll") && has(seen))
    })
    .await;
    pause(cx).await;
    assert_eq!(server.matrices().len(), matrices, "the map waits for Run");
    press(cx, window, "cmd-enter");
    settle(cx, window, "the map of the selection", |_, _| {
        server.matrices().len() == matrices + 1
    })
    .await;
    assert_eq!(
        server.matrices()[matrices]["filter"]["must"][0]["has_id"],
        json!(numbers)
    );
}

/// Filter keeps the conditions there were, in `must` with the ids.
#[gpui_kit::test]
async fn filter_of_a_selection_keeps_the_conditions_there_were(cx: &mut TestAppContext) {
    let server = Server::with(30, |_| {});
    let window = products(cx, &server).await;
    drawn(cx, window).await;
    add_condition(cx, window, "rank", "0").await;
    pause(cx).await;
    let (from, to) = around(cx, window, &[2], 4.);
    lasso(cx, window, from, to);
    let ids = check(cx, window, |window, cx| {
        let chart = chart(window, cx);
        let chart = chart.read(cx);
        let ids = chart.map().ids().to_vec();
        chart
            .selected()
            .iter()
            .map(|ix| ids[*ix].to_string())
            .collect::<Vec<_>>()
    });
    assert!(!ids.is_empty());
    click(cx, window, "map-filter-ids");
    act(cx, window, |window, cx| {
        let text = view(window, cx)
            .read(cx)
            .json_field()
            .read(cx)
            .value()
            .to_string();
        let json: Json = serde_json::from_str(&text).unwrap();
        let must = json["must"].as_array().unwrap();
        assert_eq!(must.len(), 2, "{text}");
        assert_eq!(must[0]["key"], json!("rank"), "{text}");
        let numbers: Vec<Json> = ids
            .iter()
            .map(|id| json!(id.parse::<u64>().unwrap()))
            .collect();
        assert_eq!(must[1], json!({ "has_id": numbers }));
    });
}

/// `Esc` takes off one thing at a time: the field of Find while it has the focus, then the
/// selection, then the picked dot, then Find. A click away takes the pick and the selection off at
/// once.
#[gpui_kit::test]
async fn esc_takes_off_one_thing_at_a_time(cx: &mut TestAppContext) {
    let server = Server::with(30, |_| {});
    let window = products(cx, &server).await;
    drawn(cx, window).await;
    let at = check(cx, window, |window, cx| {
        chart(window, cx).read(cx).dot_position(5).unwrap()
    });
    VisualTestContext::from_window(window, cx).simulate_click(at, Modifiers::none());
    let (from, to) = around(cx, window, &[12, 13], 4.);
    lasso(cx, window, from, to);
    press(cx, window, "cmd-f");
    act(cx, window, |window, cx| type_text(window, "p2", cx));
    let state = |cx: &mut TestAppContext| {
        check(cx, window, |window, cx| {
            let chart = chart(window, cx);
            let chart = chart.read(cx);
            (
                chart.is_finding(),
                !chart.selected().is_empty(),
                chart.picked().is_some(),
            )
        })
    };
    assert_eq!(state(cx), (true, true, true));
    press(cx, window, "escape");
    assert_eq!(state(cx), (false, true, true), "the field first");
    press(cx, window, "cmd-f");
    act(cx, window, |window, cx| {
        let chart = chart(window, cx);
        assert_eq!(chart.read(cx).found().len(), 11, "p2 and p20 to p29");
    });
    // A drag over the map takes the focus there; Find stays open.
    let start = check(cx, window, |window, _| {
        let bounds = window.find("map-chart").bounds();
        bounds.origin + point(px(4.), bounds.size.height - px(40.))
    });
    act(cx, window, |window, cx| {
        window.drag(start, start + point(px(1.), px(-10.)), cx);
        window.render_frame(cx);
    });
    press(cx, window, "escape");
    assert_eq!(state(cx), (true, false, true), "then the selection");
    press(cx, window, "escape");
    assert_eq!(state(cx), (true, false, false), "then the picked dot");
    press(cx, window, "escape");
    assert_eq!(state(cx), (false, false, false), "then Find");

    // The drag moved the dots.
    let at = check(cx, window, |window, cx| {
        chart(window, cx).read(cx).dot_position(5).unwrap()
    });
    let (from, to) = around(cx, window, &[12, 13], 4.);
    VisualTestContext::from_window(window, cx).simulate_click(at, Modifiers::none());
    lasso(cx, window, from, to);
    assert_eq!(state(cx), (false, true, true));
    let away = check(cx, window, |window, _| {
        let bounds = window.find("map-chart").bounds();
        bounds.origin + point(px(4.), bounds.size.height - px(4.))
    });
    VisualTestContext::from_window(window, cx).simulate_click(away, Modifiers::none());
    assert_eq!(state(cx), (false, false, false), "a click away takes both");
    click(cx, window, "page-data");
    click(cx, window, "page-visualize");
    lasso(cx, window, from, to);
    click(cx, window, "map-clear-selection");
    assert_eq!(state(cx), (false, false, false), "Clear");
}
