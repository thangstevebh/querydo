//! What a Visual canvas holds and where: the query with the place of its boxes, the steps Undo goes
//! back, and the sizes everything on the canvas is drawn and hit by. No GPUI here: places are in
//! canvas units, pixels at 100%.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use qd_sql::Dialect;
use qd_sql::visual::{
    ColumnRef, Condition, FieldValue, Group, Grouping, Link, Op, Operand, Owner, Problem,
    ProblemKind, Query, SourceBody, SourceColumn, SourceId, Spot, Step, Table, Test, Warning,
    output_columns,
};
use qd_store::{BoxPlace, CanvasLayout};

pub const HEAD: f32 = 28.;
pub const ROW: f32 = 22.;
/// Rows of columns a box shows before it scrolls.
pub const MOST_ROWS: usize = 14;
/// A dragged box keeps at least these.
const LEAST_ROWS: usize = 2;
/// A table of more columns has Find column, and its used columns first.
pub const FIND_OVER: usize = 20;
pub const FIND: f32 = 32.;
const BOX_LEAST: f32 = 180.;
const BOX_MOST: f32 = 340.;

/// The app's first layout: the base table here, a new table this far beside the one it joins.
pub const MARGIN: f32 = 16.;
const BESIDE: f32 = 72.;
const UNDER: f32 = 24.;

pub const RESULT_WIDTH: f32 = 920.;
pub const RESULT_HEAD: f32 = 28.;
pub const RESULT_COLUMNS: f32 = 24.;
pub const RESULT_ROW: f32 = 28.;
pub const RESULT_MESSAGE: f32 = 22.;
/// A warning under a row has two lines: what repeats, and what to do instead.
pub const RESULT_WARNING: f32 = 36.;
pub const RESULT_FOOT: f32 = 28.;

pub const FILTER_WIDTH: f32 = 640.;
pub const FILTER_HEAD: f32 = 28.;
pub const FILTER_ROW: f32 = 26.;
/// Each level of a group goes in this far.
pub const FILTER_INDENT: f32 = 22.;

pub const LEAST_ZOOM: f32 = 0.25;
pub const MOST_ZOOM: f32 = 2.;
const ZOOMS: [f32; 10] = [0.25, 0.33, 0.5, 0.67, 0.8, 1., 1.25, 1.5, 1.75, 2.];

/// Undo goes back this far.
const MOST_STEPS: usize = 100;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pos {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub fn pos(x: f32, y: f32) -> Pos {
    Pos { x, y }
}

impl Area {
    pub fn right(self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    pub fn contains(self, at: Pos) -> bool {
        (self.x..self.right()).contains(&at.x) && (self.y..self.bottom()).contains(&at.y)
    }

    fn meets(self, other: Area) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    fn around(self, other: Area) -> Area {
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        Area {
            x,
            y,
            w: self.right().max(other.right()) - x,
            h: self.bottom().max(other.bottom()) - y,
        }
    }
}

/// One canvas: the main one, or a subquery's. Everything a change of it can change; the zoom and
/// where it is scrolled to are not.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Board {
    pub query: Query,
    pub boxes: BTreeMap<SourceId, BoxPlace>,
    pub result: Pos,
    pub filter: Pos,
    /// The places on the canvas of each subquery box, kept while this canvas shows.
    pub inner: BTreeMap<SourceId, Places>,
}

/// The places of a subquery's canvas: its query is in the box's source.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Places {
    pub boxes: BTreeMap<SourceId, BoxPlace>,
    pub result: Pos,
    pub filter: Pos,
    pub inner: BTreeMap<SourceId, Places>,
}

/// The steps Undo goes back through.
pub struct History<T> {
    undo: Vec<T>,
    redo: Vec<T>,
    /// Steps recorded so far.
    count: u64,
}

impl<T> Default for History<T> {
    fn default() -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            count: 0,
        }
    }
}

impl<T: Clone> History<T> {
    /// `before` is what a change found.
    pub fn record(&mut self, before: T) {
        self.count += 1;
        self.redo.clear();
        if self.undo.len() == MOST_STEPS {
            self.undo.remove(0);
        }
        self.undo.push(before);
    }

    pub fn undo(&mut self, now: &T) -> Option<T> {
        let before = self.undo.pop()?;
        self.redo.push(now.clone());
        Some(before)
    }

    pub fn redo(&mut self, now: &T) -> Option<T> {
        let after = self.redo.pop()?;
        self.undo.push(now.clone());
        Some(after)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// What Undo would bring back.
    pub fn next_undo(&self) -> Option<&T> {
        self.undo.last()
    }

    /// What Redo would bring back.
    pub fn next_redo(&self) -> Option<&T> {
        self.redo.last()
    }

    pub fn count(&self) -> u64 {
        self.count
    }

    /// The last step taken back as if it had not been made: Redo does not bring it.
    pub fn take_last(&mut self) -> Option<T> {
        self.undo.pop()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
}

/// How the canvas uses a column: the marks of its row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Use {
    pub joined: bool,
    pub filtered: bool,
    pub shown: bool,
}

pub type Uses = HashMap<ColumnRef, Use>;

pub fn uses(query: &Query) -> Uses {
    let mut uses = Uses::new();
    for join in &query.joins {
        each_column(&join.on, &mut |column| {
            uses.entry(column.clone()).or_default().joined = true;
        });
    }
    each_column(&query.filter, &mut |column| {
        uses.entry(column.clone()).or_default().filtered = true;
    });
    for field in &query.fields {
        if let FieldValue::Column(column) = &field.value {
            let found = uses.entry(column.clone()).or_default();
            found.shown |= field.show;
            found.filtered |= field.filter.is_some() || matches!(field.group, Grouping::CountIf(_));
        }
    }
    uses
}

fn each_column(group: &Group, visit: &mut impl FnMut(&ColumnRef)) {
    for item in &group.items {
        match item {
            Condition::Test { column, test } => {
                visit(column);
                each_operand(test, visit);
            }
            Condition::Group(inner) => each_column(inner, visit),
            Condition::Exists { query, .. } => each_column(&query.filter, visit),
            Condition::Custom(_) => {}
        }
    }
}

fn each_operand(test: &Test, visit: &mut impl FnMut(&ColumnRef)) {
    let operands = match test {
        Test::Compare { right, .. } => vec![right],
        Test::Between { low, high } => vec![low, high],
        Test::In { .. } | Test::Null { .. } => Vec::new(),
    };
    for operand in operands {
        if let Operand::Column(column) = operand {
            visit(column);
        }
    }
}

/// A row of a box's list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    Used,
    All,
    Column(usize),
    /// A column the canvas uses that the table no longer has.
    Gone(String),
}

/// The rows of a box with `find` typed in its Find column: the columns that match alone.
pub fn lines(id: SourceId, table: &Table, uses: &Uses, find: &str) -> Vec<Line> {
    let mut gone: Vec<Line> = uses
        .keys()
        .filter(|used| used.source == id && table.column(&used.column).is_none())
        .map(|used| used.column.clone())
        .map(Line::Gone)
        .collect();
    gone.sort_by(|a, b| match (a, b) {
        (Line::Gone(a), Line::Gone(b)) => a.cmp(b),
        _ => std::cmp::Ordering::Equal,
    });
    let find = find.trim().to_lowercase();
    if !find.is_empty() {
        gone.retain(|line| matches!(line, Line::Gone(name) if name.to_lowercase().contains(&find)));
        gone.extend(
            table
                .columns
                .iter()
                .enumerate()
                .filter(|(_, column)| column.name.to_lowercase().contains(&find))
                .map(|(ix, _)| Line::Column(ix)),
        );
        return gone;
    }
    let all = (0..table.columns.len()).map(Line::Column);
    if table.columns.len() <= FIND_OVER {
        return all.chain(gone).collect();
    }
    let used = |ix: &usize| {
        uses.contains_key(&ColumnRef {
            source: id,
            column: table.columns[*ix].name.clone(),
        })
    };
    let mut lines: Vec<Line> = (0..table.columns.len())
        .filter(used)
        .map(Line::Column)
        .collect();
    lines.append(&mut gone);
    if lines.is_empty() {
        return all.collect();
    }
    lines.insert(0, Line::Used);
    lines.push(Line::All);
    lines.extend(
        (0..table.columns.len())
            .filter(|ix| !used(ix))
            .map(Line::Column),
    );
    lines
}

/// A box as it stands on the canvas.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub id: SourceId,
    pub area: Area,
    /// Room under the head for "Not joined…".
    pub note: f32,
    /// Room for the Find column field, or 0.
    pub find: f32,
    pub lines: Vec<Line>,
    /// How far the list is scrolled.
    pub scroll: f32,
}

impl Frame {
    pub fn head(&self) -> Area {
        Area {
            h: HEAD,
            ..self.area
        }
    }

    pub fn list(&self) -> Area {
        let top = HEAD + self.note + self.find;
        Area {
            y: self.area.y + top,
            h: self.area.h - top,
            ..self.area
        }
    }

    pub fn most_scroll(&self) -> f32 {
        (self.lines.len() as f32 * ROW - self.list().h).max(0.)
    }

    /// The rows in sight, and the top of each from the top of the list.
    pub fn shown(&self) -> impl Iterator<Item = (&Line, f32)> {
        let first = (self.scroll / ROW).floor().max(0.) as usize;
        let room = self.list().h;
        self.lines
            .iter()
            .enumerate()
            .skip(first)
            .map(|(ix, line)| (line, ix as f32 * ROW - self.scroll))
            .take_while(move |(_, top)| *top < room)
    }

    /// The row at `at`; `None` outside the list, its headings included.
    pub fn column_at(&self, at: Pos, table: &Table) -> Option<String> {
        let list = self.list();
        if !list.contains(at) {
            return None;
        }
        match self
            .lines
            .get(((at.y - list.y + self.scroll) / ROW) as usize)?
        {
            Line::Column(ix) => Some(table.columns.get(*ix)?.name.clone()),
            Line::Gone(_) | Line::Used | Line::All => None,
        }
    }

    /// Where a line to `column` ends: the middle of its row, or the edge of the list it is
    /// scrolled past.
    pub fn row_y(&self, column: &str, table: &Table) -> f32 {
        let list = self.list();
        let at = self.lines.iter().position(|line| match line {
            Line::Column(ix) => table
                .columns
                .get(*ix)
                .is_some_and(|found| found.name == column),
            Line::Gone(name) => name == column,
            Line::Used | Line::All => false,
        });
        let Some(at) = at else {
            return self.area.y + HEAD / 2.;
        };
        let y = list.y + at as f32 * ROW + ROW / 2. - self.scroll;
        y.clamp(list.y, (list.bottom() - 1.).max(list.y))
    }
}

/// A character of the names and types in the list, at the sizes the box draws them.
const NAME_CHAR: f32 = 6.95;
const TYPE_CHAR: f32 = 6.35;
const TITLE_CHAR: f32 = 7.3;
const ICON_ROOM: f32 = 17.;
/// Subquery, Open and the × on the head of a subquery box.
const SUBQUERY_END: f32 = 166.;

/// As wide as its names ask, within bounds: the same whatever is ticked or found.
fn width(table: &Table, alias: &str, look: Look) -> f32 {
    let chars = |text: &str| text.chars().count() as f32;
    let count = if table.columns.len() > FIND_OVER {
        80.
    } else {
        0.
    };
    // The short name is the only name of a subquery; Base is wider than the × of the others.
    let end = match (look.sub, look.base) {
        (true, _) => SUBQUERY_END,
        (_, true) => chars(alias) * 6.7 + 64.,
        _ => chars(alias) * 6.7 + 48.,
    };
    let head = 8. + ICON_ROOM + chars(&table.name) * TITLE_CHAR + 6. + end;
    let rows = table.columns.iter().map(|column| {
        let icons = 2. * ICON_ROOM;
        26. + chars(&column.name) * NAME_CHAR + icons + chars(&column.type_name) * TYPE_CHAR + 8.
    });
    rows.fold(head + count, f32::max)
        .clamp(BOX_LEAST, BOX_MOST)
        .ceil()
}

/// The lines "Not joined…" takes in a box of `width`, with the room around them.
fn note_height(width: f32) -> f32 {
    const TEXT: f32 = 400.;
    10. + 16. * (TEXT / (width - 16.)).ceil()
}

/// What a box shows beside its table.
#[derive(Clone, Copy, Debug, Default)]
pub struct Look<'a> {
    /// The table of the tab, whose head says Base.
    pub base: bool,
    /// A subquery, whose head has Open.
    pub sub: bool,
    pub loose: bool,
    pub find: &'a str,
    pub scroll: f32,
}

pub fn frame(
    id: SourceId,
    alias: &str,
    table: &Table,
    place: BoxPlace,
    uses: &Uses,
    look: Look,
) -> Frame {
    let w = width(table, alias, look);
    let note = if look.loose { note_height(w) } else { 0. };
    let find = if table.columns.len() > FIND_OVER {
        FIND
    } else {
        0.
    };
    // A box with nothing to list keeps room to say so.
    let whole = match lines(id, table, uses, "").len() {
        0 => LEAST_ROWS,
        whole => whole,
    };
    let top = HEAD + note + find;
    let rows = match place.height {
        Some(height) => height
            .max(rows_height(LEAST_ROWS.min(whole)))
            .min(rows_height(whole)),
        None => rows_height(whole.min(MOST_ROWS)),
    };
    let mut frame = Frame {
        id,
        area: Area {
            x: place.x,
            y: place.y,
            w,
            h: top + rows + 1.,
        },
        note,
        find,
        lines: lines(id, table, uses, look.find),
        scroll: look.scroll,
    };
    frame.scroll = frame.scroll.clamp(0., frame.most_scroll());
    frame
}

fn rows_height(rows: usize) -> f32 {
    rows as f32 * ROW
}

/// A join as drawn: a line for each pair of columns it matches, and its label on the first.
#[derive(Clone, Debug, PartialEq)]
pub struct Wire {
    pub join: SourceId,
    pub curves: Vec<Curve>,
    pub label: Pos,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Curve {
    /// The condition of the join the line is for.
    pub condition: usize,
    pub from: Pos,
    pub from_bend: Pos,
    pub to_bend: Pos,
    pub to: Pos,
}

impl Curve {
    pub fn at(&self, t: f32) -> Pos {
        let u = 1. - t;
        let mix = |a: f32, b: f32, c: f32, d: f32| {
            u * u * u * a + 3. * u * u * t * b + 3. * u * t * t * c + t * t * t * d
        };
        pos(
            mix(self.from.x, self.from_bend.x, self.to_bend.x, self.to.x),
            mix(self.from.y, self.from_bend.y, self.to_bend.y, self.to.y),
        )
    }

    /// How far `at` is from the line.
    pub fn distance(&self, at: Pos) -> f32 {
        const PARTS: usize = 24;
        let mut nearest = f32::MAX;
        let mut before = self.from;
        for part in 1..=PARTS {
            let next = self.at(part as f32 / PARTS as f32);
            nearest = nearest.min(to_segment(at, before, next));
            before = next;
        }
        nearest
    }
}

/// Room for the name of a join: "Right" is the widest.
const JOIN_NAME: (f32, f32) = (44., 18.);

/// Where the name of a join goes on its line: the place nearest to the middle that nothing of
/// `over` covers, or the middle when all of the line is covered.
pub fn name_place(line: &Curve, over: &[Area]) -> Pos {
    const STEPS: usize = 32;
    let free = |at: &Pos| {
        let (w, h) = JOIN_NAME;
        let name = Area {
            x: at.x - w / 2.,
            y: at.y - h / 2.,
            w,
            h,
        };
        !over.iter().any(|area| area.meets(name))
    };
    (0..=STEPS)
        .flat_map(|step| {
            let away = 0.5 * step as f32 / STEPS as f32;
            [0.5 - away, 0.5 + away]
        })
        .map(|t| line.at(t))
        .find(free)
        .unwrap_or_else(|| line.at(0.5))
}

fn to_segment(at: Pos, a: Pos, b: Pos) -> f32 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let length = dx * dx + dy * dy;
    let t = if length == 0. {
        0.
    } else {
        (((at.x - a.x) * dx + (at.y - a.y) * dy) / length).clamp(0., 1.)
    };
    ((at.x - a.x - t * dx).powi(2) + (at.y - a.y - t * dy).powi(2)).sqrt()
}

/// From the side of one box that faces the other; boxes one above the other leave by the right.
fn curve(condition: usize, from: Area, from_y: f32, to: Area, to_y: f32) -> Curve {
    let (from_x, to_x, from_way, to_way) = if from.right() <= to.x {
        (from.right(), to.x, 1., -1.)
    } else if to.right() <= from.x {
        (from.x, to.right(), -1., 1.)
    } else {
        (from.right(), to.right(), 1., 1.)
    };
    let bend = ((to_x - from_x).abs() / 2.).max(28.);
    Curve {
        condition,
        from: pos(from_x, from_y),
        from_bend: pos(from_x + from_way * bend, from_y),
        to_bend: pos(to_x + to_way * bend, to_y),
        to: pos(to_x, to_y),
    }
}

/// The columns a box lists: its table's, or the rows a subquery's Result shows, as a table named by
/// the box's short name.
pub fn table_of(query: &Query, id: SourceId, dialect: Dialect) -> Option<Cow<'_, Table>> {
    let source = query.source(id)?;
    match &source.body {
        SourceBody::Table(table) => Some(Cow::Borrowed(table)),
        SourceBody::Subquery(inner) => Some(Cow::Owned(Table {
            name: source.alias.clone(),
            columns: output_columns(inner, dialect)
                .into_iter()
                .map(|column| SourceColumn {
                    name: column.name,
                    type_name: column.type_name,
                })
                .collect(),
            ..Table::default()
        })),
    }
}

/// The conditions that join a new box `id` along `link`: each column of its key equals the
/// column that points at it.
pub fn link_on(id: SourceId, link: &Link) -> Vec<Condition> {
    link.columns
        .iter()
        .map(|(here, there)| Condition::Test {
            column: ColumnRef::new(id, there),
            test: Test::Compare {
                op: Op::Eq,
                right: Operand::Column(ColumnRef::new(link.source, here)),
            },
        })
        .collect()
}

/// Whether box `id` is a subquery.
pub fn is_subquery(query: &Query, id: SourceId) -> bool {
    query
        .source(id)
        .is_some_and(|source| matches!(source.body, SourceBody::Subquery(_)))
}

/// The query a place of the problems is in: `path` goes down from `query`.
pub fn query_at<'a>(query: &'a Query, path: &[Step]) -> Option<&'a Query> {
    let Some((first, rest)) = path.split_first() else {
        return Some(query);
    };
    let inner = match first {
        Step::Subquery(id) => match &query.source(*id)?.body {
            SourceBody::Subquery(inner) => inner,
            SourceBody::Table(_) => return None,
        },
        Step::Exists(at) => {
            let group = match at.owner {
                Owner::Filter => &query.filter,
                Owner::Join(id) => &query.joins.iter().find(|join| join.source == id)?.on,
            };
            match condition_at(group, &at.path)? {
                Condition::Exists { query, .. } => query,
                _ => return None,
            }
        }
    };
    query_at(inner, rest)
}

pub fn wires(query: &Query, frames: &[Frame], dialect: Dialect) -> Vec<Wire> {
    let frame = |id: SourceId| frames.iter().find(|frame| frame.id == id);
    query
        .joins
        .iter()
        .filter_map(|join| {
            let own = frame(join.source)?;
            let curves: Vec<Curve> = join
                .on
                .items
                .iter()
                .enumerate()
                .filter_map(|(ix, item)| {
                    let Condition::Test { column, test } = item else {
                        return None;
                    };
                    let Operand::Column(right) = first_column(test)? else {
                        return None;
                    };
                    if right.source == column.source {
                        return None;
                    }
                    let (one, other) = (frame(column.source)?, frame(right.source)?);
                    let one_table = table_of(query, column.source, dialect)?;
                    let other_table = table_of(query, right.source, dialect)?;
                    Some(curve(
                        ix,
                        one.area,
                        one.row_y(&column.column, &one_table),
                        other.area,
                        other.row_y(&right.column, &other_table),
                    ))
                })
                .collect();
            let label = curves
                .first()
                .map_or(pos(own.area.x, own.area.y + HEAD / 2.), |curve| {
                    curve.at(0.5)
                });
            Some(Wire {
                join: join.source,
                curves,
                label,
            })
        })
        .collect()
}

fn first_column(test: &Test) -> Option<&Operand> {
    let operands = match test {
        Test::Compare { right, .. } => vec![right],
        Test::Between { low, high } => vec![low, high],
        Test::In { .. } | Test::Null { .. } => Vec::new(),
    };
    operands
        .into_iter()
        .find(|operand| matches!(operand, Operand::Column(_)))
}

/// Where a new box goes: right of the one it joins, or of the last one; then [`free_place`].
pub fn place_beside(frames: &[Frame], joined: Option<SourceId>) -> Pos {
    let beside = joined
        .and_then(|id| frames.iter().find(|frame| frame.id == id))
        .or(frames.last());
    let Some(beside) = beside else {
        return pos(MARGIN, MARGIN);
    };
    pos(beside.area.right() + BESIDE, beside.area.y)
}

/// `area` moved down to the first place where it is on no box.
pub fn free_place(frames: &[Frame], mut area: Area) -> Pos {
    while let Some(under) = frames.iter().find(|frame| frame.area.meets(area)) {
        area.y = under.area.bottom() + UNDER;
    }
    pos(area.x, area.y)
}

/// The Result box goes under the boxes when one of them covers it; otherwise it stays where the
/// user left it.
pub fn result_place(frames: &[Frame], result: Pos, height: f32) -> Pos {
    let area = Area {
        x: result.x,
        y: result.y,
        w: RESULT_WIDTH,
        h: height,
    };
    if !frames.iter().any(|frame| frame.area.meets(area)) {
        return result;
    }
    pos(result.x, under(frames))
}

/// Under the lowest box.
pub fn under(frames: &[Frame]) -> f32 {
    let lowest = frames.iter().map(|frame| frame.area.bottom());
    lowest.fold(0., f32::max) + UNDER
}

/// What shows under a row of the Result box: the first problem of the row, its value, its
/// Filter or its Count if; else a warning that its total counts rows more than once.
#[derive(Clone, Debug, PartialEq)]
pub enum Note<'a> {
    Problem(&'a Problem),
    Warning(&'a Warning),
}

impl Note<'_> {
    pub fn height(&self) -> f32 {
        match self {
            Note::Problem(_) => RESULT_MESSAGE,
            Note::Warning(_) => RESULT_WARNING,
        }
    }
}

/// The note of each row that has one.
pub fn row_notes<'a>(
    problems: &'a [Problem],
    warnings: &'a [Warning],
) -> BTreeMap<usize, Note<'a>> {
    let mut found = BTreeMap::new();
    for problem in problems.iter().filter(|problem| problem.at.path.is_empty()) {
        if let Spot::Field(ix) | Spot::FieldFilter(ix) | Spot::CountIf(ix) = problem.at.spot {
            found.entry(ix).or_insert(Note::Problem(problem));
        }
    }
    for warning in warnings.iter().filter(|warning| warning.at.path.is_empty()) {
        if let Spot::Field(ix) = warning.at.spot {
            found.entry(ix).or_insert(Note::Warning(warning));
        }
    }
    found
}

/// The problems of Limit and Offset, and of the query as a whole that its head can fix (Distinct
/// with grouping), under the head of the Result box.
pub fn head_notes(problems: &[Problem]) -> Vec<&Problem> {
    problems
        .iter()
        .filter(|problem| {
            problem.at.path.is_empty()
                && match problem.at.spot {
                    Spot::Limit | Spot::Offset => true,
                    Spot::Query => problem.kind == ProblemKind::DistinctGrouped,
                    _ => false,
                }
        })
        .collect()
}

pub fn result_height(rows: usize, notes: &BTreeMap<usize, Note>, head_notes: usize) -> f32 {
    RESULT_HEAD
        + head_notes as f32 * RESULT_MESSAGE
        + RESULT_COLUMNS
        + rows as f32 * RESULT_ROW
        + notes.values().map(Note::height).sum::<f32>()
        + RESULT_FOOT
        + 2.
}

/// Where the rows of the Result box start, from its top.
pub fn rows_top(head_notes: usize) -> f32 {
    RESULT_HEAD + head_notes as f32 * RESULT_MESSAGE + RESULT_COLUMNS
}

/// The top of row `ix` from the top of the Result box.
pub fn row_top(ix: usize, notes: &BTreeMap<usize, Note>, head_notes: usize) -> f32 {
    let above: f32 = notes.range(..ix).map(|(_, note)| note.height()).sum();
    rows_top(head_notes) + ix as f32 * RESULT_ROW + above
}

/// The gap between the rows of the Result box nearest `y`, from its top: where a row dropped
/// there goes.
pub fn result_gap(y: f32, rows: usize, notes: &BTreeMap<usize, Note>, head_notes: usize) -> usize {
    let mut top = rows_top(head_notes);
    for ix in 0..rows {
        let note = notes.get(&ix).map_or(0., Note::height);
        if y < top + (RESULT_ROW + note) / 2. {
            return ix;
        }
        top += RESULT_ROW + note;
    }
    rows
}

/// A line of the Filter box. Paths lead through the groups to a condition, from the box's own
/// group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterLine {
    /// All of or Any of, for the group at the path.
    Group {
        path: Vec<usize>,
        depth: usize,
    },
    Condition {
        path: Vec<usize>,
        depth: usize,
    },
    /// Add Condition and Add Group of the group at the path.
    Add {
        path: Vec<usize>,
        depth: usize,
    },
    /// What to fix in the condition above.
    Problem {
        path: Vec<usize>,
        depth: usize,
    },
}

impl FilterLine {
    pub fn height(&self) -> f32 {
        match self {
            FilterLine::Problem { .. } => RESULT_MESSAGE,
            _ => FILTER_ROW,
        }
    }
}

/// The lines of the Filter box. Empty, it has only its Add line; with conditions, its own All of
/// or Any of comes first. `problems` are the paths of the conditions that have one.
pub fn filter_lines(filter: &Group, problems: &[Vec<usize>]) -> Vec<FilterLine> {
    let mut lines = Vec::new();
    if !filter.items.is_empty() {
        lines.push(FilterLine::Group {
            path: Vec::new(),
            depth: 0,
        });
    }
    group_lines(filter, &mut Vec::new(), 1, problems, &mut lines);
    lines
}

fn group_lines(
    group: &Group,
    path: &mut Vec<usize>,
    depth: usize,
    problems: &[Vec<usize>],
    lines: &mut Vec<FilterLine>,
) {
    let add_depth = if path.is_empty() && group.items.is_empty() {
        0
    } else {
        depth
    };
    for (ix, item) in group.items.iter().enumerate() {
        path.push(ix);
        match item {
            Condition::Group(inner) => {
                lines.push(FilterLine::Group {
                    path: path.clone(),
                    depth,
                });
                group_lines(inner, path, depth + 1, problems, lines);
            }
            _ => {
                lines.push(FilterLine::Condition {
                    path: path.clone(),
                    depth,
                });
                if problems.contains(path) {
                    lines.push(FilterLine::Problem {
                        path: path.clone(),
                        depth,
                    });
                }
            }
        }
        path.pop();
    }
    lines.push(FilterLine::Add {
        path: path.clone(),
        depth: add_depth,
    });
}

pub fn filter_height(lines: &[FilterLine]) -> f32 {
    FILTER_HEAD + lines.iter().map(FilterLine::height).sum::<f32>() + 6.
}

/// The top of line `ix` from the top of the Filter box.
pub fn filter_line_top(lines: &[FilterLine], ix: usize) -> f32 {
    FILTER_HEAD
        + lines[..ix.min(lines.len())]
            .iter()
            .map(FilterLine::height)
            .sum::<f32>()
}

/// The condition at `path` of `group`.
pub fn condition_at<'a>(group: &'a Group, path: &[usize]) -> Option<&'a Condition> {
    let (first, rest) = path.split_first()?;
    let item = group.items.get(*first)?;
    match (rest.is_empty(), item) {
        (true, _) => Some(item),
        (false, Condition::Group(inner)) => condition_at(inner, rest),
        _ => None,
    }
}

pub fn condition_at_mut<'a>(group: &'a mut Group, path: &[usize]) -> Option<&'a mut Condition> {
    let (first, rest) = path.split_first()?;
    let item = group.items.get_mut(*first)?;
    match (rest.is_empty(), item) {
        (true, item) => Some(item),
        (false, Condition::Group(inner)) => condition_at_mut(inner, rest),
        _ => None,
    }
}

/// The group at `path`: the box's own for an empty path.
pub fn group_at_mut<'a>(group: &'a mut Group, path: &[usize]) -> Option<&'a mut Group> {
    if path.is_empty() {
        return Some(group);
    }
    match condition_at_mut(group, path)? {
        Condition::Group(inner) => Some(inner),
        _ => None,
    }
}

/// Removes the condition or group at `path`.
pub fn remove_condition(group: &mut Group, path: &[usize]) -> bool {
    let Some((last, parent)) = path.split_last() else {
        return false;
    };
    match group_at_mut(group, parent) {
        Some(parent) if *last < parent.items.len() => {
            parent.items.remove(*last);
            true
        }
        _ => false,
    }
}

/// The row moved into `gap`, as drawn before the move.
pub fn move_row<T>(rows: &mut Vec<T>, from: usize, gap: usize) -> usize {
    let to = if gap > from { gap - 1 } else { gap };
    let row = rows.remove(from);
    rows.insert(to, row);
    to
}

/// The Filter box goes under the boxes and the Result box when one of them covers it.
pub fn filter_place(frames: &[Frame], result: Area, filter: Pos, height: f32) -> Pos {
    let area = Area {
        x: filter.x,
        y: filter.y,
        w: FILTER_WIDTH,
        h: height,
    };
    if !area.meets(result) && !frames.iter().any(|frame| frame.area.meets(area)) {
        return filter;
    }
    pos(filter.x, under(frames).max(result.bottom() + UNDER))
}

/// Everything on the canvas, for Fit and for how far it scrolls.
pub fn extent(frames: &[Frame], result: Area, filter: Area) -> Area {
    frames.iter().fold(result.around(filter), |extent, frame| {
        extent.around(frame.area)
    })
}

/// What of the canvas shows: its top left corner, and the zoom.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub scroll: Pos,
    pub zoom: f32,
}

impl Default for View {
    fn default() -> Self {
        Self {
            scroll: Pos::default(),
            zoom: 1.,
        }
    }
}

impl View {
    /// `at` in pixels from the corner of the canvas's area.
    pub fn to_canvas(self, at: Pos) -> Pos {
        pos(
            self.scroll.x + at.x / self.zoom,
            self.scroll.y + at.y / self.zoom,
        )
    }

    pub fn to_screen(self, at: Pos) -> Pos {
        pos(
            (at.x - self.scroll.x) * self.zoom,
            (at.y - self.scroll.y) * self.zoom,
        )
    }

    /// All of `area` is in sight.
    pub fn shows(self, area: Area, room: Pos) -> bool {
        let (from, to) = (
            self.to_screen(pos(area.x, area.y)),
            self.to_screen(pos(area.right(), area.bottom())),
        );
        from.x >= 0. && from.y >= 0. && to.x <= room.x && to.y <= room.y
    }

    /// Keeps something of `extent` in sight.
    pub fn held(mut self, extent: Area, room: Pos) -> Self {
        const KEPT: f32 = 48.;
        let (w, h) = (room.x / self.zoom, room.y / self.zoom);
        let hold = |scroll: f32, from: f32, to: f32, room: f32| {
            let (least, most) = (from + KEPT - room, to - KEPT);
            scroll.clamp(least.min(from), most.max(from))
        };
        self.scroll = pos(
            hold(self.scroll.x, extent.x, extent.right(), w),
            hold(self.scroll.y, extent.y, extent.bottom(), h),
        );
        self
    }

    /// Another zoom with the canvas under `at` staying where it is.
    pub fn zoomed(self, zoom: f32, at: Pos) -> Self {
        let zoom = zoom.clamp(LEAST_ZOOM, MOST_ZOOM);
        let under = self.to_canvas(at);
        Self {
            scroll: pos(under.x - at.x / zoom, under.y - at.y / zoom),
            zoom,
        }
    }

    /// The next step of zoom up or down.
    pub fn step(self, closer: bool) -> f32 {
        const NEAR: f32 = 0.005;
        let next = if closer {
            ZOOMS.iter().find(|zoom| **zoom > self.zoom + NEAR)
        } else {
            ZOOMS.iter().rev().find(|zoom| **zoom < self.zoom - NEAR)
        };
        next.copied().unwrap_or(self.zoom)
    }

    /// Everything in sight, no larger than 100%.
    pub fn fit(extent: Area, room: Pos) -> Self {
        let (w, h) = (room.x - 2. * MARGIN, room.y - 2. * MARGIN);
        let zoom = (w / extent.w).min(h / extent.h).clamp(LEAST_ZOOM, 1.);
        Self {
            scroll: pos(extent.x - MARGIN / zoom, extent.y - MARGIN / zoom),
            zoom,
        }
    }

    /// Scrolls no further than it takes to show `area`; its top left corner when it is too big.
    pub fn showing(mut self, area: Area, room: Pos) -> Self {
        let pad = MARGIN / self.zoom;
        let show = |scroll: f32, from: f32, to: f32, room: f32| {
            if from - pad < scroll || to - from + 2. * pad > room {
                from - pad
            } else if to + pad > scroll + room {
                to + pad - room
            } else {
                scroll
            }
        };
        self.scroll = pos(
            show(self.scroll.x, area.x, area.right(), room.x / self.zoom),
            show(self.scroll.y, area.y, area.bottom(), room.y / self.zoom),
        );
        self
    }
}

impl Board {
    /// The canvas a table opens with the first time, or a subquery's before it has places.
    pub fn new(query: Query, dialect: Dialect) -> Self {
        let mut boxes = BTreeMap::new();
        if let Some(base) = query.sources.first() {
            boxes.insert(base.id, place(pos(MARGIN, MARGIN)));
        }
        let mut board = Self {
            query,
            boxes,
            ..Self::default()
        };
        let height = result_height(board.query.fields.len(), &BTreeMap::new(), 0);
        let frames = board.frames(&uses(&board.query), dialect, |_| Look::default());
        board.result = result_place(&frames, pos(MARGIN, MARGIN), height);
        board.filter = pos(MARGIN, board.result.y + height + UNDER);
        board.place_missing(dialect);
        board
    }

    /// A canvas read back, the places of its subqueries' canvases with it.
    pub fn open(query: Query, view: &qd_store::View, dialect: Dialect) -> Self {
        let places = places_of(&query, view);
        Self::placed(query, places, dialect)
    }

    /// A box with no place, from a file edited by hand, gets one.
    fn placed(query: Query, places: Places, dialect: Dialect) -> Self {
        let mut board = Self {
            boxes: places.boxes,
            result: places.result,
            filter: places.filter,
            inner: places.inner,
            query,
        };
        board.place_missing(dialect);
        board
    }

    fn place_missing(&mut self, dialect: Dialect) {
        let query = &self.query;
        self.boxes.retain(|id, _| query.source(*id).is_some());
        self.inner.retain(|id, _| is_subquery(query, *id));
        let without: Vec<SourceId> = query
            .sources
            .iter()
            .map(|source| source.id)
            .filter(|id| !self.boxes.contains_key(id))
            .collect();
        for id in without {
            let frames = self.frames(&Uses::new(), dialect, |_| Look::default());
            self.boxes.insert(id, place(place_beside(&frames, None)));
        }
    }

    /// The boxes as they stand, in the order of the query.
    pub fn frames<'a>(
        &self,
        uses: &Uses,
        dialect: Dialect,
        look: impl Fn(SourceId) -> Look<'a>,
    ) -> Vec<Frame> {
        self.query
            .sources
            .iter()
            .enumerate()
            .filter_map(|(ix, source)| {
                let table = table_of(&self.query, source.id, dialect)?;
                let place = *self.boxes.get(&source.id)?;
                let look = Look {
                    base: ix == 0,
                    sub: is_subquery(&self.query, source.id),
                    ..look(source.id)
                };
                Some(frame(source.id, &source.alias, &table, place, uses, look))
            })
            .collect()
    }

    /// The canvas of the subquery of box `id`.
    pub fn open_inner(&self, id: SourceId, dialect: Dialect) -> Option<Board> {
        let SourceBody::Subquery(query) = &self.query.source(id)?.body else {
            return None;
        };
        let query = Query::clone(query);
        Some(match self.inner.get(&id) {
            Some(places) => Self::placed(query, places.clone(), dialect),
            None => Self::new(query, dialect),
        })
    }

    /// What the canvas of the subquery of box `id` became, back in its box.
    pub fn put_inner(&mut self, id: SourceId, board: Board) {
        let Some(source) = self.query.source_mut(id) else {
            return;
        };
        source.body = SourceBody::Subquery(Box::new(board.query));
        self.inner.insert(
            id,
            Places {
                boxes: board.boxes,
                result: board.result,
                filter: board.filter,
                inner: board.inner,
            },
        );
    }

    /// Puts the places into `layout`, whose other parts stay.
    pub fn write_layout(&self, layout: &mut CanvasLayout) {
        write_places(&self.query, &self.boxes, self.result, self.filter, layout);
    }
}

fn write_places(
    query: &Query,
    boxes: &BTreeMap<SourceId, BoxPlace>,
    result: Pos,
    filter: Pos,
    layout: &mut CanvasLayout,
) {
    layout.boxes = boxes
        .iter()
        .filter(|(id, _)| query.source(**id).is_some())
        .map(|(id, place)| (*id, *place))
        .collect();
    layout.result = [result.x, result.y];
    layout.filter = [filter.x, filter.y];
}

/// The places of the subquery canvases under `inner` into `children`, with how each is looked at
/// (`views`, by the way down to it); `query` holds their boxes.
pub fn write_children(
    query: &Query,
    inner: &BTreeMap<SourceId, Places>,
    path: &mut Vec<SourceId>,
    views: &HashMap<Vec<SourceId>, View>,
    children: &mut BTreeMap<SourceId, qd_store::View>,
) {
    children.retain(|id, _| inner.contains_key(id) && is_subquery(query, *id));
    for (id, places) in inner {
        let Some(SourceBody::Subquery(sub)) = query.source(*id).map(|source| &source.body) else {
            continue;
        };
        path.push(*id);
        let child = children.entry(*id).or_default();
        write_places(
            sub,
            &places.boxes,
            places.result,
            places.filter,
            &mut child.layout,
        );
        let view = views.get(path).copied().unwrap_or_default();
        child.layout.zoom = view.zoom;
        child.layout.scroll = [view.scroll.x, view.scroll.y];
        write_children(sub, &places.inner, path, views, &mut child.children);
        path.pop();
    }
}

/// The places a file keeps for the subquery canvases of `query`.
fn places_of(query: &Query, view: &qd_store::View) -> Places {
    let layout = &view.layout;
    Places {
        boxes: layout.boxes.clone(),
        result: pos(layout.result[0], layout.result[1]),
        filter: pos(layout.filter[0], layout.filter[1]),
        inner: view
            .children
            .iter()
            .filter_map(|(id, child)| match &query.source(*id)?.body {
                SourceBody::Subquery(sub) => Some((*id, places_of(sub, child))),
                SourceBody::Table(_) => None,
            })
            .collect(),
    }
}

/// How each subquery canvas a file keeps was looked at, by the way down to it.
pub fn views_of(
    view: &qd_store::View,
    path: &mut Vec<SourceId>,
    into: &mut HashMap<Vec<SourceId>, View>,
) {
    for (id, child) in &view.children {
        path.push(*id);
        let layout = &child.layout;
        into.insert(
            path.clone(),
            View {
                scroll: pos(layout.scroll[0], layout.scroll[1]),
                zoom: layout.zoom.clamp(LEAST_ZOOM, MOST_ZOOM),
            },
        );
        views_of(child, path, into);
        path.pop();
    }
}

pub fn place(at: Pos) -> BoxPlace {
    BoxPlace {
        x: at.x,
        y: at.y,
        height: None,
    }
}

#[cfg(test)]
mod tests {
    use qd_sql::visual::{ConditionAt, Field, Join, JoinKind, Op, Place, Source, SourceColumn};

    use super::*;

    fn table(name: &str, columns: usize) -> Table {
        Table {
            namespace: "public".into(),
            name: name.into(),
            columns: (0..columns)
                .map(|ix| SourceColumn {
                    name: format!("c{ix}"),
                    type_name: "int4".into(),
                })
                .collect(),
            unique_keys: Vec::new(),
            missing: false,
        }
    }

    fn of(source: u32, column: &str) -> ColumnRef {
        ColumnRef::new(SourceId(source), column)
    }

    fn joined() -> Query {
        let mut query = Query::of_table(SourceId(1), "a", table("alpha", 4));
        query.sources.push(Source {
            id: SourceId(2),
            alias: "b".into(),
            body: SourceBody::Table(table("beta", 4)),
        });
        query.joins.push(Join {
            source: SourceId(2),
            kind: JoinKind::Inner,
            on: Group {
                any: false,
                items: vec![
                    Condition::Test {
                        column: of(2, "c0"),
                        test: Test::Compare {
                            op: Op::Eq,
                            right: Operand::Column(of(1, "c1")),
                        },
                    },
                    Condition::Test {
                        column: of(2, "c2"),
                        test: Test::Compare {
                            op: Op::Eq,
                            right: Operand::Value("7".into()),
                        },
                    },
                ],
            },
        });
        query
    }

    fn shown(query: &mut Query, column: ColumnRef) {
        query.fields.push(Field::of_column(column));
    }

    fn frames(board: &Board) -> Vec<Frame> {
        board.frames(&uses(&board.query), Dialect::Postgres, |_| Look::default())
    }

    #[test]
    fn undo_goes_back_and_redo_forward_until_a_new_change() {
        let board = |x: f32| {
            let mut board = Board::new(joined(), Dialect::Postgres);
            board.result = pos(x, 0.);
            board
        };
        let mut history = History::default();
        assert!(!history.can_undo() && !history.can_redo());
        assert_eq!(history.undo(&board(0.)), None);
        history.record(board(0.));
        history.record(board(1.));
        assert_eq!(history.undo(&board(2.)), Some(board(1.)));
        assert_eq!(history.undo(&board(1.)), Some(board(0.)));
        assert_eq!(history.undo(&board(0.)), None);
        assert_eq!(history.redo(&board(0.)), Some(board(1.)));
        assert!(history.can_undo() && history.can_redo());
        history.record(board(1.));
        assert!(!history.can_redo());
        assert_eq!(history.redo(&board(9.)), None);
    }

    #[test]
    fn undo_keeps_the_last_hundred_steps() {
        let mut history = History::default();
        let mut board = Board::new(joined(), Dialect::Postgres);
        for step in 0..150 {
            board.result.x = step as f32;
            history.record(board.clone());
        }
        let mut steps = 0;
        while let Some(before) = history.undo(&board) {
            board = before;
            steps += 1;
        }
        assert_eq!(steps, 100);
        assert_eq!(board.result.x, 50.);
    }

    #[test]
    fn the_marks_of_a_row_say_what_uses_its_column() {
        let mut query = joined();
        shown(&mut query, of(1, "c3"));
        shown(&mut query, of(2, "c3"));
        query.fields[1].show = false;
        query.fields[1].filter = Some(Test::Null { negated: false });
        query.filter.items.push(Condition::Group(Group {
            any: true,
            items: vec![Condition::Test {
                column: of(1, "c0"),
                test: Test::Between {
                    low: Operand::Value("1".into()),
                    high: Operand::Column(of(2, "c1")),
                },
            }],
        }));
        let uses = uses(&query);
        let at = |source, column: &str| uses.get(&of(source, column)).copied().unwrap_or_default();
        assert!(at(1, "c1").joined && at(2, "c0").joined && at(2, "c2").joined);
        assert!(!at(1, "c1").filtered && !at(1, "c1").shown);
        assert!(at(1, "c3").shown && !at(1, "c3").filtered);
        assert!(!at(2, "c3").shown && at(2, "c3").filtered);
        assert!(at(1, "c0").filtered && at(2, "c1").filtered);
        assert_eq!(uses.len(), 7);
    }

    #[test]
    fn a_short_table_lists_its_columns_then_those_it_lost() {
        let mut uses = Uses::new();
        uses.entry(of(1, "gone_b")).or_default().shown = true;
        uses.entry(of(1, "gone_a")).or_default().joined = true;
        uses.entry(of(2, "c9")).or_default().joined = true;
        assert_eq!(
            lines(SourceId(1), &table("t", 2), &uses, ""),
            vec![
                Line::Column(0),
                Line::Column(1),
                Line::Gone("gone_a".into()),
                Line::Gone("gone_b".into()),
            ]
        );
    }

    #[test]
    fn a_long_table_lists_its_used_columns_first() {
        let long = table("t", 300);
        let mut uses = Uses::new();
        assert_eq!(lines(SourceId(1), &long, &uses, "").len(), 300);
        uses.entry(of(1, "c200")).or_default().shown = true;
        uses.entry(of(1, "c7")).or_default().joined = true;
        let found = lines(SourceId(1), &long, &uses, "");
        assert_eq!(
            &found[..5],
            &[
                Line::Used,
                Line::Column(7),
                Line::Column(200),
                Line::All,
                Line::Column(0)
            ]
        );
        assert_eq!(found.len(), 302);
        assert!(!found[4..].contains(&Line::Column(200)));

        let found = lines(SourceId(1), &long, &uses, " C29 ");
        assert_eq!(found[0], Line::Column(29));
        assert_eq!(found.len(), 11);
        assert!(lines(SourceId(1), &long, &uses, "nothing").is_empty());
    }

    #[test]
    fn the_base_box_has_room_for_its_tag() {
        let named = table("order_items_history", 3);
        let uses = Uses::new();
        let wide = |base| {
            let look = Look {
                base,
                ..Look::default()
            };
            let place = BoxPlace {
                x: 0.,
                y: 0.,
                height: None,
            };
            frame(SourceId(1), "oih", &named, place, &uses, look).area.w
        };
        assert_eq!(wide(true), wide(false) + 16.);
    }

    #[test]
    fn a_box_shows_fourteen_rows_until_it_is_dragged_taller() {
        let long = table("t", 60);
        let uses = Uses::new();
        let at = |height: Option<f32>, look: Look| {
            let place = BoxPlace {
                x: 10.,
                y: 20.,
                height,
            };
            frame(SourceId(1), "t", &long, place, &uses, look)
        };
        let plain = at(None, Look::default());
        assert_eq!(plain.list().h, 14. * ROW + 1.);
        assert_eq!(plain.find, FIND);
        assert_eq!(at(Some(400.), Look::default()).list().h, 401.);
        assert_eq!(at(Some(1.), Look::default()).list().h, 2. * ROW + 1.);
        assert_eq!(at(Some(9999.), Look::default()).list().h, 60. * ROW + 1.);

        let scrolled = at(
            None,
            Look {
                scroll: 9999.,
                ..Look::default()
            },
        );
        assert_eq!(scrolled.scroll, scrolled.most_scroll());
        assert!(scrolled.shown().count() <= MOST_ROWS + 2);

        let found = at(
            None,
            Look {
                find: "c59",
                scroll: 300.,
                ..Look::default()
            },
        );
        assert_eq!(found.area, plain.area);
        assert_eq!(found.scroll, 0.);

        let loose = at(
            None,
            Look {
                loose: true,
                ..Look::default()
            },
        );
        assert!(loose.note > 0.);
        assert_eq!(loose.list().h, plain.list().h);
    }

    #[test]
    fn a_row_is_found_by_where_it_is_drawn() {
        let mut board = Board::new(joined(), Dialect::Postgres);
        board.boxes.insert(SourceId(2), place(pos(400., 16.)));
        let frames = frames(&board);
        let alpha = &*table_of(&board.query, SourceId(1), Dialect::Postgres).unwrap();
        let first = &frames[0];
        let y = first.row_y("c2", alpha);
        assert_eq!(y, 16. + HEAD + 2.5 * ROW);
        assert_eq!(
            first.column_at(pos(first.area.x + 5., y), alpha).as_deref(),
            Some("c2")
        );
        assert_eq!(first.column_at(pos(first.area.x + 5., 20.), alpha), None);
        assert_eq!(first.column_at(pos(0., y), alpha), None);
        assert_eq!(first.row_y("nothing", alpha), 16. + HEAD / 2.);
    }

    #[test]
    fn a_line_joins_the_facing_sides_at_the_rows_it_matches() {
        let mut board = Board::new(joined(), Dialect::Postgres);
        board.boxes.insert(SourceId(2), place(pos(400., 16.)));
        let frames = frames(&board);
        let wires = wires(&board.query, &frames, Dialect::Postgres);
        assert_eq!(wires.len(), 1);
        let wire = &wires[0];
        assert_eq!((wire.join, wire.curves.len()), (SourceId(2), 1));
        let curve = wire.curves[0];
        assert_eq!(curve.from.x, 400.);
        assert_eq!(curve.to.x, frames[0].area.right());
        assert!(curve.distance(wire.label) < 0.5);
        assert!(curve.distance(pos(wire.label.x, wire.label.y + 40.)) > 10.);
        assert_eq!(wire.label, curve.at(0.5));
    }

    #[test]
    fn the_name_of_a_join_takes_the_nearest_free_place_on_its_line() {
        let side = |x| Area {
            x,
            y: 0.,
            w: 100.,
            h: 200.,
        };
        let line = curve(0, side(0.), 50., side(500.), 50.);
        let (one, other) = (side(0.), side(500.));
        let over = |x: f32, w: f32| Area {
            x,
            y: 20.,
            w,
            h: 60.,
        };
        assert_eq!(name_place(&line, &[one, other]), pos(300., 50.));

        // More of the line is free on the left, then on the right.
        let left = name_place(&line, &[one, other, over(270., 230.)]);
        assert!(left.x + 22. <= 270. && left.x > 230., "{left:?}");
        let right = name_place(&line, &[one, other, over(100., 230.)]);
        assert!(right.x - 22. >= 330. && right.x < 370., "{right:?}");
        assert_eq!((left.y, right.y), (50., 50.));

        // Beside the line is not over it.
        let beside = Area {
            y: 60.,
            ..over(100., 400.)
        };
        assert_eq!(name_place(&line, &[beside]), pos(300., 50.));
        // Nowhere to go.
        assert_eq!(name_place(&line, &[over(100., 400.)]), pos(300., 50.));
    }

    #[test]
    fn a_join_of_values_alone_is_labelled_at_its_box() {
        let mut query = joined();
        query.joins[0].on.items.remove(0);
        let mut board = Board::new(query, Dialect::Postgres);
        board.boxes.insert(SourceId(2), place(pos(400., 16.)));
        let frames = frames(&board);
        let wires = wires(&board.query, &frames, Dialect::Postgres);
        assert!(wires[0].curves.is_empty());
        assert_eq!(wires[0].label, pos(400., 16. + HEAD / 2.));
    }

    #[test]
    fn new_boxes_stand_beside_the_joined_one_and_on_no_other() {
        let mut query = joined();
        query.joins.clear();
        let mut board = Board::new(query, Dialect::Postgres);
        let mut places = Vec::new();
        for _ in 0..4 {
            let mut frames = frames(&board);
            let at = place_beside(&frames, Some(SourceId(1)));
            for (ix, place) in places.iter().enumerate() {
                let mut frame = frames[0].clone();
                frame.id = SourceId(10 + ix as u32);
                (frame.area.x, frame.area.y) = *place;
                frames.push(frame);
            }
            let area = Area {
                x: at.x,
                y: at.y,
                ..frames[0].area
            };
            let at = free_place(&frames, area);
            assert!(!places.contains(&(at.x, at.y)));
            places.push((at.x, at.y));
        }
        assert!(places.iter().all(|place| place.0 == places[0].0));
        board.boxes.clear();
        assert_eq!(place_beside(&[], None), pos(MARGIN, MARGIN));
    }

    #[test]
    fn the_result_box_moves_down_only_when_a_box_covers_it() {
        let board = Board::new(joined(), Dialect::Postgres);
        let frames = frames(&board);
        assert!(board.result.y > frames[0].area.bottom());
        let free = pos(900., 10.);
        assert_eq!(result_place(&frames, free, 200.), free);
        assert_eq!(
            result_place(&frames, pos(20., 20.), 200.),
            pos(20., under(&frames))
        );
    }

    fn problem(spot: Spot, kind: ProblemKind) -> Problem {
        Problem {
            at: Place {
                path: Vec::new(),
                spot,
            },
            kind,
        }
    }

    #[test]
    fn a_row_drops_into_the_gap_nearest_the_pointer() {
        let none = BTreeMap::new();
        let top = RESULT_HEAD + RESULT_COLUMNS;
        assert_eq!(result_gap(0., 3, &none, 0), 0);
        assert_eq!(result_gap(top + 10., 3, &none, 0), 0);
        assert_eq!(result_gap(top + 20., 3, &none, 0), 1);
        assert_eq!(result_gap(top + 999., 3, &none, 0), 3);
        assert_eq!(result_gap(top, 0, &none, 0), 0);
        let no_name = problem(Spot::Field(0), ProblemKind::NoName);
        let one = BTreeMap::from([(0, Note::Problem(&no_name))]);
        assert_eq!(result_gap(top + 20., 3, &one, 0), 0);
        assert_eq!(
            result_gap(top + 20., 3, &none, 1),
            0,
            "a note under the head moves the rows down"
        );

        let mut rows = vec!['a', 'b', 'c', 'd'];
        assert_eq!(move_row(&mut rows, 0, 3), 2);
        assert_eq!(rows, ['b', 'c', 'a', 'd']);
        assert_eq!(move_row(&mut rows, 3, 0), 0);
        assert_eq!(rows, ['d', 'b', 'c', 'a']);
        assert_eq!(move_row(&mut rows, 1, 1), 1);
        assert_eq!(move_row(&mut rows, 1, 2), 1);
        assert_eq!(rows, ['d', 'b', 'c', 'a']);
    }

    #[test]
    fn a_row_has_the_first_of_its_problems_before_a_warning() {
        let problems = [
            problem(Spot::Query, ProblemKind::NothingShown),
            problem(Spot::Field(1), ProblemKind::NoName),
            problem(Spot::Field(1), ProblemKind::NotNumber),
            problem(Spot::FieldFilter(2), ProblemKind::EmptyList),
            problem(Spot::CountIf(3), ProblemKind::EmptyList),
            problem(Spot::Offset, ProblemKind::OffsetWithoutSort),
            problem(Spot::Query, ProblemKind::DistinctGrouped),
        ];
        let warning = |field: usize| Warning {
            at: Place {
                path: Vec::new(),
                spot: Spot::Field(field),
            },
            kind: qd_sql::visual::WarningKind::RowsRepeat {
                source: SourceId(1),
                by: SourceId(2),
            },
        };
        let warnings = [warning(1), warning(4)];
        let notes = row_notes(&problems, &warnings);
        assert_eq!(
            notes,
            BTreeMap::from([
                (1, Note::Problem(&problems[1])),
                (2, Note::Problem(&problems[3])),
                (3, Note::Problem(&problems[4])),
                (4, Note::Warning(&warnings[1])),
            ])
        );
        assert_eq!(head_notes(&problems), [&problems[5], &problems[6]]);
        let height = result_height(5, &notes, 2);
        assert_eq!(
            height,
            result_height(5, &BTreeMap::new(), 0)
                + 3. * RESULT_MESSAGE
                + RESULT_WARNING
                + 2. * RESULT_MESSAGE
        );
        assert_eq!(
            row_top(4, &notes, 2),
            rows_top(2) + 4. * RESULT_ROW + 3. * RESULT_MESSAGE
        );
    }

    fn test_of(column: &str) -> Condition {
        Condition::Test {
            column: of(1, column),
            test: Test::Null { negated: false },
        }
    }

    #[test]
    fn the_filter_box_has_a_line_for_each_group_condition_and_add() {
        assert_eq!(
            filter_lines(&Group::default(), &[]),
            [FilterLine::Add {
                path: vec![],
                depth: 0
            }],
            "empty: only Add"
        );
        let filter = Group {
            any: false,
            items: vec![
                test_of("c0"),
                Condition::Group(Group {
                    any: true,
                    items: vec![test_of("c1"), Condition::Custom("x > 1".into())],
                }),
            ],
        };
        let lines = filter_lines(&filter, &[vec![1, 0]]);
        assert_eq!(
            lines,
            [
                FilterLine::Group {
                    path: vec![],
                    depth: 0
                },
                FilterLine::Condition {
                    path: vec![0],
                    depth: 1
                },
                FilterLine::Group {
                    path: vec![1],
                    depth: 1
                },
                FilterLine::Condition {
                    path: vec![1, 0],
                    depth: 2
                },
                FilterLine::Problem {
                    path: vec![1, 0],
                    depth: 2
                },
                FilterLine::Condition {
                    path: vec![1, 1],
                    depth: 2
                },
                FilterLine::Add {
                    path: vec![1],
                    depth: 2
                },
                FilterLine::Add {
                    path: vec![],
                    depth: 1
                },
            ]
        );
        assert_eq!(
            filter_height(&lines),
            FILTER_HEAD + 7. * FILTER_ROW + RESULT_MESSAGE + 6.
        );
        assert_eq!(
            filter_line_top(&lines, 5),
            FILTER_HEAD + 4. * FILTER_ROW + RESULT_MESSAGE
        );
    }

    #[test]
    fn conditions_are_found_changed_and_removed_by_their_path() {
        let mut filter = Group {
            any: false,
            items: vec![
                test_of("c0"),
                Condition::Group(Group {
                    any: true,
                    items: vec![test_of("c1"), test_of("c2")],
                }),
            ],
        };
        assert_eq!(condition_at(&filter, &[1, 1]), Some(&test_of("c2")));
        assert_eq!(
            condition_at(&filter, &[0, 1]),
            None,
            "a condition has no inside"
        );
        assert_eq!(condition_at(&filter, &[]), None);
        assert_eq!(condition_at(&filter, &[5]), None);
        group_at_mut(&mut filter, &[1]).unwrap().any = false;
        assert!(group_at_mut(&mut filter, &[0]).is_none());
        assert!(remove_condition(&mut filter, &[1, 0]));
        assert!(!remove_condition(&mut filter, &[1, 4]));
        assert!(!remove_condition(&mut filter, &[]));
        assert_eq!(
            filter.items[1],
            Condition::Group(Group {
                any: false,
                items: vec![test_of("c2")]
            })
        );
        assert!(remove_condition(&mut filter, &[1]));
        assert_eq!(filter.items, [test_of("c0")]);
    }

    #[test]
    fn the_filter_box_moves_down_only_when_something_covers_it() {
        let board = Board::new(joined(), Dialect::Postgres);
        let frames = frames(&board);
        let result = Area {
            x: board.result.x,
            y: board.result.y,
            w: RESULT_WIDTH,
            h: result_height(0, &BTreeMap::new(), 0),
        };
        assert!(
            board.filter.y >= result.bottom(),
            "first under the Result box"
        );
        assert_eq!(
            filter_place(&frames, result, board.filter, 60.),
            board.filter
        );
        let covered = filter_place(&frames, result, pos(result.x, result.y + 4.), 60.);
        assert_eq!(covered, pos(result.x, result.bottom() + UNDER));
        let free = pos(2000., 0.);
        assert_eq!(filter_place(&frames, result, free, 60.), free);
    }

    #[test]
    fn zooming_keeps_what_is_under_the_pointer() {
        let view = View {
            scroll: pos(120., -30.),
            zoom: 1.,
        };
        let at = pos(300., 200.);
        let under = view.to_canvas(at);
        for zoom in [0.25, 0.8, 2., 9.] {
            let zoomed = view.zoomed(zoom, at);
            let now = zoomed.to_canvas(at);
            assert!((now.x - under.x).abs() < 0.01 && (now.y - under.y).abs() < 0.01);
            assert!(zoomed.zoom <= MOST_ZOOM);
            let back = zoomed.to_screen(now);
            assert!((back.x - at.x).abs() < 0.01 && (back.y - at.y).abs() < 0.01);
        }
    }

    #[test]
    fn zoom_steps_stop_at_both_ends() {
        let mut view = View::default();
        let mut steps = Vec::new();
        for _ in 0..8 {
            view.zoom = view.step(true);
            steps.push(view.zoom);
        }
        assert_eq!(steps[..5], [1.25, 1.5, 1.75, 2., 2.]);
        for _ in 0..20 {
            view.zoom = view.step(false);
        }
        assert_eq!(view.zoom, LEAST_ZOOM);
        view.zoom = 0.93;
        assert_eq!((view.step(true), view.step(false)), (1., 0.8));
    }

    #[test]
    fn fit_shows_everything_and_never_enlarges() {
        let room = pos(800., 600.);
        let small = Area {
            x: 50.,
            y: 60.,
            w: 100.,
            h: 100.,
        };
        assert_eq!(View::fit(small, room).zoom, 1.);
        let large = Area {
            x: -200.,
            y: 0.,
            w: 3000.,
            h: 900.,
        };
        let view = View::fit(large, room);
        let (from, to) = (
            view.to_screen(pos(large.x, large.y)),
            view.to_screen(pos(large.right(), large.bottom())),
        );
        assert!(from.x >= 0. && from.y >= 0. && to.x <= room.x && to.y <= room.y);
    }

    #[test]
    fn scrolling_never_loses_the_canvas() {
        let extent = Area {
            x: 0.,
            y: 0.,
            w: 500.,
            h: 400.,
        };
        let room = pos(800., 600.);
        for scroll in [pos(9999., 9999.), pos(-9999., -9999.)] {
            let held = View { scroll, zoom: 1. }.held(extent, room);
            let seen = Area {
                x: held.scroll.x,
                y: held.scroll.y,
                w: room.x,
                h: room.y,
            };
            assert!(seen.meets(extent));
        }
        let still = View::default().held(extent, room);
        assert_eq!(still.scroll, Pos::default());
    }

    #[test]
    fn showing_scrolls_no_further_than_it_takes() {
        let room = pos(400., 300.);
        let area = |x, y| Area {
            x,
            y,
            w: 100.,
            h: 100.,
        };
        let view = View::default();
        assert_eq!(view.showing(area(100., 100.), room), view);
        let moved = view.showing(area(600., 100.), room);
        assert_eq!(moved.scroll, pos(600. + 100. + MARGIN - 400., 0.));
        let back = moved.showing(area(0., 0.), room);
        assert_eq!(back.scroll, pos(-MARGIN, -MARGIN));
    }

    #[test]
    fn a_canvas_read_back_stands_where_it_was_left() {
        let mut board = Board::new(joined(), Dialect::Postgres);
        board.boxes.insert(
            SourceId(2),
            BoxPlace {
                x: 500.,
                y: 90.,
                height: Some(66.),
            },
        );
        board.result = pos(40., 700.);
        let mut view = qd_store::View::default();
        view.layout.zoom = 1.5;
        board.write_layout(&mut view.layout);
        assert_eq!(view.layout.zoom, 1.5);
        assert_eq!(
            Board::open(board.query.clone(), &view, Dialect::Postgres),
            board
        );

        view.layout.boxes.remove(&SourceId(2));
        view.layout.boxes.insert(SourceId(77), place(pos(1., 1.)));
        let opened = Board::open(board.query.clone(), &view, Dialect::Postgres);
        assert_eq!(opened.boxes.len(), 2);
        assert!(opened.boxes[&SourceId(2)].x > frames(&opened)[0].area.right());
    }
    /// `a` with a subquery box `sq` of `joined()`, showing `a.c0` and `b.c3`.
    fn nested() -> Query {
        let mut sub = joined();
        shown(&mut sub, of(1, "c0"));
        shown(&mut sub, of(2, "c3"));
        let mut query = Query::of_table(SourceId(1), "a2", table("alpha", 2));
        query.sources.push(Source {
            id: SourceId(2),
            alias: "sq".into(),
            body: SourceBody::Subquery(Box::new(sub)),
        });
        query
    }

    #[test]
    fn a_subquery_box_lists_what_its_canvas_shows() {
        let mut query = nested();
        assert!(is_subquery(&query, SourceId(2)));
        assert!(!is_subquery(&query, SourceId(1)) && !is_subquery(&query, SourceId(9)));
        let listed = table_of(&query, SourceId(2), Dialect::Postgres).unwrap();
        assert_eq!(listed.name, "sq");
        let columns: Vec<(&str, &str)> = listed
            .columns
            .iter()
            .map(|column| (column.name.as_str(), column.type_name.as_str()))
            .collect();
        assert_eq!(columns, [("c0", "int4"), ("c3", "int4")]);
        drop(listed);

        if let SourceBody::Subquery(sub) = &mut query.sources[1].body {
            sub.fields.clear();
        }
        let listed = table_of(&query, SourceId(2), Dialect::Postgres).unwrap();
        assert!(listed.columns.is_empty(), "nothing shown, nothing to list");
        let board = Board::new(query.clone(), Dialect::Postgres);
        let empty = frames(&board)
            .into_iter()
            .find(|frame| frame.id == SourceId(2));
        assert!(
            empty.unwrap().list().h >= LEAST_ROWS as f32 * ROW,
            "room for what to do"
        );
    }

    #[test]
    fn the_canvas_of_a_subquery_goes_in_and_back_with_its_places() {
        let mut board = Board::new(nested(), Dialect::Postgres);
        assert!(board.open_inner(SourceId(1), Dialect::Postgres).is_none());
        assert!(board.open_inner(SourceId(9), Dialect::Postgres).is_none());
        let mut inner = board.open_inner(SourceId(2), Dialect::Postgres).unwrap();
        assert_eq!(inner.query.sources.len(), 2);
        assert_eq!(inner.boxes.len(), 2, "each box gets a place the first time");
        inner.boxes.insert(SourceId(2), place(pos(700., 40.)));
        shown(&mut inner.query, of(2, "c1"));
        board.put_inner(SourceId(2), inner.clone());
        let listed = table_of(&board.query, SourceId(2), Dialect::Postgres).unwrap();
        assert_eq!(listed.columns.len(), 3);
        drop(listed);
        assert_eq!(
            board.open_inner(SourceId(2), Dialect::Postgres),
            Some(inner)
        );

        // A subquery gone takes the places of its canvas along.
        board.query.sources.pop();
        board.place_missing(Dialect::Postgres);
        assert!(board.inner.is_empty() && !board.boxes.contains_key(&SourceId(2)));
    }

    #[test]
    fn the_canvases_of_subqueries_are_written_and_read_back() {
        let mut deeper = nested();
        if let SourceBody::Subquery(sub) = &mut deeper.sources[1].body {
            sub.fields.truncate(1);
        }
        let mut query = nested();
        if let SourceBody::Subquery(sub) = &mut query.sources[1].body {
            sub.sources.push(Source {
                id: SourceId(3),
                alias: "sq2".into(),
                body: SourceBody::Subquery(Box::new(deeper)),
            });
        }
        let mut board = Board::new(query, Dialect::Postgres);
        let mut level1 = board.open_inner(SourceId(2), Dialect::Postgres).unwrap();
        let mut level2 = level1.open_inner(SourceId(3), Dialect::Postgres).unwrap();
        level2.result = pos(10., 900.);
        level1.put_inner(SourceId(3), level2);
        level1.filter = pos(20., 800.);
        board.put_inner(SourceId(2), level1);

        let mut views = HashMap::new();
        let zoomed = |zoom: f32| View {
            zoom,
            scroll: pos(5., 6.),
        };
        views.insert(vec![SourceId(2)], zoomed(0.5));
        views.insert(vec![SourceId(2), SourceId(3)], zoomed(1.5));
        let mut view = qd_store::View::default();
        board.write_layout(&mut view.layout);
        // A child of a subquery no longer there goes.
        view.children.insert(SourceId(1), qd_store::View::default());
        write_children(
            &board.query,
            &board.inner,
            &mut Vec::new(),
            &views,
            &mut view.children,
        );
        assert_eq!(view.children.keys().collect::<Vec<_>>(), [&SourceId(2)]);
        assert_eq!(view.children[&SourceId(2)].layout.zoom, 0.5);

        assert_eq!(
            Board::open(board.query.clone(), &view, Dialect::Postgres),
            board
        );
        let mut read = HashMap::new();
        views_of(&view, &mut Vec::new(), &mut read);
        assert_eq!(read, views);
    }

    #[test]
    fn a_place_is_found_through_subqueries_and_has_rows_in() {
        let exists = Query::of_table(SourceId(5), "p", table("payments", 2));
        let mut query = nested();
        if let SourceBody::Subquery(sub) = &mut query.sources[1].body {
            sub.filter.items.push(test_of("c0"));
            sub.filter.items.push(Condition::Exists {
                negated: true,
                query: Box::new(exists.clone()),
            });
        }
        let at = |path: Vec<usize>| {
            Step::Exists(ConditionAt {
                owner: Owner::Filter,
                path,
            })
        };
        assert_eq!(query_at(&query, &[]), Some(&query));
        assert_eq!(
            query_at(&query, &[Step::Subquery(SourceId(2)), at(vec![1])]),
            Some(&exists)
        );
        assert_eq!(query_at(&query, &[Step::Subquery(SourceId(1))]), None);
        assert_eq!(
            query_at(&query, &[Step::Subquery(SourceId(2)), at(vec![0])]),
            None
        );
        assert_eq!(query_at(&query, &[at(vec![0])]), None);
    }

    #[test]
    fn the_last_step_is_taken_back_without_a_redo() {
        let mut history = History::default();
        assert_eq!((history.count(), history.next_undo()), (0, None));
        history.record(1);
        history.record(2);
        assert_eq!((history.count(), history.next_undo()), (2, Some(&2)));
        assert_eq!(history.take_last(), Some(2));
        assert!(!history.can_redo() && history.next_redo().is_none());
        assert_eq!(history.undo(&5), Some(1));
        assert_eq!(history.next_redo(), Some(&5));
        assert_eq!(history.take_last(), None);
        assert_eq!(history.count(), 2, "a step taken back still counts");
    }
}
