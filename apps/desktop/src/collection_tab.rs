//! The tab of a collection: one a collection, in the group of its connection, kept in the workspace
//! with its filter and its sort. It holds no SQL, so it is no [`crate::tab::QueryTab`]: the
//! compiler shows each place that takes one for the other. Its points come over a connection of its
//! own, and more of them as the grid scrolls; one point and the count of points a sort leaves out
//! come over a second one, opened when needed, so the read under way is not closed.
//!
//! Reopened with the app, the tab waits for Load, `⌘↵`, or its connection to be open. Visualize is
//! the part beside Data: [`crate::visualize`]. Points similar to one take the place of the list in
//! Data until All Points brings it back: [`similar`].

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::input::TextDecorationCollection;
use gpui_kit::component::input::{EditorState, InputEvent, TextDecoration};
use gpui_kit::component::table::{TableEvent, TableState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use qd_core::{
    CollectionInfo, Condition, Error, FilterKey, FilterOp, FormFilter, JsonProblem, MapProblem,
    MapQuery, NotForm, Point, PointFilter, PointId, PointMap, PointOrder, PointQuery, Similar,
    TextMatch, Value, ValueKind,
};
use qd_engine::{
    GraphLines, GraphShape, MapRun, MapStage, MemoryCap, PointsHandle, Run, RunState, RunStatus,
};
use qd_store::{
    ChartView, CollectionOrder, CollectionPage, CollectionTab, ConnectionId, MapChoices,
    SavedConnection, TabId,
};
use rust_i18n::t;
use serde_json::{Map, Value as Json};
use tokio::sync::oneshot;

use crate::bridge::EngineBridge;
use crate::connect::{self, Failure, Opening};
use crate::export_file::Exporting;
use crate::grid::{Asked, Pick, ResultGrid, Served};
use crate::highlight;
use crate::history::PointsAsked;
use crate::json_layout;
use crate::order::{Direction, SortBy};
use crate::pins::PinName;
use crate::point_filter::{self, Guess, Key};
use crate::point_filter_box::{KnownKey, PointBoxEvent, PointFilterBox, Setup};
use crate::properties::SPIN_AFTER;
use crate::result::{self, count, time};
use crate::result_find::ResultFind;
use crate::result_view::{self, Footer, GridMenu, Page, Panel, Table, small_button};
use crate::suggest::{self, FilterKeys, Suggest};
use crate::tab::{RunEnd, SessionView};
use crate::table_tab::{self, STRIP};
use crate::theme::{TEXT_SM, color, tokens};
use crate::tree;
use crate::ui::menu::MenuState;
use crate::ui::{self, Tone, message};
use crate::visualize::{
    self, ChartEvent, Choice, Facts, Interim, MapChart, MapPart, MapStop, MapWork, Picker,
};
use crate::window::MainWindow;

mod export;
mod history;
pub mod properties;
pub mod similar;

pub use export::ExportEnded;
use properties::About;
use similar::{Choices, SimilarPart};

/// How often the time of a read under way is drawn again.
const TICK: Duration = Duration::from_millis(100);

pub struct CollectionView {
    record: CollectionTab,
    points: Option<PointsHandle>,
    /// The connection the tab reads with, kept to open the second one.
    saved: Option<SavedConnection>,
    side: Side,
    /// The driver's words for filters and text, kept when the connection closes.
    words: Option<PointsHandle>,
    /// What the collection is, from the last read: the form and the sort need it.
    info: Option<CollectionInfo>,
    /// The user asked for the points: the tab was opened from the tree, or Load, `⌘↵`, or it came
    /// to the front while its connection was open.
    woken: bool,
    /// Filled from the history: its list is read on Run, not when the tab comes to the front.
    waits: bool,
    /// The connection was deleted: the tab keeps what it read, and the workspace forgets it.
    deleted: bool,
    /// What stands in place of the points while there are none.
    area: Area,
    work: Option<Work>,
    shown: Option<Shown>,
    /// The line over the points, or over [`Self::area`].
    problem: Option<SharedString>,
    /// Pinned columns, for the points of the next Run.
    pins: Vec<PinName>,
    pub(crate) filter: FilterState,
    /// The key the points are sorted by on the server.
    order: Option<PointOrder>,
    /// The filter and the sort of the read under way.
    sent: Option<Sent>,
    /// Points the sort of the read shown leaves out, once counted.
    left_out: Option<u64>,
    _counting: Option<Task<()>>,
    /// The read shown stopped at more points of one value of the sort key than it reads past.
    ties: Option<(String, usize)>,
    /// Filter… open under a header, a chip, or Add Condition.
    filter_box: Option<OpenBox>,
    /// Where the press that closed the box of a chip went down: its click must not open it again.
    dismissed_at: Option<gpui_kit::Point<Pixels>>,
    pub(crate) map: MapPart,
    /// Points similar to one, in place of the list.
    similar: Option<SimilarPart>,
    /// Vector, Results and Exact, kept from one search to the next until the tab closes.
    choices: Choices,
    about: About,
    exporting: Option<Exporting>,
    _subscriptions: Vec<Subscription>,
}

/// A key a read of the tab found.
struct SeenKey {
    known: KnownKey,
    /// As the server names it in a filter; none for the point id, which `has_id` filters.
    written: Option<String>,
}

/// The form, the JSON field, and what is wrong with the filter sent.
pub(crate) struct FilterState {
    pub form: FormFilter,
    /// Whether the key of each condition holds arrays, as `form.conditions`.
    pub arrays: Vec<bool>,
    /// The JSON field shows the filter, not the form.
    pub json: bool,
    pub field: Entity<EditorState>,
    pub suggest: Entity<Suggest>,
    /// The keys of every read of the tab: a filter that matches few points, or none, is
    /// corrected with the keys seen before it.
    seen: Vec<SeenKey>,
    /// The JSON field open as a box over the grid, laid out.
    pub expanded: bool,
    /// The form of a reopened tab, in the JSON field until the collection is known: only the driver
    /// reads JSON as the form, and the tab connects on Load.
    pending: Option<String>,
    /// JSON the app did not send, or what the server said of a filter.
    pub problem: Option<FilterProblem>,
    mark: Option<TextDecorationCollection>,
    /// The menu of All of and Any of.
    pub any_menu: Option<Entity<MenuState>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FilterProblem {
    pub text: SharedString,
    /// The bytes of the JSON field's text to mark.
    pub at: Vec<std::ops::Range<usize>>,
}

/// What a read asks of the server.
#[derive(Clone, Debug, Default, PartialEq)]
struct Sent {
    filter: Option<PointFilter>,
    order: Option<PointOrder>,
    similar: Option<Similar>,
}

/// What the strip over the points says.
struct Conditions {
    form: FormFilter,
    arrays: Vec<bool>,
    json: bool,
    text: String,
    pending: Option<String>,
    order: Option<PointOrder>,
}

/// The second connection.
enum Side {
    Closed,
    Opening(Vec<oneshot::Sender<Result<PointsHandle, SharedString>>>),
    Open(PointsHandle),
}

/// What a box is under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoxAt {
    Header(usize),
    /// A condition's chip, by its place in the form.
    Chip(usize),
    Add,
}

struct OpenBox {
    at: BoxAt,
    entity: Entity<PointFilterBox>,
    _events: Subscription,
}

/// How a read ended, for a tab that is not shown.
pub struct Ended(pub RunEnd);

impl EventEmitter<Ended> for CollectionView {}

/// The filter or the sort changed: the window reads again, as Run does.
pub struct ReadAgain;

impl EventEmitter<ReadAgain> for CollectionView {}

/// What `workspace.json` keeps of the tab changed.
pub struct Changed;

impl EventEmitter<Changed> for CollectionView {}

/// A dot was clicked: the value panel opens to show its point.
pub struct ShowPanel;

impl EventEmitter<ShowPanel> for CollectionView {}

/// Data or Visualize came to the front: the keys go to it, `⌘F` and the zoom keys included.
pub struct PageShown;

impl EventEmitter<PageShown> for CollectionView {}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Area {
    #[default]
    NotLoaded,
    Cancelled(Duration),
    /// The server has no such collection any more.
    Gone,
}

struct Work {
    since: Instant,
    /// The connection's name, for what the tab says at the end.
    name: String,
    cancelling: bool,
    /// Its entry of the history, once the read was sent.
    asked: Option<PointsAsked>,
    _task: Task<()>,
    _tick: Task<()>,
}

/// The points of the last read that gave some, kept until the next one gives its first.
struct Shown {
    run: Run,
    status: RunStatus,
    table: Table,
    find: Option<Entity<ResultFind>>,
    /// What the read asked: the arrows of the heads, and whether no point matched a filter.
    sent: Sent,
    _events: Subscription,
    _watch: Task<()>,
}

/// The points go on the freeing thread, as the rows of a Result tab.
impl Drop for Shown {
    fn drop(&mut self) {
        crate::free::later(self.run.buffer().clone());
    }
}

/// Why a read gave no points.
enum Stop {
    NotConnected(Failure),
    Read(Error),
}

impl CollectionView {
    pub fn new(record: CollectionTab, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let field = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .scroll_beyond_last_line(Some(0))
                .cursor_surrounding_lines(Some(0))
                .language(highlight::JSON);
            editor.set_soft_wrap(false, window, cx);
            editor.set_highlighter_factory(highlight::factory(), cx);
            if !record.filter.is_empty() {
                editor.set_value(table_tab::one_line(&record.filter).into_owned(), window, cx);
            }
            editor
        });
        let keys: FilterKeys = {
            let view = cx.entity().downgrade();
            Rc::new(move |cx| match view.upgrade() {
                Some(view) => view.read(cx).filter_keys(),
                None => (Vec::new(), false),
            })
        };
        let suggest = cx.new(|cx| Suggest::of_filter(field.clone(), keys, cx));
        let subscriptions = vec![
            cx.subscribe(&field, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.json_edited(cx);
                }
            }),
            cx.on_focus_in(&field.focus_handle(cx), window, |this, window, cx| {
                this.set_expanded(true, false, window, cx);
            }),
            cx.on_focus_out(&field.focus_handle(cx), window, |this, _, window, cx| {
                this.set_expanded(false, false, window, cx);
            }),
        ];
        let pending = (!record.json && !record.filter.is_empty())
            .then(|| table_tab::one_line(&record.filter).into_owned());
        let order = record.order.as_ref().map(|order| PointOrder {
            key: order.key.clone(),
            descending: order.descending,
        });
        let mut view = Self {
            filter: FilterState {
                form: FormFilter::default(),
                arrays: Vec::new(),
                json: record.json || pending.is_some(),
                field,
                suggest,
                seen: Vec::new(),
                expanded: false,
                pending,
                problem: None,
                mark: None,
                any_menu: None,
            },
            record,
            points: None,
            saved: None,
            side: Side::Closed,
            words: None,
            info: None,
            woken: false,
            waits: false,
            deleted: false,
            area: Area::NotLoaded,
            work: None,
            shown: None,
            problem: None,
            pins: Vec::new(),
            order,
            sent: None,
            left_out: None,
            _counting: None,
            ties: None,
            filter_box: None,
            dismissed_at: None,
            map: MapPart::default(),
            similar: None,
            choices: Choices::default(),
            about: About::default(),
            exporting: None,
            _subscriptions: subscriptions,
        };
        view.mark_outside(cx);
        view
    }

    pub fn id(&self) -> TabId {
        self.record.id
    }

    pub fn connection(&self) -> ConnectionId {
        self.record.connection
    }

    pub fn collection(&self) -> &str {
        &self.record.collection
    }

    pub fn title(&self) -> SharedString {
        self.record.collection.clone().into()
    }

    /// As `workspace.json` keeps it, at `place` among the tabs.
    pub fn record(&self, place: usize) -> CollectionTab {
        let mut record = self.record.clone();
        record.place = place;
        record
    }

    /// Data reads its points.
    pub fn is_reading(&self) -> bool {
        self.work.is_some()
    }

    /// The part in front runs: the read of Data, or a Run of Visualize.
    pub fn is_running(&self) -> bool {
        match self.record.page {
            CollectionPage::Data => self.work.is_some(),
            CollectionPage::Visualize => self.map.work.is_some(),
            CollectionPage::Properties => self.about.work.is_some(),
        }
    }

    pub fn is_cancelling(&self) -> bool {
        match self.record.page {
            CollectionPage::Data => self.work.as_ref().is_some_and(|work| work.cancelling),
            CollectionPage::Visualize => self.map.work.as_ref().is_some_and(|work| work.cancelling),
            CollectionPage::Properties => {
                self.about.work.as_ref().is_some_and(|work| work.cancelling)
            }
        }
    }

    pub fn page(&self) -> CollectionPage {
        self.record.page
    }

    pub fn map_choices(&self) -> &MapChoices {
        &self.record.visualize
    }

    pub fn map_chart(&self) -> Option<&Entity<MapChart>> {
        self.map.chart.as_ref()
    }

    pub fn graph_chart(&self) -> Option<&Entity<MapChart>> {
        self.map.graph.as_ref()
    }

    /// The chart of the view shown: the map or the graph.
    pub fn shown_chart(&self) -> Option<&Entity<MapChart>> {
        self.map.chart_of(self.record.visualize.view)
    }

    pub fn map_stop(&self) -> Option<&MapStop> {
        self.map.stop.as_ref()
    }

    pub fn graph_stop(&self) -> Option<&MapStop> {
        self.map.graph_stop.as_ref()
    }

    /// Add 10 similar is under way.
    pub fn is_adding(&self) -> bool {
        self.map.adding.is_some()
    }

    pub fn map_problem(&self) -> Option<&SharedString> {
        self.map.problem.as_ref()
    }

    /// Where the Run under way has got to.
    pub fn map_progress(&self) -> Option<&MapStage> {
        self.map.work.as_ref().map(|work| &work.stage)
    }

    pub fn map_menu(&self) -> Option<Picker> {
        self.map.menu.as_ref().map(|(which, _)| *which)
    }

    /// Visualize's own connection is open.
    pub fn has_map_connection(&self) -> bool {
        self.map.points.is_some()
    }

    pub fn is_deleted(&self) -> bool {
        self.deleted
    }

    pub fn is_woken(&self) -> bool {
        self.woken
    }

    pub fn wake(&mut self) {
        self.woken = true;
        self.waits = false;
    }

    /// Nothing was read yet, and nothing is being read.
    pub fn is_blank(&self) -> bool {
        self.work.is_none()
            && self.shown.is_none()
            && self.area == Area::NotLoaded
            && self.similar.is_none()
    }

    pub fn area(&self) -> Area {
        self.area
    }

    pub fn problem(&self) -> Option<&SharedString> {
        self.problem.as_ref()
    }

    pub fn status(&self) -> Option<&RunStatus> {
        self.shown.as_ref().map(|shown| &shown.status)
    }

    pub fn info(&self) -> Option<&CollectionInfo> {
        self.info.as_ref()
    }

    pub fn form(&self) -> &FormFilter {
        &self.filter.form
    }

    pub fn order(&self) -> Option<&PointOrder> {
        self.order.as_ref()
    }

    pub fn is_json(&self) -> bool {
        self.filter.json
    }

    pub fn json_field(&self) -> &Entity<EditorState> {
        &self.filter.field
    }

    pub fn suggest(&self) -> &Entity<Suggest> {
        &self.filter.suggest
    }

    pub fn is_expanded(&self) -> bool {
        self.filter.expanded
    }

    pub fn filter_problem(&self) -> Option<&FilterProblem> {
        self.filter.problem.as_ref()
    }

    pub fn left_out(&self) -> Option<(u64, &PointOrder)> {
        let order = self.shown.as_ref()?.sent.order.as_ref()?;
        let points = self.left_out.filter(|points| *points > 0)?;
        Some((points, order))
    }

    /// The key the read shown stopped at, and how many points of one value it reads past.
    pub fn ties(&self) -> Option<(&str, usize)> {
        self.ties.as_ref().map(|(key, most)| (key.as_str(), *most))
    }

    pub fn box_at(&self) -> Option<BoxAt> {
        self.filter_box.as_ref().map(|open| open.at)
    }

    pub fn filter_box(&self) -> Option<&Entity<PointFilterBox>> {
        self.filter_box.as_ref().map(|open| &open.entity)
    }

    pub fn session_view(&self) -> SessionView<'_> {
        let (points, work) = match self.record.page {
            CollectionPage::Data => (self.points.as_ref(), self.work.is_some()),
            CollectionPage::Visualize => (self.map.points.as_ref(), self.map.work.is_some()),
            CollectionPage::Properties => (None, self.about.work.is_some()),
        };
        let side = match &self.side {
            Side::Open(points) => Some(points),
            _ => None,
        };
        let open = points.or(self.points.as_ref());
        match open.or(self.map.points.as_ref()).or(side) {
            Some(points) => SessionView::Connected(points.server()),
            None if work => SessionView::Connecting,
            None => SessionView::NotConnected,
        }
    }

    pub fn is_connected(&self) -> bool {
        self.points.is_some() || self.map.points.is_some() || self.has_side()
    }

    /// The second connection is open.
    pub fn has_side(&self) -> bool {
        matches!(self.side, Side::Open(_))
    }

    /// The grid in front: of the points, or of a part of Properties.
    pub fn shown_table(&self) -> Option<Table> {
        let table = match self.record.page {
            CollectionPage::Data => self.shown.as_ref().map(|shown| &shown.table),
            CollectionPage::Visualize => None,
            CollectionPage::Properties => self.about.table(),
        };
        table.cloned()
    }

    /// A point the panel shows came from this tab: from the grid of Data, or a dot of the map.
    pub fn owns_pick(&self, table: EntityId) -> bool {
        let grid = self.shown.as_ref().map(|shown| shown.table.entity_id());
        let chart = self.map.chart.as_ref().map(Entity::entity_id);
        let graph = self.map.graph.as_ref().map(Entity::entity_id);
        grid == Some(table) || chart == Some(table) || graph == Some(table)
    }

    /// The read shown found no point, with a filter: the tab says so, with Clear Filter.
    pub fn no_match(&self) -> bool {
        self.shown.as_ref().is_some_and(|shown| {
            shown.status.loaded == 0
                && shown.status.state == RunState::Done
                && shown.sent.filter.is_some()
        })
    }

    /// Find in the points.
    pub fn result_find(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ResultFind>> {
        if self.record.page == CollectionPage::Properties {
            return self.about.result_find(window, cx);
        }
        let shown = self.shown.as_mut()?;
        let table = shown.table.clone();
        let find = shown
            .find
            .get_or_insert_with(|| cx.new(|cx| ResultFind::new(table, window, cx)));
        Some(find.clone())
    }

    pub fn shown_find(&self, cx: &App) -> Option<Entity<ResultFind>> {
        let find = match self.record.page {
            CollectionPage::Properties => self.about.find(),
            _ => self.shown.as_ref()?.find.clone(),
        };
        find.filter(|find| find.read(cx).is_open())
    }

    pub fn copy_text(&self, headers: bool, cx: &App) -> Option<(String, Pick)> {
        let table = match self.record.page {
            CollectionPage::Properties => self.about.table()?.read(cx),
            _ => self.shown.as_ref()?.table.read(cx),
        };
        let pick = ResultGrid::pick(table)?;
        Some((table.delegate().copy_text(&pick, headers), pick))
    }

    pub fn pin_column(&mut self, col: usize, pinned: bool, cx: &mut Context<Self>) {
        let Some(shown) = &self.shown else {
            return;
        };
        self.pins = shown.table.update(cx, |table, cx| {
            ResultGrid::pin_column(table, col, pinned, cx);
            table.delegate().pin_names()
        });
    }

    /// The filter and the sort a read sends now.
    fn query(&self, cx: &App) -> Sent {
        let filter = if self.filter.json {
            let text = self.filter.field.read(cx).value().trim().to_owned();
            (!text.is_empty()).then_some(PointFilter::Json(text))
        } else if self.filter.form.conditions.is_empty() {
            None
        } else {
            Some(PointFilter::Form(self.filter.form.clone()))
        };
        Sent {
            filter,
            order: self.order.clone(),
            similar: None,
        }
    }

    fn conditions(&self, cx: &App) -> Conditions {
        Conditions {
            form: self.filter.form.clone(),
            arrays: self.filter.arrays.clone(),
            json: self.filter.json,
            text: self.filter.field.read(cx).value().to_string(),
            pending: self.filter.pending.clone(),
            order: self.order.clone(),
        }
    }

    /// Gives back the conditions the strip had.
    fn put_conditions(
        &mut self,
        conditions: Conditions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Conditions {
        let had = self.conditions(cx);
        self.close_box(false, window, cx);
        self.filter.form = conditions.form;
        self.filter.arrays = conditions.arrays;
        self.filter.json = conditions.json;
        self.filter.pending = conditions.pending;
        self.order = conditions.order;
        if had.text != conditions.text {
            self.filter.field.update(cx, |editor, cx| {
                editor.set_value(conditions.text, window, cx)
            });
        }
        self.set_filter_problem(None, cx);
        self.mark_outside(cx);
        had
    }

    /// Load, Run and `⌘↵`: the points from the first one again, with the filter and the sort.
    /// The connection stays open between reads, and one that dropped is opened again.
    pub fn run(&mut self, saved: &SavedConnection, window: &mut Window, cx: &mut Context<Self>) {
        if self.work.is_some() || self.deleted {
            return;
        }
        self.woken = true;
        self.waits = false;
        self.problem = None;
        self.set_filter_problem(None, cx);
        self.saved = Some(saved.clone());
        if self.similar.is_some() {
            return self.search(window, cx);
        }
        let opening = self
            .points
            .clone()
            .ok_or_else(|| connect::open_points(saved, cx));
        let name = self.record.collection.clone();
        let sent = self.query(cx);
        self.sent = Some(sent.clone());
        let task = cx.spawn_in(window, async move |this, cx| {
            let read = read(&this, opening, name, sent, cx).await;
            let _ = this.update_in(cx, |this, window, cx| match read {
                Ok((run, status)) => this.arrived(run, status, window, cx),
                Err(stop) => this.stopped(stop, cx),
            });
        });
        self.follow_work(task, cx);
    }

    fn follow_work(&mut self, task: Task<()>, cx: &mut Context<Self>) {
        self.work = Some(self.working(task, cx));
        cx.notify();
    }

    /// A request under way, its time drawn again as it goes on.
    fn working(&self, task: Task<()>, cx: &Context<Self>) -> Work {
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        });
        let name = self.saved.as_ref().map(|saved| saved.name.clone());
        Work {
            since: Instant::now(),
            name: name.unwrap_or_default(),
            cancelling: false,
            asked: None,
            _task: task,
            _tick: tick,
        }
    }

    /// The filter or the sort changed: what is read now stops, and the window reads again.
    /// The map is not drawn again: Visualize waits for Run, and Data reads only once it has
    /// read before.
    fn read_again(&mut self, cx: &mut Context<Self>) {
        self.save(cx);
        if let Some(similar) = &mut self.similar
            && self.record.page != CollectionPage::Data
        {
            similar.first.again = true;
            cx.notify();
            return;
        }
        let read_before = self.shown.is_some() || self.work.is_some();
        if self.deleted || (self.record.page != CollectionPage::Data && !read_before) {
            cx.notify();
            return;
        }
        self.work = None;
        cx.emit(ReadAgain);
        cx.notify();
    }

    /// `⌘.`: the connection closes under the request, so the read ends at once; the server may go
    /// on with it. It stops what the part in front does.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.record.page == CollectionPage::Visualize {
            return self.cancel_map(cx);
        }
        let properties = self.record.page == CollectionPage::Properties;
        if !self.is_running() {
            return self.cancel_export(cx);
        }
        let reading = self.reading();
        let work = match properties {
            true => &mut self.about.work,
            false => &mut self.work,
        };
        let Some(work) = work else {
            return;
        };
        match reading {
            Some(points) => {
                work.cancelling = true;
                end_request(points, cx);
                cx.notify();
            }
            None if properties => {
                self.properties_ended(Some(Stop::Read(Error::Cancelled)), cx);
            }
            None => self.stopped(Stop::Read(Error::Cancelled), cx),
        }
    }

    /// The connection of what Data or Properties, the one in front, reads: a search and
    /// Properties go over the second one.
    fn reading(&self) -> Option<PointsHandle> {
        match &self.side {
            _ if self.record.page == CollectionPage::Data && self.similar.is_none() => {
                self.points.clone()
            }
            Side::Open(points) => Some(points.clone()),
            _ => None,
        }
    }

    /// The read of Data gives way to another over the other connection: its request ends, so
    /// the next one of its connection does not wait for its answer. Whether there was one.
    fn leave_read(&mut self, cx: &mut Context<Self>) -> bool {
        self.sent = None;
        let left = self.work.take().is_some();
        if left && let Some(points) = self.reading() {
            end_request(points, cx);
        }
        left
    }

    /// The collection read before its points: the form of a reopened tab comes back from the
    /// JSON field, unless the field was edited or the form cannot show it.
    fn info_came(
        &mut self,
        info: CollectionInfo,
        points: PointsHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(pending) = self.filter.pending.take()
            && let Ok(form) = points.filter_form(&info, &pending)
        {
            self.leave_field(window, cx);
            self.filter.json = false;
            self.set_form(form);
        }
        self.words = Some(points);
        self.info = Some(info);
        self.properties_came(window, cx);
        self.save(cx);
        cx.notify();
    }

    fn set_form(&mut self, form: FormFilter) {
        self.filter.arrays = self.arrays_of(&form);
        self.filter.form = form;
    }

    fn arrays_of(&self, form: &FormFilter) -> Vec<bool> {
        form.conditions
            .iter()
            .map(|condition| self.holds_arrays(&condition.key))
            .collect()
    }

    /// A key is compared by each value of its arrays when the first page shows arrays in it.
    fn holds_arrays(&self, key: &FilterKey) -> bool {
        let FilterKey::Payload { path, .. } = key else {
            return false;
        };
        let Some(shown) = &self.shown else {
            return false;
        };
        let name = point_filter::column_of_key(&path.join(".")).into_owned();
        shown
            .run
            .buffer()
            .columns()
            .iter()
            .any(|column| column.name == name && column.type_name.starts_with("array"))
    }

    fn arrived(
        &mut self,
        run: Run,
        status: RunStatus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if status.loaded == 0 {
            match &status.state {
                RunState::Failed(error) => {
                    return self.stopped(Stop::Read(error.clone()), cx);
                }
                RunState::Cancelled => return self.stopped(Stop::Read(Error::Cancelled), cx),
                _ => {}
            }
        }
        let since = self.work.take().map(|work| {
            if let Some(asked) = work.asked {
                asked.answered(Ok(status.loaded), Some(status.elapsed));
            }
            work.since.elapsed()
        });
        self.area = Area::NotLoaded;
        let sent = self.sent.take().unwrap_or_default();
        let mut grid = ResultGrid::new(run.buffer().clone(), Some(run.clone()));
        grid.served = Some(self.served(&sent, grid.columns(), cx));
        grid.pin_named(&self.pins);
        grid.set_state(&status.state);
        let table = cx.new(|cx| {
            TableState::new(grid, window, cx)
                .cell_selectable(true)
                .row_selectable(true)
                .row_header(false)
                .select_on_modifier_click(false)
                .col_movable(false)
                .col_selectable(false)
                .sortable(false)
                .loop_selection(false)
        });
        table.update(cx, |table, _| {
            table.delegate_mut().scroll = table.horizontal_scroll_handle.clone();
        });
        let events = cx.subscribe(&table, |_, table, event: &TableEvent, cx| {
            table.update(cx, |table, cx| {
                result::follow_table(event, table);
                cx.notify();
            });
        });
        let watch = cx.spawn({
            let mut changes = run.status();
            let table = table.entity_id();
            async move |this, cx| {
                loop {
                    let now = changes.borrow_and_update().clone();
                    let ended = now.state.is_final();
                    let open = this
                        .update(cx, |this, cx| this.follow(table, now, cx))
                        .is_ok();
                    if !open || ended || changes.changed().await.is_err() {
                        return;
                    }
                }
            }
        });
        if let (Some(since), Some(outcome)) = (since, outcome(&status)) {
            cx.emit(Ended(RunEnd::Finished {
                time: time(since),
                outcome,
            }));
        }
        self.ties = None;
        if let RunState::Failed(error) = &status.state {
            self.failed(error, cx);
        }
        self.left_out = None;
        self._counting = None;
        let count = sent.order.is_some();
        self.shown = Some(Shown {
            run,
            status,
            table,
            find: None,
            sent,
            _events: events,
            _watch: watch,
        });
        self.keep_keys(cx);
        if count {
            self.count_left_out(cx);
        }
        cx.notify();
    }

    /// The arrows, the funnels and the clicks of the heads of a read.
    fn served(&self, sent: &Sent, columns: &[qd_core::Column], cx: &Context<Self>) -> Served {
        let at = |name: &str| columns.iter().position(|column| column.name == name);
        let arrows = sent
            .order
            .as_ref()
            .and_then(|order| {
                Some(SortBy {
                    col: at(&point_filter::column_of_key(&order.key))?,
                    direction: if order.descending {
                        Direction::Descending
                    } else {
                        Direction::Ascending
                    },
                })
            })
            .into_iter()
            .collect();
        let form = match (&sent.filter, &self.words, &self.info) {
            (Some(PointFilter::Form(form)), ..) => Some(form.clone()),
            (Some(PointFilter::Json(text)), Some(words), Some(info)) => {
                words.filter_form(info, text).ok()
            }
            _ => None,
        };
        let filtered = form
            .iter()
            .flat_map(|form| &form.conditions)
            .filter_map(|condition| at(&point_filter::column_name(&condition.key)))
            .collect();
        let view = cx.entity().downgrade();
        let score = sent
            .similar
            .as_ref()
            .and_then(|similar| self.score(similar, at(similar::SCORE)?));
        Served {
            arrows,
            empty: match sent.similar {
                Some(_) => t!("similar.none").into(),
                None => t!("collection.no_points").into(),
            },
            // The grid asks from inside its own update, and the answer reads the grid.
            ask: Some(Rc::new(move |asked, window, cx| {
                let view = view.clone();
                window.defer(cx, move |window, cx| {
                    let _ = view.update(cx, |view, cx| view.asked(asked, window, cx));
                });
            })),
            filtered,
            unsortable: columns
                .iter()
                .enumerate()
                .filter_map(|(col, column)| Some((col, self.cannot_sort(&column.name)?)))
                .collect(),
            score,
            no_similar: self.no_similar(),
        }
    }

    /// Why the server cannot sort by a column: only a number or date key with an index.
    fn cannot_sort(&self, name: &str) -> Option<SharedString> {
        if self.similar.is_some() {
            return Some(t!("similar.in_order").into());
        }
        let database = self.database();
        if name == point_filter::ID {
            return Some(t!("point_filter.sort_id").into());
        }
        let index = self
            .info
            .as_ref()
            .and_then(|info| info.index(point_filter::key_of_column(name)));
        match index {
            Some(index) if index.kind.sorts() => None,
            Some(index) => Some(
                t!(
                    "point_filter.sort_kind",
                    database = database,
                    key = name,
                    kind = index.kind.name()
                )
                .into(),
            ),
            None => Some(
                t!(
                    "point_filter.sort_no_index",
                    database = database,
                    key = name
                )
                .into(),
            ),
        }
    }

    /// The server's product: `Qdrant`.
    fn database(&self) -> SharedString {
        self.words
            .as_ref()
            .or(self.points.as_ref())
            .map(|points| points.server().product.clone().into())
            .unwrap_or_default()
    }

    /// A click on a head: by that key, ascending, descending, then not.
    fn asked(&mut self, asked: Asked, _: &mut Window, cx: &mut Context<Self>) {
        let Asked::Click { col, .. } = asked else {
            return;
        };
        let Some(name) = self.column_name(col, cx) else {
            return;
        };
        if self.cannot_sort(&name).is_some() {
            return;
        }
        let key = point_filter::key_of_column(&name);
        let next = match &self.order {
            Some(order) if order.key == key && !order.descending => Some(true),
            Some(order) if order.key == key => None,
            _ => Some(false),
        };
        self.order = next.map(|descending| PointOrder {
            key: key.to_owned(),
            descending,
        });
        self.read_again(cx);
    }

    fn column_name(&self, col: usize, cx: &App) -> Option<String> {
        let table = self.shown.as_ref()?.table.read(cx);
        Some(table.delegate().columns().get(col)?.name.clone())
    }

    /// Sort Ascending, Sort Descending and Clear Sort of a column's menu; with no column, the ×
    /// of the sort's chip and Clear Sort of the line of points left out.
    pub fn sort(
        &mut self,
        col: Option<usize>,
        direction: Option<Direction>,
        cx: &mut Context<Self>,
    ) {
        let name = col.and_then(|col| self.column_name(col, cx));
        self.order = match (name, direction) {
            (Some(name), Some(direction)) if self.cannot_sort(&name).is_none() => {
                Some(PointOrder {
                    key: point_filter::key_of_column(&name).to_owned(),
                    descending: direction == Direction::Descending,
                })
            }
            (Some(name), None)
                if self
                    .order
                    .as_ref()
                    .is_some_and(|order| order.key != point_filter::key_of_column(&name)) =>
            {
                return;
            }
            (_, Some(_)) => return,
            (_, None) => None,
        };
        self.read_again(cx);
    }

    /// Counts the points the sort of the read shown leaves out, on the second connection.
    fn count_left_out(&mut self, cx: &mut Context<Self>) {
        let (Some(info), Some(shown)) = (self.info.clone(), &self.shown) else {
            return;
        };
        let query = PointQuery {
            filter: shown.sent.filter.clone(),
            order: shown.sent.order.clone(),
            ..PointQuery::default()
        };
        let table = shown.table.entity_id();
        let side = self.side(cx);
        self._counting = Some(cx.spawn(async move |this, cx| {
            let Ok(Ok(points)) = side.await else {
                return;
            };
            let Ok(asking) = this.update(cx, |_, cx| {
                cx.global::<EngineBridge>()
                    .spawn(async move { points.left_out(info, query).await })
            }) else {
                return;
            };
            let counted = asking.await.ok().and_then(Result::ok);
            let _ = this.update(cx, |this, cx| {
                match &mut this.similar {
                    Some(similar) if similar.first.holds(table) => similar.first.left_out = counted,
                    _ => this.left_out = counted,
                }
                cx.notify();
            });
        }));
    }

    /// The second connection, opened at the first need.
    fn side(
        &mut self,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<PointsHandle, SharedString>> {
        let (send, receive) = oneshot::channel();
        match &mut self.side {
            Side::Open(points) => {
                let _ = send.send(Ok(points.clone()));
            }
            Side::Opening(waiting) => waiting.push(send),
            Side::Closed => {
                let Some(saved) = self.saved.clone() else {
                    let _ = send.send(Err(t!("connection.engine_stopped").into()));
                    return receive;
                };
                let opening: Opening = connect::open_points(&saved, cx);
                self.side = Side::Opening(vec![send]);
                cx.spawn(async move |this, cx| {
                    let opened = opening.await;
                    let _ = this.update(cx, |this, cx| {
                        let waiting = match std::mem::replace(&mut this.side, Side::Closed) {
                            Side::Opening(waiting) => waiting,
                            other => {
                                this.side = other;
                                Vec::new()
                            }
                        };
                        let answer = match opened {
                            Ok((points, _)) => {
                                this.side = Side::Open(points.clone());
                                Ok(points)
                            }
                            Err(failure) => Err(failure.reason),
                        };
                        for wait in waiting {
                            let _ = wait.send(answer.clone());
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        receive
    }

    /// One point, on the second connection: its payload, or with its vectors.
    pub fn read_point(
        &mut self,
        id: PointId,
        with_vectors: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<Option<Point>, SharedString>> {
        let side = self.side(cx);
        let collection = self.record.collection.clone();
        cx.spawn(async move |this, cx| {
            let stopped = || SharedString::from(t!("connection.engine_stopped").into_owned());
            let points = side.await.map_err(|_| stopped())??;
            let asking = this
                .update(cx, |_, cx| {
                    let points = points.clone();
                    cx.global::<EngineBridge>()
                        .spawn(async move { points.point(&collection, id, with_vectors).await })
                })
                .map_err(|_| stopped())?;
            match asking.await.map_err(|_| stopped())? {
                Ok(point) => Ok(point),
                Err(error) => {
                    if connect::is_lost(&error) {
                        let _ = this.update(cx, |this, cx| this.close_side(cx));
                    }
                    Err(failure_text(&error))
                }
            }
        })
    }

    fn close_side(&mut self, cx: &mut Context<Self>) {
        if let Side::Open(points) = std::mem::replace(&mut self.side, Side::Closed) {
            connect::close_points(Some(points), cx);
        }
    }

    /// More points of the read shown, or its end.
    fn follow(&mut self, table: EntityId, status: RunStatus, cx: &mut Context<Self>) {
        let away = self
            .similar
            .as_mut()
            .filter(|similar| similar.first.holds(table));
        let is_away = away.is_some();
        let shown = match away {
            Some(similar) => similar.first.shown.as_mut(),
            None => self.shown.as_mut(),
        };
        let Some(shown) =
            shown.filter(|shown| shown.table.entity_id() == table && shown.status != status)
        else {
            return;
        };
        shown.table.update(cx, |table, cx| {
            table.delegate_mut().set_state(&status.state);
            ResultGrid::rows_came(table, cx);
            cx.notify();
        });
        shown.status = status.clone();
        match &status.state {
            RunState::Failed(error) if is_away => self.failed_away(error, cx),
            RunState::Failed(error) => self.failed(error, cx),
            _ => {}
        }
        cx.notify();
    }

    fn stopped(&mut self, stop: Stop, cx: &mut Context<Self>) {
        let Some(mut work) = self.work.take() else {
            return;
        };
        if let (Some(asked), Stop::Read(error)) = (work.asked.take(), &stop) {
            asked.answered(Err(error), None);
        }
        let sent = self.sent.take();
        let after = work.since.elapsed();
        let refused = self.search_stopped(&stop, sent.as_ref());
        let area = match stop {
            _ if let Some(reason) = refused => {
                self.problem = Some(reason);
                Area::NotLoaded
            }
            Stop::Read(Error::Cancelled) if self.shown.is_some() => {
                let text = t!("collection.cancelled_shown", time = time(after));
                self.problem = Some(text.into());
                Area::NotLoaded
            }
            Stop::Read(Error::Cancelled) => Area::Cancelled(after),
            Stop::Read(error) if tree::is_gone(&error) => {
                if self.shown.is_some() {
                    let gone = gone_text(&self.record.collection, &work.name);
                    let text = format!("{gone} {}", t!("collection.gone_note"));
                    self.problem = Some(text.into());
                }
                Area::Gone
            }
            Stop::Read(error) if self.filter_refused(&error, sent.as_ref(), cx) => Area::NotLoaded,
            Stop::Read(error) => {
                self.failed(&error, cx);
                Area::NotLoaded
            }
            Stop::NotConnected(failure) => {
                let text = t!("connection.not_connected", reason = failure.reason);
                self.problem = Some(text.into());
                Area::NotLoaded
            }
        };
        self.area = area;
        let reason = self.problem.clone().or_else(|| {
            self.filter
                .problem
                .as_ref()
                .map(|problem| problem.text.clone())
        });
        if let Some(reason) = reason.filter(|_| !work.cancelling) {
            cx.emit(Ended(RunEnd::Failed(reason.to_string())));
        }
        cx.notify();
    }

    /// JSON the driver did not send, or the server's refusal of a filter: said under the strip, the
    /// place marked in the JSON field.
    fn filter_refused(
        &mut self,
        error: &Error,
        sent: Option<&Sent>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(filter) = sent.and_then(|sent| sent.filter.as_ref()) else {
            return false;
        };
        let problem = match error {
            Error::FilterJson(problem) => {
                let text = match filter {
                    PointFilter::Json(text) => text.as_str(),
                    PointFilter::Form(_) => "",
                };
                match json_layout::outside(text) {
                    Some(outside) => outside_problem(&outside, true),
                    None => json_problem(problem, text),
                }
            }
            Error::Database(db) if db.code.as_deref() == Some("400") => FilterProblem {
                text: t!(
                    "point_filter.refused",
                    database = self.database(),
                    reason = server_words(&db.message)
                )
                .into(),
                at: Vec::new(),
            },
            _ => return false,
        };
        self.set_filter_problem(Some(problem), cx);
        true
    }

    fn set_filter_problem(&mut self, problem: Option<FilterProblem>, cx: &mut Context<Self>) {
        let err = color(tokens(cx).err);
        let style = HighlightStyle {
            underline: Some(UnderlineStyle {
                color: Some(err),
                thickness: px(1.),
                wavy: true,
            }),
            ..Default::default()
        };
        let decorations = problem.as_ref().map_or_else(Vec::new, |problem| {
            problem
                .at
                .iter()
                .map(|range| TextDecoration::new(range.clone(), style))
                .collect()
        });
        match &self.filter.mark {
            Some(mark) => mark.set(decorations, cx),
            None if !decorations.is_empty() => {
                let mark = self.filter.field.update(cx, |editor, cx| {
                    editor.create_decorations_collection(decorations, cx)
                });
                self.filter.mark = Some(mark);
            }
            None => {}
        }
        self.filter.problem = problem;
        cx.notify();
    }

    fn failed(&mut self, error: &Error, cx: &mut Context<Self>) {
        if let Error::TooManyTies { key, most } = error {
            self.ties = Some((key.clone(), *most));
            return;
        }
        self.problem = Some(failure_text(error));
        if connect::is_lost(error) {
            // The list All Points brings back still reads over the first connection.
            if self.similar.is_none() {
                connect::close_points(self.points.take(), cx);
            }
            self.close_side(cx);
        }
    }

    /// Disconnect, or the connection was edited: what was read stays, and the next Run opens a
    /// new connection.
    pub fn drop_points(&mut self, cx: &mut Context<Self>) {
        if self.work.is_some() {
            self.stopped(Stop::Read(Error::Cancelled), cx);
        }
        if self.map.work.is_some() {
            self.map_stopped(Stop::Read(Error::Cancelled), None, cx);
        }
        if self.about.work.is_some() {
            self.properties_ended(Some(Stop::Read(Error::Cancelled)), cx);
        }
        self.map.adding = None;
        connect::close_points(self.points.take(), cx);
        connect::close_points(self.map.points.take(), cx);
        self.close_side(cx);
        cx.notify();
    }

    pub fn connection_deleted(&mut self, cx: &mut Context<Self>) {
        self.deleted = true;
        self.drop_points(cx);
    }

    /// On quit, for the window to close them with the sessions.
    pub fn take_points(&mut self) -> Vec<PointsHandle> {
        self.stop_export();
        self.work = None;
        self.about.work = None;
        self.map.work = None;
        self.map.adding = None;
        let side = match std::mem::replace(&mut self.side, Side::Closed) {
            Side::Open(points) => Some(points),
            _ => None,
        };
        self.points
            .take()
            .into_iter()
            .chain(side)
            .chain(self.map.points.take())
            .collect()
    }

    /// The filter as `workspace.json` keeps it: the form in the server's words, or the JSON field's
    /// text in one line.
    fn save(&mut self, cx: &mut Context<Self>) {
        // Those of a search for similar points end with it.
        if self.similar.is_some() && self.record.page == CollectionPage::Data {
            return;
        }
        let (filter, json) = if let Some(pending) = &self.filter.pending {
            (pending.clone(), false)
        } else if self.filter.json {
            let text = self.filter.field.read(cx).value().to_string();
            let line = json_layout::compact(&text)
                .unwrap_or_else(|| table_tab::one_line(&text).into_owned());
            (line, true)
        } else if self.filter.form.conditions.is_empty() {
            (String::new(), false)
        } else {
            let Some(words) = &self.words else {
                return;
            };
            (words.filter_json(&self.filter.form), false)
        };
        let order = self.order.as_ref().map(|order| CollectionOrder {
            key: order.key.clone(),
            descending: order.descending,
        });
        let record = &mut self.record;
        if record.filter != filter || record.json != json || record.order != order {
            record.filter = filter;
            record.json = json;
            record.order = order;
            cx.emit(Changed);
        }
    }

    fn json_edited(&mut self, cx: &mut Context<Self>) {
        if self.filter.problem.is_some() {
            self.set_filter_problem(None, cx);
        }
        // A line break or an indent leaves the form of a reopened tab to come back.
        let text = self.filter.field.read(cx).value().to_string();
        let same =
            |pending: &str| match (json_layout::compact(pending), json_layout::compact(&text)) {
                (Some(pending), Some(text)) => pending == text,
                _ => pending.trim() == text.trim(),
            };
        if self
            .filter
            .pending
            .as_ref()
            .is_some_and(|pending| !same(pending))
        {
            self.filter.pending = None;
        }
        if self.filter.json {
            self.mark_outside(cx);
            self.save(cx);
        }
        cx.notify();
    }

    /// Text typed outside the one object of the JSON field is marked as it is typed.
    fn mark_outside(&mut self, cx: &mut Context<Self>) {
        if !self.filter.json {
            return;
        }
        let text = self.filter.field.read(cx).value().to_string();
        if let Some(outside) = json_layout::outside(&text) {
            self.set_filter_problem(Some(outside_problem(&outside, false)), cx);
        }
    }

    /// The FILTER field opens on the focus coming into it, the button at its end and `⌥↵`, and
    /// closes on the focus leaving it. `focus` puts the caret in the box it opens.
    pub fn set_expanded(
        &mut self,
        open: bool,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.filter.expanded != open {
            self.filter.expanded = open;
            self.lay_out(open, window, cx);
            self.filter.field.update(cx, |editor, cx| {
                editor.set_soft_wrap(open, window, cx);
                if !open {
                    editor.set_scroll_offset(point(px(0.), px(0.)), cx);
                }
            });
            cx.notify();
        }
        if focus && open {
            self.filter
                .field
                .update(cx, |editor, cx| editor.focus(window, cx));
        }
    }

    /// Esc, the button at the end of the box, `⌥↵` and a press outside: the box closes and the
    /// caret leaves the field, for the grid.
    pub fn leave_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self
            .filter
            .field
            .focus_handle(cx)
            .contains_focused(window, cx);
        self.set_expanded(false, false, window, cx);
        if !focused {
            return;
        }
        match &self.shown {
            Some(shown) => {
                let grid = shown.table.read(cx).focus_handle(cx);
                window.focus(&grid, cx);
            }
            None => window.blur(cx),
        }
    }

    /// The JSON laid out in the box that opens, in one line in the field that closes; text that is
    /// not JSON keeps its characters where they are, for its mark.
    fn lay_out(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.filter.field.read(cx).value().to_string();
        let shown = if open {
            json_layout::laid_out(&text)
        } else {
            json_layout::compact(&text).or_else(|| match table_tab::one_line(&text) {
                std::borrow::Cow::Owned(line) => Some(line),
                std::borrow::Cow::Borrowed(_) => None,
            })
        };
        if let Some(shown) = shown.filter(|shown| *shown != text) {
            self.filter
                .field
                .update(cx, |editor, cx| editor.set_value(shown, window, cx));
            if let Some(problem) = self.filter.problem.clone() {
                self.set_filter_problem(Some(problem), cx);
            }
        }
        if open {
            self.caret_in_object(cx);
        }
    }

    /// The caret of a box that opens goes in the object, where a press puts it otherwise; it stays
    /// where it is when text is typed outside the object, to remove it.
    fn caret_in_object(&mut self, cx: &mut Context<Self>) {
        let editor = self.filter.field.read(cx);
        let text = editor.value().to_string();
        let cursor = editor.cursor();
        if json_layout::outside(&text).is_some() {
            return;
        }
        let (Some(object), Some(at)) =
            (json_layout::object(&text), json_layout::caret_inside(&text))
        else {
            return;
        };
        if object.start < cursor && cursor < object.end {
            return;
        }
        self.filter
            .field
            .update(cx, |editor, cx| editor.set_selected_range(at..at, cx));
    }

    /// Why the form cannot show the JSON field's text: Form is off, with it.
    pub fn form_off(&self, cx: &App) -> Option<SharedString> {
        if !self.filter.json {
            return None;
        }
        let text = self.filter.field.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return None;
        }
        let (Some(words), Some(info)) = (&self.words, &self.info) else {
            return Some(t!("point_filter.form_after_load").into());
        };
        match words.filter_form(info, &text) {
            Ok(_) => None,
            Err(NotForm::Levels) => Some(t!("point_filter.json_levels").into()),
            Err(NotForm::Condition(name)) => {
                Some(t!("point_filter.json_condition", condition = name).into())
            }
            Err(NotForm::Json(problem)) => Some(json_problem(&problem, &text).text),
        }
    }

    /// Form · JSON: the form's conditions become the field's text, or the text the form, when it
    /// can show it. Nothing is read again.
    pub fn set_json(&mut self, json: bool, window: &mut Window, cx: &mut Context<Self>) {
        if json == self.filter.json {
            return;
        }
        if json {
            let text = match (&self.words, self.filter.form.conditions.is_empty()) {
                (Some(words), false) => words.filter_json(&self.filter.form),
                _ => String::new(),
            };
            self.filter
                .field
                .update(cx, |editor, cx| editor.set_value(text, window, cx));
            self.filter.json = true;
        } else {
            if self.form_off(cx).is_some() {
                return;
            }
            let text = self.filter.field.read(cx).value().trim().to_owned();
            let form = match (&self.words, &self.info) {
                (Some(words), Some(info)) if !text.is_empty() => {
                    words.filter_form(info, &text).ok()
                }
                _ => Some(FormFilter::default()),
            };
            let Some(form) = form else {
                return;
            };
            self.set_form(form);
            self.filter.json = false;
            self.leave_field(window, cx);
        }
        self.set_filter_problem(None, cx);
        self.save(cx);
        cx.notify();
    }

    /// All of or Any of.
    pub fn set_any(&mut self, any: bool, cx: &mut Context<Self>) {
        self.filter.any_menu = None;
        if self.filter.form.any == any {
            cx.notify();
            return;
        }
        self.filter.form.any = any;
        self.read_again(cx);
    }

    pub fn set_any_menu(&mut self, menu: Option<Entity<MenuState>>, cx: &mut Context<Self>) {
        self.filter.any_menu = menu;
        cx.notify();
    }

    /// The × of a condition's chip.
    pub fn remove_condition(&mut self, at: usize, cx: &mut Context<Self>) {
        if at >= self.filter.form.conditions.len() {
            return;
        }
        self.filter.form.conditions.remove(at);
        self.filter.arrays.remove(at);
        self.filter_box = None;
        self.read_again(cx);
    }

    /// Clear All, and Clear Filter when no point matched: no condition, or the JSON field
    /// empty; Clear All takes the sort too.
    pub fn clear_filter(&mut self, sort_too: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.form.conditions.clear();
        self.filter.arrays.clear();
        self.filter.pending = None;
        if self.filter.json {
            self.filter
                .field
                .update(cx, |editor, cx| editor.set_value("", window, cx));
        }
        if sort_too {
            self.order = None;
        }
        self.filter_box = None;
        self.read_again(cx);
    }

    /// Keeps the keys of the read shown for Add Condition and, each as the driver writes it for the
    /// server, for the FILTER field.
    fn keep_keys(&mut self, cx: &App) {
        let Some(shown) = &self.shown else {
            return;
        };
        let known: Vec<KnownKey> = shown
            .table
            .read(cx)
            .delegate()
            .columns()
            .iter()
            .filter(|column| {
                column.name != point_filter::OTHER_KEYS && column.name != similar::SCORE
            })
            .map(|column| KnownKey {
                name: column.name.clone(),
                detail: column.type_name.clone(),
                guess: self.guess(&column.name, cx),
            })
            .collect();
        let mut written = self.written(&known);
        for known in known {
            let key = SeenKey {
                written: written.remove(&known.name),
                known,
            };
            let seen = &mut self.filter.seen;
            match seen.iter_mut().find(|at| at.known.name == key.known.name) {
                Some(at) => *at = key,
                None => seen.push(key),
            }
        }
    }

    /// The payload keys among `known` as the server names them in a filter, by column.
    fn written(&self, known: &[KnownKey]) -> HashMap<String, String> {
        let Some(words) = &self.words else {
            return HashMap::new();
        };
        let keys: Vec<(&String, String)> = known
            .iter()
            .filter(|known| known.name != point_filter::ID)
            .map(|known| {
                let key = point_filter::key_of_column(&known.name);
                (&known.name, key.to_owned())
            })
            .filter(|(_, key)| point_filter::can_filter(std::slice::from_ref(key)))
            .collect();
        let form = FormFilter {
            any: false,
            conditions: keys
                .iter()
                .map(|(_, key)| Condition {
                    key: FilterKey::Payload {
                        path: vec![key.clone()],
                        kind: ValueKind::Text,
                    },
                    op: FilterOp::Empty,
                })
                .collect(),
        };
        let json: Json = serde_json::from_str(&words.filter_json(&form)).unwrap_or_default();
        let written = json["must"].as_array().into_iter().flatten();
        keys.into_iter()
            .zip(written)
            .filter_map(|((column, _), condition)| {
                let written = condition["is_empty"]["key"].as_str()?;
                Some((column.clone(), written.to_owned()))
            })
            .collect()
    }

    /// The keys the FILTER field is suggested, those of Add Condition but the point id, which
    /// `has_id` filters, and whether points were read: before that only the keys with an index are
    /// known.
    fn filter_keys(&self) -> (Vec<suggest::FilterKey>, bool) {
        let seen = self.filter.seen.iter().filter_map(|seen| {
            Some(suggest::FilterKey {
                name: point_filter::key_of_column(&seen.known.name).to_owned(),
                detail: seen.known.detail.clone(),
                written: seen.written.clone()?,
            })
        });
        let mut keys: Vec<suggest::FilterKey> = seen.collect();
        let read = !keys.is_empty();
        for index in self.info.iter().flat_map(|info| &info.indexes) {
            if keys.iter().any(|key| key.written == index.key) {
                continue;
            }
            keys.push(suggest::FilterKey {
                name: index.key.clone(),
                detail: format!("{} · index", index.kind.name()),
                written: index.key.clone(),
            });
        }
        (keys, read)
    }

    /// What Filter… and Add Condition need: the keys known, how text is found, the server.
    fn setup(&self, cx: &App) -> Setup {
        let seen = self.filter.seen.iter().map(|seen| {
            let mut key = seen.known.clone();
            // More points may be loaded since the read began.
            if let Some(guess) = self.guess_shown(&key.name, cx) {
                key.guess = guess;
            }
            key
        });
        let mut keys: Vec<KnownKey> = seen.collect();
        if let Some(info) = &self.info {
            for index in &info.indexes {
                let column = point_filter::column_of_key(&index.key);
                if keys.iter().any(|key| key.name == column) {
                    continue;
                }
                let path = point_filter::path_of(&index.key);
                let detail = format!("{} · index", index.kind.name());
                let column = qd_core::Column {
                    name: index.key.clone(),
                    type_name: detail.clone(),
                    nullable: Some(true),
                    origin: None,
                };
                let guess =
                    match point_filter::guess(&column, Some(&index.kind), std::iter::empty()) {
                        Guess::Known(Key {
                            key: FilterKey::Payload { kind, .. },
                            array,
                        }) => Guess::Known(Key::payload(path, kind, array)),
                        _ => Guess::Ask { path, array: false },
                    };
                keys.push(KnownKey {
                    name: index.key.clone(),
                    detail,
                    guess,
                });
            }
        }
        let (words, info) = (self.words.clone(), self.info.clone());
        let text_match: Rc<dyn Fn(&Key) -> TextMatch> =
            Rc::new(move |key: &Key| match (&words, &info, &key.key) {
                (Some(words), Some(info), FilterKey::Payload { path, .. }) => {
                    words.text_match(info, &path.join("."))
                }
                _ => TextMatch::Letters,
            });
        Setup {
            keys,
            text_match,
            database: self.database(),
        }
    }

    /// How the form compares a column.
    fn guess(&self, name: &str, cx: &App) -> Guess {
        self.guess_shown(name, cx).unwrap_or_else(|| Guess::Add {
            prefix: String::new(),
        })
    }

    fn guess_shown(&self, name: &str, cx: &App) -> Option<Guess> {
        let table = self.shown.as_ref()?.table.read(cx);
        let grid = table.delegate();
        let (col, column) = grid
            .columns()
            .iter()
            .enumerate()
            .find(|(_, column)| column.name == name)?;
        let index = self
            .info
            .as_ref()
            .and_then(|info| info.index(point_filter::key_of_column(name)))
            .map(|index| &index.kind);
        // Only an array's kind comes from its values.
        let rows = if column.type_name.starts_with("array") {
            grid.row_count().min(200)
        } else {
            0
        };
        let values: Vec<Value> = (0..rows)
            .filter_map(|row| grid.with_shown_value(row, col, Value::clone))
            .collect();
        Some(point_filter::guess(column, index, values.iter()))
    }

    /// Filter… of a column's menu: under its head, with the condition of its key when there is one.
    pub fn open_filter(&mut self, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shown) = &self.shown else {
            return;
        };
        let table = shown.table.clone();
        let grid = table.read(cx).delegate();
        if grid.score_col() == Some(col) {
            return;
        }
        let Some(column) = grid.columns().get(col).cloned() else {
            return;
        };
        let guess = self.guess(&column.name, cx);
        let current = self
            .filter
            .form
            .conditions
            .iter()
            .position(|condition| point_filter::column_name(&condition.key) == column.name);
        let entity = self.new_box(
            BoxAt::Header(col),
            guess,
            column.type_name.into(),
            current,
            window,
            cx,
        );
        table.update(cx, |table, cx| {
            ResultGrid::show_box(table, col, entity.into(), cx)
        });
    }

    /// A press on a chip while its box is open closes it, at once: the click of that press must
    /// not open it again.
    pub fn press_chip(&mut self, at: usize, position: gpui_kit::Point<Pixels>) {
        if self.box_at() == Some(BoxAt::Chip(at)) {
            self.dismissed_at = Some(position);
        }
    }

    /// A click on a condition's chip: its box, under it.
    pub fn click_chip(
        &mut self,
        at: usize,
        down: Option<gpui_kit::Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if down.is_some() && self.dismissed_at.take() == down {
            return;
        }
        let Some(condition) = self.filter.form.conditions.get(at) else {
            return;
        };
        let array = self.filter.arrays.get(at).copied().unwrap_or(false);
        let key = Key {
            key: condition.key.clone(),
            array,
        };
        let name = key.name();
        let type_name = self
            .shown
            .as_ref()
            .and_then(|shown| {
                let table = shown.table.read(cx);
                table
                    .delegate()
                    .columns()
                    .iter()
                    .find(|column| column.name == name)
                    .map(|column| column.type_name.clone())
            })
            .unwrap_or_default();
        self.new_box(
            BoxAt::Chip(at),
            Guess::Known(key),
            type_name.into(),
            Some(at),
            window,
            cx,
        );
    }

    /// Add Condition of the strip, and of the line of too many points of one value.
    pub fn add_condition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let setup = self.setup(cx);
        let entity = cx.new(|cx| PointFilterBox::add(setup, window, cx));
        self.keep_box(BoxAt::Add, entity, window, cx);
    }

    fn new_box(
        &mut self,
        at: BoxAt,
        guess: Guess,
        type_name: SharedString,
        current: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<PointFilterBox> {
        let setup = self.setup(cx);
        let condition = current.and_then(|ix| self.filter.form.conditions.get(ix).cloned());
        let entity = cx
            .new(|cx| PointFilterBox::new(guess, type_name, condition.as_ref(), setup, window, cx));
        self.keep_box(at, entity.clone(), window, cx);
        entity
    }

    fn keep_box(
        &mut self,
        at: BoxAt,
        entity: Entity<PointFilterBox>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_box(false, window, cx);
        let events = cx.subscribe_in(
            &entity,
            window,
            move |this, _, event: &PointBoxEvent, window, cx| match event {
                PointBoxEvent::Apply(condition, array) => {
                    let (condition, array) = (condition.clone(), *array);
                    this.close_box(true, window, cx);
                    this.apply(at, condition, array, cx);
                }
                PointBoxEvent::Clear => {
                    this.close_box(true, window, cx);
                    this.clear_at(at, cx);
                }
                PointBoxEvent::Cancel => this.close_box(true, window, cx),
                PointBoxEvent::Dismissed => this.close_box(false, window, cx),
            },
        );
        entity.update(cx, |filter_box, cx| filter_box.focus(window, cx));
        self.dismissed_at = None;
        self.filter_box = Some(OpenBox {
            at,
            entity,
            _events: events,
        });
        cx.notify();
    }

    /// The box closes; `back`: the keys go back to the grid.
    pub fn close_box(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.filter_box.take() else {
            return;
        };
        if let (BoxAt::Header(_), Some(shown)) = (open.at, &self.shown) {
            shown.table.update(cx, |table, cx| {
                ResultGrid::close_filter(table, back, window, cx)
            });
        } else if back && let Some(shown) = &self.shown {
            let focus = shown.table.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    /// Apply: the condition takes the place of the one it was opened on, or of the one of its
    /// key from a head, or joins the others.
    fn apply(&mut self, at: BoxAt, condition: Condition, array: bool, cx: &mut Context<Self>) {
        let conditions = &mut self.filter.form.conditions;
        let place = match at {
            BoxAt::Chip(ix) => Some(ix).filter(|ix| *ix < conditions.len()),
            BoxAt::Header(_) => conditions
                .iter()
                .position(|old| old.key.name() == condition.key.name()),
            BoxAt::Add => None,
        };
        match place {
            Some(ix) => {
                conditions[ix] = condition;
                self.filter.arrays[ix] = array;
            }
            None => {
                conditions.push(condition);
                self.filter.arrays.push(array);
            }
        }
        self.read_again(cx);
    }

    fn clear_at(&mut self, at: BoxAt, cx: &mut Context<Self>) {
        let place = match at {
            BoxAt::Chip(ix) => Some(ix),
            BoxAt::Header(col) => self.column_name(col, cx).and_then(|name| {
                self.filter
                    .form
                    .conditions
                    .iter()
                    .position(|condition| point_filter::column_name(&condition.key) == name)
            }),
            BoxAt::Add => None,
        };
        if let Some(ix) = place {
            self.remove_condition(ix, cx);
        }
    }

    /// The words of each chip, in the order of the form.
    pub fn chips(&self) -> Vec<String> {
        self.filter
            .form
            .conditions
            .iter()
            .zip(&self.filter.arrays)
            .map(|(condition, array)| {
                let text = match (&self.words, &self.info, &condition.key) {
                    (Some(words), Some(info), FilterKey::Payload { path, .. }) => {
                        words.text_match(info, &path.join("."))
                    }
                    _ => TextMatch::Letters,
                };
                point_filter::chip(condition, *array, text)
            })
            .collect()
    }
}

/// Visualize.
impl CollectionView {
    /// Data, Visualize or Properties: nothing is read on the way.
    pub fn set_page(&mut self, page: CollectionPage, window: &mut Window, cx: &mut Context<Self>) {
        if self.record.page == page {
            return;
        }
        self.close_map_menu(window, cx);
        // The strip of a search is its own; Visualize goes by the list's.
        let to_or_from_data =
            CollectionPage::Data == page || self.record.page == CollectionPage::Data;
        if to_or_from_data && let Some(mut similar) = self.similar.take() {
            similar.other = self.put_conditions(similar.other, window, cx);
            self.similar = Some(similar);
        }
        self.record.page = page;
        if page == CollectionPage::Properties {
            self.fill_properties(window, cx);
        }
        cx.emit(Changed);
        cx.emit(PageShown);
        cx.notify();
    }

    /// Map or Graph: each keeps its picture, and nothing is read on the way.
    pub fn set_view(&mut self, view: ChartView, window: &mut Window, cx: &mut Context<Self>) {
        if self.record.visualize.view == view {
            return;
        }
        self.close_map_menu(window, cx);
        self.record.visualize.view = view;
        cx.emit(Changed);
        cx.emit(PageShown);
        cx.notify();
    }

    /// Run, `⌘↵` and Load: the read of Data, a Run of Visualize, or the read of Properties.
    pub fn run_page(
        &mut self,
        saved: &SavedConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.record.page {
            CollectionPage::Data => self.run(saved, window, cx),
            CollectionPage::Visualize => self.run_map(saved, window, cx),
            CollectionPage::Properties => self.read_properties(saved, window, cx),
        }
    }

    /// A sample of the points with their nearest, placed by the core, over Visualize's own
    /// connection, opened at the first Run.
    pub fn run_map(
        &mut self,
        saved: &SavedConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.map.work.is_some() || self.deleted {
            return;
        }
        self.map.problem = None;
        self.set_filter_problem(None, cx);
        self.saved = Some(saved.clone());
        let opening = self
            .map
            .points
            .clone()
            .ok_or_else(|| connect::open_points(saved, cx));
        let name = self.record.collection.clone();
        let filter = self.query(cx).filter;
        let choices = &self.record.visualize;
        let view = choices.view;
        let (points, shape) = match view {
            ChartView::Map => (crate::point_map::points_choice(choices.points), None),
            ChartView::Graph => (
                crate::point_map::graph_points_choice(choices.graph.points),
                Some(GraphShape {
                    links: crate::point_map::links_choice(choices.graph.links),
                    tree: choices.graph.tree,
                }),
            ),
        };
        let chosen = choices.vector.clone();
        let asked = MapAsked {
            name,
            filter: filter.clone(),
            points,
            chosen,
            shape,
        };
        let task = cx.spawn_in(window, async move |this, cx| {
            let drawn = draw(&this, opening, asked, cx).await;
            let _ = this.update_in(cx, |this, window, cx| match drawn {
                Ok(drawn) => this.map_arrived(drawn, window, cx),
                Err(stop) => this.map_stopped(stop, filter, cx),
            });
        });
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        });
        self.map.work = Some(MapWork {
            view,
            since: Instant::now(),
            points,
            stage: MapStage::Reading,
            cancelling: false,
            asked: None,
            payloads: None,
            interim: None,
            _parse: None,
            _task: task,
            _tick: tick,
        });
        cx.notify();
    }

    /// The stage of the placing; payloads that came with it are read as objects off the UI thread,
    /// once, for the dots to take their colors while they move.
    pub fn map_stage(&mut self, stage: MapStage, cx: &mut Context<Self>) {
        let Some(work) = &mut self.map.work else {
            return;
        };
        if let MapStage::Placing {
            payloads: Some(read),
            ..
        } = &stage
            && !work
                .payloads
                .as_ref()
                .is_some_and(|known| Arc::ptr_eq(known, read))
        {
            work.payloads = Some(read.clone());
            let read = read.clone();
            work._parse = Some(cx.spawn(async move |this, cx| {
                let parsing = read.clone();
                let payloads = cx
                    .background_executor()
                    .spawn(async move { crate::point_map::parse(&parsing) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    let color_by = this.record.visualize.color_by.clone();
                    if let Some(work) = &mut this.map.work
                        && work
                            .payloads
                            .as_ref()
                            .is_some_and(|known| Arc::ptr_eq(known, &read))
                    {
                        work.interim = Some(Interim::colored(Rc::new(payloads), color_by));
                        cx.notify();
                    }
                });
            }));
        }
        work.stage = stage;
        cx.notify();
    }

    fn map_arrived(&mut self, drawn: Drawn, window: &mut Window, cx: &mut Context<Self>) {
        let Some(work) = self.map.work.take() else {
            return;
        };
        let Drawn {
            map,
            lines,
            payloads,
            facts,
        } = drawn;
        let points = map.places.len();
        if let Some(asked) = work.asked {
            asked.answered(Ok(points), None);
        }
        let color_by = self.record.visualize.color_by.clone();
        let graph = self.record.visualize.graph.clone();
        let chart = cx.new(|_| match lines {
            Some(lines) => MapChart::new_graph(map, lines, payloads, color_by, facts, &graph),
            None => MapChart::new(map, payloads, color_by, facts),
        });
        let events = cx.subscribe_in(&chart, window, |this, _, event: &ChartEvent, window, cx| {
            match event {
                ChartEvent::Picked(Some(_)) => cx.emit(ShowPanel),
                ChartEvent::Picked(None) | ChartEvent::Busy => {}
                ChartEvent::Filter(ids) => this.filter_to(ids, window, cx),
                ChartEvent::Tree(tree) => {
                    this.record.visualize.graph.tree = *tree;
                    cx.emit(Changed);
                }
                ChartEvent::DotSize(size) => {
                    this.record.visualize.graph.dot_size = *size;
                    cx.emit(Changed);
                }
            }
            cx.notify();
        });
        match work.view {
            ChartView::Map => {
                self.map.stop = None;
                self.map._events = Some(events);
                self.map.chart = Some(chart);
            }
            ChartView::Graph => {
                self.map.graph_stop = None;
                self.map._graph_events = Some(events);
                self.map.adding = None;
                self.map.graph = Some(chart);
            }
        }
        cx.emit(Ended(RunEnd::Finished {
            time: time(work.since.elapsed()),
            outcome: t!("visualize.drawn", points = count(points)).into(),
        }));
        cx.notify();
    }

    /// Why a Run drew nothing. The map shown stays for a cancel and for what the server said; what
    /// the server's answer says of the collection takes its place.
    fn map_stopped(&mut self, stop: Stop, filter: Option<PointFilter>, cx: &mut Context<Self>) {
        let Some(mut work) = self.map.work.take() else {
            return;
        };
        if let (Some(asked), Stop::Read(error)) = (work.asked.take(), &stop) {
            asked.answered(Err(error), None);
        }
        let after = work.since.elapsed();
        let view = work.view;
        let gone_map = |this: &mut Self, stop: MapStop| match view {
            ChartView::Map => {
                this.map.chart = None;
                this.map._events = None;
                this.map.stop = Some(stop);
            }
            ChartView::Graph => {
                this.map.graph = None;
                this.map._graph_events = None;
                this.map.adding = None;
                this.map.graph_stop = Some(stop);
            }
        };
        match stop {
            Stop::Read(Error::Cancelled) if self.map.chart_of(view).is_some() => {
                let text = t!("visualize.cancelled_shown", time = time(after));
                self.map.problem = Some(text.into());
            }
            Stop::Read(Error::Cancelled) => match view {
                ChartView::Map => self.map.stop = Some(MapStop::Cancelled(after)),
                ChartView::Graph => self.map.graph_stop = Some(MapStop::Cancelled(after)),
            },
            Stop::Read(Error::ServerTooOld { needs }) => {
                let name = self.saved.as_ref().map(|saved| saved.name.clone());
                let server = self.map.points.as_ref().map(|points| points.server());
                let (database, version) = server
                    .map(|server| (server.product.clone(), server.version.clone()))
                    .unwrap_or_default();
                gone_map(
                    self,
                    MapStop::OldServer {
                        needs,
                        name: name.unwrap_or_default(),
                        database,
                        version,
                    },
                );
            }
            Stop::Read(Error::Map(problem)) => {
                let stop = match problem {
                    MapProblem::NoVectors => MapStop::NoVectors,
                    MapProblem::TooFew { found } => MapStop::TooFew {
                        found,
                        filtered: filter.is_some(),
                        vector: self.map_vector_name(),
                    },
                    MapProblem::LimitTooLow { most } => MapStop::LimitTooLow { most },
                };
                gone_map(self, stop);
            }
            Stop::Read(error) if tree::is_gone(&error) => {
                let name = self
                    .saved
                    .as_ref()
                    .map_or(String::new(), |saved| saved.name.clone());
                self.map.problem = Some(gone_text(&self.record.collection, &name).into());
            }
            Stop::Read(error)
                if self.filter_refused(
                    &error,
                    Some(&Sent {
                        filter: filter.clone(),
                        ..Sent::default()
                    }),
                    cx,
                ) => {}
            Stop::Read(error) => {
                self.map.problem = Some(failure_text(&error));
                if connect::is_lost(&error) {
                    connect::close_points(self.map.points.take(), cx);
                }
            }
            Stop::NotConnected(failure) => {
                let text = t!("connection.not_connected", reason = failure.reason);
                self.map.problem = Some(text.into());
            }
        }
        let reason = self.map.problem.clone().or_else(|| {
            self.filter
                .problem
                .as_ref()
                .map(|problem| problem.text.clone())
        });
        if let Some(reason) = reason.filter(|_| !work.cancelling) {
            cx.emit(Ended(RunEnd::Failed(reason.to_string())));
        }
        cx.notify();
    }

    /// Filter of a selection on the map: the strip, in JSON, keeps only those points, within the
    /// filter it had. As for any change of the filter, the map waits for Run and Data reads again
    /// if it had read.
    fn filter_to(&mut self, ids: &[PointId], window: &mut Window, cx: &mut Context<Self>) {
        let had = if self.filter.json {
            Some(self.filter.field.read(cx).value().to_string())
        } else {
            match &self.words {
                Some(words) if !self.filter.form.conditions.is_empty() => {
                    Some(words.filter_json(&self.filter.form))
                }
                _ => None,
            }
        };
        let text = crate::point_map::has_id_filter(had.as_deref(), ids);
        self.filter.pending = None;
        self.filter
            .field
            .update(cx, |editor, cx| editor.set_value(text, window, cx));
        self.filter.json = true;
        self.filter_box = None;
        self.set_filter_problem(None, cx);
        self.read_again(cx);
    }

    /// The vector of the next Run, as the app names it.
    fn map_vector_name(&self) -> String {
        let chosen = self.record.visualize.vector.as_deref();
        let vector = self
            .info
            .as_ref()
            .and_then(|info| visualize::vector_of(info, chosen));
        visualize::vector_name(vector)
    }

    /// `⌘.` and Cancel: the placing stops after the round under way, and the connection closes
    /// under a request.
    fn cancel_map(&mut self, cx: &mut Context<Self>) {
        let Some(work) = &mut self.map.work else {
            return;
        };
        match self.map.points.clone() {
            Some(points) => {
                work.cancelling = true;
                drop(
                    cx.global::<EngineBridge>()
                        .spawn(async move { points.cancel().await }),
                );
                cx.notify();
            }
            None => self.map_stopped(Stop::Read(Error::Cancelled), None, cx),
        }
    }

    /// Opens the menu of a picker, or closes it when it is open.
    pub fn toggle_map_menu(&mut self, which: Picker, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.map.menu.as_ref().map(|(open, _)| *open);
        self.close_map_menu(window, cx);
        if open == Some(which) {
            return;
        }
        let (items, checked) = visualize::menu_size(self, which, cx);
        if items == 0 {
            return;
        }
        let menu = ui::menu::open(items, checked, window, cx);
        self.map.menu = Some((which, menu));
        cx.notify();
    }

    pub fn close_map_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, menu)) = self.map.menu.take() {
            ui::menu::restore_focus(&menu, window, cx);
            cx.notify();
        }
    }

    /// Points and Vector take the next Run; Color by colors the dots again now, from the payloads
    /// in memory.
    pub fn choose_map(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        self.close_map_menu(window, cx);
        if let Choice::SimilarVector(vector) = choice {
            self.choices.vector = vector;
            cx.notify();
            return;
        }
        let choices = &mut self.record.visualize;
        match choice {
            Choice::SimilarVector(_) => {}
            Choice::Points(points) => match choices.view {
                ChartView::Map => choices.points = points,
                ChartView::Graph => choices.graph.points = points,
            },
            Choice::Links(links) => {
                choices.graph.links = links;
                if let Some(graph) = &self.map.graph {
                    graph.update(cx, |graph, cx| graph.set_links(links, cx));
                }
            }
            Choice::Label(label) => {
                choices.graph.label = label.clone();
                if let Some(graph) = &self.map.graph {
                    graph.update(cx, |graph, cx| graph.set_label(label, cx));
                }
            }
            Choice::Vector(vector) => choices.vector = vector,
            Choice::ColorBy(key) => {
                choices.color_by = key.clone();
                if let Some(interim) = self
                    .map
                    .work
                    .as_mut()
                    .and_then(|work| work.interim.as_mut())
                {
                    *interim = Interim::colored(interim.payloads.clone(), key.clone());
                }
                for chart in self.map.chart.iter().chain(&self.map.graph) {
                    chart.update(cx, |chart, cx| chart.set_color_by(key.clone(), cx));
                }
            }
        }
        cx.emit(Changed);
        cx.notify();
    }

    /// A row of the panel's nearest picks its dot of the graph.
    pub fn pick_dot(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(chart) = self.shown_chart().cloned() {
            chart.update(cx, |chart, cx| chart.pick(Some(ix), cx));
        }
    }

    /// Add 10 similar of dot `ix` of the graph: the points nearest to it by the vector of its Run,
    /// within the filter of the strip, over Visualize's connection.
    pub fn add_similar(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.map.adding.is_some() || self.map.work.is_some() {
            return;
        }
        let (Some(chart), Some(points), Some(info)) = (
            self.map.graph.clone(),
            self.map.points.clone(),
            self.info.clone(),
        ) else {
            return;
        };
        let read = chart.read(cx);
        let Some(id) = read.map().ids().get(ix).cloned() else {
            return;
        };
        let to = Similar {
            to: id,
            vector: read.facts().vector_name.clone(),
            limit: visualize::SIMILAR,
            exact: false,
        };
        let filter = self.query(cx).filter;
        self.map.problem = None;
        let asking = cx
            .global::<EngineBridge>()
            .spawn(async move { points.similar(info, to, filter).await });
        self.map.adding = Some(cx.spawn(async move |this, cx| {
            let found = asking.await.unwrap_or_else(|_| {
                Err(Error::ConnectionLost {
                    message: t!("connection.engine_stopped").into_owned(),
                })
            });
            let _ = this.update(cx, |this, cx| {
                this.map.adding = None;
                match found {
                    Ok(found) if this.map.graph.as_ref() == Some(&chart) => {
                        chart.update(cx, |chart, cx| chart.add_similar(ix, found, cx));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        this.map.problem = Some(failure_text(&error));
                        if connect::is_lost(&error) {
                            connect::close_points(this.map.points.take(), cx);
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

/// A map or a graph placed, and its payloads read as objects.
struct Drawn {
    map: PointMap,
    /// The lines of a graph.
    lines: Option<GraphLines>,
    payloads: Vec<Map<String, Json>>,
    facts: Facts,
}

/// What a Run asks: of a graph with its shape.
struct MapAsked {
    name: String,
    filter: Option<PointFilter>,
    points: usize,
    chosen: Option<String>,
    shape: Option<GraphShape>,
}

/// Connects when needed, reads what the collection is, then asks the core for the map or the
/// graph and follows its stage.
async fn draw(
    this: &WeakEntity<CollectionView>,
    opening: Result<PointsHandle, Opening>,
    asked: MapAsked,
    cx: &mut AsyncWindowContext,
) -> Result<Drawn, Stop> {
    let MapAsked {
        name,
        filter,
        points,
        chosen,
        shape,
    } = asked;
    let gone = |_| Stop::Read(Error::Cancelled);
    let handle = match opening {
        Ok(points) => points,
        Err(opening) => {
            let (points, _) = opening.await.map_err(Stop::NotConnected)?;
            this.update(cx, |this, cx| {
                this.map.points = Some(points.clone());
                cx.notify();
            })
            .map_err(gone)?;
            points
        }
    };
    let info = collection_info(this, &handle, name.clone(), cx).await?;
    let sent = Sent {
        filter,
        ..Sent::default()
    };
    let goes_on = this
        .update(cx, |this, cx| {
            let goes_on = this.map.work.as_ref().is_some_and(|work| !work.cancelling);
            let asked = goes_on.then(|| this.entry(&sent, true, cx)).flatten();
            if let Some(work) = &mut this.map.work {
                work.asked = asked;
            }
            goes_on
        })
        .map_err(gone)?;
    if !goes_on {
        return Err(Stop::Read(Error::Cancelled));
    }
    let vector = visualize::vector_of(&info, chosen.as_deref()).cloned();
    let facts = Facts {
        collection: name.clone(),
        vector: visualize::vector_name(vector.as_ref()),
        points,
        max_limit: info.max_limit,
        vector_name: vector.as_ref().and_then(|vector| vector.name.clone()),
        measure: vector.as_ref().and_then(|vector| vector.distance.clone()),
    };
    let query = MapQuery {
        collection: name,
        vector: vector.and_then(|vector| vector.name),
        points,
        filter: sent.filter,
    };
    let (map, lines) = match shape {
        None => (follow(this, handle.map(info, query), cx).await?, None),
        Some(shape) => {
            let graph = follow(this, handle.graph(info, query, shape), cx).await?;
            (graph.map, Some(graph.lines))
        }
    };
    let (map, payloads) = cx
        .background_executor()
        .spawn(async move {
            let payloads = crate::point_map::parse(&map.payloads);
            (map, payloads)
        })
        .await;
    Ok(Drawn {
        map,
        lines,
        payloads,
        facts,
    })
}

/// The stages of a placing, to its end.
async fn follow<T>(
    this: &WeakEntity<CollectionView>,
    mut run: MapRun<T>,
    cx: &mut AsyncWindowContext,
) -> Result<T, Stop> {
    loop {
        let stage = run.stage();
        this.update(cx, |this, cx| this.map_stage(stage, cx))
            .map_err(|_| Stop::Read(Error::Cancelled))?;
        if !run.changed().await {
            break;
        }
    }
    run.finish().await.map_err(Stop::Read)
}

/// Connects when needed, reads what the collection is, then its first points.
async fn read(
    this: &WeakEntity<CollectionView>,
    opening: Result<PointsHandle, Opening>,
    name: String,
    sent: Sent,
    cx: &mut AsyncWindowContext,
) -> Result<(Run, RunStatus), Stop> {
    let gone = |_| Stop::Read(Error::Cancelled);
    let points = match opening {
        Ok(points) => points,
        Err(opening) => {
            let (points, _) = opening.await.map_err(Stop::NotConnected)?;
            this.update(cx, |this, cx| {
                this.points = Some(points.clone());
                cx.notify();
            })
            .map_err(gone)?;
            points
        }
    };
    first_points(this, points, name, sent, cx).await
}

/// The second connection, once open.
async fn side_points(
    side: oneshot::Receiver<Result<PointsHandle, SharedString>>,
) -> Result<PointsHandle, Stop> {
    let stopped = || Err(t!("connection.engine_stopped").into());
    side.await.unwrap_or_else(|_| stopped()).map_err(|reason| {
        Stop::NotConnected(Failure {
            reason,
            error: None,
        })
    })
}

/// What the collection is, which the tab keeps.
async fn collection_info(
    this: &WeakEntity<CollectionView>,
    points: &PointsHandle,
    name: String,
    cx: &mut AsyncWindowContext,
) -> Result<CollectionInfo, Stop> {
    let gone = |_| Stop::Read(Error::Cancelled);
    let asking = this
        .update(cx, |_, cx| {
            let points = points.clone();
            cx.global::<EngineBridge>()
                .spawn(async move { points.collection(&name).await })
        })
        .map_err(gone)?;
    let info = asking
        .await
        .unwrap_or_else(|_| {
            Err(Error::ConnectionLost {
                message: t!("connection.engine_stopped").into_owned(),
            })
        })
        .map_err(Stop::Read)?;
    this.update_in(cx, |this, window, cx| {
        this.info_came(info.clone(), points.clone(), window, cx)
    })
    .map_err(gone)?;
    Ok(info)
}

/// What the collection is, then the first points of a read, or every one of a search.
async fn first_points(
    this: &WeakEntity<CollectionView>,
    points: PointsHandle,
    name: String,
    sent: Sent,
    cx: &mut AsyncWindowContext,
) -> Result<(Run, RunStatus), Stop> {
    let gone = |_| Stop::Read(Error::Cancelled);
    let info = collection_info(this, &points, name, cx).await?;
    let goes_on = this
        .update(cx, |this, cx| {
            let goes_on = this.work.as_ref().is_some_and(|work| !work.cancelling);
            let asked = goes_on.then(|| this.entry(&sent, false, cx)).flatten();
            if let Some(work) = &mut this.work {
                work.asked = asked;
            }
            goes_on
        })
        .map_err(gone)?;
    if !goes_on {
        return Err(Stop::Read(Error::Cancelled));
    }
    let whole = sent.similar.is_some();
    let query = PointQuery {
        filter: sent.filter,
        order: sent.order,
        similar: sent.similar,
        ..PointQuery::default()
    };
    let run = points.read(info, query);
    // The second connection also reads the point picked, which ends a read left open.
    if whole {
        run.load_all();
    }
    let mut changes = run.status();
    loop {
        let now = changes.borrow_and_update().clone();
        if (now.state == RunState::Reading && !whole) || now.state.is_final() {
            return Ok((run, now));
        }
        if changes.changed().await.is_err() {
            return Err(Stop::Read(Error::Cancelled));
        }
    }
}

/// JSON that is no object, or no JSON: at a character of the field's one line.
fn json_problem(problem: &JsonProblem, text: &str) -> FilterProblem {
    match problem {
        JsonProblem::Syntax {
            message,
            line,
            column,
        } => {
            let message = message.replace('`', "");
            let said = if *line == 1 {
                t!("point_filter.json_bad", message = message, column = column)
            } else {
                t!(
                    "point_filter.json_bad_line",
                    message = message,
                    line = line,
                    column = column
                )
            };
            FilterProblem {
                text: said.into(),
                at: char_at(text, *line, *column).into_iter().collect(),
            }
        }
        JsonProblem::NotObject => FilterProblem {
            text: t!("point_filter.not_object").into(),
            at: Vec::new(),
        },
    }
}

/// Text outside the object, marked; `sent` when `⌘↵` found it.
fn outside_problem(outside: &json_layout::Outside, sent: bool) -> FilterProblem {
    let said = match (&outside.before, &outside.after) {
        (Some(_), Some(_)) => t!("point_filter.outside_both"),
        (Some(_), None) => t!("point_filter.outside_before"),
        _ => t!("point_filter.outside_after"),
    };
    let text = if sent {
        format!("{said} {}", t!("point_filter.nothing_sent"))
    } else {
        said.into_owned()
    };
    FilterProblem {
        text: text.into(),
        at: [&outside.before, &outside.after]
            .into_iter()
            .flatten()
            .cloned()
            .collect(),
    }
}

/// The bytes of the character `column` of `line`, both from 1, to the end of its word.
fn char_at(text: &str, line: usize, column: usize) -> Option<std::ops::Range<usize>> {
    let start_of_line: usize = text
        .split_inclusive('\n')
        .take(line.saturating_sub(1))
        .map(str::len)
        .sum();
    let rest = &text[start_of_line.min(text.len())..];
    let (offset, _) = rest.char_indices().nth(column.saturating_sub(1))?;
    let start = start_of_line + offset;
    let end = text[start..]
        .char_indices()
        .skip(1)
        .find(|(_, c)| matches!(c, ',' | '}' | ']' | ' ' | ':'))
        .map_or(text.len(), |(at, _)| start + at);
    Some(start..end.max(start + 1).min(text.len()))
}

/// The server's sentence about a filter, without what is about the request's body: Qdrant
/// counts lines and characters of all of it, not of the filter.
fn server_words(message: &str) -> String {
    let mut words = message.trim();
    for prefix in [
        "Format error in JSON body: ",
        "Bad request: ",
        "Wrong input: ",
    ] {
        words = words.strip_prefix(prefix).unwrap_or(words);
    }
    let words = match words.rfind(" at line ") {
        Some(at) if words[at + 9..].contains(" column ") => &words[..at],
        _ => words,
    };
    let words = words.trim_end_matches('.');
    format!("{words}.")
}

/// What a read gave, for a toast.
fn outcome(status: &RunStatus) -> Option<String> {
    let points = count(status.loaded);
    Some(match status.state {
        RunState::Done => points_text(status.loaded),
        RunState::Reading => t!("collection.loaded", points = points).into(),
        RunState::CapReached(_) => t!("collection.points_capped", points = points).into(),
        _ => return None,
    })
}

fn points_text(points: usize) -> String {
    match points {
        1 => t!("collection.one_point").into(),
        _ => t!("collection.points", points = count(points)).into(),
    }
}

/// The line under the points: how many and their state, then the time.
fn footer_text(status: &RunStatus) -> (String, Option<String>) {
    let points = count(status.loaded);
    let elapsed = Some(time(status.elapsed));
    match &status.state {
        RunState::Reading => (
            t!("collection.loaded_more", points = points).into(),
            elapsed,
        ),
        RunState::Cancelled => (
            t!("collection.points_cancelled", points = points).into(),
            None,
        ),
        RunState::CapReached(_) => (
            t!("collection.points_capped", points = points).into(),
            elapsed,
        ),
        RunState::Closed(_) => (t!("collection.points_closed", points = points).into(), None),
        _ => (points_text(status.loaded), elapsed),
    }
}

fn end_request(points: PointsHandle, cx: &App) {
    drop(
        cx.global::<EngineBridge>()
            .spawn(async move { points.cancel().await }),
    );
}

/// The driver says why it cannot connect in sentences of its own; the server's words follow
/// their code.
fn failure_text(error: &Error) -> SharedString {
    match error {
        Error::Connect { .. } => t!(
            "connection.not_connected",
            reason = connect::whole_reason(error)
        )
        .into(),
        error => result::error_text(error).into(),
    }
}

fn gone_text(collection: &str, name: &str) -> String {
    t!("collection.gone", collection = collection, name = name).into()
}

/// Data, Visualize and Properties, then the read under way while what the last one gave shows, and
/// Value Panel; at Properties, when it was read and Read Again.
pub fn strip(
    view: &Entity<CollectionView>,
    panel_open: bool,
    cx: &mut Context<MainWindow>,
) -> impl IntoElement + use<> {
    let tokens = tokens(cx);
    let read = view.read(cx);
    let page = read.record.page;
    let work = match page {
        CollectionPage::Data => read.work.as_ref().filter(|_| read.shown.is_some()),
        CollectionPage::Visualize => None,
        CollectionPage::Properties => read
            .about
            .work
            .as_ref()
            .filter(|work| read.info.is_some() && work.since.elapsed() >= SPIN_AFTER),
    };
    let progress = work.map(|work| {
        let text = running_text(work);
        ui::spinner::waiting(text.clone(), cx)
            .id("run-progress")
            .flex_none()
            .text_size(px(TEXT_SM))
            .text_color(color(tokens.fg2))
            .test_support()
            .aria_label(text)
    });
    h_flex()
        .id("collection-strip")
        .test_support()
        .flex_none()
        .h(px(STRIP))
        .pl(px(4.))
        .pr(px(8.))
        .gap(px(8.))
        .bg(color(tokens.panel))
        .border_b_1()
        .border_color(color(tokens.line))
        .child(page_tab(view, "page-data", CollectionPage::Data, page, cx))
        .child(page_tab(
            view,
            "page-visualize",
            CollectionPage::Visualize,
            page,
            cx,
        ))
        .child(page_tab(
            view,
            "page-properties",
            CollectionPage::Properties,
            page,
            cx,
        ))
        .child(div().flex_1())
        .children(progress)
        .children(match page {
            CollectionPage::Properties => properties::tools(view.read(cx), cx),
            _ => Some(result_view::value_panel_button(panel_open, cx).into_any_element()),
        })
}

fn page_tab(
    view: &Entity<CollectionView>,
    id: &'static str,
    page: CollectionPage,
    shown: CollectionPage,
    cx: &App,
) -> impl IntoElement + use<> {
    let label: SharedString = match page {
        CollectionPage::Data => t!("properties.data").into(),
        CollectionPage::Visualize => t!("visualize.visualize").into(),
        CollectionPage::Properties => t!("properties.properties").into(),
    };
    let on = page == shown;
    let view = view.clone();
    ui::tabs::tab(id, on, STRIP, cx)
        .test_support()
        .aria_label(label.clone())
        .aria_selected(on)
        .cursor_pointer()
        .child(label)
        .on_click(move |_, window, cx| {
            view.update(cx, |view, cx| view.set_page(page, window, cx));
        })
}

fn running_text(work: &Work) -> SharedString {
    t!("result.running", time = time(work.since.elapsed())).into()
}

/// What the tab shows under its strip. `name`: its connection, unless that was deleted.
pub fn page(
    view: &Entity<CollectionView>,
    name: Option<&str>,
    focus: &FocusHandle,
    menu: Option<GridMenu>,
    panel: Option<Panel>,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    match view.read(cx).record.page {
        CollectionPage::Data => {}
        CollectionPage::Visualize => return visualize::page(view, name, focus, panel, cx),
        CollectionPage::Properties => return properties::page(view, name, focus, cx),
    }
    let read = view.read(cx);
    let mut messages = Vec::new();
    if let Some(problem) = &read.problem {
        messages.push(message::plain(
            "collection-problem",
            Tone::Err,
            problem.clone(),
            cx,
        ));
    }
    if let Some(capped) = read.status().and_then(capped_text) {
        messages.push(message::plain("collection-capped", Tone::Warn, capped, cx));
    }
    let message = (!messages.is_empty()).then(|| {
        v_flex()
            .flex_none()
            .border_b_1()
            .border_color(color(tokens(cx).line))
            .children(messages)
            .into_any_element()
    });
    let find = read.shown_find(cx);
    let no_match = read.no_match();
    let (body, panel, footer) = match (&read.shown, &read.work) {
        (Some(shown), _) if no_match => {
            let footer = footer(read, shown, cx);
            (no_match_area(view, cx), None, Some(footer))
        }
        (Some(shown), _) => (
            result_view::grid(None, &shown.table, menu, read.can_export(), cx),
            panel,
            Some(footer(read, shown, cx)),
        ),
        (None, Some(work)) => {
            let note = t!("collection.waiting").into();
            (
                waiting(work, running_text(work), Some(note), cx),
                None,
                None,
            )
        }
        (None, None) if read.similar.is_some() && read.area == Area::NotLoaded => {
            (div().into_any_element(), None, None)
        }
        (None, None) => (area(read, read.area, name, cx), None, None),
    };
    let base = v_flex()
        .id("collection-page")
        .track_focus(focus)
        .flex_1()
        .min_h_0()
        .test_support();
    Page {
        find,
        message,
        strip: None,
        body,
        panel,
        footer,
    }
    .fill(base, cx)
    .into_any_element()
}

/// No point matches the filter.
fn no_match_area(view: &Entity<CollectionView>, cx: &mut Context<MainWindow>) -> AnyElement {
    let view = view.clone();
    ui::empty::empty("collection-no-match", t!("point_filter.no_match"), None, cx)
        .child(
            ui::button::small("collection-clear-filter", t!("filter.clear_filter")).on_click(
                move |_, window, cx| {
                    view.update(cx, |view, cx| view.clear_filter(false, window, cx))
                },
            ),
        )
        .into_any_element()
}

/// The points stopped at a memory cap: which one, as a Result tab says it.
fn capped_text(status: &RunStatus) -> Option<SharedString> {
    let points = count(status.loaded);
    match status.state {
        RunState::CapReached(MemoryCap::Session) => {
            Some(t!("collection.cap_session", points = points).into())
        }
        RunState::CapReached(MemoryCap::App) => {
            Some(t!("collection.cap_app", points = points).into())
        }
        _ => None,
    }
}

fn footer(view: &CollectionView, shown: &Shown, cx: &Context<MainWindow>) -> Footer {
    let exporting = view.exporting();
    if let Some(exporting) = exporting.filter(|_| view.export_in_view()) {
        return Footer::line(result_view::export_footer(exporting, cx));
    }
    let grid = shown.table.read(cx).delegate();
    if grid.block().is_some() {
        return Footer::picked(result_view::block_bar(grid, cx));
    }
    let picked = grid.selected_rows().len();
    if picked > 1 {
        let bar = result_view::selection_bar(None, view.can_export(), picked, cx);
        return Footer::picked(bar);
    }
    let (points, elapsed) = footer_text(&shown.status);
    let mut parts = vec![result_view::said("result-rows", points.into())];
    parts.extend(elapsed.map(|elapsed| div().child(elapsed).into_any_element()));
    parts.push(div().flex_1().into_any_element());
    if let Some(cell) = result_view::selected_cell(&shown.table, cx) {
        parts.push(result_view::said("selected-cell", cell));
    }
    parts.push(result_view::export_button(view.can_export(), exporting, cx));
    Footer::line(parts)
}

/// The first read of the tab, and Cancel.
fn waiting(
    work: &Work,
    text: SharedString,
    note: Option<SharedString>,
    cx: &Context<MainWindow>,
) -> AnyElement {
    let label: SharedString = match &note {
        Some(note) => format!("{text}\n{note}").into(),
        None => text.clone(),
    };
    ui::empty::waiting("collection-waiting", text, cx)
        .aria_label(label)
        .children(note.map(|note| div().text_center().text_size(px(TEXT_SM)).child(note)))
        .child(ui::button::off(
            small_button(
                "collection-cancel",
                Some(IconName::Square),
                t!("toolbar.cancel").into(),
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            work.cancelling,
        ))
        .into_any_element()
}

fn area(
    view: &CollectionView,
    area: Area,
    name: Option<&str>,
    cx: &Context<MainWindow>,
) -> AnyElement {
    let collection = view.collection();
    let Some(name) = name else {
        return ui::empty::empty("collection-load", t!("table.no_connection"), None, cx)
            .into_any_element();
    };
    match area {
        Area::NotLoaded => crate::table_tab::load(
            ("collection-load", "collection-load-button"),
            collection,
            name,
            cx,
        ),
        Area::Cancelled(after) => ui::empty::empty(
            "collection-cancelled",
            t!("result.cancelled_none", time = time(after)),
            Some(t!("collection.cancelled_note").into()),
            cx,
        )
        .into_any_element(),
        Area::Gone => ui::empty::empty(
            "collection-gone",
            gone_text(collection, name),
            Some(t!("collection.gone_note").into()),
            cx,
        )
        .into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use qd_core::JsonProblem;

    use super::{char_at, json_problem, server_words};

    #[test]
    fn the_server_s_words_lose_what_is_about_the_whole_request() {
        assert_eq!(
            server_words(
                "Format error in JSON body: unknown field `musst`, expected one of `should`, \
                 `min_should`, `must`, `must_not` at line 1 column 52"
            ),
            "unknown field `musst`, expected one of `should`, `min_should`, `must`, `must_not`."
        );
        assert_eq!(
            server_words(
                "Bad request: Index required but not found for \"country\" of one of the \
                 following types: [keyword]. Help: Create an index for this key or use a \
                 different filter."
            ),
            "Index required but not found for \"country\" of one of the following types: \
             [keyword]. Help: Create an index for this key or use a different filter."
        );
    }

    #[test]
    fn bad_json_is_marked_from_the_character_the_driver_names() {
        let text = r#"{"must": [{"key": "country" "match": 1}]}"#;
        let problem = json_problem(
            &JsonProblem::Syntax {
                message: "expected `,` or `}`".into(),
                line: 1,
                column: 29,
            },
            text,
        );
        assert_eq!(
            problem.text,
            "Not valid JSON: expected , or } at character 29. Nothing was sent."
        );
        assert_eq!(&text[problem.at[0].clone()], r#""match""#);
        assert_eq!(char_at("{\n  x", 2, 3), Some(4..5));
        assert_eq!(char_at("{}", 1, 9), None);
    }
}
