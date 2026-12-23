//! The value panel: the whole value of the selected cell, beside the grid, as Text, JSON or Hex; a
//! row picked on its number, as JSON; a point of a collection picked on its number, read again from
//! the server, as its payload, and its vectors when asked. Only to read: an editable result says
//! how to change the cell. What it shows is made ready off the UI thread (`crate::value_format`);
//! the last value stays until the next one is ready.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{Column, Point, PointId, Value, VectorInfo};
use rust_i18n::t;

use crate::highlight;
use crate::point_view;
use crate::result::count;
use crate::theme::{self, ICON_SM, TEXT, TEXT_SM, color, tokens};
use crate::ui;
use crate::ui::button::Look;
use crate::ui::segmented::Segmented;
use crate::ui::toggle::Checkbox;
use crate::value_format::{self, Body, Kind, Look as Kinds, Off, View};

pub const WIDTH: f32 = 340.;
pub const MIN_WIDTH: f32 = 240.;
/// From this width Hex has 16 bytes a line.
pub const WIDE: f32 = 520.;
/// A value that takes longer to make ready shows the spinner.
const SPINNER_AFTER: Duration = Duration::from_millis(300);
const HEAD: f32 = 32.;

/// The selected cell, as the panel takes it from the grid.
#[derive(Clone)]
pub struct Cell {
    pub table: EntityId,
    pub row: usize,
    pub col: usize,
    pub column: SharedString,
    pub type_name: SharedString,
    pub value: Arc<Value>,
    /// The result can take an edit of this cell.
    pub editable: bool,
}

impl Cell {
    fn is(&self, table: EntityId, row: usize, col: usize, value: &Value) -> bool {
        self.table == table && self.row == row && self.col == col && same(&self.value, value)
    }
}

/// The row picked on its number, as the panel takes it from the grid.
#[derive(Clone)]
pub struct Row {
    pub table: EntityId,
    pub row: usize,
    pub columns: Arc<[Column]>,
    pub values: Arc<[Value]>,
}

impl Row {
    fn is(&self, table: EntityId, row: usize, values: &[Cow<'_, Value>]) -> bool {
        self.table == table
            && self.row == row
            && self.values.len() == values.len()
            && self.values.iter().zip(values).all(|(a, b)| same(a, b))
    }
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

/// What the panel shows: a cell, or a whole row.
#[derive(Clone)]
enum Picked {
    Cell(Cell),
    Row(Row),
}

impl Picked {
    fn null(&self) -> bool {
        matches!(self, Picked::Cell(cell) if matches!(*cell.value, Value::Null))
    }

    fn editable(&self) -> bool {
        matches!(self, Picked::Cell(cell) if cell.editable)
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
    Close,
    /// Vectors of a point were asked for: the window reads them.
    Vectors(PointPick),
    /// A row of a graph point's nearest was clicked: its dot is picked.
    PickDot(PointPick, usize),
    /// Add 10 similar of a graph point (frame 2C).
    AddSimilar(PointPick),
}

struct Shown {
    picked: Picked,
    kinds: Kinds,
    view: View,
    body: Body,
    /// A row's JSON on one line, for Copy.
    json: Option<String>,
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
    pub fn follows(&self, table: EntityId, row: usize, col: usize, value: &Value) -> bool {
        matches!(self.latest(), Some(Picked::Cell(cell)) if cell.is(table, row, col, value))
    }

    /// The row shown, or being made ready, is this one with these values.
    pub fn follows_row(&self, table: EntityId, row: usize, values: &[Cow<'_, Value>]) -> bool {
        matches!(self.latest(), Some(Picked::Row(shown)) if shown.is(table, row, values))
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

    pub fn is_empty(&self) -> bool {
        self.pending.is_none() && self.shown.is_none() && self.point.is_none()
    }

    pub fn cell(&self) -> Option<&Cell> {
        match &self.shown.as_ref()?.picked {
            Picked::Cell(cell) => Some(cell),
            Picked::Row(_) => None,
        }
    }

    /// The row shown as JSON, as the grid counts its rows.
    pub fn row(&self) -> Option<usize> {
        match &self.shown.as_ref()?.picked {
            Picked::Row(row) => Some(row.row),
            Picked::Cell(_) => None,
        }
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
        self.picked.insert(shown.kinds.kind, view);
        let picked = shown.picked.clone();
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
                    (kinds, view, body, None)
                })
            }
            Picked::Row(row) => {
                let row = row.clone();
                cx.background_executor().spawn(async move {
                    let json = value_format::row_json(&row.columns, &row.values);
                    let kinds = Kinds::row(json.len());
                    let body = value_format::row_body(&json);
                    (kinds, View::Json, body, Some(json))
                })
            }
        };
        self.pending = Some((picked, Instant::now()));
        self._work = Some(cx.spawn_in(window, async move |this, cx| {
            let (kinds, view, body, json) = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.ready(kinds, view, body, json, window, cx)
            });
        }));
        self._spinner = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SPINNER_AFTER).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        }));
    }

    fn ready(
        &mut self,
        kinds: Kinds,
        view: View,
        body: Body,
        json: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((picked, _)) = self.pending.take() else {
            return;
        };
        self._spinner = None;
        let language = match view {
            View::Text => "",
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
        self.shown = Some(Shown {
            picked,
            kinds,
            view,
            body,
            json,
        });
        cx.notify();
    }

    fn waiting(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|(_, since)| since.elapsed() >= SPINNER_AFTER)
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
                        parts.push(t!("value.row", row = count(cell.row + 1)).into_owned());
                        cell.column.clone()
                    }
                    Picked::Row(row) => {
                        parts.push(match row.columns.len() {
                            1 => t!("value.column_one").into_owned(),
                            n => t!("value.columns", count = count(n)).into_owned(),
                        });
                        t!("value.row_title", row = count(row.row + 1)).into()
                    }
                };
                if let Some(size) = shown.kinds.size {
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
        let views = View::ALL;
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
                Segmented::new("value-views", selected, tokens.bg, choose)
                    .choice_off("value-view-text", t!("value.text"), off(View::Text))
                    .choice_off("value-view-json", t!("value.json"), off(View::Json))
                    .choice_off("value-view-hex", t!("value.hex"), off(View::Hex)),
            )
            .child(div().flex_1())
            .when(shown.view != View::Hex && !null && !empty_text, |tools| {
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

    fn content(&self, shown: &Shown, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        if self.waiting() {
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
        if shown.picked.null() {
            return note("value-null", "NULL".into(), t!("value.null_hint").into());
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

    fn foot(&self, shown: &Shown, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let null = shown.picked.null();
        let empty_text = shown.kinds.size == Some(0) && shown.view == View::Text;
        let counted: Option<SharedString> = (!null && !empty_text).then(|| {
            let n = shown.body.count;
            match (shown.view, n) {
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
                    .child(counted)
            }))
            .child(div().flex_1())
            .child(copy)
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            return panel.child(ui::empty::empty(
                "value-select",
                t!("value.select"),
                Some(t!("value.select_hint").into()),
                cx,
            ));
        };
        let cut: Option<SharedString> = shown.body.cut.map(|size| {
            let first = match shown.view {
                View::Hex => value_format::HEX_SHOWN,
                View::Text | View::Json => value_format::TEXT_SHOWN,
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
            .child(self.content(shown, cx))
            .children(cut.map(|cut| Self::line("value-cut", cut, cx)))
            .children(editable.then(|| {
                Self::line(
                    "value-edit-hint",
                    t!("value.edit_hint", key = crate::shortcuts::label("enter")).into(),
                    cx,
                )
            }))
            .child(self.foot(shown, cx))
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
