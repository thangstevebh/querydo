//! The Visual tab of a table: a canvas of tables, joins and the columns of the result, which makes
//! a statement for the Query Editor. It runs nothing: all it asks the server is metadata, through
//! the cache the tree and Properties use. The query, its checks and its SQL are [`qd_sql::visual`];
//! the places and sizes are [`board`]; the painting is [`canvas`].

pub mod board;
pub mod canvas;
pub mod chooser;
pub mod computed;
pub mod files;
pub mod join_box;
pub mod words;

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{EditorState, InputEvent, InputState};
use gpui_kit::*;
use qd_core::{DbKind, KeyKind, Reference, RelationDetails, RelationKind};
use qd_engine::{Metadata, Node};
use qd_sql::Dialect;
use qd_sql::visual::{
    AliasProblem, ColumnRef, Condition, ConditionAt, Field, FieldValue, Group, Grouping, Join,
    JoinKind, Link, MAX_DEPTH, Op, Operand, Owner, Place, Problem, ProblemKind, Query, SourceBody,
    SourceId, Spot, Step, Table, Target, Test, Warning, check_alias, connect, drift, is_ticked,
    links, next_alias, remove_field, remove_source, rename_alias, set_sort, sql, tick, warnings,
};
use qd_store::{BoxPlace, Canvas, ConnectionId, SavedConnection};
use rust_i18n::t;

use crate::bridge::EngineBridge;
use crate::catalogs::Catalogs;
use crate::properties::Stale;
use crate::suggest::{BoxColumn, CanvasBox, CanvasNames};
use crate::{connect as connecting, highlight, tree, ui};

use board::{Area, Board, FilterLine, Frame, History, Look, Pos, Uses, View, Wire, pos};
use chooser::{Chooser, ChooserEvent};
use computed::{ComputedBox, ComputedEvent};
use files::{CanvasFiles, Trouble};
use join_box::{JoinBox, JoinEvent, Subject, blank_test};

actions!(
    visual,
    [
        ZoomCanvasIn,
        ZoomCanvasOut,
        ZoomCanvasActual,
        RemovePicked,
        EditPicked,
        LeavePicked,
        NextCell,
        PreviousCell,
        OuterCanvas
    ]
);

/// The keys of the canvas.
pub const CONTEXT: &str = "VisualCanvas";

/// Where the zoom keys work: the canvas, and the map of a collection's Visualize part
/// (`crate::visualize::CONTEXT`).
pub const ZOOM_CONTEXT: &str = "VisualCanvas || VisualizeMap";

/// What the short name of a new subquery box is made from: `sq`, `sq2`.
const SUBQUERY: &str = "sub_query";

/// A change goes to the file this long after the last one.
const KEPT_AFTER: Duration = Duration::from_secs(1);
/// The pointer goes this far before a press is a drag, as in the tree.
const STARTS_AFTER: f64 = 4.;
/// Scrolling that goes on keeps to what it started over, the list of a box or the canvas.
const SAME_WHEEL: Duration = Duration::from_millis(180);
/// With Ctrl held, each pixel of wheel multiplies the zoom by e to this: a notch of a mouse wheel
/// is about 10%.
pub(crate) const WHEEL_ZOOM: f32 = 0.005;
const SQL_WIDTH: f32 = 330.;
const SQL_LEAST: f32 = 240.;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Name {
    pub namespace: String,
    pub table: String,
}

impl Name {
    pub fn new(namespace: impl Into<String>, table: impl Into<String>) -> Self {
        Self {
            namespace: namespace.into(),
            table: table.into(),
        }
    }

    fn of(table: &Table) -> Self {
        Self::new(&table.namespace, &table.name)
    }
}

/// What the server says of a table of the canvas.
struct Known {
    details: Arc<RelationDetails>,
    references: Arc<Vec<Reference>>,
}

enum State {
    NotAsked,
    Loading(Instant),
    Ready,
    Failed(SharedString),
    /// The table of the tab no longer exists.
    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picked {
    Box(SourceId),
    Join(SourceId),
    Row(usize),
}

/// Which end of a line is dragged to another column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    From,
    To,
}

/// What a press took hold of.
enum Grab {
    Canvas(Pos),
    Box(SourceId, BoxPlace),
    /// The bottom edge of a box, with the height of its list.
    Height(SourceId, f32),
    Result(Pos),
    Filter(Pos),
    /// A column, to another box or to the Result box.
    Column(ColumnRef),
    Row(usize),
    Line {
        join: SourceId,
        condition: usize,
        end: End,
        column: ColumnRef,
    },
}

struct Drag {
    grab: Grab,
    from: Point<Pixels>,
    /// `from` on the canvas, which a wheel can scroll under the pointer.
    start: Pos,
    at: Point<Pixels>,
    moved: bool,
}

/// What a release now would land on.
#[derive(Clone, Debug, PartialEq)]
enum Over {
    Column(ColumnRef),
    /// Between rows of the Result box.
    Gap(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
    Alias(SourceId),
    Name(usize),
    Limit,
    Offset,
}

/// The cells of a row of the Result box that `Enter` edits and `Tab` goes through.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cell {
    #[default]
    Name,
    Sort,
    Group,
    Filter,
}

impl Cell {
    const ALL: [Cell; 4] = [Cell::Name, Cell::Sort, Cell::Group, Cell::Filter];
}

/// The menu open on the canvas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuFor {
    Sort(usize),
    Group(usize),
    /// All of or Any of of the group of the Filter box at the path.
    Any(Vec<usize>),
}

/// The items of the Group menu, in its order.
pub const GROUPINGS: usize = 13;

fn grouping_at(at: usize) -> Grouping {
    match at {
        1 => Grouping::GroupBy,
        2 => Grouping::Day,
        3 => Grouping::Month,
        4 => Grouping::Year,
        5 => Grouping::Count,
        6 => Grouping::CountDistinct,
        7 => Grouping::CountIf(blank_test()),
        8 => Grouping::Sum,
        9 => Grouping::Avg,
        10 => Grouping::Min,
        11 => Grouping::Max,
        12 => Grouping::List,
        _ => Grouping::None,
    }
}

fn grouping_index(group: &Grouping) -> usize {
    (0..GROUPINGS)
        .find(|at| std::mem::discriminant(&grouping_at(*at)) == std::mem::discriminant(group))
        .unwrap_or(0)
}

/// What Add Condition of the Filter box adds.
#[derive(Clone)]
enum Adds {
    Custom,
    Column(ColumnRef),
    /// Has rows in: the tables to look in come next.
    Exists,
    /// The table of a new Has rows in.
    Table(Choice),
}

/// The list of Add Condition, for the group at `path`.
struct Choosing {
    path: Vec<usize>,
    chooser: Entity<Chooser>,
    choices: Vec<Option<Adds>>,
    /// The list shows the tables of a new Has rows in.
    tables: bool,
    _events: Subscription,
}

/// The one field of the canvas being typed in.
struct Typing {
    what: What,
    input: Entity<InputState>,
    problem: Option<SharedString>,
    _events: Subscription,
}

struct Find {
    input: Entity<InputState>,
    _events: Subscription,
}

/// A row of Add Table.
#[derive(Clone)]
struct Choice {
    name: Name,
    link: Option<Link>,
}

/// A row of Add Table: a table, or New Subquery.
#[derive(Clone)]
enum Pick {
    Table(Choice),
    Subquery,
}

struct Adding {
    chooser: Entity<Chooser>,
    /// By row of the chooser; `None` for a heading.
    choices: Vec<Option<Pick>>,
    /// The table picked is the first of a new subquery.
    for_subquery: bool,
    _events: Subscription,
}

/// What a table is read for.
enum Bring {
    /// A box of the canvas shown, at a place or beside what it joins.
    Box { link: Option<Link>, at: Option<Pos> },
    /// The first table of a new subquery.
    Subquery,
    /// The table of a Has rows in: a new one in the group at `path`, or the one at `path`.
    Exists {
        path: Vec<usize>,
        new: bool,
        link: Option<Link>,
    },
}

/// Which tables a list of tables offers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ListFor {
    /// A box: the linked ones first, and a second copy of one on the canvas.
    Box,
    /// The first table of a new subquery.
    Subquery,
    /// A Has rows in: the linked ones first, then all.
    Exists,
}

/// The icons of a box's columns.
#[derive(Default)]
struct Marks {
    primary: HashSet<String>,
    foreign: HashSet<String>,
}

/// A canvas above the one shown, and the subquery box the way went into.
struct Above {
    board: Board,
    into: SourceId,
}

/// A step of Undo: every canvas of the statement, and the one that showed.
#[derive(Clone, Debug, PartialEq)]
pub struct Snap {
    board: Board,
    path: Vec<SourceId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisualEvent {
    /// Copy of the SQL pane, for a toast.
    Copied,
    /// Read Again, after the connection was edited.
    ReadAgain,
}

pub struct Visual {
    namespace: String,
    relation: String,
    kind: RelationKind,
    db: DbKind,
    saved: Option<SavedConnection>,
    state: State,
    stale: Option<Stale>,
    metadata: Option<Metadata>,
    target: Option<Target>,
    /// `None` for a table the server does not have.
    known: HashMap<Name, Option<Known>>,
    /// The canvas as the file had it, with what a later version wrote beside.
    kept: Option<Canvas>,
    trouble: Option<Trouble>,

    /// The canvas shown: the main one, or a subquery's.
    board: Board,
    /// The canvases above it, the main one first.
    above: Vec<Above>,
    history: History<Snap>,
    /// The board before the change under way: a drag, a name being typed.
    before: Option<Board>,
    view: View,
    /// How each canvas was last looked at, by the way down to it.
    views: HashMap<Vec<SourceId>, View>,

    /// Of the canvas shown, their places from it.
    problems: Vec<Problem>,
    /// Of the whole statement, from the main canvas: the list of places to fix.
    all_problems: Vec<Problem>,
    warnings: Vec<Warning>,
    /// The subquery boxes with something to fix inside.
    inner_trouble: HashSet<SourceId>,
    /// The column the last click ticked or unticked, while no other change came after it.
    last_tick: Option<ColumnRef>,
    sql: Option<String>,
    uses: Uses,
    loose: HashSet<SourceId>,
    marks: HashMap<SourceId, Marks>,
    drifted: Option<String>,

    frames: Vec<Frame>,
    wires: Vec<Wire>,
    picked: Option<Picked>,
    /// The cell of the row picked.
    cell: Cell,
    finds: HashMap<SourceId, Find>,
    scrolls: HashMap<SourceId, f32>,
    /// Where the canvas is in the window.
    area: Rc<std::cell::Cell<Bounds<Pixels>>>,
    drag: Option<Drag>,
    /// The release that ended a drag, or a drag `Esc` ended, is not a click on what is under it.
    dragged: bool,
    /// Another canvas shows since the last press: the second press of a double click on Open or
    /// Back is not a press on what is there now.
    switched: bool,
    /// The box last pressed is drawn over the others.
    front: Option<SourceId>,
    wheel: Option<(Instant, Option<SourceId>)>,
    over_line: Option<SourceId>,
    /// A table of the tree is dragged that the canvas can take.
    receiving: bool,
    typing: Option<Typing>,
    join_box: Option<(Entity<JoinBox>, Subscription)>,
    /// By row of the table list of the open Has rows in.
    exists_tables: Vec<Option<Choice>>,
    adding: Option<Adding>,
    menu: Option<(MenuFor, Entity<ui::menu::MenuState>)>,
    choosing: Option<Choosing>,
    computed: Option<(Entity<ComputedBox>, Subscription)>,

    sql_open: bool,
    sql_width: f32,
    /// Where the edge of the SQL pane was taken, and its width then.
    splitting: Option<(Pixels, f32)>,
    sql_editor: Entity<EditorState>,
    /// The place to fix picked in the pane.
    fix: Option<usize>,

    /// A table that could not be added.
    failed: Option<SharedString>,
    focus: FocusHandle,
    keep: Option<Task<()>>,
    reading: Option<Task<()>>,
    bringing: Option<Task<()>>,
    listing: Option<Task<()>>,
    _spin: Option<Task<()>>,
    _watch: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<VisualEvent> for Visual {}

impl Focusable for Visual {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Visual {
    pub fn new(
        namespace: String,
        relation: String,
        kind: RelationKind,
        db: DbKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sql_editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .soft_wrap(true)
                .language(highlight::language(db));
            editor.set_highlighter_factory(highlight::factory(), cx);
            editor
        });
        let subscriptions = vec![
            cx.observe_global_in::<CanvasFiles>(window, |this, window, cx| {
                this.files_changed(window, cx)
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.look_again(cx);
                }
            }),
        ];
        Self {
            namespace,
            relation,
            kind,
            db,
            saved: None,
            state: State::NotAsked,
            stale: None,
            metadata: None,
            target: None,
            known: HashMap::new(),
            kept: None,
            trouble: None,
            board: Board::default(),
            above: Vec::new(),
            history: History::default(),
            before: None,
            view: View::default(),
            views: HashMap::new(),
            problems: Vec::new(),
            all_problems: Vec::new(),
            warnings: Vec::new(),
            inner_trouble: HashSet::new(),
            last_tick: None,
            sql: None,
            uses: Uses::new(),
            loose: HashSet::new(),
            marks: HashMap::new(),
            drifted: None,
            frames: Vec::new(),
            wires: Vec::new(),
            picked: None,
            cell: Cell::Name,
            finds: HashMap::new(),
            scrolls: HashMap::new(),
            area: Rc::default(),
            drag: None,
            dragged: false,
            switched: false,
            front: None,
            wheel: None,
            over_line: None,
            receiving: false,
            typing: None,
            join_box: None,
            exists_tables: Vec::new(),
            adding: None,
            menu: None,
            choosing: None,
            computed: None,
            sql_open: false,
            sql_width: SQL_WIDTH,
            splitting: None,
            sql_editor,
            fix: None,
            failed: None,
            focus: cx.focus_handle(),
            keep: None,
            reading: None,
            bringing: None,
            listing: None,
            _spin: None,
            _watch: None,
            _subscriptions: subscriptions,
        }
    }

    /// Asked to read at least once.
    pub fn started(&self) -> bool {
        self.saved.is_some()
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.state, State::Ready)
    }

    pub fn is_reading(&self) -> bool {
        self.reading.is_some() || self.bringing.is_some()
    }

    /// The statement, when the canvas is complete.
    pub fn statement(&self) -> Option<&str> {
        self.sql.as_deref()
    }

    /// The query of the canvas shown.
    pub fn query(&self) -> &Query {
        &self.board.query
    }

    /// How deep the canvas shown is: 0 for the main one.
    pub fn level(&self) -> usize {
        self.above.len()
    }

    /// The way down to the canvas shown: the subquery boxes gone into.
    pub fn path(&self) -> Vec<SourceId> {
        self.above.iter().map(|above| above.into).collect()
    }

    /// The main canvas, with the one shown back in its box.
    pub fn whole(&self) -> Board {
        self.whole_with(self.board.clone())
    }

    /// The id of a new box: ids differ in the whole statement, so the canvas of a subquery
    /// counts on from the highest above it too.
    fn next_id(&self) -> SourceId {
        SourceId(self.whole().query.max_id().map_or(1, |id| id.0 + 1))
    }

    fn whole_with(&self, mut board: Board) -> Board {
        for above in self.above.iter().rev() {
            let mut outer = above.board.clone();
            outer.put_inner(above.into, board);
            board = outer;
        }
        board
    }

    fn snap(&self) -> Snap {
        self.snap_with(self.board.clone())
    }

    fn snap_with(&self, board: Board) -> Snap {
        Snap {
            board: self.whole_with(board),
            path: self.path(),
        }
    }

    fn dialect(&self) -> Dialect {
        self.target
            .as_ref()
            .map_or(Dialect::of_server(highlight::NO_CONNECTION, ""), |target| {
                target.dialect
            })
    }

    /// The columns box `id` of the canvas shown lists.
    fn table(&self, id: SourceId) -> Option<Cow<'_, Table>> {
        board::table_of(&self.board.query, id, self.dialect())
    }

    /// What SQL typed on the canvas shown can name.
    fn boxes(&self) -> Vec<CanvasBox> {
        let boxes = self.board.query.sources.iter().filter_map(|source| {
            let table = self.table(source.id).filter(|table| !table.missing)?;
            let marks = self.marks.get(&source.id);
            let columns = table.columns.iter().map(|column| BoxColumn {
                name: column.name.clone(),
                type_name: column.type_name.clone(),
                primary_key: marks.is_some_and(|marks| marks.primary.contains(&column.name)),
            });
            Some(CanvasBox {
                alias: source.alias.clone(),
                table: match &source.body {
                    SourceBody::Table(table) => Some(table.name.clone()),
                    SourceBody::Subquery(_) => None,
                },
                columns: columns.collect(),
            })
        });
        boxes.collect()
    }

    fn names(&self) -> CanvasNames {
        CanvasNames {
            boxes: self.boxes(),
            connection: self.saved.as_ref().map(|saved| saved.id),
        }
    }

    pub fn board(&self) -> &Board {
        &self.board
    }

    pub fn view(&self) -> View {
        self.view
    }

    pub fn picked(&self) -> Option<Picked> {
        self.picked
    }

    pub fn join_box(&self) -> Option<&Entity<JoinBox>> {
        self.join_box.as_ref().map(|(join_box, _)| join_box)
    }

    pub fn add_table_list(&self) -> Option<&Entity<Chooser>> {
        self.adding.as_ref().map(|adding| &adding.chooser)
    }

    /// Add Condition of the Filter box.
    pub fn add_condition_list(&self) -> Option<&Entity<Chooser>> {
        self.choosing.as_ref().map(|choosing| &choosing.chooser)
    }

    pub fn computed_box(&self) -> Option<&Entity<ComputedBox>> {
        self.computed.as_ref().map(|(computed, _)| computed)
    }

    pub fn cell(&self) -> Cell {
        self.cell
    }

    pub fn menu_open(&self) -> Option<&MenuFor> {
        self.menu.as_ref().map(|(menu, _)| menu)
    }

    /// The warnings under the rows, as they read.
    pub fn warning_notes(&self) -> Vec<String> {
        self.warnings
            .iter()
            .map(|warning| words::warning_note(&self.board.query, warning).join(" "))
            .collect()
    }

    pub fn sql_shown(&self) -> bool {
        self.sql_open
    }

    /// The canvas can change: it is read, and its connection is as it was.
    pub fn can_edit(&self) -> bool {
        self.is_ready() && self.stale.is_none()
    }

    pub fn can_undo(&self) -> bool {
        self.can_edit() && self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.can_edit() && self.history.can_redo()
    }

    /// The connection a table of the tree must be of to be dropped here.
    pub fn takes_tables_of(&self) -> Option<ConnectionId> {
        self.saved
            .as_ref()
            .filter(|_| self.can_edit())
            .map(|saved| saved.id)
    }

    // ---- Reading ----

    /// The tab shows: the first read, or another look at a file that could not be read.
    pub fn ensure_read(
        &mut self,
        saved: SavedConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.started() {
            self.look_again(cx);
        } else {
            self.read(saved, false, window, cx);
        }
    }

    fn look_again(&mut self, cx: &mut Context<Self>) {
        if let (Some(_), Some(saved)) = (&self.trouble, &self.saved) {
            CanvasFiles::read(saved.id, cx).detach();
        }
    }

    /// Reads the tables of the canvas on `saved` as it is now. `again`: the cache reads them
    /// again too (Retry, Read Again).
    pub fn read(
        &mut self,
        saved: SavedConnection,
        again: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(db) = saved.config.kind.sql() else {
            return;
        };
        self.stale = None;
        self.db = db;
        self.saved = Some(saved.clone());
        if !self.is_ready() {
            self.state = State::Loading(Instant::now());
            self.spin(cx);
        }
        let metadata = Catalogs::of(&saved, cx);
        self.metadata = Some(metadata.clone());
        let connection = connecting::connect_metadata(saved.clone(), metadata.clone(), cx);
        let file = CanvasFiles::read(saved.id, cx);
        let runtime = cx.global::<EngineBridge>().runtime();
        self.reading = Some(cx.spawn_in(window, async move |this, cx| {
            if let Err(failure) = connection.await {
                let reason: SharedString =
                    t!("connection.not_connected", reason = failure.reason).into();
                let _ = this.update(cx, |this, cx| this.read_failed(reason, cx));
                return;
            }
            file.await;
            let Ok((names, canvas)) = this.update(cx, |this, cx| this.to_read(saved.id, cx)) else {
                return;
            };
            let read = {
                let metadata = metadata.clone();
                runtime
                    .spawn(async move {
                        if again {
                            for name in &names {
                                let node = Node::Relation {
                                    namespace: name.namespace.clone(),
                                    relation: name.table.clone(),
                                };
                                metadata.refresh(node).await?;
                            }
                        }
                        let namespaces = metadata.namespaces().await?;
                        let tables = read_tables(&metadata, names).await?;
                        Ok::<_, qd_core::Error>((namespaces, tables))
                    })
                    .await
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let (namespaces, tables) = match read {
                    Ok(Ok(read)) => read,
                    Ok(Err(error)) => {
                        let reason = connecting::reason(tree::error_text(&error, None));
                        return this.read_failed(reason, cx);
                    }
                    Err(_) => {
                        return this.read_failed(t!("connection.engine_stopped").into(), cx);
                    }
                };
                let default = namespaces
                    .iter()
                    .find(|namespace| namespace.is_default)
                    .map_or("", |namespace| namespace.name.as_str());
                this.target = Target::of(this.db, metadata.server().as_ref(), default);
                this.watch(metadata, window, cx);
                this.opened(tables, canvas, window, cx);
            });
        }));
        cx.notify();
    }

    /// The tables to read, and the saved canvas when none is drawn yet.
    fn to_read(&self, connection: ConnectionId, cx: &App) -> (Vec<Name>, Option<Canvas>) {
        let base = Name::new(&self.namespace, &self.relation);
        let canvas = (!self.is_ready())
            .then(|| CanvasFiles::canvas(connection, &self.namespace, &self.relation, cx))
            .flatten();
        let whole = self.whole().query;
        let query = canvas.as_ref().map_or(&whole, |canvas| &canvas.query);
        let mut names = tables_of(query);
        if !names.contains(&base) {
            names.insert(0, base);
        }
        (names, canvas)
    }

    fn read_failed(&mut self, reason: SharedString, cx: &mut Context<Self>) {
        self.reading = None;
        if self.is_ready() {
            // The canvas drawn stays; what it knows may be old.
            self.failed = Some(t!("visual.failed", reason = reason).into());
        } else {
            self.state = State::Failed(reason);
        }
        cx.notify();
    }

    fn opened(
        &mut self,
        tables: Vec<(Name, Option<Known>)>,
        canvas: Option<Canvas>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reading = None;
        self.known.extend(tables);
        let base = Name::new(&self.namespace, &self.relation);
        let Some(Some(known)) = self.known.get(&base) else {
            self.state = State::Gone;
            return cx.notify();
        };
        let Some(target) = self.target.clone() else {
            self.state = State::Failed(t!("connection.engine_stopped").into());
            return cx.notify();
        };
        if let Some(canvas) = canvas {
            self.take(canvas);
        } else if !self.is_ready() {
            let table = Table::from_details(&base.namespace, &base.table, &known.details);
            let alias = next_alias(&Query::default(), &base.table, &target);
            self.board = Board::new(Query::of_table(SourceId(1), alias, table), target.dialect);
            self.above.clear();
        }
        self.state = State::Ready;
        self.trouble = self.trouble_now(cx);
        self.read_back(window, cx);
    }

    fn take(&mut self, canvas: Canvas) {
        let layout = &canvas.view.layout;
        self.board = Board::open(canvas.query.clone(), &canvas.view, self.dialect());
        self.above.clear();
        self.view = View {
            scroll: pos(layout.scroll[0], layout.scroll[1]),
            zoom: layout.zoom.clamp(board::LEAST_ZOOM, board::MOST_ZOOM),
        };
        self.views.clear();
        board::views_of(&canvas.view, &mut Vec::new(), &mut self.views);
        self.forget_level();
        self.kept = Some(canvas);
    }

    /// The columns, types and keys of the server now, in every box of every canvas.
    fn drift(&mut self) {
        let Some(target) = &self.target else {
            return;
        };
        let known = &self.known;
        let boards = self
            .above
            .iter_mut()
            .map(|above| &mut above.board)
            .chain([&mut self.board]);
        for board in boards {
            drift(&mut board.query, target, |namespace, table| {
                let known = known.get(&Name::new(namespace, table))?.as_ref()?;
                Some(RelationDetails::clone(&known.details))
            });
        }
    }

    fn spin(&mut self, cx: &mut Context<Self>) {
        self._spin = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            let _ = this.update(cx, |_, cx| cx.notify());
        }));
    }

    /// After a Refresh in the tree, or a statement that changes the schema, the cache forgets
    /// tables: those of the canvas are read again.
    fn watch(&mut self, metadata: Metadata, window: &mut Window, cx: &mut Context<Self>) {
        let mut changes = metadata.changes();
        self._watch = Some(cx.spawn_in(window, async move |this, cx| {
            while changes.changed().await.is_ok() {
                if this
                    .update_in(cx, |this, window, cx| this.cache_changed(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn cache_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(metadata), Some(saved)) = (&self.metadata, &self.saved) else {
            return;
        };
        if self.is_reading() || !self.can_edit() {
            return;
        }
        let catalog = metadata.snapshot();
        let old = tables_of(&self.whole().query).into_iter().any(|name| {
            let (namespace, table) = (name.namespace.as_str(), name.table.as_str());
            match self.known.get(&name) {
                Some(Some(_)) => catalog.details(namespace, table).loaded().is_none(),
                // A table that was missing is there again.
                Some(None) => catalog
                    .relations(namespace)
                    .loaded()
                    .is_some_and(|relations| {
                        relations.iter().any(|relation| relation.name == table)
                    }),
                None => true,
            }
        });
        if old {
            self.read(saved.clone(), false, window, cx);
        }
    }

    /// The connection was disconnected and its cache closed: reads go through the cache it has now,
    /// which connects on the first of them, and its changes are followed.
    pub fn catalog_closed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(saved) = self.saved.clone() else {
            return;
        };
        if self.metadata.is_none() || self.stale.is_some() {
            return;
        }
        let metadata = Catalogs::of(&saved, cx);
        self.metadata = Some(metadata.clone());
        self.watch(metadata, window, cx);
    }

    /// The connection was edited or deleted.
    pub fn mark(&mut self, stale: Stale, cx: &mut Context<Self>) {
        if !self.started() {
            return;
        }
        if stale == Stale::Deleted {
            self.keep = None;
        } else {
            self.keep_now(cx);
        }
        self.stale = Some(stale);
        self.join_box = None;
        self.adding = None;
        self.menu = None;
        self.choosing = None;
        self.computed = None;
        self.typing = None;
        self.drag = None;
        self._watch = None;
        cx.notify();
    }

    // ---- The file ----

    fn trouble_now(&self, cx: &App) -> Option<Trouble> {
        let saved = self.saved.as_ref()?;
        CanvasFiles::trouble(saved.id, &self.namespace, &self.relation, cx)
    }

    /// The file can be read again: its canvas takes the place of the one drawn meanwhile, which
    /// Undo brings back.
    fn files_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_ready() {
            return;
        }
        let now = self.trouble_now(cx);
        if now == self.trouble {
            return;
        }
        let was = std::mem::replace(&mut self.trouble, now);
        cx.notify();
        let Some(saved) = self.saved.clone().filter(|_| self.trouble.is_none()) else {
            return;
        };
        let canvas = CanvasFiles::canvas(saved.id, &self.namespace, &self.relation, cx);
        let (Some(_), Some(canvas)) = (was, canvas) else {
            return;
        };
        if self.kept.as_ref() == Some(&canvas) {
            return;
        }
        self.finish(window, cx);
        self.keep = None;
        if self.kept.is_some() || self.history.can_undo() {
            self.history.record(self.snap());
        }
        self.take(canvas);
        self.close_join(cx);
        self.read_back(window, cx);
        self.read(saved, false, window, cx);
    }

    /// What was read is in the canvas. That alone writes no file: a table whose Visual was only
    /// looked at keeps none.
    fn read_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let keep = self.keep.take();
        self.drift();
        self.changed(window, cx);
        self.keep = keep;
    }

    fn keep_soon(&mut self, cx: &mut Context<Self>) {
        self.keep = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(KEPT_AFTER).await;
            let _ = this.update(cx, |this, cx| this.keep_now(cx));
        }));
    }

    /// What waits for its second goes to the file now: the tab closes, or the app does.
    pub fn keep_now(&mut self, cx: &mut Context<Self>) {
        if self.keep.take().is_none() {
            return;
        }
        let Some(saved) = self.saved.as_ref().filter(|_| self.is_ready()) else {
            return;
        };
        let whole = self.whole();
        let mut views = self.views.clone();
        views.insert(self.path(), self.view);
        let canvas = self.kept.get_or_insert_with(|| {
            Canvas::new(&self.namespace, &self.relation, whole.query.clone())
        });
        canvas.query.clone_from(&whole.query);
        let layout = &mut canvas.view.layout;
        whole.write_layout(layout);
        let main = views.get(&Vec::new()).copied().unwrap_or_default();
        layout.zoom = main.zoom;
        layout.scroll = [main.scroll.x, main.scroll.y];
        board::write_children(
            &whole.query,
            &whole.inner,
            &mut Vec::new(),
            &views,
            &mut canvas.view.children,
        );
        CanvasFiles::put(saved.id, canvas.clone(), cx);
    }

    // ---- Changes ----

    /// Everything worked out from the query, after any change of it.
    fn changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = &self.target else {
            return;
        };
        let whole = self.whole().query;
        (self.sql, self.all_problems) = match sql(&whole, target) {
            Ok(sql) => (Some(sql), Vec::new()),
            Err(problems) => (None, problems),
        };
        let steps: Vec<Step> = self.path().into_iter().map(Step::Subquery).collect();
        self.problems = self
            .all_problems
            .iter()
            .filter_map(|problem| {
                Some(Problem {
                    at: below(&problem.at, &steps)?,
                    kind: problem.kind.clone(),
                })
            })
            .collect();
        self.warnings = warnings(&whole, target)
            .into_iter()
            .filter_map(|warning| {
                Some(Warning {
                    at: below(&warning.at, &steps)?,
                    kind: warning.kind,
                })
            })
            .collect();
        self.inner_trouble = self
            .problems
            .iter()
            .filter_map(|problem| match problem.at.path.first() {
                Some(Step::Subquery(id)) => Some(*id),
                _ => None,
            })
            .collect();
        let query = &self.board.query;
        self.uses = board::uses(query);
        self.loose = self
            .problems
            .iter()
            .filter(|problem| problem.kind == ProblemKind::NotJoined)
            .filter_map(|problem| match problem.at.spot {
                Spot::Source(id) => Some(id),
                _ => None,
            })
            .collect();
        self.drifted = words::drifted(&whole, &self.all_problems);
        self.marks = query
            .sources
            .iter()
            .filter_map(|source| {
                let SourceBody::Table(table) = &source.body else {
                    return None;
                };
                let known = self.known.get(&Name::of(table))?.as_ref()?;
                Some((source.id, marks_of(&known.details)))
            })
            .collect();
        let there = |id: &SourceId| query.source(*id).is_some();
        self.finds.retain(|id, _| there(id));
        self.scrolls.retain(|id, _| there(id));
        self.picked = self.picked.filter(|picked| match picked {
            Picked::Box(id) => there(id),
            Picked::Join(id) => query.joins.iter().any(|join| join.source == *id),
            Picked::Row(ix) => *ix < query.fields.len(),
        });
        let rows = query.fields.len();
        if self.menu.as_ref().is_some_and(|(menu, _)| match menu {
            MenuFor::Sort(ix) | MenuFor::Group(ix) => *ix >= rows,
            MenuFor::Any(path) => {
                !path.is_empty() && board::condition_at(&query.filter, path).is_none()
            }
        }) {
            self.menu = None;
        }
        self.fix = self.fix.filter(|ix| *ix < self.all_problems.len());
        if let Some(sql) = self.sql.clone()
            && self.sql_open
        {
            self.write_sql(sql, window, cx);
        }
        self.lay_out(cx);
        self.board.filter = board::filter_place(
            &self.frames,
            self.result_area(),
            self.board.filter,
            self.filter_area().h,
        );
        self.place_names();
        self.sync_join(window, cx);
        if let Some((computed, _)) = &self.computed {
            let boxes = self.boxes();
            computed.update(cx, |computed, cx| computed.set_boxes(boxes, cx));
        }
        self.keep_soon(cx);
        cx.notify();
    }

    fn write_sql(&self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        self.sql_editor.update(cx, |editor, cx| {
            if editor.value() != sql {
                editor.set_value(sql, window, cx);
            }
        });
    }

    /// One step of Undo.
    fn edit<R>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Board, &Target) -> R,
    ) -> Option<R> {
        self.finish(window, cx);
        if !self.can_edit() {
            return None;
        }
        let target = self.target.clone()?;
        self.last_tick = None;
        let before = self.board.clone();
        let done = change(&mut self.board, &target);
        if self.board != before {
            self.history.record(self.snap_with(before));
            self.changed(window, cx);
        }
        Some(done)
    }

    /// The first of many changes that make one step of Undo.
    fn begin(&mut self) {
        if self.before.is_none() {
            self.before = Some(self.board.clone());
        }
    }

    /// The last of them.
    fn end(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(before) = self.before.take()
            && before != self.board
        {
            self.history.record(self.snap_with(before));
            self.changed(window, cx);
        }
    }

    /// Ends what is being typed or dragged, with what it did so far.
    fn finish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drag = None;
        self.stop_typing(true, window, cx);
        self.end(window, cx);
    }

    pub fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish(window, cx);
        let Some(path) = self.history.next_undo().map(|snap| snap.path.clone()) else {
            return;
        };
        // Redo shows the step on the canvas it was made on, as Undo does.
        let now = Snap {
            path,
            ..self.snap()
        };
        if self.can_undo()
            && let Some(snap) = self.history.undo(&now)
        {
            self.show_step(snap, window, cx);
        }
    }

    pub fn redo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish(window, cx);
        let Some(path) = self.history.next_redo().map(|snap| snap.path.clone()) else {
            return;
        };
        let now = Snap {
            path,
            ..self.snap()
        };
        if self.can_redo()
            && let Some(snap) = self.history.redo(&now)
        {
            self.show_step(snap, window, cx);
        }
    }

    /// A step of before holds the tables as they were then. It shows on the canvas it was made on.
    fn show_step(&mut self, snap: Snap, window: &mut Window, cx: &mut Context<Self>) {
        self.restore(snap, cx);
        self.drift();
        self.changed(window, cx);
    }

    /// Shows the canvas at the end of `snap.path`, as far down as its boxes go.
    fn restore(&mut self, snap: Snap, cx: &mut Context<Self>) {
        let was = self.path();
        self.views.insert(was.clone(), self.view);
        let dialect = self.dialect();
        let mut board = snap.board;
        self.above.clear();
        for id in snap.path {
            let Some(inner) = board.open_inner(id, dialect) else {
                break;
            };
            self.above.push(Above { board, into: id });
            board = inner;
        }
        self.board = board;
        let now = self.path();
        if now != was {
            self.view = self.views.get(&now).copied().unwrap_or_default();
            self.forget_level();
            cx.notify();
        }
    }

    /// What belongs to one canvas goes when another shows.
    fn forget_level(&mut self) {
        self.picked = None;
        self.front = None;
        self.finds.clear();
        self.scrolls.clear();
        self.join_box = None;
        self.menu = None;
        self.choosing = None;
        self.computed = None;
        self.adding = None;
        self.typing = None;
        self.drag = None;
        self.over_line = None;
    }

    /// Shows the canvas at the end of `path`, from the main one.
    fn go_level(&mut self, path: Vec<SourceId>, window: &mut Window, cx: &mut Context<Self>) {
        self.finish(window, cx);
        if path == self.path() {
            return;
        }
        let snap = Snap {
            board: self.whole().clone(),
            path,
        };
        self.restore(snap, cx);
        self.changed(window, cx);
        self.switched = true;
        window.focus(&self.focus, cx);
    }

    /// Into the canvas of a subquery box.
    pub fn open_subquery(&mut self, id: SourceId, window: &mut Window, cx: &mut Context<Self>) {
        if !board::is_subquery(&self.board.query, id) {
            return;
        }
        let mut path = self.path();
        path.push(id);
        self.go_level(path, window, cx);
    }

    /// A subquery without Limit is not sorted: its Sort cells are off.
    pub fn sorts_nothing(&self) -> bool {
        self.level() > 0 && self.board.query.limit.is_none()
    }

    /// Back: the canvas above.
    pub fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(level) = self.level().checked_sub(1) {
            self.go_up(level, window, cx);
        }
    }

    /// Out to the canvas of `level`. The box that leads back down is picked there, so that `Enter`
    /// opens it again; the canvas scrolls only when its head is out of sight.
    fn go_up(&mut self, level: usize, window: &mut Window, cx: &mut Context<Self>) {
        let mut path = self.path();
        let Some(left) = path.get(level).copied() else {
            return;
        };
        path.truncate(level);
        self.go_level(path, window, cx);
        self.pick(Some(Picked::Box(left)), cx);
        let head = self.frames.iter().find(|frame| frame.id == left);
        if head.is_some_and(|frame| !self.view.shows(frame.head(), self.room())) {
            self.show_box(left, cx);
        }
    }

    /// The boxes and lines as they stand now.
    fn lay_out(&mut self, cx: &App) {
        let finds: HashMap<SourceId, SharedString> = self
            .finds
            .iter()
            .map(|(id, find)| (*id, find.input.read(cx).value()))
            .collect();
        let dialect = self.dialect();
        self.frames = self.board.frames(&self.uses, dialect, |id| Look {
            loose: self.loose.contains(&id),
            find: finds.get(&id).map_or("", |find| find.as_ref()),
            scroll: self.scrolls.get(&id).copied().unwrap_or(0.),
            ..Look::default()
        });
        self.wires = board::wires(&self.board.query, &self.frames, dialect);
        self.place_names();
    }

    /// The boxes are drawn over the lines and the names on them.
    fn place_names(&mut self) {
        let over: Vec<Area> = self
            .frames
            .iter()
            .map(|frame| frame.area)
            .chain([self.result_area(), self.filter_area()])
            .collect();
        for wire in &mut self.wires {
            if let Some(line) = wire.curves.first() {
                wire.label = board::name_place(line, &over);
            }
        }
    }

    fn room(&self) -> Pos {
        let size = self.area.get().size;
        pos(size.width.into(), size.height.into())
    }

    /// `at` of the window, on the canvas.
    fn canvas_at(&self, at: Point<Pixels>) -> Pos {
        let from = at - self.area.get().origin;
        self.view.to_canvas(pos(from.x.into(), from.y.into()))
    }

    fn result_area(&self) -> Area {
        let notes = board::row_notes(&self.problems, &self.warnings);
        let head = board::head_notes(&self.problems).len();
        Area {
            x: self.board.result.x,
            y: self.board.result.y,
            w: board::RESULT_WIDTH,
            h: board::result_height(self.board.query.fields.len(), &notes, head),
        }
    }

    /// The top of row `ix` on the canvas.
    fn row_y(&self, ix: usize) -> f32 {
        let notes = board::row_notes(&self.problems, &self.warnings);
        let head = board::head_notes(&self.problems).len();
        self.board.result.y + board::row_top(ix, &notes, head)
    }

    fn filter_lines(&self) -> Vec<FilterLine> {
        let problems: Vec<Vec<usize>> = self
            .problems
            .iter()
            .filter(|problem| problem.at.path.is_empty())
            .filter_map(|problem| match &problem.at.spot {
                Spot::Condition(at) if at.owner == Owner::Filter => Some(at.path.clone()),
                _ => None,
            })
            .collect();
        board::filter_lines(&self.board.query.filter, &problems)
    }

    fn filter_area(&self) -> Area {
        Area {
            x: self.board.filter.x,
            y: self.board.filter.y,
            w: board::FILTER_WIDTH,
            h: board::filter_height(&self.filter_lines()),
        }
    }

    fn extent(&self) -> Area {
        board::extent(&self.frames, self.result_area(), self.filter_area())
    }

    fn set_view(&mut self, view: View, cx: &mut Context<Self>) {
        let view = view.held(self.extent(), self.room());
        if view != self.view {
            self.view = view;
            self.keep_soon(cx);
            cx.notify();
        }
    }

    fn show(&mut self, area: Area, cx: &mut Context<Self>) {
        self.set_view(self.view.showing(area, self.room()), cx);
    }

    fn pick(&mut self, picked: Option<Picked>, cx: &mut Context<Self>) {
        if let Some(Picked::Box(id)) = picked {
            self.front = Some(id);
        }
        if self.picked != picked {
            self.picked = picked;
            cx.notify();
        }
    }

    /// The zoom buttons and keys: around the middle of the canvas.
    fn zoom_to(&mut self, zoom: f32, cx: &mut Context<Self>) {
        let room = self.room();
        self.set_view(self.view.zoomed(zoom, pos(room.x / 2., room.y / 2.)), cx);
    }

    /// Ctrl and the wheel, or a pinch: without steps, the canvas under the pointer staying where it
    /// is.
    fn zoom_by(&mut self, factor: f32, at: Point<Pixels>, cx: &mut Context<Self>) {
        let from = at - self.area.get().origin;
        let at = pos(from.x.into(), from.y.into());
        self.set_view(self.view.zoomed(self.view.zoom * factor, at), cx);
    }

    fn pinched(&mut self, event: &PinchEvent, cx: &mut Context<Self>) {
        self.zoom_by(1. + event.delta, event.position, cx);
    }

    fn fit(&mut self, cx: &mut Context<Self>) {
        self.set_view(View::fit(self.extent(), self.room()), cx);
    }

    /// The wheel over the list of a box scrolls it; anywhere else, the canvas. A scroll that
    /// began on the canvas goes on there when a box comes under the pointer. With Ctrl held the
    /// wheel zooms instead, over a list too.
    fn scrolled(&mut self, event: &ScrollEvent, window: &Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(window.line_height());
        if event.modifiers.control {
            self.wheel = None;
            let factor = (f32::from(delta.y) * WHEEL_ZOOM).exp();
            self.zoom_by(factor, event.position, cx);
            return;
        }
        let (dx, dy) = (
            f32::from(delta.x) / self.view.zoom,
            f32::from(delta.y) / self.view.zoom,
        );
        let now = Instant::now();
        let latched = self
            .wheel
            .filter(|(at, _)| now.duration_since(*at) < SAME_WHEEL)
            .map(|(_, over)| over);
        let over = latched.unwrap_or_else(|| {
            let at = self.canvas_at(event.position);
            self.stacked()
                .rev()
                .find(|frame| frame.area.contains(at))
                .filter(|frame| frame.most_scroll() > 0. && frame.list().contains(at))
                .filter(|_| dy.abs() >= dx.abs())
                .map(|frame| frame.id)
        });
        self.wheel = Some((now, over));
        let list = over.and_then(|id| self.frames.iter().find(|frame| frame.id == id));
        match list {
            Some(frame) => {
                let to = (frame.scroll - dy).clamp(0., frame.most_scroll());
                if to != frame.scroll {
                    self.scrolls.insert(frame.id, to);
                    self.lay_out(cx);
                    cx.notify();
                }
            }
            None => {
                let scroll = self.view.scroll;
                self.set_view(
                    View {
                        scroll: pos(scroll.x - dx, scroll.y - dy),
                        ..self.view
                    },
                    cx,
                );
            }
        }
        // What is dragged stays under the pointer.
        if self
            .drag
            .as_ref()
            .is_some_and(|drag| drag.moved && !matches!(drag.grab, Grab::Canvas(_)))
        {
            self.drag_to(event.position, cx);
        }
    }

    /// The boxes in the order they are drawn, the one in front last.
    fn stacked(&self) -> impl DoubleEndedIterator<Item = &Frame> {
        let front = |frame: &&Frame| self.front == Some(frame.id);
        let (over, under): (Vec<&Frame>, Vec<&Frame>) = self.frames.iter().partition(front);
        under.into_iter().chain(over)
    }

    // ---- Boxes and rows ----

    fn set_ticked(
        &mut self,
        column: &ColumnRef,
        on: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit(window, cx, |board, _| tick(&mut board.query, column, on));
    }

    fn toggle_column(&mut self, column: &ColumnRef, window: &mut Window, cx: &mut Context<Self>) {
        let on = !is_ticked(&self.board.query, column);
        let count = self.history.count();
        self.last_tick = None;
        self.set_ticked(column, on, window, cx);
        if self.history.count() != count {
            self.last_tick = Some(column.clone());
        }
    }

    /// A double click on a column of a subquery box opens it; the tick of its first click goes,
    /// with no step of Undo left.
    fn open_from_column(
        &mut self,
        column: &ColumnRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.last_tick.take().as_ref() == Some(column)
            && let Some(snap) = self.history.take_last()
        {
            self.restore(snap, cx);
            self.changed(window, cx);
        }
        self.open_subquery(column.source, window, cx);
    }

    pub fn remove_box(&mut self, id: SourceId, window: &mut Window, cx: &mut Context<Self>) {
        self.edit(window, cx, |board, _| {
            if remove_source(&mut board.query, id) {
                board.boxes.remove(&id);
                board.inner.remove(&id);
            }
        });
    }

    pub fn remove_join(&mut self, id: SourceId, window: &mut Window, cx: &mut Context<Self>) {
        self.edit(window, cx, |board, _| {
            board.query.joins.retain(|join| join.source != id);
        });
    }

    fn remove_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.edit(window, cx, |board, _| remove_field(&mut board.query, ix));
    }

    fn toggle_show(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.edit(window, cx, |board, _| {
            if let Some(field) = board.query.fields.get_mut(ix) {
                field.show = !field.show;
            }
        });
    }

    fn remove_picked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.picked {
            Some(Picked::Box(id)) => self.remove_box(id, window, cx),
            Some(Picked::Join(id)) => self.remove_join(id, window, cx),
            Some(Picked::Row(ix)) => self.remove_row(ix, window, cx),
            None => {}
        }
    }

    /// `Enter`: the cell of the row picked, the join picked, the short name of the box picked.
    fn edit_picked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.picked {
            Some(Picked::Box(id)) if board::is_subquery(&self.board.query, id) => {
                self.open_subquery(id, window, cx)
            }
            Some(Picked::Box(id)) => self.type_in(What::Alias(id), window, cx),
            Some(Picked::Join(id)) => self.open_join(id, window, cx),
            Some(Picked::Row(ix)) => match self.cell {
                Cell::Name => self.type_in(What::Name(ix), window, cx),
                Cell::Sort => self.open_menu(MenuFor::Sort(ix), window, cx),
                Cell::Group => self.open_menu(MenuFor::Group(ix), window, cx),
                Cell::Filter => self.open_condition(Subject::RowFilter(ix), window, cx),
            },
            None => {}
        }
    }

    /// A cell of a row, as a press picks it.
    fn pick_cell(&mut self, ix: usize, cell: Cell, cx: &mut Context<Self>) {
        self.cell = cell;
        self.pick(Some(Picked::Row(ix)), cx);
        cx.notify();
    }

    /// `Tab`, `⇧Tab`: the next cell of the row picked, past its last the first of the next row.
    fn next_cell(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(Picked::Row(ix)) = self.picked else {
            return;
        };
        let count = Cell::ALL.len();
        let at = ix * count
            + Cell::ALL
                .iter()
                .position(|cell| *cell == self.cell)
                .unwrap_or(0);
        let to = if forward {
            Some(at + 1).filter(|to| *to < self.board.query.fields.len() * count)
        } else {
            at.checked_sub(1)
        };
        if let Some(to) = to {
            self.pick_cell(to / count, Cell::ALL[to % count], cx);
        }
    }

    /// `Esc`: what is dragged goes back; then nothing is picked.
    fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            if let Some(before) = self.before.take() {
                self.board = before;
                self.lay_out(cx);
            }
            self.dragged = true;
            cx.notify();
            return;
        }
        self.finish(window, cx);
        self.pick(None, cx);
    }

    // ---- Dragging ----

    fn press(
        &mut self,
        grab: Grab,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dragged = false;
        window.focus(&self.focus, cx);
        if !self.can_edit() {
            return;
        }
        self.finish(window, cx);
        match &grab {
            Grab::Box(id, _) => self.pick(Some(Picked::Box(*id)), cx),
            Grab::Row(ix) => self.pick(Some(Picked::Row(*ix)), cx),
            Grab::Height(id, _) => self.front = Some(*id),
            Grab::Column(column) => {
                self.front = Some(column.source);
                self.pick(None, cx);
            }
            Grab::Result(_) | Grab::Filter(_) => self.pick(None, cx),
            Grab::Canvas(_) | Grab::Line { .. } => {}
        }
        self.drag = Some(Drag {
            grab,
            from: at,
            start: self.canvas_at(at),
            at,
            moved: false,
        });
        cx.notify();
    }

    /// A press on the canvas itself: a line near it, the end of a line, or the canvas, which it
    /// moves.
    fn press_canvas(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let here = self.canvas_at(at);
        let line = self.line_at(here);
        let grab = line
            .and_then(|(join, curve)| {
                let near = 14. / self.view.zoom;
                let gap = |end: Pos| ((end.x - here.x).powi(2) + (end.y - here.y).powi(2)).sqrt();
                let end = if gap(curve.from) < near {
                    End::From
                } else if gap(curve.to) < near {
                    End::To
                } else {
                    return None;
                };
                Some(Grab::Line {
                    join,
                    condition: curve.condition,
                    end,
                    column: self.end_of(join, curve.condition, end)?,
                })
            })
            .unwrap_or(Grab::Canvas(self.view.scroll));
        self.press(grab, at, window, cx);
        self.pick(line.map(|(join, _)| Picked::Join(join)), cx);
    }

    fn join_is_bad(&self, id: SourceId) -> bool {
        self.problems.iter().any(|problem| match &problem.at.spot {
            Spot::Join(at) => *at == id,
            Spot::Condition(at) => at.owner == Owner::Join(id),
            _ => false,
        })
    }

    fn line_at(&self, at: Pos) -> Option<(SourceId, board::Curve)> {
        let near = 5. / self.view.zoom;
        self.wires
            .iter()
            .flat_map(|wire| wire.curves.iter().map(|curve| (wire.join, *curve)))
            .map(|(join, curve)| (curve.distance(at), join, curve))
            .filter(|(distance, ..)| *distance <= near)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, join, curve)| (join, curve))
    }

    fn end_of(&self, join: SourceId, condition: usize, end: End) -> Option<ColumnRef> {
        let item = join_of(&self.board.query, join)?.on.items.get(condition)?;
        let Condition::Test { column, test } = item else {
            return None;
        };
        match (end, test) {
            (End::From, _) => Some(column.clone()),
            (
                End::To,
                Test::Compare {
                    right: Operand::Column(right),
                    ..
                },
            ) => Some(right.clone()),
            _ => None,
        }
    }

    fn drag_to(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(drag) = &mut self.drag else {
            return;
        };
        drag.at = at;
        if !drag.moved {
            if (at - drag.from).magnitude() < STARTS_AFTER {
                return;
            }
            drag.moved = true;
            if matches!(
                drag.grab,
                Grab::Box(..) | Grab::Height(..) | Grab::Result(_) | Grab::Filter(_)
            ) {
                self.begin();
            }
        }
        let Some(drag) = &self.drag else {
            return;
        };
        let (here, start) = (self.canvas_at(at), drag.start);
        let (dx, dy) = (here.x - start.x, here.y - start.y);
        match &drag.grab {
            Grab::Canvas(scroll) => {
                let zoom = self.view.zoom;
                let by = at - drag.from;
                let scroll = pos(
                    scroll.x - f32::from(by.x) / zoom,
                    scroll.y - f32::from(by.y) / zoom,
                );
                self.set_view(View { scroll, zoom }, cx);
            }
            Grab::Box(id, place) => {
                let place = BoxPlace {
                    x: (place.x + dx).round(),
                    y: (place.y + dy).round(),
                    height: place.height,
                };
                self.board.boxes.insert(*id, place);
                self.lay_out(cx);
            }
            Grab::Height(id, height) => {
                let (id, height) = (*id, (height + dy).round());
                if let Some(place) = self.board.boxes.get_mut(&id) {
                    place.height = Some(height.max(board::ROW));
                }
                self.lay_out(cx);
                // The height kept is the one shown, not how far past it the pointer went.
                let shown = self
                    .frames
                    .iter()
                    .find(|frame| frame.id == id)
                    .map(|frame| frame.list().h - 1.);
                if let (Some(shown), Some(place)) = (shown, self.board.boxes.get_mut(&id)) {
                    place.height = Some(shown);
                }
            }
            Grab::Result(from) => {
                self.board.result = pos((from.x + dx).round(), (from.y + dy).round());
                self.place_names();
            }
            Grab::Filter(from) => {
                self.board.filter = pos((from.x + dx).round(), (from.y + dy).round());
                self.place_names();
            }
            Grab::Column(_) | Grab::Row(_) | Grab::Line { .. } => {}
        }
        cx.notify();
    }

    /// What is under `at`: a column of the box in front there, or a place in the Result box.
    fn over(&self, at: Point<Pixels>) -> Option<Over> {
        if !self.area.get().contains(&at) {
            return None;
        }
        let here = self.canvas_at(at);
        if let Some(frame) = self.stacked().rev().find(|frame| frame.area.contains(here)) {
            let table = self.table(frame.id)?;
            let column = frame.column_at(here, &table)?;
            return Some(Over::Column(ColumnRef::new(frame.id, column)));
        }
        let result = self.result_area();
        result.contains(here).then(|| {
            Over::Gap(board::result_gap(
                here.y - result.y,
                self.board.query.fields.len(),
                &board::row_notes(&self.problems, &self.warnings),
                board::head_notes(&self.problems).len(),
            ))
        })
    }

    /// Whether a release over `over` does something.
    fn lands(&self, drag: &Drag, over: &Over) -> bool {
        match (&drag.grab, over) {
            (Grab::Column(from), Over::Column(to)) => from.source != to.source,
            (Grab::Column(_) | Grab::Row(_), Over::Gap(_)) => true,
            (Grab::Line { column, .. }, Over::Column(to)) => {
                column.source == to.source && column != to
            }
            _ => false,
        }
    }

    fn release(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut drag) = self.drag.take() else {
            return;
        };
        cx.notify();
        if !drag.moved {
            return;
        }
        drag.at = at;
        self.dragged = true;
        self.end(window, cx);
        let Some(over) = self.over(at).filter(|over| self.lands(&drag, over)) else {
            return;
        };
        match (drag.grab, over) {
            (Grab::Column(from), Over::Column(to)) => {
                let joined = self
                    .edit(window, cx, |board, _| connect(&mut board.query, &from, &to))
                    .flatten();
                if let Some(joined) = joined {
                    self.pick(Some(Picked::Join(joined)), cx);
                }
            }
            (Grab::Column(from), Over::Gap(gap)) => {
                self.edit(window, cx, |board, _| {
                    let gap = gap.min(board.query.fields.len());
                    board.query.fields.insert(gap, Field::of_column(from));
                });
                self.pick(Some(Picked::Row(gap)), cx);
            }
            (Grab::Row(ix), Over::Gap(gap)) => {
                let to = self.edit(window, cx, |board, _| {
                    board::move_row(&mut board.query.fields, ix, gap)
                });
                self.pick(to.map(Picked::Row), cx);
            }
            (
                Grab::Line {
                    join,
                    condition,
                    end,
                    ..
                },
                Over::Column(to),
            ) => {
                self.edit(window, cx, |board, _| {
                    let item = board
                        .query
                        .joins
                        .iter_mut()
                        .find(|found| found.source == join)
                        .and_then(|found| found.on.items.get_mut(condition));
                    match (item, end) {
                        (Some(Condition::Test { column, .. }), End::From) => *column = to,
                        (
                            Some(Condition::Test {
                                test: Test::Compare { right, .. },
                                ..
                            }),
                            End::To,
                        ) => *right = Operand::Column(to),
                        _ => {}
                    }
                });
            }
            _ => {}
        }
    }

    // ---- Typing a short name or a column's name ----

    fn type_in(&mut self, what: What, window: &mut Window, cx: &mut Context<Self>) {
        self.finish(window, cx);
        if !self.can_edit() {
            return;
        }
        let query = &self.board.query;
        let (text, placeholder) = match what {
            What::Alias(id) => match query.source(id) {
                Some(source) => (source.alias.clone(), String::new()),
                None => return,
            },
            What::Name(ix) => match query.fields.get(ix) {
                Some(field) => (field.name.clone(), qd_sql::visual::default_name(field)),
                None => return,
            },
            What::Limit => (number_text(query.limit), String::new()),
            What::Offset if query.limit.is_none() && query.offset.is_none() => return,
            What::Offset => (number_text(query.offset), String::new()),
        };
        let digits = matches!(what, What::Limit | What::Offset);
        let input = cx.new(|cx| {
            let input = InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(text);
            if digits {
                input.validate(|typed, _| {
                    typed.len() <= 18 && typed.bytes().all(|b| b.is_ascii_digit())
                })
            } else {
                input
            }
        });
        let events =
            cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => this.typed(window, cx),
                    InputEvent::PressEnter { .. } => this.entered(window, cx),
                    InputEvent::Blur => this.stop_typing(true, window, cx),
                    InputEvent::Focus => {}
                },
            );
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        match what {
            What::Alias(id) => self.picked = Some(Picked::Box(id)),
            What::Name(ix) => {
                self.picked = Some(Picked::Row(ix));
                self.cell = Cell::Name;
            }
            What::Limit | What::Offset => self.picked = None,
        }
        self.typing = Some(Typing {
            what,
            input,
            problem: None,
            _events: events,
        });
        cx.notify();
    }

    fn typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(typing) = &self.typing else {
            return;
        };
        let text = typing.input.read(cx).value();
        match typing.what {
            What::Alias(id) => {
                let problem = self.alias_problem(id, &text);
                if let Some(typing) = &mut self.typing {
                    typing.problem = problem;
                }
                cx.notify();
            }
            What::Name(ix) => self.name_row(ix, &text, window, cx),
            What::Limit | What::Offset => self.set_number(typing.what, &text, window, cx),
        }
    }

    /// Limit or Offset as typed: empty is none, and an Offset of 0 is none too (no Sort needed).
    fn set_number(&mut self, what: What, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let number = text.trim().parse::<u64>().ok();
        let query = &self.board.query;
        let (now, to) = match what {
            What::Limit => (query.limit, number),
            What::Offset => (query.offset, number.filter(|number| *number > 0)),
            _ => return,
        };
        if now == to {
            return;
        }
        self.begin();
        match what {
            What::Limit => self.board.query.limit = to,
            _ => self.board.query.offset = to,
        }
        self.changed(window, cx);
    }

    fn name_row(&mut self, ix: usize, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let name = name.trim();
        if let Some(field) = self.board.query.fields.get(ix)
            && field.name != name
        {
            self.begin();
            self.board.query.fields[ix].name = name.to_owned();
            self.changed(window, cx);
        }
    }

    /// Why the box cannot take the short name typed.
    fn alias_problem(&self, id: SourceId, alias: &str) -> Option<SharedString> {
        let (query, target) = (&self.board.query, self.target.as_ref()?);
        let alias = alias.trim();
        // Short names differ in every canvas of the statement.
        let own = query
            .source(id)
            .is_some_and(|source| source.alias.eq_ignore_ascii_case(alias));
        let mut count = 0;
        self.whole().query.each_query(&mut |query| {
            count += query
                .sources
                .iter()
                .filter(|source| source.alias.eq_ignore_ascii_case(alias))
                .count();
        });
        let taken = count > usize::from(own);
        let problem = match check_alias(alias, target) {
            Err(problem) => problem,
            Ok(()) if taken => AliasProblem::Taken,
            Ok(()) => return None,
        };
        Some(words::alias_note(query, id, alias, problem, target))
    }

    fn entered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(typing) = &self.typing else {
            return;
        };
        if let What::Alias(id) = typing.what {
            let problem = self.alias_problem(id, &typing.input.read(cx).value());
            if problem.is_some() {
                if let Some(typing) = &mut self.typing {
                    typing.problem = problem;
                }
                return cx.notify();
            }
        }
        self.stop_typing(true, window, cx);
    }

    /// `save`: a short name that can be used is taken, and one that cannot is dropped. Without,
    /// what was typed goes.
    fn stop_typing(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(typing) = self.typing.take() else {
            return;
        };
        if typing.input.focus_handle(cx).is_focused(window) {
            window.focus(&self.focus, cx);
        }
        cx.notify();
        match typing.what {
            What::Name(ix) if save => {
                // The last keys may not have been told of yet.
                let name = typing.input.read(cx).value();
                self.name_row(ix, &name, window, cx);
                self.end(window, cx);
            }
            What::Limit | What::Offset if save => {
                let text = typing.input.read(cx).value();
                self.set_number(typing.what, &text, window, cx);
                self.end(window, cx);
            }
            What::Name(_) | What::Limit | What::Offset => {
                if let Some(before) = self.before.take() {
                    self.board = before;
                    self.changed(window, cx);
                }
            }
            What::Alias(id) if save => {
                let alias = typing.input.read(cx).value().trim().to_owned();
                self.edit(window, cx, |board, target| {
                    let _ = rename_alias(&mut board.query, id, &alias, target);
                });
            }
            What::Alias(_) => {}
        }
    }

    /// `Tab` and `⇧Tab` in a name go to the next row's, and between Limit and Offset.
    fn next_name(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(what) = self.typing.as_ref().map(|typing| typing.what) else {
            return;
        };
        let next = match (what, forward) {
            (What::Name(ix), true) => Some(ix + 1)
                .filter(|next| *next < self.board.query.fields.len())
                .map(What::Name),
            (What::Name(ix), false) => ix.checked_sub(1).map(What::Name),
            (What::Limit, true) => self.board.query.limit.map(|_| What::Offset),
            (What::Offset, false) => Some(What::Limit),
            (What::Limit, false) | (What::Offset, true) => None,
            _ => return,
        };
        match next {
            Some(next) => self.type_in(next, window, cx),
            None => self.entered(window, cx),
        }
    }

    /// Find column of a long box.
    fn find_in(&mut self, id: SourceId, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("visual.find_column").into_owned())
        });
        let events = cx.subscribe_in(
            &input,
            window,
            move |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.scrolls.remove(&id);
                    this.lay_out(cx);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    // The one column found is ticked.
                    let found = this.found(id);
                    if let Some(column) = found {
                        this.toggle_column(&column, window, cx);
                    }
                }
                InputEvent::Blur if input.read(cx).value().is_empty() => {
                    this.finds.remove(&id);
                    cx.notify();
                }
                InputEvent::Blur | InputEvent::Focus => {}
            },
        );
        input.update(cx, |input, cx| input.focus(window, cx));
        self.finds.insert(
            id,
            Find {
                input,
                _events: events,
            },
        );
        cx.notify();
    }

    fn found(&self, id: SourceId) -> Option<ColumnRef> {
        let table = self.table(id)?;
        let frame = self.frames.iter().find(|frame| frame.id == id)?;
        match frame.lines.as_slice() {
            [board::Line::Column(ix)] => Some(ColumnRef::new(id, &table.columns.get(*ix)?.name)),
            _ => None,
        }
    }

    // ---- The join editor and the condition boxes ----

    pub fn open_join(&mut self, id: SourceId, window: &mut Window, cx: &mut Context<Self>) {
        self.open_condition(Subject::Join(id), window, cx);
    }

    /// The box that edits a join, a condition of the Filter box, a row's Filter or Count if.
    pub fn open_condition(
        &mut self,
        subject: Subject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish(window, cx);
        let Some(target) = self.target.clone().filter(|_| self.can_edit()) else {
            return;
        };
        let query = &self.board.query;
        match &subject {
            Subject::Join(id) => {
                if join_of(query, *id).is_none() {
                    return;
                }
                self.picked = Some(Picked::Join(*id));
            }
            Subject::Filter(path) => {
                if !matches!(
                    board::condition_at(&query.filter, path),
                    Some(Condition::Test { .. } | Condition::Custom(_) | Condition::Exists { .. })
                ) {
                    return;
                }
                self.picked = None;
            }
            Subject::RowFilter(ix) | Subject::CountIf(ix) => {
                if *ix >= query.fields.len() {
                    return;
                }
                self.picked = Some(Picked::Row(*ix));
                self.cell = if matches!(subject, Subject::RowFilter(_)) {
                    Cell::Filter
                } else {
                    Cell::Group
                };
            }
        }
        let query = query.clone();
        let names = self.names();
        let join_box = cx.new(|cx| JoinBox::new(subject, query, target, names, window, cx));
        let events = cx.subscribe_in(&join_box, window, |this, join_box, event, window, cx| {
            let subject = join_box.read(cx).subject().clone();
            match event {
                JoinEvent::Changed { kind, on, typing } => {
                    let (kind, on) = (*kind, on.clone());
                    if *typing {
                        this.begin();
                        apply(&mut this.board.query, &subject, kind, on);
                        this.changed(window, cx);
                    } else {
                        this.end(window, cx);
                        this.edit(window, cx, |board, _| {
                            apply(&mut board.query, &subject, kind, on)
                        });
                    }
                }
                JoinEvent::Typed => this.end(window, cx),
                JoinEvent::Remove => {
                    this.close_join(cx);
                    window.focus(&this.focus, cx);
                    this.remove_subject(&subject, window, cx);
                }
                JoinEvent::Done => {
                    this.close_join(cx);
                    window.focus(&this.focus, cx);
                    this.drop_blank(&subject, window, cx);
                }
                JoinEvent::ChooseTable => {
                    let (rows, choices) = this.table_rows(ListFor::Exists, None);
                    this.exists_tables = choices;
                    join_box.update(cx, |join_box, cx| join_box.show_tables(rows, window, cx));
                    this.list_tables(cx);
                }
                JoinEvent::Table(ix) => {
                    let (Subject::Filter(path), Some(Some(choice))) =
                        (subject, this.exists_tables.get(*ix).cloned())
                    else {
                        return;
                    };
                    let bring = Bring::Exists {
                        path,
                        new: false,
                        link: choice.link,
                    };
                    this.add(choice.name, bring, window, cx);
                }
            }
        });
        join_box.update(cx, |join_box, cx| join_box.start(window, cx));
        self.join_box = Some((join_box, events));
        self.sync_join(window, cx);
        cx.notify();
    }

    fn close_join(&mut self, cx: &mut Context<Self>) {
        if self.join_box.take().is_some() {
            cx.notify();
        }
    }

    fn remove_subject(&mut self, subject: &Subject, window: &mut Window, cx: &mut Context<Self>) {
        match subject {
            Subject::Join(id) => self.remove_join(*id, window, cx),
            Subject::Filter(path) => {
                self.edit(window, cx, |board, _| {
                    board::remove_condition(&mut board.query.filter, path)
                });
            }
            Subject::RowFilter(ix) => {
                self.edit(window, cx, |board, _| {
                    if let Some(field) = board.query.fields.get_mut(*ix) {
                        field.filter = None;
                    }
                });
            }
            Subject::CountIf(_) => {}
        }
    }

    /// A condition left with nothing to compare with is no condition: Done takes it away.
    fn drop_blank(&mut self, subject: &Subject, window: &mut Window, cx: &mut Context<Self>) {
        let query = &self.board.query;
        let blank = match subject {
            Subject::Filter(path) => match board::condition_at(&query.filter, path) {
                Some(Condition::Test { test, .. }) => words::is_blank(test),
                Some(Condition::Custom(text)) => text.trim().is_empty(),
                _ => false,
            },
            Subject::RowFilter(ix) => query
                .fields
                .get(*ix)
                .and_then(|field| field.filter.as_ref())
                .is_some_and(words::is_blank),
            Subject::Join(_) | Subject::CountIf(_) => false,
        };
        if blank {
            self.remove_subject(subject, window, cx);
        }
    }

    fn sync_join(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((join_box, _)) = &self.join_box else {
            return;
        };
        let subject = join_box.read(cx).subject().clone();
        let query = &self.board.query;
        let there = match &subject {
            Subject::Join(id) => join_of(query, *id).is_some(),
            Subject::Filter(path) => board::condition_at(&query.filter, path).is_some(),
            Subject::RowFilter(ix) => *ix < query.fields.len(),
            Subject::CountIf(ix) => query
                .fields
                .get(*ix)
                .is_some_and(|field| matches!(field.group, Grouping::CountIf(_))),
        };
        let Some(target) = self.target.as_ref().filter(|_| there) else {
            window.focus(&self.focus, cx);
            return self.close_join(cx);
        };
        let mut problems = BTreeMap::new();
        let mut whole = None;
        // A Has rows in lists what is wrong in its own query by its conditions.
        let exists = match &subject {
            Subject::Filter(path) => match board::condition_at(&query.filter, path) {
                Some(Condition::Exists { query: inner, .. }) => Some((
                    vec![Step::Exists(ConditionAt {
                        owner: Owner::Filter,
                        path: path.clone(),
                    })],
                    words::scope(query, inner),
                )),
                _ => None,
            },
            _ => None,
        };
        if let Some((steps, scope)) = &exists {
            for problem in self
                .problems
                .iter()
                .filter(|problem| problem.at.path == *steps)
            {
                let note = || words::note(scope, problem, target);
                match &problem.at.spot {
                    Spot::Condition(at) if at.owner == Owner::Filter && !at.path.is_empty() => {
                        problems.entry(at.path[0]).or_insert_with(note);
                    }
                    _ => whole = whole.or_else(|| Some(note())),
                }
            }
        }
        for problem in self
            .problems
            .iter()
            .filter(|problem| problem.at.path.is_empty())
        {
            let note = || words::note(query, problem, target);
            match (&subject, &problem.at.spot) {
                (Subject::Filter(path), Spot::Condition(at))
                    if exists.is_some() && at.owner == Owner::Filter && at.path == *path =>
                {
                    whole = whole.or_else(|| Some(note()));
                }
                (Subject::Join(id), Spot::Join(at)) if at == id => {
                    whole = whole.or_else(|| Some(note()));
                }
                (Subject::Join(id), Spot::Condition(at)) if at.owner == Owner::Join(*id) => {
                    if let Some(ix) = at.path.first() {
                        problems.entry(*ix).or_insert_with(note);
                    }
                }
                (Subject::Filter(path), Spot::Condition(at))
                    if at.owner == Owner::Filter && at.path == *path =>
                {
                    problems.entry(0).or_insert_with(note);
                }
                (Subject::RowFilter(ix), Spot::FieldFilter(at))
                | (Subject::CountIf(ix), Spot::CountIf(at))
                    if at == ix =>
                {
                    problems.entry(0).or_insert_with(note);
                }
                _ => {}
            }
        }
        let from_key = match &subject {
            Subject::Join(id) => join_of(query, *id).is_some_and(|join| self.follows_key(join)),
            _ => false,
        };
        let boxes = self.boxes();
        join_box.update(cx, |join_box, cx| {
            join_box.set_boxes(boxes, cx);
            join_box.sync(query, from_key, problems, whole, cx)
        });
    }

    // ---- The menus of the cells and of the Filter box ----

    fn open_menu(&mut self, of: MenuFor, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.as_ref().is_some_and(|(open, _)| *open == of) {
            return self.close_menu(window, cx);
        }
        self.finish(window, cx);
        if !self.can_edit() {
            return;
        }
        if matches!(of, MenuFor::Sort(_)) && self.sorts_nothing() {
            return;
        }
        let query = &self.board.query;
        let checked = match &of {
            MenuFor::Sort(ix) => {
                let Some(field) = query.fields.get(*ix) else {
                    return;
                };
                self.cell = Cell::Sort;
                self.picked = Some(Picked::Row(*ix));
                match field.sort {
                    Some(sort) if !sort.descending => 0,
                    Some(_) => 1,
                    None => 2,
                }
            }
            MenuFor::Group(ix) => {
                let Some(field) = query.fields.get(*ix) else {
                    return;
                };
                self.cell = Cell::Group;
                self.picked = Some(Picked::Row(*ix));
                grouping_index(&field.group)
            }
            MenuFor::Any(path) => {
                let any = match path.as_slice() {
                    [] => query.filter.any,
                    _ => match board::condition_at(&query.filter, path) {
                        Some(Condition::Group(group)) => group.any,
                        _ => return,
                    },
                };
                usize::from(any)
            }
        };
        let state = ui::menu::open_filtered(false, Some(checked), window, cx);
        self.menu = Some((of, state));
        cx.notify();
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, state)) = self.menu.take() {
            ui::menu::restore_focus(&state, window, cx);
            cx.notify();
        }
    }

    /// Ascending, Descending or none: a row newly sorted comes last in the order.
    fn sort_row(
        &mut self,
        ix: usize,
        descending: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit(window, cx, |board, _| {
            set_sort(&mut board.query, ix, descending)
        });
    }

    /// A grouping of the Group menu; Count if… asks its condition.
    fn group_row(
        &mut self,
        ix: usize,
        group: Grouping,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count_if = matches!(group, Grouping::CountIf(_));
        self.edit(window, cx, |board, _| {
            if let Some(field) = board.query.fields.get_mut(ix)
                && !(count_if && matches!(field.group, Grouping::CountIf(_)))
            {
                field.group = group;
            }
        });
        if count_if {
            self.open_condition(Subject::CountIf(ix), window, cx);
        }
    }

    fn toggle_distinct(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.edit(window, cx, |board, _| {
            board.query.distinct = !board.query.distinct;
        });
    }

    fn set_any(&mut self, path: &[usize], any: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.edit(window, cx, |board, _| {
            if let Some(group) = board::group_at_mut(&mut board.query.filter, path) {
                group.any = any;
            }
        });
    }

    fn remove_filter_item(&mut self, path: &[usize], window: &mut Window, cx: &mut Context<Self>) {
        self.edit(window, cx, |board, _| {
            board::remove_condition(&mut board.query.filter, path)
        });
    }

    /// Add Group: a group of Any of, which a group of All of most often needs.
    fn add_group(&mut self, path: &[usize], window: &mut Window, cx: &mut Context<Self>) {
        self.edit(window, cx, |board, _| {
            if let Some(group) = board::group_at_mut(&mut board.query.filter, path) {
                group.items.push(Condition::Group(Group {
                    any: true,
                    items: Vec::new(),
                }));
            }
        });
    }

    /// Add Condition of the Filter box: Custom SQL, or a column of any box.
    fn choose_condition(&mut self, path: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .choosing
            .as_ref()
            .is_some_and(|choosing| choosing.path == path)
        {
            return self.close_choosing(window, cx);
        }
        self.finish(window, cx);
        if !self.can_edit() {
            return;
        }
        let (query, dialect) = (&self.board.query, self.dialect());
        let custom: SharedString = t!("visual.filter_box.custom").into();
        // Has rows in goes one level down.
        let deep = self.level() >= MAX_DEPTH;
        let mut rows = vec![
            chooser::Row::Item(chooser::Item {
                id: "cond-custom-sql".into(),
                label: custom,
                trail: SharedString::default(),
                icon: Some(IconName::SquareCode),
                code: false,
                checked: false,
                off: false,
            }),
            chooser::Row::Item(chooser::Item {
                id: "cond-has-rows".into(),
                label: t!("visual.filter_box.has_rows").into(),
                trail: if deep {
                    t!("visual.add.too_deep").into()
                } else {
                    SharedString::default()
                },
                icon: Some(IconName::Table2),
                code: false,
                checked: false,
                off: deep,
            }),
        ];
        let mut choices = vec![Some(Adds::Custom), Some(Adds::Exists)];
        for source in &query.sources {
            let Some(table) =
                board::table_of(query, source.id, dialect).filter(|table| !table.missing)
            else {
                continue;
            };
            rows.push(chooser::Row::Heading(
                words::box_name(query, source.id).into(),
            ));
            choices.push(None);
            for column in &table.columns {
                let of = ColumnRef::new(source.id, &column.name);
                let name = words::column(query, &of);
                rows.push(chooser::Row::Item(chooser::Item {
                    id: format!("column-{name}").into(),
                    label: name.into(),
                    trail: column.type_name.clone().into(),
                    icon: None,
                    code: true,
                    checked: false,
                    off: false,
                }));
                choices.push(Some(Adds::Column(of)));
            }
        }
        let look = chooser::Look {
            id: "filter-add-list",
            title: None,
            search: t!("visual.join.search_columns").into(),
            nothing: |text| t!("visual.join.no_column", text = text).into(),
            width: 340.,
        };
        self.open_choosing(path, look, rows, choices, false, window, cx);
    }

    /// The tables a new Has rows in may look in, in place of the list of Add Condition.
    fn choose_exists_table(
        &mut self,
        path: Vec<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (rows, choices) = self.table_rows(ListFor::Exists, None);
        let look = chooser::Look {
            id: "exists-table-list",
            title: Some(t!("visual.exists.list_title").into()),
            search: t!("visual.add.search").into(),
            nothing: |text| t!("visual.add.nothing", text = text).into(),
            width: 400.,
        };
        let choices = choices.into_iter().map(|c| c.map(Adds::Table)).collect();
        self.open_choosing(path, look, rows, choices, true, window, cx);
        self.list_tables(cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn open_choosing(
        &mut self,
        path: Vec<usize>,
        look: chooser::Look,
        rows: Vec<chooser::Row>,
        choices: Vec<Option<Adds>>,
        tables: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chooser = cx.new(|cx| Chooser::new(look, rows, window, cx));
        let events = cx.subscribe_in(
            &chooser,
            window,
            |this, _, event: &ChooserEvent, window, cx| match event {
                ChooserEvent::Closed => this.close_choosing(window, cx),
                ChooserEvent::Chosen(ix) => {
                    let chosen = this.choosing.as_ref().and_then(|choosing| {
                        Some((choosing.path.clone(), choosing.choices.get(*ix)?.clone()?))
                    });
                    match chosen {
                        Some((path, Adds::Exists)) => this.choose_exists_table(path, window, cx),
                        Some((path, Adds::Table(Choice { name, link }))) => {
                            this.close_choosing(window, cx);
                            let bring = Bring::Exists {
                                path,
                                new: true,
                                link,
                            };
                            this.add(name, bring, window, cx);
                        }
                        Some((path, adds)) => {
                            this.close_choosing(window, cx);
                            this.add_condition(path, adds, window, cx);
                        }
                        None => this.close_choosing(window, cx),
                    }
                }
            },
        );
        self.choosing = Some(Choosing {
            path,
            chooser,
            choices,
            tables,
            _events: events,
        });
        cx.notify();
    }

    fn close_choosing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.choosing.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    fn add_condition(
        &mut self,
        path: Vec<usize>,
        adds: Adds,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let item = match adds {
            Adds::Custom => Condition::Custom(String::new()),
            Adds::Column(column) => Condition::Test {
                column,
                test: blank_test(),
            },
            Adds::Exists | Adds::Table(_) => return,
        };
        let added = self
            .edit(window, cx, |board, _| {
                let group = board::group_at_mut(&mut board.query.filter, &path)?;
                group.items.push(item);
                Some(group.items.len() - 1)
            })
            .flatten();
        if let Some(at) = added {
            let mut path = path;
            path.push(at);
            self.open_condition(Subject::Filter(path), window, cx);
        }
    }

    // ---- Computed columns ----

    /// Add Computed Column, or the text of a computed row pressed.
    fn open_computed(&mut self, row: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.finish(window, cx);
        if !self.can_edit() {
            return;
        }
        let (expression, name) = match row {
            Some(ix) => match self.board.query.fields.get(ix) {
                Some(Field {
                    value: FieldValue::Expression(text),
                    name,
                    ..
                }) => (text.clone(), name.clone()),
                _ => return,
            },
            None => (String::new(), String::new()),
        };
        if let Some(ix) = row {
            self.pick(Some(Picked::Row(ix)), cx);
        }
        let db = self.db;
        let names = self.names();
        let computed =
            cx.new(|cx| ComputedBox::new(row, &expression, &name, db, names, window, cx));
        let events = cx.subscribe_in(
            &computed,
            window,
            |this, computed, event: &ComputedEvent, window, cx| {
                let row = computed.read(cx).row();
                match event {
                    ComputedEvent::Add { expression, name } => {
                        let (expression, name) = (expression.clone(), name.clone());
                        this.close_computed(window, cx);
                        let at = this.edit(window, cx, |board, _| {
                            let value = FieldValue::Expression(expression);
                            match row.and_then(|ix| board.query.fields.get_mut(ix).map(|f| (ix, f)))
                            {
                                Some((ix, field)) => {
                                    field.value = value;
                                    field.name = name;
                                    ix
                                }
                                None => {
                                    board.query.fields.push(Field {
                                        value,
                                        name,
                                        show: true,
                                        sort: None,
                                        group: Grouping::None,
                                        filter: None,
                                    });
                                    board.query.fields.len() - 1
                                }
                            }
                        });
                        if let Some(at) = at {
                            this.pick(Some(Picked::Row(at)), cx);
                        }
                    }
                    ComputedEvent::Cancel => this.close_computed(window, cx),
                }
            },
        );
        self.computed = Some((computed, events));
        cx.notify();
    }

    fn close_computed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.computed.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// Whether `join` matches the columns of a foreign key between its boxes.
    fn follows_key(&self, join: &Join) -> bool {
        let mut without = self.board.query.clone();
        without.joins.retain(|other| other.source != join.source);
        let Some(SourceBody::Table(joined)) = self
            .board
            .query
            .source(join.source)
            .map(|source| &source.body)
        else {
            return false;
        };
        self.links_of(&without).iter().any(|link| {
            let there = Name::new(&link.namespace, &link.table);
            let mut pairs = link.columns.iter();
            // Either box of the join may hold the key.
            there == Name::of(joined)
                && pairs.all(|(here, there)| {
                    let here = ColumnRef::new(link.source, here);
                    let there = ColumnRef::new(join.source, there);
                    join.on
                        .items
                        .iter()
                        .any(|item| matches(item, &here, &there))
                })
        })
    }

    fn links_of(&self, query: &Query) -> Vec<Link> {
        links(query, |table| match self.known.get(&Name::of(table)) {
            Some(Some(known)) => (known.details.keys.as_slice(), known.references.as_slice()),
            _ => (&[], &[]),
        })
    }

    // ---- Adding tables ----

    /// Add Table of the strip: opens the list, or closes it.
    pub fn toggle_add_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.adding.is_some() {
            return self.close_adding(window, cx);
        }
        self.finish(window, cx);
        if !self.can_edit() {
            return;
        }
        self.open_adding(false, window, cx);
    }

    /// The list of Add Table; `for_subquery`, of the first table of a new subquery.
    fn open_adding(&mut self, for_subquery: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (rows, choices) = self.adding_rows(for_subquery, None);
        let look = chooser::Look {
            id: "add-table-list",
            title: Some(if for_subquery {
                t!("visual.add.subquery_title").into()
            } else {
                t!("visual.add.title").into()
            }),
            search: t!("visual.add.search").into(),
            nothing: |text| t!("visual.add.nothing", text = text).into(),
            width: 400.,
        };
        let chooser = cx.new(|cx| Chooser::new(look, rows, window, cx));
        let events = cx.subscribe_in(
            &chooser,
            window,
            |this, _, event: &ChooserEvent, window, cx| match event {
                ChooserEvent::Closed => this.close_adding(window, cx),
                ChooserEvent::Chosen(ix) => {
                    let Some(adding) = &this.adding else {
                        return;
                    };
                    let for_subquery = adding.for_subquery;
                    let pick = adding.choices.get(*ix).cloned().flatten();
                    match pick {
                        Some(Pick::Subquery) => this.open_adding(true, window, cx),
                        Some(Pick::Table(Choice { name, link })) => {
                            this.close_adding(window, cx);
                            let bring = if for_subquery {
                                Bring::Subquery
                            } else {
                                Bring::Box { link, at: None }
                            };
                            this.add(name, bring, window, cx);
                        }
                        None => {}
                    }
                }
            },
        );
        self.adding = Some(Adding {
            chooser: chooser.clone(),
            choices,
            for_subquery,
            _events: events,
        });
        self.list_tables(cx);
        cx.notify();
    }

    fn close_adding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.adding.take().is_some() {
            self.listing = None;
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// The tables of the schema of the tab's table, when the cache has none yet.
    fn list_tables(&mut self, cx: &mut Context<Self>) {
        let (Some(metadata), Some(saved)) = (self.metadata.clone(), self.saved.clone()) else {
            return;
        };
        let connection = connecting::connect_metadata(saved, metadata.clone(), cx);
        let runtime = cx.global::<EngineBridge>().runtime();
        let namespace = self.namespace.clone();
        self.listing = Some(cx.spawn(async move |this, cx| {
            let failed: Option<SharedString> = match connection.await {
                Err(failure) => Some(failure.reason),
                Ok(()) => match runtime
                    .spawn(async move { metadata.relations(&namespace).await.map(drop) })
                    .await
                {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) => Some(connecting::reason(tree::error_text(&error, None))),
                    Err(_) => Some(t!("connection.engine_stopped").into()),
                },
            };
            let _ = this.update(cx, |this, cx| {
                this.listing = None;
                if let Some(for_subquery) = this.adding.as_ref().map(|adding| adding.for_subquery) {
                    let (rows, choices) = this.adding_rows(for_subquery, failed.clone());
                    if let Some(adding) = &mut this.adding {
                        adding.choices = choices;
                        let chooser = adding.chooser.clone();
                        chooser.update(cx, |chooser, cx| chooser.set_rows(rows, cx));
                    }
                }
                if this
                    .choosing
                    .as_ref()
                    .is_some_and(|choosing| choosing.tables)
                {
                    let (rows, choices) = this.table_rows(ListFor::Exists, failed.clone());
                    if let Some(choosing) = &mut this.choosing {
                        choosing.choices =
                            choices.into_iter().map(|c| c.map(Adds::Table)).collect();
                        let chooser = choosing.chooser.clone();
                        chooser.update(cx, |chooser, cx| chooser.set_rows(rows, cx));
                    }
                }
                if let Some((join_box, _)) = &this.join_box
                    && join_box.read(cx).tables_open()
                {
                    let (rows, choices) = this.table_rows(ListFor::Exists, failed);
                    this.exists_tables = choices;
                    let join_box = join_box.clone();
                    join_box.update(cx, |join_box, cx| join_box.set_tables(rows, cx));
                }
            });
        }));
    }

    /// The rows of Add Table: the tables, then New Subquery, off on the last level.
    fn adding_rows(
        &self,
        for_subquery: bool,
        failed: Option<SharedString>,
    ) -> (Vec<chooser::Row>, Vec<Option<Pick>>) {
        let list = if for_subquery {
            ListFor::Subquery
        } else {
            ListFor::Box
        };
        let (mut rows, choices) = self.table_rows(list, failed);
        let mut choices: Vec<Option<Pick>> =
            choices.into_iter().map(|c| c.map(Pick::Table)).collect();
        if !for_subquery {
            let off = self.level() >= MAX_DEPTH;
            rows.push(chooser::Row::Heading(t!("visual.add.subquery").into()));
            choices.push(None);
            rows.push(chooser::Row::Item(chooser::Item {
                id: "add-subquery".into(),
                label: t!("visual.add.new_subquery").into(),
                trail: if off {
                    t!("visual.add.too_deep").into()
                } else {
                    SharedString::default()
                },
                icon: Some(IconName::Code),
                code: false,
                checked: false,
                off,
            }));
            choices.push(Some(Pick::Subquery));
        }
        (rows, choices)
    }

    /// The tables of `list`, with why they are not known when reading them failed.
    fn table_rows(
        &self,
        list: ListFor,
        failed: Option<SharedString>,
    ) -> (Vec<chooser::Row>, Vec<Option<Choice>>) {
        let (mut rows, mut choices) = self.tables_to_add(list);
        if let Some(reason) = failed {
            rows.pop();
            choices.pop();
            rows.push(chooser::Row::Note(
                t!("visual.add.failed", reason = reason).into(),
            ));
            choices.push(None);
        }
        (rows, choices)
    }

    /// First the tables a foreign key links with a box, then the others. The last row is a note
    /// while the tables are not known. For a new subquery, the tables alone.
    fn tables_to_add(&self, list: ListFor) -> (Vec<chooser::Row>, Vec<Option<Choice>>) {
        let query = &self.board.query;
        let (mut rows, mut choices) = (Vec::new(), Vec::new());
        let mut linked: HashSet<Name> = HashSet::new();
        let links = if list == ListFor::Subquery {
            Vec::new()
        } else {
            self.links_of(query)
        };
        for link in links {
            if linked.is_empty() {
                rows.push(chooser::Row::Heading(t!("visual.add.linked").into()));
                choices.push(None);
            }
            let name = Name::new(&link.namespace, &link.table);
            let trail = self.link_text(&link);
            rows.push(chooser::Row::Item(chooser::Item {
                id: format!("add-link-{trail}").into(),
                label: self.shown_name(&name).into(),
                trail: trail.into(),
                icon: Some(IconName::Table2),
                code: false,
                checked: false,
                off: false,
            }));
            linked.insert(name.clone());
            choices.push(Some(Choice {
                name,
                link: Some(link),
            }));
        }
        let alone = list == ListFor::Subquery || (list == ListFor::Exists && linked.is_empty());
        rows.push(chooser::Row::Heading(if alone {
            t!("visual.add.tables").into()
        } else {
            t!("visual.add.others").into()
        }));
        choices.push(None);
        let Some(catalog) = self.metadata.as_ref().map(Metadata::snapshot) else {
            return (rows, choices);
        };
        let mut namespaces = vec![self.namespace.clone()];
        if let Some(all) = catalog.namespaces().loaded() {
            namespaces.extend(
                all.iter()
                    .map(|namespace| namespace.name.clone())
                    .filter(|name| *name != self.namespace),
            );
        }
        let on_canvas = if list == ListFor::Box {
            tables_of(query)
        } else {
            Vec::new()
        };
        let before = rows.len();
        let mut known = false;
        for namespace in namespaces {
            let relations = catalog.relations(&namespace);
            let Some(relations) = relations.loaded() else {
                continue;
            };
            known |= namespace == self.namespace;
            for relation in relations.iter() {
                let name = Name::new(&namespace, &relation.name);
                let there = on_canvas.contains(&name);
                if linked.contains(&name) && !there {
                    continue;
                }
                rows.push(chooser::Row::Item(chooser::Item {
                    id: format!("add-table-{}.{}", name.namespace, name.table).into(),
                    label: self.shown_name(&name).into(),
                    trail: if there {
                        t!("visual.add.second_copy").into()
                    } else {
                        SharedString::default()
                    },
                    icon: Some(crate::table_tab::icon(relation.kind)),
                    code: false,
                    checked: false,
                    off: false,
                }));
                choices.push(Some(Choice { name, link: None }));
            }
        }
        if !known {
            rows.push(chooser::Row::Note(t!("visual.add.reading").into()));
            choices.push(None);
        } else if rows.len() == before {
            rows.push(chooser::Row::Note(t!("visual.add.none").into()));
            choices.push(None);
        }
        (rows, choices)
    }

    /// A table of another schema than the tab's is named with it.
    fn shown_name(&self, name: &Name) -> String {
        if name.namespace == self.namespace {
            name.table.clone()
        } else {
            format!("{}.{}", name.namespace, name.table)
        }
    }

    /// `payments.order_id → o.id`, from the key to what it points at.
    fn link_text(&self, link: &Link) -> String {
        let query = &self.board.query;
        let side = |of: &str, columns: Vec<&String>| match columns.as_slice() {
            [one] => format!("{of}.{one}"),
            many => {
                let names: Vec<&str> = many.iter().map(|name| name.as_str()).collect();
                format!("{of}.({})", names.join(", "))
            }
        };
        let alias = query
            .source(link.source)
            .map_or("", |source| source.alias.as_str());
        let here = side(alias, link.columns.iter().map(|(here, _)| here).collect());
        let there = side(
            &link.table,
            link.columns.iter().map(|(_, there)| there).collect(),
        );
        if link.outgoing {
            format!("{here} → {there}")
        } else {
            format!("{there} → {here}")
        }
    }

    /// A table of the tree dropped on the canvas: joined by a foreign key when one links it with
    /// a box, as from Add Table.
    pub fn drop_table(
        &mut self,
        name: Name,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_edit() || !self.area.get().contains(&at) {
            return;
        }
        let at = self.canvas_at(at);
        self.finish(window, cx);
        let link = self
            .links_of(&self.board.query)
            .into_iter()
            .find(|link| Name::new(&link.namespace, &link.table) == name);
        self.add(name, Bring::Box { link, at: Some(at) }, window, cx);
    }

    /// Adds a box, once its table is read.
    fn add(&mut self, name: Name, bring: Bring, window: &mut Window, cx: &mut Context<Self>) {
        self.failed = None;
        if let Some(Some(_)) = self.known.get(&name) {
            return self.brought(name, bring, window, cx);
        }
        let (Some(metadata), Some(saved)) = (self.metadata.clone(), self.saved.clone()) else {
            return;
        };
        let connection = connecting::connect_metadata(saved, metadata.clone(), cx);
        let runtime = cx.global::<EngineBridge>().runtime();
        self.bringing = Some(cx.spawn_in(window, async move |this, cx| {
            let names = vec![name.clone()];
            let read = match connection.await {
                Err(failure) => Err(failure.reason),
                Ok(()) => Ok(runtime
                    .spawn(async move { read_tables(&metadata, names).await })
                    .await),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.bringing = None;
                let table = this.shown_name(&name);
                let reason = match read {
                    Err(reason) => reason,
                    Ok(Ok(Ok(tables))) => {
                        let there = matches!(tables.as_slice(), [(_, Some(_))]);
                        this.known.extend(tables);
                        if there {
                            return this.brought(name, bring, window, cx);
                        }
                        this.failed = Some(t!("visual.add_gone", table = table).into());
                        return cx.notify();
                    }
                    Ok(Ok(Err(error))) => connecting::reason(tree::error_text(&error, None)),
                    Ok(Err(_)) => t!("connection.engine_stopped").into(),
                };
                this.failed = Some(t!("visual.add_failed", table = table, reason = reason).into());
                cx.notify();
            });
        }));
    }

    /// The table is read: it goes where it was asked for.
    fn brought(&mut self, name: Name, bring: Bring, window: &mut Window, cx: &mut Context<Self>) {
        match bring {
            Bring::Box { link, at } => self.add_known(name, link, at, window, cx),
            Bring::Subquery => self.add_subquery(name, window, cx),
            Bring::Exists { path, new, link } => self.add_exists(name, path, new, link, window, cx),
        }
    }

    /// A Has rows in of `name` in the group at `path`, or `name` in place of the table of the one
    /// at `path`. A foreign key that links the table with a box fills its conditions; a table
    /// picked again starts from them too.
    fn add_exists(
        &mut self,
        name: Name,
        path: Vec<usize>,
        new: bool,
        link: Option<Link>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(Some(known)), Some(target)) = (self.known.get(&name), self.target.as_ref())
        else {
            return;
        };
        let table = Table::from_details(&name.namespace, &name.table, &known.details);
        let old = if new {
            None
        } else {
            match board::condition_at(&self.board.query.filter, &path) {
                Some(Condition::Exists { query, .. }) => query.sources.first().map(|s| s.id),
                _ => return,
            }
        };
        let id = old.unwrap_or_else(|| self.next_id());
        // The table it replaces gives up its short name.
        let mut probe = self.board.clone();
        if let Some(Condition::Exists { query, .. }) =
            board::condition_at_mut(&mut probe.query.filter, &path)
        {
            query.sources.clear();
        }
        let alias = next_alias(&self.whole_with(probe).query, &name.table, target);
        let on = link
            .filter(|link| self.board.query.source(link.source).is_some())
            .map(|link| board::link_on(id, &link))
            .unwrap_or_default();
        let mut inner = Query::of_table(id, alias, table);
        inner.filter = Group::all(on);
        let at = self
            .edit(window, cx, |board, _| {
                if new {
                    let group = board::group_at_mut(&mut board.query.filter, &path)?;
                    group.items.push(Condition::Exists {
                        negated: false,
                        query: Box::new(inner),
                    });
                    let mut at = path.clone();
                    at.push(group.items.len() - 1);
                    return Some(at);
                }
                match board::condition_at_mut(&mut board.query.filter, &path)? {
                    Condition::Exists { query, .. } => **query = inner,
                    _ => return None,
                }
                Some(path.clone())
            })
            .flatten();
        if let Some(at) = at.filter(|_| new) {
            self.open_condition(Subject::Filter(at), window, cx);
        }
    }

    /// A subquery box of `name` alone, beside the others; its canvas shows next.
    fn add_subquery(&mut self, name: Name, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(Some(known)), Some(target)) = (self.known.get(&name), self.target.clone()) else {
            return;
        };
        let table = Table::from_details(&name.namespace, &name.table, &known.details);
        let mut probe = self.whole().query;
        let first = self.next_id();
        let inner = Query::of_table(first, next_alias(&probe, &name.table, &target), table);
        probe.sources.push(qd_sql::visual::Source {
            id: SourceId(u32::MAX),
            alias: String::new(),
            body: SourceBody::Subquery(Box::new(inner.clone())),
        });
        let alias = next_alias(&probe, SUBQUERY, &target);
        let uses = self.uses.clone();
        let added = self.edit(window, cx, |board, target| {
            let dialect = target.dialect;
            let frames = board.frames(&uses, dialect, |_| Look::default());
            let id = SourceId(first.0 + 1);
            board.query.sources.push(qd_sql::visual::Source {
                id,
                alias,
                body: SourceBody::Subquery(Box::new(inner)),
            });
            let beside = board::place_beside(&frames, None);
            board.boxes.insert(id, board::place(beside));
            let mut frames = board.frames(&uses, dialect, |_| Look::default());
            if let Some(own) = frames.iter().position(|frame| frame.id == id) {
                let own = frames.remove(own);
                let free = board::free_place(&frames, own.area);
                board.boxes.insert(id, board::place(free));
            }
            let frames = board.frames(&uses, dialect, |_| Look::default());
            let rows = board.query.fields.len();
            let height = board::result_height(rows, &BTreeMap::new(), 0);
            board.result = board::result_place(&frames, board.result, height);
            id
        });
        if let Some(id) = added {
            self.open_subquery(id, window, cx);
        }
    }

    fn add_known(
        &mut self,
        name: Name,
        link: Option<Link>,
        at: Option<Pos>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Some(known)) = self.known.get(&name) else {
            return;
        };
        let table = Table::from_details(&name.namespace, &name.table, &known.details);
        let Some(alias) = self.free_alias(&name.table) else {
            return;
        };
        let id = self.next_id();
        let mut uses = self.uses.clone();
        let loose = self.loose.clone();
        let added = self.edit(window, cx, |board, target| {
            let dialect = target.dialect;
            let frames = board.frames(&uses, dialect, |_| Look::default());
            let link = link.filter(|link| board.query.source(link.source).is_some());
            let beside = board::place_beside(&frames, link.as_ref().map(|link| link.source));
            board.query.sources.push(qd_sql::visual::Source {
                id,
                alias,
                body: SourceBody::Table(table),
            });
            if let Some(link) = &link {
                board.query.joins.push(Join {
                    source: id,
                    kind: JoinKind::Inner,
                    on: Group::all(board::link_on(id, link)),
                });
            }
            board.boxes.insert(id, board::place(at.unwrap_or(beside)));
            uses = board::uses(&board.query);
            let mut frames = board.frames(&uses, dialect, |of| Look {
                loose: loose.contains(&of) || (of == id && link.is_none()),
                ..Look::default()
            });
            if at.is_none()
                && let Some(own) = frames.iter().position(|frame| frame.id == id)
            {
                let own = frames.remove(own);
                let free = board::free_place(&frames, own.area);
                board.boxes.insert(id, board::place(free));
                frames.push(Frame {
                    area: Area {
                        x: free.x,
                        y: free.y,
                        ..own.area
                    },
                    ..own
                });
            }
            let rows = board.query.fields.len();
            let height = board::result_height(rows, &BTreeMap::new(), 0);
            board.result = board::result_place(&frames, board.result, height);
            id
        });
        if let Some(id) = added {
            self.pick(Some(Picked::Box(id)), cx);
            self.show_box(id, cx);
        }
    }

    /// A short name no canvas of the statement has.
    fn free_alias(&self, table: &str) -> Option<String> {
        Some(next_alias(
            &self.whole().query,
            table,
            self.target.as_ref()?,
        ))
    }

    fn show_box(&mut self, id: SourceId, cx: &mut Context<Self>) {
        if let Some(frame) = self.frames.iter().find(|frame| frame.id == id) {
            self.show(frame.area, cx);
        }
    }

    // ---- The SQL pane ----

    pub fn toggle_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sql_open = !self.sql_open;
        if let Some(sql) = self.sql.clone().filter(|_| self.sql_open) {
            self.write_sql(sql, window, cx);
        }
        cx.notify();
    }

    fn copy_sql(&mut self, cx: &mut Context<Self>) {
        if let Some(sql) = &self.sql {
            cx.write_to_clipboard(ClipboardItem::new_string(sql.clone()));
            cx.emit(VisualEvent::Copied);
        }
    }

    /// What is being typed counts in what Open in Query Editor takes.
    pub fn settle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish(window, cx);
    }

    /// Open in Query Editor with places to fix: they show, the first one picked.
    pub fn show_problems(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish(window, cx);
        if self.all_problems.is_empty() {
            return;
        }
        self.sql_open = true;
        self.go_to(0, window, cx);
    }

    /// What has to be fixed, as the pane lists it.
    pub fn fixes(&self) -> Vec<String> {
        let Some(target) = &self.target else {
            return Vec::new();
        };
        let whole = self.whole().query;
        self.all_problems
            .iter()
            .map(|problem| {
                let query = board::query_at(&whole, &problem.at.path).unwrap_or(&whole);
                let line = words::line(query, problem, target);
                match words::inside(&whole, &problem.at.path) {
                    Some(path) => {
                        t!("visual.problem.inside", path = path, line = line).into_owned()
                    }
                    None => line,
                }
            })
            .collect()
    }

    /// A place of the list: the canvas goes there and picks it.
    fn go_to(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.finish(window, cx);
        let Some(problem) = self.all_problems.get(ix).cloned() else {
            return;
        };
        self.fix = Some(ix);
        cx.notify();
        // The canvas of the place: the subqueries its way down starts with.
        let path: Vec<SourceId> = problem
            .at
            .path
            .iter()
            .map_while(|step| match step {
                Step::Subquery(id) => Some(*id),
                Step::Exists(_) => None,
            })
            .collect();
        let deep = path.len();
        self.go_level(path, window, cx);
        if self.level() < deep {
            return;
        }
        if let Some(Step::Exists(at)) = problem.at.path.get(deep) {
            match at.owner {
                Owner::Filter => self.go_to_condition(Subject::Filter(at.path.clone()), window, cx),
                Owner::Join(id) => self.go_to_join(id, window, cx),
            }
            return;
        }
        match problem.at.spot {
            Spot::Source(id) => {
                self.pick(Some(Picked::Box(id)), cx);
                self.show_box(id, cx);
            }
            Spot::Join(id) => self.go_to_join(id, window, cx),
            Spot::Condition(at) => match at.owner {
                Owner::Join(id) => self.go_to_join(id, window, cx),
                Owner::Filter => self.go_to_condition(Subject::Filter(at.path), window, cx),
            },
            Spot::FieldFilter(row) => self.go_to_condition(Subject::RowFilter(row), window, cx),
            Spot::CountIf(row) => self.go_to_condition(Subject::CountIf(row), window, cx),
            Spot::Field(row) => {
                self.pick_cell(row, Cell::Name, cx);
                let area = Area {
                    y: self.row_y(row),
                    h: board::RESULT_ROW + board::RESULT_MESSAGE,
                    ..self.result_area()
                };
                self.show(area, cx);
            }
            Spot::Query | Spot::Limit | Spot::Offset => self.show(self.result_area(), cx),
        }
    }

    fn go_to_condition(&mut self, subject: Subject, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(area) = self.condition_area(&subject) {
            let area = Area {
                h: area.h + board::RESULT_MESSAGE,
                ..area
            };
            self.show(area, cx);
        }
        self.open_condition(subject, window, cx);
    }

    fn go_to_join(&mut self, id: SourceId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(wire) = self.wires.iter().find(|wire| wire.join == id) {
            let label = Area {
                x: wire.label.x - 40.,
                y: wire.label.y - 12.,
                w: 80.,
                h: 24.,
            };
            self.show(label, cx);
        }
        self.open_join(id, window, cx);
    }
}

async fn read_tables(
    metadata: &Metadata,
    names: Vec<Name>,
) -> Result<Vec<(Name, Option<Known>)>, qd_core::Error> {
    let mut tables = Vec::with_capacity(names.len());
    for name in names {
        let known = match metadata.details(&name.namespace, &name.table).await? {
            Some(details) => Some(Known {
                details,
                // Without them Add Table only misses some links.
                references: metadata
                    .references(&name.namespace, &name.table)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_default(),
            }),
            None => None,
        };
        tables.push((name, known));
    }
    Ok(tables)
}

/// A place seen from the canvas at the end of `steps`; `None` when it is not under it.
fn below(place: &Place, steps: &[Step]) -> Option<Place> {
    Some(Place {
        path: place.path.strip_prefix(steps)?.to_vec(),
        spot: place.spot.clone(),
    })
}

/// The tables of the canvas, each once, those of subqueries too.
fn tables_of(query: &Query) -> Vec<Name> {
    let mut names: Vec<Name> = Vec::new();
    query.each_query(&mut |query| {
        for source in &query.sources {
            if let SourceBody::Table(table) = &source.body {
                let name = Name::of(table);
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    });
    names
}

fn marks_of(details: &RelationDetails) -> Marks {
    let mut marks = Marks::default();
    for key in &details.keys {
        match key.kind {
            KeyKind::Primary => marks.primary.extend(key.columns.iter().cloned()),
            KeyKind::Foreign { .. } => marks.foreign.extend(key.columns.iter().cloned()),
            _ => {}
        }
    }
    marks
}

fn join_of(query: &Query, id: SourceId) -> Option<&Join> {
    query.joins.iter().find(|join| join.source == id)
}

fn join_mut(query: &mut Query, id: SourceId) -> Option<&mut Join> {
    query.joins.iter_mut().find(|join| join.source == id)
}

fn matches(item: &Condition, one: &ColumnRef, other: &ColumnRef) -> bool {
    matches!(
        item,
        Condition::Test {
            column,
            test: Test::Compare {
                op: Op::Eq,
                right: Operand::Column(right),
            },
        } if (column == one && right == other) || (column == other && right == one)
    )
}

/// A change of the condition box to what it edits.
fn apply(query: &mut Query, subject: &Subject, kind: JoinKind, on: Group) {
    match subject {
        Subject::Join(id) => {
            if let Some(join) = join_mut(query, *id) {
                join.kind = kind;
                join.on = on;
            }
        }
        Subject::Filter(path) => {
            if let (Some(item), Some(new)) = (
                board::condition_at_mut(&mut query.filter, path),
                on.items.into_iter().next(),
            ) {
                *item = new;
            }
        }
        Subject::RowFilter(ix) | Subject::CountIf(ix) => {
            let (Some(field), Some(Condition::Test { test, .. })) =
                (query.fields.get_mut(*ix), on.items.into_iter().next())
            else {
                return;
            };
            match subject {
                Subject::RowFilter(_) => field.filter = Some(test),
                _ => field.group = Grouping::CountIf(test),
            }
        }
    }
}

fn number_text(number: Option<u64>) -> String {
    number.map(|number| number.to_string()).unwrap_or_default()
}
