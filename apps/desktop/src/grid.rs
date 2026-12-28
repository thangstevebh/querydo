//! The result grid: the rows a run has loaded, read from the engine's `ResultBuffer` by range, and
//! copying them; editing its cells; sorting and filtering the loaded rows.
//!
//! Sorted or filtered, the grid reads through an index: the rows it shows count in the order they
//! show (`shown`), the rows of the buffer in the order they were loaded (`loaded`). A row a filter
//! keeps out has no place. Rows added in the grid show under the row they were added below,
//! numbered from [`edit::NEW_ROW`], and rows a save deleted no longer show. The table and what it
//! reports count rows as shown; edits, picked rows and Find keep rows by number, as loaded or
//! added.
//!
//! Columns pinned show first, so the table counts columns as shown too, with the row numbers as 0:
//! `table_col` and `result_col` go between that and the result's columns, which everything else
//! counts by.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{
    Enter, Escape, IndentInline, Input, InputEvent, InputState, OutdentInline, Textarea,
    TextareaState,
};
use gpui_kit::component::table::{Column, TableDelegate, TableState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, VirtualListScrollHandle, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{DocumentStep, PointId, Row, Value};
use qd_engine::{ReadOnlyColumn, ResultBuffer, RowsView, Run, RunState};
use qd_export::value_text;
use rust_i18n::t;

use crate::RunStatement;
use crate::edit::{self, Added, CellEdits, Refusal, Unset, is_added};
use crate::filter::{self, Condition};
use crate::filter_box::{FilterBox, FilterBoxEvent};
use crate::key_links::{Link, Links, Way, Ways};
use crate::order::{self, Direction, HIDDEN, Keys, SortBy};
use crate::pins::{PinName, Pins};
use crate::theme::{
    HIT, ICON_SM, ICON_XS, TEXT_SM, TEXT_XS, code_font, code_text_sm, color, grid_row, solid,
    tokens,
};

/// Rows the grid asks for beyond those loaded when it nears the end, and Load 1,000 More.
pub const MORE_ROWS: usize = 1000;
/// How far from the last loaded row scrolling asks for more.
const AHEAD: usize = 200;
/// Fits 7 digits: the 256 MB of a tab holds well under 10 million rows.
const ROW_NUMBERS: Pixels = px(64.);
/// The first batch, which sets the widths of the columns.
const MEASURED: usize = 200;
/// A number column of an open result is at least this wide: rows further down may have
/// longer numbers, and a cut number misleads.
const NUMBER_CHARS: usize = 12;
const MIN_WIDTH: f32 = 56.;
const MAX_WIDTH: f32 = 240.;
/// Of a mono character at 12 px, and the padding of a cell.
const CHAR_WIDTH: f32 = 7.3;
const CHAR_WIDTH_AT: f32 = 12.;
const CELL_PADDING: f32 = 20.;
/// The room of a mark beside a column's name.
const MARK_CHARS: usize = 3;
/// A cell shows at most this much of a long value; the rest is cut by `…`.
const SHOWN_CHARS: usize = 400;
/// Cells draw their own padding, so an edited cell is tinted to its edges.
const CELL_X: Pixels = px(8.);
/// The large editor of a cell, and of one with an object or a list.
const AREA_WIDTH: Pixels = px(340.);
const DOCUMENT_AREA_WIDTH: Pixels = px(460.);
const AREA_LINES: f32 = 6.;
/// The group of a cell of a foreign key: its arrow shows under the pointer.
const KEY_CELL: &str = "key-cell";
/// A sort or a filter that runs longer says so on the strip above the grid.
const SORTING_AFTER: Duration = Duration::from_millis(300);

mod away;
mod block;
pub use away::{Now, Side};
pub use block::{Block, Edge};

pub mod documents;
pub mod tree;

use documents::Typed;
use tree::Spot;

/// What the cell of a key its document does not have shows: it copies as nothing.
const MISSING: &str = "—";

/// Under a column's name: its type, and whether an index starts with it.
fn under_name<'a>(
    column: &'a qd_core::Column,
    document: Option<&qd_core::DocumentColumn>,
) -> Cow<'a, str> {
    let kind = column.type_name.as_str();
    match document {
        // No document has told the type yet.
        Some(document) if document.indexed && kind.is_empty() => t!("documents.index"),
        Some(document) if document.indexed => {
            t!("documents.indexed", kind = kind).into_owned().into()
        }
        _ => kind.into(),
    }
}

/// Two cells without a value look alike from afar: the pointer over one says which it is.
fn absent_tip(column: &str, missing: bool) -> crate::ui::tooltip::Tooltip {
    const NAME: &str = "\u{1}";
    let text = match missing {
        true => t!("documents.missing", key = NAME),
        false => t!("documents.null", key = NAME),
    };
    let at = text.find(NAME).unwrap_or(text.len());
    crate::ui::tooltip::Tooltip::new("absent-tip", text.replace(NAME, column))
        .bold_in(at..at + column.len())
}

fn width(chars: usize, cx: &App) -> Pixels {
    let char_width = CHAR_WIDTH * code_text_sm(cx) / CHAR_WIDTH_AT;
    px((chars as f32 * char_width + CELL_PADDING).clamp(MIN_WIDTH, MAX_WIDTH))
}

/// 19 at 12 px.
fn area_line(cx: &App) -> f32 {
    code_text_sm(cx) + 7.
}

pub struct ResultGrid {
    columns: Vec<qd_core::Column>,
    /// Let go when the Result tab goes, so the memory returns to the caps at once: the last
    /// frame drawn keeps the table itself until the next one.
    buffer: Option<Arc<ResultBuffer>>,
    /// Absent once the result is closed: there is nothing more to ask for.
    run: Option<Run>,
    /// In characters: the pixels follow the code size of Settings.
    widths: Vec<usize>,
    right: Vec<bool>,
    more: bool,
    /// Every row of the result is loaded: it ended as read to its end.
    whole: bool,
    /// Rows picked on the row numbers, with Shift and ⌘. The table itself holds one row or one
    /// cell.
    rows: BTreeSet<usize>,
    anchor: Option<usize>,
    /// Picking rows with Shift or ⌘ clears the table's own selection, and that clear keeps them.
    keeps_rows: bool,
    pub edit: CellEdits,
    editing: Option<Editing>,
    /// The key typed last in the tree of the panel, once it is in its document.
    new_key: Option<Vec<DocumentStep>>,
    pub found: Found,
    /// The columns the rows are sorted by, as last asked: `view` follows once the sort is done.
    sort: Vec<SortBy>,
    /// The filters of the columns, as last asked, in the order of their chips.
    filter: Vec<Condition>,
    view: Option<View>,
    /// Where rows added show and which rows a save deleted, over the view; none without them.
    layout: Option<Layout>,
    /// The sort or the filter running off the UI thread.
    sorting: Option<Sorting>,
    /// Rows that came in while sorted or filtered, going into their places.
    merging: Option<Task<()>>,
    /// Counts the filters applied: Find finds again when it changes, for the rows that show now.
    epoch: u64,
    /// Sorted, rows that come in may go above the rows in view, which stay near the end and
    /// would ask for more again at once: the rows in view moving arms the grid to ask once more.
    /// Filtered, the rows in view may not reach the end at all.
    armed: bool,
    /// The row the grid scrolled to the top itself, after a sort or new rows: that move does
    /// not arm it.
    anchored: Option<usize>,
    /// The column whose menu is open: its header is underlined.
    pub menu_col: Option<usize>,
    /// The cell that was being edited when that menu opened, its row as loaded: the menu takes the
    /// keys, which ends the edit, and Pin Column goes on with it.
    pub menu_edit: Option<(usize, usize)>,
    /// The menu of a cell's keys is open: an arrow's tooltip would come up over it, its pending
    /// show not cancelled by the click that opened the menu.
    pub key_menu: bool,
    /// The column whose header was right-clicked, for the window to open its menu rather than
    /// the cells' one.
    pub header_menu: Option<usize>,
    /// Filter… of a column, open.
    filter_box: Option<FilterOpen>,
    /// Where the press that closed Filter… went down: on a chip, the same press must not open it
    /// again.
    dismissed_at: Option<Point<Pixels>>,
    /// A part of Properties: read-only rows the app put together.
    pub listing: Option<Listing>,
    pub served: Option<Served>,
    /// Kept apart from `run`, which reads on by itself: a tab that shows how long it takes.
    pub on_more: Option<OnMore>,
    /// Of the rows loaded, those the grid still has.
    away: away::Away,
    /// The keys of the relation the rows come from.
    pub links: Links,
    /// The cell the table has selected, row as shown and column as the table counts them: its
    /// arrow shows without the pointer over it.
    picked: Option<(usize, usize)>,
    /// Where the selected cell of a foreign key was drawn: the menu of its keys opens under it.
    pub picked_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pins: Pins,
    /// The widths the columns had when one was last pinned or unpinned, by column of the result:
    /// the table asks for every width again then, and would forget those dragged.
    sized: Vec<Pixels>,
    /// How wide the grid was drawn.
    drawn: Rc<Cell<Option<Pixels>>>,
    /// How the columns that are not pinned scroll, and where they were in the last frame.
    pub scroll: VirtualListScrollHandle,
    scrolled: Pixels,
    /// A block of cells picked.
    block: Option<Block>,
    /// Where a press on a cell went down, while its button is held.
    drag: Option<(usize, usize)>,
    /// A drag past an edge of the grid: which way, and the timer that moves the block that way.
    edge: Option<(Edge, Task<()>)>,
    /// The figures of the block.
    tally: Option<block::Tallying>,
}

/// A tab whose rows the server sorts and filters: a click on a head, Sort and Filter… leave the rows
/// loaded as they are, and the tab reads again.
pub struct Served {
    /// The arrows of the heads: the ORDER BY of the run shown, where it names columns.
    pub arrows: Vec<SortBy>,
    /// What the grid says when the read gave no rows.
    pub empty: SharedString,
    pub ask: AskServer,
    /// The columns no filter can name, and why: their Filter… is off.
    pub unfilterable: Vec<(usize, SharedString)>,
    /// The columns the read shown filters by: their heads show the funnel.
    pub filtered: Vec<usize>,
    /// The columns the server cannot sort by, and why: their Sort items are off.
    pub unsortable: Vec<(usize, SharedString)>,
    /// The columns the user added, which Remove Column takes away.
    pub added: Vec<usize>,
    /// How near each point of a search is.
    pub score: Option<Score>,
    /// Why no row can be searched from: Find Similar Points is off.
    pub no_similar: Option<SharedString>,
    /// The columns whose values are ids of the documents of another collection.
    pub links: Vec<LinkedCol>,
}

/// Drawn as a foreign key, though only the user says where it points.
#[derive(Clone, Debug, PartialEq)]
pub struct LinkedCol {
    pub col: usize,
    /// The collection, with its database when that is another one.
    pub to: SharedString,
    /// The server no longer has it.
    pub gone: bool,
}

/// The column of the scores: how they were measured, under its name, and which way is nearer.
#[derive(Clone, Debug, PartialEq)]
pub struct Score {
    pub col: usize,
    pub measure: SharedString,
    pub tip: SharedString,
}

pub type AskServer = Rc<dyn Fn(Asked, &mut Window, &mut App)>;

/// Hears, after the frame, that the grid came near its end and asked for more rows.
pub type OnMore = Rc<dyn Fn(&mut App)>;

#[derive(Clone, Debug)]
pub enum Asked {
    Click { col: usize, shift: bool },
    Filter(Condition),
}

/// How a part of Properties draws: its header names sort nothing, an empty cell is a value the
/// database does not have, and some rows and cells are dim or lead to another table.
#[derive(Default)]
pub struct Listing {
    pub dim: Vec<bool>,
    /// Columns whose cells name a table: `⌘↓` and the arrow of the picked cell open it.
    pub links: Vec<usize>,
    /// The cell picked, row then column as the grid counts them, for its arrow.
    pub picked: Option<(usize, usize)>,
    /// Rows that something is being done to: it shows in the place of their last cells.
    pub work: BTreeMap<usize, RowWork>,
}

/// What is being done to a row of a listing.
#[derive(Clone)]
pub struct RowWork {
    /// The first of the cells that it takes the place of.
    pub from: usize,
    pub text: SharedString,
    /// From 0 to 1, where it is known.
    pub done: Option<f32>,
    pub time: SharedString,
    pub stop: Option<Stop>,
}

type OnStop = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone)]
pub struct Stop {
    /// It was asked to stop.
    pub stopping: bool,
    pub on_stop: OnStop,
}

/// Filter… open on a column, under its header or under its chip: the grid's own, or one of a tab
/// that keeps it.
struct FilterOpen {
    col: usize,
    under: Under,
    view: AnyView,
    rows: Option<Entity<FilterBox>>,
    _events: Option<Subscription>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Under {
    Header,
    Chip,
}

/// The rows a filter lets through, in the order of a sort.
struct View {
    by: Vec<SortBy>,
    filter: Vec<Condition>,
    /// Of the rows taken in, by row as loaded; none without a sort. A row keeps the keys it had
    /// when it was sorted, so an edit does not move it.
    keys: Arc<Keys>,
    /// Rows as loaded, in the order they show.
    order: Arc<Vec<u32>>,
    /// Where each row taken in shows: the inverse of `order`, [`HIDDEN`] for a row the filter
    /// keeps out. Rows past its end came in later and are not in their places yet.
    place: Vec<u32>,
}

impl View {
    fn shows(&self, row: usize) -> bool {
        self.place.get(row).is_none_or(|&at| at != HIDDEN)
    }
}

struct Sorting {
    since: Instant,
    /// A filter changed, rather than the sort.
    filtering: bool,
    _job: Task<()>,
    _tick: Task<()>,
}

/// Rows added and rows a save deleted, laid over the rows of the view, or the rows as loaded
/// without one. Rows of the base past `covered` follow one for one.
struct Layout {
    /// The rows shown for the base rows before `covered`, the rows added among them.
    rows: Vec<usize>,
    covered: usize,
    /// Where each base row before `covered` shows; [`HIDDEN`] for one a save deleted.
    base_at: Vec<u32>,
    added_at: HashMap<usize, u32>,
    /// New rows not saved above each of `rows`: the numbers of the other rows leave them out.
    new_above: Vec<u32>,
    new_count: usize,
    /// New rows not saved, in the order they show.
    new_rows: Vec<usize>,
}

/// Where rows and columns show.
#[derive(Clone, Copy)]
struct Places<'a> {
    view: Option<&'a View>,
    layout: Option<&'a Layout>,
    /// The rows loaded from here on do not show.
    end: usize,
    pins: &'a Pins,
}

impl Places<'_> {
    /// Where the row loaded as `row` is in the base order. A row the filter keeps out has no
    /// place; one that came in after the sort is not in its place yet, and counts as loaded.
    fn base(&self, row: usize) -> Option<usize> {
        match self.view.and_then(|view| view.place.get(row)) {
            Some(&HIDDEN) => None,
            Some(&at) => Some(at as usize),
            None => (row < self.end).then_some(row),
        }
    }

    fn shown(&self, row: usize) -> Option<usize> {
        let Some(layout) = self.layout else {
            return if is_added(row) { None } else { self.base(row) };
        };
        if is_added(row) {
            return layout.added_at.get(&row).map(|&at| at as usize);
        }
        let base = self.base(row)?;
        match layout.base_at.get(base) {
            Some(&HIDDEN) => None,
            Some(&at) => Some(at as usize),
            None => Some(layout.rows.len() + base - layout.covered),
        }
    }

    /// Where a cell shows: its row, then its column, both as shown. A row that does not show
    /// goes after all the others.
    fn of(&self, (row, col): (usize, usize)) -> (usize, usize) {
        (self.shown(row).unwrap_or(usize::MAX), self.pins.place(col))
    }

    fn shows(&self, row: usize) -> bool {
        self.shown(row).is_some()
    }
}

/// The number at the start of a row: a new row not saved counts on its own, `+1`; the other rows
/// count without them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Number {
    Row(usize),
    New(usize),
}

impl Number {
    pub fn text(self) -> String {
        match self {
            Self::Row(at) => (at + 1).to_string(),
            Self::New(at) => format!("+{}", at + 1),
        }
    }
}

/// The cells Find found in the results, rows as loaded, in the order it goes through them: by row,
/// then by column, both as shown.
#[derive(Default)]
pub struct Found {
    pub cells: Vec<(usize, usize)>,
    pub current: Option<usize>,
}

impl Found {
    pub fn clear(&mut self) {
        self.cells.clear();
        self.current = None;
    }

    /// Whether the cell was found, and whether Find is at it.
    fn at(&self, cell: (usize, usize), places: Places) -> Option<bool> {
        let ix = self
            .cells
            .binary_search_by_key(&places.of(cell), |&found| places.of(found))
            .ok()?;
        Some(self.current == Some(ix))
    }

    /// Back in the order the cells show, without the cells of rows that do not show; Find
    /// still at the cell it was at, if it shows.
    fn reorder(&mut self, places: Places) {
        let current = self.current.map(|at| self.cells[at]);
        self.cells.retain(|&(row, _)| places.shows(row));
        self.cells.sort_by_key(|&cell| places.of(cell));
        self.current = current.and_then(|cell| self.cells.iter().position(|&found| found == cell));
    }

    /// The cells a later part of the search found, put in their places among the others, without
    /// those of rows that do not show; Find stays at its cell. Only the new cells are sorted: the
    /// search goes in parts of rows, and sorting every cell found after each part made a million
    /// matches slow.
    fn add<K: Ord>(
        &mut self,
        cells: Vec<(usize, usize)>,
        shows: impl Fn(usize) -> bool,
        place: impl Fn((usize, usize)) -> K,
    ) {
        let mut new: Vec<_> = cells
            .into_iter()
            .filter(|&(row, _)| shows(row))
            .map(|cell| (place(cell), cell))
            .collect();
        new.sort_by(|a, b| a.0.cmp(&b.0));
        let Some((first, _)) = new.first() else {
            return;
        };
        if self.cells.last().is_none_or(|&last| place(last) < *first) {
            self.cells.extend(new.into_iter().map(|(_, cell)| cell));
            return;
        }
        let at = self.cells.partition_point(|&cell| place(cell) < *first);
        let current = self.current.filter(|&ix| ix >= at).map(|ix| self.cells[ix]);
        let mut old = self
            .cells
            .split_off(at)
            .into_iter()
            .map(|cell| (place(cell), cell))
            .peekable();
        let mut new = new.into_iter().peekable();
        self.cells.reserve(old.len() + new.len());
        loop {
            let next = match (old.peek(), new.peek()) {
                (Some(a), Some(b)) if b.0 < a.0 => new.next(),
                (Some(_), _) => old.next(),
                (None, _) => new.next(),
            };
            let Some((_, cell)) = next else {
                break;
            };
            self.cells.push(cell);
        }
        if let Some(cell) = current {
            self.current = self
                .cells
                .binary_search_by_key(&place(cell), |&found| place(found))
                .ok();
        }
    }
}

/// The cell being edited: `Enter` keeps the text, `Esc` drops it, `Tab` goes on.
struct Editing {
    row: usize,
    spot: Spot,
    field: Field,
    /// Typed in: the text counts even when it is the one the cell had, so an empty NULL
    /// cell can become an empty string.
    touched: bool,
    /// In a document, where a value has a kind of its own.
    typed: Option<Typed>,
    _events: Subscription,
}

enum Field {
    Line(Entity<InputState>),
    /// The large editor under the cell, for line breaks and tabs.
    Area(Entity<TextareaState>),
}

impl Field {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self {
            Self::Line(input) => input.focus_handle(cx),
            Self::Area(area) => area.focus_handle(cx),
        }
    }
}

impl Editing {
    /// The column of the result, for a cell.
    fn col(&self) -> Option<usize> {
        match self.spot {
            Spot::Cell(col) => Some(col),
            Spot::Tree(_) => None,
        }
    }

    fn is_cell(&self, row: usize, col: usize) -> bool {
        self.row == row && self.col() == Some(col)
    }

    fn text(&self, cx: &App) -> String {
        match &self.field {
            Field::Line(input) => input.read(cx).value().to_string(),
            Field::Area(area) => area.read(cx).value().to_string(),
        }
    }
}

impl ResultGrid {
    pub fn new(buffer: Arc<ResultBuffer>, run: Option<Run>) -> Self {
        let columns = buffer.columns();
        let documents = buffer.document_columns();
        let mut widths: Vec<usize> = columns
            .iter()
            .enumerate()
            .map(|(ix, column)| {
                let under = under_name(column, documents.get(ix));
                column.name.chars().count().max(under.chars().count())
            })
            .collect();
        let mut right = vec![false; columns.len()];
        let mut scratch = String::new();
        for row in buffer.rows(0..MEASURED).iter() {
            for (ix, value) in row.iter().enumerate() {
                if let Some(width) = widths.get_mut(ix) {
                    *width = (*width).max(shown(value, &mut scratch).chars().count());
                }
                if numeric(value) {
                    right[ix] = true;
                }
            }
        }
        if buffer.len() >= MEASURED {
            for (width, _) in widths.iter_mut().zip(&right).filter(|(_, right)| **right) {
                *width = (*width).max(NUMBER_CHARS);
            }
        }
        Self {
            columns: columns.to_vec(),
            widths,
            right,
            buffer: Some(buffer),
            run,
            more: false,
            whole: false,
            rows: BTreeSet::new(),
            anchor: None,
            keeps_rows: false,
            edit: CellEdits::default(),
            editing: None,
            new_key: None,
            found: Found::default(),
            sort: Vec::new(),
            filter: Vec::new(),
            view: None,
            layout: None,
            sorting: None,
            merging: None,
            epoch: 0,
            armed: false,
            anchored: None,
            menu_col: None,
            menu_edit: None,
            key_menu: false,
            header_menu: None,
            filter_box: None,
            dismissed_at: None,
            listing: None,
            served: None,
            on_more: None,
            away: away::Away::default(),
            links: Links::Unknown,
            picked: None,
            picked_bounds: Rc::default(),
            pins: Pins::default(),
            sized: Vec::new(),
            drawn: Rc::default(),
            scroll: VirtualListScrollHandle::new(),
            scrolled: px(0.),
            block: None,
            drag: None,
            edge: None,
            tally: None,
        }
    }

    /// Rows for a part of Properties: all of them, read-only.
    pub fn listing(buffer: Arc<ResultBuffer>, listing: Listing) -> Self {
        let mut grid = Self::new(buffer, None);
        grid.whole = true;
        // The arrow of a picked table name takes room beside it.
        for col in &listing.links {
            if let Some(width) = grid.widths.get_mut(*col) {
                *width += 3;
            }
        }
        grid.listing = Some(listing);
        grid
    }

    /// The names of the columns keep room for the arrow and the funnel beside them.
    pub fn widen_for_marks(&mut self) {
        let Some(served) = &self.served else {
            return;
        };
        let sorted = served.arrows.iter().map(|arrow| arrow.col);
        let marked: Vec<usize> = sorted.chain(served.filtered.iter().copied()).collect();
        for &col in &marked {
            let marks = marked.iter().filter(|at| **at == col).count();
            let name = self.column_name(col).chars().count();
            if let Some(width) = self.widths.get_mut(col) {
                *width = (*width).max(name + marks * MARK_CHARS);
            }
        }
    }

    pub fn columns(&self) -> &[qd_core::Column] {
        &self.columns
    }

    /// The Result tab is going: the rows go now.
    pub fn release(&mut self) {
        self.buffer = None;
        self.run = None;
        self.more = false;
        self.editing = None;
        self.view = None;
        self.sorting = None;
        self.merging = None;
        self.filter_box = None;
        self.clear_rows();
    }

    /// Row `row` as it was read, or as saved for a row added; none for a new row not saved.
    pub fn row(&self, row: usize) -> Option<Row> {
        match self.edit.added(row) {
            None => self.rows(row..row + 1)?.get(0).cloned(),
            Some(Added::Stored(values)) => Some(values.clone()),
            Some(Added::Document) => self.row_apart(row),
            Some(Added::New | Added::Unread(_)) => None,
        }
    }

    /// The value read, saved for a row added, or typed in a row not read back; none for a cell
    /// of a new row, which the server fills.
    fn read_value(&self, row: usize, col: usize) -> Option<Value> {
        match self.edit.added(row) {
            None => self.rows(row..row + 1)?.get(0)?.get(col).cloned(),
            Some(Added::Stored(values)) => values.get(col).cloned(),
            Some(Added::Unread(cells)) => cells
                .get(col)?
                .as_ref()
                .map(|text| text.clone().map_or(Value::Null, Value::Text)),
            Some(Added::New | Added::Document) => None,
        }
    }

    /// The value the grid holds for a cell before edits.
    fn current_value(&self, row: usize, col: usize) -> Option<Value> {
        let read = self.read_value(row, col)?;
        Some(self.edit.current(row, col, &read).clone())
    }

    /// The value a cell shows: edited, saved, or as read; none for a cell of a new row left to
    /// the server.
    fn shown_value(&self, row: usize, col: usize) -> Option<Value> {
        if self.is_apart(row) {
            let left = self.is_made_id_at(row, col);
            let cells = self.row_apart(row).filter(|_| !left)?;
            return cells.into_iter().nth(col);
        }
        if self.edit.is_new(row) {
            return self
                .edit
                .edited(row, col)
                .map(|text| text.clone().map_or(Value::Null, Value::Text));
        }
        let read = self.read_value(row, col)?;
        Some(edit::shown(&self.edit, row, col, &read).into_owned())
    }

    /// `f` is given the value a cell shows, edited or not, without a copy of it; `shown` counts
    /// rows as shown.
    pub fn with_shown_value<R>(
        &self,
        shown: usize,
        col: usize,
        f: impl FnOnce(&Value) -> R,
    ) -> Option<R> {
        let row = self.row_at(shown);
        if is_added(row) || self.is_apart(row) {
            return self.shown_value(row, col).map(|value| f(&value));
        }
        let rows = self.rows(row..row + 1)?;
        let read = rows.get(0)?.get(col)?;
        Some(f(&edit::shown(&self.edit, row, col, read)))
    }

    /// `f` is given the values a row shows, edited or not; `shown` counts rows as shown. A cell
    /// of a new row left to the server is NULL here.
    pub fn with_shown_row<R>(
        &self,
        shown: usize,
        f: impl FnOnce(&[Cow<'_, Value>]) -> R,
    ) -> Option<R> {
        let row = self.row_at(shown);
        if is_added(row) {
            let values: Vec<Cow<'_, Value>> = (0..self.columns.len())
                .map(|col| Cow::Owned(self.shown_value(row, col).unwrap_or(Value::Null)))
                .collect();
            return Some(f(&values));
        }
        if let Some(edited) = self.row_apart(row) {
            let values: Vec<Cow<'_, Value>> = edited.into_iter().map(Cow::Owned).collect();
            return Some(f(&values));
        }
        let rows = self.rows(row..row + 1)?;
        let values: Vec<Cow<'_, Value>> = rows
            .get(0)?
            .iter()
            .enumerate()
            .map(|(col, read)| edit::shown(&self.edit, row, col, read))
            .collect();
        Some(f(&values))
    }

    /// The cell being edited, its row as shown: the table's selection is cleared while it is.
    pub fn editing_cell(&self) -> Option<(usize, usize)> {
        let editing = self.editing.as_ref()?;
        Some((self.shown_row(editing.row)?, editing.col()?))
    }

    /// A column's menu opens, or the cells' one for none.
    pub fn menu_opens(&mut self, column: Option<usize>) {
        self.menu_col = column;
        self.menu_edit = self
            .editing
            .as_ref()
            .and_then(|editing| Some((editing.row, editing.col()?)));
    }

    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    /// The rows shown: sorted or filtered, those that came in later count once they are in
    /// their places; with the rows added, without those a save deleted.
    pub fn row_count(&self) -> usize {
        let base = self.base_count();
        match &self.layout {
            Some(layout) => layout.rows.len() + base.saturating_sub(layout.covered),
            None => base,
        }
    }

    /// The rows of the view, or the rows loaded without one.
    fn base_count(&self) -> usize {
        match &self.view {
            Some(view) => view.order.len(),
            None => self.loaded().min(self.end()),
        }
    }

    fn base_row(&self, at: usize) -> usize {
        self.view
            .as_ref()
            .and_then(|view| view.order.get(at))
            .map_or(at, |&row| row as usize)
    }

    /// The loaded rows the grid has taken in: sorted or filtered, those in their places,
    /// shown or not. Find searches these.
    pub fn taken(&self) -> usize {
        match &self.view {
            Some(view) => view.place.len(),
            None => self.loaded().min(self.end()),
        }
    }

    /// The row that shows at `shown`: as loaded, or added.
    pub fn row_at(&self, shown: usize) -> usize {
        match &self.layout {
            Some(layout) => match layout.rows.get(shown) {
                Some(&row) => row,
                None => self.base_row(shown - layout.rows.len() + layout.covered),
            },
            None => self.base_row(shown),
        }
    }

    /// The column of the scores of a search for similar points.
    pub fn score_col(&self) -> Option<usize> {
        Some(self.served.as_ref()?.score.as_ref()?.col)
    }

    /// The point of a row shown of a collection.
    pub fn point(&self, shown: usize) -> Option<PointId> {
        let id = self
            .columns()
            .iter()
            .position(|column| column.name == crate::point_filter::ID)?;
        self.with_shown_value(shown, id, |value| match value {
            Value::UInt(id) => Some(PointId::Number(*id)),
            Value::Uuid(id) => PointId::parse(id),
            _ => None,
        })?
    }

    /// Where the row `row` shows; `None` when a filter keeps it out or a save deleted it.
    pub fn shown_row(&self, row: usize) -> Option<usize> {
        self.places().shown(row)
    }

    /// Where a cell shows: Find goes through the cells in this order.
    pub fn place_of(&self, cell: (usize, usize)) -> (usize, usize) {
        self.places().of(cell)
    }

    fn places(&self) -> Places<'_> {
        Places {
            view: self.view.as_ref(),
            layout: self.layout.as_ref(),
            end: self.end(),
            pins: &self.pins,
        }
    }

    /// The number of the row at `shown`.
    pub fn number(&self, shown: usize) -> Number {
        let Some(layout) = &self.layout else {
            return Number::Row(shown);
        };
        match layout.rows.get(shown) {
            Some(&row) => {
                let above = layout.new_above[shown] as usize;
                if self.edit.is_new(row) {
                    Number::New(above)
                } else {
                    Number::Row(shown - above)
                }
            }
            None => Number::Row(shown - layout.new_count),
        }
    }

    /// New rows not saved, in the order they show: *New row 1* first.
    pub fn new_rows(&self) -> &[usize] {
        self.layout
            .as_ref()
            .map_or(&[][..], |layout| &layout.new_rows[..])
    }

    /// The number of `row` less one, for the engine: a row that does not show gets one past every
    /// row shown.
    pub fn engine_row(&self, row: usize) -> usize {
        match self.shown_row(row) {
            Some(shown) => match self.number(shown) {
                Number::Row(at) => at,
                Number::New(_) => row,
            },
            None if is_added(row) => row,
            None => self.row_count() + row,
        }
    }

    /// The rows saves added and read back, as the grid holds them, in the order they show: what a
    /// file of the rows loaded writes after them.
    pub fn saved_added_rows(&self) -> Vec<Row> {
        let Some(layout) = &self.layout else {
            return Vec::new();
        };
        layout
            .rows
            .iter()
            .filter(|row| is_added(**row))
            .filter_map(|&row| match self.edit.added(row) {
                Some(Added::Stored(values)) => Some(self.edit.current_row(row, values)),
                _ => None,
            })
            .collect()
    }

    /// The cells of rows added that show a value, for Find, which reads them as they show.
    pub fn added_cells(&self) -> Vec<(usize, usize)> {
        let Some(layout) = &self.layout else {
            return Vec::new();
        };
        let width = self.columns.len();
        layout
            .rows
            .iter()
            .filter(|row| is_added(**row))
            .flat_map(|&row| (0..width).map(move |col| (row, col)))
            .filter(|&(row, col)| self.shown_value(row, col).is_some())
            .collect()
    }

    /// The rows the grid shows that the database has: those loaded, less the rows a save deleted,
    /// with the rows saves added.
    pub fn database_rows(&self) -> usize {
        if self.is_cut() {
            return self.row_count() - self.new_rows().len();
        }
        let (added, gone) = self.edit.saved_rows();
        (self.loaded() + added).saturating_sub(gone)
    }

    /// Lays the rows added and the rows a save deleted over the rows of the view again.
    fn relayout(&mut self) {
        let chains = self.edit.chains();
        let gone = self.edit.gone_rows();
        let first = self.first();
        if chains.is_empty() && gone.is_empty() && first == 0 {
            self.layout = None;
            return;
        }
        let places = Places {
            view: self.view.as_ref(),
            layout: None,
            end: self.end(),
            pins: &self.pins,
        };
        let count = self.base_count();
        let in_base = |row: usize| places.base(row).filter(|&at| at < count);
        let mut top: Vec<usize> = Vec::new();
        let mut under: HashMap<usize, &[usize]> = HashMap::new();
        for (anchor, rows) in chains {
            match anchor.and_then(in_base) {
                Some(at) => {
                    under.insert(at, rows);
                }
                // Above every row, or under a row that does not show.
                None => top.extend(rows),
            }
        }
        let covered = gone
            .iter()
            .filter_map(|&row| in_base(row))
            .chain(under.keys().copied())
            .max()
            .map_or(0, |at| at + 1)
            .max(first.min(count));
        let added: usize = chains.values().map(Vec::len).sum();
        let mut layout = Layout {
            rows: Vec::with_capacity(covered + added),
            covered,
            base_at: Vec::with_capacity(covered),
            added_at: HashMap::with_capacity(added),
            new_above: Vec::with_capacity(covered + added),
            new_count: 0,
            new_rows: Vec::new(),
        };
        let edit = &self.edit;
        let add = |layout: &mut Layout, row: usize| {
            if gone.contains(&row) {
                return;
            }
            layout.added_at.insert(row, layout.rows.len() as u32);
            layout.new_above.push(layout.new_count as u32);
            layout.rows.push(row);
            if edit.is_new(row) {
                layout.new_rows.push(row);
                layout.new_count += 1;
            }
        };
        for &row in &top {
            add(&mut layout, row);
        }
        for at in 0..covered {
            let row = self.base_row(at);
            if at < first || gone.contains(&row) {
                layout.base_at.push(HIDDEN);
            } else {
                layout.base_at.push(layout.rows.len() as u32);
                layout.new_above.push(layout.new_count as u32);
                layout.rows.push(row);
            }
            if let Some(rows) = under.get(&at) {
                for &row in *rows {
                    add(&mut layout, row);
                }
            }
        }
        self.layout = Some(layout);
    }

    /// Counts the filters applied: Find finds again when it changes.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Cells Find found, put in the order the cells show, without those a filter keeps out;
    /// Find stays at the cell it is at.
    pub fn add_found(&mut self, cells: Vec<(usize, usize)>) {
        let places = Places {
            view: self.view.as_ref(),
            layout: self.layout.as_ref(),
            end: self.end(),
            pins: &self.pins,
        };
        self.found
            .add(cells, |row| places.shows(row), |cell| places.of(cell));
    }

    /// Cells whose text changed, with whether they match now: they join Found or leave it.
    /// Find goes on from the cell it was at, as in the editor, whether or not that cell still
    /// has a match.
    pub fn refound(&mut self, cells: impl IntoIterator<Item = ((usize, usize), bool)>) {
        let places = Places {
            view: self.view.as_ref(),
            layout: self.layout.as_ref(),
            end: self.end(),
            pins: &self.pins,
        };
        let place = |cell| places.of(cell);
        let found = &mut self.found;
        let current = found.current.map(|at| found.cells[at]);
        for (cell, hit) in cells {
            let hit = hit && places.shows(cell.0);
            match (
                found
                    .cells
                    .binary_search_by_key(&place(cell), |&found| place(found)),
                hit,
            ) {
                (Err(at), true) => found.cells.insert(at, cell),
                (Ok(at), false) => {
                    found.cells.remove(at);
                }
                _ => {}
            }
        }
        found.current = current.and_then(|cell| {
            let next = found
                .cells
                .partition_point(|&found| place(found) < place(cell));
            (!found.cells.is_empty()).then(|| next % found.cells.len())
        });
    }

    /// What the head of a column says under its name, without a search.
    pub fn under_name(&self, col: usize) -> String {
        let documents = self
            .buffer
            .as_ref()
            .and_then(|buffer| buffer.document_columns().get(col));
        let column = self.columns.get(col);
        column.map_or_else(String::new, |column| {
            under_name(column, documents).into_owned()
        })
    }

    /// The rows are documents, where a key can be missing.
    pub fn has_documents(&self) -> bool {
        let buffer = self.buffer.as_ref();
        buffer.is_some_and(|buffer| !buffer.document_columns().is_empty())
    }

    /// The document of the row loaded as `row` does not have the key of this column, which is not
    /// a key whose value is NULL.
    pub fn is_missing(&self, row: usize, col: usize) -> bool {
        self.document_of(row)
            .is_some_and(|(buffer, row)| buffer.rows(row..row + 1).is_missing(0, col))
    }

    fn rows(&self, range: Range<usize>) -> Option<RowsView> {
        self.buffer.as_ref().map(|buffer| buffer.rows(range))
    }

    /// What the result's run reports: more rows may come as the grid scrolls while it reads;
    /// all of them are loaded once it is done.
    pub fn set_state(&mut self, state: &RunState) {
        self.more = *state == RunState::Reading;
        self.whole = *state == RunState::Done;
        if !self.more {
            self.run = None;
        }
    }

    pub fn whole(&self) -> bool {
        self.whole && !self.is_cut()
    }

    pub fn loaded(&self) -> usize {
        self.buffer.as_ref().map_or(0, |buffer| buffer.len())
    }

    /// More rows can be read from the server.
    pub fn more(&self) -> bool {
        self.more
    }

    /// Load 1,000 More, under a sorted or filtered grid.
    pub fn load_more_rows(&self) {
        if let Some(run) = &self.run {
            run.want_rows(self.loaded() + MORE_ROWS);
        }
    }

    fn ask_for_more(&self, cx: &mut App) {
        self.load_more_rows();
        if let Some(on_more) = self.on_more.clone() {
            cx.defer(move |cx| on_more(cx));
        }
    }

    /// A save deleted every row loaded: with none left to scroll, the next ones come by themselves.
    fn fill(&self, cx: &mut App) {
        if self.more && self.row_count() == 0 {
            self.ask_for_more(cx);
        }
    }

    pub fn buffer(&self) -> Option<Arc<ResultBuffer>> {
        self.buffer.clone()
    }

    /// The text a cell shows, for Find: `None` for NULL, which is not the text `NULL`.
    pub fn shown_text(&self, row: usize, col: usize) -> Option<String> {
        match self.shown_value(row, col)? {
            Value::Null => None,
            value => {
                let mut scratch = String::new();
                Some(value_text(&value, &mut scratch).to_owned())
            }
        }
    }

    pub fn selected_rows(&self) -> &BTreeSet<usize> {
        &self.rows
    }

    /// The table selected a cell, row as shown and column as the table counts them, or none.
    pub fn set_picked(&mut self, cell: Option<(usize, usize)>) {
        self.picked = cell;
    }

    pub fn clear_rows(&mut self) {
        self.rows.clear();
        self.anchor = None;
    }

    /// The table's selection was cleared: by a pick of rows, which stays, or by the user.
    pub fn selection_cleared(&mut self) {
        if !std::mem::take(&mut self.keeps_rows) {
            self.clear_rows();
        }
    }

    pub fn select_one(&mut self, row: usize) {
        self.rows = BTreeSet::from([row]);
        self.anchor = Some(row);
    }

    /// The picked rows that show, by row as shown, in the order they show: what Copy and
    /// Export Selection take.
    pub fn picked_shown(&self) -> Vec<usize> {
        let mut shown: Vec<usize> = self
            .rows
            .iter()
            .filter_map(|&row| self.shown_row(row))
            .collect();
        shown.sort_unstable();
        shown
    }

    /// `⌘A`: every row shown is picked, and the table's own selection goes.
    pub fn select_all(table: &mut TableState<Self>, cx: &mut Context<TableState<Self>>) {
        let grid = table.delegate_mut();
        grid.clear_block();
        grid.rows = (0..grid.row_count()).map(|at| grid.row_at(at)).collect();
        grid.anchor = None;
        grid.keeps_rows = true;
        table.clear_selection(cx);
        cx.notify();
    }

    /// `Esc` and × of the bar: the rows picked, or the block of cells. `false` with neither: the
    /// key goes on.
    pub fn clear_picked(table: &mut TableState<Self>, cx: &mut Context<TableState<Self>>) -> bool {
        if table.delegate_mut().clear_block() {
            cx.notify();
            return true;
        }
        if table.delegate().rows.is_empty() {
            return false;
        }
        table.delegate_mut().clear_rows();
        cx.notify();
        true
    }

    /// A click on a row number: alone it picks the row, with Shift the rows shown from the
    /// last pick, with ⌘ (Ctrl on Linux) it adds or takes away the row.
    fn pick_row(&mut self, shown: usize, shift: bool, one_more: bool) {
        self.clear_block();
        let row = self.row_at(shown);
        if shift && let Some(from) = self.anchor.and_then(|anchor| self.shown_row(anchor)) {
            self.rows = (from.min(shown)..=from.max(shown))
                .map(|at| self.row_at(at))
                .collect();
        } else if one_more {
            if !self.rows.remove(&row) {
                self.rows.insert(row);
            }
            self.anchor = Some(row);
        } else {
            self.select_one(row);
        }
    }

    pub fn column_name(&self, ix: usize) -> &str {
        self.columns
            .get(ix)
            .map_or("", |column| column.name.as_str())
    }
}

impl TableDelegate for ResultGrid {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len() + 1
    }

    fn rows_count(&self, _: &App) -> usize {
        self.row_count()
    }

    fn column(&self, col_ix: usize, cx: &App) -> Column {
        if col_ix == 0 {
            return Column::new("#", "")
                .width(ROW_NUMBERS)
                .fixed_left()
                .resizable(false)
                .movable(false)
                .selectable(false)
                .paddings(Edges::all(px(0.)))
                .text_right();
        }
        let ix = self.pins.col_at(col_ix - 1);
        let size = self.sized.get(ix).copied().unwrap_or_else(|| {
            let fits = width(self.widths.get(ix).copied().unwrap_or_default(), cx);
            if self.pins.has(ix) {
                self.pinned_width(ix, fits, cx)
            } else {
                fits
            }
        });
        let mut column = Column::new(format!("c{ix}"), self.column_name(ix).to_owned())
            .width(size)
            .min_width(px(MIN_WIDTH))
            .max_width(px(1200.))
            .paddings(Edges::all(px(0.)))
            .movable(false);
        if self.pins.has(ix) {
            column = column.fixed_left();
        }
        if self.right.get(ix).copied().unwrap_or(false) {
            column.text_right()
        } else {
            column
        }
    }

    /// Drawn on each frame: how wide the grid is, and where its columns have scrolled to.
    fn render_header(
        &mut self,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        self.scrolled = self.scroll.offset().x;
        let drawn = self.drawn.clone();
        div()
            .id("header")
            // The table opens a menu of its own, empty here, which takes the keys from the
            // column's menu.
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                canvas(
                    move |at, _, _| drawn.set(Some(at.size.width)),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let tokens = tokens(cx);
        let Some(ix) = self.result_col(col_ix) else {
            return div().into_any_element();
        };
        let Some(column) = self.columns.get(ix) else {
            return div().into_any_element();
        };
        let icon = if self.edit.is_key(ix) {
            Some((IconName::KeyRound, "column-key"))
        } else {
            match self.edit.read_only(ix) {
                Some(ReadOnlyColumn::Computed) => {
                    Some((IconName::SquareFunction, "column-computed"))
                }
                Some(ReadOnlyColumn::Binary) => Some((IconName::Binary, "column-binary")),
                _ => None,
            }
        };
        let read_only = self.edit.read_only(ix).is_some();
        let arrows = self.sort();
        let sort = arrows
            .iter()
            .position(|sort| sort.col == ix)
            .map(|at| (at, arrows[at].direction));
        let numbered = arrows.len() > 1;
        let filtered = self.filter.iter().any(|condition| condition.col == ix)
            || self
                .served
                .as_ref()
                .is_some_and(|served| served.filtered.contains(&ix));
        let pinned = self.pins.has(ix);
        let score = self
            .served
            .as_ref()
            .and_then(|served| served.score.clone())
            .filter(|score| score.col == ix);
        let menu = self.menu_col == Some(ix);
        let filter_box = self
            .filter_box
            .as_ref()
            .filter(|open| open.col == ix && open.under == Under::Header)
            .map(|open| open.view.clone());
        let described = sort
            .map(|(at, direction)| match direction {
                Direction::Ascending => format!("ascending {}", at + 1),
                Direction::Descending => format!("descending {}", at + 1),
            })
            .into_iter()
            .chain(filtered.then(|| "filtered".to_owned()))
            .chain(pinned.then(|| "pinned".to_owned()))
            .chain(score.as_ref().map(|score| score.tip.to_string()))
            .collect::<Vec<_>>()
            .join(", ");
        let under = match &score {
            Some(score) => score.measure.clone(),
            None => self.under_name(ix).into(),
        };
        v_flex()
            .id(("column-head", ix))
            .test_support()
            .when(!described.is_empty(), |this| {
                this.aria_description(described)
            })
            .size_full()
            .justify_center()
            .pl(CELL_X)
            .overflow_hidden()
            .text_size(px(TEXT_SM))
            .font_weight(FontWeight::SEMIBOLD)
            .line_height(relative(1.25))
            .when(read_only, |this| this.text_color(color(tokens.fg2)))
            .when(menu, |this| {
                this.border_b_2().border_color(color(tokens.accent))
            })
            .on_click(cx.listener(move |table, event: &ClickEvent, window, cx| {
                cx.stop_propagation();
                Self::click_header(table, ix, event.modifiers().shift, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |table, _: &MouseDownEvent, _, _| {
                    if table.delegate().listing.is_none() {
                        table.delegate_mut().header_menu = Some(ix);
                    }
                }),
            )
            .child(
                h_flex()
                    .gap(px(4.))
                    .min_w_0()
                    .when_some(icon, |this, (icon, id)| {
                        this.child(
                            div().id((id, ix)).flex_none().test_support().child(
                                Icon::new(icon)
                                    .size(px(ICON_SM))
                                    .text_color(color(tokens.fg2)),
                            ),
                        )
                    })
                    .child(div().min_w_0().truncate().child(column.name.clone()))
                    .when_some(sort, |this, (at, direction)| {
                        this.child(
                            Icon::new(match direction {
                                Direction::Ascending => IconName::ArrowUp,
                                Direction::Descending => IconName::ArrowDown,
                            })
                            .size(px(ICON_XS))
                            .flex_none()
                            .text_color(color(tokens.fg)),
                        )
                        .when(numbered, |this| {
                            this.child(
                                div()
                                    .flex_none()
                                    .text_size(px(TEXT_XS))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(color(tokens.fg2))
                                    .child((at + 1).to_string()),
                            )
                        })
                    })
                    .when(filtered, |this| {
                        this.child(
                            div().id(("column-filtered", ix)).test_support().child(
                                Icon::new(IconName::Funnel)
                                    .size(px(ICON_XS))
                                    .flex_none()
                                    .text_color(color(tokens.fg)),
                            ),
                        )
                    })
                    .when(pinned, |this| {
                        this.child(
                            div().id(("column-pinned", ix)).test_support().child(
                                Icon::new(IconName::Pin)
                                    .size(px(ICON_XS))
                                    .flex_none()
                                    .text_color(color(tokens.fg2)),
                            ),
                        )
                    }),
            )
            .when(!under.is_empty(), |this| {
                this.child(
                    div()
                        .truncate()
                        .font_family(code_font(cx))
                        .text_size(px(TEXT_XS))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(color(tokens.fg2))
                        .child(under),
                )
            })
            .when_some(score.filter(|_| filter_box.is_none()), |this, score| {
                this.tooltip(crate::ui::tooltip::Tooltip::new("score-tip", score.tip).build())
            })
            .when_some(filter_box, |this, filter_box| {
                this.child(crate::filter_box::under(filter_box))
            })
            .into_any_element()
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let row = self.row_at(row_ix);
        let picked = self.rows.contains(&row) || self.is_kept(row);
        let tokens = tokens(cx);
        div().id(("row", row_ix)).map(|this| {
            if picked {
                this.bg(color(tokens.sel))
            } else if self.edit.is_new(row) {
                this.bg(color(tokens.edit))
            } else {
                this
            }
        })
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let tokens = tokens(cx);
        let at = row_ix;
        let row_ix = self.row_at(at);
        if col_ix == 0 {
            let number = self.number(at);
            let new = matches!(number, Number::New(_));
            let deleted = self.edit.is_deleted(row_ix);
            let changed = !new && !deleted && self.edit.row_changed(row_ix);
            let refused = deleted && self.edit.failed == Some(row_ix);
            let (fg, bar) = if new {
                (tokens.ok, Some(tokens.ok))
            } else if deleted {
                (tokens.fg2, Some(tokens.err))
            } else if changed {
                (tokens.fg, Some(tokens.warn))
            } else {
                (tokens.fg2, None)
            };
            return h_flex()
                .id(("row-number", at))
                .size_full()
                .justify_end()
                .px(CELL_X)
                .text_size(px(TEXT_XS))
                .text_color(color(fg))
                .when_some(bar, |this, bar| {
                    this.border_l(px(3.)).border_color(color(bar))
                })
                .when(refused, |this| {
                    this.border_1().border_color(color(tokens.err))
                })
                .child(number.text())
                .on_click(cx.listener(move |table, event: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    let shift = event.modifiers().shift;
                    let one_more = event.modifiers().secondary(cx);
                    table.delegate_mut().pick_row(at, shift, one_more);
                    if !shift && !one_more {
                        table.set_selected_row(at, cx);
                    } else {
                        table.delegate_mut().keeps_rows = true;
                        table.clear_selection(cx);
                    }
                    cx.notify();
                }))
                .into_any_element();
        }
        let col = self.pins.col_at(col_ix - 1);
        let editing = self.editing.as_ref();
        let area = match editing.filter(|it| it.is_cell(row_ix, col)) {
            Some(Editing {
                field: Field::Line(input),
                typed,
                ..
            }) => return self.render_editor(input, typed.as_ref(), cx),
            Some(Editing {
                field: Field::Area(area),
                typed,
                ..
            }) => Some(self.render_area(area, typed.as_ref(), cx)),
            None => None,
        };
        let added = self.edit.added(row_ix);
        let new = added == Some(&Added::New);
        // Saved and not read back, or marked to delete: what it shows is not what the
        // database has.
        let faded = matches!(added, Some(Added::Unread(_))) || self.edit.is_deleted(row_ix);
        let deleted = self.edit.is_deleted(row_ix);
        let value = self.shown_value(row_ix, col);
        if value.is_none() && !new && !matches!(added, Some(Added::Unread(_))) {
            return div().into_any_element();
        }
        let edited = !new && self.edit.is_edited(row_ix, col);
        let path = self
            .has_documents()
            .then(|| self.path(col).unwrap_or_default());
        let failed = self.edit.is_refused(row_ix, col, path);
        let read = (edited && self.has_documents()).then(|| self.read_of(row_ix));
        let changed = read
            .flatten()
            .and_then(|(read, at)| self.edit.changed_by_others(row_ix, col, (&read, at)));
        let read_only = self.edit.read_only(col).is_some();
        let found = self.found.at((row_ix, col), self.places()).map(|current| {
            let tint = if current {
                tokens.find_cur
            } else {
                tokens.find
            };
            color(solid(tint, tokens.bg))
        });
        let in_block = self.block.is_some_and(|block| block.has((at, col_ix)));
        let cell = h_flex()
            .relative()
            .size_full()
            .px(CELL_X)
            .when(in_block, |this| this.bg(color(tokens.sel_strong)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |table, event: &MouseDownEvent, _, cx| {
                    Self::press(table, (at, col_ix), event.modifiers.shift, cx);
                }),
            )
            .on_mouse_move(cx.listener(move |table, event: &MouseMoveEvent, _, cx| {
                if table.delegate().drag.is_some() {
                    let held = event.pressed_button == Some(MouseButton::Left);
                    Self::drag_over(table, (at, col_ix), held, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|table, _: &MouseUpEvent, _, _| table.delegate_mut().drag_ended()),
            )
            .when(edited && !deleted, |this| {
                this.bg(color(tokens.edit))
                    .border_l(px(2.))
                    .border_color(color(tokens.warn))
            })
            .when_some(found, |this, tint| this.bg(tint))
            .when(failed, |this| {
                this.border_1().border_color(color(tokens.err))
            })
            .when(deleted, |this| this.line_through())
            .when_some(area, |this, area| {
                this.child(
                    div()
                        .absolute()
                        .inset_0()
                        .border_2()
                        .border_color(color(tokens.accent)),
                )
                .child(area)
            })
            .when_some(changed, |this, text| {
                let tip = crate::ui::tooltip::Tooltip::new("changed-tip", text);
                this.child(
                    div()
                        .id(("changed", at * self.columns.len() + col))
                        .absolute()
                        .inset_0()
                        .tooltip(tip.build()),
                )
            });
        let Some(value) = value else {
            let unset = self.edit.unset(col);
            let required = unset == Unset::Required && new;
            return cell
                .text_size(px(TEXT_XS))
                .italic()
                .text_color(color(if required { tokens.err } else { tokens.fg2 }))
                .child(
                    div()
                        .when(required, |this| {
                            this.border_b_1().border_color(color(tokens.err))
                        })
                        .child(unset_text(unset)),
                )
                .into_any_element();
        };
        if let Some(listing) = &self.listing {
            return listing_cell(cell, listing, row_ix, col, &value, cx);
        }
        if matches!(value, Value::Null) {
            let missing = self.is_missing(row_ix, col);
            let cell = cell.text_color(color(tokens.fg2));
            let cell = match missing {
                true => cell.child(MISSING),
                false => cell.text_size(px(TEXT_XS)).italic().child("NULL"),
            };
            if !self.has_documents() {
                return cell.into_any_element();
            }
            let tip = match missing || self.linked(col).is_none() {
                true => absent_tip(&self.columns[col].name, missing),
                false => crate::ui::tooltip::Tooltip::new("absent-tip", t!("link.is_null")),
            };
            return cell
                .child(
                    div()
                        .id(("absent", at * self.columns.len() + col))
                        .absolute()
                        .inset_0()
                        .tooltip(tip.build()),
                )
                .into_any_element();
        }
        let mut scratch = String::new();
        let text = shown(&value, &mut scratch).into_owned();
        let cell = cell
            .font_family(code_font(cx))
            .text_size(px(code_text_sm(cx)))
            .when(read_only || faded, |this| {
                this.text_color(color(tokens.fg2))
            });
        let foreign = || self.links.ready().is_some_and(|links| links.is_key(col));
        if !new && !faded && (foreign() || self.linked(col).is_some()) {
            let picked = self.picked == Some((at, col_ix));
            return self.key_cell(cell, text, (at, col_ix), picked, edited, cx);
        }
        cell.child(div().w_full().truncate().child(text))
            .into_any_element()
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        let row = self.row_at(row_ix);
        if col_ix == 0 {
            let number = self.number(row_ix).text();
            if self.edit.is_deleted(row) {
                return Some(t!("edit.to_delete", row = number).into());
            }
            return Some(number.into());
        }
        let col = self.result_col(col_ix)?;
        let Some(value) = self.shown_value(row, col) else {
            return is_added(row).then(|| unset_text(self.edit.unset(col)));
        };
        if self.is_missing(row, col) {
            return Some(MISSING.into());
        }
        let mut scratch = String::new();
        Some(value_text(&value, &mut scratch).to_owned().into())
    }

    fn has_more(&self, _: &App) -> bool {
        match self.lacks(Side::After) {
            true => self.comes_back(),
            false => self.more && (!self.arranged() || self.armed),
        }
    }

    /// At most a quarter of the rows: with `AHEAD` alone, the first batch of 200 would ask for
    /// more before any scrolling.
    fn load_more_threshold(&self) -> usize {
        (self.row_count() / 4).min(AHEAD)
    }

    fn visible_rows_changed(
        &mut self,
        rows: Range<usize>,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if self.anchored == Some(rows.start) {
            self.anchored = None;
            return;
        }
        if self.lacks(Side::Before) && rows.start < AHEAD {
            self.ask_back(Side::Before, cx);
        }
        if self.arranged() && !self.armed {
            self.armed = true;
            cx.notify();
        }
    }

    fn load_more(&mut self, _: &mut Window, cx: &mut Context<TableState<Self>>) {
        if self.lacks(Side::After) {
            return self.ask_back(Side::After, cx);
        }
        if self.arranged() {
            self.armed = false;
        }
        self.ask_for_more(cx);
    }

    /// A cell of a new row left to the server copies as nothing: its value is not known yet.
    fn cell_text(&self, row_ix: usize, col_ix: usize, _: &App) -> String {
        match self
            .result_col(col_ix)
            .and_then(|col| self.shown_value(self.row_at(row_ix), col))
        {
            Some(Value::Null) | None => String::new(),
            Some(value) => {
                let mut scratch = String::new();
                value_text(&value, &mut scratch).to_owned()
            }
        }
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let text = self
            .served
            .as_ref()
            .filter(|_| self.whole)
            .map(|served| served.empty.clone());
        div().size_full().when_some(text, |this, text| {
            this.child(
                div()
                    .id("data-empty")
                    .test_support()
                    .aria_label(text.clone())
                    .h(px(72.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(color(tokens(cx).fg2))
                    .child(text),
            )
        })
    }
}

/// Pinned columns.
impl ResultGrid {
    pub fn pins(&self) -> &Pins {
        &self.pins
    }

    /// The column the table counts as `col_ix`; none for the row numbers.
    pub fn result_col(&self, col_ix: usize) -> Option<usize> {
        Some(self.pins.col_at(col_ix.checked_sub(1)?))
    }

    /// What the table counts the column `col` as.
    pub fn table_col(&self, col: usize) -> usize {
        self.pins.place(col) + 1
    }

    /// The cell selected: its row as shown, its column of the result.
    pub fn selected_cell(table: &TableState<Self>) -> Option<(usize, usize)> {
        let (row, col) = table.selected_cell()?;
        Some((row, table.delegate().result_col(col)?))
    }

    /// The one row picked as a whole, as shown.
    pub fn picked_row(table: &TableState<Self>) -> Option<usize> {
        let grid = table.delegate();
        if Self::selected_cell(table).or(grid.editing_cell()).is_some() {
            return None;
        }
        // As `ResultGrid::pick`, without listing the rows: the panel asks on each frame.
        match grid.rows.len() {
            1 => grid.rows.first().and_then(|&row| grid.shown_row(row)),
            0 => table.selected_row().or_else(|| {
                let number = table.selected_cell().filter(|&(_, col)| col == 0);
                number.map(|(row, _)| row)
            }),
            _ => None,
        }
    }

    fn select_cell(
        table: &mut TableState<Self>,
        (shown, col): (usize, usize),
        cx: &mut Context<TableState<Self>>,
    ) {
        let col = table.delegate().table_col(col);
        table.set_selected_cell(shown, col, cx);
    }

    fn reveal(
        table: &mut TableState<Self>,
        (shown, col): (usize, usize),
        cx: &mut Context<TableState<Self>>,
    ) {
        table.scroll_to_row(shown, cx);
        Self::show_column(table, col, cx);
    }

    /// Scrolls to a cell, its row as loaded, and selects it, if its row shows.
    pub fn go_to(
        table: &mut TableState<Self>,
        (row, col): (usize, usize),
        cx: &mut Context<TableState<Self>>,
    ) {
        if let Some(shown) = table.delegate().shown_row(row) {
            Self::reveal(table, (shown, col), cx);
            Self::select_cell(table, (shown, col), cx);
        }
    }

    /// The table selected a cell, and scrolled to it when it was clicked or the keys went to it:
    /// for one in a pinned column the others go back to where they were.
    pub fn hold_scroll(&self, col_ix: usize) {
        if self
            .result_col(col_ix)
            .is_some_and(|col| self.pins.has(col))
        {
            let mut offset = self.scroll.offset();
            offset.x = self.scrolled;
            self.scroll.set_offset(offset);
        }
    }

    /// Where the line between the pinned columns and the others ends: as wide as the pinned
    /// columns with the row numbers, as high as the header and the rows. None without a pin.
    pub fn pinned_part(
        table: &TableState<Self>,
        header: Pixels,
        row: Pixels,
    ) -> Option<Size<Pixels>> {
        let grid = table.delegate();
        (!grid.pins.is_empty()).then(|| {
            size(
                (0..=grid.pins.len())
                    .filter_map(|ix| table.col_width(ix))
                    .sum(),
                header + row * grid.row_count() as f32,
            )
        })
    }

    /// What is being done to the rows of a listing, over their last cells. Where those have not
    /// the room, it starts further left, so that Stop is in sight without scrolling.
    pub fn work_rows(
        table: &TableState<Self>,
        header: Pixels,
        row: Pixels,
        cx: &App,
    ) -> Option<Div> {
        let grid = table.delegate();
        let listing = grid.listing.as_ref()?;
        let widths =
            |cols: Range<usize>| -> Pixels { cols.filter_map(|col| table.col_width(col)).sum() };
        let list = &table.vertical_scroll_handle.0.borrow().base_handle;
        let across = table.horizontal_scroll_handle.offset().x;
        let end = across + widths(0..grid.columns.len() + 1);
        let end = grid.drawn.get().map_or(end, |drawn| end.min(drawn));
        let rows = listing.work.iter().map(|(&ix, work)| {
            let start = (across + widths(0..grid.table_col(work.from))).max(px(0.));
            h_flex()
                .absolute()
                .left_0()
                .right_0()
                .top(list.offset().y + row * ix as f32)
                .child(div().w(start).min_w_0())
                .child(
                    work_row(work, ix, row - px(1.), cx)
                        .flex_none()
                        .min_w((end - start).max(px(0.))),
                )
        });
        let rows: Vec<Div> = rows.collect();
        (!rows.is_empty()).then(|| {
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(header)
                .bottom_0()
                .overflow_hidden()
                .children(rows)
        })
    }

    /// The width of `col` once pinned, `now` wide before: its name keeps room for the pin,
    /// unless the column was dragged too narrow for the name already.
    fn pinned_width(&self, col: usize, now: Pixels, cx: &App) -> Pixels {
        let name = self.column_name(col).chars().count();
        if now < width(name, cx) {
            now
        } else {
            now.max(width(name + MARK_CHARS, cx))
        }
    }

    /// Whether the pinned columns, with the row numbers, take at most half the grid once `col`
    /// is pinned too.
    pub fn pin_fits(table: &TableState<Self>, col: usize, cx: &App) -> bool {
        let grid = table.delegate();
        let Some(drawn) = grid.drawn.get() else {
            return true;
        };
        let pinned: Pixels = (0..=grid.pins.len())
            .filter_map(|ix| table.col_width(ix))
            .sum();
        let now = table.col_width(grid.table_col(col)).unwrap_or_default();
        pinned + grid.pinned_width(col, now, cx) <= drawn / 2.
    }

    /// Pin Column and Unpin Column. The cell selected, the cell being edited, the widths and how
    /// far the other columns have scrolled stay.
    pub fn pin_column(
        table: &mut TableState<Self>,
        col: usize,
        pinned: bool,
        cx: &mut Context<TableState<Self>>,
    ) {
        let selected = Self::selected_cell(table);
        let grid = table.delegate();
        let mut widths: Vec<Pixels> = (0..grid.columns.len())
            .filter_map(|col| table.col_width(grid.table_col(col)))
            .collect();
        if let Some(width) = widths.get_mut(col).filter(|_| pinned) {
            *width = grid.pinned_width(col, *width, cx);
        }
        let grid = table.delegate_mut();
        grid.clear_block();
        grid.sized = widths;
        grid.pins.set(col, pinned);
        grid.found.reorder(Places {
            view: grid.view.as_ref(),
            layout: grid.layout.as_ref(),
            end: grid.end(),
            pins: &grid.pins,
        });
        Self::columns_moved(table, selected, cx);
    }

    /// The table draws its columns again, some at other places; `selected` is where its selected
    /// cell is now.
    fn columns_moved(
        table: &mut TableState<Self>,
        selected: Option<(usize, usize)>,
        cx: &mut Context<TableState<Self>>,
    ) {
        table.refresh(cx);
        if let Some(cell) = selected {
            Self::select_cell(table, cell, cx);
        } else if table.right_clicked_cell().is_some() && table.delegate().rows.is_empty() {
            // The frame of the cell whose menu was open last would stand on another column now;
            // only a cell selected takes it away.
            let selection = table.selection();
            table.set_selected_cell(0, 0, cx);
            table.set_selection(selection, cx);
        }
        cx.notify();
    }

    /// The same documents with other columns, those of `buffer`. The rows stay where they are; the
    /// row or the cell selected, the pins and the widths stay with their columns.
    pub fn set_columns(
        table: &mut TableState<Self>,
        buffer: Arc<ResultBuffer>,
        served: Served,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate();
        let Some(before) = grid.buffer.clone() else {
            return;
        };
        let mut next = Self::new(buffer.clone(), None);
        next.served = Some(served);
        next.widen_for_marks();
        let old = before.document_columns();
        let from: Vec<Option<usize>> = buffer
            .document_columns()
            .iter()
            .map(|column| old.iter().position(|known| known.path == column.path))
            .collect();
        let sized = from.iter().zip(&next.widths).map(|(from, fits)| {
            let kept = from.and_then(|col| table.col_width(grid.table_col(col)));
            kept.unwrap_or_else(|| width(*fits, cx))
        });
        let sized = sized.collect();
        let mut pins = Pins::default();
        for (col, from) in from.iter().enumerate() {
            pins.set(col, from.is_some_and(|from| grid.pins.has(from)));
        }
        let selected = Self::selected_cell(table);
        let moved = selected.and_then(|(row, col)| {
            let col = from.iter().position(|from| *from == Some(col))?;
            Some((row, col))
        });

        let grid = table.delegate_mut();
        grid.clear_block();
        grid.found.clear();
        // Find looks through the columns there are now.
        grid.epoch += 1;
        grid.columns = next.columns;
        grid.widths = next.widths;
        grid.right = next.right;
        grid.buffer = next.buffer;
        grid.served = next.served;
        grid.sized = sized;
        grid.pins = pins;
        grid.menu_col = None;
        grid.filter_box = None;
        grid.move_documents(&from);
        if selected.is_some() && moved.is_none() {
            table.clear_selection(cx);
        }
        Self::columns_moved(table, moved, cx);
    }

    /// Scrolls the columns until `col` is in view. A pinned one always is, and the table asked for
    /// it would scroll the others back to their first.
    pub fn show_column(
        table: &mut TableState<Self>,
        col: usize,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate();
        if !grid.pins.has(col) {
            let col = grid.table_col(col);
            table.scroll_to_col(col, cx);
        }
    }

    /// The pins of this result, for the next one at its place.
    pub fn pin_names(&self) -> Vec<PinName> {
        self.pins.names(&self.columns)
    }

    /// Pins the columns that `names` name, before the table asks for them.
    pub fn pin_named(&mut self, names: &[PinName]) {
        self.pins = Pins::named(names, &self.columns);
    }
}

/// The word in an empty cell of a new row.
fn unset_text(unset: Unset) -> SharedString {
    match unset {
        Unset::Auto => t!("edit.unset_auto"),
        Unset::Generated => t!("edit.unset_generated"),
        Unset::Default => t!("edit.unset_default"),
        Unset::Required => t!("edit.unset_required"),
    }
    .into()
}

/// A cell of a part of Properties: dim in a row that is off and where the server keeps the value
/// from the account; a table name has a dashed line, and an arrow once picked.
fn listing_cell(
    cell: Div,
    listing: &Listing,
    row: usize,
    col: usize,
    value: &Value,
    cx: &mut Context<TableState<ResultGrid>>,
) -> AnyElement {
    let tokens = tokens(cx);
    if listing.work.get(&row).is_some_and(|work| col >= work.from) {
        return cell.bg(color(tokens.run)).into_any_element();
    }
    let mut scratch = String::new();
    let text = match value {
        Value::Null => String::new(),
        value => shown(value, &mut scratch).into_owned(),
    };
    let dim = listing.dim.get(row).copied().unwrap_or(false) || text == crate::table_parts::HIDDEN;
    let link = listing.links.contains(&col) && !text.is_empty();
    let picked = link && listing.picked == Some((row, col + 1));
    cell.font_family(code_font(cx))
        .text_size(px(code_text_sm(cx)))
        .when(dim, |this| this.text_color(color(tokens.fg2)))
        .map(|this| {
            if link {
                this.gap(px(4.)).child(
                    div()
                        .min_w_0()
                        .truncate()
                        .border_b_1()
                        .border_dashed()
                        .border_color(color(tokens.fg2))
                        .child(text),
                )
            } else {
                this.child(div().w_full().truncate().child(text))
            }
        })
        .when(picked, |this| {
            this.child(
                div()
                    .id(("follow-key", row))
                    .flex_none()
                    .test_support()
                    .cursor_pointer()
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(crate::FollowForeignKey), cx)
                    })
                    .child(
                        Icon::new(IconName::ArrowRight)
                            .size(px(ICON_XS))
                            .text_color(color(tokens.accent)),
                    ),
            )
        })
        .into_any_element()
}

/// How far the work on a row is, and Stop.
fn work_row(work: &RowWork, row: usize, height: Pixels, cx: &App) -> Div {
    let tokens = tokens(cx);
    let said: SharedString = match work.time.is_empty() {
        true => work.text.clone(),
        false => format!("{} · {}", work.text, work.time).into(),
    };
    let bar = work.done.map(|done| crate::ui::progress::bar(done, cx));
    let far = h_flex()
        .id(("row-work", row))
        .test_support()
        .aria_label(said)
        .flex_1()
        .gap(px(8.))
        .child(crate::ui::spinner::waiting(work.text.clone(), cx))
        .children(bar.map(|bar| bar.w(px(60.))))
        .child(div().flex_none().child(work.time.clone()));
    let stop = work.stop.as_ref().map(|stop| {
        let on_stop = Rc::clone(&stop.on_stop);
        let button = crate::ui::button::small(("row-stop", row), t!("indexes.stop"))
            .outline()
            .h(height - px(2.))
            .disabled(stop.stopping);
        button.on_click(move |_, window, cx| on_stop(window, cx))
    });
    h_flex()
        .h(height)
        .px(px(8.))
        .gap(px(12.))
        .bg(color(tokens.run))
        .text_size(px(TEXT_SM))
        .whitespace_nowrap()
        .child(far)
        .children(stop.map(|stop| div().flex_none().occlude().child(stop)))
}

/// Foreign keys: a cell of a key leads to the row it points at, and a row to the rows of other
/// tables that point at it.
impl ResultGrid {
    /// Where the cell at `row` (as loaded) and `col` (of the result) leads by its foreign keys.
    pub fn ways(&self, row: usize, col: usize) -> Ways {
        let Some(links) = self.links.ready().filter(|_| !self.unknown_row(row)) else {
            return Ways::None;
        };
        let keys = links.at(col);
        if keys.is_empty() {
            return Ways::None;
        }
        let edited = |link: &Link| {
            link.cols
                .iter()
                .any(|&col| self.edit.edited(row, col).is_some())
        };
        if keys.iter().any(|link| edited(link)) {
            return Ways::Edited;
        }
        let cell = |col: usize| self.shown_value(row, col);
        let ways: Vec<Way> = keys
            .into_iter()
            .filter_map(|link| {
                Some(Way {
                    condition: link.condition(cell, &self.columns, links.kind)?,
                    link: link.clone(),
                })
            })
            .collect();
        if ways.is_empty() {
            Ways::Null
        } else {
            Ways::Keys(ways)
        }
    }

    /// The keys of other tables that point at the row at `row` (as loaded), with their WHERE
    /// text; a key whose value in the row is NULL or edited is left out.
    pub fn back_ways(&self, row: usize) -> Vec<Way> {
        let Some(links) = self.links.ready().filter(|_| !self.unknown_row(row)) else {
            return Vec::new();
        };
        let cell = |col: usize| self.shown_value(row, col);
        links
            .back
            .iter()
            .filter(|link| {
                !link
                    .cols
                    .iter()
                    .any(|&col| self.edit.edited(row, col).is_some())
            })
            .filter_map(|link| {
                Some(Way {
                    condition: link.condition(cell, &self.columns, links.kind)?,
                    link: link.clone(),
                })
            })
            .collect()
    }

    /// A row added that the database has not, or that was not read back: its keys lead
    /// nowhere the app knows.
    pub fn unknown_row(&self, row: usize) -> bool {
        matches!(self.edit.added(row), Some(Added::New | Added::Unread(_)))
    }

    pub fn linked(&self, col: usize) -> Option<&LinkedCol> {
        let links = &self.served.as_ref()?.links;
        links.iter().find(|linked| linked.col == col)
    }

    /// The tooltip of the arrow of a cell that holds ids.
    fn link_text(&self, linked: &LinkedCol, row: usize) -> SharedString {
        if linked.gone {
            return t!("link.gone", collection = linked.to).into();
        }
        if self.edit.is_edited(row, linked.col) {
            return t!("follow.edited").into();
        }
        if self.is_made_id_at(row, linked.col) {
            return t!("follow.new_row").into();
        }
        let ids = self.read_of(row).and_then(|(buffer, row)| {
            let column = buffer.document_columns().get(linked.col)?;
            let ids = buffer.id_filter(row, column.path.as_ref()?)?;
            Some((column.name(), ids))
        });
        match ids {
            Some((_, Ok(ids))) => {
                t!("follow.open", relation = linked.to, condition = ids.said).into()
            }
            Some((key, Err(why))) => crate::documents_tab::no_ids(why, &key),
            None => SharedString::default(),
        }
    }

    /// The tooltip of a cell's arrow.
    fn ways_text(&self, row: usize, col: usize) -> SharedString {
        if let Some(linked) = self.linked(col) {
            return self.link_text(linked, row);
        }
        match self.ways(row, col) {
            Ways::None => SharedString::default(),
            Ways::Edited => t!("follow.edited").into(),
            Ways::Null => t!("follow.is_null").into(),
            Ways::Keys(ways) => match ways.as_slice() {
                [way] => t!(
                    "follow.open",
                    relation = way.link.relation,
                    condition = way.condition
                )
                .into(),
                ways => t!("follow.keys", count = ways.len()).into(),
            },
        }
    }

    /// A cell of a foreign key: its value has a dashed line; selected or under the pointer, an
    /// arrow at its right edge opens the row it points at.
    fn key_cell(
        &self,
        cell: Div,
        text: String,
        (at, col_ix): (usize, usize),
        picked: bool,
        edited: bool,
        cx: &mut Context<TableState<Self>>,
    ) -> AnyElement {
        let tokens = tokens(cx);
        let (row, col) = (self.row_at(at), self.pins.col_at(col_ix - 1));
        let grid = cx.entity().downgrade();
        let bounds = self.picked_bounds.clone();
        let arrow = div()
            .id(ElementId::named_usize(format!("key-arrow-{col}"), at))
            .test_support()
            .size(px(18.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .bg(color(tokens.bg))
            .border_1()
            .border_color(color(tokens.edge))
            .text_color(color(tokens.fg))
            .when(edited, |this| this.opacity(0.45))
            .when(!picked, |this| {
                this.invisible()
                    .group_hover(KEY_CELL, |style| style.visible())
            })
            .child(Icon::new(IconName::ArrowRight).size(px(ICON_XS)))
            .on_click(cx.listener(move |table, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                table.set_selected_cell(at, col_ix, cx);
                window.focus(&table.focus_handle(cx), cx);
                window.dispatch_action(Box::new(crate::FollowForeignKey), cx);
            }))
            .when(!self.key_menu, |this| {
                this.tooltip(move |window, cx| {
                    let text = grid
                        .upgrade()
                        .map(|table| table.read(cx).delegate().ways_text(row, col))
                        .unwrap_or_default();
                    crate::ui::tooltip::Tooltip::new("key-tip", text)
                        .keys("cmd-down")
                        .build()(window, cx)
                })
            });
        cell.group(KEY_CELL)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .border_b_1()
                    .border_dashed()
                    .border_color(color(tokens.fg2))
                    .child(text),
            )
            .child(
                h_flex()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(px(3.))
                    .items_center()
                    .child(arrow),
            )
            .when(picked, |this| {
                this.child(
                    canvas(move |at, _, _| bounds.set(Some(at)), |_, _, _, _| {})
                        .absolute()
                        .size_full(),
                )
            })
            .into_any_element()
    }
}

/// The field of an editor, `left` of its frame.
fn field_input(input: &Entity<InputState>, left: Pixels, cx: &App) -> Input {
    Input::new(input)
        .appearance(false)
        .size_full()
        .flex_1()
        .min_w_0()
        .pl(left)
        .pr(px(4.))
        .py_0()
        .line_height(px(code_text_sm(cx) + 4.))
        .font_family(code_font(cx))
        .text_size(px(code_text_sm(cx)))
}

/// Editing cells. `row` counts rows as loaded; `col` counts the result's columns from 0, where the
/// table's own count has the row numbers first.
impl ResultGrid {
    fn render_editor(
        &self,
        input: &Entity<InputState>,
        typed: Option<&Typed>,
        cx: &mut Context<TableState<Self>>,
    ) -> AnyElement {
        let tokens = tokens(cx);
        let kind = typed.map(|typed| self.kind_button(typed, cx));
        let wrong = typed.is_some_and(|typed| typed.problem.is_some());
        let problem = typed.and_then(|typed| {
            let text = input.read(cx).value();
            Self::problem_box(typed, &text, cx)
        });
        let editor = div()
            .id("cell-editor")
            .test_support()
            .relative()
            .bg(color(tokens.bg))
            .when(kind.is_some(), |this| {
                this.key_context(documents::KIND_CONTEXT)
                    .on_action(cx.listener(|table, _: &crate::ChooseKind, window, cx| {
                        Self::open_kinds(table, window, cx);
                    }))
            })
            .capture_action(cx.listener(|table, action: &Enter, window, cx| {
                cx.stop_propagation();
                if action.shift {
                    Self::to_area(table, window, cx);
                } else {
                    Self::finish_edit(table, true, true, window, cx);
                }
            }))
            .capture_action(cx.listener(|table, _: &Escape, window, cx| {
                cx.stop_propagation();
                Self::finish_edit(table, false, true, window, cx);
            }))
            .capture_action(cx.listener(|table, _: &IndentInline, window, cx| {
                cx.stop_propagation();
                Self::step(table, false, window, cx);
            }))
            .capture_action(cx.listener(|table, _: &OutdentInline, window, cx| {
                cx.stop_propagation();
                Self::step(table, true, window, cx);
            }))
            .child(
                h_flex()
                    .size_full()
                    .child(field_input(input, CELL_X, cx))
                    .children(kind.map(|kind| div().flex_none().pr(px(3.)).child(kind))),
            )
            // Drawn over the field, like an inset shadow, so the text keeps the cell's height and
            // stays where the cell drew it.
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .border_2()
                    .border_color(color(if wrong { tokens.err } else { tokens.accent })),
            )
            .children(problem);
        let Some(room) = typed.and_then(|typed| typed.room) else {
            return editor.size_full().into_any_element();
        };
        // As high as a cell, which has the line under its row left out.
        let editor = editor.occlude().w(room).h(px(grid_row(cx) - 1.));
        let over = anchored().snap_to_window_with_margin(px(8.)).child(editor);
        div()
            .absolute()
            .top_0()
            .left_0()
            .child(deferred(over).with_priority(1))
            .into_any_element()
    }

    /// Under the cell, over the rows below; `Cmd+Enter` or Apply keeps the text, `Esc` or Cancel
    /// drops it.
    fn render_area(
        &self,
        area: &Entity<TextareaState>,
        typed: Option<&Typed>,
        cx: &mut Context<TableState<Self>>,
    ) -> AnyElement {
        let tokens = tokens(cx);
        let kind = typed.map(|typed| self.kind_button(typed, cx));
        let problem = typed.and_then(|typed| typed.problem.clone());
        let wrong = problem.is_some();
        let (width, lines) = match kind {
            Some(_) => {
                let lines = area.read(cx).value().split('\n').count() + 1;
                (DOCUMENT_AREA_WIDTH, (lines as f32).clamp(AREA_LINES, 14.))
            }
            None => (AREA_WIDTH, AREA_LINES),
        };
        let hint: SharedString = t!(
            "edit.area_hint",
            apply = crate::shortcuts::label("cmd-enter")
        )
        .into();
        let button = |id: &'static str, text: SharedString, primary: bool| {
            div()
                .id(id)
                .test_support()
                .aria_label(text.clone())
                .h(px(HIT))
                .px(px(9.))
                .flex()
                .items_center()
                .text_size(px(TEXT_SM))
                .border_1()
                .map(|this| {
                    if primary {
                        this.bg(color(tokens.accent))
                            .border_color(color(tokens.accent))
                            .text_color(color(tokens.accent_fg))
                    } else {
                        this.bg(color(tokens.bg))
                            .border_color(color(tokens.line))
                            .text_color(color(tokens.fg))
                    }
                })
                .child(text)
        };
        let panel = v_flex()
            .id("cell-area")
            .test_support()
            .occlude()
            .w(width)
            .when(kind.is_some(), |this| {
                this.key_context(documents::KIND_CONTEXT)
                    .on_action(cx.listener(|table, _: &crate::ChooseKind, window, cx| {
                        Self::open_kinds(table, window, cx);
                    }))
            })
            .font_family(cx.theme().font_family.clone())
            .bg(color(tokens.bg))
            .border_2()
            .border_color(color(tokens.accent))
            .capture_action(cx.listener(|table, action: &Enter, window, cx| {
                if action.secondary {
                    cx.stop_propagation();
                    Self::finish_edit(table, true, true, window, cx);
                }
            }))
            // The app binds `Cmd+Enter` to Run, which outranks the field's own binding.
            .capture_action(cx.listener(|table, _: &RunStatement, window, cx| {
                cx.stop_propagation();
                Self::finish_edit(table, true, true, window, cx);
            }))
            .capture_action(cx.listener(|table, _: &Escape, window, cx| {
                cx.stop_propagation();
                Self::finish_edit(table, false, true, window, cx);
            }))
            // A tab is part of the value, not a way out of the field.
            .capture_action(cx.listener(|table, _: &IndentInline, window, cx| {
                cx.stop_propagation();
                if let Some(editing) = table.delegate_mut().editing.as_mut()
                    && let Field::Area(area) = &editing.field
                {
                    editing.touched = true;
                    area.update(cx, |area, cx| area.insert("\t", window, cx));
                }
            }))
            .child(
                Textarea::new(area)
                    .appearance(false)
                    .h(px(area_line(cx) * lines + 16.))
                    .px(px(10.))
                    .py(px(8.))
                    .line_height(px(area_line(cx)))
                    .font_family(code_font(cx))
                    .text_size(px(code_text_sm(cx))),
            )
            .children(problem.map(|text| {
                let said =
                    crate::ui::message::plain("cell-problem", crate::ui::Tone::Err, text, cx);
                div().whitespace_normal().child(said)
            }))
            .child(
                h_flex()
                    .gap(px(8.))
                    .px(px(8.))
                    .py(px(6.))
                    .border_t_1()
                    .border_color(color(tokens.line))
                    .bg(color(tokens.panel))
                    .text_size(px(TEXT_SM))
                    .text_color(color(tokens.fg2))
                    .children(kind)
                    .child(
                        div()
                            .id("area-hint")
                            .test_support()
                            .aria_label(hint.clone())
                            .child(hint),
                    )
                    .child(div().flex_1())
                    .child(
                        button("area-cancel", t!("dialog.cancel").into(), false).on_click(
                            cx.listener(|table, _, window, cx| {
                                Self::finish_edit(table, false, true, window, cx);
                            }),
                        ),
                    )
                    .child(
                        button("area-apply", t!("edit.apply").into(), true)
                            .when(wrong, |this| this.opacity(0.45))
                            .when(!wrong, |this| {
                                this.on_click(cx.listener(|table, _, window, cx| {
                                    Self::finish_edit(table, true, true, window, cx);
                                }))
                            }),
                    ),
            );
        div()
            .absolute()
            .left_0()
            .top(relative(1.))
            .child(
                deferred(anchored().snap_to_window_with_margin(px(8.)).child(panel))
                    .with_priority(1),
            )
            .into_any_element()
    }

    /// `Shift+Enter` in the cell editor: the line breaks at the cursor, in the large editor.
    pub fn to_area(
        table: &mut TableState<Self>,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate_mut();
        let Some(Editing {
            row,
            spot,
            field: Field::Line(input),
            typed,
            ..
        }) = grid.editing.take()
        else {
            return;
        };
        let input = input.read(cx);
        let mut text = input.value().to_string();
        let cursor = input.cursor().min(text.len());
        let cursor = (0..=cursor)
            .rev()
            .find(|at| text.is_char_boundary(*at))
            .unwrap_or(0);
        text.insert(cursor, '\n');
        let at = (row, spot);
        Self::open_area(table, at, text, cursor + 1, typed, true, window, cx);
        table.delegate_mut().check_typed(cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn open_area(
        table: &mut TableState<Self>,
        (row, spot): (usize, Spot),
        text: String,
        at: usize,
        typed: Option<Typed>,
        touched: bool,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let area = cx.new(|cx| TextareaState::new(window, cx).default_value(text));
        let events = cx.subscribe_in(
            &area,
            window,
            |table: &mut TableState<Self>, _, event: &InputEvent, window, cx| {
                Self::field_event(table, event, window, cx)
            },
        );
        area.update(cx, |area, cx| {
            area.set_selected_range(at..at, cx);
            area.focus(window, cx);
        });
        Self::start_editing(
            table,
            Editing {
                row,
                spot,
                field: Field::Area(area),
                touched,
                typed,
                _events: events,
            },
            cx,
        );
    }

    fn start_editing(
        table: &mut TableState<Self>,
        editing: Editing,
        cx: &mut Context<TableState<Self>>,
    ) {
        // The table draws its selection over the cell; the editor has its own frame.
        if editing.col().is_some() {
            table.clear_selection(cx);
        }
        let grid = table.delegate_mut();
        grid.edit.notice = None;
        grid.edit.warning = None;
        grid.editing = Some(editing);
        cx.notify();
    }

    fn field_event(
        table: &mut TableState<Self>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        match event {
            InputEvent::Change => {
                let grid = table.delegate_mut();
                if let Some(editing) = grid.editing.as_mut() {
                    editing.touched = true;
                }
                grid.check_typed(cx);
                cx.notify();
            }
            InputEvent::Blur if table.delegate().choosing() => {}
            InputEvent::Blur if table.delegate().in_new_key(window, cx) => {}
            // A click elsewhere keeps the text, and leaves the selection to the click.
            InputEvent::Blur => {
                Self::finish_edit(table, true, false, window, cx);
            }
            _ => {}
        }
    }

    /// Double-click, `Enter` or Edit Cell on a cell: an editor in the cell with its text, or the
    /// reason it can't be edited in the footer. Line breaks and tabs open the large editor.
    pub fn begin_edit(
        table: &mut TableState<Self>,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Result<(), Refusal> {
        Self::keep_edit(table, false, window, cx)?;
        let grid = table.delegate_mut();
        let new = grid.edit.is_new(row);
        let refused = match grid.may_edit(row, col) {
            Err(refusal) => Some(refusal),
            Ok(()) => (!new && grid.shown_value(row, col).is_none()).then_some(Refusal::Checking),
        };
        if let Some(refusal) = refused {
            grid.refused(&refusal);
            cx.notify();
            return Err(refusal);
        }
        let value = grid.shown_value(row, col);
        let placeholder: SharedString = match &value {
            None => unset_text(grid.edit.unset(col)),
            Some(Value::Null) if grid.is_missing(row, col) => MISSING.into(),
            Some(Value::Null) => "NULL".into(),
            Some(_) => SharedString::default(),
        };
        let value = value.unwrap_or(Value::Null);
        let (text, typed, large) = match grid.typed_text(row, col) {
            Some((text, typed)) => {
                let large = documents::is_large(&value, &text);
                (text, Some(typed), large)
            }
            None => (
                edit::text_of(&value).unwrap_or_default(),
                None,
                !edit::one_line(&value),
            ),
        };
        if large {
            let end = text.len();
            let at = (row, Spot::Cell(col));
            Self::open_area(table, at, text, end, typed, false, window, cx);
            return Ok(());
        }
        let drawn = table.col_width(table.delegate().table_col(col));
        let typed = typed.map(|typed| typed.with_room(&text, drawn, cx));
        let at = (row, Spot::Cell(col));
        Self::open_line(table, at, text, placeholder, typed, window, cx);
        Ok(())
    }

    fn open_line(
        table: &mut TableState<Self>,
        (row, spot): (usize, Spot),
        text: String,
        placeholder: SharedString,
        typed: Option<Typed>,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(text)
        });
        let events = cx.subscribe_in(
            &input,
            window,
            |table: &mut TableState<Self>, _, event: &InputEvent, window, cx| {
                Self::field_event(table, event, window, cx)
            },
        );
        input.update(cx, |input, cx| {
            input.select_all(window, cx);
            input.focus(window, cx);
        });
        Self::start_editing(
            table,
            Editing {
                row,
                spot,
                field: Field::Line(input),
                touched: false,
                typed,
                _events: events,
            },
            cx,
        );
    }

    /// What is typed goes into its cell before something else is done; when it can't, its editor
    /// takes the keys again and this is why.
    pub fn keep_edit(
        table: &mut TableState<Self>,
        back: bool,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Result<(), Refusal> {
        if Self::finish_edit(table, true, back, window, cx) {
            return Ok(());
        }
        Self::hold_editor(table, window, cx);
        let why = table.delegate().unkept().cloned();
        Err(Refusal::Cell(why.unwrap_or_default()))
    }

    /// `keep`: the text goes into the cell. `back`: the cell is selected again and takes the
    /// keys, as after `Enter` or `Esc`. False when the text is no value of its kind: the editor
    /// stays open and says why.
    pub fn finish_edit(
        table: &mut TableState<Self>,
        keep: bool,
        back: bool,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> bool {
        let grid = table.delegate_mut();
        let Some(mut editing) = grid.editing.take() else {
            return true;
        };
        let keep = keep && !editing.is_blank(cx);
        if editing.typed.is_some() {
            if keep
                && editing.touched
                && grid.edit.target_document().is_some()
                && let Err(wrong) = grid.keep_typed(&editing, cx)
            {
                editing.say(Some(wrong));
                grid.editing = Some(editing);
                // Not on a blur: the keys went elsewhere on purpose.
                if back && let Some(name) = grid.held_in_tree() {
                    name.update(cx, |name, cx| name.focus(window, cx));
                }
                cx.notify();
                return false;
            }
        } else if let Some(col) = editing.col().filter(|_| keep && editing.touched) {
            let text = editing.text(cx);
            // Untouched, the text is what the cell shows; for NULL, or a cell of a new row left
            // to the server, that is an empty field, which must not become ''.
            if grid.edit.is_new(editing.row) {
                grid.edit.set_added(editing.row, col, Some(text));
            } else if let Some(current) = grid.current_value(editing.row, col) {
                grid.edit.set(editing.row, col, Some(text), &current);
            }
        }
        if back {
            let shown = table.delegate().shown_row(editing.row);
            if let Some(cell) = shown.zip(editing.col()) {
                Self::select_cell(table, cell, cx);
            }
            window.focus(&table.focus_handle(cx), cx);
        }
        cx.notify();
        true
    }

    /// `Tab`: the next editable cell, across rows and columns as shown; `Shift+Tab` the one
    /// before.
    fn step(
        table: &mut TableState<Self>,
        back: bool,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate();
        let Some((row, col)) = grid.editing_cell() else {
            return;
        };
        let width = grid.columns.len();
        let rows = grid.row_count();
        let cell = |at: usize| (at / width, grid.pins.col_at(at % width));
        let editable = |at: usize| {
            let (shown, col) = cell(at);
            grid.may_edit(grid.row_at(shown), col).is_ok()
        };
        let mut at = row * width + grid.pins.place(col);
        let next = loop {
            at = match back {
                false => at + 1,
                true => match at.checked_sub(1) {
                    Some(at) => at,
                    None => break None,
                },
            };
            if at >= rows * width {
                break None;
            }
            if editable(at) {
                break Some(cell(at));
            }
        };
        match next {
            Some((shown, col)) => {
                if !Self::finish_edit(table, true, false, window, cx) {
                    return;
                }
                Self::reveal(table, (shown, col), cx);
                let row = table.delegate().row_at(shown);
                let _ = Self::begin_edit(table, row, col, window, cx);
            }
            None => {
                Self::finish_edit(table, true, true, window, cx);
            }
        }
    }

    /// Set to NULL: a NULL, not an empty string.
    pub fn set_null(
        table: &mut TableState<Self>,
        row: usize,
        col: usize,
        cx: &mut Context<TableState<Self>>,
    ) -> Result<(), Refusal> {
        if let Some(target) = table.delegate().edit.target_document() {
            let null = target.texts.null_value();
            return Self::put(table, row, col, Some(null), cx);
        }
        let grid = table.delegate_mut();
        if let Err(refusal) = grid.may_edit(row, col) {
            grid.refused(&refusal);
            cx.notify();
            return Err(refusal);
        }
        Self::drop_editor(table, row, col, cx);
        let grid = table.delegate_mut();
        if grid.edit.is_new(row) {
            grid.edit.set_added(row, col, None);
        } else if let Some(current) = grid.current_value(row, col) {
            grid.edit.set(row, col, None, &current);
        }
        cx.notify();
        Ok(())
    }

    /// The editor of the cell goes, with what is typed in it, and the cell is selected.
    fn drop_editor(
        table: &mut TableState<Self>,
        row: usize,
        col: usize,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate_mut();
        let editing = grid.editing.as_ref();
        if editing.is_some_and(|editing| editing.is_cell(row, col)) {
            grid.editing = None;
            if let Some(shown) = grid.shown_row(row) {
                Self::select_cell(table, (shown, col), cx);
            }
        }
    }

    /// Why nothing can be edited, or not this cell: the footer stresses the one and says the other.
    fn refused(&mut self, refusal: &Refusal) {
        match refusal {
            Refusal::Result => self.edit.stressed = true,
            Refusal::Cell(why) => self.edit.warning = Some(why.clone()),
            Refusal::Checking => {}
        }
    }

    /// `Cmd+Z`: the last change to a cell goes back, and that cell is selected. A document picked
    /// as a whole, which the panel shows, stays picked.
    pub fn undo(table: &mut TableState<Self>, cx: &mut Context<TableState<Self>>) {
        let grid = table.delegate_mut();
        let cell = match grid.edit.target_document() {
            Some(_) => grid.undo_document(),
            None => grid.edit.undo(),
        };
        let picked = Self::picked_row(table);
        let picked = picked.map(|shown| table.delegate().row_at(shown));
        let stays = table.delegate().has_documents() && picked.is_some();
        if let Some(cell) = cell.filter(|(row, _)| !stays || picked != Some(*row)) {
            Self::go_to(table, cell, cx);
        }
        cx.notify();
    }

    /// The transaction the saved cells are in ended: kept by a commit, edits again after a
    /// rollback.
    pub fn transaction_ended(&mut self, committed: bool) {
        if committed {
            self.edit.committed();
            return;
        }
        let read: HashMap<(usize, usize), Value> = self
            .edit
            .uncommitted_cells()
            .filter_map(|(row, col)| Some(((row, col), self.read_value(row, col)?)))
            .collect();
        self.edit
            .rolled_back(|row, col| read.get(&(row, col)).cloned());
        self.rows_changed();
    }

    /// Revert Cell: the value the server gave.
    pub fn revert(
        table: &mut TableState<Self>,
        row: usize,
        col: usize,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate_mut();
        if grid
            .editing
            .as_ref()
            .is_some_and(|editing| editing.is_cell(row, col))
        {
            grid.editing = None;
        }
        if grid.edit.target_document().is_some() {
            grid.revert_document(row, col);
        } else {
            grid.edit.revert(row, col);
        }
        cx.notify();
    }

    /// The cell the menu (`menu`) or the keys act on, its row as loaded: the one right-clicked
    /// for the menu, else the one selected, else the one being edited.
    pub fn target_cell(table: &TableState<Self>, menu: bool) -> Option<(usize, usize)> {
        let right_clicked = table.right_clicked_cell().filter(|_| menu);
        let cell = right_clicked.or_else(|| table.selected_cell());
        match cell {
            Some((row, col)) => {
                let grid = table.delegate();
                Some((grid.row_at(row), grid.result_col(col)?))
            }
            None => table
                .delegate()
                .editing
                .as_ref()
                .and_then(|editing| Some((editing.row, editing.col()?))),
        }
    }
}

/// Adding and deleting rows.
impl ResultGrid {
    /// The rows Add Row, Duplicate Row and Delete Row act on, in the order they show: for the
    /// menu, the row right-clicked, with the other rows picked when it is one of them; else the
    /// rows picked, the row selected, the row of the cell selected, or the row being edited.
    pub fn target_rows(table: &TableState<Self>, menu: bool) -> Vec<usize> {
        let grid = table.delegate();
        let count = grid.row_count();
        let picked = || -> Vec<usize> {
            grid.picked_shown()
                .into_iter()
                .map(|at| grid.row_at(at))
                .collect()
        };
        if menu && let Some((shown, _)) = table.right_clicked_cell().filter(|(at, _)| *at < count) {
            let row = grid.row_at(shown);
            return if grid.rows.contains(&row) {
                picked()
            } else {
                vec![row]
            };
        }
        if !grid.rows.is_empty() {
            return picked();
        }
        let selected = table
            .selected_row()
            .or_else(|| table.selected_cell().map(|(row, _)| row))
            .filter(|&at| at < count);
        match selected {
            Some(shown) => vec![grid.row_at(shown)],
            None => grid
                .editing
                .as_ref()
                .map(|editing| vec![editing.row])
                .unwrap_or_default(),
        }
    }

    /// Delete Row on the rows of the command would restore them: the third item of the menus is
    /// Restore Row. The window asks on each frame, so the rows picked are not listed in order.
    pub fn restores(table: &TableState<Self>, menu: bool) -> bool {
        let grid = table.delegate();
        let right_clicked = table
            .right_clicked_cell()
            .filter(|(at, _)| menu && *at < grid.row_count())
            .map(|(at, _)| grid.row_at(at));
        let picked = right_clicked.is_none_or(|row| grid.rows.contains(&row));
        if picked && !grid.rows.is_empty() {
            return grid.rows.iter().all(|&row| grid.edit.is_deleted(row));
        }
        let rows = Self::target_rows(table, menu);
        grid.edit.restores(&rows)
    }

    /// Every row the command acts on was saved and not read back, so none can be deleted.
    pub fn only_unread(table: &TableState<Self>, menu: bool) -> bool {
        let grid = table.delegate();
        let rows = Self::target_rows(table, menu);
        !rows.is_empty() && rows.iter().all(|&row| grid.edit.is_unread(row))
    }

    /// Rows can be added and deleted; a read-only result stresses its reason in the footer, as a
    /// double-click does.
    fn refuse_rows(&mut self) -> Result<(), Refusal> {
        let taken = self.edit.takes_rows();
        if taken == Err(Refusal::Result) {
            self.edit.stressed = true;
        }
        taken
    }

    /// Add Row (`⌥⌘I`): a new row under the row the command acts on, else under the last row shown;
    /// its first cell that takes a value goes into editing.
    pub fn add_row(
        table: &mut TableState<Self>,
        menu: bool,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Result<(), Refusal> {
        if let Err(refusal) = table.delegate_mut().refuse_rows() {
            cx.notify();
            return Err(refusal);
        }
        let above = Self::target_rows(table, menu).last().copied().or_else(|| {
            let grid = table.delegate();
            grid.row_count()
                .checked_sub(1)
                .map(|last| grid.row_at(last))
        });
        Self::keep_edit(table, false, window, cx)?;
        let grid = table.delegate_mut();
        let documents = grid.edit.target_document().is_some();
        let row = match grid.new_document(None).transpose() {
            Ok(Some(document)) => grid.edit.add_document(above, document),
            Ok(None) => grid.edit.add_row(above, Vec::new()),
            Err(refusal) => {
                grid.refused(&refusal);
                cx.notify();
                return Err(refusal);
            }
        };
        grid.clear_rows();
        grid.rows_changed();
        let typeable = |col: &usize| grid.may_edit(row, *col).is_ok();
        // A counter that takes a typed key is left to the server unless the user goes to it (the
        // editor starts past `id`).
        let shown_cols = || (0..grid.columns.len()).map(|place| grid.pins.col_at(place));
        let first = shown_cols().filter(typeable).find(|&col| match documents {
            true => !grid.is_made_id_at(row, col),
            false => grid.edit.copied(col),
        });
        let first = first.or_else(|| shown_cols().filter(|_| !documents).find(typeable));
        if let Some(shown) = grid.shown_row(row) {
            match first {
                Some(col) => {
                    Self::reveal(table, (shown, col), cx);
                    let _ = Self::begin_edit(table, row, col, window, cx);
                }
                None => {
                    table.scroll_to_row(shown, cx);
                    table.set_selected_row(shown, cx);
                    // No document has shown a key yet: the first one is typed in the tree.
                    if documents {
                        let _ = Self::add_key(table, row, Vec::new(), None, window, cx);
                    }
                }
            }
        }
        cx.notify();
        Ok(())
    }

    /// Duplicate Row (`⌘D`): each row the command acts on is copied into a new row under it, but
    /// the columns the server numbers or computes; NULL is copied as NULL.
    pub fn duplicate_rows(
        table: &mut TableState<Self>,
        menu: bool,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Result<(), Refusal> {
        if let Err(refusal) = table.delegate_mut().refuse_rows() {
            cx.notify();
            return Err(refusal);
        }
        let rows = Self::target_rows(table, menu);
        Self::keep_edit(table, false, window, cx)?;
        let grid = table.delegate_mut();
        let mut last = None;
        for &source in &rows {
            match grid.new_document(Some(source)) {
                Some(Ok(document)) => {
                    last = Some(grid.edit.add_document(Some(source), document));
                    continue;
                }
                Some(Err(refusal)) => {
                    grid.refused(&refusal);
                    continue;
                }
                None => {}
            }
            let cells: edit::Typed = (0..grid.columns.len())
                .filter(|&col| grid.edit.copied(col))
                .filter_map(|col| Some((col, edit::text_of(&grid.shown_value(source, col)?))))
                .collect();
            last = Some(grid.edit.add_row(Some(source), cells));
        }
        grid.clear_rows();
        grid.rows_changed();
        if let Some(shown) = last.and_then(|row| table.delegate().shown_row(row)) {
            table.scroll_to_row(shown, cx);
            table.set_selected_row(shown, cx);
        }
        cx.notify();
        Ok(())
    }

    /// Delete Row, Restore Row (`⌘⌫`): rows the command acts on are marked to delete, or come back
    /// when all of them are; a new row goes. Marked, the rows are no longer picked. Whether they
    /// came back.
    pub fn delete_rows(
        table: &mut TableState<Self>,
        menu: bool,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Result<bool, Refusal> {
        if let Err(refusal) = table.delegate_mut().refuse_rows() {
            cx.notify();
            return Err(refusal);
        }
        let rows = Self::target_rows(table, menu);
        if rows.is_empty() {
            return Ok(false);
        }
        if rows.iter().all(|&row| table.delegate().edit.is_unread(row)) {
            let why: SharedString = t!("edit.unread_delete").into();
            table.delegate_mut().edit.warning = Some(why.clone());
            cx.notify();
            return Err(Refusal::Cell(why));
        }
        Self::keep_edit(table, true, window, cx)?;
        let selection = Self::selection(table);
        let grid = table.delegate_mut();
        let restored = grid.edit.delete_rows(&rows);
        if !restored {
            grid.clear_rows();
        }
        grid.rows_changed();
        Self::select_again(table, selection, cx);
        cx.notify();
        Ok(restored)
    }
}

/// Sorting and filtering the loaded rows: off the UI thread, by the values the cells show. Rows
/// that come in later go into their places, through the filter.
impl ResultGrid {
    /// The columns the rows are sorted by, or are being sorted by.
    /// The order the arrows of the heads show: the rows' own, or in Data the server's.
    pub fn sort(&self) -> &[SortBy] {
        match &self.served {
            Some(served) => &served.arrows,
            None => &self.sort,
        }
    }

    /// The filters of the columns, in the order of their chips.
    pub fn filter(&self) -> &[Condition] {
        &self.filter
    }

    /// The filter of column `col`.
    pub fn condition(&self, col: usize) -> Option<&Condition> {
        self.filter.iter().find(|condition| condition.col == col)
    }

    /// Sorted or filtered: the grid reads through its index.
    pub fn arranged(&self) -> bool {
        !self.sort.is_empty() || !self.filter.is_empty()
    }

    /// A sort runs and has run long enough to say so.
    pub fn is_sorting(&self) -> bool {
        self.sorting
            .as_ref()
            .is_some_and(|sorting| !sorting.filtering && sorting.since.elapsed() >= SORTING_AFTER)
    }

    /// A filter runs and has run long enough to say so.
    pub fn is_filtering(&self) -> bool {
        self.sorting
            .as_ref()
            .is_some_and(|sorting| sorting.filtering && sorting.since.elapsed() >= SORTING_AFTER)
    }

    /// No sort, no filter and no new rows going into their places run.
    pub fn settled(&self) -> bool {
        self.sorting.is_none() && self.merging.is_none()
    }

    /// A click on a column name: see [`order::clicked`].
    pub fn click_header(
        table: &mut TableState<Self>,
        col: usize,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if table.delegate().listing.is_some() {
            return;
        }
        if let Some(served) = &table.delegate().served {
            let ask = served.ask.clone();
            ask(Asked::Click { col, shift }, window, cx);
            return;
        }
        let by = order::clicked(table.delegate().sort.clone(), col, shift);
        Self::sort_by(table, by, cx);
    }

    /// Sort Ascending and Sort Descending of a column's menu: the rows go by that column alone.
    pub fn sort_column(
        table: &mut TableState<Self>,
        col: usize,
        direction: Direction,
        cx: &mut Context<TableState<Self>>,
    ) {
        Self::sort_by(table, vec![SortBy { col, direction }], cx);
    }

    /// Clear Sort of a column's menu, or the × of its chip: the column leaves the order.
    pub fn unsort_column(
        table: &mut TableState<Self>,
        col: usize,
        cx: &mut Context<TableState<Self>>,
    ) {
        let mut by = table.delegate().sort.clone();
        by.retain(|sort| sort.col != col);
        Self::sort_by(table, by, cx);
    }

    /// Sorts the rows by `by` off the UI thread; none puts them back in the order they were
    /// loaded in. The filter stays.
    pub fn sort_by(
        table: &mut TableState<Self>,
        by: Vec<SortBy>,
        cx: &mut Context<TableState<Self>>,
    ) {
        table.delegate_mut().sort = by;
        Self::arrange(table, false, cx);
    }

    /// Apply of Filter…: the condition takes the place of the column's one, or joins the others.
    pub fn filter_column(
        table: &mut TableState<Self>,
        condition: Condition,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if let Some(served) = &table.delegate().served {
            let ask = served.ask.clone();
            ask(Asked::Filter(condition), window, cx);
            return;
        }
        let mut filter = table.delegate().filter.clone();
        match filter.iter().position(|old| old.col == condition.col) {
            Some(at) => filter[at] = condition,
            None => filter.push(condition),
        }
        Self::filter_by(table, filter, cx);
    }

    /// Clear Filter of a column's menu, Clear of Filter…, or the × of its chip.
    pub fn unfilter_column(
        table: &mut TableState<Self>,
        col: usize,
        cx: &mut Context<TableState<Self>>,
    ) {
        let mut filter = table.delegate().filter.clone();
        filter.retain(|condition| condition.col != col);
        Self::filter_by(table, filter, cx);
    }

    /// Filters the rows by `filter` off the UI thread; none shows them all. The sort stays.
    pub fn filter_by(
        table: &mut TableState<Self>,
        filter: Vec<Condition>,
        cx: &mut Context<TableState<Self>>,
    ) {
        table.delegate_mut().filter = filter;
        Self::arrange(table, true, cx);
    }

    /// Clear All of the strip: no sort and no filter.
    pub fn clear_all(table: &mut TableState<Self>, cx: &mut Context<TableState<Self>>) {
        let grid = table.delegate_mut();
        grid.sort.clear();
        grid.filter.clear();
        Self::arrange(table, true, cx);
    }

    /// Works out the rows to show, by the sort and the filter asked, off the UI thread.
    /// `filtering`: the strip says Filtering… rather than Sorting… while it runs long.
    fn arrange(table: &mut TableState<Self>, filtering: bool, cx: &mut Context<TableState<Self>>) {
        let grid = table.delegate_mut();
        let (by, filter) = (grid.sort.clone(), grid.filter.clone());
        grid.merging = None;
        grid.sorting = None;
        grid.armed = false;
        let Some(buffer) = grid.buffer.clone().filter(|_| grid.arranged()) else {
            Self::apply(table, None, cx);
            return;
        };
        let count = buffer.len();
        let shown = grid.shown_values(&by, &filter);
        let kept = grid.unsaved_rows();
        let job = cx.background_executor().spawn(async move {
            let rows = filter::passing(&buffer, 0..count, &filter, &shown, &kept);
            let keys = if by.is_empty() {
                Keys::new()
            } else {
                order::keys(&buffer, 0..count, &by, &shown)
            };
            let order = order::order_rows(&keys, &by, rows);
            let place = order::places_of(&order, count);
            View {
                by,
                filter,
                keys: Arc::new(keys),
                order: Arc::new(order),
                place,
            }
        });
        let job = cx.spawn(async move |table, cx| {
            let view = job.await;
            table
                .update(cx, |table, cx| {
                    let grid = table.delegate();
                    if grid.sort != view.by || grid.filter != view.filter {
                        return;
                    }
                    table.delegate_mut().sorting = None;
                    Self::apply(table, Some(view), cx);
                    Self::rows_came(table, cx);
                })
                .ok();
        });
        let tick = cx.spawn(async move |table, cx| {
            cx.background_executor().timer(SORTING_AFTER).await;
            table.update(cx, |_, cx| cx.notify()).ok();
        });
        table.delegate_mut().sorting = Some(Sorting {
            since: Instant::now(),
            filtering,
            _job: job,
            _tick: tick,
        });
        cx.notify();
    }

    /// The values edited and saved cells of the columns of the sort and the filter show, by
    /// row as loaded.
    fn shown_values(&self, by: &[SortBy], filter: &[Condition]) -> HashMap<(usize, usize), Value> {
        self.edit
            .changed()
            .into_iter()
            .filter(|(_, col)| {
                by.iter().any(|sort| sort.col == *col)
                    || filter.iter().any(|condition| condition.col == *col)
            })
            .filter_map(|(row, col)| Some(((row, col), self.shown_value(row, col)?)))
            .collect()
    }

    /// Rows with cells not saved, the row being edited, rows marked to delete and rows with rows
    /// added under them: a filter keeps them in view.
    fn unsaved_rows(&self) -> HashSet<usize> {
        self.edit
            .rows()
            .into_iter()
            .chain(self.editing.as_ref().map(|editing| editing.row))
            .chain(self.edit.deleted_rows().iter().copied())
            .chain(self.edit.chains().keys().flatten().copied())
            .filter(|&row| !is_added(row))
            .collect()
    }

    /// The rows added or deleted changed, or the rows of the view: rows show in their places
    /// again, and Find and the picked rows keep to the rows that show.
    fn rows_changed(&mut self) {
        self.clear_block();
        self.relayout();
        let places = Places {
            view: self.view.as_ref(),
            layout: self.layout.as_ref(),
            end: self.end(),
            pins: &self.pins,
        };
        self.found.reorder(places);
        self.rows.retain(|&row| places.shows(row));
        if self.anchor.is_some_and(|row| !places.shows(row)) {
            self.anchor = None;
        }
    }

    /// The rows show in the new order from the top; the selected cell or row stays on its row,
    /// and Find on its cell, while they show. Picked rows a filter keeps out are no longer
    /// picked.
    fn apply(table: &mut TableState<Self>, view: Option<View>, cx: &mut Context<TableState<Self>>) {
        let selection = Self::selection(table);
        let grid = table.delegate_mut();
        let before = grid.view.as_ref().map_or(&[][..], |view| &view.filter[..]);
        let after = view.as_ref().map_or(&[][..], |view| &view.filter[..]);
        if before != after {
            grid.epoch += 1;
        }
        grid.view = view;
        grid.anchored = Some(0);
        grid.rows_changed();
        Self::select_again(table, selection, cx);
        table
            .vertical_scroll_handle
            .scroll_to_item_strict(0, ScrollStrategy::Top);
        cx.notify();
    }

    /// The selected row or cell, its row as loaded.
    fn selection(table: &TableState<Self>) -> Option<(usize, Option<usize>)> {
        let grid = table.delegate();
        if let Some(row) = table.selected_row() {
            return Some((grid.row_at(row), None));
        }
        table
            .selected_cell()
            .map(|(row, col)| (grid.row_at(row), Some(col)))
    }

    /// Selects the row or cell again where its row shows now; a row a filter keeps out is no
    /// longer selected.
    fn select_again(
        table: &mut TableState<Self>,
        selection: Option<(usize, Option<usize>)>,
        cx: &mut Context<TableState<Self>>,
    ) {
        let Some((row, col)) = selection else {
            return;
        };
        let Some(shown) = table.delegate().shown_row(row) else {
            table.clear_selection(cx);
            return;
        };
        match col {
            None => table.set_selected_row(shown, cx),
            Some(col) => table.set_selected_cell(shown, col, cx),
        }
    }

    /// Rows came in: sorted or filtered, they go through the filter into their places off the UI
    /// thread, and the row at the top of the grid and the selected one stay where they are.
    pub fn rows_came(table: &mut TableState<Self>, cx: &mut Context<TableState<Self>>) {
        let grid = table.delegate();
        if grid.merging.is_some() || grid.sorting.is_some() {
            return;
        }
        let (Some(view), Some(buffer)) = (&grid.view, grid.buffer.clone()) else {
            return;
        };
        let from = view.place.len();
        let to = buffer.len();
        if to <= from {
            return;
        }
        let (by, filter) = (view.by.clone(), view.filter.clone());
        let (keys, order) = (view.keys.clone(), view.order.clone());
        let job = cx.background_executor().spawn({
            let (by, filter) = (by.clone(), filter.clone());
            async move {
                // Rows not shown yet have no edits.
                let added =
                    filter::passing(&buffer, from..to, &filter, &HashMap::new(), &HashSet::new());
                let new = if by.is_empty() {
                    Keys::new()
                } else {
                    order::keys(&buffer, from..to, &by, &HashMap::new())
                };
                let order = order::merge_rows(&keys, &new, &by, &order, from, added);
                let place = order::places_of(&order, to);
                (new, order, place)
            }
        });
        let task = cx.spawn(async move |table, cx| {
            let (new, order, place) = job.await;
            table
                .update(cx, |table, cx| {
                    let grid = table.delegate_mut();
                    grid.merging = None;
                    if grid.sort != by
                        || grid.filter != filter
                        || grid
                            .view
                            .as_ref()
                            .is_none_or(|view| view.place.len() != from)
                    {
                        return;
                    }
                    let grid = table.delegate();
                    let top = table.visible_range().rows().start;
                    let top = (top < grid.row_count()).then(|| grid.row_at(top));
                    let selection = Self::selection(table);
                    let grid = table.delegate_mut();
                    if let Some(view) = grid.view.as_mut() {
                        for (keys, new) in Arc::make_mut(&mut view.keys).iter_mut().zip(new) {
                            keys.extend(new);
                        }
                        view.order = Arc::new(order);
                        view.place = place;
                    }
                    grid.rows_changed();
                    let top = top.and_then(|top| grid.shown_row(top)).unwrap_or(0);
                    grid.anchored = Some(top);
                    table
                        .vertical_scroll_handle
                        .scroll_to_item_strict(top, ScrollStrategy::Top);
                    Self::select_again(table, selection, cx);
                    cx.notify();
                    Self::rows_came(table, cx);
                })
                .ok();
        });
        table.delegate_mut().merging = Some(task);
    }

    /// A row a filter would keep out, kept in view because it has cells not saved: it shows in
    /// `sel`.
    fn is_kept(&self, row: usize) -> bool {
        let Some(view) = self.view.as_ref().filter(|view| !view.filter.is_empty()) else {
            return false;
        };
        !is_added(row)
            && self.edit.row_changed(row)
            && view.shows(row)
            && !filter::passes_all(&view.filter, |col| self.shown_value(row, col))
    }

    /// The rows kept in view by their edits, for the strip: `1 edited row kept in view`.
    pub fn kept_rows(&self) -> usize {
        self.edit
            .rows()
            .into_iter()
            .filter(|&row| self.is_kept(row))
            .count()
    }

    /// The filter applies again to `rows`, whose cells were saved or discarded: those it keeps out
    /// leave the view, which keeps its order.
    fn refilter(
        table: &mut TableState<Self>,
        rows: Vec<usize>,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate();
        let Some(view) = grid.view.as_ref().filter(|view| !view.filter.is_empty()) else {
            return;
        };
        let kept = grid.unsaved_rows();
        let out: HashSet<u32> = rows
            .into_iter()
            .filter(|&row| {
                !is_added(row)
                    && view.shows(row)
                    && row < view.place.len()
                    && !kept.contains(&row)
                    && !filter::passes_all(&view.filter, |col| grid.shown_value(row, col))
            })
            .map(|row| row as u32)
            .collect();
        if out.is_empty() {
            return;
        }
        let selection = Self::selection(table);
        let grid = table.delegate_mut();
        if let Some(view) = grid.view.as_mut() {
            let order: Vec<u32> = view
                .order
                .iter()
                .copied()
                .filter(|row| !out.contains(row))
                .collect();
            view.place = order::places_of(&order, view.place.len());
            view.order = Arc::new(order);
        }
        grid.rows_changed();
        Self::select_again(table, selection, cx);
        cx.notify();
    }

    /// The rows the filter keeps in view for what is not saved: rows with cells edited, rows
    /// marked to delete, rows with rows added under them.
    fn held_rows(&self) -> Vec<usize> {
        let mut rows = self.edit.rows();
        rows.extend(self.edit.deleted_rows());
        rows.extend(self.edit.chains().keys().flatten());
        rows
    }

    /// Discard of the edit bar: the edits and new rows go, rows marked to delete stay, and the
    /// filter applies again to their rows.
    pub fn discard_edits(table: &mut TableState<Self>, cx: &mut Context<TableState<Self>>) {
        let selection = Self::selection(table);
        let grid = table.delegate_mut();
        let rows = grid.held_rows();
        if grid.unkept().is_some() {
            grid.editing = None;
        }
        grid.edit.discard();
        grid.rows_changed();
        Self::select_again(table, selection, cx);
        Self::refilter(table, rows, cx);
        cx.notify();
    }

    /// A save went through: the cells hold what the server stored, new rows are rows, rows
    /// deleted leave the grid, and the filter applies again to the rows it held.
    pub fn saved(
        table: &mut TableState<Self>,
        saved: &qd_engine::Saved,
        cx: &mut Context<TableState<Self>>,
    ) -> edit::Applied {
        let selection = Self::selection(table);
        let grid = table.delegate_mut();
        let rows = grid.held_rows();
        let width = grid.columns.len();
        let applied = grid.edit.apply(saved, width);
        grid.rows_changed();
        Self::select_again(table, selection, cx);
        Self::refilter(table, rows, cx);
        applied
    }

    /// Filter… of the column `col`, under its header or its chip, with its filter when it has one;
    /// the keys go to it.
    pub fn open_filter(
        table: &mut TableState<Self>,
        col: usize,
        under: Under,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate();
        let (Some(buffer), Some(column)) = (grid.buffer.clone(), grid.columns.get(col).cloned())
        else {
            return;
        };
        let current = grid.condition(col).cloned();
        let kind = current.as_ref().map_or_else(
            || filter::Kind::of_column(&buffer, col),
            |current| current.kind,
        );
        let entity = cx.new(|cx| FilterBox::new(col, &column, kind, current, window, cx));
        let events = cx.subscribe_in(
            &entity,
            window,
            move |table: &mut TableState<Self>, _, event: &FilterBoxEvent, window, cx| match event {
                FilterBoxEvent::Apply(condition) => {
                    Self::close_filter(table, true, window, cx);
                    Self::filter_column(table, condition.clone(), window, cx);
                }
                FilterBoxEvent::Clear => {
                    Self::close_filter(table, true, window, cx);
                    Self::unfilter_column(table, col, cx);
                }
                FilterBoxEvent::Cancel => Self::close_filter(table, true, window, cx),
                FilterBoxEvent::Dismissed => Self::close_filter(table, false, window, cx),
            },
        );
        entity.update(cx, |filter_box, cx| filter_box.focus(window, cx));
        let grid = table.delegate_mut();
        grid.dismissed_at = None;
        grid.filter_box = Some(FilterOpen {
            col,
            under,
            view: entity.clone().into(),
            rows: Some(entity),
            _events: Some(events),
        });
        cx.notify();
    }

    /// A box of the tab's own under the header of `col`, Filter… of a collection: the tab
    /// keeps it, and closes it with [`Self::close_filter`].
    pub fn show_box(
        table: &mut TableState<Self>,
        col: usize,
        view: AnyView,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate_mut();
        grid.dismissed_at = None;
        grid.filter_box = Some(FilterOpen {
            col,
            under: Under::Header,
            view,
            rows: None,
            _events: None,
        });
        cx.notify();
    }

    /// Some Filter… is open in the grid: its fields take `Space`.
    pub fn has_filter_box(&self) -> bool {
        self.filter_box.is_some()
    }

    /// A press on a filter's chip while its Filter… is open under it closes it, at once: the
    /// click of that press must not open it again.
    pub fn press_chip(&mut self, col: usize, at: Point<Pixels>) {
        if self.chip_filter_box(col).is_some() {
            self.dismissed_at = Some(at);
        }
    }

    /// A click on a filter's chip opens its Filter… under it, unless that press closed it.
    pub fn click_chip(
        table: &mut TableState<Self>,
        col: usize,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let down = match event {
            ClickEvent::Mouse(event) => Some(event.down.position),
            _ => None,
        };
        let grid = table.delegate_mut();
        if down.is_some() && grid.dismissed_at.take() == down {
            return;
        }
        Self::open_filter(table, col, Under::Chip, window, cx);
    }

    /// Filter… closes; `back`: the keys go back to the grid.
    pub fn close_filter(
        table: &mut TableState<Self>,
        back: bool,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if table.delegate_mut().filter_box.take().is_some() {
            if back {
                window.focus(&table.focus_handle(cx), cx);
            }
            cx.notify();
        }
    }

    /// Filter… open under the chip of `col`.
    pub fn chip_filter_box(&self, col: usize) -> Option<Entity<FilterBox>> {
        self.filter_box
            .as_ref()
            .filter(|open| open.col == col && open.under == Under::Chip)
            .and_then(|open| open.rows.clone())
    }

    /// Filter… while it is open: its column, and what it is under.
    pub fn filter_open(&self) -> Option<(usize, Under, Entity<FilterBox>)> {
        self.filter_box
            .as_ref()
            .and_then(|open| Some((open.col, open.under, open.rows.clone()?)))
    }

    /// Copy Column: the values of the column in the rows shown, in their order, one a line; NULL is
    /// an empty line.
    pub fn column_text(&self, col: usize) -> String {
        let mut out = String::new();
        let mut scratch = String::new();
        let loaded: Vec<usize> = (0..self.row_count()).map(|at| self.row_at(at)).collect();
        for range in runs(&loaded) {
            if is_added(range.start) {
                for row in range {
                    if let Some(value) = self.shown_value(row, col)
                        && value != Value::Null
                    {
                        out.push_str(&field(Some(&value_text(&value, &mut scratch).to_owned())));
                    }
                    out.push('\n');
                }
                continue;
            }
            let start = range.start;
            for (offset, row) in self
                .rows(range)
                .iter()
                .flat_map(|rows| rows.iter())
                .enumerate()
            {
                let Some(read) = row.get(col) else {
                    continue;
                };
                match edit::shown(&self.edit, start + offset, col, read).as_ref() {
                    Value::Null => {}
                    value => {
                        out.push_str(&field(Some(&value_text(value, &mut scratch).to_owned())))
                    }
                }
                out.push('\n');
            }
        }
        if out.ends_with('\n') {
            out.pop();
        }
        out
    }
}

/// The first line of the value, at most [`SHOWN_CHARS`]; `…` when there is more.
fn shown<'a>(value: &'a Value, scratch: &'a mut String) -> std::borrow::Cow<'a, str> {
    let text = value_text(value, scratch);
    let line = text.split(['\n', '\r']).next().unwrap_or("");
    let cut = match line.char_indices().nth(SHOWN_CHARS) {
        Some((at, _)) => &line[..at],
        None => line,
    };
    if cut.len() < text.len() {
        format!("{cut}…").into()
    } else {
        cut.into()
    }
}

pub(crate) fn numeric(value: &Value) -> bool {
    matches!(
        value,
        Value::Int(_) | Value::UInt(_) | Value::Float32(_) | Value::Float64(_) | Value::Decimal(_)
    )
}

/// What Copy takes: the block of cells, else the picked rows, else the selected row, else the
/// selected cell; rows as shown, in the order they show.
#[derive(Debug, Clone, PartialEq)]
pub enum Pick {
    Rows(Vec<usize>),
    Cell(usize, usize),
    /// A block of cells: its rows as shown, its columns of the result in the order they show.
    Block(Range<usize>, Vec<usize>),
}

impl ResultGrid {
    /// For the menu (`menu`), the cell right-clicked, unless it is part of what is picked; its
    /// row, from the number of a row.
    pub fn pick(state: &TableState<Self>, menu: bool) -> Option<Pick> {
        let grid = state.delegate();
        let picked = Self::picked(state);
        let Some((row, col)) = state
            .right_clicked_cell()
            .filter(|(row, _)| menu && *row < grid.row_count())
        else {
            return picked;
        };
        let col = grid.result_col(col);
        let inside = match &picked {
            Some(Pick::Rows(rows)) => rows.contains(&row),
            Some(Pick::Block(rows, cols)) => {
                rows.contains(&row) && col.is_some_and(|col| cols.contains(&col))
            }
            Some(Pick::Cell(..)) | None => false,
        };
        if inside {
            return picked;
        }
        Some(match col {
            Some(col) => Pick::Cell(row, col),
            None => Pick::Rows(vec![row]),
        })
    }

    fn picked(state: &TableState<Self>) -> Option<Pick> {
        let grid = state.delegate();
        if let Some(block) = grid.block {
            let rows = *block.rows().start()..*block.rows().end() + 1;
            let cols = block
                .cols()
                .filter_map(|col| grid.result_col(col))
                .collect();
            return Some(Pick::Block(rows, cols));
        }
        if !grid.selected_rows().is_empty() {
            return Some(Pick::Rows(grid.picked_shown()));
        }
        if let Some(row) = state.selected_row() {
            return Some(Pick::Rows(vec![row]));
        }
        state
            .selected_cell()
            .map(|(row, col)| match grid.result_col(col) {
                None => Pick::Rows(vec![row]),
                Some(col) => Pick::Cell(row, col),
            })
    }

    /// The text Copy puts on the clipboard.
    pub fn copy_text(&self, pick: &Pick, headers: bool) -> String {
        let columns = &self.columns;
        let mut out = String::new();
        let mut scratch = String::new();
        match pick {
            Pick::Cell(shown, col) => {
                let value = self.shown_value(self.row_at(*shown), *col);
                let value = value.as_ref();
                if headers {
                    out.push_str(&field(Some(&self.column_name(*col).to_owned())));
                    out.push('\n');
                    let text = value.map(|value| match value {
                        Value::Null => String::new(),
                        value => value_text(value, &mut scratch).to_owned(),
                    });
                    out.push_str(&field(text.as_ref()));
                } else if let Some(value) = value
                    && !matches!(value, Value::Null)
                {
                    out.push_str(value_text(value, &mut scratch));
                }
            }
            Pick::Rows(picked) => {
                if headers {
                    let names: Vec<String> = columns
                        .iter()
                        .map(|column| field(Some(&column.name)))
                        .collect();
                    out.push_str(&names.join("\t"));
                    out.push('\n');
                }
                let loaded: Vec<usize> = picked.iter().map(|&at| self.row_at(at)).collect();
                for range in runs(&loaded) {
                    if is_added(range.start) {
                        for row in range {
                            let line: Vec<String> = (0..columns.len())
                                .map(|col| match self.shown_value(row, col) {
                                    Some(Value::Null) | None => String::new(),
                                    Some(value) => {
                                        field(Some(&value_text(&value, &mut scratch).to_owned()))
                                    }
                                })
                                .collect();
                            out.push_str(&line.join("\t"));
                            out.push('\n');
                        }
                        continue;
                    }
                    let start = range.start;
                    for (offset, row) in self
                        .rows(range)
                        .iter()
                        .flat_map(|rows| rows.iter())
                        .enumerate()
                    {
                        let edited = self.row_apart(start + offset);
                        let line: Vec<String> = edited
                            .as_ref()
                            .unwrap_or(row)
                            .iter()
                            .enumerate()
                            .map(|(col, read)| {
                                match edit::shown(&self.edit, start + offset, col, read).as_ref() {
                                    Value::Null => String::new(),
                                    value => {
                                        field(Some(&value_text(value, &mut scratch).to_owned()))
                                    }
                                }
                            })
                            .collect();
                        out.push_str(&line.join("\t"));
                        out.push('\n');
                    }
                }
                if out.ends_with('\n') {
                    out.pop();
                }
            }
            Pick::Block(rows, cols) => {
                let text = |value: Option<Value>, scratch: &mut String| match value {
                    Some(Value::Null) | None => String::new(),
                    Some(value) => field(Some(&value_text(&value, scratch).to_owned())),
                };
                let mut lines = Vec::new();
                if headers {
                    let names: Vec<String> = cols
                        .iter()
                        .map(|&col| field(Some(&self.column_name(col).to_owned())))
                        .collect();
                    lines.push(names.join("\t"));
                }
                for at in rows.clone() {
                    let row = self.row_at(at);
                    let line: Vec<String> = cols
                        .iter()
                        .map(|&col| text(self.shown_value(row, col), &mut scratch))
                        .collect();
                    lines.push(line.join("\t"));
                }
                out = lines.join("\n");
            }
        }
        out
    }
}

/// A value as one field of TSV that a spreadsheet reads: in quotes, with quotes doubled, when it
/// holds a tab, a line end or a quote.
pub fn field(text: Option<&String>) -> String {
    let Some(text) = text else {
        return String::new();
    };
    if text.contains(['\t', '\n', '\r', '"']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.clone()
    }
}

/// Rows as ranges of rows next to each other in the buffer, in the order given, so each range is
/// one read of the buffer.
fn runs(rows: &[usize]) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for &row in rows {
        match out.last_mut() {
            Some(last) if last.end == row => last.end = row + 1,
            _ => out.push(row..row + 1),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Found, field, runs, shown};
    use crate::edit::NEW_ROW;
    use crate::pins::Pins;
    use qd_core::Value;

    #[test]
    fn a_field_is_quoted_only_when_a_spreadsheet_needs_it() {
        let plain = "Linh Tran".to_owned();
        assert_eq!(field(Some(&plain)), "Linh Tran");
        assert_eq!(field(Some(&"a\tb".to_owned())), "\"a\tb\"");
        assert_eq!(field(Some(&"two\nlines".to_owned())), "\"two\nlines\"");
        assert_eq!(field(Some(&"say \"hi\"".to_owned())), "\"say \"\"hi\"\"\"");
        assert_eq!(field(None), "");
    }

    #[test]
    fn picked_rows_read_in_runs() {
        assert_eq!(runs(&[1, 2, 3, 7, 9, 10]), vec![1..4, 7..8, 9..11]);
        assert!(runs(&[]).is_empty());
        // Sorted, rows go in the order they show; a run is rows next to each other in both.
        assert_eq!(runs(&[5, 6, 2, 3, 9, 8]), vec![5..7, 2..4, 9..10, 8..9]);
    }

    #[test]
    fn a_cell_shows_the_first_line() {
        let mut scratch = String::new();
        assert_eq!(shown(&Value::Text("one\ntwo".into()), &mut scratch), "one…");
        assert_eq!(shown(&Value::Text("one".into()), &mut scratch), "one");
        let long = "x".repeat(500);
        assert_eq!(
            shown(&Value::Text(long), &mut scratch).chars().count(),
            super::SHOWN_CHARS + 1
        );
    }

    /// Found after the parts `parts`, each added as the search adds it, with Find at `at`
    /// after the first part.
    fn found_in_parts(
        parts: &[Vec<(usize, usize)>],
        at: Option<usize>,
        shows: impl Fn(usize) -> bool,
        place: impl Fn((usize, usize)) -> (usize, usize),
    ) -> Found {
        let mut found = Found::default();
        for (ix, part) in parts.iter().enumerate() {
            found.add(part.clone(), &shows, &place);
            if ix == 0 {
                found.current = at;
            }
        }
        found
    }

    #[test]
    fn cells_of_a_later_part_go_after_the_others() {
        let place = |cell: (usize, usize)| cell;
        let parts = [vec![(1, 1), (0, 2), (0, 0)], vec![(3, 1), (2, 0)], vec![]];
        let found = found_in_parts(&parts, Some(1), |_| true, place);
        assert_eq!(found.cells, [(0, 0), (0, 2), (1, 1), (2, 0), (3, 1)]);
        assert_eq!(found.current, Some(1));
    }

    #[test]
    fn sorted_rows_of_a_later_part_go_between_the_others() {
        // Shown from the top: rows 4, 0, 3, 1, 2.
        let shown_at = [1, 3, 4, 2, 0];
        let place = |(row, col): (usize, usize)| (shown_at[row], col);
        let parts = [vec![(0, 0), (1, 0)], vec![(2, 0), (3, 1), (4, 0)]];
        // Find is at (1, 0) after the first part; it stays there when (3, 1) goes before it.
        let found = found_in_parts(&parts, Some(1), |_| true, place);
        assert_eq!(found.cells, [(4, 0), (0, 0), (3, 1), (1, 0), (2, 0)]);
        assert_eq!(found.current, Some(3));
        let found = found_in_parts(&parts, Some(0), |_| true, place);
        assert_eq!(found.current, Some(1), "Find at (0, 0)");
    }

    #[test]
    fn cells_of_rows_that_do_not_show_stay_out() {
        let parts = [vec![(0, 0), (1, 0), (2, 3)], vec![(3, 0), (4, 1), (5, 2)]];
        let found = found_in_parts(&parts, None, |row| row % 2 == 0, |cell| cell);
        assert_eq!(found.cells, [(0, 0), (2, 3), (4, 1)]);
        let found = found_in_parts(
            &[vec![(1, 0)], vec![(3, 0)]],
            None,
            |row| row % 2 == 0,
            |c| c,
        );
        assert!(found.cells.is_empty());
        assert_eq!(found.current, None);
    }

    #[test]
    fn a_new_row_stays_between_the_rows_around_it() {
        // The first part reads the new row; it shows after row 2, which a later part finds.
        let new = NEW_ROW;
        let place = |(row, col): (usize, usize)| {
            let at = if row == new { 2 * 2 + 1 } else { 2 * row };
            (at, col)
        };
        let parts = [
            vec![(0, 1), (1, 0), (new, 0), (new, 2)],
            vec![(2, 1), (3, 0), (4, 0)],
        ];
        let found = found_in_parts(&parts, Some(2), |_| true, place);
        assert_eq!(
            found.cells,
            [(0, 1), (1, 0), (2, 1), (new, 0), (new, 2), (3, 0), (4, 0)]
        );
        assert_eq!(
            found.current,
            Some(3),
            "Find stays at the new row's first cell"
        );
    }

    #[test]
    fn pinned_columns_come_first_in_a_row() {
        let mut pins = Pins::default();
        pins.set(3, true);
        let place = |(row, col): (usize, usize)| (row, pins.place(col));
        let parts = [vec![(0, 0), (0, 3)], vec![(1, 1), (1, 3), (1, 4)]];
        let found = found_in_parts(&parts, None, |_| true, place);
        assert_eq!(found.cells, [(0, 3), (0, 0), (1, 3), (1, 1), (1, 4)]);
    }

    /// Parts added one by one end as one sort of every cell found, for many orders and
    /// filters (a fixed seed, so a failure repeats).
    #[test]
    fn parts_end_as_one_sort_of_every_cell() {
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        for round in 0..200 {
            let rows = 1 + next(60);
            let cols = 1 + next(5);
            let mut shown_at: Vec<usize> = (0..rows).collect();
            if round % 2 == 1 {
                for ix in (1..rows).rev() {
                    shown_at.swap(ix, next(ix + 1));
                }
            }
            let hidden: Vec<bool> = (0..rows).map(|_| round % 3 == 2 && next(4) == 0).collect();
            let place = |(row, col): (usize, usize)| (shown_at[row], col);
            let shows = |row: usize| !hidden[row];
            let mut parts = Vec::new();
            let mut row = 0;
            while row < rows {
                let end = (row + 1 + next(10)).min(rows);
                let part: Vec<_> = (row..end)
                    .flat_map(|row| (0..cols).map(move |col| (row, col)))
                    .filter(|_| next(3) == 0)
                    .collect();
                parts.push(part);
                row = end;
            }
            let found = found_in_parts(&parts, None, shows, place);
            let mut all: Vec<_> = parts
                .concat()
                .into_iter()
                .filter(|&(r, _)| shows(r))
                .collect();
            all.sort_by_key(|&cell| place(cell));
            assert_eq!(found.cells, all, "round {round}");
        }
    }
}
