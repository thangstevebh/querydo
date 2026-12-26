//! Graph of Visualize, against a server that answers as Qdrant does and records what it is asked.
//! Its matrix is a ring: each point's nearest are the next ones round it, so every point has as
//! many lines, and one part. The core sorts the sample by id: dot 0 is the lowest id, and its
//! nearest are dots 99, 98, …

use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, LazyLock};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ElementId, Entity, Modifiers, MouseButton, Pixels,
    Point, Size, TestAppContext, VisualTestContext, Window, point, px, size,
};
use qd_core::PointId;
use qd_desktop::collection_tab::CollectionView;
use qd_desktop::point_map::{DOT, GRAPH_DOT, Ink};
use qd_desktop::visualize::{MapChart, MapStop};
use qd_desktop::workspace::Workspaces;
use qd_store::{ChartView, DotSize, GraphLabel};
use serde_json::{Value as Json, json};
use tokio::runtime::Runtime;

#[allow(dead_code)]
mod common;
#[allow(dead_code)]
#[path = "../../../crates/qd-driver-qdrant/tests/common/fake.rs"]
mod fake;

use common::*;
use fake::{Data, Fake, Reply, Seen, assert_only_reads};

static SERVERS: LazyLock<Runtime> = LazyLock::new(|| Runtime::new().unwrap());

const ANSWERS: u8 = 0;
/// The matrix never comes.
const HANGS: u8 = 1;

const MATRIX: &str = "/points/search/matrix/offsets";
const SIMILAR: &str = "/points/query";

#[derive(Clone)]
struct Server {
    fake: Arc<Fake>,
    how: Arc<AtomicU8>,
}

impl Server {
    fn with(count: u64) -> Self {
        let how = Arc::new(AtomicU8::new(ANSWERS));
        let asked = how.clone();
        let fake = SERVERS.block_on(Fake::start(move |seen| {
            let data = Data::new(count);
            if asked.load(Ordering::SeqCst) == HANGS && seen.path.ends_with(MATRIX) {
                return Reply::Hang;
            }
            if seen.method == "GET" && seen.path == "/" {
                let body = json!({ "title": "qdrant - vector search engine", "version": "1.20.4" });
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

    /// The paths asked after the first `from`.
    fn paths_after(&self, from: usize) -> Vec<String> {
        self.seen()[from..]
            .iter()
            .map(|seen| format!("{} {}", seen.method, seen.path))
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

/// Visualize in front, then Graph, then Run with `points`, and the graph placed.
async fn graph_drawn(cx: &mut TestAppContext, window: AnyWindowHandle, points: usize) {
    click(cx, window, "page-visualize");
    click(cx, window, "map-view-graph");
    if points != 300 {
        choose(cx, window, "map-points", ("map-points-item", points));
    }
    press(cx, window, "cmd-enter");
    placed(cx, window, "the graph").await;
}

/// The graph shown, its placing ended.
async fn placed(cx: &mut TestAppContext, window: AnyWindowHandle, what: &str) {
    settle(cx, window, what, |window, cx| {
        shows(window, "graph-side")
            && view(window, cx)
                .read(cx)
                .graph_chart()
                .is_some_and(|graph| !graph.read(cx).is_laying())
    })
    .await;
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<gpui_kit::ElementId>) {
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

fn graph(window: &Window, cx: &App) -> Entity<MapChart> {
    view(window, cx)
        .read(cx)
        .graph_chart()
        .expect("a graph")
        .clone()
}

/// A choice of a picker's menu, by the id of its item.
fn choose(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    picker: &'static str,
    item: (&'static str, usize),
) {
    click(cx, window, picker);
    click(cx, window, item);
}

/// A click on dot `ix`, and the panel showing its point with what the graph says of it.
async fn pick(cx: &mut TestAppContext, window: AnyWindowHandle, ix: usize) {
    let at = check(cx, window, |window, cx| {
        graph(window, cx).read(cx).dot_position(ix).unwrap()
    });
    VisualTestContext::from_window(window, cx).simulate_click(at, Modifiers::none());
    settle(cx, window, "the point", |window, cx| {
        graph(window, cx).read(cx).picked() == Some(ix)
            && main_window(window, cx)
                .read(cx)
                .value_panel()
                .read(cx)
                .graph_note()
                .is_some()
            && shows(window, "point-nearest")
    })
    .await;
}

fn id_of(window: &Window, cx: &App, ix: usize) -> String {
    graph(window, cx).read(cx).map().ids()[ix].to_string()
}

fn places(window: &Window, cx: &App) -> Vec<[f32; 2]> {
    graph(window, cx).read(cx).places().to_vec()
}

fn workspace(dir: &Path) -> Workspaces {
    Workspaces::open(Some(dir.join("workspace")))
}

/// Graph waits for Run, then asks the matrix the map asks, of the Points of a graph, and draws one
/// line a pair of near points. Map and Graph each keep their own picture; switching reads nothing.
#[gpui_kit::test]
async fn a_graph_waits_for_run_and_each_view_keeps_its_picture(cx: &mut TestAppContext) {
    let server = Server::with(1200);
    let window = products(cx, &server).await;
    click(cx, window, "page-visualize");
    let asked = server.asked();
    click(cx, window, "map-view-graph");
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "map-not-drawn"),
            "products is not drawn yet.\nRun draws up to 300 points as a graph."
        );
        assert_eq!(label(window, "map-points"), "300");
        assert_eq!(label(window, "map-links"), "5");
        assert_eq!(label(window, "map-label"), "ID");
        assert_eq!(
            window.find("map-label").disabled(),
            Some(true),
            "no keys before a Run"
        );
        assert_eq!(
            view(window, cx).read(cx).map_choices().view,
            ChartView::Graph
        );
    });
    click(cx, window, "map-points");
    act(cx, window, |window, _| {
        for points in [100usize, 300, 500] {
            assert!(window.try_find(("map-points-item", points)).is_some());
        }
        assert!(window.try_find(("map-points-item", 1000usize)).is_none());
    });
    click(cx, window, ("map-points-item", 100usize));
    pause(cx).await;
    assert_eq!(server.asked(), asked, "nothing is read before Run");

    press(cx, window, "cmd-enter");
    placed(cx, window, "the graph").await;
    let matrix = &server.matrices()[0];
    assert_eq!(matrix["sample"], json!(100));
    assert_eq!(matrix["limit"], json!(15), "the 15 nearest, as the map");
    let first = check(cx, window, |window, cx| {
        assert_eq!(
            label(window, "map-points-text"),
            "100 of 1,200 points · 5 nearest each · 500 links"
        );
        let times = label(window, "map-times");
        assert!(
            times.starts_with("read ") && times.contains(" · laid out "),
            "{times}"
        );
        assert_eq!(
            label(window, "graph-hint"),
            "Drag a dot to move it · Ctrl + scroll to zoom"
        );
        assert_eq!(
            label(window, "graph-no-groups"),
            "Choose a key in Color by to list its groups."
        );
        let graph = graph(window, cx);
        let read = graph.read(cx);
        assert_eq!(read.sampled(), 100);
        assert_eq!(read.lines().len(), 500, "5 a point, one a pair");
        assert_eq!(read.parts(), 1);
        assert_eq!(read.label(), Some(&GraphLabel::Id));
        assert_eq!(
            view(window, cx).read(cx).map_chart(),
            None,
            "the map is not drawn by a graph"
        );
        assert_eq!(
            label(window, ("graph-label", 0usize)),
            format!("Point {}", id_of(window, cx, 0))
        );
        graph.entity_id()
    });
    let asked = server.asked();

    click(cx, window, "map-view-map");
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "map-not-drawn"),
            "products is not drawn yet.\nRun draws up to 1,000 points. Points with near vectors \
             land near each other.",
            "the map has none of its own"
        );
        assert!(!shows(window, "graph-side"));
        assert!(window.try_find("map-links").is_none());
        assert!(window.try_find("map-label").is_none());
    });
    click(cx, window, "map-view-graph");
    act(cx, window, |window, cx| {
        assert!(shows(window, "graph-side"));
        assert_eq!(graph(window, cx).entity_id(), first, "the same graph");
    });
    pause(cx).await;
    assert_eq!(server.asked(), asked, "switching reads nothing");

    click(cx, window, "map-view-map");
    press(cx, window, "cmd-enter");
    settle(cx, window, "the map", |window, cx| {
        view(window, cx).read(cx).map_chart().is_some()
            && label(window, "map-points-text").starts_with("1,000 ")
    })
    .await;
    assert_eq!(server.matrices()[1]["sample"], json!(1000));
    click(cx, window, "map-view-graph");
    act(cx, window, |window, cx| {
        assert_eq!(
            graph(window, cx).entity_id(),
            first,
            "a Run of the map keeps the graph"
        );
        assert_eq!(
            label(window, "map-points-text"),
            "100 of 1,200 points · 5 nearest each · 500 links"
        );
    });
}

/// Links each and Tree place the dots again from the lines the server gave, without a read.
#[gpui_kit::test]
async fn links_each_and_tree_place_again_without_the_server(cx: &mut TestAppContext) {
    let server = Server::with(1200);
    let window = products(cx, &server).await;
    graph_drawn(cx, window, 100).await;
    let asked = server.asked();
    choose(cx, window, "map-links", ("map-links-item", 3));
    placed(cx, window, "Links each 3").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "map-links"), "3");
        assert_eq!(graph(window, cx).read(cx).lines().len(), 300);
        assert_eq!(
            label(window, "map-points-text"),
            "100 of 1,200 points · 3 nearest each · 300 links"
        );
        assert_eq!(view(window, cx).read(cx).map_choices().graph.links, 3);
    });
    click(cx, window, "graph-links-tree");
    placed(cx, window, "Tree").await;
    act(cx, window, |window, cx| {
        assert_eq!(
            graph(window, cx).read(cx).lines().len(),
            99,
            "a tree of 100 dots"
        );
        assert_eq!(label(window, "graph-tree-note"), "99 links · 1 part");
        assert!(view(window, cx).read(cx).map_choices().graph.tree);
    });
    click(cx, window, "graph-links-all");
    placed(cx, window, "All").await;
    act(cx, window, |window, cx| {
        assert_eq!(graph(window, cx).read(cx).lines().len(), 300);
        assert!(window.try_find("graph-tree-note").is_none());
        assert!(!view(window, cx).read(cx).map_choices().graph.tree);
    });
    choose(cx, window, "map-links", ("map-links-item", 10));
    placed(cx, window, "Links each 10").await;
    act(cx, window, |window, cx| {
        assert_eq!(graph(window, cx).read(cx).lines().len(), 1000);
    });
    pause(cx).await;
    assert_eq!(server.asked(), asked, "nothing is read again");
}

/// A picked dot's lines are bolder and the dots it joins have rings; the panel lists its nearest
/// with their scores and who names it as near; a row picks its dot. Focus lights the dots a few
/// lines away, and only while a dot is picked.
#[gpui_kit::test]
async fn a_picked_dot_shows_its_nearest_and_focus_lights_its_neighbourhood(
    cx: &mut TestAppContext,
) {
    let server = Server::with(1200);
    let window = products(cx, &server).await;
    graph_drawn(cx, window, 100).await;
    act(cx, window, |window, _| {
        assert_eq!(
            window.find(("graph-focus-step", 1usize)).disabled(),
            Some(true),
            "Focus needs a picked dot"
        );
    });
    let asked = server.asked();
    pick(cx, window, 0).await;
    act(cx, window, |window, cx| {
        let graph = graph(window, cx);
        assert_eq!(graph.read(cx).linked(), [1, 2, 3, 4, 5, 95, 96, 97, 98, 99]);
        assert_eq!(label(window, "point-nearest"), "Its 5 nearest");
        let rows: Vec<String> = (0..5usize)
            .map(|at| label(window, ("point-near", at)))
            .collect();
        let ids: Vec<String> = (95..100).rev().map(|ix| id_of(window, cx, ix)).collect();
        assert_eq!(
            rows,
            [
                format!("Point {} 0.990", ids[0]),
                format!("Point {} 0.980", ids[1]),
                format!("Point {} 0.970", ids[2]),
                format!("Point {} 0.960", ids[3]),
                format!("Point {} 0.950", ids[4]),
            ]
        );
        assert!(window.try_find(("point-near", 5usize)).is_none());
        let panel = main_window(window, cx).read(cx).value_panel().clone();
        let note = panel.read(cx).graph_note().unwrap().clone();
        assert_eq!(note.measure.as_deref(), Some("Cosine"));
        assert_eq!(label(window, "point-named-by"), "Named as near by 5 points");
        assert_eq!(
            label(window, "point-named-text"),
            format!(
                "5 of 100 points list Point {} in their 5 nearest.",
                id_of(window, cx, 0)
            ),
            "Color by None: no group to stand in"
        );
        assert!(shows(window, "point-add-similar"));
        assert!(window.try_find("value-count").is_none());
        assert_eq!(
            label(window, ("graph-label", 0usize)),
            format!("Point {}", id_of(window, cx, 0))
        );
        assert!(window.try_find("map-tip").is_none(), "the label says it");
    });

    click(cx, window, ("graph-focus-step", 1usize));
    act(cx, window, |window, cx| {
        let graph = graph(window, cx);
        let read = graph.read(cx);
        assert_eq!(read.focus_steps(), 1);
        assert_eq!(
            read.reached().unwrap(),
            [0, 1, 2, 3, 4, 5, 95, 96, 97, 98, 99]
        );
        assert_eq!(label(window, "graph-focus-note"), "11 of 100 points");
        assert_eq!(read.alpha(3), 1.);
        assert!(read.alpha(50) < 1., "faint, not hidden");
    });
    click(cx, window, ("graph-focus-step", 2usize));
    act(cx, window, |window, _| {
        assert_eq!(label(window, "graph-focus-note"), "21 of 100 points");
    });

    // A row of the nearest picks its dot; Focus follows it.
    click(cx, window, ("point-near", 0usize));
    settle(cx, window, "the row's dot", |window, cx| {
        graph(window, cx).read(cx).picked() == Some(99)
            && label(window, "value-head").starts_with(&format!("Point {} ", id_of(window, cx, 99)))
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(graph(window, cx).read(cx).focus_steps(), 2);
        assert_eq!(graph(window, cx).read(cx).reached().unwrap().len(), 21);
    });

    press(cx, window, "escape");
    act(cx, window, |window, cx| {
        let graph = graph(window, cx);
        assert_eq!(graph.read(cx).picked(), None);
        assert_eq!(graph.read(cx).focus_steps(), 0, "Focus goes back to All");
        assert!(graph.read(cx).linked().is_empty());
        assert!(window.try_find("graph-focus-note").is_none());
        assert_eq!(
            window.find(("graph-focus-step", 1usize)).disabled(),
            Some(true)
        );
        assert_eq!(graph.read(cx).alpha(50), 1.);
    });
    pause(cx).await;
    assert_eq!(
        server.asked(),
        asked,
        "what the panel says came with the graph"
    );
}

/// Label says the id, a key, or nothing (then the tip does); Dot size by Links in or the same for
/// all, which the workspace keeps.
#[gpui_kit::test]
async fn label_and_dot_size(cx: &mut TestAppContext) {
    let server = Server::with(1200);
    let window = products(cx, &server).await;
    graph_drawn(cx, window, 100).await;
    act(cx, window, |window, cx| {
        let graph = graph(window, cx);
        assert_eq!(graph.read(cx).radius(0), GRAPH_DOT, "the ring: all as big");
        assert_eq!(label(window, "map-label"), "ID");
    });
    click(cx, window, "graph-dot-same");
    act(cx, window, |window, cx| {
        let graph = graph(window, cx);
        assert!((0..100).all(|ix| graph.read(cx).radius(ix) == DOT));
        assert_eq!(graph.read(cx).dot_size(), Some(DotSize::Same));
        assert_eq!(
            view(window, cx).read(cx).map_choices().graph.dot_size,
            DotSize::Same
        );
    });
    click(cx, window, "map-label");
    act(cx, window, |window, _| {
        assert_eq!(label(window, ("map-label-item", 0usize)), "None");
        assert_eq!(label(window, ("map-label-item", 1usize)), "ID");
        assert_eq!(label(window, ("map-label-item", 2usize)), "n");
        assert_eq!(label(window, ("map-label-item", 3usize)), "name");
    });
    click(cx, window, ("map-label-item", 3usize));
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "map-label"), "name");
        assert_eq!(
            label(window, ("graph-label", 0usize)),
            format!("p{}", id_of(window, cx, 0))
        );
    });
    choose(cx, window, "map-label", ("map-label-item", 0));
    act(cx, window, |window, cx| {
        assert!(window.try_find(("graph-label", 0usize)).is_none());
        assert_eq!(graph(window, cx).read(cx).label(), Some(&GraphLabel::None));
    });
    let at = check(cx, window, |window, cx| {
        graph(window, cx).read(cx).dot_position(4).unwrap()
    });
    VisualTestContext::from_window(window, cx).simulate_mouse_move(at, None, Modifiers::none());
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "map-tip"),
            format!("Point {}", id_of(window, cx, 4)),
            "without a label, the tip"
        );
    });
    click(cx, window, "graph-dot-links-in");
    act(cx, window, |window, cx| {
        assert_eq!(graph(window, cx).read(cx).radius(0), GRAPH_DOT);
    });
}

/// The groups of Color by, with an eye each: a hidden group's dots and lines go and come back where
/// they were, Focus and the lines leave them out. The panel says where a point stands among the
/// groups.
#[gpui_kit::test]
async fn groups_hide_with_their_lines_and_a_point_stands_among_them(cx: &mut TestAppContext) {
    let server = Server::with(1200);
    let window = products(cx, &server).await;
    graph_drawn(cx, window, 100).await;
    choose(cx, window, "map-color-by", ("map-color-item", 1));
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "map-color-by"), "name");
        // Every name is one of a kind: the first eight by name get colors.
        assert_eq!(label(window, "graph-group-0"), "p1101 1");
        assert_eq!(label(window, "graph-group-7"), "p1108 1");
        assert_eq!(label(window, "graph-group-other"), "Other 92");
        assert_eq!(label(window, "graph-group-other-eye"), "Hide Other");
        assert_eq!(id_of(window, cx, 0), "1101");
    });
    pick(cx, window, 0).await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "point-named-text"),
            "5 of 100 points list Point 1101 in their 5 nearest. It links p1101 to Other, \
             p1102, p1103, p1104, p1105 and p1106."
        );
    });
    pick(cx, window, 50).await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "point-named-text"),
            "5 of 100 points list Point 1151 in their 5 nearest. It sits in the middle of the \
             Other group."
        );
    });
    let before = check(cx, window, |window, cx| places(window, cx));
    let asked = server.asked();

    click(cx, window, "graph-group-other-eye");
    act(cx, window, |window, cx| {
        let graph = graph(window, cx);
        let read = graph.read(cx);
        assert_eq!(read.picked(), None, "the picked dot was hidden");
        assert!(!read.is_laying(), "nothing is placed again");
        assert_eq!(read.places(), before.as_slice());
        assert_eq!(read.lines().len(), 25, "those among the eight shown");
        assert_eq!(
            label(window, "graph-hidden-note"),
            "Hidden: Other · 8 of 100 points"
        );
        assert_eq!(label(window, "graph-group-other-eye"), "Show Other");
        assert_eq!(
            label(window, "map-points-text"),
            "100 of 1,200 points · 5 nearest each · 25 links"
        );
        assert!(window.try_find(("graph-label", 50usize)).is_none());
        let panel = main_window(window, cx).read(cx).value_panel().clone();
        assert!(panel.read(cx).is_empty());
        let side = 2. * GRAPH_DOT * window.scale_factor();
        let dots = window
            .painted_quads()
            .into_iter()
            .filter(|quad| {
                let size = quad.bounds.size;
                (size.width.as_f32() - side).abs() < 0.5
                    && (size.height.as_f32() - side).abs() < 0.5
            })
            .count();
        assert_eq!(dots, 8, "a hidden dot is not drawn");
    });
    let hidden_at = check(cx, window, |window, cx| {
        graph(window, cx).read(cx).dot_position(50).unwrap()
    });
    VisualTestContext::from_window(window, cx).simulate_click(hidden_at, Modifiers::none());
    act(cx, window, |window, cx| {
        assert_eq!(
            graph(window, cx).read(cx).picked(),
            None,
            "a hidden dot takes no click"
        );
    });
    pick(cx, window, 0).await;
    click(cx, window, ("graph-focus-step", 1usize));
    act(cx, window, |window, cx| {
        let graph = graph(window, cx);
        assert_eq!(graph.read(cx).linked(), [1, 2, 3, 4, 5]);
        assert_eq!(label(window, "graph-focus-note"), "6 of 100 points");
        assert_eq!(
            label(window, "point-named-text"),
            "5 of 100 points list Point 1101 in their 5 nearest. It links p1101 to Other, \
             p1102, p1103, p1104, p1105 and p1106.",
            "the lines of a hidden group still count"
        );
    });

    click(cx, window, "graph-group-other-eye");
    act(cx, window, |window, cx| {
        let graph = graph(window, cx);
        assert_eq!(graph.read(cx).lines().len(), 500);
        assert_eq!(graph.read(cx).places(), before.as_slice());
        assert!(window.try_find("graph-hidden-note").is_none());
        assert_eq!(graph.read(cx).reached().unwrap().len(), 11);
    });
    click(cx, window, "graph-group-1-eye");
    click(cx, window, "graph-group-2-eye");
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "graph-hidden-note"),
            "Hidden: p1102, p1103 · 98 of 100 points"
        );
    });
    pause(cx).await;
    assert_eq!(server.asked(), asked, "hiding reads nothing");

    // Another key: the groups are its own, none hidden; a number has none.
    choose(cx, window, "map-color-by", ("map-color-item", 2));
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "map-color-by"), "rank");
        assert!(graph(window, cx).read(cx).hidden().is_empty());
        assert_eq!(
            label(window, "graph-no-groups"),
            "rank holds numbers, so it has no groups."
        );
    });
}

/// Add 10 similar asks the server for the points nearest the picked one, within the filter of the
/// strip; new ones come hollow with a dashed line to it only, the old dots stay where they are. Lay
/// out again places them all; Run again drops them.
#[gpui_kit::test]
async fn add_10_similar_brings_points_linked_to_the_picked_one_only(cx: &mut TestAppContext) {
    let server = Server::with(1200);
    let window = products(cx, &server).await;
    graph_drawn(cx, window, 100).await;
    add_condition(cx, window, "rank", "1").await;
    pause(cx).await;
    pick(cx, window, 0).await;
    choose(cx, window, "map-color-by", ("map-color-item", 2));
    let before = check(cx, window, |window, cx| places(window, cx));
    let inks = check(cx, window, |window, cx| {
        graph(window, cx).read(cx).inks().to_vec()
    });
    let asked = server.asked();
    click(cx, window, "point-add-similar");
    placed(cx, window, "the points added").await;
    settle(cx, window, "the points added", |window, cx| {
        graph(window, cx).read(cx).places().len() == 103
    })
    .await;
    let paths = server.paths_after(asked);
    assert_eq!(
        paths,
        [
            format!("POST /collections/products{SIMILAR}"),
            "POST /collections/products/points/scroll".to_owned(),
        ],
        "the similar points, then their payloads"
    );
    let query = server.seen()[asked].json();
    assert_eq!(query["limit"], json!(10));
    assert_eq!(query["filter"]["must"][0]["key"], json!("rank"), "{query}");
    act(cx, window, |window, cx| {
        let graph = graph(window, cx);
        let read = graph.read(cx);
        assert_eq!(read.sampled(), 100);
        let ids: Vec<PointId> = read.map().ids()[100..].to_vec();
        assert_eq!(
            ids,
            [PointId::Number(2), PointId::Number(3), PointId::Number(4)]
        );
        assert_eq!(read.added_lines(), [(0, 100), (0, 101), (0, 102)]);
        assert_eq!(
            &read.places()[..100],
            before.as_slice(),
            "the old dots stay"
        );
        assert_eq!(
            &read.inks()[..100],
            inks.as_slice(),
            "and keep their colors: rank 0.002 of point 2 is past the least shown"
        );
        assert_eq!(read.inks()[100], Ink::Number(0.));
        assert_eq!(read.lines().len(), 500);
        assert_eq!(
            label(window, "graph-added-note"),
            "+3 points from the server · they link to Point 1101 only"
        );
        assert_eq!(
            label(window, "map-points-text"),
            "100 of 1,200 points · 5 nearest each · 500 links",
            "the footer counts what the Run read"
        );
        assert_eq!(
            read.linked(),
            [1, 2, 3, 4, 5, 95, 96, 97, 98, 99, 100, 101, 102]
        );
    });
    pick(cx, window, 100).await;
    act(cx, window, |window, _| {
        assert!(label(window, "value-head").starts_with("Point 2 "));
        assert_eq!(label(window, "point-nearest"), "Its nearest");
        assert_eq!(label(window, ("point-near", 0usize)), "Point 1101 0.900");
        assert!(window.try_find("point-named-by").is_none());
    });

    // Lay out again places every dot from the start; the dashed lines stay.
    click(cx, window, "graph-lay-out");
    placed(cx, window, "laid out again").await;
    act(cx, window, |window, cx| {
        let graph = graph(window, cx);
        let read = graph.read(cx);
        assert_eq!(read.places().len(), 103);
        assert_ne!(&read.places()[..100], before.as_slice());
        assert_eq!(read.added_lines().len(), 3);
    });

    press(cx, window, "cmd-enter");
    settle(cx, window, "a new graph", |window, cx| {
        server.matrices().len() == 2
            && shows(window, "graph-side")
            && graph(window, cx).read(cx).places().len() == 100
    })
    .await;
    act(cx, window, |window, cx| {
        assert!(graph(window, cx).read(cx).added_lines().is_empty());
        assert!(window.try_find("graph-added-note").is_none());
    });
}

/// A point the graph shows already only gets a line, and none when one joins them.
#[gpui_kit::test]
async fn add_10_similar_links_points_already_shown(cx: &mut TestAppContext) {
    let server = Server::with(100);
    let window = products(cx, &server).await;
    graph_drawn(cx, window, 100).await;
    act(cx, window, |window, cx| {
        let ids: Vec<String> = (1..4).map(|ix| id_of(window, cx, ix)).collect();
        assert_eq!(ids, ["2", "3", "4"], "the points the server finds");
    });
    pick(cx, window, 50).await;
    click(cx, window, "point-add-similar");
    settle(cx, window, "the lines", |window, cx| {
        !graph(window, cx).read(cx).added_lines().is_empty()
    })
    .await;
    act(cx, window, |window, cx| {
        let graph = graph(window, cx);
        let read = graph.read(cx);
        assert_eq!(read.places().len(), 100, "no new dot");
        assert!(!read.is_laying(), "nothing to place");
        assert_eq!(read.added_lines(), [(50, 1), (50, 2), (50, 3)]);
        assert_eq!(
            label(window, "graph-added-note"),
            "No new point: the 3 points the server found are shown already"
        );
        assert_eq!(read.linked().len(), 13);
    });
    // Dot 1 is the server's first: itself is left out, and lines join it to the others.
    pick(cx, window, 1).await;
    let asked = server.asked();
    click(cx, window, "point-add-similar");
    settle(cx, window, "the answer", |_, _| server.asked() > asked).await;
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert_eq!(
            graph(window, cx).read(cx).added_lines().len(),
            3,
            "no line twice"
        );
        assert_eq!(
            label(window, "graph-added-note"),
            "No new point: the 2 points the server found are shown already"
        );
    });
}

/// A drag moves one dot, the lines follow; a drag away from the dots moves the graph; Lay out again
/// takes every drag back, as the Run placed them.
#[gpui_kit::test]
async fn a_dot_drags_alone_and_lay_out_again_takes_it_back(cx: &mut TestAppContext) {
    let server = Server::with(1200);
    let window = products(cx, &server).await;
    graph_drawn(cx, window, 100).await;
    let (at, before) = check(cx, window, |window, cx| {
        (
            graph(window, cx).read(cx).dot_position(10).unwrap(),
            places(window, cx),
        )
    });
    let to = at + point(px(40.), px(30.));
    drag(cx, window, at, to, Modifiers::none());
    act(cx, window, |window, cx| {
        let graph = graph(window, cx);
        let read = graph.read(cx);
        let moved = read.dot_position(10).unwrap();
        assert!((moved.x - to.x).abs() < px(0.5) && (moved.y - to.y).abs() < px(0.5));
        let after = read.places();
        assert!(
            (0..100).all(|ix| ix == 10 || after[ix] == before[ix]),
            "only that dot"
        );
        assert_eq!(read.picked(), None, "a drag picks nothing");
    });
    let away = check(cx, window, |window, _| {
        let bounds = window.find("map-chart").bounds();
        bounds.origin + point(bounds.size.width - px(6.), bounds.size.height / 2.)
    });
    let view_before = check(cx, window, |window, cx| graph(window, cx).read(cx).view());
    drag(
        cx,
        window,
        away,
        away - point(px(50.), px(0.)),
        Modifiers::none(),
    );
    act(cx, window, |window, cx| {
        let graph = graph(window, cx);
        assert_ne!(graph.read(cx).view(), view_before, "the graph moved");
        assert_eq!(graph.read(cx).places()[0], before[0]);
    });
    click(cx, window, "graph-lay-out");
    placed(cx, window, "laid out again").await;
    act(cx, window, |window, cx| {
        let after = places(window, cx);
        let same = after
            .iter()
            .zip(&before)
            .all(|(a, b)| (a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() < 1e-4);
        assert!(same, "the places of the Run");
        let graph = graph(window, cx);
        assert_eq!(graph.read(cx).zoom_percent(), 100, "fit again");
    });
}

fn drag(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    from: Point<gpui_kit::Pixels>,
    to: Point<gpui_kit::Pixels>,
    keys: Modifiers,
) {
    let mut events = VisualTestContext::from_window(window, cx);
    events.simulate_mouse_down(from, MouseButton::Left, keys);
    let middle = point((from.x + to.x) / 2., (from.y + to.y) / 2.);
    events.simulate_mouse_move(middle, Some(MouseButton::Left), keys);
    events.simulate_mouse_move(to, Some(MouseButton::Left), keys);
    events.simulate_mouse_up(to, MouseButton::Left, keys);
}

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

/// ⌘F and the field over the graph; `Esc` as on the map: the selection, then the picked dot, then
/// Find.
#[gpui_kit::test]
async fn find_and_esc_on_a_graph(cx: &mut TestAppContext) {
    let server = Server::with(1200);
    let window = products(cx, &server).await;
    graph_drawn(cx, window, 100).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "graph-find"), "Find a point");
        assert!(window.try_find("map-find").is_none());
    });
    click(cx, window, "graph-find");
    act(cx, window, |window, cx| {
        assert!(shows(window, "map-find"));
        type_text(window, "p1105", cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "map-find-count"), "1 of 100");
        assert_eq!(graph(window, cx).read(cx).found(), [4]);
    });
    press(cx, window, "enter");
    settle(cx, window, "the dot found", |window, cx| {
        graph(window, cx).read(cx).picked() == Some(4)
    })
    .await;
    press(cx, window, "escape");
    act(cx, window, |window, cx| {
        assert!(
            !graph(window, cx).read(cx).is_finding(),
            "Esc in the field closes Find"
        );
        assert!(shows(window, "graph-find"));
        assert_eq!(graph(window, cx).read(cx).picked(), Some(4));
    });
    // A selection, Find again, then a drag away from the dots takes the focus to the graph.
    let (from, to) = check(cx, window, |window, cx| {
        let graph = graph(window, cx);
        let (a, b) = (
            graph.read(cx).dot_position(10).unwrap(),
            graph.read(cx).dot_position(11).unwrap(),
        );
        (
            point(a.x.min(b.x) - px(12.), a.y.min(b.y) - px(12.)),
            point(a.x.max(b.x) + px(12.), a.y.max(b.y) + px(12.)),
        )
    });
    let shift = Modifiers::shift();
    let mut events = VisualTestContext::from_window(window, cx);
    events.simulate_mouse_down(from, MouseButton::Left, shift);
    for corner in [point(to.x, from.y), to, point(from.x, to.y)] {
        events.simulate_mouse_move(corner, Some(MouseButton::Left), shift);
    }
    events.simulate_mouse_up(point(from.x, to.y), MouseButton::Left, shift);
    press(cx, window, "cmd-f");
    let start = check(cx, window, |window, _| {
        let bounds = window.find("map-chart").bounds();
        bounds.origin + point(px(4.), px(60.))
    });
    act(cx, window, |window, cx| {
        window.drag(start, start + point(px(1.), px(10.)), cx);
        window.render_frame(cx);
    });
    let state = |cx: &mut TestAppContext| {
        check(cx, window, |window, cx| {
            let graph = graph(window, cx);
            let graph = graph.read(cx);
            (
                graph.is_finding(),
                !graph.selected().is_empty(),
                graph.picked().is_some(),
            )
        })
    };
    assert_eq!(state(cx), (true, true, true));
    press(cx, window, "escape");
    assert_eq!(state(cx), (true, false, true), "the selection first");
    press(cx, window, "escape");
    assert_eq!(state(cx), (true, false, false), "then the picked dot");
    press(cx, window, "escape");
    assert_eq!(state(cx), (false, false, false), "then Find");
}

/// The tab comes back on Graph with its choices, and waits for Run.
#[gpui_kit::test]
async fn the_choices_of_a_graph_come_back_with_the_tab(cx: &mut TestAppContext) {
    let server = Server::with(1200);
    let dir = empty_dir();
    let saved = store(&[("vectors", &server.url())]);
    start(cx, &saved, Some(workspace(&dir)));
    let window = open_window(cx);
    opened(cx, window).await;
    graph_drawn(cx, window, 100).await;
    choose(cx, window, "map-links", ("map-links-item", 10));
    placed(cx, window, "Links each 10").await;
    click(cx, window, "graph-links-tree");
    placed(cx, window, "Tree").await;
    click(cx, window, "graph-dot-same");
    choose(cx, window, "map-label", ("map-label-item", 3));
    choose(cx, window, "map-points", ("map-points-item", 500));
    choose(cx, window, "map-color-by", ("map-color-item", 1));
    pick(cx, window, 3).await;
    click(cx, window, ("graph-focus-step", 2usize));
    click(cx, window, "graph-group-other-eye");
    act(cx, window, |window, cx| {
        let graph = graph(window, cx);
        assert_eq!(graph.read(cx).hidden().len(), 1);
        assert_eq!(graph.read(cx).focus_steps(), 2);
    });

    act(cx, window, |_, _| {});
    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        cx.set_global(workspace(&dir));
    });
    let asked = server.asked();
    let window = open_window(cx);
    settle(cx, window, "the tab", |window, _| {
        window.try_find(row(0)).is_some() && shows(window, "map-not-drawn")
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "map-not-drawn"),
            "products is not drawn yet.\nRun draws up to 500 points as a graph."
        );
        let choices = view(window, cx).read(cx).map_choices().clone();
        assert_eq!(choices.view, ChartView::Graph);
        assert_eq!(choices.graph.points, 500);
        assert_eq!(choices.graph.links, 10);
        assert!(choices.graph.tree);
        assert_eq!(choices.graph.dot_size, DotSize::Same);
        assert_eq!(choices.graph.label, GraphLabel::Key("name".into()));
        assert_eq!(label(window, "map-links"), "10");
        assert_eq!(label(window, "map-label"), "name");
    });
    pause(cx).await;
    assert_eq!(
        server.asked(),
        asked,
        "a tab reopened on Graph reads nothing"
    );
    press(cx, window, "cmd-enter");
    placed(cx, window, "the graph").await;
    act(cx, window, |window, cx| {
        let graph = graph(window, cx);
        let read = graph.read(cx);
        assert!(read.hidden().is_empty(), "hidden groups are not kept");
        assert_eq!(read.focus_steps(), 0, "nor Focus");
        assert_eq!(read.picked(), None);
        assert_eq!(read.shape().unwrap().links, 10);
        assert!(read.shape().unwrap().tree);
        assert_eq!(read.lines().len(), read.sampled() - 1, "a tree");
    });
}

/// A Run of the graph that draws nothing says why in its place, and a cancel keeps the map; each
/// view says its own.
#[gpui_kit::test]
async fn a_graph_that_draws_nothing_says_why_and_the_map_stays(cx: &mut TestAppContext) {
    let few = Server::with(5);
    let window = products(cx, &few).await;
    click(cx, window, "page-visualize");
    click(cx, window, "map-view-graph");
    press(cx, window, "cmd-enter");
    settle(cx, window, "why", |window, _| shows(window, "map-too-few")).await;
    act(cx, window, |window, cx| {
        assert_eq!(
            view(window, cx).read(cx).graph_stop(),
            Some(&MapStop::TooFew {
                found: 5,
                filtered: false,
                vector: "default".into()
            })
        );
    });
    click(cx, window, "map-view-map");
    act(cx, window, |window, cx| {
        assert!(shows(window, "map-not-drawn"), "the map's own");
        assert_eq!(view(window, cx).read(cx).map_stop(), None);
    });

    let server = Server::with(1200);
    let window = products(cx, &server).await;
    click(cx, window, "page-visualize");
    press(cx, window, "cmd-enter");
    settle(cx, window, "the map", |window, cx| {
        view(window, cx).read(cx).map_chart().is_some()
            && label(window, "map-points-text").starts_with("1,000 ")
    })
    .await;
    server.set(HANGS);
    click(cx, window, "map-view-graph");
    press(cx, window, "cmd-enter");
    settle(cx, window, "the read", |window, _| {
        shows(window, "map-working")
    })
    .await;
    click(cx, window, "map-view-map");
    act(cx, window, |window, _| {
        assert!(shows(window, "map-chart"), "the map, not the graph's read");
        assert!(!shows(window, "map-working"));
    });
    click(cx, window, "map-view-graph");
    press(cx, window, "cmd-.");
    settle(cx, window, "the cancel", |window, _| {
        shows(window, "map-cancelled")
    })
    .await;
    click(cx, window, "map-view-map");
    act(cx, window, |window, cx| {
        assert!(
            view(window, cx).read(cx).map_chart().is_some(),
            "the map stays"
        );
        assert!(shows(window, "map-chart"));
    });
}

/// A label and the tip sit by their dot in the frame the chart moves (here the window resized,
/// which draws once), not one frame late, which the real app kept until something drew again. By a
/// dot in the right half they go on its left, where the edge cannot cut them.
#[gpui_kit::test]
async fn labels_and_the_tip_move_with_their_dots_in_the_same_frame(cx: &mut TestAppContext) {
    let server = Server::with(1000);
    let window = products(cx, &server).await;
    graph_drawn(cx, window, 100).await;
    let near = |a: Pixels, b: Pixels| (a - b).abs() < px(0.5);
    // Whether `ix` is in the right half; then the element's right edge is `gap` left of it.
    let beside = |window: &Window, cx: &App, ix: usize, id: ElementId, gap: f32| {
        let chart = window.find("map-chart").bounds();
        let dot = graph(window, cx).read(cx).dot_position(ix).unwrap();
        let bounds = window.find(id).bounds();
        let right = dot.x - chart.origin.x > chart.size.width / 2.;
        if right {
            assert!(
                near(bounds.origin.x + bounds.size.width, dot.x - px(gap)),
                "{ix}"
            );
        } else {
            assert!(near(bounds.origin.x, dot.x + px(gap)), "{ix}");
        }
        (right, dot.y - bounds.origin.y)
    };
    let resized = |cx: &mut TestAppContext, width: f32, then: &dyn Fn(&Window, &App)| {
        let before = check(cx, window, |window, cx| {
            graph(window, cx).read(cx).dot_position(0).unwrap()
        });
        VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(760.)));
        cx.update_window(window, |_, window, cx| {
            let after = graph(window, cx).read(cx).dot_position(0).unwrap();
            assert_ne!(after, before, "the chart moved");
            then(window, cx);
        })
        .unwrap();
    };
    let far = check(cx, window, |window, cx| {
        let chart = window.find("map-chart").bounds();
        let graph = graph(window, cx);
        let read = graph.read(cx);
        let right =
            |ix: usize| read.dot_position(ix).unwrap().x - chart.origin.x > chart.size.width / 2.;
        (1..100).find(|ix| right(*ix) != right(0)).unwrap()
    });
    pick(cx, window, far).await;
    resized(cx, 1100., &|window, cx| {
        let graph = graph(window, cx);
        let read = graph.read(cx);
        assert_eq!(
            read.labelled(),
            [0, far],
            "the biggest dot and the picked one"
        );
        let sides: Vec<(bool, Pixels)> = [0, far]
            .into_iter()
            .map(|ix| {
                beside(
                    window,
                    cx,
                    ix,
                    ("graph-label", ix).into(),
                    read.radius(ix) + 3.,
                )
            })
            .collect();
        assert_ne!(sides[0].0, sides[1].0, "one on each side");
        assert!(sides.iter().all(|(_, above)| near(*above, px(8.))));
    });
    choose(cx, window, "map-label", ("map-label-item", 0));
    resized(cx, 1300., &|window, cx| {
        assert_eq!(graph(window, cx).read(cx).picked(), Some(far));
        let (_, above) = beside(window, cx, far, "map-tip".into(), 10.);
        assert!(near(above, px(26.)));
    });
}

/// In a narrow window a picker of the strip wraps with its name, and the notes by Find go on to
/// further lines, whole, instead of being cut or running under the panel.
#[gpui_kit::test]
async fn a_narrow_window_keeps_names_by_their_pickers_and_notes_inside(cx: &mut TestAppContext) {
    let server = Server::with(1200);
    let window = products(cx, &server).await;
    graph_drawn(cx, window, 100).await;
    choose(cx, window, "map-color-by", ("map-color-item", 1));
    pick(cx, window, 0).await;
    click(cx, window, "graph-links-tree");
    placed(cx, window, "the tree").await;
    click(cx, window, "graph-group-other-eye");
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(1900.), px(760.)));
    let one_line = check(cx, window, |window, _| {
        NOTES.map(|note| window.find(note).bounds().size)
    });
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(1200.), px(760.)));
    act(cx, window, |window, _| {
        let strip = window.find("map-controls").bounds();
        let points = window.find("map-points").bounds();
        let picker = window.find("map-label").bounds();
        assert!(picker.origin.y > points.origin.y, "the strip wraps");
        assert!(
            picker.origin.x - strip.origin.x > px(40.),
            "Label goes down with its picker"
        );
        assert!(shows(window, "graph-tree-note") && shows(window, "graph-hidden-note"));
        notes_are_whole(window, "graph-find", one_line);
        assert_eq!(
            label(window, "graph-hidden-note"),
            "Hidden: Other · 8 of 100 points",
            "the whole note for a screen reader"
        );
    });
    click(cx, window, "value-close");
    click(cx, window, "graph-find");
    act(cx, window, |window, cx| {
        type_text(window, "p1105", cx);
        window.render_frame(cx);
    });
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(700.)));
    act(cx, window, |window, _| {
        assert!(shows(window, "map-find-count"));
        notes_are_whole(window, "map-find", one_line);
    });
}

const NOTES: [&str; 2] = ["graph-tree-note", "graph-hidden-note"];

/// Inside the chart, clear of `find`, and on one line when the chart has the width for it.
fn notes_are_whole(window: &Window, find: &'static str, one_line: [Size<Pixels>; 2]) {
    let chart = window.find("map-chart").bounds();
    let find = window.find(find).bounds();
    for (note, one_line) in NOTES.into_iter().zip(one_line) {
        let bounds = window.find(note).bounds();
        assert!(
            bounds.origin.x >= chart.origin.x
                && bounds.origin.x + bounds.size.width <= chart.origin.x + chart.size.width,
            "{note} is inside: {bounds:?}, {chart:?}"
        );
        assert!(
            bounds.origin.x >= find.origin.x + find.size.width
                || bounds.origin.y >= find.origin.y + find.size.height,
            "{note} is clear of Find: {bounds:?}, {find:?}"
        );
        let lines = if one_line.width + px(20.) <= chart.size.width {
            1.
        } else {
            2.
        };
        assert!(
            bounds.size.height <= one_line.height * lines + px(1.),
            "{note} is on {lines} lines at most: {bounds:?}, {one_line:?} on one line"
        );
    }
}
