//! The Visualize part of a collection tab: a sample of the points, placed by the core, each a dot
//! colored by a payload key; the nearest of a picked dot, a group of the legend, Find, zoom steps,
//! the dots as they are placed, and a selection drawn with Shift + drag. Nothing is read until Run;
//! its reads go over a connection of its own, opened at the first Run.
//!
//! Graph is the other view: fewer points, placed by force along lines to their nearest, with groups
//! to hide, Focus, Tree, dots to drag and Add 10 similar. Each view keeps its own picture.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::theme::Theme;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{CollectionInfo, Point as QdPoint, PointId, PointMap, VectorInfo};
use qd_engine::{
    Edge, GraphLines, GraphShape, MapStage, NEIGHBOURS, PointsHandle, SimilarPoint, graph_lines,
    graph_lines_shown, place_graph,
};
use qd_store::{ChartView, DotSize, EnvironmentColor, GraphLabel};
use rust_i18n::t;
use serde_json::{Map, Value as Json};

use crate::bridge::EngineBridge;
use crate::collection_tab::CollectionView;
use crate::dialog::{self, Dismiss};
use crate::history::ReadAsked;
use crate::point_map::{self, At, Coloring, DOT, Group, Ink, Legend, MapView};
use crate::result::{count, time};
use crate::result_view::{self, Footer, Page, Panel};
use crate::theme::{self, HIT, ICON_SM, TEXT_SM, color, tokens};
use crate::ui::menu::{Menu, MenuItem, MenuState};
use crate::ui::segmented::Segmented;
use crate::ui::{self, Size, Tone, message};
use crate::value_panel::{GraphNote, NamedBy, NearRow};
use crate::visual::{WHEEL_ZOOM, ZoomCanvasActual, ZoomCanvasIn, ZoomCanvasOut};
use crate::window::MainWindow;
use crate::{Find, FindNext, FindPrevious};

/// The keys of the map: `⌘F`, `⌘G`, the zoom keys of `crate::visual::ZOOM_CONTEXT`, `Esc`.
pub const CONTEXT: &str = "VisualizeMap";

/// Room around the dots in the chart: the legend takes the top.
const SIDE: f32 = 12.;
const TOP: f32 = 34.;
const BOTTOM: f32 = 8.;
/// The pointer goes this far before a press is a drag.
const DRAG_AFTER: f32 = 3.;
/// Rings, their radius and line: the picked dot, its nearest, a dot Find found, a selected one.
const PICKED_RING: (f32, f32) = (8., 2.);
const NEAR_RING: (f32, f32) = (6., 1.2);
const FOUND_RING: (f32, f32) = (7., 1.5);
const SELECTED_RING: (f32, f32) = (5.5, 1.);
/// What of a dot shows when others are singled out: by a group or Find, by the nearest of the
/// picked dot or a selection.
const FAINT: f32 = 0.14;
const DIM: f32 = 0.35;
/// The lines to the nearest, and the lasso's edge.
const LINE: f32 = 1.5;
const LINE_ALPHA: f32 = 0.7;
const LASSO_FILL: f32 = 0.05;
/// A group of the legend while another is singled out.
const OFF_ITEM: f32 = 0.4;
const FIND_WIDTH: f32 = 190.;
/// Steps of the legend's gradient.
const STEPS: usize = 24;
/// The lines of a graph, those of the picked dot, and the border of a dot Add 10 similar brought.
const GRAPH_LINE: f32 = 0.8;
const PICKED_LINE: f32 = 1.6;
const HOLLOW: f32 = 1.6;
/// The left column of a graph.
const SIDE_WIDTH: f32 = 184.;
/// Focus: All, then 1 to 3 lines away.
const FOCUS: usize = 3;
/// Add 10 similar.
pub const SIMILAR: usize = 10;

/// The part of a collection tab under Visualize.
#[derive(Default)]
pub struct MapPart {
    /// Its own connection.
    pub(crate) points: Option<PointsHandle>,
    pub(crate) work: Option<MapWork>,
    pub(crate) chart: Option<Entity<MapChart>>,
    /// What stands in place of the map, from the last Run.
    pub(crate) stop: Option<MapStop>,
    /// The line over the map: what the server said, a cancel with a map shown.
    pub(crate) problem: Option<SharedString>,
    pub(crate) menu: Option<(Picker, Entity<MenuState>)>,
    pub(crate) _events: Option<Subscription>,
    /// The graph, which keeps its picture beside the map's.
    pub(crate) graph: Option<Entity<MapChart>>,
    pub(crate) graph_stop: Option<MapStop>,
    pub(crate) _graph_events: Option<Subscription>,
    /// Add 10 similar under way.
    pub(crate) adding: Option<Task<()>>,
}

impl MapPart {
    /// The chart of `view`.
    pub fn chart_of(&self, view: ChartView) -> Option<&Entity<MapChart>> {
        match view {
            ChartView::Map => self.chart.as_ref(),
            ChartView::Graph => self.graph.as_ref(),
        }
    }

    pub fn stop_of(&self, view: ChartView) -> Option<&MapStop> {
        match view {
            ChartView::Map => self.stop.as_ref(),
            ChartView::Graph => self.graph_stop.as_ref(),
        }
    }
}

/// A Run under way.
pub(crate) struct MapWork {
    /// The view the Run draws: the other keeps its picture.
    pub view: ChartView,
    pub since: Instant,
    /// Points asked.
    pub points: usize,
    pub stage: MapStage,
    pub cancelling: bool,
    /// Its entry of the history, once it was sent.
    pub asked: Option<ReadAsked>,
    /// The payloads of the placing as they came, once, and as the dots show them.
    pub payloads: Option<Arc<[String]>>,
    pub interim: Option<Interim>,
    pub _parse: Option<Task<()>>,
    pub _task: Task<()>,
    pub _tick: Task<()>,
}

/// The colors of the dots while they are placed, before the map comes.
#[derive(Clone)]
pub(crate) struct Interim {
    pub payloads: Rc<Vec<Map<String, Json>>>,
    pub color_by: Option<String>,
    pub coloring: Rc<Coloring>,
    pub inks: Rc<[Ink]>,
}

impl Interim {
    /// Colored by `color_by`, as the map will be: a key the payloads lack colors nothing.
    pub fn colored(payloads: Rc<Vec<Map<String, Json>>>, color_by: Option<String>) -> Self {
        let keys = point_map::keys(&payloads);
        let color_by = color_by.filter(|key| keys.contains(key));
        let coloring = point_map::coloring(&payloads, color_by.as_deref());
        Self {
            inks: coloring.inks.clone().into(),
            coloring: Rc::new(coloring),
            payloads,
            color_by,
        }
    }
}

/// Why a Run drew nothing.
#[derive(Debug, Clone, PartialEq)]
pub enum MapStop {
    OldServer {
        needs: String,
        name: String,
        database: String,
        version: String,
    },
    NoVectors,
    TooFew {
        found: u64,
        filtered: bool,
        vector: String,
    },
    LimitTooLow {
        most: usize,
    },
    Cancelled(Duration),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picker {
    Points,
    Links,
    Vector,
    ColorBy,
    Label,
    /// Of the search for similar points in Data.
    SimilarVector,
}

/// What the footer says of the map, kept from its Run.
#[derive(Debug, Clone, PartialEq)]
pub struct Facts {
    pub collection: String,
    /// As the footer names it: `default`, `image`.
    pub vector: String,
    /// Points chosen, before the collection's limit.
    pub points: usize,
    pub max_limit: Option<usize>,
    /// The vector as the server names it, for Add 10 similar.
    pub vector_name: Option<String>,
    /// Its distance, as the panel names the scores.
    pub measure: Option<String>,
}

/// The dots, and the panel's point when one is picked; what is singled out of them.
pub struct MapChart {
    map: PointMap,
    payloads: Vec<Map<String, Json>>,
    keys: Vec<String>,
    color_by: Option<String>,
    coloring: Coloring,
    places: Rc<[[f32; 2]]>,
    inks: Rc<[Ink]>,
    fit: MapView,
    view: MapView,
    hover: Option<usize>,
    picked: Option<usize>,
    /// The nearest of the picked dot, nearest first.
    nearest: Rc<[usize]>,
    /// The picked dot and its nearest, as many as the dots, while one is picked.
    near: Option<Rc<[bool]>>,
    /// The group of the legend the others fade for.
    focus: Option<Group>,
    find: Option<MapFind>,
    /// What Find looks in, made when it first opens.
    haystacks: Option<Rc<Vec<String>>>,
    /// The dots Shift + drag chose, while there are some.
    selected: Option<Rc<[bool]>>,
    /// The path of a Shift + drag under way, from the corner of the dots' area.
    lasso: Option<Vec<At>>,
    press: Option<Press>,
    area: Rc<Cell<Bounds<Pixels>>>,
    facts: Facts,
    graph: Option<Graph>,
}

/// What a graph has beside the dots of a map.
struct Graph {
    shape: GraphShape,
    dot_size: DotSize,
    label: GraphLabel,
    /// The points the Run read; those after came from Add 10 similar, and are hollow.
    sampled: usize,
    /// The lines of the shape over every point, hidden or not: the placing follows them, and
    /// Links in counts them.
    all: GraphLines,
    /// The lines drawn: none of a hidden group's.
    lines: Rc<[(u32, u32)]>,
    /// From the point Add 10 similar was asked for to each it found, with the server's score;
    /// drawn dashed.
    added: Rc<[(u32, u32, f32)]>,
    radii: Rc<[f32]>,
    hidden: Vec<Group>,
    /// Each dot not in a hidden group.
    shown: Rc<[bool]>,
    /// Focus: 0 for All, else how many lines from the picked dot stay lit.
    steps: usize,
    reach: Option<Rc<[bool]>>,
    /// The dots a line joins to the picked one.
    linked: Rc<[usize]>,
    parts: usize,
    last_added: Option<Added>,
    laying: Option<Laying>,
    /// How long the last placing took.
    laid: Duration,
}

/// What the last Add 10 similar brought.
struct Added {
    to: PointId,
    new: usize,
    known: usize,
}

/// A placing of the graph without the server: Links each, Tree, Lay out again, or the points
/// Add 10 similar brought.
struct Laying {
    /// The old dots stay where they are; only the new ones move.
    pinned: bool,
    since: Instant,
    _task: Task<()>,
}

/// `⌘F` of the map.
struct MapFind {
    query: Entity<InputState>,
    open: bool,
    found: Vec<usize>,
    lit: Rc<[bool]>,
    /// The field holds text: with none, nothing is singled out.
    text: bool,
    /// The place in `found` of the dot `↵` went to last.
    at: Option<usize>,
    /// The focus before Find took it, which `Esc` gives back.
    back: Option<FocusHandle>,
    _events: Subscription,
}

struct Press {
    at: gpui_kit::Point<Pixels>,
    view: MapView,
    moved: bool,
    /// The dot of a graph the press went down on: the drag moves it.
    dot: Option<usize>,
}

pub enum ChartEvent {
    /// A click picked a dot, or nothing.
    Picked(Option<usize>),
    /// Filter of the selection: the strip keeps only these points.
    Filter(Vec<PointId>),
    /// Links of a graph: All or Tree, which the workspace keeps.
    Tree(bool),
    /// Dot size of a graph, which the workspace keeps.
    DotSize(DotSize),
    /// A placing or Add 10 similar began or ended: the panel's button follows.
    Busy,
}

impl EventEmitter<ChartEvent> for MapChart {}

impl MapChart {
    pub fn new(
        map: PointMap,
        payloads: Vec<Map<String, Json>>,
        color_by: Option<String>,
        facts: Facts,
    ) -> Self {
        let keys = point_map::keys(&payloads);
        let color_by = color_by.filter(|key| keys.contains(key));
        let coloring = point_map::coloring(&payloads, color_by.as_deref());
        let places: Rc<[[f32; 2]]> = map.places.clone().into();
        let fit = MapView::fit(&places);
        Self {
            inks: coloring.inks.clone().into(),
            map,
            payloads,
            keys,
            color_by,
            coloring,
            places,
            fit,
            view: fit,
            hover: None,
            picked: None,
            nearest: Rc::default(),
            near: None,
            focus: None,
            find: None,
            haystacks: None,
            selected: None,
            lasso: None,
            press: None,
            area: Rc::new(Cell::new(Bounds::default())),
            facts,
            graph: None,
        }
    }

    /// A graph: the dots placed along `lines`, the shape and the choices of the strip.
    pub fn new_graph(
        map: PointMap,
        lines: GraphLines,
        payloads: Vec<Map<String, Json>>,
        color_by: Option<String>,
        facts: Facts,
        choices: &qd_store::GraphChoices,
    ) -> Self {
        let mut chart = Self::new(map, payloads, color_by, facts);
        let sampled = chart.places.len();
        chart.graph = Some(Graph {
            shape: GraphShape {
                links: point_map::links_choice(choices.links),
                tree: choices.tree,
            },
            dot_size: choices.dot_size,
            label: choices.label.clone(),
            sampled,
            all: lines,
            lines: Rc::default(),
            added: Rc::default(),
            radii: Rc::default(),
            hidden: Vec::new(),
            shown: Rc::default(),
            steps: 0,
            reach: None,
            linked: Rc::default(),
            parts: 0,
            last_added: None,
            laying: None,
            laid: chart.map.placed,
        });
        chart.relines();
        chart
    }

    pub fn is_graph(&self) -> bool {
        self.graph.is_some()
    }

    pub fn map(&self) -> &PointMap {
        &self.map
    }

    pub fn facts(&self) -> &Facts {
        &self.facts
    }

    /// Keys Color by lists.
    pub fn keys(&self) -> &[String] {
        &self.keys
    }

    pub fn color_by(&self) -> Option<&str> {
        self.color_by.as_deref()
    }

    pub fn legend(&self) -> &Legend {
        &self.coloring.legend
    }

    pub fn inks(&self) -> &[Ink] {
        &self.inks
    }

    pub fn view(&self) -> MapView {
        self.view
    }

    pub fn hovered(&self) -> Option<usize> {
        self.hover
    }

    pub fn picked(&self) -> Option<usize> {
        self.picked
    }

    pub fn nearest(&self) -> &[usize] {
        &self.nearest
    }

    pub fn focused(&self) -> Option<Group> {
        self.focus
    }

    pub fn selected(&self) -> Vec<usize> {
        let Some(selected) = &self.selected else {
            return Vec::new();
        };
        (0..selected.len()).filter(|ix| selected[*ix]).collect()
    }

    /// The text of Find's field, open or closed, once it has opened.
    pub fn find_text(&self, cx: &App) -> Option<String> {
        let find = self.find.as_ref()?;
        Some(find.query.read(cx).value().to_string())
    }

    pub fn is_finding(&self) -> bool {
        self.find.as_ref().is_some_and(|find| find.open)
    }

    /// The dots Find found, in id order; none while it is closed.
    pub fn found(&self) -> &[usize] {
        match &self.find {
            Some(find) if find.open => &find.found,
            _ => &[],
        }
    }

    /// How much of a dot shows: faint when another group or Find singles out others, dim outside
    /// the nearest of the picked dot or the selection.
    pub fn alpha(&self, ix: usize) -> f32 {
        self.shade().alpha(ix, self.inks[ix])
    }

    fn shade(&self) -> Shade {
        let finding = self.find.as_ref().filter(|find| find.open && find.text);
        Shade {
            focus: self.focus,
            found: finding.map(|find| find.lit.clone()),
            selected: self.selected.clone(),
            near: self.near.clone(),
            reach: self.graph.as_ref().and_then(|graph| graph.reach.clone()),
        }
    }

    /// Color by changed: the dots are colored again from the payloads in memory. The group singled
    /// out was one of the old key.
    pub fn set_color_by(&mut self, key: Option<String>, cx: &mut Context<Self>) {
        let key = key.filter(|key| self.keys.contains(key));
        if key == self.color_by {
            return;
        }
        self.coloring = point_map::coloring(&self.payloads, key.as_deref());
        self.inks = self.coloring.inks.clone().into();
        self.color_by = key;
        self.focus = None;
        if let Some(graph) = &mut self.graph {
            graph.hidden.clear();
            self.relines();
        }
        cx.notify();
    }

    /// The point a dot stands for, as the panel shows it, from the payload read with the map.
    pub fn point(&self, ix: usize) -> Option<QdPoint> {
        let id = self.map.ids().get(ix)?.clone();
        let payload = self.map.payloads.get(ix)?.clone();
        Some(QdPoint {
            id,
            keys: self.payloads.get(ix).map_or(0, Map::len),
            payload,
            vectors: Vec::new(),
        })
    }

    /// A dot picked shows lines to its nearest; the panel shows it.
    pub fn pick(&mut self, picked: Option<usize>, cx: &mut Context<Self>) {
        let picked = picked.filter(|ix| *ix < self.places.len() && self.is_shown(*ix));
        if picked != self.picked && self.graph.is_some() {
            self.picked = picked;
            if picked.is_none()
                && let Some(graph) = &mut self.graph
            {
                graph.steps = 0;
            }
            self.refocus();
            cx.notify();
        } else if picked != self.picked {
            self.picked = picked;
            self.nearest = match picked {
                Some(ix) => point_map::nearest(&self.map.neighbours, ix).into(),
                None => Rc::default(),
            };
            self.near = picked.map(|ix| {
                let mut near = vec![false; self.places.len()];
                near[ix] = true;
                for at in self.nearest.iter() {
                    near[*at] = true;
                }
                near.into()
            });
            cx.notify();
        }
        cx.emit(ChartEvent::Picked(picked));
    }

    /// A group of the legend singled out, or all of them again when it was.
    pub fn focus_group(&mut self, group: Group, cx: &mut Context<Self>) {
        self.focus = (self.focus != Some(group)).then_some(group);
        cx.notify();
    }

    pub fn fit(&mut self, cx: &mut Context<Self>) {
        self.set_view(self.fit, cx);
    }

    /// `−`, `+` and their keys: the next zoom around the middle.
    pub fn step_zoom(&mut self, closer: bool, cx: &mut Context<Self>) {
        self.set_view(self.view.stepped(closer, self.fit), cx);
    }

    pub fn zoom_percent(&self) -> u32 {
        self.view.percent(self.fit)
    }

    fn set_view(&mut self, view: MapView, cx: &mut Context<Self>) {
        if view != self.view {
            self.view = view;
            self.hover = None;
            cx.notify();
        }
    }

    /// `⌘F`: the field takes the focus, its text selected.
    pub fn show_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.haystacks.is_none() {
            let haystacks = self
                .map
                .ids()
                .iter()
                .zip(&self.payloads)
                .map(|(id, payload)| point_map::haystack(id, payload))
                .collect();
            self.haystacks = Some(Rc::new(haystacks));
        }
        let find = match &mut self.find {
            Some(find) => find,
            None => {
                let query =
                    cx.new(|cx| InputState::new(window, cx).placeholder(t!("find.placeholder")));
                let events = cx.subscribe_in(
                    &query,
                    window,
                    |this, _, event: &InputEvent, _, cx| match event {
                        InputEvent::Change => this.refind(cx),
                        InputEvent::PressEnter {
                            secondary: false,
                            shift,
                        } => this.step_find(!shift, cx),
                        _ => {}
                    },
                );
                self.find.insert(MapFind {
                    query,
                    open: false,
                    found: Vec::new(),
                    lit: Rc::default(),
                    text: false,
                    at: None,
                    back: None,
                    _events: events,
                })
            }
        };
        let typing = find.query.focus_handle(cx).is_focused(window);
        if !typing {
            find.back = window.focused(cx);
        }
        find.open = true;
        find.query.update(cx, |query, cx| {
            query.focus(window, cx);
            query.select_all(window, cx);
        });
        self.refind(cx);
    }

    /// `Esc` in the field, and the last `Esc` of the map: the text stays for the next `⌘F`.
    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(find) = self.find.as_mut().filter(|find| find.open) else {
            return;
        };
        find.open = false;
        find.at = None;
        if let Some(back) = find.back.take() {
            window.focus(&back, cx);
        }
        cx.notify();
    }

    fn refind(&mut self, cx: &mut Context<Self>) {
        let (Some(find), Some(haystacks)) = (&mut self.find, &self.haystacks) else {
            return;
        };
        let text = find.query.read(cx).value().to_string();
        find.found = point_map::found(haystacks, &text);
        find.text = !text.trim().is_empty();
        let mut lit = vec![false; self.places.len()];
        for ix in &find.found {
            lit[*ix] = true;
        }
        find.lit = lit.into();
        find.at = None;
        cx.notify();
    }

    /// `↵`, `⇧↵`, `⌘G`: the next dot found, brought into sight and opened in the panel.
    pub fn step_find(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(find) = self.find.as_mut().filter(|find| find.open) else {
            return;
        };
        let found = find.found.len();
        if found == 0 {
            return;
        }
        let at = match find.at {
            None if forward => 0,
            None => found - 1,
            Some(at) if forward => (at + 1) % found,
            Some(at) => (at + found - 1) % found,
        };
        find.at = Some(at);
        let ix = find.found[at];
        let (_, room) = self.room();
        let view = self.view.showing(self.places[ix], room);
        self.set_view(view, cx);
        self.pick(Some(ix), cx);
    }

    /// `Esc` on the map: the selection, then the picked dot, then Find. Whether it took one.
    pub fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.selected.is_some() {
            self.clear_selection(cx);
        } else if self.picked.is_some() {
            self.pick(None, cx);
        } else if self.is_finding() {
            self.close_find(window, cx);
        } else {
            return false;
        }
        true
    }

    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if self.selected.take().is_some() {
            cx.notify();
        }
    }

    fn selected_ids(&self) -> Vec<PointId> {
        let ids = self.map.ids();
        self.selected()
            .into_iter()
            .filter_map(|ix| ids.get(ix).cloned())
            .collect()
    }

    pub fn copy_ids(&self, cx: &mut App) {
        let text = point_map::ids_text(&self.selected_ids());
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    pub fn filter_selected(&mut self, cx: &mut Context<Self>) {
        let ids = self.selected_ids();
        if !ids.is_empty() {
            cx.emit(ChartEvent::Filter(ids));
        }
    }

    /// The dots the lasso `corners` goes round join the selection.
    fn select_inside(&mut self, corners: &[At], cx: &mut Context<Self>) {
        let (_, room) = self.room();
        let (mut low, mut high) = (
            At {
                x: f32::MAX,
                y: f32::MAX,
            },
            At {
                x: f32::MIN,
                y: f32::MIN,
            },
        );
        for corner in corners {
            low = At {
                x: low.x.min(corner.x),
                y: low.y.min(corner.y),
            };
            high = At {
                x: high.x.max(corner.x),
                y: high.y.max(corner.y),
            };
        }
        let mut selected = match &self.selected {
            Some(selected) => selected.to_vec(),
            None => vec![false; self.places.len()],
        };
        let mut any = false;
        for (ix, place) in self.places.iter().enumerate() {
            let at = self.view.to_screen(*place, room);
            let near = (low.x..=high.x).contains(&at.x) && (low.y..=high.y).contains(&at.y);
            if near && point_map::inside(corners, at) && self.is_shown(ix) {
                selected[ix] = true;
            }
            any |= selected[ix];
        }
        self.selected = any.then(|| selected.into());
        cx.notify();
    }

    /// Where the dots go in the window, from the chart's area of the last frame.
    fn room(&self) -> (gpui_kit::Point<Pixels>, At) {
        let area = self.area.get();
        let origin = area.origin + point(px(SIDE), px(TOP));
        (origin, room_of(area.size))
    }

    fn local(&self, at: gpui_kit::Point<Pixels>) -> (At, At) {
        let (origin, room) = self.room();
        let from = at - origin;
        (
            At {
                x: from.x.into(),
                y: from.y.into(),
            },
            room,
        )
    }

    /// The middle of dot `ix` in the window, for a test to click.
    pub fn dot_position(&self, ix: usize) -> Option<gpui_kit::Point<Pixels>> {
        let (origin, room) = self.room();
        let at = self.view.to_screen(*self.places.get(ix)?, room);
        Some(origin + point(px(at.x), px(at.y)))
    }

    pub fn dot_at(&self, at: gpui_kit::Point<Pixels>) -> Option<usize> {
        let (at, room) = self.local(at);
        match &self.graph {
            Some(graph) => self.view.sized_dot_at(&self.places, at, room, |ix| {
                graph.shown[ix].then(|| graph.radii[ix])
            }),
            None => self.view.dot_at(&self.places, at, room),
        }
    }

    /// Ctrl and the wheel, or a pinch: the place under the pointer stays.
    pub fn zoom_by(&mut self, factor: f32, at: gpui_kit::Point<Pixels>, cx: &mut Context<Self>) {
        let (at, room) = self.local(at);
        self.set_view(self.view.zoomed(factor, at, room, self.fit), cx);
    }

    fn scrolled(&mut self, event: &ScrollEvent, window: &Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(window.line_height());
        if event.modifiers.control {
            let factor = (f32::from(delta.y) * WHEEL_ZOOM).exp();
            self.zoom_by(factor, event.position, cx);
            return;
        }
        let (_, room) = self.room();
        self.set_view(self.view.moved(delta.x.into(), delta.y.into(), room), cx);
    }

    /// A press starts a drag that moves the map, or with Shift a lasso.
    fn pressed(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if event.modifiers.shift {
            let (at, _) = self.local(event.position);
            self.lasso = Some(vec![at]);
            self.press = None;
            self.hover = None;
            cx.notify();
            return;
        }
        let laying = self
            .graph
            .as_ref()
            .is_some_and(|graph| graph.laying.is_some());
        let dot = self
            .graph
            .as_ref()
            .filter(|_| !laying)
            .and_then(|_| self.dot_at(event.position));
        self.press = Some(Press {
            at: event.position,
            view: self.view,
            moved: false,
            dot,
        });
    }

    fn moved(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let held = event.pressed_button == Some(MouseButton::Left);
        if self.lasso.is_some() {
            let (at, _) = self.local(event.position);
            if let Some(lasso) = self.lasso.as_mut().filter(|_| held) {
                let last = lasso[lasso.len() - 1];
                if (at.x - last.x).hypot(at.y - last.y) >= point_map::LASSO_STEP {
                    lasso.push(at);
                    cx.notify();
                }
            }
            return;
        }
        let (_, room) = self.room();
        if let Some(press) = &mut self.press
            && held
        {
            let by = event.position - press.at;
            let (dx, dy) = (f32::from(by.x), f32::from(by.y));
            press.moved |= dx.abs() > DRAG_AFTER || dy.abs() > DRAG_AFTER;
            if !press.moved {
                return;
            }
            if let Some(dot) = press.dot {
                let (at, room) = self.local(event.position);
                let mut places = self.places.to_vec();
                places[dot] = self.view.to_place(at, room);
                self.places = places.into();
                cx.notify();
                return;
            }
            let view = press.view.moved(dx, dy, room);
            self.set_view(view, cx);
            return;
        }
        let hover = self.dot_at(event.position);
        if hover != self.hover {
            self.hover = hover;
            cx.notify();
        }
    }

    fn released(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if let Some(lasso) = self.lasso.take() {
            if lasso.len() >= 3 {
                self.select_inside(&lasso, cx);
            } else {
                self.clicked(event.position, cx);
            }
            cx.notify();
            return;
        }
        let Some(press) = self.press.take() else {
            return;
        };
        if !press.moved {
            self.clicked(event.position, cx);
        }
        cx.notify();
    }

    /// A click on a dot picks it; one away from the dots takes the pick and the selection off.
    fn clicked(&mut self, at: gpui_kit::Point<Pixels>, cx: &mut Context<Self>) {
        let picked = self.dot_at(at);
        if picked.is_none() {
            self.clear_selection(cx);
        }
        self.pick(picked, cx);
    }

    /// A press let go outside the chart: a lasso still takes what it went round.
    fn released_out(&mut self, cx: &mut Context<Self>) {
        if let Some(lasso) = self.lasso.take() {
            if lasso.len() >= 3 {
                self.select_inside(&lasso, cx);
            }
            cx.notify();
        }
        if self.press.take().is_some() {
            cx.notify();
        }
    }
}

/// The graph.
impl MapChart {
    fn is_shown(&self, ix: usize) -> bool {
        self.graph
            .as_ref()
            .is_none_or(|graph| graph.shown.get(ix).copied().unwrap_or(true))
    }

    pub fn shape(&self) -> Option<GraphShape> {
        self.graph.as_ref().map(|graph| graph.shape)
    }

    pub fn dot_size(&self) -> Option<DotSize> {
        self.graph.as_ref().map(|graph| graph.dot_size)
    }

    pub fn label(&self) -> Option<&GraphLabel> {
        self.graph.as_ref().map(|graph| &graph.label)
    }

    pub fn hidden(&self) -> &[Group] {
        self.graph.as_ref().map_or(&[], |graph| &graph.hidden)
    }

    /// Focus: 0 for All.
    pub fn focus_steps(&self) -> usize {
        self.graph.as_ref().map_or(0, |graph| graph.steps)
    }

    pub fn is_laying(&self) -> bool {
        self.graph
            .as_ref()
            .is_some_and(|graph| graph.laying.is_some())
    }

    /// The points the Run read: those after came from Add 10 similar.
    pub fn sampled(&self) -> usize {
        self.graph
            .as_ref()
            .map_or(self.places.len(), |graph| graph.sampled)
    }

    /// The lines drawn, each a pair of dots, the lower first.
    pub fn lines(&self) -> &[(u32, u32)] {
        self.graph.as_ref().map_or(&[], |graph| &graph.lines)
    }

    /// The dashed lines of Add 10 similar: from the point it was asked for to each it found.
    pub fn added_lines(&self) -> Vec<(usize, usize)> {
        self.graph.as_ref().map_or(Vec::new(), |graph| {
            graph
                .added
                .iter()
                .map(|(a, b, _)| (*a as usize, *b as usize))
                .collect()
        })
    }

    /// The dots a line joins to the picked one.
    pub fn linked(&self) -> &[usize] {
        self.graph.as_ref().map_or(&[], |graph| &graph.linked)
    }

    /// The dots Focus keeps lit, while it keeps some.
    pub fn reached(&self) -> Option<Vec<usize>> {
        let reach = self.graph.as_ref()?.reach.as_ref()?;
        Some((0..reach.len()).filter(|ix| reach[*ix]).collect())
    }

    pub fn parts(&self) -> usize {
        self.graph.as_ref().map_or(0, |graph| graph.parts)
    }

    pub fn radius(&self, ix: usize) -> f32 {
        self.graph
            .as_ref()
            .and_then(|graph| graph.radii.get(ix).copied())
            .unwrap_or(DOT)
    }

    pub fn places(&self) -> &[[f32; 2]] {
        &self.places
    }

    /// The text by a dot of a graph: its id, a value of its payload, or none.
    pub fn label_of(&self, ix: usize) -> Option<String> {
        let graph = self.graph.as_ref()?;
        let id = self.map.ids().get(ix)?;
        match &graph.label {
            GraphLabel::Id => Some(t!("visualize.tip", id = id.to_string()).into_owned()),
            label => point_map::label_text(label, id, self.payloads.get(ix)?),
        }
    }

    /// The dots with a label: the one most others name as near in each group, the picked one, and
    /// the one under the pointer.
    pub fn labelled(&self) -> Vec<usize> {
        let Some(graph) = &self.graph else {
            return Vec::new();
        };
        let mut dots = point_map::labelled(&self.inks, &graph.all.links_in, &graph.shown);
        for ix in self.picked.into_iter().chain(self.hover) {
            if !dots.contains(&ix) {
                dots.push(ix);
            }
        }
        dots.retain(|ix| self.is_shown(*ix) && self.label_of(*ix).is_some());
        dots
    }

    /// The lines that join dots both shown: those drawn and the dashed ones.
    fn joined(graph: &Graph) -> Vec<(u32, u32)> {
        let shown = |at: u32| graph.shown.get(at as usize).copied().unwrap_or(true);
        graph
            .lines
            .iter()
            .copied()
            .chain(
                graph
                    .added
                    .iter()
                    .filter(|(a, b, _)| shown(*a) && shown(*b))
                    .map(|(a, b, _)| (*a, *b)),
            )
            .collect()
    }

    /// The lines drawn, the dots shown and their sizes, after the shape, a group hidden, or points
    /// added.
    fn relines(&mut self) {
        let n = self.places.len();
        {
            let inks = &self.inks;
            let Some(graph) = &mut self.graph else {
                return;
            };
            let shown: Vec<bool> = (0..n)
                .map(|ix| !graph.hidden.iter().any(|group| group.holds(inks[ix])))
                .collect();
            let lines = if graph.hidden.is_empty() {
                graph.all.lines.clone()
            } else {
                graph_lines_shown(&self.map.neighbours, graph.shape, &shown).lines
            };
            let most = graph.all.links_in.iter().copied().max().unwrap_or(0);
            graph.radii = (0..n)
                .map(|ix| match graph.dot_size {
                    DotSize::LinksIn => point_map::graph_radius(
                        graph.all.links_in.get(ix).copied().unwrap_or(0),
                        most,
                    ),
                    DotSize::Same => DOT,
                })
                .collect();
            graph.lines = lines.iter().map(|edge| (edge.a, edge.b)).collect();
            graph.shown = shown.into();
            let joined = Self::joined(graph);
            graph.parts = point_map::parts(&graph.shown, &joined);
        }
        self.refocus();
    }

    /// The dots joined to the picked one, and those Focus keeps lit.
    fn refocus(&mut self) {
        let n = self.places.len();
        let picked = self.picked;
        let Some(graph) = &mut self.graph else {
            return;
        };
        let joined = Self::joined(graph);
        graph.linked = match picked {
            Some(ix) => {
                let ix = ix as u32;
                let mut linked: Vec<usize> = joined
                    .iter()
                    .filter_map(|&(a, b)| match (a == ix, b == ix) {
                        (true, _) => Some(b as usize),
                        (_, true) => Some(a as usize),
                        _ => None,
                    })
                    .collect();
                linked.sort_unstable();
                linked.dedup();
                linked.into()
            }
            None => Rc::default(),
        };
        graph.reach = picked
            .filter(|_| graph.steps > 0)
            .map(|ix| point_map::reach(n, &joined, ix, graph.steps).into());
    }

    /// Focus: 0 for All. Without a picked dot only All is offered.
    pub fn set_steps(&mut self, steps: usize, cx: &mut Context<Self>) {
        let picked = self.picked.is_some();
        let Some(graph) = &mut self.graph else {
            return;
        };
        let steps = if picked { steps.min(FOCUS) } else { 0 };
        if steps != graph.steps {
            graph.steps = steps;
            self.refocus();
            cx.notify();
        }
    }

    /// The eye of a group: its dots and their lines go, and come back where they were; nothing is
    /// placed again.
    pub fn toggle_hidden(&mut self, group: Group, cx: &mut Context<Self>) {
        let Some(graph) = &mut self.graph else {
            return;
        };
        match graph.hidden.iter().position(|known| *known == group) {
            Some(at) => {
                graph.hidden.remove(at);
            }
            None => graph.hidden.push(group),
        }
        self.relines();
        if self.picked.is_some_and(|ix| !self.is_shown(ix)) {
            self.pick(None, cx);
        }
        if self.hover.is_some_and(|ix| !self.is_shown(ix)) {
            self.hover = None;
        }
        cx.notify();
    }

    pub fn set_label(&mut self, label: GraphLabel, cx: &mut Context<Self>) {
        if let Some(graph) = &mut self.graph
            && graph.label != label
        {
            graph.label = label;
            cx.notify();
        }
    }

    /// Dot size: by Links in, or all the same.
    pub fn set_dot_size(&mut self, size: DotSize, cx: &mut Context<Self>) {
        let Some(graph) = &mut self.graph else {
            return;
        };
        if graph.dot_size != size {
            graph.dot_size = size;
            self.relines();
            cx.emit(ChartEvent::DotSize(size));
            cx.notify();
        }
    }

    /// Links: All or Tree, placed again without the server.
    pub fn set_tree(&mut self, tree: bool, cx: &mut Context<Self>) {
        let Some(shape) = self.shape().filter(|shape| shape.tree != tree) else {
            return;
        };
        cx.emit(ChartEvent::Tree(tree));
        self.lay_out(GraphShape { tree, ..shape }, cx);
    }

    /// Links each: the first entries of each row the server gave, placed again without the server.
    pub fn set_links(&mut self, links: usize, cx: &mut Context<Self>) {
        let Some(shape) = self.shape().filter(|shape| shape.links != links) else {
            return;
        };
        self.lay_out(GraphShape { links, ..shape }, cx);
    }

    /// Lay out again: every dot from the start, those Add 10 similar brought too; the drags go.
    pub fn lay_out_again(&mut self, cx: &mut Context<Self>) {
        if let Some(shape) = self.shape() {
            self.lay_out(shape, cx);
        }
    }

    fn lay_out(&mut self, shape: GraphShape, cx: &mut Context<Self>) {
        let Some(graph) = &mut self.graph else {
            return;
        };
        graph.shape = shape;
        graph.all = graph_lines(&self.map.neighbours, shape);
        self.relines();
        self.place(Vec::new(), cx);
        cx.notify();
    }

    /// Places the dots by force on a blocking thread of the engine's runtime: all of them, or
    /// only those without a place in `pins`.
    fn place(&mut self, pins: Vec<Option<[f32; 2]>>, cx: &mut Context<Self>) {
        let n = self.places.len();
        let Some(graph) = &mut self.graph else {
            return;
        };
        let lines: Vec<Edge> = graph
            .all
            .lines
            .iter()
            .cloned()
            .chain(graph.added.iter().map(|&(a, b, _)| Edge {
                a,
                b,
                closeness: 0.,
            }))
            .collect();
        let pinned = !pins.is_empty();
        let runtime = cx.global::<EngineBridge>().runtime();
        let mut run = {
            let _inside = runtime.enter();
            place_graph(n, lines, pins)
        };
        let task = cx.spawn(async move |this, cx| {
            loop {
                // Without pins the snapshots are in 0..=1, as the result.
                if !pinned
                    && let MapStage::Placing {
                        places: Some(places),
                        ..
                    } = run.stage()
                    && this
                        .update(cx, |this, cx| this.placing(&places, cx))
                        .is_err()
                {
                    return;
                }
                if !run.changed().await {
                    break;
                }
            }
            let placed = run.finish().await;
            let _ = this.update(cx, |this, cx| this.placed(placed, cx));
        });
        graph.laying = Some(Laying {
            pinned,
            since: Instant::now(),
            _task: task,
        });
        cx.emit(ChartEvent::Busy);
    }

    fn placing(&mut self, places: &[[f32; 2]], cx: &mut Context<Self>) {
        if places.len() != self.places.len() {
            return;
        }
        self.places = places.into();
        self.fit = MapView::fit(&self.places);
        self.view = self.fit;
        self.hover = None;
        cx.notify();
    }

    fn placed(&mut self, placed: qd_core::Result<Vec<[f32; 2]>>, cx: &mut Context<Self>) {
        let Some(graph) = &mut self.graph else {
            return;
        };
        let Some(laying) = graph.laying.take() else {
            return;
        };
        graph.laid = laying.since.elapsed();
        if let Ok(places) = placed
            && places.len() == self.places.len()
        {
            self.places = places.into();
            self.fit = MapView::fit(&self.places);
            if !laying.pinned {
                self.view = self.fit;
            }
            self.hover = None;
        }
        cx.emit(ChartEvent::Busy);
        cx.notify();
    }

    /// What Add 10 similar found near `from`: a point already shown gets a dashed line, a new one
    /// comes hollow with a dashed line to `from` only; the old dots stay where they are.
    pub fn add_similar(&mut self, from: usize, found: Vec<SimilarPoint>, cx: &mut Context<Self>) {
        let old = self.places.len();
        if self.graph.is_none() || from >= old {
            return;
        }
        let read: Vec<String> = found.iter().map(|point| point.payload.clone()).collect();
        let parsed = point_map::parse(&read);
        let mut at: HashMap<PointId, usize> = self
            .map
            .ids()
            .iter()
            .cloned()
            .enumerate()
            .map(|(ix, id)| (id, ix))
            .collect();
        let Some(graph) = &mut self.graph else {
            return;
        };
        let mut added = graph.added.to_vec();
        let mut places = self.places.to_vec();
        let (mut new, mut known) = (0, 0);
        for (point, payload) in found.into_iter().zip(parsed) {
            let to = match at.get(&point.id) {
                Some(&to) if to == from => continue,
                Some(&to) => {
                    known += 1;
                    to
                }
                None => {
                    let to = self.map.neighbours.ids.len();
                    at.insert(point.id.clone(), to);
                    self.map.neighbours.ids.push(point.id);
                    self.map.payloads.push(point.payload);
                    self.payloads.push(payload);
                    places.push(places[from]);
                    new += 1;
                    to
                }
            };
            let pair = (from.min(to) as u32, from.max(to) as u32);
            let lined = graph
                .all
                .lines
                .iter()
                .any(|edge| (edge.a.min(edge.b), edge.a.max(edge.b)) == pair)
                || added.iter().any(|(a, b, _)| (*a.min(b), *a.max(b)) == pair);
            if !lined {
                added.push((from as u32, to as u32, point.score));
            }
        }
        graph.added = added.into();
        graph.last_added = Some(Added {
            to: self.map.neighbours.ids[from].clone(),
            new,
            known,
        });
        graph.all = graph_lines(&self.map.neighbours, graph.shape);
        let n = places.len();
        self.places = places.into();
        self.keys = point_map::keys(&self.payloads);
        self.coloring =
            point_map::coloring_kept(&self.payloads, self.color_by.as_deref(), &self.coloring);
        self.inks = self.coloring.inks.clone().into();
        if let Some(selected) = &self.selected {
            let mut grown = selected.to_vec();
            grown.resize(n, false);
            self.selected = Some(grown.into());
        }
        if self.haystacks.take().is_some() {
            let haystacks = self
                .map
                .ids()
                .iter()
                .zip(&self.payloads)
                .map(|(id, payload)| point_map::haystack(id, payload))
                .collect();
            self.haystacks = Some(Rc::new(haystacks));
            self.refind(cx);
        }
        self.relines();
        if new > 0 {
            let pins = (0..n)
                .map(|ix| (ix < old).then(|| self.places[ix]))
                .collect();
            self.place(pins, cx);
        }
        cx.notify();
    }

    /// What the panel shows of dot `ix` beside its payload.
    pub fn graph_note(&self, ix: usize, busy: bool, cx: &App) -> Option<GraphNote> {
        let graph = self.graph.as_ref()?;
        let id = self.map.ids().get(ix)?;
        let palette = Palette::new(cx);
        let name = |dot: usize| -> SharedString {
            match self.label_of(dot) {
                Some(text) => text.into(),
                None => {
                    let id = self.map.ids().get(dot).map(ToString::to_string);
                    t!("visualize.tip", id = id.unwrap_or_default()).into()
                }
            }
        };
        let row = |dot: usize, score: f32| NearRow {
            dot,
            text: name(dot),
            score: format!("{score:.3}").into(),
            ink: palette.ink(self.inks[dot]),
        };
        let nearest: Vec<NearRow> = if ix < graph.sampled {
            point_map::nearest_scored(&self.map.neighbours, ix, graph.shape.links)
                .into_iter()
                .map(|(dot, score)| row(dot, score))
                .collect()
        } else {
            graph
                .added
                .iter()
                .filter(|(_, to, _)| *to as usize == ix)
                .map(|(from, _, score)| row(*from as usize, *score))
                .collect()
        };
        let named_by = (ix < graph.sampled).then(|| {
            let named = graph.all.links_in.get(ix).copied().unwrap_or(0) as usize;
            let point = t!("visualize.tip", id = id.to_string()).into_owned();
            let points = count(graph.sampled);
            let links = graph.shape.links;
            let (title, text) = match named {
                0 => (
                    t!("visualize.named_none"),
                    t!(
                        "visualize.named_none_text",
                        points = points,
                        point = point,
                        links = links
                    ),
                ),
                1 => (
                    t!("visualize.named_one"),
                    t!(
                        "visualize.named_one_text",
                        points = points,
                        point = point,
                        links = links
                    ),
                ),
                named => (
                    t!("visualize.named", count = count(named)),
                    t!(
                        "visualize.named_text",
                        count = count(named),
                        points = points,
                        point = point,
                        links = links
                    ),
                ),
            };
            let text = match self.standing_text(ix) {
                Some(standing) => format!("{text} {standing}"),
                None => text.into_owned(),
            };
            NamedBy {
                title: title.into(),
                text: text.into(),
            }
        });
        Some(GraphNote {
            measure: self.facts.measure.clone().map(Into::into),
            nearest,
            named_by,
            busy: busy || graph.laying.is_some(),
        })
    }

    /// Where a point stands among the groups of a key of text: in the middle of its own, or between
    /// it and others.
    fn standing_text(&self, ix: usize) -> Option<String> {
        let graph = self.graph.as_ref()?;
        let Legend::Values { values, .. } = &self.coloring.legend else {
            return None;
        };
        let at = ix as u32;
        let linked: Vec<usize> = graph
            .all
            .lines
            .iter()
            .filter_map(|edge| match (edge.a == at, edge.b == at) {
                (true, _) => Some(edge.b as usize),
                (_, true) => Some(edge.a as usize),
                _ => None,
            })
            .collect();
        if linked.is_empty() {
            return None;
        }
        let (own, others) = point_map::standing(ix, &linked, &self.inks)?;
        let name = |group: Group| match group {
            Group::Value(at) => values
                .get(at as usize)
                .map(|(value, _)| value.clone())
                .unwrap_or_default(),
            Group::Other => t!("visualize.other").into_owned(),
            Group::Missing => {
                let key = self.color_by.clone().unwrap_or_default();
                t!("visualize.no_key", key = key).into_owned()
            }
        };
        Some(if others.is_empty() {
            t!("visualize.sits_in", group = name(own)).into_owned()
        } else {
            let others: Vec<String> = others.into_iter().map(name).collect();
            t!(
                "visualize.links_groups",
                group = name(own),
                others = and_list(&others)
            )
            .into_owned()
        })
    }

    /// The lines over the graph: what Focus keeps, Tree, Add 10 similar, the hidden groups.
    fn graph_notes(&self) -> Vec<(&'static str, SharedString)> {
        let Some(graph) = &self.graph else {
            return Vec::new();
        };
        let points = count(graph.sampled);
        let shown = graph.shown.iter().filter(|shown| **shown).count();
        let mut notes = Vec::new();
        if let Some(reach) = &graph.reach {
            let lit = (0..reach.len())
                .filter(|ix| reach[*ix] && graph.shown[*ix])
                .count();
            let text = t!("visualize.focus_lit", lit = count(lit), points = points);
            notes.push(("graph-focus-note", text.into()));
        }
        if graph.shape.tree {
            let text = match graph.parts {
                1 => t!("visualize.tree_one", links = count(graph.lines.len())),
                parts => t!(
                    "visualize.tree",
                    links = count(graph.lines.len()),
                    parts = count(parts)
                ),
            };
            notes.push(("graph-tree-note", text.into()));
        }
        if let Some(added) = &graph.last_added {
            let point = t!("visualize.tip", id = added.to.to_string()).into_owned();
            let text = match (added.new, added.known) {
                (0, 0) => t!("visualize.added_nothing").into_owned(),
                (1, _) => t!("visualize.added_one", point = point).into_owned(),
                (new, 0) => t!("visualize.added", count = count(new), point = point).into_owned(),
                (0, known) => t!("visualize.added_none", known = count(known)).into_owned(),
                (new, known) => t!(
                    "visualize.added_some",
                    count = count(new),
                    known = count(known),
                    point = point
                )
                .into_owned(),
            };
            notes.push(("graph-added-note", text.into()));
        }
        if !graph.hidden.is_empty() {
            let names: Vec<String> = graph
                .hidden
                .iter()
                .map(|group| self.group_name(*group))
                .collect();
            let text = t!(
                "visualize.hidden",
                groups = names.join(", "),
                shown = count(shown),
                points = count(graph.shown.len())
            );
            notes.push(("graph-hidden-note", text.into()));
        }
        notes
    }

    fn group_name(&self, group: Group) -> String {
        match (group, &self.coloring.legend) {
            (Group::Value(at), Legend::Values { values, .. }) => values
                .get(at as usize)
                .map(|(value, _)| value.clone())
                .unwrap_or_default(),
            (Group::Other, _) => t!("visualize.other").into_owned(),
            (Group::Missing, _) => {
                let key = self.color_by.clone().unwrap_or_default();
                t!("visualize.no_key", key = key).into_owned()
            }
            _ => String::new(),
        }
    }
}

/// `a`, `a and b`, `a, b and c`.
fn and_list(names: &[String]) -> String {
    match names.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => {
            t!("visualize.and", first = rest.join(", "), last = last).into_owned()
        }
    }
}

/// The colors of the dots, those of the environments.
struct Palette {
    values: [Hsla; point_map::COLORED],
    gray: Hsla,
    one: Hsla,
    low: u32,
    high: u32,
}

/// The order the values of a key take their colors, those of the environments; there are seven
/// besides gray, so the eighth is the text color.
const VALUE_COLORS: [EnvironmentColor; 7] = [
    EnvironmentColor::Blue,
    EnvironmentColor::Red,
    EnvironmentColor::Orange,
    EnvironmentColor::Green,
    EnvironmentColor::Purple,
    EnvironmentColor::Teal,
    EnvironmentColor::Amber,
];

impl Palette {
    fn new(cx: &App) -> Self {
        let dark = Theme::global(cx).is_dark();
        let rgba = |environment| theme::environment_rgba(environment, dark);
        let mut values = [color(tokens(cx).fg); point_map::COLORED];
        for (value, environment) in values.iter_mut().zip(VALUE_COLORS) {
            *value = color(rgba(environment));
        }
        Self {
            values,
            gray: color(rgba(EnvironmentColor::Gray)),
            one: color(rgba(EnvironmentColor::Blue)),
            low: rgba(EnvironmentColor::Blue),
            high: rgba(EnvironmentColor::Red),
        }
    }

    fn ink(&self, ink: Ink) -> Hsla {
        match ink {
            Ink::One => self.one,
            Ink::Value(at) => self.values[(at as usize).min(point_map::COLORED - 1)],
            Ink::Other | Ink::Missing => self.gray,
            Ink::Number(along) => color(mix(self.low, self.high, along)),
        }
    }
}

/// `0xRRGGBBAA` from `low` at 0 to `high` at 1.
fn mix(low: u32, high: u32, along: f32) -> u32 {
    let along = along.clamp(0., 1.);
    [24, 16, 8, 0].into_iter().fold(0, |out, shift| {
        let (a, b) = ((low >> shift) & 0xFF, (high >> shift) & 0xFF);
        let mixed = (a as f32 + (b as f32 - a as f32) * along).round() as u32;
        out | (mixed << shift)
    })
}

/// How much of each dot shows.
#[derive(Clone, Default)]
struct Shade {
    focus: Option<Group>,
    found: Option<Rc<[bool]>>,
    selected: Option<Rc<[bool]>>,
    near: Option<Rc<[bool]>>,
    /// The dots Focus of a graph keeps lit.
    reach: Option<Rc<[bool]>>,
}

impl Shade {
    fn alpha(&self, ix: usize, ink: Ink) -> f32 {
        let out = |lit: &Option<Rc<[bool]>>| {
            lit.as_ref()
                .is_some_and(|lit| !lit.get(ix).copied().unwrap_or(false))
        };
        if self.focus.is_some_and(|group| !group.holds(ink)) || out(&self.found) || out(&self.reach)
        {
            FAINT
        } else if out(&self.selected) || out(&self.near) {
            DIM
        } else {
            1.
        }
    }
}

/// What a frame of the map paints.
struct Painted {
    places: Rc<[[f32; 2]]>,
    inks: Rc<[Ink]>,
    view: MapView,
    palette: Rc<Palette>,
    shade: Shade,
    picked: Option<usize>,
    nearest: Rc<[usize]>,
    lasso: Option<Rc<[At]>>,
    /// The lines, the rings and the lasso.
    ink: Hsla,
    graph: Option<GraphPaint>,
}

/// What a frame of a graph paints beside the dots.
struct GraphPaint {
    lines: Rc<[(u32, u32)]>,
    added: Rc<[(u32, u32, f32)]>,
    shown: Rc<[bool]>,
    radii: Rc<[f32]>,
    /// Dots from here on came from Add 10 similar, and are hollow.
    sampled: usize,
    linked: Rc<[usize]>,
    edge: Hsla,
    hollow: Hsla,
}

/// The dots in one layer: those faded first, then the lines, then the others, gray before colored,
/// so a colored dot is never under a gray one; then the rings. One layer: the scene orders it once,
/// not each of thousands of dots that overlap.
fn paint_map(bounds: Bounds<Pixels>, painted: &Painted, window: &mut Window) {
    let origin = bounds.origin + point(px(SIDE), px(TOP));
    let room = At {
        x: (f32::from(bounds.size.width) - 2. * SIDE).max(1.),
        y: (f32::from(bounds.size.height) - TOP - BOTTOM).max(1.),
    };
    let (width, height) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    let Painted {
        places,
        inks,
        view,
        palette,
        shade,
        picked,
        nearest,
        lasso,
        ink,
        ..
    } = painted;
    let at = |ix: usize| view.to_screen(places[ix], room);
    let seen = |at: At, by: f32| {
        let (x, y) = (at.x + SIDE, at.y + TOP);
        x >= -by && y >= -by && x <= width + by && y <= height + by
    };
    let spot = |at: At| origin + point(px(at.x), px(at.y));
    let square = |at: At, radius: f32| {
        Bounds::new(
            origin + point(px(at.x - radius), px(at.y - radius)),
            size(px(2. * radius), px(2. * radius)),
        )
    };
    let alphas: Vec<f32> = (0..places.len())
        .map(|ix| shade.alpha(ix, inks[ix]))
        .collect();
    let gray = |ix: usize| matches!(inks[ix], Ink::Other | Ink::Missing);
    let dot = |ix: usize, window: &mut Window| {
        let at = at(ix);
        if !seen(at, DOT) {
            return;
        }
        let fill_ink = palette.ink(inks[ix]).opacity(alphas[ix]);
        // A border as wide as the radius leaves no interior, so the scene keeps the dot as one quad
        // rather than splitting it into a middle and four strips.
        window.paint_quad(
            fill(square(at, DOT), fill_ink)
                .corner_radii(Corners::all(px(DOT)))
                .border_widths(Edges::all(px(DOT)))
                .border_color(fill_ink),
        );
    };
    let ring = |ix: usize, (radius, line): (f32, f32), window: &mut Window| {
        let at = at(ix);
        if !seen(at, radius) {
            return;
        }
        window.paint_quad(
            outline(square(at, radius), *ink, BorderStyle::Solid)
                .border_widths(Edges::all(px(line)))
                .corner_radii(Corners::all(px(radius))),
        );
    };
    window.paint_layer(|window| {
        for lit in [false, true] {
            if lit && let Some(from) = picked.filter(|_| !nearest.is_empty()) {
                let mut lines = PathBuilder::stroke(px(LINE));
                for to in nearest.iter() {
                    lines.move_to(spot(at(from)));
                    lines.line_to(spot(at(*to)));
                }
                if let Ok(lines) = lines.build() {
                    window.paint_path(lines, ink.opacity(LINE_ALPHA));
                }
            }
            for grays in [true, false] {
                for (ix, alpha) in alphas.iter().enumerate() {
                    if (*alpha >= 1.) == lit && gray(ix) == grays {
                        dot(ix, window);
                    }
                }
            }
        }
        if let Some(found) = &shade.found {
            for ix in (0..places.len()).filter(|ix| found[*ix]) {
                ring(ix, FOUND_RING, window);
            }
        }
        if let Some(selected) = &shade.selected {
            for ix in (0..places.len()).filter(|ix| selected[*ix]) {
                ring(ix, SELECTED_RING, window);
            }
        }
        for ix in nearest.iter() {
            ring(*ix, NEAR_RING, window);
        }
        if let Some(ix) = picked {
            ring(*ix, PICKED_RING, window);
        }
        paint_lasso(lasso.as_deref(), origin, *ink, window);
    });
}

/// The path of a Shift + drag, from the corner of the dots' area.
fn paint_lasso(
    lasso: Option<&[At]>,
    origin: gpui_kit::Point<Pixels>,
    ink: Hsla,
    window: &mut Window,
) {
    let Some(lasso) = lasso.filter(|lasso| lasso.len() > 1) else {
        return;
    };
    let corners: Vec<gpui_kit::Point<Pixels>> = lasso
        .iter()
        .map(|at| origin + point(px(at.x), px(at.y)))
        .collect();
    let mut area = PathBuilder::fill();
    area.add_polygon(&corners, true);
    if let Ok(area) = area.build() {
        window.paint_path(area, ink.opacity(LASSO_FILL));
    }
    let mut edge = PathBuilder::stroke(px(LINE)).dash_array(&[px(5.), px(4.)]);
    edge.add_polygon(&corners, true);
    if let Ok(edge) = edge.build() {
        window.paint_path(edge, ink);
    }
}

/// A graph in one layer, as [`paint_map`]: the lines, faint ones first, the dashed ones of
/// Add 10 similar, the picked dot's lines bolder; then the dots, sized by Links in, those Add
/// 10 similar brought hollow; then the rings. A hidden group's dots and lines are not drawn.
fn paint_graph(bounds: Bounds<Pixels>, painted: &Painted, graph: &GraphPaint, window: &mut Window) {
    let origin = bounds.origin + point(px(SIDE), px(TOP));
    let room = At {
        x: (f32::from(bounds.size.width) - 2. * SIDE).max(1.),
        y: (f32::from(bounds.size.height) - TOP - BOTTOM).max(1.),
    };
    let (width, height) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    let Painted {
        places,
        inks,
        view,
        palette,
        shade,
        picked,
        lasso,
        ink,
        ..
    } = painted;
    let n = places.len();
    let shown = |ix: usize| graph.shown.get(ix).copied().unwrap_or(true);
    let radius = |ix: usize| graph.radii.get(ix).copied().unwrap_or(DOT);
    let screen: Vec<At> = (0..n).map(|ix| view.to_screen(places[ix], room)).collect();
    let seen = |at: At, by: f32| {
        let (x, y) = (at.x + SIDE, at.y + TOP);
        x >= -by && y >= -by && x <= width + by && y <= height + by
    };
    let spot = |ix: usize| origin + point(px(screen[ix].x), px(screen[ix].y));
    let square = |at: At, radius: f32| {
        Bounds::new(
            origin + point(px(at.x - radius), px(at.y - radius)),
            size(px(2. * radius), px(2. * radius)),
        )
    };
    let alphas: Vec<f32> = (0..n)
        .map(|ix| {
            if shown(ix) {
                shade.alpha(ix, inks[ix])
            } else {
                0.
            }
        })
        .collect();
    let touches = |a: u32, b: u32| picked.is_some_and(|ix| a as usize == ix || b as usize == ix);
    let gray = |ix: usize| matches!(inks[ix], Ink::Other | Ink::Missing);
    window.paint_layer(|window| {
        let mut faint = (PathBuilder::stroke(px(GRAPH_LINE)), false);
        let mut lit = (PathBuilder::stroke(px(GRAPH_LINE)), false);
        let mut bold = (PathBuilder::stroke(px(PICKED_LINE)), false);
        for &(a, b) in graph.lines.iter() {
            let (a, b) = (a as usize, b as usize);
            if a >= n || b >= n || !shown(a) || !shown(b) {
                continue;
            }
            let path = if touches(a as u32, b as u32) {
                &mut bold
            } else if alphas[a] >= 1. && alphas[b] >= 1. {
                &mut lit
            } else {
                &mut faint
            };
            path.0.move_to(spot(a));
            path.0.line_to(spot(b));
            path.1 = true;
        }
        let mut dashed = (
            PathBuilder::stroke(px(LINE)).dash_array(&[px(4.), px(3.)]),
            false,
        );
        for &(a, b, _) in graph.added.iter() {
            let (a, b) = (a as usize, b as usize);
            if a >= n || b >= n || !shown(a) || !shown(b) {
                continue;
            }
            dashed.0.move_to(spot(a));
            dashed.0.line_to(spot(b));
            dashed.1 = true;
        }
        for ((path, any), color) in [
            (faint, graph.edge.opacity(FAINT * 2.)),
            (lit, graph.edge),
            (dashed, ink.opacity(LINE_ALPHA)),
            (bold, *ink),
        ] {
            if any && let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        }
        let dot = |ix: usize, window: &mut Window| {
            let (at, radius) = (screen[ix], radius(ix));
            if !seen(at, radius) {
                return;
            }
            let fill_ink = palette.ink(inks[ix]).opacity(alphas[ix]);
            if ix >= graph.sampled {
                window.paint_quad(
                    fill(square(at, radius), graph.hollow.opacity(alphas[ix]))
                        .corner_radii(Corners::all(px(radius)))
                        .border_widths(Edges::all(px(HOLLOW)))
                        .border_color(fill_ink),
                );
                return;
            }
            // As in `paint_map`: one quad, no interior to split off.
            window.paint_quad(
                fill(square(at, radius), fill_ink)
                    .corner_radii(Corners::all(px(radius)))
                    .border_widths(Edges::all(px(radius)))
                    .border_color(fill_ink),
            );
        };
        for lit in [false, true] {
            for grays in [true, false] {
                for (ix, alpha) in alphas.iter().enumerate() {
                    if *alpha > 0. && (*alpha >= 1.) == lit && gray(ix) == grays {
                        dot(ix, window);
                    }
                }
            }
        }
        let ring = |ix: usize, (by, line): (f32, f32), window: &mut Window| {
            if !shown(ix) {
                return;
            }
            let (at, radius) = (screen[ix], radius(ix) + by - DOT);
            if !seen(at, radius) {
                return;
            }
            window.paint_quad(
                outline(square(at, radius), *ink, BorderStyle::Solid)
                    .border_widths(Edges::all(px(line)))
                    .corner_radii(Corners::all(px(radius))),
            );
        };
        if let Some(found) = &shade.found {
            for ix in (0..n).filter(|ix| found.get(*ix).copied().unwrap_or(false)) {
                ring(ix, FOUND_RING, window);
            }
        }
        if let Some(selected) = &shade.selected {
            for ix in (0..n).filter(|ix| selected.get(*ix).copied().unwrap_or(false)) {
                ring(ix, SELECTED_RING, window);
            }
        }
        for ix in graph.linked.iter() {
            ring(*ix, NEAR_RING, window);
        }
        if let Some(ix) = picked {
            ring(*ix, PICKED_RING, window);
        }
        paint_lasso(lasso.as_deref(), origin, *ink, window);
    });
}

impl Render for MapChart {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let palette = Rc::new(Palette::new(cx));
        let area = self.area.clone();
        let graph = self.graph.as_ref().map(|graph| GraphPaint {
            lines: graph.lines.clone(),
            added: graph.added.clone(),
            shown: graph.shown.clone(),
            radii: graph.radii.clone(),
            sampled: graph.sampled,
            linked: graph.linked.clone(),
            edge: color(tokens.edge),
            hollow: color(tokens.bg),
        });
        let painted = Painted {
            places: self.places.clone(),
            inks: self.inks.clone(),
            view: self.view,
            palette: palette.clone(),
            shade: self.shade(),
            picked: self.picked,
            nearest: self.nearest.clone(),
            lasso: self.lasso.as_deref().map(Rc::from),
            ink: color(tokens.fg),
            graph,
        };
        let dots = canvas(
            move |bounds, _, _| area.set(bounds),
            move |bounds, _, window, _| match &painted.graph {
                Some(graph) => paint_graph(bounds, &painted, graph, window),
                None => paint_map(bounds, &painted, window),
            },
        )
        .absolute()
        .size_full();
        let labelled = self.labelled();
        let labels: Vec<(usize, SharedString, f32, bool)> = labelled
            .iter()
            .filter_map(|ix| {
                let text = self.label_of(*ix)?;
                let picked = Some(*ix) == self.picked;
                Some((*ix, text.into(), self.radius(*ix), picked))
            })
            .collect();
        let labels = by_dots(self.view, self.places.clone(), move |spot, cx| {
            labels
                .into_iter()
                .filter_map(|(ix, text, radius, picked)| {
                    Some(dot_label(ix, text, spot(ix)?, radius, picked, cx))
                })
                .collect()
        });
        let tipped = self
            .hover
            .or(self.picked)
            .filter(|ix| !labelled.contains(ix));
        let tipped = tipped.and_then(|ix| {
            let id = self.map.ids().get(ix)?.to_string();
            let text: SharedString = if Some(ix) == self.picked && !self.nearest.is_empty() {
                t!(
                    "visualize.tip_nearest",
                    id = id,
                    nearest = count(self.nearest.len())
                )
                .into()
            } else {
                t!("visualize.tip", id = id).into()
            };
            Some((ix, text))
        });
        let tip = by_dots(self.view, self.places.clone(), move |spot, cx| {
            tipped
                .and_then(|(ix, text)| Some(tip(text, spot(ix)?, cx)))
                .into_iter()
                .collect()
        });
        let dragging = self.press.as_ref().is_some_and(|press| press.moved);
        let label: SharedString = t!(
            "visualize.chart",
            points = count(self.places.len()),
            collection = self.facts.collection.clone()
        )
        .into();
        let graph = self.graph.is_some();
        let top = match self.find.as_ref().filter(|find| find.open) {
            _ if graph => self.graph_top(window, cx),
            Some(find) => div()
                .absolute()
                .left(px(10.))
                .top(px(5.))
                .child(self.find_bar(find, window, cx))
                .into_any_element(),
            None => legend(
                &self.coloring.legend,
                self.color_by.as_deref(),
                &palette,
                Some((cx.entity(), self.focus)),
                cx,
            ),
        };
        let side = graph.then(|| self.graph_side(&palette, cx));
        let chart = div()
            .id("map-chart")
            .test_support()
            .aria_label(label)
            .relative()
            .when(graph, |chart| chart.flex_1().min_w_0().h_full())
            .when(!graph, |chart| chart.size_full())
            .overflow_hidden()
            .bg(color(tokens.bg))
            .when(self.lasso.is_some(), |chart| chart.cursor_crosshair())
            .when(dragging, |chart| chart.cursor_grabbing())
            .when(
                !dragging && self.lasso.is_none() && self.hover.is_some(),
                |chart| chart.cursor_pointer(),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| this.pressed(event, cx)),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| this.moved(event, cx)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _, cx| this.released(event, cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.released_out(cx)),
            )
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !hovered && this.hover.take().is_some() {
                    cx.notify();
                }
            }))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                this.scrolled(event, window, cx);
                cx.stop_propagation();
            }))
            .on_pinch(cx.listener(|this, event: &PinchEvent, _, cx| {
                this.zoom_by(1. + event.delta, event.position, cx);
                cx.stop_propagation();
            }))
            .child(dots)
            .child(labels)
            .child(top)
            .child(tip)
            .child(self.corner(cx));
        match side {
            Some(side) => h_flex()
                .id("graph-view")
                .size_full()
                .child(side)
                .child(chart)
                .into_any_element(),
            None => chart.into_any_element(),
        }
    }
}

impl MapChart {
    /// The field of Find in the legend's place, and how many dots it found.
    fn find_bar(&self, find: &MapFind, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let bad = find.text && find.found.is_empty();
        let err = color(tokens.err);
        let focused = find.query.focus_handle(cx).is_focused(window);
        let said: Option<SharedString> = find.text.then(|| {
            t!(
                "visualize.found",
                found = count(find.found.len()),
                points = count(self.places.len())
            )
            .into()
        });
        let input = ui::input::search(&find.query, "map-find-input", Size::Small, cx)
            .w_full()
            .when(bad, |input| input.focus_bordered(false).border_color(err));
        h_flex()
            .id("map-find")
            .test_support()
            .key_context(dialog::CONTEXT)
            .gap(px(10.))
            .occlude()
            .text_size(px(TEXT_SM))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.close_find(window, cx)))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w(px(FIND_WIDTH))
                    .child(input)
                    .when(bad && focused, |field| {
                        field.child(div().absolute().inset(px(-1.)).border_1().border_color(err))
                    }),
            )
            .children(said.map(|said| {
                div()
                    .id("map-find-count")
                    .test_support()
                    .aria_label(said.clone())
                    .flex_none()
                    .text_color(color(if bad { tokens.err } else { tokens.fg2 }))
                    .child(said)
            }))
            .into_any_element()
    }

    /// The bottom right: the selection's bar beside `−`, the zoom, `+` and Fit.
    fn corner(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let selected = self
            .selected
            .as_ref()
            .map(|selected| selected.iter().filter(|on| **on).count());
        let bar = selected.map(|selected| {
            let text: SharedString = t!("visualize.selected", count = count(selected)).into();
            let button = |id: &'static str, icon: IconName, label: SharedString| {
                ui::button::keeps_focus(ui::button::small_button(
                    id,
                    Some(icon),
                    label,
                    ui::button::Look::Plain,
                    tokens.bg,
                    cx,
                ))
            };
            h_flex()
                .id("map-selection")
                .test_support()
                .aria_label(text.clone())
                .gap(px(6.))
                .pl(px(10.))
                .pr(px(6.))
                .py(px(3.))
                .bg(color(tokens.bg))
                .border_1()
                .border_color(color(tokens.edge))
                .text_color(color(tokens.fg2))
                .child(
                    div()
                        .mr(px(4.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(color(tokens.fg))
                        .child(text),
                )
                .child(
                    button(
                        "map-copy-ids",
                        IconName::Copy,
                        t!("visualize.copy_ids").into(),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.copy_ids(cx))),
                )
                .child(
                    button(
                        "map-filter-ids",
                        IconName::Funnel,
                        t!("visualize.filter").into(),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.filter_selected(cx))),
                )
                .child(
                    ui::button::small("map-clear-selection", t!("visualize.clear"))
                        .ghost()
                        .on_click(cx.listener(|this, _, _, cx| this.clear_selection(cx))),
                )
                .child(ui::label::kbd(crate::shortcuts::label("escape")))
        });
        let hover = color(tokens.hover);
        let part = |id: &'static str, label: SharedString, last: bool| {
            BaseButton::new(id)
                .focusable(false)
                .accessibility_label(label)
                .h(px(HIT))
                .min_w(px(26.))
                .px(px(6.))
                .flex()
                .items_center()
                .justify_center()
                .when(!last, |part| {
                    part.border_r_1().border_color(color(tokens.line))
                })
                .hover(move |style| style.bg(hover))
        };
        let percent: SharedString = format!("{}%", self.zoom_percent()).into();
        let zoom = h_flex()
            .id("map-zoom-box")
            .border_1()
            .border_color(color(tokens.edge))
            .bg(color(tokens.bg))
            .child(
                part("map-zoom-out", t!("visual.zoom_out").into(), false)
                    .on_click(cx.listener(|this, _, _, cx| this.step_zoom(false, cx)))
                    .child(gpui_kit::component::Icon::new(IconName::Minus).size(px(ICON_SM))),
            )
            .child(
                div()
                    .id("map-zoom")
                    .test_support()
                    .aria_label(percent.clone())
                    .min_w(px(48.))
                    .h(px(HIT))
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_r_1()
                    .border_color(color(tokens.line))
                    .text_color(color(tokens.fg2))
                    .child(percent),
            )
            .child(
                part("map-zoom-in", t!("visual.zoom_in").into(), false)
                    .on_click(cx.listener(|this, _, _, cx| this.step_zoom(true, cx)))
                    .child(gpui_kit::component::Icon::new(IconName::Plus).size(px(ICON_SM))),
            )
            .child(
                part("map-fit", t!("visualize.fit").into(), true)
                    .on_click(cx.listener(|this, _, _, cx| this.fit(cx)))
                    .child(t!("visualize.fit").to_string()),
            );
        let corner = h_flex()
            .absolute()
            .right(px(8.))
            .bottom(px(8.))
            .gap(px(8.))
            .occlude()
            .text_size(px(TEXT_SM))
            .text_color(color(tokens.fg))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            });
        if self.graph.is_none() {
            return corner.children(bar).child(zoom).into_any_element();
        }
        // The graph's column leaves less room: the selection goes over the zoom.
        let lay_out = ui::button::keeps_focus(
            ui::button::small_button(
                "graph-lay-out",
                Some(IconName::RefreshCw),
                t!("visualize.lay_out"),
                ui::button::Look::Plain,
                tokens.bg,
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| this.lay_out_again(cx))),
        );
        corner
            .flex_col()
            .items_end()
            .gap(px(6.))
            .children(bar)
            .child(h_flex().gap(px(8.)).child(zoom).child(lay_out))
            .into_any_element()
    }

    /// Over a graph: the field of Find, and the lines of Focus, Tree, Add 10 similar and the hidden
    /// groups.
    fn graph_top(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let field = match self.find.as_ref().filter(|find| find.open) {
            Some(find) => self.find_bar(find, window, cx),
            None => {
                let text: SharedString = t!("visualize.find_point").into();
                h_flex()
                    .id("graph-find")
                    .test_support()
                    .aria_label(text.clone())
                    .flex_none()
                    .w(px(FIND_WIDTH))
                    .h(px(HIT))
                    .px(px(8.))
                    .gap(px(6.))
                    .bg(color(tokens.bg))
                    .border_1()
                    .border_color(color(tokens.edge))
                    .text_color(color(tokens.fg2))
                    .cursor_text()
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, window, cx| this.show_find(window, cx)))
                    .child(gpui_kit::component::Icon::new(IconName::Search).size(px(ICON_SM)))
                    .child(div().flex_1().child(text))
                    .child(ui::label::kbd(crate::shortcuts::label("cmd-f")))
                    .into_any_element()
            }
        };
        h_flex()
            .absolute()
            .left(px(10.))
            .top(px(5.))
            .right(px(10.))
            .flex_wrap()
            .gap_x(px(14.))
            .gap_y(px(4.))
            .text_size(px(TEXT_SM))
            .text_color(color(tokens.fg2))
            .child(field)
            .children(self.graph_notes().into_iter().map(|(id, note)| {
                div()
                    .id(id)
                    .test_support()
                    .aria_label(note.clone())
                    .max_w_full()
                    .child(note)
            }))
            .into_any_element()
    }

    /// The left column of a graph: the groups of Color by with their eyes, Focus, Links, Dot size.
    fn graph_side(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let Some(graph) = &self.graph else {
            return div().into_any_element();
        };
        let head = |text: SharedString, right: Option<String>| {
            h_flex()
                .pt(px(12.))
                .pb(px(6.))
                .gap(px(6.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color(tokens.fg))
                .child(text)
                .child(div().flex_1())
                .children(right.map(|right| {
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::NORMAL)
                        .text_color(color(tokens.fg2))
                        .child(right)
                }))
        };
        let caption =
            |text: SharedString| div().pt(px(6.)).text_color(color(tokens.fg2)).child(text);
        let entity = cx.entity();
        let group_row = |id: SharedString, ink: Hsla, text: String, points: usize, group: Group| {
            let hidden = graph.hidden.contains(&group);
            let label: SharedString = format!("{text} {}", count(points)).into();
            let eye_label: SharedString = if hidden {
                t!("visualize.show_group", group = text.clone()).into()
            } else {
                t!("visualize.hide_group", group = text.clone()).into()
            };
            let chart = entity.clone();
            h_flex()
                .id(ElementId::Name(id.clone()))
                .test_support()
                .aria_label(label)
                .h(px(HIT))
                .gap(px(6.))
                .when(hidden, |row| row.opacity(OFF_ITEM))
                .child(div().flex_none().size(px(10.)).bg(ink))
                .child(div().min_w_0().flex_1().truncate().child(text))
                .child(div().text_color(color(tokens.fg2)).child(count(points)))
                .child(
                    ui::button::icon_button(
                        ElementId::Name(format!("{id}-eye").into()),
                        if hidden {
                            IconName::EyeOff
                        } else {
                            IconName::Eye
                        },
                        ICON_SM,
                        eye_label,
                    )
                    .ghost()
                    .on_click(move |_, _, cx| {
                        chart.update(cx, |chart, cx| chart.toggle_hidden(group, cx));
                    }),
                )
                .into_any_element()
        };
        let mut groups = Vec::new();
        match (&self.coloring.legend, self.color_by.as_deref()) {
            (
                Legend::Values {
                    values,
                    other,
                    missing,
                },
                Some(key),
            ) => {
                for (at, (value, points)) in values.iter().enumerate() {
                    groups.push(group_row(
                        format!("graph-group-{at}").into(),
                        palette.values[at],
                        value.clone(),
                        *points,
                        Group::Value(at as u8),
                    ));
                }
                if *other > 0 {
                    groups.push(group_row(
                        "graph-group-other".into(),
                        palette.gray,
                        t!("visualize.other").into_owned(),
                        *other,
                        Group::Other,
                    ));
                }
                if *missing > 0 {
                    groups.push(group_row(
                        "graph-group-missing".into(),
                        palette.gray,
                        t!("visualize.no_key", key = key).into_owned(),
                        *missing,
                        Group::Missing,
                    ));
                }
            }
            (Legend::Numbers { .. }, Some(key)) => {
                let text: SharedString = t!("visualize.groups_number", key = key).into();
                groups.push(no_groups(text, cx));
            }
            _ => groups.push(no_groups(t!("visualize.groups_none").into(), cx)),
        }
        let picked = self.picked.is_some();
        let off: Option<SharedString> = (!picked).then(|| t!("visualize.focus_off").into());
        let steps = if picked { graph.steps } else { 0 };
        let mut focus = Segmented::new(
            "graph-focus",
            steps,
            tokens.panel,
            ui::listen_with(cx, |this: &mut Self, ix: usize, _, cx| {
                this.set_steps(ix, cx)
            }),
        )
        .choice("graph-focus-all", t!("visualize.all"));
        for step in 1..=FOCUS {
            focus = focus.choice_off(("graph-focus-step", step), step.to_string(), off.clone());
        }
        let links = Segmented::new(
            "graph-links",
            graph.shape.tree as usize,
            tokens.panel,
            ui::listen_with(cx, |this: &mut Self, ix: usize, _, cx| {
                this.set_tree(ix == 1, cx)
            }),
        )
        .choice("graph-links-all", t!("visualize.all"))
        .choice("graph-links-tree", t!("visualize.tree_choice"));
        let size = Segmented::new(
            "graph-dot-size",
            (graph.dot_size == DotSize::Same) as usize,
            tokens.panel,
            ui::listen_with(cx, |this: &mut Self, ix: usize, _, cx| {
                let size = if ix == 1 {
                    DotSize::Same
                } else {
                    DotSize::LinksIn
                };
                this.set_dot_size(size, cx)
            }),
        )
        .choice("graph-dot-links-in", t!("visualize.links_in"))
        .choice("graph-dot-same", t!("visualize.same"));
        v_flex()
            .id("graph-side")
            .test_support()
            .flex_none()
            .w(px(SIDE_WIDTH))
            .h_full()
            .overflow_y_scroll()
            .px(px(10.))
            .pb(px(10.))
            .bg(color(tokens.panel))
            .border_r_1()
            .border_color(color(tokens.line))
            .text_size(px(TEXT_SM))
            .text_color(color(tokens.fg))
            .child(head(t!("visualize.groups").into(), self.color_by.clone()))
            .children(groups)
            .child(head(t!("visualize.focus").into(), None))
            .child(focus)
            .child(caption(t!("visualize.focus_hint").into()))
            .child(head(t!("visualize.links").into(), None))
            .child(links)
            .child(caption(t!("visualize.links_hint").into()))
            .child(head(t!("visualize.dot_size").into(), None))
            .child(size)
            .child(caption(t!("visualize.dot_size_hint").into()))
            .into_any_element()
    }
}

/// What the groups of a graph say without a key of values to group by.
fn no_groups(text: SharedString, cx: &App) -> AnyElement {
    div()
        .id("graph-no-groups")
        .test_support()
        .aria_label(text.clone())
        .text_color(color(tokens(cx).fg2))
        .child(text)
        .into_any_element()
}

/// The room the dots fill in a chart of `size`.
fn room_of(size: gpui_kit::Size<Pixels>) -> At {
    At {
        x: (f32::from(size.width) - 2. * SIDE).max(1.),
        y: (f32::from(size.height) - TOP - BOTTOM).max(1.),
    }
}

/// Elements by dots, placed once layout gives the chart its size: the area of the last frame is a
/// frame late when the chart moves, and nothing draws again to catch up.
fn by_dots(
    view: MapView,
    places: Rc<[[f32; 2]]>,
    build: impl FnOnce(&dyn Fn(usize) -> Option<Spot>, &App) -> Vec<AnyElement> + 'static,
) -> impl IntoElement {
    container_query(move |size, _, cx| {
        let room = room_of(size);
        let spot = |ix: usize| {
            let at = view.to_screen(*places.get(ix)?, room);
            Some(Spot {
                at: point(px(SIDE + at.x), px(TOP + at.y)),
                width: size.width,
            })
        };
        div().size_full().children(build(&spot, cx))
    })
    .absolute()
    .top_0()
    .left_0()
}

/// The middle of a dot in its chart, and the chart's width.
#[derive(Clone, Copy)]
struct Spot {
    at: gpui_kit::Point<Pixels>,
    width: Pixels,
}

impl Spot {
    /// `element` `gap` from the dot: on its left in the right half, where the chart's edge
    /// would cut it.
    fn beside<E: Styled>(self, element: E, gap: f32) -> E {
        if self.at.x > self.width / 2. {
            element.right(self.width - self.at.x + px(gap))
        } else {
            element.left(self.at.x + px(gap))
        }
    }
}

/// The text by a dot of a graph: bold for the picked one.
fn dot_label(
    ix: usize,
    text: SharedString,
    spot: Spot,
    radius: f32,
    picked: bool,
    cx: &App,
) -> AnyElement {
    let tokens = tokens(cx);
    let label = div()
        .id(("graph-label", ix))
        .test_support()
        .aria_label(text.clone())
        .absolute()
        .top(spot.at.y - px(8.));
    spot.beside(label, radius + 3.)
        .px(px(2.))
        .bg(color(tokens.bg).opacity(0.8))
        .text_size(px(TEXT_SM))
        .text_color(color(tokens.fg))
        .whitespace_nowrap()
        .when(picked, |label| label.font_weight(FontWeight::SEMIBOLD))
        .child(text)
        .into_any_element()
}

/// The id over a dot.
fn tip(text: SharedString, spot: Spot, cx: &App) -> AnyElement {
    let tokens = tokens(cx);
    let tip = div()
        .id("map-tip")
        .test_support()
        .aria_label(text.clone())
        .absolute()
        .top(spot.at.y - px(26.));
    spot.beside(tip, 10.)
        .px(px(8.))
        .py(px(3.))
        .bg(color(tokens.bg))
        .border_1()
        .border_color(color(tokens.edge))
        .text_size(px(TEXT_SM))
        .text_color(color(tokens.fg))
        .whitespace_nowrap()
        .child(text)
        .into_any_element()
}

/// The values and their dots, or the gradient of a number. With the chart, a value, Other and the
/// points without the key take a click that singles them out; the gradient takes none.
fn legend(
    legend: &Legend,
    key: Option<&str>,
    palette: &Palette,
    click: Option<(Entity<MapChart>, Option<Group>)>,
    cx: &App,
) -> AnyElement {
    let tokens = tokens(cx);
    let swatch = |ink: Hsla| div().flex_none().size(px(10.)).bg(ink);
    let line = color(tokens.fg);
    let item = |id: SharedString,
                ink: Option<Hsla>,
                text: String,
                points: Option<usize>,
                group: Option<Group>| {
        let label: SharedString = match points {
            Some(points) => format!("{text} {}", count(points)).into(),
            None => text.clone().into(),
        };
        let item = h_flex()
            .id(ElementId::Name(id))
            .test_support()
            .aria_label(label)
            .gap(px(6.))
            .children(ink.map(swatch))
            .child(text)
            .children(
                points.map(|points| div().text_color(color(tokens.fg2)).child(count(points))),
            );
        match (group, &click) {
            (Some(group), Some((chart, focus))) => {
                let chart = chart.clone();
                item.cursor_pointer()
                    .when(*focus == Some(group), |item| {
                        item.font_weight(FontWeight::SEMIBOLD)
                            .border_b_2()
                            .border_color(line)
                    })
                    .when(focus.is_some_and(|focus| focus != group), |item| {
                        item.opacity(OFF_ITEM)
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        chart.update(cx, |chart, cx| chart.focus_group(group, cx));
                    })
                    .into_any_element()
            }
            _ => item.into_any_element(),
        }
    };
    let missing_text = |key: &str| t!("visualize.no_key", key = key).into_owned();
    let mut items = Vec::new();
    match (legend, key) {
        (Legend::One, _) | (_, None) => {}
        (
            Legend::Values {
                values,
                other,
                missing,
            },
            Some(key),
        ) => {
            for (at, (value, points)) in values.iter().enumerate() {
                let id = format!("map-legend-{at}").into();
                items.push(item(
                    id,
                    Some(palette.values[at]),
                    value.clone(),
                    Some(*points),
                    Some(Group::Value(at as u8)),
                ));
            }
            if *other > 0 {
                let text = t!("visualize.other").into_owned();
                items.push(item(
                    "map-legend-other".into(),
                    Some(palette.gray),
                    text,
                    Some(*other),
                    Some(Group::Other),
                ));
            }
            if *missing > 0 {
                let text = missing_text(key);
                let id = "map-legend-missing".into();
                items.push(item(
                    id,
                    Some(palette.gray),
                    text,
                    Some(*missing),
                    Some(Group::Missing),
                ));
            }
        }
        (
            Legend::Numbers {
                least,
                most,
                missing,
            },
            Some(key),
        ) => {
            items.push(item(
                "map-legend-key".into(),
                None,
                key.to_owned(),
                None,
                None,
            ));
            items.push(item(
                "map-legend-least".into(),
                None,
                number(*least),
                None,
                None,
            ));
            let steps = (0..STEPS).map(|step| {
                let along = step as f32 / (STEPS - 1) as f32;
                div()
                    .flex_none()
                    .w(px(120. / STEPS as f32))
                    .h(px(10.))
                    .bg(color(mix(palette.low, palette.high, along)))
            });
            items.push(
                h_flex()
                    .id("map-legend-gradient")
                    .test_support()
                    .children(steps)
                    .into_any_element(),
            );
            items.push(item(
                "map-legend-most".into(),
                None,
                number(*most),
                None,
                None,
            ));
            if *missing > 0 {
                let text = missing_text(key);
                let id = "map-legend-missing".into();
                items.push(item(id, Some(palette.gray), text, Some(*missing), None));
            }
        }
    }
    h_flex()
        .id("map-legend")
        .test_support()
        .absolute()
        .left(px(10.))
        .top(px(8.))
        .right(px(10.))
        .flex_wrap()
        .gap_x(px(14.))
        .gap_y(px(4.))
        .text_size(px(TEXT_SM))
        .text_color(color(tokens.fg))
        .children(items)
        .into_any_element()
}

/// A number of the legend: whole numbers with their thousands, others to two places.
pub fn number(value: f64) -> String {
    if value.fract() == 0. && value.abs() < 1e15 {
        let whole = count(value.abs() as usize);
        return if value < 0. {
            format!("-{whole}")
        } else {
            whole
        };
    }
    let text = format!("{value:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    text.to_owned()
}

/// The vector a Run uses: the one chosen, else the collection's first.
pub fn vector_of<'a>(info: &'a CollectionInfo, chosen: Option<&str>) -> Option<&'a VectorInfo> {
    info.vectors
        .iter()
        .find(|vector| chosen.is_some() && vector.name.as_deref() == chosen)
        .or_else(|| info.vectors.first())
}

/// A vector as the footer and the picker name it.
pub fn vector_name(vector: Option<&VectorInfo>) -> String {
    match vector.and_then(|vector| vector.name.clone()) {
        Some(name) => name,
        None => t!("tree.default").into_owned(),
    }
}

/// The page under the strip while Visualize is in front.
pub fn page(
    view: &Entity<CollectionView>,
    name: Option<&str>,
    focus: &FocusHandle,
    panel: Option<Panel>,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let read = view.read(cx);
    let shown = read.map_choices().view;
    let part = &read.map;
    let problem = part.problem.clone();
    let chart = part.chart_of(shown).cloned();
    let own = part.work.as_ref().filter(|work| work.view == shown);
    let work = own.map(|work| (work.points, work.stage.clone(), work.cancelling));
    let interim = own.and_then(|work| work.interim.clone());
    let message = problem.map(|problem| {
        v_flex()
            .flex_none()
            .border_b_1()
            .border_color(color(tokens(cx).line))
            .child(message::plain("map-problem", Tone::Err, problem, cx))
            .into_any_element()
    });
    let strip = controls(view, cx);
    let keys = chart.clone().filter(|_| work.is_none());
    let (body, footer, panel) = match (work, &chart) {
        (
            Some((
                points,
                MapStage::Placing {
                    percent,
                    places: Some(places),
                    ..
                },
                _,
            )),
            _,
        ) => (placing(points, percent, &places, interim, cx), None, None),
        (Some(work), _) => (working(work, cx), None, None),
        (None, Some(chart)) => (
            chart.clone().into_any_element(),
            Some(footer(chart, cx)),
            panel,
        ),
        (None, None) => (stopped(view, name, cx), None, None),
    };
    let base = v_flex()
        .id("map-page")
        .track_focus(focus)
        .flex_1()
        .min_h_0()
        .test_support()
        .when_some(keys, map_keys);
    Page {
        find: None,
        message,
        strip: Some(strip),
        body,
        panel,
        note: None,
        footer,
    }
    .fill(base, cx)
    .into_any_element()
}

/// The keys of a map shown: Find, the zoom steps, `Esc`.
fn map_keys<E: InteractiveElement>(page: E, chart: Entity<MapChart>) -> E {
    let on = |chart: &Entity<MapChart>| chart.clone();
    page.key_context(CONTEXT)
        .on_action({
            let chart = on(&chart);
            move |_: &Find, window, cx| chart.update(cx, |chart, cx| chart.show_find(window, cx))
        })
        .on_action({
            let chart = on(&chart);
            move |_: &FindNext, _, cx| chart.update(cx, |chart, cx| chart.step_find(true, cx))
        })
        .on_action({
            let chart = on(&chart);
            move |_: &FindPrevious, _, cx| chart.update(cx, |chart, cx| chart.step_find(false, cx))
        })
        .on_action({
            let chart = on(&chart);
            move |_: &ZoomCanvasIn, _, cx| chart.update(cx, |chart, cx| chart.step_zoom(true, cx))
        })
        .on_action({
            let chart = on(&chart);
            move |_: &ZoomCanvasOut, _, cx| chart.update(cx, |chart, cx| chart.step_zoom(false, cx))
        })
        .on_action({
            let chart = on(&chart);
            move |_: &ZoomCanvasActual, _, cx| chart.update(cx, |chart, cx| chart.fit(cx))
        })
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            let key = &event.keystroke;
            if key.key == "escape"
                && !key.modifiers.modified()
                && chart.update(cx, |chart, cx| chart.escape(window, cx))
            {
                cx.stop_propagation();
            }
        })
}

/// The dots as the core places them, Fit to each snapshot, colored once the payloads came; nothing
/// takes the pointer until the map comes.
fn placing(
    points: usize,
    percent: u8,
    places: &[[f32; 2]],
    interim: Option<Interim>,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let tokens = tokens(cx);
    let palette = Rc::new(Palette::new(cx));
    let places: Rc<[[f32; 2]]> = places.into();
    let colored = interim
        .as_ref()
        .filter(|interim| interim.inks.len() == places.len());
    let inks: Rc<[Ink]> = match colored {
        Some(interim) => interim.inks.clone(),
        None => vec![Ink::One; places.len()].into(),
    };
    let painted = Painted {
        view: MapView::fit(&places),
        places,
        inks,
        palette: palette.clone(),
        shade: Shade::default(),
        picked: None,
        nearest: Rc::default(),
        lasso: None,
        ink: color(tokens.fg),
        graph: None,
    };
    let text: SharedString = t!(
        "visualize.placing",
        points = count(points),
        percent = percent
    )
    .into();
    let legend = colored.map(|interim| {
        legend(
            &interim.coloring.legend,
            interim.color_by.as_deref(),
            &palette,
            None,
            cx,
        )
    });
    div()
        .id("map-placing")
        .test_support()
        .aria_label(text.clone())
        .relative()
        .size_full()
        .overflow_hidden()
        .bg(color(tokens.bg))
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| paint_map(bounds, &painted, window),
            )
            .absolute()
            .size_full(),
        )
        .children(legend)
        .child(
            div()
                .absolute()
                .left(px(10.))
                .bottom(px(8.))
                .px(px(8.))
                .py(px(3.))
                .bg(color(tokens.bg))
                .border_1()
                .border_color(color(tokens.edge))
                .text_size(px(TEXT_SM))
                .text_color(color(tokens.fg))
                .child(ui::spinner::waiting(text, cx)),
        )
        .into_any_element()
}

/// Points, Vector, Color by.
fn controls(view: &Entity<CollectionView>, cx: &mut Context<MainWindow>) -> AnyElement {
    let tokens = tokens(cx);
    let read = view.read(cx);
    let choices = read.map_choices().clone();
    let graph = choices.view == ChartView::Graph;
    let info = read.info().cloned();
    let chart = keyed_chart(read, cx);
    let vector = info
        .as_ref()
        .and_then(|info| vector_of(info, choices.vector.as_deref()));
    let many = info.as_ref().is_some_and(|info| info.vectors.len() > 1);
    let keys: Vec<String> = chart
        .as_ref()
        .map(|chart| chart.read(cx).keys().to_vec())
        .unwrap_or_default();
    let color_by = match &chart {
        Some(chart) => chart.read(cx).color_by().map(str::to_owned),
        None => choices.color_by.clone(),
    };
    let label_keys: Vec<String> = read
        .map
        .graph
        .as_ref()
        .map(|chart| chart.read(cx).keys().to_vec())
        .unwrap_or_default();
    let open = read
        .map
        .menu
        .as_ref()
        .map(|(which, menu)| (*which, menu.clone()));
    let label = |text: SharedString| div().flex_none().child(text);
    let points_text = count(if graph {
        point_map::graph_points_choice(choices.graph.points)
    } else {
        point_map::points_choice(choices.points)
    });
    let links_text = point_map::links_choice(choices.graph.links).to_string();
    let label_text = label_name(&choices.graph.label);
    let views = {
        let view = view.clone();
        move |ix: usize, window: &mut Window, cx: &mut App| {
            let shown = if ix == 1 {
                ChartView::Graph
            } else {
                ChartView::Map
            };
            view.update(cx, |view, cx| view.set_view(shown, window, cx));
        }
    };
    let vector_text = vector_name(vector);
    let vector_detail = vector.map(|vector| crate::tree::vector_text(vector).to_string());
    let color_text: SharedString = match &color_by {
        Some(key) => key.clone().into(),
        None => t!("visualize.none").into(),
    };
    // Graph has two pickers more: a narrow window takes them on a second line.
    let (points_width, vector_width, color_width) = if graph {
        (72., 176., 110.)
    } else {
        (90., 190., 130.)
    };
    // A label stays beside its picker when a narrow window wraps the strip.
    let field = |text: SharedString, control: AnyElement| {
        h_flex()
            .flex_none()
            .gap(px(8.))
            .child(label(text))
            .child(control)
    };
    h_flex()
        .id("map-controls")
        .test_support()
        .flex_none()
        .flex_wrap()
        .gap_x(px(16.))
        .gap_y(px(6.))
        .px(px(10.))
        .py(px(6.))
        .bg(color(tokens.panel))
        .border_b_1()
        .border_color(color(tokens.line))
        .text_size(px(TEXT_SM))
        .text_color(color(tokens.fg2))
        .whitespace_nowrap()
        .child(field(
            t!("visualize.view").into(),
            Segmented::new("map-view", graph as usize, tokens.panel, views)
                .choice("map-view-map", t!("visualize.map"))
                .choice("map-view-graph", t!("visualize.graph"))
                .into_any_element(),
        ))
        .child(field(
            t!("visualize.points").into(),
            picker(
                view,
                Picker::Points,
                points_width,
                points_text.into(),
                None,
                false,
                open.clone(),
                cx,
            ),
        ))
        .when(graph, |strip| {
            strip.child(field(
                t!("visualize.links_each").into(),
                picker(
                    view,
                    Picker::Links,
                    56.,
                    links_text.into(),
                    None,
                    false,
                    open.clone(),
                    cx,
                ),
            ))
        })
        .child(field(
            t!("visualize.vector").into(),
            picker(
                view,
                Picker::Vector,
                vector_width,
                vector_text.into(),
                vector_detail.map(Into::into),
                !many,
                open.clone(),
                cx,
            ),
        ))
        .child(field(
            t!("visualize.color_by").into(),
            picker(
                view,
                Picker::ColorBy,
                color_width,
                color_text,
                None,
                keys.is_empty() && color_by.is_none(),
                open.clone(),
                cx,
            ),
        ))
        .when(graph, |strip| {
            strip.child(field(
                t!("visualize.label").into(),
                picker(
                    view,
                    Picker::Label,
                    110.,
                    label_text,
                    None,
                    label_keys.is_empty(),
                    open.clone(),
                    cx,
                ),
            ))
        })
        .into_any_element()
}

/// The chart whose keys Color by lists: the one shown, else the other view's.
fn keyed_chart(read: &CollectionView, cx: &App) -> Option<Entity<MapChart>> {
    let view = read.map_choices().view;
    let other = match view {
        ChartView::Map => ChartView::Graph,
        ChartView::Graph => ChartView::Map,
    };
    let keyed = |view| {
        read.map
            .chart_of(view)
            .filter(|chart| !chart.read(cx).keys().is_empty())
            .cloned()
    };
    keyed(view)
        .or_else(|| keyed(other))
        .or_else(|| read.map.chart_of(view).cloned())
}

/// Label as the strip names it.
fn label_name(label: &GraphLabel) -> SharedString {
    match label {
        GraphLabel::Id => t!("visualize.label_id").into(),
        GraphLabel::None => t!("visualize.none").into(),
        GraphLabel::Key(key) => key.clone().into(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn picker(
    view: &Entity<CollectionView>,
    which: Picker,
    width: f32,
    value: SharedString,
    detail: Option<SharedString>,
    off: bool,
    open: Option<(Picker, Entity<MenuState>)>,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let tokens = tokens(cx);
    let id = match which {
        Picker::Points => "map-points",
        Picker::Links => "map-links",
        Picker::Vector => "map-vector",
        Picker::ColorBy => "map-color-by",
        Picker::Label => "map-label",
        Picker::SimilarVector => "similar-vector",
    };
    let menu = open
        .filter(|(open, _)| *open == which)
        .map(|(_, menu)| menu);
    let toggle = {
        let view = view.clone();
        move |window: &mut Window, cx: &mut App| {
            view.update(cx, |view, cx| view.toggle_map_menu(which, window, cx));
        }
    };
    let button = ui::picker::picker(id, Size::Small, menu.is_some(), tokens.panel, toggle, cx)
        .w(px(width))
        .accessibility_label(value.clone())
        .child(ui::picker::value(value))
        .children(detail.map(|detail| {
            div()
                .flex_none()
                .text_color(color(tokens.fg2))
                .child(detail)
        }))
        .child(ui::picker::chevron(cx));
    let button = ui::button::off(button, off);
    div()
        .relative()
        .flex_none()
        .child(button)
        .when_some(menu, |this, menu| {
            this.child(ui::menu::below(menu_of(view, which, &menu, cx), false))
        })
        .into_any_element()
}

fn menu_of(
    view: &Entity<CollectionView>,
    which: Picker,
    state: &Entity<MenuState>,
    cx: &App,
) -> Menu {
    let read = view.read(cx);
    let choices = read.map_choices().clone();
    let close = {
        let view = view.clone();
        move |window: &mut Window, cx: &mut App| {
            view.update(cx, |view, cx| view.close_map_menu(window, cx));
        }
    };
    let choose = |choice: Choice| {
        let view = view.clone();
        move |window: &mut Window, cx: &mut App| {
            let choice = choice.clone();
            view.update(cx, |view, cx| view.choose_map(choice, window, cx));
        }
    };
    match which {
        Picker::Points => {
            let (choices_of, chosen) = points_menu(&choices);
            choices_of.iter().copied().fold(
                Menu::new("map-points-menu", state, 120., close),
                |menu, points| {
                    menu.item(
                        MenuItem::new(("map-points-item", points), count(points))
                            .checked(points == chosen)
                            .on_choose(choose(Choice::Points(points))),
                    )
                },
            )
        }
        Picker::Links => {
            let chosen = point_map::links_choice(choices.graph.links);
            point_map::LINKS.into_iter().fold(
                Menu::new("map-links-menu", state, 80., close),
                |menu, links| {
                    menu.item(
                        MenuItem::new(("map-links-item", links), links.to_string())
                            .checked(links == chosen)
                            .on_choose(choose(Choice::Links(links))),
                    )
                },
            )
        }
        Picker::Label => {
            let labels = labels_of(read, cx);
            labels.into_iter().enumerate().fold(
                Menu::new("map-label-menu", state, 180., close),
                |menu, (ix, label)| {
                    let checked = label == choices.graph.label;
                    menu.item(
                        MenuItem::new(("map-label-item", ix), label_name(&label))
                            .checked(checked)
                            .on_choose(choose(Choice::Label(label))),
                    )
                },
            )
        }
        Picker::Vector | Picker::SimilarVector => {
            let similar = which == Picker::SimilarVector;
            let vectors = read
                .info()
                .map(|info| info.vectors.clone())
                .unwrap_or_default();
            let named = vector_chosen(read, which);
            let chosen = read.info().and_then(|info| vector_of(info, named)).cloned();
            let (menu, item) = match similar {
                true => ("similar-vector-menu", "similar-vector-item"),
                false => ("map-vector-menu", "map-vector-item"),
            };
            vectors.into_iter().enumerate().fold(
                Menu::new(menu, state, 240., close),
                |menu, (ix, vector)| {
                    let checked = chosen.as_ref() == Some(&vector);
                    let detail = crate::tree::vector_text(&vector).to_string();
                    let choice = match similar {
                        true => Choice::SimilarVector(vector.name.clone()),
                        false => Choice::Vector(vector.name.clone()),
                    };
                    menu.item(
                        MenuItem::new((item, ix), vector_name(Some(&vector)))
                            .italic(vector.name.is_none())
                            .detail(detail)
                            .checked(checked)
                            .on_choose(choose(choice)),
                    )
                },
            )
        }
        Picker::ColorBy => {
            let chart = keyed_chart(read, cx);
            let keys: Vec<String> = chart
                .as_ref()
                .map(|chart| chart.read(cx).keys().to_vec())
                .unwrap_or_default();
            let shown = chart
                .as_ref()
                .and_then(|chart| chart.read(cx).color_by().map(str::to_owned));
            let none = MenuItem::new("map-color-none", t!("visualize.none"))
                .checked(shown.is_none())
                .on_choose(choose(Choice::ColorBy(None)));
            keys.into_iter().enumerate().fold(
                Menu::new("map-color-menu", state, 180., close).item(none),
                |menu, (ix, key)| {
                    let checked = shown.as_deref() == Some(key.as_str());
                    menu.item(
                        MenuItem::new(("map-color-item", ix), key.clone())
                            .checked(checked)
                            .on_choose(choose(Choice::ColorBy(Some(key)))),
                    )
                },
            )
        }
    }
}

/// A choice of one of the pickers.
#[derive(Debug, Clone, PartialEq)]
pub enum Choice {
    Points(usize),
    Links(usize),
    Vector(Option<String>),
    ColorBy(Option<String>),
    Label(GraphLabel),
    /// Of the search for similar points in Data.
    SimilarVector(Option<String>),
}

/// The name of the vector a Vector picker has chosen, if it was used.
fn vector_chosen(read: &CollectionView, which: Picker) -> Option<&str> {
    match which {
        Picker::SimilarVector => read.similar_vector(),
        _ => read.map_choices().vector.as_deref(),
    }
}

/// The choices of Points in the view shown, and the one chosen.
fn points_menu(choices: &qd_store::MapChoices) -> (&'static [usize], usize) {
    match choices.view {
        ChartView::Map => (&point_map::POINTS, point_map::points_choice(choices.points)),
        ChartView::Graph => (
            &point_map::GRAPH_POINTS,
            point_map::graph_points_choice(choices.graph.points),
        ),
    }
}

/// What Label offers: none, the id, then the keys of the graph's payloads.
fn labels_of(read: &CollectionView, cx: &App) -> Vec<GraphLabel> {
    let keys: Vec<String> = read
        .map
        .graph
        .as_ref()
        .map(|chart| chart.read(cx).keys().to_vec())
        .unwrap_or_default();
    [GraphLabel::None, GraphLabel::Id]
        .into_iter()
        .chain(keys.into_iter().map(GraphLabel::Key))
        .collect()
}

/// The number of a picker's menu, for its keys: the choices, and the one checked.
pub fn menu_size(read: &CollectionView, which: Picker, cx: &App) -> (usize, Option<usize>) {
    let choices = read.map_choices();
    match which {
        Picker::Points => {
            let (all, chosen) = points_menu(choices);
            let at = all.iter().position(|points| *points == chosen);
            (all.len(), at)
        }
        Picker::Links => {
            let chosen = point_map::links_choice(choices.graph.links);
            let at = point_map::LINKS.iter().position(|links| *links == chosen);
            (point_map::LINKS.len(), at)
        }
        Picker::Label => {
            let labels = labels_of(read, cx);
            let at = labels
                .iter()
                .position(|label| *label == choices.graph.label);
            (labels.len(), at)
        }
        Picker::Vector | Picker::SimilarVector => {
            let Some(info) = read.info() else {
                return (0, None);
            };
            let chosen = vector_of(info, vector_chosen(read, which));
            let at = info
                .vectors
                .iter()
                .position(|vector| Some(vector) == chosen);
            (info.vectors.len(), at)
        }
        Picker::ColorBy => {
            let chart = keyed_chart(read, cx);
            let keys = chart
                .as_ref()
                .map(|chart| chart.read(cx).keys().to_vec())
                .unwrap_or_default();
            let shown = chart
                .as_ref()
                .and_then(|chart| chart.read(cx).color_by().map(str::to_owned));
            let at = match &shown {
                None => Some(0),
                Some(key) => keys.iter().position(|known| known == key).map(|at| at + 1),
            };
            (keys.len() + 1, at)
        }
    }
}

/// Reading, then placing until the first places come.
fn working(
    (points, stage, cancelling): (usize, MapStage, bool),
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let points = count(points);
    let (text, hint): (SharedString, Option<SharedString>) = match &stage {
        MapStage::Placing { percent, .. } => (
            t!("visualize.placing", points = points, percent = percent).into(),
            None,
        ),
        _ => (
            t!("visualize.reading", points = points).into(),
            Some(t!("visualize.reading_hint", nearest = NEIGHBOURS).into()),
        ),
    };
    let label: SharedString = match &hint {
        Some(hint) => format!("{text}\n{hint}").into(),
        None => text.clone(),
    };
    ui::empty::waiting("map-working", text, cx)
        .aria_label(label)
        .children(hint.map(|hint| div().text_center().text_size(px(TEXT_SM)).child(hint)))
        .child(ui::button::off(
            result_view::small_button(
                "map-cancel",
                Some(IconName::Square),
                t!("toolbar.cancel").into(),
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            cancelling,
        ))
        .into_any_element()
}

/// The id, the icon with its tint, the text, the hint, and whether Run is offered.
type Notice = (
    &'static str,
    Option<(IconName, u32)>,
    String,
    Option<String>,
    bool,
);

/// Not drawn yet, or why the last Run drew nothing.
fn stopped(
    view: &Entity<CollectionView>,
    name: Option<&str>,
    cx: &Context<MainWindow>,
) -> AnyElement {
    if name.is_none() {
        return ui::empty::empty("map-no-connection", t!("table.no_connection"), None, cx)
            .into_any_element();
    }
    let read = view.read(cx);
    let collection = read.collection().to_owned();
    let choices = read.map_choices();
    let graph = choices.view == ChartView::Graph;
    let points = count(if graph {
        point_map::graph_points_choice(choices.graph.points)
    } else {
        point_map::points_choice(choices.points)
    });
    let (id, icon, text, hint, run): Notice = match read.map.stop_of(choices.view) {
        None if graph => (
            "map-not-drawn",
            None,
            t!("visualize.not_drawn", collection = collection).into(),
            Some(t!("visualize.not_drawn_graph", points = points).into()),
            true,
        ),
        None => (
            "map-not-drawn",
            None,
            t!("visualize.not_drawn", collection = collection).into(),
            Some(t!("visualize.not_drawn_hint", points = points).into()),
            true,
        ),
        Some(MapStop::OldServer {
            needs,
            name,
            database,
            version,
        }) => (
            "map-old-server",
            Some((IconName::TriangleAlert, tokens(cx).warn)),
            t!("visualize.old_server", needs = needs).into(),
            Some(
                t!(
                    "visualize.old_server_hint",
                    name = name,
                    database = database,
                    version = version
                )
                .into(),
            ),
            false,
        ),
        Some(MapStop::NoVectors) => (
            "map-no-vectors",
            Some((IconName::Info, tokens(cx).fg2)),
            t!("visualize.no_vectors", collection = collection).into(),
            Some(t!("visualize.no_vectors_hint").into()),
            false,
        ),
        Some(MapStop::TooFew {
            found,
            filtered: true,
            ..
        }) => (
            "map-too-few",
            Some((IconName::Info, tokens(cx).fg2)),
            match found {
                0 => t!("visualize.too_few_filter_none").into(),
                1 => t!("visualize.too_few_filter_one").into(),
                found => t!("visualize.too_few_filter", found = count(*found as usize)).into(),
            },
            Some(t!("visualize.too_few_filter_hint").into()),
            false,
        ),
        Some(MapStop::TooFew { found, vector, .. }) => (
            "map-too-few",
            Some((IconName::Info, tokens(cx).fg2)),
            match found {
                0 => t!(
                    "visualize.too_few_none",
                    collection = collection,
                    vector = vector
                )
                .into(),
                1 => t!(
                    "visualize.too_few_one",
                    collection = collection,
                    vector = vector
                )
                .into(),
                found => t!(
                    "visualize.too_few",
                    found = count(*found as usize),
                    collection = collection,
                    vector = vector
                )
                .into(),
            },
            Some(t!("visualize.too_few_hint").into()),
            false,
        ),
        Some(MapStop::LimitTooLow { most }) => (
            "map-limit",
            Some((IconName::Info, tokens(cx).fg2)),
            t!(
                "visualize.limit_too_low",
                collection = collection,
                most = count(*most),
                nearest = NEIGHBOURS
            )
            .into(),
            None,
            false,
        ),
        Some(MapStop::Cancelled(after)) => (
            "map-cancelled",
            None,
            t!("result.cancelled_none", time = time(*after)).into(),
            Some(t!("collection.cancelled_note").into()),
            true,
        ),
    };
    let tokens = tokens(cx);
    let area = ui::empty::empty(id, text, hint.map(Into::into), cx);
    let area = match icon {
        Some((icon, tint)) => area.child(
            gpui_kit::component::Icon::new(icon)
                .size(px(18.))
                .text_color(color(tint)),
        ),
        None => area,
    };
    area.when(run, |area| {
        area.child(
            ui::button::regular(
                "map-run",
                Some(IconName::Play),
                t!("toolbar.run"),
                ui::button::Look::Primary,
                tokens.bg,
                cx,
            )
            .on_click(cx.listener(|this, _, window, cx| this.run_page(window, cx)))
            .child(
                div()
                    .ml(px(6.))
                    .text_size(px(TEXT_SM))
                    .opacity(0.8)
                    .child(crate::shortcuts::label("cmd-enter")),
            ),
        )
    })
    .into_any_element()
}

/// How many, the nearest each, points left out, and the times; Fit is with the zoom over the map.
fn footer(chart: &Entity<MapChart>, cx: &App) -> Footer {
    let read = chart.read(cx);
    let map = read.map();
    let facts = read.facts();
    let drawn = read.sampled();
    let first = match &read.graph {
        Some(graph) => t!(
            "visualize.footer_graph",
            drawn = count(drawn),
            matching = count(map.matching as usize),
            links = graph.shape.links,
            lines = count(graph.lines.len())
        ),
        None => t!(
            "visualize.footer_points",
            drawn = count(drawn),
            matching = count(map.matching as usize),
            nearest = NEIGHBOURS
        ),
    };
    let mut parts = vec![result_view::said("map-points-text", first.into())];
    if map.asked < facts.points
        && let Some(most) = facts.max_limit
    {
        parts.push(result_view::said(
            "map-lowered",
            t!(
                "visualize.lowered",
                chosen = count(facts.points),
                points = count(map.asked),
                collection = facts.collection.clone(),
                most = count(most)
            )
            .into(),
        ));
    }
    if let Some(without) = map.without_vector.filter(|without| *without > 0) {
        let text = match without {
            1 => t!("visualize.without_one", vector = facts.vector.clone()),
            without => t!(
                "visualize.without",
                count = count(without as usize),
                vector = facts.vector.clone()
            ),
        };
        parts.push(result_view::said("map-without", text.into()));
    }
    let times = match &read.graph {
        Some(graph) => t!(
            "visualize.times_graph",
            read = time(map.read),
            placed = time(graph.laid)
        ),
        None => t!(
            "visualize.times",
            read = time(map.read),
            placed = time(map.placed)
        ),
    };
    parts.push(result_view::said("map-times", times.into()));
    if read.graph.is_some() {
        parts.push(result_view::said(
            "graph-hint",
            t!("visualize.graph_hint").into(),
        ));
    }
    Footer::line(parts)
}

#[cfg(test)]
mod tests {
    use super::{and_list, mix, number};

    #[test]
    fn groups_are_listed_with_and() {
        let names = |names: &[&str]| -> Vec<String> {
            names.iter().map(|name| (*name).to_owned()).collect()
        };
        assert_eq!(and_list(&[]), "");
        assert_eq!(and_list(&names(&["Giày"])), "Giày");
        assert_eq!(and_list(&names(&["Giày", "Laptop"])), "Giày and Laptop");
        assert_eq!(
            and_list(&names(&["Other", "Giày", "Laptop"])),
            "Other, Giày and Laptop"
        );
    }

    #[test]
    fn the_gradient_goes_from_one_color_to_the_other() {
        assert_eq!(mix(0x000000FF, 0xFF8040FF, 0.), 0x000000FF);
        assert_eq!(mix(0x000000FF, 0xFF8040FF, 1.), 0xFF8040FF);
        assert_eq!(mix(0x000000FF, 0xFF8040FF, 0.5), 0x804020FF);
        assert_eq!(mix(0x102030FF, 0x405060FF, 7.), 0x405060FF);
        assert_eq!(mix(0x102030FF, 0x405060FF, -1.), 0x102030FF);
    }

    #[test]
    fn numbers_of_the_legend() {
        assert_eq!(number(10.), "10");
        assert_eq!(number(1000.), "1,000");
        assert_eq!(number(-2500.), "-2,500");
        assert_eq!(number(538.83), "538.83");
        assert_eq!(number(0.5), "0.5");
        assert_eq!(number(0.001), "0");
        assert_eq!(number(-0.0), "0");
    }
}
