//! The box to edit a join: Inner, Left, Right or Full, the conditions its rows match by, and which
//! rows it keeps, beside the label of its line. The same box edits one condition: of the Filter
//! box, a row's Filter, a row's Count if, beside where it shows. It shows the canvas as it is and
//! sends each change back; the canvas owns the query and its Undo.

use std::collections::BTreeMap;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{Editor, EditorState, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_sql::Dialect;
use qd_sql::visual::{
    ColumnRef, Condition, FieldValue, Group, Grouping, Join, JoinKind, Op, Operand, Query,
    SourceId, Target, Test, ValueKind, hanging_from, shown_kind,
};
use rust_i18n::t;

use super::board::{condition_at, table_of};
use super::chooser::{self, Chooser, ChooserEvent};
use super::words::{self, Sign};
use crate::dialog::{self, Confirm, Dismiss};
use crate::suggest::{self, CanvasBox, CanvasNames, Suggest};
use crate::theme::{ICON_SM, ICON_XS, TEXT, TEXT_SM, code_font, code_text, color, tokens};
use crate::ui::button::{Look, icon_button, regular};
use crate::ui::menu::{Menu, MenuItem, MenuState};
use crate::ui::segmented::Segmented;
use crate::ui::{self, Size};

pub const WIDTH: f32 = 540.;
const PADDING: f32 = 10.;
const COLUMN_MOST: f32 = 200.;
const VALUE_WIDTH: f32 = 130.;
const CHOOSER_WIDTH: f32 = 300.;
const CUSTOM_HEIGHT: f32 = 84.;

/// What the box edits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subject {
    /// The join that brings this box.
    Join(SourceId),
    /// A condition of the Filter box, by its way through the groups.
    Filter(Vec<usize>),
    /// The Filter of a row of the Result box.
    RowFilter(usize),
    /// The condition of a row's Count if.
    CountIf(usize),
}

/// What a test compares with until something is typed.
pub fn blank_test() -> Test {
    Test::Compare {
        op: Op::Eq,
        right: Operand::Value(String::new()),
    }
}

pub enum JoinEvent {
    /// The join, or the one condition the box edits as the first of `on`.
    Changed {
        kind: JoinKind,
        on: Group,
        /// A key of a value being typed: the whole value is one step of Undo.
        typing: bool,
    },
    /// The value being typed is done.
    Typed,
    Remove,
    Done,
    /// The table of a Has rows in is to be picked: the canvas gives the list.
    ChooseTable,
    /// A row of that list is picked.
    Table(usize),
}

/// A place of a column: of a condition's left side, or of its right side (the second for
/// `between`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Left,
    Right(usize),
}

enum Open {
    Column {
        row: usize,
        side: Side,
        chooser: Entity<Chooser>,
        _events: Subscription,
    },
    Sign(usize, Entity<MenuState>),
    Any(usize, Entity<MenuState>),
    Table {
        chooser: Entity<Chooser>,
        _events: Subscription,
    },
}

struct Editing {
    row: usize,
    slot: usize,
    input: Entity<InputState>,
    _events: Subscription,
}

/// The field of a Custom condition.
struct Custom {
    editor: Entity<EditorState>,
    suggest: Entity<Suggest>,
    _events: [Subscription; 2],
}

pub struct JoinBox {
    subject: Subject,
    query: Query,
    /// For a Has rows in, the boxes its conditions name: its own table, then the canvas's.
    names: Option<Query>,
    target: Target,
    from_key: bool,
    /// By condition.
    problems: BTreeMap<usize, SharedString>,
    /// Of the join as a whole: no condition, a kind the database has not.
    problem: Option<SharedString>,
    open: Option<Open>,
    /// The columns the chooser shows, by row.
    choices: Vec<Option<ColumnRef>>,
    editing: Option<Editing>,
    custom: Option<Custom>,
    focus: FocusHandle,
}

impl EventEmitter<JoinEvent> for JoinBox {}

/// The kinds to choose from; `now` stays in the list on a database that has not got it.
fn kinds(dialect: Dialect, now: JoinKind) -> Vec<JoinKind> {
    let mut kinds = vec![JoinKind::Inner, JoinKind::Left, JoinKind::Right];
    if dialect.has_full_join() || now == JoinKind::Full {
        kinds.push(JoinKind::Full);
    }
    kinds
}

/// The condition read from its other side, when both sides are columns: `a < b` is `b > a`.
fn turned(condition: &Condition) -> Option<Condition> {
    let Condition::Test {
        column,
        test: Test::Compare {
            op,
            right: Operand::Column(right),
        },
    } = condition
    else {
        return None;
    };
    let op = match op {
        Op::Eq | Op::Ne | Op::NotDistinct => *op,
        Op::Lt => Op::Gt,
        Op::Le => Op::Ge,
        Op::Gt => Op::Lt,
        Op::Ge => Op::Le,
        Op::Like => return None,
    };
    Some(Condition::Test {
        column: right.clone(),
        test: Test::Compare {
            op,
            right: Operand::Column(column.clone()),
        },
    })
}

/// The box shows the earlier table on the left, `o.customer_id = c.id`; the query keeps the table
/// the join brings there, `c.id = o.customer_id`, as it writes it.
fn turn_where(group: &Group, when: impl Fn(&ColumnRef, &ColumnRef) -> bool) -> Group {
    let items = group.items.iter().map(|item| match item {
        Condition::Test {
            column,
            test:
                Test::Compare {
                    right: Operand::Column(right),
                    ..
                },
        } if when(column, right) => turned(item).unwrap_or_else(|| item.clone()),
        other => other.clone(),
    });
    Group {
        any: group.any,
        items: items.collect(),
    }
}

fn shown(on: &Group, joined: SourceId) -> Group {
    turn_where(on, |left, right| {
        left.source == joined && right.source != joined
    })
}

fn stored(on: &Group, joined: SourceId) -> Group {
    turn_where(on, |left, right| {
        left.source != joined && right.source == joined
    })
}

/// The right sides of a test that are columns or single values.
fn operands(test: &Test) -> Vec<&Operand> {
    match test {
        Test::Compare { right, .. } => vec![right],
        Test::Between { low, high } => vec![low, high],
        Test::In { .. } | Test::Null { .. } => Vec::new(),
    }
}

fn scope_of(query: &Query, subject: &Subject) -> Option<Query> {
    let Subject::Filter(path) = subject else {
        return None;
    };
    match condition_at(&query.filter, path) {
        Some(Condition::Exists { query: inner, .. }) => Some(words::scope(query, inner)),
        _ => None,
    }
}

fn operand_mut(test: &mut Test, slot: usize) -> Option<&mut Operand> {
    match (test, slot) {
        (Test::Compare { right, .. }, 0) => Some(right),
        (Test::Between { low, .. }, 0) => Some(low),
        (Test::Between { high, .. }, 1) => Some(high),
        _ => None,
    }
}

impl JoinBox {
    pub fn new(
        subject: Subject,
        query: Query,
        target: Target,
        names: CanvasNames,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let custom = match &subject {
            Subject::Filter(path) => match condition_at(&query.filter, path) {
                Some(Condition::Custom(text)) => {
                    Some(Self::custom_field(text, &target, names, window, cx))
                }
                _ => None,
            },
            _ => None,
        };
        Self {
            names: scope_of(&query, &subject),
            subject,
            query,
            target,
            from_key: false,
            problems: BTreeMap::new(),
            problem: None,
            open: None,
            choices: Vec::new(),
            editing: None,
            custom,
            focus: cx.focus_handle(),
        }
    }

    fn custom_field(
        text: &str,
        target: &Target,
        names: CanvasNames,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Custom {
        let db = target.dialect.kind();
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .soft_wrap(true)
                .language(crate::highlight::language(db));
            editor.set_highlighter_factory(crate::highlight::factory(), cx);
            editor.set_value(text.to_owned(), window, cx);
            editor
        });
        let suggest = {
            let editor = editor.clone();
            cx.new(|cx| Suggest::of_canvas(editor, db, names, true, cx))
        };
        let events = [
            cx.subscribe(
                &editor,
                |this, editor, event: &InputEvent, cx| match event {
                    InputEvent::Change => {
                        let text = editor.read(cx).value().to_string();
                        this.emit_condition(Condition::Custom(text), true, cx);
                    }
                    InputEvent::Blur => cx.emit(JoinEvent::Typed),
                    _ => {}
                },
            ),
            cx.observe(&suggest, |_, _, cx| cx.notify()),
        ];
        Custom {
            editor,
            suggest,
            _events: events,
        }
    }

    pub fn subject(&self) -> &Subject {
        &self.subject
    }

    /// The field of a Custom condition.
    pub fn custom(&self) -> Option<&Entity<EditorState>> {
        self.custom.as_ref().map(|custom| &custom.editor)
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match &self.custom {
            Some(custom) => custom
                .editor
                .update(cx, |editor, cx| editor.focus(window, cx)),
            None => window.focus(&self.focus, cx),
        }
    }

    /// A new condition starts with its value being typed.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let blank = !self.is_join()
            && self.custom.is_none()
            && self.exists().is_none()
            && matches!(
                self.on().items.first(),
                Some(Condition::Test { test, .. }) if words::is_blank(test)
            );
        if blank {
            self.edit_value(0, 0, window, cx);
        } else {
            self.focus(window, cx);
        }
    }

    fn is_join(&self) -> bool {
        matches!(self.subject, Subject::Join(_))
    }

    /// The Has rows in the box edits: whether it is Has no rows in, and its own query.
    fn exists(&self) -> Option<(bool, &Query)> {
        match &self.subject {
            Subject::Filter(path) => match condition_at(&self.query.filter, path) {
                Some(Condition::Exists { negated, query }) => Some((*negated, query)),
                _ => None,
            },
            _ => None,
        }
    }

    /// The box holds a list of conditions, each with its ×: a join, a Has rows in.
    fn many(&self) -> bool {
        self.is_join() || self.exists().is_some()
    }

    /// The box whose columns a new condition starts at.
    fn own_source(&self) -> Option<SourceId> {
        match self.subject {
            Subject::Join(id) => Some(id),
            _ => self
                .exists()
                .and_then(|(_, query)| query.sources.first())
                .map(|source| source.id),
        }
    }

    /// The query whose boxes the conditions name.
    fn names(&self) -> &Query {
        self.names.as_ref().unwrap_or(&self.query)
    }

    /// The box's ids start with this: `join-sign-0`, `cond-sign-0`.
    fn part(&self, name: impl std::fmt::Display) -> SharedString {
        let prefix = if self.is_join() { "join" } else { "cond" };
        format!("{prefix}-{name}").into()
    }

    /// A row's own Filter or Count if: what it tests is the row, not a column to pick.
    fn own_row(&self) -> Option<usize> {
        match self.subject {
            Subject::RowFilter(ix) | Subject::CountIf(ix) => Some(ix),
            _ => None,
        }
    }

    /// The kind of the values a test of `column` takes.
    fn kind(&self, column: &ColumnRef) -> ValueKind {
        match self.subject {
            Subject::RowFilter(ix) => shown_kind(&self.query, ix, self.target.dialect),
            Subject::CountIf(ix) => match self.query.fields.get(ix).map(|field| &field.value) {
                Some(FieldValue::Column(of)) => {
                    words::kind_of(&self.query, of, self.target.dialect)
                }
                _ => ValueKind::Unknown,
            },
            _ => words::kind_of(self.names(), column, self.target.dialect),
        }
    }

    /// The canvas as it is now.
    pub fn sync(
        &mut self,
        query: &Query,
        from_key: bool,
        problems: BTreeMap<usize, SharedString>,
        problem: Option<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.query.clone_from(query);
        self.names = scope_of(&self.query, &self.subject);
        self.from_key = from_key;
        self.problems = problems;
        self.problem = problem;
        cx.notify();
    }

    /// The boxes of the canvas as they are now, for the suggestions of a Custom condition.
    pub fn set_boxes(&self, boxes: Vec<CanvasBox>, cx: &mut Context<Self>) {
        if let Some(custom) = &self.custom {
            custom
                .suggest
                .update(cx, |suggest, _| suggest.set_boxes(boxes));
        }
    }

    fn join(&self) -> Option<&Join> {
        match self.subject {
            Subject::Join(id) => self.query.joins.iter().find(|join| join.source == id),
            _ => None,
        }
    }

    /// The conditions shown: the join's, or the one condition.
    fn on(&self) -> Group {
        let one = |item: Condition| Group {
            any: false,
            items: vec![item],
        };
        match &self.subject {
            Subject::Join(id) => self
                .join()
                .map(|join| shown(&join.on, *id))
                .unwrap_or_default(),
            Subject::Filter(path) => match condition_at(&self.query.filter, path) {
                Some(Condition::Exists { query, .. }) => query.filter.clone(),
                found => found.cloned().map(one).unwrap_or_default(),
            },
            Subject::RowFilter(ix) | Subject::CountIf(ix) => {
                let Some(field) = self.query.fields.get(*ix) else {
                    return Group::default();
                };
                let test = match (&self.subject, &field.group) {
                    (Subject::CountIf(_), Grouping::CountIf(test)) => test.clone(),
                    (Subject::RowFilter(_), _) => field.filter.clone().unwrap_or_else(blank_test),
                    _ => blank_test(),
                };
                let column = match &field.value {
                    FieldValue::Column(column) => column.clone(),
                    FieldValue::Expression(_) => ColumnRef::new(SourceId(0), ""),
                };
                one(Condition::Test { column, test })
            }
        }
    }

    /// The conditions as they read, for tests: `o.customer_id = c.id`.
    pub fn conditions(&self) -> Vec<String> {
        let on = self.on();
        on.items
            .iter()
            .map(|item| self.condition_text(item))
            .collect()
    }

    /// A row's own test reads without the row: `> 100`.
    fn condition_text(&self, item: &Condition) -> String {
        match item {
            Condition::Test { column, test } if self.own_row().is_some() => {
                words::test_text(&self.query, test, self.kind(column))
            }
            Condition::Test { column, test } => format!(
                "{} {}",
                words::column(self.names(), column),
                words::test_text(self.names(), test, self.kind(column))
            ),
            other => words::condition_text(self.names(), other, self.target.dialect),
        }
    }

    fn change(
        &mut self,
        typing: bool,
        change: impl FnOnce(&mut JoinKind, &mut Group),
        cx: &mut Context<Self>,
    ) {
        let kind = self.join().map_or(JoinKind::Inner, |join| join.kind);
        let (mut kind, mut on) = (kind, self.on());
        let exists = self
            .exists()
            .map(|(negated, query)| (negated, query.clone()));
        if !self.many() && on.items.is_empty() {
            return;
        }
        change(&mut kind, &mut on);
        let on = match (&self.subject, exists) {
            (Subject::Join(id), _) => stored(&on, *id),
            (_, Some((negated, mut query))) => {
                query.filter = on;
                Group {
                    any: false,
                    items: vec![Condition::Exists {
                        negated,
                        query: Box::new(query),
                    }],
                }
            }
            _ => on,
        };
        cx.emit(JoinEvent::Changed { kind, on, typing });
    }

    fn set_negated(&mut self, to: bool, cx: &mut Context<Self>) {
        let Some((negated, query)) = self.exists().filter(|(negated, _)| *negated != to) else {
            return;
        };
        let item = Condition::Exists {
            negated: !negated,
            query: Box::new(query.clone()),
        };
        self.emit_condition(item, false, cx);
    }

    fn choose_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.open, Some(Open::Table { .. })) {
            return self.close_open(window, cx);
        }
        self.close_open(window, cx);
        self.stop_editing(cx);
        cx.emit(JoinEvent::ChooseTable);
    }

    /// The tables a Has rows in may look in, under its table.
    pub fn show_tables(
        &mut self,
        rows: Vec<chooser::Row>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tables_open() {
            return self.set_tables(rows, cx);
        }
        let look = chooser::Look {
            id: "cond-tables",
            title: None,
            search: t!("visual.add.search").into(),
            nothing: |text| t!("visual.add.nothing", text = text).into(),
            width: CHOOSER_WIDTH,
        };
        let chooser = cx.new(|cx| Chooser::new(look, rows, window, cx));
        let events = cx.subscribe_in(
            &chooser,
            window,
            |this, _, event: &ChooserEvent, window, cx| match event {
                ChooserEvent::Closed => this.close_open(window, cx),
                ChooserEvent::Chosen(ix) => {
                    this.close_open(window, cx);
                    cx.emit(JoinEvent::Table(*ix));
                }
            },
        );
        self.open = Some(Open::Table {
            chooser,
            _events: events,
        });
        cx.notify();
    }

    pub fn set_tables(&mut self, rows: Vec<chooser::Row>, cx: &mut Context<Self>) {
        if let Some(Open::Table { chooser, .. }) = &self.open {
            chooser.update(cx, |chooser, cx| chooser.set_rows(rows, cx));
        }
    }

    pub fn tables_open(&self) -> bool {
        matches!(self.open, Some(Open::Table { .. }))
    }

    fn emit_condition(&mut self, item: Condition, typing: bool, cx: &mut Context<Self>) {
        let kind = self.join().map_or(JoinKind::Inner, |join| join.kind);
        cx.emit(JoinEvent::Changed {
            kind,
            on: Group {
                any: false,
                items: vec![item],
            },
            typing,
        });
    }

    fn change_test(
        &mut self,
        row: usize,
        typing: bool,
        change: impl FnOnce(&mut ColumnRef, &mut Test),
        cx: &mut Context<Self>,
    ) {
        self.change(
            typing,
            |_, on| {
                if let Some(Condition::Test { column, test }) = on.items.get_mut(row) {
                    change(column, test);
                }
            },
            cx,
        );
    }

    fn set_kind(&mut self, to: JoinKind, cx: &mut Context<Self>) {
        self.change(false, |kind, _| *kind = to, cx);
    }

    /// A new condition starts at a column of the table the join brings, or of the table of the
    /// Has rows in, and asks which.
    fn add_condition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.own_source() else {
            return;
        };
        let Some(column) = table_of(self.names(), id, self.target.dialect)
            .and_then(|table| Some(ColumnRef::new(id, &table.columns.first()?.name)))
        else {
            return;
        };
        let row = self.on().items.len();
        self.change(
            false,
            |_, on| {
                on.items.push(Condition::Test {
                    column,
                    test: Test::Compare {
                        op: Op::Eq,
                        right: Operand::Value(String::new()),
                    },
                });
            },
            cx,
        );
        self.choose_column(row, Side::Left, window, cx);
    }

    fn remove_condition(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_editing(cx);
        self.change(
            false,
            |_, on| {
                if row < on.items.len() {
                    on.items.remove(row);
                }
            },
            cx,
        );
        self.focus(window, cx);
    }

    /// The columns a condition of this join may use: of the box it brings and of every box that
    /// does not hang from it.
    fn choose_column(
        &mut self,
        row: usize,
        side: Side,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_open(window, cx);
        let on = self.on();
        let current = on.items.get(row).and_then(|item| match (item, side) {
            (Condition::Test { column, .. }, Side::Left) => Some(column.clone()),
            (Condition::Test { test, .. }, Side::Right(slot)) => {
                operands(test).get(slot).and_then(|operand| match operand {
                    Operand::Column(column) => Some(column.clone()),
                    Operand::Value(_) => None,
                })
            }
            _ => None,
        });
        // A join may use the boxes that do not hang from it; a condition of the Filter box, any.
        let hanging = match self.subject {
            Subject::Join(id) => hanging_from(&self.query, id),
            _ => Default::default(),
        };
        let (mut rows, mut choices) = (Vec::new(), Vec::new());
        let names = self.names();
        for source in &names.sources {
            let Some(table) = table_of(names, source.id, self.target.dialect) else {
                continue;
            };
            if hanging.contains(&source.id) || table.missing {
                continue;
            }
            rows.push(chooser::Row::Heading(
                words::box_name(names, source.id).into(),
            ));
            choices.push(None);
            for column in &table.columns {
                let of = ColumnRef::new(source.id, &column.name);
                let name = words::column(names, &of);
                rows.push(chooser::Row::Item(chooser::Item {
                    id: format!("column-{name}").into(),
                    label: name.into(),
                    trail: column.type_name.clone().into(),
                    icon: None,
                    code: true,
                    checked: current.as_ref() == Some(&of),
                    off: false,
                }));
                choices.push(Some(of));
            }
        }
        let look = chooser::Look {
            id: if self.is_join() {
                "join-columns"
            } else {
                "cond-columns"
            },
            title: None,
            search: t!("visual.join.search_columns").into(),
            nothing: |text| t!("visual.join.no_column", text = text).into(),
            width: CHOOSER_WIDTH,
        };
        let chooser = cx.new(|cx| Chooser::new(look, rows, window, cx));
        let events = cx.subscribe_in(
            &chooser,
            window,
            move |this, _, event: &ChooserEvent, window, cx| match event {
                ChooserEvent::Closed => this.close_open(window, cx),
                ChooserEvent::Chosen(ix) => {
                    let chosen = this.choices.get(*ix).cloned().flatten();
                    this.close_open(window, cx);
                    if let Some(column) = chosen {
                        this.column_chosen(row, side, column, window, cx);
                    }
                }
            },
        );
        self.choices = choices;
        self.open = Some(Open::Column {
            row,
            side,
            chooser,
            _events: events,
        });
        cx.notify();
    }

    fn column_chosen(
        &mut self,
        row: usize,
        side: Side,
        chosen: ColumnRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let on = self.on();
        let blank = matches!(
            on.items.get(row),
            Some(Condition::Test {
                test: Test::Compare { right: Operand::Value(text), .. },
                ..
            }) if text.is_empty()
        );
        self.change_test(
            row,
            false,
            |column, test| match side {
                Side::Left => *column = chosen,
                // Both ends of `between` turn to columns together.
                Side::Right(0) => {
                    if let Test::Between { low, high } = test
                        && matches!(low, Operand::Value(_))
                    {
                        *low = Operand::Column(chosen.clone());
                        *high = Operand::Column(chosen);
                    } else if let Some(operand) = operand_mut(test, 0) {
                        *operand = Operand::Column(chosen);
                    }
                }
                Side::Right(slot) => {
                    if let Some(operand) = operand_mut(test, slot) {
                        *operand = Operand::Column(chosen);
                    }
                }
            },
            cx,
        );
        if side == Side::Left && blank {
            self.edit_value(row, 0, window, cx);
        }
    }

    fn choose_sign(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(&self.open, Some(Open::Sign(at, _)) if *at == row) {
            return self.close_open(window, cx);
        }
        self.close_open(window, cx);
        let on = self.on();
        let Some(Condition::Test { test, .. }) = on.items.get(row) else {
            return;
        };
        let current = Sign::of(test);
        let checked = Sign::ALL.iter().position(|sign| *sign == current);
        self.open = Some(Open::Sign(
            row,
            ui::menu::open_filtered(false, checked, window, cx),
        ));
        cx.notify();
    }

    fn set_sign(&mut self, row: usize, sign: Sign, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_editing(cx);
        let mut blank = false;
        self.change_test(
            row,
            false,
            |_, test| {
                *test = sign.apply(test);
                blank = match test {
                    Test::In { values, .. } => values.is_empty(),
                    test => matches!(
                        operands(test).first(),
                        Some(Operand::Value(text)) if text.is_empty()
                    ),
                };
            },
            cx,
        );
        if blank {
            self.edit_value(row, 0, window, cx);
        }
    }

    fn choose_any(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(&self.open, Some(Open::Any(at, _)) if *at == row) {
            return self.close_open(window, cx);
        }
        self.close_open(window, cx);
        let checked = usize::from(self.on().any);
        self.open = Some(Open::Any(row, ui::menu::open(2, Some(checked), window, cx)));
        cx.notify();
    }

    fn close_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.open.take() {
            Some(Open::Column { chooser, .. }) => {
                chooser.update(cx, |chooser, cx| chooser.restore_focus(window, cx));
            }
            Some(Open::Sign(_, menu) | Open::Any(_, menu)) => {
                ui::menu::restore_focus(&menu, window, cx);
            }
            Some(Open::Table { chooser, .. }) => {
                chooser.update(cx, |chooser, cx| chooser.restore_focus(window, cx));
            }
            None => return,
        }
        cx.notify();
    }

    /// Column or Value of a condition's right side. A column is asked for; the side turns when
    /// one is picked.
    fn set_side(&mut self, row: usize, value: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !value {
            return self.choose_column(row, Side::Right(0), window, cx);
        }
        self.change_test(
            row,
            false,
            |_, test| {
                for slot in 0..2 {
                    if let Some(operand @ Operand::Column(_)) = operand_mut(test, slot) {
                        *operand = Operand::Value(String::new());
                    }
                }
            },
            cx,
        );
        self.edit_value(row, 0, window, cx);
    }

    /// The value as typed, in a field; `in` gets a field for one more value.
    fn edit_value(&mut self, row: usize, slot: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_editing(cx);
        let on = self.on();
        let text = match on.items.get(row) {
            Some(Condition::Test { test, .. }) => operands(test)
                .get(slot)
                .and_then(|operand| match operand {
                    Operand::Value(text) => Some(text.clone()),
                    Operand::Column(_) => None,
                })
                .unwrap_or_default(),
            _ => String::new(),
        };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
        let events =
            cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => this.typed(cx),
                    InputEvent::PressEnter { .. } => this.entered(window, cx),
                    InputEvent::Blur => {
                        this.add_typed(cx);
                        this.stop_editing(cx);
                    }
                    InputEvent::Focus => {}
                },
            );
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.editing = Some(Editing {
            row,
            slot,
            input,
            _events: events,
        });
        cx.notify();
    }

    fn is_list(&self, row: usize) -> bool {
        matches!(
            self.on().items.get(row),
            Some(Condition::Test {
                test: Test::In { .. },
                ..
            })
        )
    }

    fn typed(&mut self, cx: &mut Context<Self>) {
        let Some(editing) = &self.editing else {
            return;
        };
        let (row, slot) = (editing.row, editing.slot);
        if self.is_list(row) {
            return;
        }
        let text = editing.input.read(cx).value().to_string();
        self.change_test(
            row,
            true,
            |_, test| {
                if let Some(Operand::Value(value)) = operand_mut(test, slot) {
                    *value = text;
                }
            },
            cx,
        );
    }

    /// The value typed joins the list of `in`.
    fn add_typed(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(editing) = &self.editing else {
            return false;
        };
        let row = editing.row;
        let text = editing.input.read(cx).value().trim().to_owned();
        if text.is_empty() || !self.is_list(row) {
            return false;
        }
        self.change_test(
            row,
            false,
            |_, test| {
                if let Test::In { values, .. } = test
                    && !values.contains(&text)
                {
                    values.push(text);
                }
            },
            cx,
        );
        true
    }

    fn entered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.add_typed(cx) {
            if let Some(editing) = &self.editing {
                editing
                    .input
                    .update(cx, |input, cx| input.set_value("", window, cx));
            }
            return;
        }
        let next = self.editing.as_ref().and_then(|editing| {
            let on = self.on();
            let between = matches!(
                on.items.get(editing.row),
                Some(Condition::Test {
                    test: Test::Between { .. },
                    ..
                })
            );
            (between && editing.slot == 0).then_some(editing.row)
        });
        self.stop_editing(cx);
        match next {
            Some(row) => self.edit_value(row, 1, window, cx),
            None => self.done(cx),
        }
    }

    fn stop_editing(&mut self, cx: &mut Context<Self>) {
        if self.editing.take().is_some() {
            cx.emit(JoinEvent::Typed);
            cx.notify();
        }
    }

    fn remove_value(&mut self, row: usize, at: usize, cx: &mut Context<Self>) {
        self.change_test(
            row,
            false,
            |_, test| {
                if let Test::In { values, .. } = test
                    && at < values.len()
                {
                    values.remove(at);
                }
            },
            cx,
        );
    }

    pub fn done(&mut self, cx: &mut Context<Self>) {
        self.add_typed(cx);
        self.stop_editing(cx);
        cx.emit(JoinEvent::Done);
    }

    fn column_picker(
        &self,
        row: usize,
        side: Side,
        column: &ColumnRef,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = tokens(cx);
        let chooser = match &self.open {
            Some(Open::Column {
                row: at,
                side: of,
                chooser,
                ..
            }) if (*at, *of) == (row, side) => Some(chooser.clone()),
            _ => None,
        };
        let name = words::column(self.names(), column);
        let gone = table_of(self.names(), column.source, self.target.dialect)
            .is_none_or(|table| table.missing || table.column(&column.column).is_none());
        let id = match side {
            Side::Left => self.part(format!("left-{row}")),
            Side::Right(0) => self.part(format!("right-{row}")),
            Side::Right(_) => self.part(format!("high-{row}")),
        };
        let open = chooser.is_some();
        div()
            .relative()
            .max_w(px(COLUMN_MOST))
            .child(
                ui::picker::picker(
                    id,
                    Size::Regular,
                    open,
                    tokens.bg,
                    ui::listen(cx, move |this: &mut Self, window, cx| {
                        if open {
                            this.close_open(window, cx);
                        } else {
                            this.choose_column(row, side, window, cx);
                        }
                    }),
                    cx,
                )
                .max_w_full()
                .accessibility_label(name.clone())
                .when(gone, |picker| {
                    picker
                        .border_color(color(tokens.err))
                        .text_color(color(tokens.err))
                })
                .child(
                    ui::picker::value(name)
                        .font_family(code_font(cx))
                        .text_size(px(TEXT_SM)),
                )
                .child(ui::picker::chevron(cx)),
            )
            .children(chooser.map(|chooser| ui::menu::below(chooser, false)))
            .into_any_element()
    }

    fn value_field(
        &self,
        row: usize,
        slot: usize,
        text: &str,
        of: &ColumnRef,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = if slot == 0 {
            self.part(format!("value-{row}"))
        } else {
            self.part(format!("value-{row}-high"))
        };
        if let Some(editing) = self
            .editing
            .as_ref()
            .filter(|editing| (editing.row, editing.slot) == (row, slot))
        {
            return ui::input::input(&editing.input, id, Size::Regular)
                .font_family(code_font(cx))
                .w(px(VALUE_WIDTH))
                .into_any_element();
        }
        let tokens = tokens(cx);
        let kind = self.kind(of);
        let shown: SharedString = words::shown_value(text, kind).into();
        let wrong = self.problems.contains_key(&row);
        h_flex()
            .id(id)
            .test_support()
            .aria_label(shown.clone())
            .h(px(Size::Regular.height()))
            .w(px(VALUE_WIDTH))
            .px(px(Size::Regular.padding()))
            .border_1()
            .border_color(color(if wrong { tokens.err } else { tokens.edge }))
            .cursor_text()
            .font_family(code_font(cx))
            .text_size(px(TEXT_SM))
            .on_click(
                cx.listener(move |this, _, window, cx| this.edit_value(row, slot, window, cx)),
            )
            .child(div().min_w_0().truncate().child(shown))
            .into_any_element()
    }

    /// The values of `in`, each with its ×, then the field for one more.
    fn list_field(
        &self,
        row: usize,
        values: &[String],
        of: &ColumnRef,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = tokens(cx);
        let kind = self.kind(of);
        let chips = values.iter().enumerate().map(|(at, value)| {
            let shown: SharedString = words::shown_value(value, kind).into();
            let bad = qd_sql::visual::check_value(value, kind).is_err();
            h_flex()
                .id(self.part(format!("chip-{row}-{at}")))
                .test_support()
                .aria_label(shown.clone())
                .h(px(20.))
                .pl(px(6.))
                .gap(px(2.))
                .bg(color(tokens.chrome))
                .font_family(code_font(cx))
                .text_size(px(TEXT_SM))
                .when(bad, |chip| chip.text_color(color(tokens.err)))
                .child(shown.clone())
                .child(
                    icon_button(
                        self.part(format!("chip-{row}-{at}-remove")),
                        IconName::X,
                        ICON_XS,
                        t!("visual.join.remove_value", value = shown),
                    )
                    .ghost()
                    .size(px(18.))
                    .on_click(cx.listener(move |this, _, _, cx| this.remove_value(row, at, cx))),
                )
        });
        let editing = self.editing.as_ref().filter(|editing| editing.row == row);
        let wrong = self.problems.contains_key(&row);
        let more = match editing {
            Some(editing) => ui::input::input(
                &editing.input,
                self.part(format!("value-{row}")),
                Size::Regular,
            )
            .font_family(code_font(cx))
            .appearance(false)
            .w(px(VALUE_WIDTH))
            .into_any_element(),
            None => h_flex()
                .id(self.part(format!("value-{row}")))
                .test_support()
                .aria_label(t!("visual.join.add_value"))
                .flex_1()
                .min_w(px(VALUE_WIDTH))
                .h(px(24.))
                .cursor_text()
                .text_size(px(TEXT_SM))
                .text_color(color(tokens.fg2))
                .on_click(
                    cx.listener(move |this, _, window, cx| this.edit_value(row, 0, window, cx)),
                )
                .child(t!("visual.join.add_value").to_string())
                .into_any_element(),
        };
        h_flex()
            .flex_wrap()
            .min_w(px(VALUE_WIDTH * 2.))
            .max_w(px(WIDTH - 4. * PADDING))
            .min_h(px(Size::Regular.height()))
            .px(px(6.))
            .gap(px(4.))
            .border_1()
            .border_color(color(if wrong { tokens.err } else { tokens.edge }))
            .children(chips)
            .child(more)
            .into_any_element()
    }

    fn row(
        &self,
        ix: usize,
        item: &Condition,
        any: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let tokens = tokens(cx);
        let and_or: SharedString = if any {
            t!("visual.join.or").into()
        } else {
            t!("visual.join.and").into()
        };
        let joiner = (ix > 0).then(|| {
            let menu = match &self.open {
                Some(Open::Any(at, menu)) if *at == ix => Some(menu.clone()),
                _ => None,
            };
            div()
                .relative()
                .child(
                    ui::picker::picker(
                        SharedString::from(format!("join-any-{ix}")),
                        Size::Regular,
                        menu.is_some(),
                        tokens.bg,
                        ui::listen(cx, move |this: &mut Self, window, cx| {
                            this.choose_any(ix, window, cx)
                        }),
                        cx,
                    )
                    .accessibility_label(t!("visual.join.and_or"))
                    .child(ui::picker::value(and_or.clone()))
                    .child(ui::picker::chevron(cx)),
                )
                .children(menu.map(|menu| {
                    let close = ui::listen(cx, |this: &mut Self, window, cx| {
                        this.close_open(window, cx)
                    });
                    let choice = |id: &'static str, label: SharedString, to: bool| {
                        MenuItem::new(id, label)
                            .checked(any == to)
                            .on_choose(ui::listen(cx, move |this: &mut Self, _, cx| {
                                this.change(false, |_, on| on.any = to, cx)
                            }))
                    };
                    ui::menu::below(
                        Menu::new("join-any-menu", &menu, 110., close)
                            .item(choice("join-and", t!("visual.join.and").into(), false))
                            .item(choice("join-or", t!("visual.join.or").into(), true)),
                        false,
                    )
                }))
        });
        let body: Vec<AnyElement> = match item {
            Condition::Test { column, test } => {
                // A row's own test has no column to pick: the title names the row.
                let mut parts = Vec::new();
                if self.own_row().is_none() {
                    parts.push(self.column_picker(ix, Side::Left, column, cx));
                }
                parts.push(self.sign_picker(ix, test, cx));
                match test {
                    Test::Null { .. } => {}
                    Test::In { values, .. } => {
                        parts.push(self.list_field(ix, values, column, cx));
                    }
                    Test::Compare { .. } | Test::Between { .. } => {
                        let operands = operands(test);
                        let value = matches!(operands.first(), Some(Operand::Value(_)));
                        if self.own_row().is_none() {
                            parts.push(
                                Segmented::new(
                                    SharedString::from(format!("join-side-{ix}")),
                                    usize::from(value),
                                    tokens.bg,
                                    ui::listen_with(
                                        cx,
                                        move |this: &mut Self, to: usize, window, cx| {
                                            this.set_side(ix, to == 1, window, cx)
                                        },
                                    ),
                                )
                                .choice(
                                    SharedString::from(format!("join-side-{ix}-column")),
                                    t!("visual.join.column"),
                                )
                                .choice(
                                    SharedString::from(format!("join-side-{ix}-value")),
                                    t!("visual.join.value"),
                                )
                                .into_any_element(),
                            );
                        }
                        for (slot, operand) in operands.into_iter().enumerate() {
                            if slot == 1 {
                                parts.push(
                                    div()
                                        .text_color(color(tokens.fg2))
                                        .child(t!("visual.join.and").to_string())
                                        .into_any_element(),
                                );
                            }
                            parts.push(match operand {
                                Operand::Column(column) => {
                                    self.column_picker(ix, Side::Right(slot), column, cx)
                                }
                                Operand::Value(text) => {
                                    self.value_field(ix, slot, text, column, cx)
                                }
                            });
                        }
                        // The right side turns to a column once one is picked from here.
                        if value
                            && let Some(Open::Column {
                                row: at,
                                side: Side::Right(0),
                                chooser,
                                ..
                            }) = &self.open
                            && *at == ix
                        {
                            parts.push(
                                div()
                                    .relative()
                                    .h(px(Size::Regular.height()))
                                    .child(ui::menu::below(chooser.clone(), true))
                                    .into_any_element(),
                            );
                        }
                    }
                }
                parts
            }
            other => vec![
                div()
                    .font_family(code_font(cx))
                    .text_size(px(TEXT_SM))
                    .child(self.condition_text(other))
                    .into_any_element(),
            ],
        };
        let problem = self.problems.get(&ix).map(|text| {
            div()
                .id(self.part(format!("problem-{ix}")))
                .test_support()
                .aria_label(text.clone())
                .text_size(px(TEXT_SM))
                .text_color(color(tokens.err))
                .child(text.clone())
        });
        v_flex()
            .gap(px(3.))
            .child(
                h_flex()
                    .id(self.part(format!("condition-{ix}")))
                    .test_support()
                    .aria_label(SharedString::from(self.condition_text(item)))
                    .items_start()
                    .gap(px(6.))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .flex_wrap()
                            .gap(px(6.))
                            .children(joiner)
                            .children(body),
                    )
                    .when(self.many(), |line| {
                        line.child(
                            icon_button(
                                SharedString::from(format!("join-remove-{ix}")),
                                IconName::X,
                                ICON_SM,
                                t!("visual.join.remove_condition"),
                            )
                            .ghost()
                            .mt(px(2.))
                            .on_click(cx.listener(
                                move |this, _, window, cx| this.remove_condition(ix, window, cx),
                            )),
                        )
                    }),
            )
            .children(problem)
    }

    fn sign_picker(&self, ix: usize, test: &Test, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let current = Sign::of(test);
        let menu = match &self.open {
            Some(Open::Sign(at, menu)) if *at == ix => Some(menu.clone()),
            _ => None,
        };
        div()
            .relative()
            .child(
                ui::picker::picker(
                    self.part(format!("sign-{ix}")),
                    Size::Regular,
                    menu.is_some(),
                    tokens.bg,
                    ui::listen(cx, move |this: &mut Self, window, cx| {
                        this.choose_sign(ix, window, cx)
                    }),
                    cx,
                )
                .accessibility_label(format!(
                    "{}: {}",
                    t!("visual.join.comparison"),
                    current.text()
                ))
                .child(ui::picker::value(current.text()).font_family(code_font(cx)))
                .child(ui::picker::chevron(cx)),
            )
            .children(menu.map(|menu| {
                let close = ui::listen(cx, |this: &mut Self, window, cx| {
                    this.close_open(window, cx)
                });
                let items = Sign::ALL.into_iter().enumerate().map(|(at, sign)| {
                    MenuItem::new(
                        SharedString::from(format!("{}-{at}", self.part("sign-item"))),
                        sign.text(),
                    )
                    .checked(sign == current)
                    .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                        this.set_sign(ix, sign, window, cx)
                    }))
                });
                ui::menu::below(
                    Menu::new(self.part("sign-menu"), &menu, 200., close).items(items),
                    false,
                )
            }))
            .into_any_element()
    }
}

impl JoinBox {
    fn title(&self) -> SharedString {
        match &self.subject {
            Subject::Join(id) => words::join_title(&self.query, *id).into(),
            Subject::Filter(_) if self.custom.is_some() => t!("visual.condition.custom").into(),
            Subject::Filter(_) => t!("visual.condition.title").into(),
            Subject::RowFilter(ix) => t!(
                "visual.condition.filter_of",
                name = words::field_label(&self.query, *ix)
            )
            .into(),
            Subject::CountIf(ix) => t!(
                "visual.condition.count_if_of",
                name = words::field_label(&self.query, *ix)
            )
            .into(),
        }
    }

    /// The join's own parts: its kind, what its rows match by, Add Condition, what it keeps.
    fn join_body(&self, join: &Join, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let tokens = tokens(cx);
        let Subject::Join(id) = self.subject else {
            return Vec::new();
        };
        let kind = join.kind;
        let keeps = words::explain(&self.query, id, kind);
        let kinds = kinds(self.target.dialect, kind);
        let selected = kinds.iter().position(|found| *found == kind).unwrap_or(0);
        let mut segments = Segmented::new("join-kind", selected, tokens.bg, {
            let kinds = kinds.clone();
            ui::listen_with(cx, move |this: &mut Self, ix: usize, _, cx| {
                if let Some(kind) = kinds.get(ix) {
                    this.set_kind(*kind, cx);
                }
            })
        });
        for kind in kinds {
            let id = match kind {
                JoinKind::Inner => "join-inner",
                JoinKind::Left => "join-left",
                JoinKind::Right => "join-right",
                JoinKind::Full => "join-full",
            };
            segments = segments.choice(id, words::kind_name(kind));
        }
        let on = self.on();
        let mut parts = vec![
            segments.into_any_element(),
            div()
                .text_size(px(TEXT_SM))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color(tokens.fg2))
                .child(t!("visual.join.match_rows").to_string())
                .into_any_element(),
        ];
        parts.extend(
            on.items
                .iter()
                .enumerate()
                .map(|(ix, item)| self.row(ix, item, on.any, cx).into_any_element()),
        );
        parts.extend(self.whole_problem(cx));
        parts.push(
            h_flex()
                .child(
                    ui::button::small("join-add", t!("visual.join.add_condition"))
                        .ghost()
                        .icon(Icon::new(IconName::Plus).size(px(ICON_SM)))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.add_condition(window, cx)),
                        ),
                )
                .into_any_element(),
        );
        parts.push(
            div()
                .id("join-keeps")
                .test_support()
                .aria_label(keeps.clone())
                .text_size(px(TEXT_SM))
                .text_color(color(tokens.fg2))
                .child(keeps)
                .into_any_element(),
        );
        parts
    }

    fn whole_problem(&self, cx: &App) -> Option<AnyElement> {
        let tokens = tokens(cx);
        self.problem.clone().map(|text| {
            div()
                .id(self.part("problem"))
                .test_support()
                .aria_label(text.clone())
                .text_size(px(TEXT_SM))
                .text_color(color(tokens.err))
                .child(text)
                .into_any_element()
        })
    }

    /// A Has rows in: which of the two, the table it looks in, and the conditions a row of it
    /// matches by.
    fn exists_body(&self, negated: bool, inner: &Query, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let tokens = tokens(cx);
        let kind = Segmented::new(
            self.part("exists-kind"),
            usize::from(negated),
            tokens.bg,
            ui::listen_with(cx, |this: &mut Self, ix: usize, _, cx| {
                this.set_negated(ix == 1, cx)
            }),
        )
        .choice(self.part("has-rows"), t!("visual.exists.has"))
        .choice(self.part("has-no-rows"), t!("visual.exists.has_no"));
        let source = inner.sources.first();
        let table: SharedString = source
            .map_or_else(
                || "?".to_owned(),
                |source| words::table_name(inner, source.id),
            )
            .into();
        let alias: SharedString = source
            .map(|source| source.alias.clone())
            .unwrap_or_default()
            .into();
        let chooser = match &self.open {
            Some(Open::Table { chooser, .. }) => Some(chooser.clone()),
            _ => None,
        };
        let open = chooser.is_some();
        let picker = div()
            .relative()
            .child(
                ui::picker::picker(
                    self.part("exists-table"),
                    Size::Regular,
                    open,
                    tokens.bg,
                    ui::listen(cx, |this: &mut Self, window, cx| {
                        this.choose_table(window, cx)
                    }),
                    cx,
                )
                .min_w(px(110.))
                .max_w(px(COLUMN_MOST))
                .accessibility_label(format!("{}: {table}", t!("visual.exists.table")))
                .child(ui::picker::value(table.clone()))
                .child(ui::picker::chevron(cx)),
            )
            .children(chooser.map(|chooser| ui::menu::below(chooser, false)));
        let head = h_flex().gap(px(6.)).child(kind).child(picker).child(
            div()
                .id(self.part("exists-alias"))
                .test_support()
                .aria_label(alias.clone())
                .font_family(code_font(cx))
                .text_size(px(TEXT_SM))
                .text_color(color(tokens.fg2))
                .child(alias),
        );
        let on = self.on();
        let mut parts = vec![
            head.into_any_element(),
            div()
                .text_size(px(TEXT_SM))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color(tokens.fg2))
                .child(t!("visual.exists.where").to_string())
                .into_any_element(),
        ];
        parts.extend(
            on.items
                .iter()
                .enumerate()
                .map(|(ix, item)| self.row(ix, item, on.any, cx).into_any_element()),
        );
        parts.extend(self.whole_problem(cx));
        parts.push(
            h_flex()
                .child(
                    ui::button::small("cond-add", t!("visual.join.add_condition"))
                        .ghost()
                        .icon(Icon::new(IconName::Plus).size(px(ICON_SM)))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.add_condition(window, cx)),
                        ),
                )
                .into_any_element(),
        );
        let own = source.map_or(SourceId(0), |source| source.id);
        let keeps = words::exists_note(self.names(), own, &on, negated);
        let note: SharedString = format!("{keeps} {}", t!("visual.exists.more_tables")).into();
        parts.push(
            div()
                .id(self.part("exists-note"))
                .test_support()
                .aria_label(note.clone())
                .text_size(px(TEXT_SM))
                .text_color(color(tokens.fg2))
                .child(note)
                .into_any_element(),
        );
        parts
    }

    /// One condition: a test, or the text of a Custom one.
    fn condition_body(&self, window: &Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let tokens = tokens(cx);
        let mut parts = Vec::new();
        if let Some(custom) = &self.custom {
            let wrong = self.problems.contains_key(&0);
            parts.push(
                suggest::keys(div().id("cond-custom"), &custom.suggest)
                    .h(px(CUSTOM_HEIGHT))
                    .border_1()
                    .border_color(color(if wrong { tokens.err } else { tokens.edge }))
                    .font_family(code_font(cx))
                    .text_size(px(code_text(cx)))
                    .child(Editor::new(&custom.editor).appearance(false).size_full())
                    .children(suggest::menu(&custom.suggest, "", None, window, cx))
                    .into_any_element(),
            );
            if let Some(text) = self.problems.get(&0) {
                parts.push(
                    div()
                        .id("cond-problem-0")
                        .test_support()
                        .aria_label(text.clone())
                        .text_size(px(TEXT_SM))
                        .text_color(color(tokens.err))
                        .child(text.clone())
                        .into_any_element(),
                );
            }
            let note: SharedString = t!("visual.condition.as_written").into();
            parts.push(
                div()
                    .text_size(px(TEXT_SM))
                    .text_color(color(tokens.fg2))
                    .child(note)
                    .into_any_element(),
            );
            return parts;
        }
        let on = self.on();
        parts.extend(
            on.items
                .iter()
                .enumerate()
                .map(|(ix, item)| self.row(ix, item, on.any, cx).into_any_element()),
        );
        if let Subject::RowFilter(ix) = self.subject
            && self
                .query
                .fields
                .get(ix)
                .is_some_and(|field| field.group.is_total())
        {
            let note: SharedString = t!("visual.condition.after_group").into();
            parts.push(
                div()
                    .id("cond-after-group")
                    .test_support()
                    .aria_label(note.clone())
                    .text_size(px(TEXT_SM))
                    .text_color(color(tokens.fg2))
                    .child(note)
                    .into_any_element(),
            );
        }
        parts.extend(self.whole_problem(cx));
        parts
    }
}

impl Render for JoinBox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let join = self.join().cloned();
        if self.is_join() && join.is_none() {
            return div().into_any_element();
        }
        let title = self.title();
        let exists = self
            .exists()
            .map(|(negated, inner)| (negated, inner.clone()));
        let body = match (&join, exists) {
            (Some(join), _) => self.join_body(join, cx),
            (None, Some((negated, inner))) => self.exists_body(negated, &inner, cx),
            (None, None) => self.condition_body(window, cx),
        };
        let remove: Option<SharedString> = match self.subject {
            Subject::Join(_) => Some(t!("visual.join.remove").into()),
            Subject::Filter(_) => Some(t!("visual.join.remove_condition").into()),
            Subject::RowFilter(_) => Some(t!("visual.condition.remove_filter").into()),
            Subject::CountIf(_) => None,
        };
        let (remove_id, done_id) = if self.is_join() {
            ("join-remove", "join-done")
        } else {
            ("cond-remove", "cond-done")
        };
        v_flex()
            .id(self.part("box"))
            .test_support()
            .aria_label(title.clone())
            .key_context(dialog::CONTEXT)
            .track_focus(&self.focus)
            .occlude()
            .w(px(WIDTH))
            .bg(color(tokens.bg))
            .border_1()
            .border_color(color(tokens.edge))
            .font_family(cx.theme().font_family.clone())
            .font_weight(FontWeight::NORMAL)
            .text_size(px(TEXT))
            .text_color(color(tokens.fg))
            // A value being typed takes `Enter` first, as its field's PressEnter: it joins the
            // list of `in`, goes on to the second value of `between`, or ends the box.
            .on_action(cx.listener(|this, _: &Confirm, _, cx| {
                if this.editing.is_none() {
                    this.done(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| this.done(cx)))
            .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                // A press on the list or menu open over the box is outside the box too.
                let suggested = this
                    .custom
                    .as_ref()
                    .is_some_and(|custom| custom.suggest.read(cx).covers(event.position));
                if this.open.is_none() && !suggested {
                    this.done(cx);
                }
            }))
            .child(
                h_flex()
                    .h(px(32.))
                    .px(px(PADDING))
                    .gap(px(8.))
                    .bg(color(tokens.panel))
                    .border_b_1()
                    .border_color(color(tokens.line))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .when(self.from_key, |head| {
                        let text: SharedString = t!("visual.join.from_key").into();
                        head.child(
                            ui::label::tag(text.clone(), cx)
                                .id("join-from-key")
                                .test_support()
                                .aria_label(text),
                        )
                    }),
            )
            .child(v_flex().gap(px(8.)).p(px(PADDING)).children(body))
            .child(
                h_flex()
                    .px(px(PADDING))
                    .py(px(8.))
                    .border_t_1()
                    .border_color(color(tokens.line))
                    .children(remove.map(|label| {
                        regular(remove_id, None, label, Look::Danger, tokens.bg, cx)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(JoinEvent::Remove)))
                    }))
                    .child(div().flex_1())
                    .child(
                        regular(
                            done_id,
                            None,
                            t!("visual.join.done"),
                            Look::Primary,
                            tokens.bg,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.done(cx))),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use qd_sql::Dialect;
    use qd_sql::visual::{ColumnRef, Condition, Group, JoinKind, Op, Operand, SourceId, Test};

    use super::{kinds, shown, stored};

    fn compare(left: (u32, &str), op: Op, right: Operand) -> Condition {
        Condition::Test {
            column: ColumnRef::new(SourceId(left.0), left.1),
            test: Test::Compare { op, right },
        }
    }

    fn column(source: u32, name: &str) -> Operand {
        Operand::Column(ColumnRef::new(SourceId(source), name))
    }

    #[test]
    fn full_is_offered_where_the_database_has_it_or_the_join_is_one() {
        let offered =
            |now| Dialect::ALL.map(|dialect| kinds(dialect, now).contains(&JoinKind::Full));
        assert_eq!(offered(JoinKind::Inner), [true, false, false, true, true]);
        assert_eq!(offered(JoinKind::Full), [true; 5]);
    }

    #[test]
    fn the_earlier_table_reads_on_the_left_and_the_joined_one_is_kept_there() {
        let joined = SourceId(2);
        for (op, other) in [
            (Op::Eq, Op::Eq),
            (Op::Ne, Op::Ne),
            (Op::Lt, Op::Gt),
            (Op::Le, Op::Ge),
            (Op::Gt, Op::Lt),
            (Op::Ge, Op::Le),
            (Op::NotDistinct, Op::NotDistinct),
        ] {
            let kept = Group::all(vec![compare((2, "id"), op, column(1, "customer_id"))]);
            let read = Group::all(vec![compare((1, "customer_id"), other, column(2, "id"))]);
            assert_eq!(shown(&kept, joined), read);
            assert_eq!(stored(&read, joined), kept);
            assert_eq!(stored(&shown(&kept, joined), joined), kept);
        }
    }

    #[test]
    fn what_has_one_side_only_or_cannot_turn_stays() {
        let joined = SourceId(2);
        let group = Group {
            any: true,
            items: vec![
                compare((2, "name"), Op::Like, column(1, "pattern")),
                compare((2, "status"), Op::Eq, Operand::Value("active".into())),
                compare((2, "a"), Op::Lt, column(2, "b")),
                compare((1, "a"), Op::Lt, column(3, "b")),
                Condition::Custom("1 = 1".into()),
            ],
        };
        assert_eq!(shown(&group, joined), group);
        assert_eq!(stored(&group, joined), group);
    }
}
