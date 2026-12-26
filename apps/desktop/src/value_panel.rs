//! The value panel: the whole value of the selected cell, beside the grid, as Text, JSON or Hex; a
//! row picked on its number, as JSON; a point of a collection picked on its number, read again from
//! the server, as its payload, and its vectors when asked; a document picked on its number, as a
//! tree or as JSON. Only the tree takes edits (`edit`); for a cell of an editable result it says how
//! to change it. What it shows is made ready off the UI thread (`crate::value_format`,
//! `crate::document_tree`); the last value stays until the next one is ready.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::table::TableState;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{
    Column, DocumentChange, DocumentStep, JsonForm, NodeClass, Point, PointId, Value, VectorInfo,
    path_name,
};
use qd_engine::ResultBuffer;
use rust_i18n::t;

use crate::document_tree::{self, Before, Line, Mark, Opened, PART, TreeRow};
use crate::documents_tab::DocumentsView;
use crate::edit::documents::changed_inside;
use crate::grid::{Number, ResultGrid};
use crate::highlight;
use crate::point_view;
use crate::result::count;
use crate::theme::{self, ICON_SM, TEXT, TEXT_SM, TEXT_XS, color, tokens};
use crate::ui;
use crate::ui::button::Look;
use crate::ui::menu::{Menu, MenuItem, MenuState};
use crate::ui::segmented::Segmented;
use crate::ui::toggle::Checkbox;
use crate::value_format::{self, Body, Kind, Look as Kinds, Off, View};

mod edit;

pub const WIDTH: f32 = 340.;
pub const MIN_WIDTH: f32 = 240.;
/// From this width Hex has 16 bytes a line.
pub const WIDE: f32 = 520.;
/// A value that takes longer to make ready shows the spinner.
const SPINNER_AFTER: Duration = Duration::from_millis(300);
const HEAD: f32 = 32.;
const TREE_ROW: f32 = 22.;
const TREE_STEP: f32 = 16.;
const TREE_MENU_ITEMS: usize = 9;
/// Rows deeper than this stand no further in, so that they still show in a narrow panel.
const TREE_STEPS: usize = 12;

/// The selected cell, as the panel takes it from the grid.
#[derive(Clone)]
pub struct Cell {
    pub table: EntityId,
    pub row: usize,
    pub number: Number,
    pub col: usize,
    pub column: SharedString,
    pub type_name: SharedString,
    pub value: Arc<Value>,
    /// The result can take an edit of this cell.
    pub editable: bool,
    /// The document has no key for the column: `value` is NULL then too.
    pub missing: bool,
}

impl Cell {
    fn is(&self, table: EntityId, row: (usize, Number), col: usize, value: &Value) -> bool {
        self.table == table
            && (self.row, self.number) == row
            && self.col == col
            && same(&self.value, value)
    }
}

/// The row picked on its number, as the panel takes it from the grid.
#[derive(Clone)]
pub struct Row {
    pub table: EntityId,
    pub row: usize,
    pub number: Number,
    pub columns: Arc<[Column]>,
    pub values: Arc<[Value]>,
}

impl Row {
    fn is(&self, table: EntityId, row: (usize, Number), values: &[Cow<'_, Value>]) -> bool {
        self.table == table
            && (self.row, self.number) == row
            && self.values.len() == values.len()
            && self.values.iter().zip(values).all(|(a, b)| same(a, b))
    }
}

/// A document picked on its number.
#[derive(Clone)]
pub struct DocumentPick {
    pub table: WeakEntity<TableState<ResultGrid>>,
    pub row: usize,
    pub number: Number,
    /// The same row as loaded or added.
    pub loaded: usize,
    /// The tab it is of: the branches opened stay open from one of its documents to the next.
    pub source: WeakEntity<DocumentsView>,
    /// Where the buffer has it.
    pub at: usize,
    /// Not held: the memory of a tab goes when the tab does.
    pub buffer: Weak<ResultBuffer>,
    /// The document has edits: it is alone in `buffer`, with them.
    pub edited: Option<EditedPick>,
    /// It is not saved yet, so all of it is new and none of it is marked.
    pub new: bool,
}

impl DocumentPick {
    /// The same document, whatever its edits.
    fn is(&self, other: &Self) -> bool {
        self.table == other.table && self.loaded == other.loaded
    }
}

#[derive(Clone)]
pub struct EditedPick {
    /// The documents as they were read, this one at the row beside them.
    pub read: (Weak<ResultBuffer>, usize),
    /// This one alone, as it was before another program changed it.
    pub before: Option<Weak<ResultBuffer>>,
    pub changes: Arc<[DocumentChange]>,
}

/// A row of a collection picked on its number: the point it shows.
#[derive(Clone, Debug, PartialEq)]
pub struct PointPick {
    pub table: EntityId,
    pub row: usize,
    pub id: PointId,
    /// The collection's vectors, for their distances.
    pub vectors: Arc<[VectorInfo]>,
}

/// What a dot of a graph has beside its payload: its nearest, the points that name it as near, and
/// where it stands among the groups.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphNote {
    /// The distance of the vector, as the scores are.
    pub measure: Option<SharedString>,
    pub nearest: Vec<NearRow>,
    /// Points that hold this one among their first entries; none for a point Add 10 similar
    /// brought.
    pub named_by: Option<NamedBy>,
    /// Add 10 similar or a placing is under way.
    pub busy: bool,
}

/// A row of a graph point's nearest: a click picks its dot.
#[derive(Clone, Debug, PartialEq)]
pub struct NearRow {
    pub dot: usize,
    pub text: SharedString,
    pub score: SharedString,
    pub ink: Hsla,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NamedBy {
    pub title: SharedString,
    pub text: SharedString,
}

/// A read of the point, for one of its tabs.
#[derive(Clone, Debug, PartialEq)]
enum Read {
    NotAsked,
    Waiting(Instant),
    Done,
    Gone,
    Failed(SharedString),
}

struct PointShown {
    pick: PointPick,
    vectors_tab: bool,
    payload_read: Read,
    payload: Option<(Arc<Point>, Body)>,
    vectors_read: Read,
    vectors: Option<Arc<Point>>,
    graph: Option<GraphNote>,
}

/// What the panel shows: a cell, a whole row, or a document.
#[derive(Clone)]
enum Picked {
    Cell(Cell),
    Row(Row),
    Document(DocumentPick),
}

impl Picked {
    fn null(&self) -> bool {
        matches!(self, Picked::Cell(cell) if matches!(*cell.value, Value::Null))
    }

    fn editable(&self) -> bool {
        matches!(self, Picked::Cell(cell) if cell.editable)
    }
}

fn numbered(number: Number) -> String {
    match number {
        Number::Row(at) => count(at + 1),
        Number::New(at) => format!("+{}", count(at + 1)),
    }
}

/// Equal, and floats by their bits: a NaN is the same NaN, so it is not made ready again on
/// each frame.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Float32(a), Value::Float32(b)) => a.to_bits() == b.to_bits(),
        (Value::Float64(a), Value::Float64(b)) => a.to_bits() == b.to_bits(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (a, b) => a == b,
    }
}

pub enum PanelEvent {
    Copied,
    CopiedPath,
    Close,
    /// Vectors of a point were asked for: the window reads them.
    Vectors(PointPick),
    /// A row of a graph point's nearest was clicked: its dot is picked.
    PickDot(PointPick, usize),
    /// Add 10 similar of a graph point (frame 2C).
    AddSimilar(PointPick),
}

/// What was made ready off the UI thread.
struct Ready {
    kinds: Kinds,
    view: View,
    body: Body,
    /// A row's JSON on one line, for Copy.
    json: Option<String>,
    tree: Option<Tree>,
}

/// A document's rows; none in JSON.
#[derive(Default)]
struct Tree {
    rows: Vec<TreeRow>,
    keys: usize,
    told: Vec<Told>,
}

/// An edited place that another program changed too, and what the pointer over it says.
type Told = (Vec<DocumentStep>, SharedString);

struct Shown {
    picked: Picked,
    kinds: Kinds,
    view: View,
    body: Body,
    json: Option<String>,
    /// Of a document: its rows, and how many keys it has.
    rows: Rc<Vec<TreeRow>>,
    keys: usize,
    told: Vec<Told>,
}

/// Where a menu opens; `Point` is a collection's here.
type Place = gpui_kit::Point<Pixels>;

/// The menu of a row of the tree.
struct TreeMenu {
    position: Place,
    state: Entity<MenuState>,
    row: TreeRow,
    /// A short value as the shell of the database writes it.
    typed: Option<SharedString>,
}

pub struct ValuePanel {
    editor: Entity<EditorState>,
    shown: Option<Shown>,
    /// A point, in place of a cell or a row.
    point: Option<PointShown>,
    /// What is being made ready, and since when.
    pending: Option<(Picked, Instant)>,
    /// The tab the user picked for each kind of value.
    picked: HashMap<Kind, View>,
    wrap: bool,
    per_line: usize,
    on_map: bool,
    opened: Opened,
    /// The tab `opened` is of.
    opened_in: Option<EntityId>,
    /// The row of the tree clicked or edited last.
    marked: Option<Vec<DocumentStep>>,
    /// It comes into view once the tree has it.
    marked_unseen: bool,
    tree_menu: Option<TreeMenu>,
    tree_scroll: UniformListScrollHandle,
    _copy: Option<Task<()>>,
    _work: Option<Task<()>>,
    _spinner: Option<Task<()>>,
}

impl EventEmitter<PanelEvent> for ValuePanel {}

impl ValuePanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .soft_wrap(true);
            editor.set_highlighter_factory(highlight::factory(), cx);
            editor
        });
        Self {
            editor,
            shown: None,
            point: None,
            pending: None,
            picked: HashMap::new(),
            wrap: true,
            per_line: 8,
            on_map: false,
            opened: Opened::new(),
            opened_in: None,
            marked: None,
            marked_unseen: false,
            tree_menu: None,
            tree_scroll: UniformListScrollHandle::new(),
            _copy: None,
            _work: None,
            _spinner: None,
        }
    }

    fn latest(&self) -> Option<&Picked> {
        match (&self.pending, &self.shown) {
            (Some((picked, _)), _) => Some(picked),
            (None, Some(shown)) => Some(&shown.picked),
            (None, None) => None,
        }
    }

    /// The cell shown, or being made ready, is this one with this value.
    pub fn follows(
        &self,
        table: EntityId,
        row: (usize, Number),
        col: usize,
        value: &Value,
    ) -> bool {
        matches!(self.latest(), Some(Picked::Cell(cell)) if cell.is(table, row, col, value))
    }

    /// The row shown, or being made ready, is this one with these values.
    pub fn follows_row(
        &self,
        table: EntityId,
        row: (usize, Number),
        values: &[Cow<'_, Value>],
    ) -> bool {
        matches!(self.latest(), Some(Picked::Row(shown)) if shown.is(table, row, values))
    }

    /// The document shown, or being made ready, is this one with the edits it has.
    pub fn follows_document(
        &self,
        table: EntityId,
        row: (usize, Number),
        buffer: &Arc<ResultBuffer>,
    ) -> bool {
        matches!(self.latest(), Some(Picked::Document(pick))
            if pick.table.entity_id() == table
                && (pick.row, pick.number) == row
                && std::ptr::eq(pick.buffer.as_ptr(), Arc::as_ptr(buffer)))
    }

    /// The point shown, or being read, is this one.
    pub fn follows_point(&self, table: EntityId, row: usize, id: &PointId) -> bool {
        self.point.as_ref().is_some_and(|shown| {
            shown.pick.table == table && shown.pick.row == row && shown.pick.id == *id
        })
    }

    /// The point shown, or being read.
    pub fn point(&self) -> Option<&PointPick> {
        self.point.as_ref().map(|shown| &shown.pick)
    }

    /// The page in front has dots, and no cell or row to pick.
    pub fn set_on_map(&mut self, on_map: bool, cx: &mut Context<Self>) {
        if self.on_map != on_map {
            self.on_map = on_map;
            cx.notify();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_none() && self.shown.is_none() && self.point.is_none()
    }

    pub fn cell(&self) -> Option<&Cell> {
        match &self.shown.as_ref()?.picked {
            Picked::Cell(cell) => Some(cell),
            Picked::Row(_) | Picked::Document(_) => None,
        }
    }

    /// The row shown as JSON, or the document, as the grid counts its rows.
    pub fn row(&self) -> Option<usize> {
        match &self.shown.as_ref()?.picked {
            Picked::Row(row) => Some(row.row),
            Picked::Document(pick) => Some(pick.row),
            Picked::Cell(_) => None,
        }
    }

    /// The rows of the tree of the document shown.
    pub fn tree(&self) -> &[TreeRow] {
        self.shown.as_ref().map_or(&[], |shown| &shown.rows)
    }

    pub fn view(&self) -> Option<View> {
        self.shown.as_ref().map(|shown| shown.view)
    }

    pub fn is_ready(&self) -> bool {
        self.pending.is_none()
    }

    pub fn per_line(&self) -> usize {
        self.per_line
    }

    pub fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.editor.focus_handle(cx).contains_focused(window, cx)
    }

    /// The text in the panel's editor.
    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }

    /// `None`: no cell is selected.
    pub fn show(&mut self, cell: Option<Cell>, window: &mut Window, cx: &mut Context<Self>) {
        self.point = None;
        match cell {
            None => {
                self.shown = None;
                self.pending = None;
                self._work = None;
                self._spinner = None;
                cx.notify();
            }
            Some(cell) => self.prepare(Picked::Cell(cell), window, cx),
        }
    }

    pub fn show_row(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        self.point = None;
        self.prepare(Picked::Row(row), window, cx);
    }

    pub fn show_document(
        &mut self,
        pick: DocumentPick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.point = None;
        self.tree_menu = None;
        let before = match self.latest() {
            Some(Picked::Document(before)) => Some(before),
            _ => None,
        };
        // Only its edits are others: the user stays where they are in it.
        let same = before.is_some_and(|before| before.is(&pick));
        if !same {
            self.marked = None;
            for shown in self.opened.values_mut() {
                *shown = PART;
            }
        }
        let source = Some(pick.source.entity_id());
        if self.opened_in != source {
            self.opened_in = source;
            self.opened.clear();
            self.tree_scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        self.open_to_editor(&pick, cx);
        let new_key = pick
            .table
            .update(cx, |table, _| table.delegate_mut().take_new_key());
        if let Some(at) = new_key.ok().flatten() {
            self.marked = Some(at);
            self.marked_unseen = true;
        }
        self.prepare(Picked::Document(pick), window, cx);
    }

    /// A click on a row of the tree: a branch opens or closes, and the end of a part brings the
    /// next one. A second click on a value edits it.
    fn press_row(
        &mut self,
        row: &TreeRow,
        clicks: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.leave_editor(window, cx) {
            return;
        }
        self.focus_grid(window, cx);
        match row.line {
            Line::More { .. } => {
                *self.opened.entry(row.path.clone()).or_insert(PART) += PART;
            }
            Line::Value { open, .. } => {
                // The rows may have moved between the two clicks.
                let again = self.marked.as_ref().is_some_and(|at| row.is_at(at));
                self.marked = Some(row.steps());
                if !row.is_branch() {
                    if clicks == 2 && again {
                        self.edit_row(row, window, cx);
                    }
                    cx.notify();
                    return;
                }
                if open {
                    self.opened.remove(&row.path);
                } else {
                    self.opened.insert(row.path.clone(), PART);
                }
            }
        }
        self.prepare_again(window, cx);
    }

    /// Other branches are open. A document that got an edit just now comes from the window, with it.
    fn prepare_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let there = |picked: &&Picked| match picked {
            Picked::Document(pick) => pick.buffer.strong_count() > 0,
            Picked::Cell(_) | Picked::Row(_) => true,
        };
        if let Some(picked) = self.latest().filter(there).cloned() {
            self.prepare(picked, window, cx);
        }
        cx.notify();
    }

    fn open_tree_menu(
        &mut self,
        row: TreeRow,
        position: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(row.line, Line::More { .. }) {
            return;
        }
        self.marked = Some(row.steps());
        let state = ui::menu::open(TREE_MENU_ITEMS, None, window, cx);
        let typed = self.document_of(row.mark).filter(|_| row.is_short());
        let typed = typed.and_then(|(buffer, at)| buffer.typed_node(at, &row.at));
        self.tree_menu = Some(TreeMenu {
            position,
            state,
            row,
            typed: typed.map(Into::into),
        });
        cx.notify();
    }

    fn close_tree_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.tree_menu.take() {
            ui::menu::restore_focus(&menu.state, window, cx);
            cx.notify();
        }
    }

    fn document_pick(&self) -> Option<&DocumentPick> {
        match &self.shown.as_ref()?.picked {
            Picked::Document(pick) => Some(pick),
            Picked::Cell(_) | Picked::Row(_) => None,
        }
    }

    /// The document that has the rows of this mark, and its place in the buffer, while its tab
    /// still has it: a key removed is in the one that was read.
    fn document_of(&self, mark: Mark) -> Option<(Arc<ResultBuffer>, usize)> {
        let pick = self.document_pick()?;
        match &pick.edited {
            Some(EditedPick { read, .. }) if mark == Mark::Removed => {
                Some((read.0.upgrade()?, read.1))
            }
            _ => Some((pick.buffer.upgrade()?, pick.at)),
        }
    }

    /// Copy Value of a row of the tree: the whole value, as its cell copies.
    fn copy_node(&mut self, mark: Mark, at: Vec<usize>, cx: &mut Context<Self>) {
        self.copy_document(
            mark,
            move |buffer, row| value_format::copied(&buffer.node(row, &at)?, View::Text),
            cx,
        );
    }

    /// Copy for the shell of the database.
    fn copy_typed(&mut self, mark: Mark, at: Vec<usize>, cx: &mut Context<Self>) {
        self.copy_document(mark, move |buffer, row| buffer.typed_node(row, &at), cx);
    }

    fn copy_path(&mut self, path: &[String], cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(path_name(path)));
        cx.emit(PanelEvent::CopiedPath);
    }

    /// Off the UI thread: a document can take 16 MB.
    fn copy_document(
        &mut self,
        mark: Mark,
        text: impl FnOnce(&ResultBuffer, usize) -> Option<String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some((buffer, row)) = self.document_of(mark) else {
            return;
        };
        let text = cx
            .background_executor()
            .spawn(async move { text(&buffer, row) });
        self._copy = Some(cx.spawn(async move |this, cx| {
            let text = text.await;
            let _ = this.update(cx, |_, cx| {
                if let Some(text) = text {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    cx.emit(PanelEvent::Copied);
                }
            });
        }));
    }

    /// A point picked: its payload is read, and shown when it comes.
    pub fn show_point(&mut self, pick: PointPick, cx: &mut Context<Self>) {
        self.shown = None;
        self.pending = None;
        self._work = None;
        self.point = Some(PointShown {
            pick,
            vectors_tab: false,
            payload_read: Read::Waiting(Instant::now()),
            payload: None,
            vectors_read: Read::NotAsked,
            vectors: None,
            graph: None,
        });
        self.spin(cx);
        cx.notify();
    }

    /// What the graph says of the point shown, as the window sees it on each frame.
    pub fn set_graph_note(&mut self, note: Option<GraphNote>, cx: &mut Context<Self>) {
        if let Some(shown) = &mut self.point
            && shown.graph != note
        {
            shown.graph = note;
            cx.notify();
        }
    }

    pub fn graph_note(&self) -> Option<&GraphNote> {
        self.point.as_ref()?.graph.as_ref()
    }

    /// The spinner shows once a wait is longer than [`SPINNER_AFTER`].
    fn spin(&mut self, cx: &mut Context<Self>) {
        self._spinner = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SPINNER_AFTER).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        }));
    }

    /// A read of `pick` ended. The answer for a point no longer shown is dropped.
    pub fn point_came(
        &mut self,
        pick: &PointPick,
        with_vectors: bool,
        read: Result<Option<Point>, SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let per_line = self.per_line;
        let Some(shown) = self.point.as_mut().filter(|shown| shown.pick == *pick) else {
            return;
        };
        let state = match &read {
            Ok(Some(_)) => Read::Done,
            Ok(None) => Read::Gone,
            Err(reason) => Read::Failed(reason.clone()),
        };
        if with_vectors {
            shown.vectors_read = state;
            shown.vectors = read.ok().flatten().map(Arc::new);
            cx.notify();
            return;
        }
        let Ok(Some(point)) = read else {
            shown.payload_read = state;
            cx.notify();
            return;
        };
        let point = Arc::new(point);
        let work = cx.background_executor().spawn({
            let payload = Value::Json(point.payload.clone());
            async move { value_format::body(&payload, View::Json, per_line) }
        });
        let pick = pick.clone();
        self._work = Some(cx.spawn_in(window, async move |this, cx| {
            let body = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.payload_ready(&pick, point, body, window, cx)
            });
        }));
    }

    fn payload_ready(
        &mut self,
        pick: &PointPick,
        point: Arc<Point>,
        body: Body,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let wraps = self.wrap;
        let Some(shown) = self.point.as_mut().filter(|shown| shown.pick == *pick) else {
            return;
        };
        let text = body.text.clone();
        shown.payload_read = Read::Done;
        shown.payload = Some((point, body));
        self.editor.update(cx, |editor, cx| {
            editor.set_highlighter(highlight::JSON, cx);
            editor.set_soft_wrap(wraps, window, cx);
            editor.set_value(text, window, cx);
        });
        cx.notify();
    }

    /// Payload or Vectors: the vectors are read the first time they are asked for, and again
    /// after a read that failed.
    pub fn choose_point_tab(&mut self, vectors: bool, cx: &mut Context<Self>) {
        let Some(shown) = &mut self.point else {
            return;
        };
        shown.vectors_tab = vectors;
        if vectors && matches!(shown.vectors_read, Read::NotAsked | Read::Failed(_)) {
            shown.vectors_read = Read::Waiting(Instant::now());
            cx.emit(PanelEvent::Vectors(shown.pick.clone()));
            self.spin(cx);
        }
        cx.notify();
    }

    pub fn set_editable(&mut self, editable: bool, cx: &mut Context<Self>) {
        if let Some(Shown {
            picked: Picked::Cell(cell),
            ..
        }) = &mut self.shown
            && cell.editable != editable
        {
            cell.editable = editable;
            cx.notify();
        }
        if let Some((Picked::Cell(cell), _)) = &mut self.pending {
            cell.editable = editable;
        }
    }

    /// Hex has 8 bytes a line, 16 from [`WIDE`].
    pub fn set_width(&mut self, width: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        let per_line = if width >= px(WIDE) { 16 } else { 8 };
        if per_line == self.per_line {
            return;
        }
        self.per_line = per_line;
        let again = match (&self.pending, &self.shown) {
            (Some((picked, _)), _) => Some(picked.clone()),
            (None, Some(shown)) if shown.view == View::Hex => Some(shown.picked.clone()),
            _ => None,
        };
        if let Some(picked) = again {
            self.prepare(picked, window, cx);
        }
    }

    pub fn choose(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shown) = &self.shown else {
            return;
        };
        if view == shown.view || !shown.kinds.allows(view) {
            return;
        }
        let (kind, picked) = (shown.kinds.kind, shown.picked.clone());
        if !self.leave_editor(window, cx) {
            return;
        }
        self.picked.insert(kind, view);
        self.prepare(picked, window, cx);
    }

    pub fn toggle_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wrap = !self.wrap;
        let wraps = self.wrap && self.view() != Some(View::Hex);
        self.editor
            .update(cx, |editor, cx| editor.set_soft_wrap(wraps, window, cx));
        cx.notify();
    }

    /// The whole value as the tab shows it; a row with every level of its JSON.
    pub fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(point) = &self.point {
            let text = if point.vectors_tab {
                point.vectors.as_deref().and_then(point_view::copied)
            } else {
                point
                    .payload
                    .as_ref()
                    .map(|(point, _)| value_format::row_copied(&point.payload))
            };
            if let Some(text) = text {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                cx.emit(PanelEvent::Copied);
            }
            return;
        }
        let Some(shown) = &self.shown else {
            return;
        };
        let text = match (&shown.picked, &shown.json) {
            (Picked::Document(_), _) => {
                let json = |buffer: &ResultBuffer, row| buffer.json(row, JsonForm::Indented);
                return self.copy_document(Mark::Same, json, cx);
            }
            (Picked::Row(_), Some(json)) => Some(value_format::row_copied(json)),
            (Picked::Cell(cell), _) => value_format::copied(&cell.value, shown.view),
            (Picked::Row(_), None) => None,
        };
        if let Some(text) = text {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            cx.emit(PanelEvent::Copied);
        }
    }

    fn prepare(&mut self, picked: Picked, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = self.picked.clone();
        let per_line = self.per_line;
        let work = match &picked {
            Picked::Cell(cell) => {
                let value = cell.value.clone();
                let type_name = cell.type_name.clone();
                cx.background_executor().spawn(async move {
                    let kinds = Kinds::of(&value, &type_name);
                    let view = kinds.view(chosen.get(&kinds.kind).copied());
                    let body = value_format::body(&value, view, per_line);
                    Some(Ready {
                        kinds,
                        view,
                        body,
                        json: None,
                        tree: None,
                    })
                })
            }
            Picked::Row(row) => {
                let row = row.clone();
                cx.background_executor().spawn(async move {
                    let json = value_format::row_json(&row.columns, &row.values);
                    let kinds = Kinds::row(json.len());
                    let body = value_format::row_body(&json);
                    Some(Ready {
                        kinds,
                        view: View::Json,
                        body,
                        json: Some(json),
                        tree: None,
                    })
                })
            }
            Picked::Document(pick) => {
                let (buffer, at) = (pick.buffer.clone(), pick.at);
                let edited = pick.edited.clone().filter(|_| !pick.new);
                let new = pick.new;
                let opened = self.opened.clone();
                cx.background_executor().spawn(async move {
                    let buffer = buffer.upgrade()?;
                    let kinds = Kinds::document(buffer.document(at)?.0.len());
                    let view = kinds.view(chosen.get(&kinds.kind).copied());
                    let nodes = |branch: &[usize], range: Range<usize>| {
                        buffer.nodes(at, branch, range).unwrap_or_default()
                    };
                    let (tree, body) = match view {
                        View::Tree => {
                            let first = edited.as_ref().and_then(|it| it.before.clone());
                            let edited = edited.and_then(|it| {
                                let (read, row) = it.read;
                                Some(((read.upgrade()?, row), it.changes))
                            });
                            let read = edited.as_ref().map(|(read, _)| read);
                            let was = |branch: &[usize], range: Range<usize>| {
                                let was =
                                    read.and_then(|(read, row)| read.nodes(*row, branch, range));
                                was.unwrap_or_default()
                            };
                            let same = |was: &[usize], now: &[usize]| {
                                let was = read.and_then(|(read, row)| read.typed_node(*row, was));
                                was == buffer.typed_node(at, now)
                            };
                            let before = edited.as_ref().map(|(_, changes)| Before {
                                nodes: &was,
                                same: &same,
                                changes,
                            });
                            let (mut rows, keys) = document_tree::rows(nodes, &opened, before);
                            if new {
                                let made = |row: &&mut TreeRow| buffer.is_made_id(&row.steps());
                                if let Some(id) = rows.iter_mut().find(made) {
                                    id.leave_out(t!("edit.unset_auto").into());
                                }
                            }
                            let mut told = Vec::new();
                            if let Some(first) = first.and_then(|first| first.upgrade())
                                && let Some(((read, row), changes)) = &edited
                            {
                                let (first, read) = ((&*first, 0), (&**read, *row));
                                for DocumentChange { at: place, .. } in changes.iter() {
                                    let text = changed_inside(first, read, (&buffer, at), place);
                                    told.extend(text.map(|text| (place.clone(), text)));
                                }
                            }
                            (Tree { rows, keys, told }, value_format::cut(""))
                        }
                        _ => {
                            let json = buffer.json(at, JsonForm::Indented)?;
                            let tree = Tree {
                                keys: nodes(&[], 0..0).total,
                                ..Tree::default()
                            };
                            (tree, value_format::cut(&json))
                        }
                    };
                    Some(Ready {
                        kinds,
                        view,
                        body,
                        json: None,
                        tree: Some(tree),
                    })
                })
            }
        };
        self.pending = Some((picked, Instant::now()));
        self._work = Some(cx.spawn_in(window, async move |this, cx| {
            let ready = work.await;
            let _ = this.update_in(cx, |this, window, cx| match ready {
                Some(ready) => this.ready(ready, window, cx),
                // The tab of the document closed on the way.
                None => this.show(None, window, cx),
            });
        }));
        self._spinner = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SPINNER_AFTER).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        }));
    }

    fn ready(&mut self, ready: Ready, window: &mut Window, cx: &mut Context<Self>) {
        let Ready {
            kinds,
            view,
            body,
            json,
            tree,
        } = ready;
        let Some((picked, _)) = self.pending.take() else {
            return;
        };
        self._spinner = None;
        let language = match view {
            View::Text | View::Tree => "",
            View::Json => highlight::JSON,
            View::Hex => highlight::HEX,
        };
        let wraps = self.wrap && view != View::Hex;
        let text = body.text.clone();
        self.editor.update(cx, |editor, cx| {
            editor.set_highlighter(language, cx);
            editor.set_soft_wrap(wraps, window, cx);
            editor.set_value(text, window, cx);
        });
        let Tree { rows, keys, told } = tree.unwrap_or_default();
        self.shown = Some(Shown {
            picked,
            kinds,
            view,
            body,
            json,
            rows: Rc::new(rows),
            keys,
            told,
        });
        if std::mem::take(&mut self.marked_unseen) {
            self.show_marked();
        }
        cx.notify();
    }

    fn waiting(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|(_, since)| since.elapsed() >= SPINNER_AFTER)
    }

    /// The same document is on its way in the same form, with other edits or branches: the one
    /// shown stays, and with it the editor in its tree.
    fn is_refreshing(&self, shown: &Shown) -> bool {
        let coming = self.pending.as_ref().map(|(picked, _)| picked);
        let chosen = self.picked.get(&shown.kinds.kind).copied();
        match (&shown.picked, coming) {
            (Picked::Document(shown), Some(Picked::Document(coming))) if shown.is(coming) => {}
            _ => return false,
        }
        shown.view == shown.kinds.view(chosen)
    }

    fn head(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let close: SharedString = t!("value.close").into();
        let (name, detail): (SharedString, Option<SharedString>) = match &self.shown {
            _ if let Some(point) = &self.point => {
                let name = t!("point.title", id = point.pick.id.to_string()).into();
                let detail = point
                    .payload
                    .as_ref()
                    .map_or_else(String::new, |(point, _)| {
                        let keys = match point.keys {
                            1 => t!("point.key_one").into_owned(),
                            n => t!("point.keys", count = count(n)).into_owned(),
                        };
                        format!("{keys} · {}", value_format::size_text(point.payload.len()))
                    });
                (name, Some(detail.into()))
            }
            Some(shown) => {
                let mut parts = Vec::new();
                let name = match &shown.picked {
                    Picked::Cell(cell) => {
                        if !cell.type_name.is_empty() {
                            parts.push(cell.type_name.to_string());
                        }
                        parts.push(t!("value.row", row = numbered(cell.number)).into_owned());
                        cell.column.clone()
                    }
                    Picked::Row(row) => {
                        parts.push(match row.columns.len() {
                            1 => t!("value.column_one").into_owned(),
                            n => t!("value.columns", count = count(n)).into_owned(),
                        });
                        t!("value.row_title", row = numbered(row.number)).into()
                    }
                    Picked::Document(pick) => {
                        let edited = pick.edited.as_ref().filter(|_| !pick.new);
                        parts.push(match (edited, shown.keys) {
                            (Some(edited), _) => edit::changes_text(edited.changes.len()),
                            (None, 1) => t!("point.key_one").into_owned(),
                            (None, n) => t!("point.keys", count = count(n)).into_owned(),
                        });
                        t!("value.row_title", row = numbered(pick.number)).into()
                    }
                };
                let edited =
                    matches!(&shown.picked, Picked::Document(pick) if pick.edited.is_some());
                if let Some(size) = shown.kinds.size.filter(|_| !edited) {
                    parts.push(value_format::size_text(size));
                }
                (name, Some(parts.join(" · ").into()))
            }
            None => (t!("value.title").into(), None),
        };
        let label: SharedString = match &detail {
            Some(detail) => format!("{name} {detail}").into(),
            None => name.clone(),
        };
        h_flex()
            .id("value-head")
            .h(px(HEAD))
            .flex_none()
            .pl(px(10.))
            .pr(px(6.))
            .gap(px(8.))
            .bg(color(tokens.panel))
            .border_b_1()
            .border_color(color(tokens.line))
            .text_size(px(TEXT_SM))
            .text_color(color(tokens.fg2))
            .whitespace_nowrap()
            .test_support()
            .aria_label(label)
            .child(
                div()
                    .min_w_0()
                    .flex_shrink_0()
                    .max_w(relative(0.6))
                    .truncate()
                    .when(detail.is_some(), |name| {
                        name.text_size(px(TEXT))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color(tokens.fg))
                    })
                    .when(detail.is_none(), |name| {
                        name.font_weight(FontWeight::MEDIUM)
                    })
                    .child(name),
            )
            .map(|head| match detail {
                Some(detail) => head.child(div().min_w_0().flex_1().truncate().child(detail)),
                None => head.child(div().flex_1()),
            })
            .child(ui::tooltip::around(
                "value-close-tip",
                ui::button::icon_button("value-close", IconName::X, ICON_SM, close.clone())
                    .ghost()
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PanelEvent::Close))),
                ui::tooltip::Tooltip::new("value-close-tooltip", close),
            ))
    }

    fn tools(&self, shown: &Shown, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let null = shown.picked.null();
        let document = matches!(shown.picked, Picked::Document(_));
        let views: &[View] = match document {
            true => &[View::Tree, View::Json],
            false => &View::ALL,
        };
        let selected = views
            .iter()
            .position(|view| *view == shown.view)
            .unwrap_or(0);
        let choose = ui::listen_with(cx, move |this: &mut Self, ix: usize, window, cx| {
            this.choose(views[ix], window, cx)
        });
        let off = |view: View| -> Option<SharedString> {
            let why = match view {
                View::Text => shown.kinds.text,
                View::Json => shown.kinds.json,
                View::Hex => shown.kinds.hex,
                View::Tree => return None,
            };
            why.err().map(|off| match off {
                Off::NotJson => t!("value.not_json").into(),
                Off::TooLarge(size) => {
                    t!("value.too_large", size = value_format::size_text(size)).into()
                }
                Off::NotBinary => t!("value.not_binary").into(),
                Off::Row => t!("value.row_json").into(),
            })
        };
        let empty_text = shown.kinds.size == Some(0) && shown.view == View::Text;
        let wraps = !matches!(shown.view, View::Hex | View::Tree);
        h_flex()
            .id("value-tools")
            .flex_none()
            .px(px(10.))
            .py(px(6.))
            .gap(px(8.))
            .border_b_1()
            .border_color(color(tokens.grid))
            .text_size(px(TEXT_SM))
            .text_color(color(tokens.fg2))
            .child({
                let views = Segmented::new("value-views", selected, tokens.bg, choose);
                match document {
                    true => views
                        .choice("value-view-tree", t!("value.tree"))
                        .choice("value-view-json", t!("value.json")),
                    false => views
                        .choice_off("value-view-text", t!("value.text"), off(View::Text))
                        .choice_off("value-view-json", t!("value.json"), off(View::Json))
                        .choice_off("value-view-hex", t!("value.hex"), off(View::Hex)),
                }
            })
            .child(div().flex_1())
            .when(wraps && !null && !empty_text, |tools| {
                tools.child(Checkbox::new(
                    "value-wrap",
                    t!("value.wrap"),
                    self.wrap,
                    tokens.bg,
                    ui::listen(cx, |this: &mut Self, window, cx| {
                        this.toggle_wrap(window, cx)
                    }),
                ))
            })
    }

    fn content(&self, shown: &Shown, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        if self.waiting() && !self.is_refreshing(shown) {
            return ui::empty::waiting("value-waiting", t!("value.preparing"), cx)
                .into_any_element();
        }
        let note = |id: &'static str, word: SharedString, hint: SharedString| {
            v_flex()
                .id(id)
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .gap(px(4.))
                .px(px(16.))
                .text_size(px(TEXT_SM))
                .text_color(color(tokens.fg2))
                .test_support()
                .aria_label(SharedString::from(format!("{word}\n{hint}")))
                .child(
                    div()
                        .italic()
                        .text_size(px(TEXT))
                        .text_color(color(tokens.fg2))
                        .child(word),
                )
                .child(div().text_center().child(hint))
                .into_any_element()
        };
        if let Picked::Cell(cell) = &shown.picked
            && cell.missing
        {
            let hint = t!("documents.missing", key = cell.column);
            return note("value-missing", "—".into(), hint.into());
        }
        if shown.picked.null() {
            return note("value-null", "NULL".into(), t!("value.null_hint").into());
        }
        if shown.view == View::Tree {
            return self.tree_rows(shown, window, cx);
        }
        if shown.kinds.size == Some(0) && shown.view == View::Text {
            return note(
                "value-empty-text",
                t!("value.empty").into(),
                t!("value.empty_hint").into(),
            );
        }
        let size = theme::code_text_sm(cx);
        div()
            .id("value-body")
            .flex_1()
            .min_h_0()
            .test_support()
            .child(
                Editor::new(&self.editor)
                    .appearance(false)
                    .readonly(true)
                    .h_full()
                    .font_family(theme::code_font(cx))
                    .text_size(px(size))
                    .line_height(px(size + 6.)),
            )
            .into_any_element()
    }

    fn tree_rows(&self, shown: &Shown, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let rows = shown.rows.clone();
        let editor = self.editor_place(cx);
        let count = rows.len() + editor.as_ref().is_some_and(|editor| editor.own_row) as usize;
        if let Some(editor) = &editor {
            self.show_editor(editor, window, cx);
        }
        div()
            .id("document-tree")
            .test_support()
            .relative()
            .flex_1()
            .min_h_0()
            .py(px(4.))
            .font_family(theme::code_font(cx))
            .font_features(FontFeatures::disable_ligatures())
            .text_size(px(theme::code_text_sm(cx)))
            .child(
                uniform_list(
                    "document-rows",
                    count,
                    cx.processor(move |this, range: Range<usize>, _, cx| {
                        let row = |ix| match &editor {
                            Some(editor) if editor.ix == ix => {
                                let row = rows.get(ix).filter(|_| !editor.own_row);
                                Some(this.editor_row(editor, row, cx))
                            }
                            Some(editor) if editor.own_row && ix > editor.ix => {
                                Some(this.tree_row(ix - 1, rows.get(ix - 1)?, cx))
                            }
                            _ => Some(this.tree_row(ix, rows.get(ix)?, cx)),
                        };
                        range.filter_map(row).collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.tree_scroll)
                .size_full(),
            )
            .vertical_scrollbar(&self.tree_scroll)
            .into_any_element()
    }

    /// The key, the value on one line and its type; an open branch only its type.
    fn tree_row(&self, ix: usize, row: &TreeRow, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let marked = matches!(row.line, Line::Value { .. })
            && self.marked.as_ref().is_some_and(|at| row.is_at(at));
        let hover = color(tokens.hover);
        let clicked = row.clone();
        let base = h_flex()
            .id(("document-row", ix))
            .test_support()
            .w_full()
            .h(px(TREE_ROW))
            .gap(px(6.))
            .pl(edit::indent(row.depth()))
            .pr(px(10.))
            .whitespace_nowrap()
            .relative()
            .map(|this| match (marked, row.mark) {
                (true, _) => this.bg(color(tokens.sel_strong)),
                (false, Mark::Changed | Mark::Added) => this.bg(color(tokens.edit)),
                (false, _) => this.hover(move |style| style.bg(hover)),
            })
            .children(edit::mark_bar(row.mark, cx))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.press_row(&clicked, event.click_count(), window, cx);
            }));
        let label = SharedString::from(row.label());
        let Line::Value {
            class, text, open, ..
        } = &row.line
        else {
            return base
                .aria_label(label.clone())
                .cursor_pointer()
                .child(div().flex_none().w(px(ICON_SM)))
                .child(div().text_color(color(tokens.accent)).child(label))
                .into_any_element();
        };
        let (class, open) = (*class, *open);
        let branch = row.is_branch();
        let removed = row.mark == Mark::Removed;
        let text_color = match class {
            _ if removed => tokens.fg2,
            NodeClass::Text => tokens.str,
            NodeClass::Number => tokens.num,
            NodeClass::Null | NodeClass::Object | NodeClass::Array => tokens.fg2,
            NodeClass::Other => tokens.fg,
        };
        let value = (!open).then(|| SharedString::from(text.clone()));
        let pressed = row.clone();
        let mut told = self.shown.iter().flat_map(|shown| &shown.told);
        let told = told.find(|(at, _)| row.mark != Mark::Same && row.is_at(at));
        base.aria_label(label)
            .when_some(told.map(|(_, text)| text.clone()), |this, text| {
                this.tooltip(ui::tooltip::Tooltip::new("changed-tip", text).build())
            })
            .when(branch, |this| this.aria_expanded(open).cursor_pointer())
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    this.open_tree_menu(pressed.clone(), event.position, window, cx);
                }),
            )
            .child(div().flex_none().w(px(ICON_SM)).when(branch, |this| {
                let icon = match open {
                    true => IconName::ChevronDown,
                    false => IconName::ChevronRight,
                };
                this.child(
                    Icon::new(icon)
                        .size(px(ICON_SM))
                        .text_color(color(tokens.fg2)),
                )
            }))
            .child(
                div()
                    .flex_shrink_0()
                    .max_w(relative(0.6))
                    .truncate()
                    .text_color(color(if removed { tokens.fg2 } else { tokens.kw }))
                    .when(removed, |this| this.line_through())
                    .child(row.name().to_owned()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(color(text_color))
                    .when(class == NodeClass::Null, |this| this.italic())
                    .when(removed, |this| this.line_through())
                    .children(value),
            )
            .child(
                div()
                    .flex_none()
                    .pl(px(4.))
                    .text_size(px(TEXT_XS))
                    .text_color(color(tokens.fg2))
                    .child(row.kind()),
            )
            .into_any_element()
    }

    /// What an edit can make of the value, Show as Column, for a key inside an object, and the
    /// copies of its value and its path.
    fn tree_menu(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let TreeMenu {
            position,
            state,
            row,
            typed,
        } = self.tree_menu.as_ref()?;
        let source = self.document_pick()?.source.clone();
        let view = source.upgrade()?;
        let view = view.read(cx);
        let column = row.column();
        let off = match &column {
            None => Some(t!("value.no_column")),
            Some(key) => view.has_column(key, cx).then(|| t!("value.is_column")),
        };
        let name = path_name(column.as_deref().unwrap_or(&row.path));
        let show = MenuItem::new("menu-show-column", t!("value.show_column", key = name));
        let show = match (off, column) {
            (None, Some(key)) => show.on_choose(ui::listen(cx, move |_: &mut Self, _, cx| {
                let _ = source.update(cx, |view, cx| view.add_column(key.clone(), cx));
            })),
            (why, _) => show.disabled(true).detail(why.unwrap_or_default()),
        };
        let (mark, typed_at) = (row.mark, row.at.clone());
        let label = t!("result.copy_for", shell = view.notation());
        let mut copy_typed = MenuItem::new("menu-copy-notation", label)
            .on_choose(ui::listen(cx, move |this: &mut Self, _, cx| {
                this.copy_typed(mark, typed_at.clone(), cx)
            }));
        if let Some(typed) = typed {
            copy_typed = copy_typed.trail(typed.clone());
        }
        let null = matches!(
            row.line,
            Line::Value {
                class: NodeClass::Null,
                ..
            }
        );
        let (at, path) = (row.at.clone(), row.path.clone());
        let close = ui::listen(cx, |this: &mut Self, window, cx| {
            this.close_tree_menu(window, cx)
        });
        let menu = Menu::new("document-menu", state, 300., close)
            .items(self.edit_items(row, cx))
            .item(show.rule_before(true))
            .item(
                MenuItem::new("menu-copy-value", t!("value.copy_value"))
                    .icon(IconName::Copy)
                    .rule_before(true)
                    .disabled(null)
                    .on_choose(ui::listen(cx, move |this: &mut Self, _, cx| {
                        this.copy_node(mark, at.clone(), cx)
                    })),
            )
            .item(copy_typed)
            .item(
                MenuItem::new("menu-copy-path", t!("value.copy_path"))
                    .on_choose(ui::listen(cx, move |this: &mut Self, _, cx| {
                        this.copy_path(&path, cx)
                    })),
            );
        Some(ui::menu::at(*position, menu))
    }

    fn foot(&self, shown: &Shown, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let null = shown.picked.null();
        let empty_text = shown.kinds.size == Some(0) && shown.view == View::Text;
        let counted: Option<SharedString> = (!null && !empty_text).then(|| {
            let n = shown.body.count;
            match (shown.view, n) {
                (View::Tree, _) => t!("value.copy_json_note").into(),
                (View::Hex, 1) => t!("value.byte_one").into(),
                (View::Hex, n) => t!("value.bytes", count = count(n)).into(),
                (_, 1) => t!("value.line_one").into(),
                (_, n) => t!("value.lines", count = count(n)).into(),
            }
        });
        let copy = ui::button::off(
            ui::button::small_button(
                "value-copy",
                Some(IconName::Copy),
                t!("value.copy"),
                Look::Plain,
                tokens.panel,
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
            null,
        );
        h_flex()
            .id("value-foot")
            .h(px(HEAD))
            .flex_none()
            .px(px(10.))
            .gap(px(8.))
            .bg(color(tokens.panel))
            .border_t_1()
            .border_color(color(tokens.line))
            .text_size(px(TEXT_SM))
            .text_color(color(tokens.fg2))
            .whitespace_nowrap()
            .children(counted.map(|counted| {
                div()
                    .id("value-count")
                    .test_support()
                    .aria_label(counted.clone())
                    .min_w_0()
                    .truncate()
                    .child(counted)
            }))
            .child(div().flex_1())
            .child(copy.flex_none())
    }

    fn point_tools(&self, point: &PointShown, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let choose = ui::listen_with(cx, |this: &mut Self, ix: usize, _, cx| {
            this.choose_point_tab(ix == 1, cx)
        });
        let wrap = !point.vectors_tab && point.payload.is_some();
        h_flex()
            .id("value-tools")
            .flex_none()
            .px(px(10.))
            .py(px(6.))
            .gap(px(8.))
            .border_b_1()
            .border_color(color(tokens.grid))
            .text_size(px(TEXT_SM))
            .text_color(color(tokens.fg2))
            .child(
                Segmented::new("point-views", point.vectors_tab as usize, tokens.bg, choose)
                    .choice("point-view-payload", t!("point.payload"))
                    .choice("point-view-vectors", t!("point.vectors")),
            )
            .child(div().flex_1())
            .when(wrap, |tools| {
                tools.child(Checkbox::new(
                    "value-wrap",
                    t!("value.wrap"),
                    self.wrap,
                    tokens.bg,
                    ui::listen(cx, |this: &mut Self, window, cx| {
                        this.toggle_wrap(window, cx)
                    }),
                ))
            })
    }

    fn point_content(&self, point: &PointShown, cx: &mut Context<Self>) -> AnyElement {
        let read = if point.vectors_tab {
            &point.vectors_read
        } else {
            &point.payload_read
        };
        match read {
            Read::Waiting(since) if since.elapsed() >= SPINNER_AFTER => {
                return ui::empty::waiting("point-reading", t!("point.reading"), cx)
                    .into_any_element();
            }
            Read::NotAsked | Read::Waiting(_) => return div().flex_1().into_any_element(),
            Read::Gone => {
                return ui::empty::empty("point-gone", t!("point.gone"), None, cx)
                    .into_any_element();
            }
            Read::Failed(reason) => {
                let text = t!("point.failed", reason = reason.clone());
                return ui::empty::empty("point-failed", text, None, cx).into_any_element();
            }
            Read::Done => {}
        }
        if !point.vectors_tab {
            let size = theme::code_text_sm(cx);
            return div()
                .id("value-body")
                .flex_1()
                .min_h_0()
                .test_support()
                .child(
                    Editor::new(&self.editor)
                        .appearance(false)
                        .readonly(true)
                        .h_full()
                        .font_family(theme::code_font(cx))
                        .text_size(px(size))
                        .line_height(px(size + 6.)),
                )
                .into_any_element();
        }
        let Some(read) = &point.vectors else {
            return div().flex_1().into_any_element();
        };
        let vectors = point_view::vectors(read, &point.pick.vectors);
        if vectors.is_empty() {
            return ui::empty::empty("point-no-vectors", t!("point.no_vectors"), None, cx)
                .into_any_element();
        }
        let tokens = tokens(cx);
        let size = theme::code_text_sm(cx);
        v_flex()
            .id("point-vectors")
            .test_support()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .children(vectors.into_iter().enumerate().map(|(ix, vector)| {
                let cut = vector.cut.map(|numbers| {
                    SharedString::from(t!("point.cut", count = count(numbers)).into_owned())
                });
                let label = format!("{} {}\n{}", vector.name, vector.detail, vector.text);
                v_flex()
                    .id(("point-vector", ix))
                    .test_support()
                    .aria_label(SharedString::from(label))
                    .flex_none()
                    .gap(px(4.))
                    .px(px(10.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(color(tokens.grid))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .text_size(px(TEXT_SM))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(color(tokens.fg))
                                    .child(vector.name),
                            )
                            .child(div().text_color(color(tokens.fg2)).child(vector.detail)),
                    )
                    .child(
                        div()
                            .font_family(theme::code_font(cx))
                            .text_size(px(size))
                            .line_height(px(size + 6.))
                            .text_color(color(tokens.fg))
                            .child(vector.text),
                    )
                    .children(cut.map(|cut| {
                        div()
                            .id(("point-vector-cut", ix))
                            .test_support()
                            .aria_label(cut.clone())
                            .text_size(px(TEXT_SM))
                            .text_color(color(tokens.fg2))
                            .child(cut)
                    }))
            }))
            .into_any_element()
    }

    /// Cosine vectors read back are not the numbers that were written: the foot says why.
    fn point_lines(&self, point: &PointShown, cx: &App) -> Option<impl IntoElement> {
        let read = point.vectors.as_ref().filter(|_| point.vectors_tab)?;
        point_view::cosine(read, &point.pick.vectors)
            .then(|| Self::line("point-cosine", t!("point.cosine").into(), cx))
    }

    /// Its nearest and who names it as near.
    fn graph_note_part(
        &self,
        point: &PointShown,
        note: &GraphNote,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = tokens(cx);
        let section = |id: &'static str, title: SharedString, right: Option<SharedString>| {
            h_flex()
                .id(id)
                .test_support()
                .aria_label(title.clone())
                .flex_none()
                .px(px(10.))
                .pt(px(8.))
                .pb(px(4.))
                .gap(px(8.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color(tokens.fg))
                .child(title)
                .child(div().flex_1())
                .children(right.map(|right| {
                    div()
                        .font_weight(FontWeight::NORMAL)
                        .text_color(color(tokens.fg2))
                        .child(right)
                }))
        };
        let title: SharedString = match note.nearest.len() {
            1 => t!("point.nearest_one").into(),
            n => t!("point.nearest", count = count(n)).into(),
        };
        let hover = color(tokens.hover);
        let code = theme::code_font(cx);
        let rows: Vec<AnyElement> = note
            .nearest
            .iter()
            .enumerate()
            .map(|(at, row)| {
                let label: SharedString = format!("{} {}", row.text, row.score).into();
                let pick = point.pick.clone();
                let dot = row.dot;
                h_flex()
                    .id(("point-near", at))
                    .test_support()
                    .aria_label(label)
                    .flex_none()
                    .h(px(22.))
                    .px(px(10.))
                    .gap(px(8.))
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(PanelEvent::PickDot(pick.clone(), dot));
                    }))
                    .child(div().flex_none().size(px(9.)).bg(row.ink))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_color(color(tokens.fg))
                            .child(row.text.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(code.clone())
                            .text_color(color(tokens.fg2))
                            .child(row.score.clone()),
                    )
                    .into_any_element()
            })
            .collect();
        let named = note.named_by.as_ref().map(|named| {
            v_flex()
                .flex_none()
                .child(section("point-named-by", named.title.clone(), None))
                .child(
                    div()
                        .id("point-named-text")
                        .test_support()
                        .aria_label(named.text.clone())
                        .px(px(10.))
                        .pb(px(8.))
                        .text_color(color(tokens.fg2))
                        .child(named.text.clone()),
                )
        });
        v_flex()
            .id("point-graph")
            .flex_none()
            .max_h(relative(0.5))
            .overflow_y_scroll()
            .border_t_1()
            .border_color(color(tokens.line))
            .text_size(px(TEXT_SM))
            .child(section("point-nearest", title, note.measure.clone()))
            .children(rows)
            .children(named)
            .into_any_element()
    }

    fn point_foot(&self, point: &PointShown, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let similar = point.graph.as_ref().map(|note| {
            let pick = point.pick.clone();
            ui::button::off(
                ui::button::small_button(
                    "point-add-similar",
                    Some(IconName::Plus),
                    t!("point.add_similar"),
                    Look::Plain,
                    tokens.panel,
                    cx,
                )
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(PanelEvent::AddSimilar(pick.clone()));
                })),
                note.busy,
            )
        });
        let (counted, copies): (Option<SharedString>, bool) = if point.vectors_tab {
            let copies = point
                .vectors
                .as_ref()
                .is_some_and(|point| !point.vectors.is_empty());
            (None, copies)
        } else {
            let counted = point.payload.as_ref().map(|(_, body)| match body.count {
                1 => t!("value.line_one").into(),
                n => t!("value.lines", count = count(n)).into(),
            });
            let copies = counted.is_some();
            (counted, copies)
        };
        let copy = ui::button::off(
            ui::button::small_button(
                "value-copy",
                Some(IconName::Copy),
                t!("value.copy"),
                Look::Plain,
                tokens.panel,
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
            !copies,
        );
        h_flex()
            .id("value-foot")
            .h(px(HEAD))
            .flex_none()
            .px(px(10.))
            .gap(px(8.))
            .bg(color(tokens.panel))
            .border_t_1()
            .border_color(color(tokens.line))
            .text_size(px(TEXT_SM))
            .text_color(color(tokens.fg2))
            .whitespace_nowrap()
            .children(similar)
            .children(counted.filter(|_| point.graph.is_none()).map(|counted| {
                div()
                    .id("value-count")
                    .test_support()
                    .aria_label(counted.clone())
                    .child(counted)
            }))
            .child(div().flex_1())
            .child(copy)
    }

    fn line(id: &'static str, text: SharedString, cx: &App) -> impl IntoElement {
        let tokens = tokens(cx);
        div()
            .id(id)
            .flex_none()
            .px(px(10.))
            .py(px(6.))
            .border_t_1()
            .border_color(color(tokens.line))
            .text_size(px(TEXT_SM))
            .text_color(color(tokens.fg2))
            .test_support()
            .aria_label(text.clone())
            .child(text)
    }
}

impl Render for ValuePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let panel = v_flex()
            .id("value-panel")
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .bg(color(tokens.bg))
            .test_support()
            .child(self.head(cx));
        if let Some(point) = &self.point {
            return panel
                .child(self.point_tools(point, cx))
                .child(self.point_content(point, cx))
                .children(self.point_lines(point, cx))
                .children(
                    point
                        .graph
                        .as_ref()
                        .map(|note| self.graph_note_part(point, note, cx)),
                )
                .child(self.point_foot(point, cx));
        }
        let Some(shown) = &self.shown else {
            if self.waiting() {
                return panel.child(ui::empty::waiting(
                    "value-waiting",
                    t!("value.preparing"),
                    cx,
                ));
            }
            if self.pending.is_some() {
                return panel;
            }
            let (text, hint) = if self.on_map {
                (t!("value.select_point"), None)
            } else {
                (
                    t!("value.select"),
                    Some(SharedString::from(t!("value.select_hint"))),
                )
            };
            return panel.child(ui::empty::empty("value-select", text, hint, cx));
        };
        let cut: Option<SharedString> = shown.body.cut.map(|size| {
            let first = match shown.view {
                View::Hex => value_format::HEX_SHOWN,
                View::Text | View::Json | View::Tree => value_format::TEXT_SHOWN,
            };
            t!(
                "value.cut",
                shown = value_format::size_text(first),
                size = value_format::size_text(size)
            )
            .into()
        });
        let editable = shown.picked.editable();
        panel
            .child(self.tools(shown, cx))
            .child(self.content(shown, window, cx))
            .children(cut.map(|cut| Self::line("value-cut", cut, cx)))
            .children(editable.then(|| {
                Self::line(
                    "value-edit-hint",
                    t!("value.edit_hint", key = crate::shortcuts::label("enter")).into(),
                    cx,
                )
            }))
            .child(self.foot(shown, cx))
            .children(self.tree_menu(cx))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};
    use qd_core::{Point, PointId, PointVector, VectorValues};

    use super::{PointPick, Read, ValuePanel};

    fn point(id: u64, payload: &str) -> Point {
        Point {
            id: PointId::Number(id),
            payload: payload.into(),
            keys: 1,
            vectors: vec![PointVector {
                name: None,
                values: VectorValues::Dense(vec![id.to_string()]),
            }],
        }
    }

    /// What comes for a point the panel no longer shows is dropped, payload or vectors.
    #[gpui_kit::test]
    fn an_answer_for_a_point_no_longer_shown_is_dropped(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(cx);
        });
        let cx = cx.add_empty_window();
        let panel = cx.update(|window, cx| cx.new(|cx| ValuePanel::new(window, cx)));
        let table = panel.entity_id();
        let pick = |row: usize, id: u64| PointPick {
            table,
            row,
            id: PointId::Number(id),
            vectors: Arc::from([]),
        };
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.show_point(pick(0, 1), cx);
                panel.choose_point_tab(true, cx);
                panel.show_point(pick(1, 2), cx);
                assert!(panel.follows_point(table, 1, &PointId::Number(2)));
                assert!(!panel.follows_point(table, 0, &PointId::Number(1)));
                panel.point_came(
                    &pick(0, 1),
                    false,
                    Ok(Some(point(1, "{\"a\":1}"))),
                    window,
                    cx,
                );
                panel.point_came(
                    &pick(0, 1),
                    true,
                    Ok(Some(point(1, "{\"a\":1}"))),
                    window,
                    cx,
                );
            })
        });
        cx.run_until_parked();
        panel.read_with(cx, |panel, cx| {
            let shown = panel.point.as_ref().unwrap();
            assert!(matches!(shown.payload_read, Read::Waiting(_)));
            assert_eq!(shown.vectors_read, Read::NotAsked);
            assert!(shown.payload.is_none() && shown.vectors.is_none());
            assert_eq!(panel.text(cx), "");
        });

        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.point_came(
                    &pick(1, 2),
                    false,
                    Ok(Some(point(2, "{\"b\":2}"))),
                    window,
                    cx,
                );
            })
        });
        cx.run_until_parked();
        panel.read_with(cx, |panel, cx| {
            assert_eq!(panel.point.as_ref().unwrap().payload_read, Read::Done);
            assert_eq!(panel.text(cx), "{\n  \"b\": 2\n}");
        });

        // A payload made ready after the point changed is dropped too.
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.show_point(pick(2, 3), cx);
                panel.point_came(
                    &pick(2, 3),
                    false,
                    Ok(Some(point(3, "{\"c\":3}"))),
                    window,
                    cx,
                );
                panel.show_point(pick(1, 2), cx);
            })
        });
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            let shown = panel.point.as_ref().unwrap();
            assert_eq!(shown.pick.row, 1);
            assert!(shown.payload.is_none());
        });

        // A failed read of the vectors is asked again from Vectors.
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.choose_point_tab(true, cx);
                panel.point_came(&pick(1, 2), true, Err("lost".into()), window, cx);
                assert_eq!(
                    panel.point.as_ref().unwrap().vectors_read,
                    Read::Failed("lost".into())
                );
                panel.choose_point_tab(true, cx);
                assert!(matches!(
                    panel.point.as_ref().unwrap().vectors_read,
                    Read::Waiting(_)
                ));
                panel.point_came(&pick(1, 2), true, Ok(None), window, cx);
                assert_eq!(panel.point.as_ref().unwrap().vectors_read, Read::Gone);
            })
        });
    }
}
