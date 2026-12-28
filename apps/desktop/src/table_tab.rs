//! The table tab: one tab a table or view, in the group of its connection, kept in the workspace. A
//! strip under the tab bar picks Data or Properties or Visual. Data reads the table with the text
//! of its WHERE and ORDER BY fields (`SessionHandle::table_data`); Properties is
//! [`crate::properties`], Visual is [`crate::visual`].
//!
//! Reopened with the app, the tab waits for Load, `⌘↵`, or its connection to be open.

use std::borrow::Cow;
use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{
    Editor, EditorState, Enter, Escape, GutterStyle, IndentInline, MoveDown, MovePageDown,
    MovePageUp, MoveUp, Paste, TextDecoration, TextDecorationCollection,
};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, Size, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{DbKind, FilterField, RelationKind};
use qd_sql::{TableQuery, TableSelect};
use qd_store::{PropertiesPart, SavedConnection, TablePage};
use rust_i18n::t;

use crate::ExpandField;
use crate::properties::Properties;
use crate::result::Slot;
use crate::result_view;
use crate::suggest::Suggest;
use crate::tab::QueryTab;
use crate::theme::{self, ICON, ICON_SM, TEXT, TEXT_SM, TEXT_XS, color, tokens};
use crate::ui;
use crate::visual::Visual;
use crate::window::{MainWindow, PAGE, SuggestionKey};

/// Strip under the tab bar, as high as the bar of the results.
pub const STRIP: f32 = 32.;

/// The key context of a field of Data, where `⌥↵` opens and closes its box.
pub const FIELD_CONTEXT: &str = "DataField";

/// The box of a field open over the grid: six rows at first, up to ten, then it scrolls.
const BOX_ROWS: (usize, usize) = (6, 10);
const BOX_LINE: f32 = 20.;
/// The tooltip of a field cut with `…` is wider than other tooltips: it holds SQL.
const CUT_TIP_WIDTH: f32 = 520.;

/// The text of a field is one line: each line break a paste brings becomes a space.
pub fn one_line(text: &str) -> Cow<'_, str> {
    if !text.contains(['\n', '\r']) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(text.replace("\r\n", " ").replace(['\n', '\r'], " "))
}

/// Rows of the open box for `rows` rows of wrapped text.
pub fn box_rows(rows: usize) -> usize {
    rows.clamp(BOX_ROWS.0, BOX_ROWS.1)
}

/// What a table tab holds beside the tab's own runs and results.
pub struct TableTab {
    pub properties: Entity<Properties>,
    pub visual: Entity<Visual>,
    /// The user asked for what the tab shows: it was opened from the tree, or Load, `⌘↵`, or it
    /// came to the front while its connection was open.
    pub woken: bool,
    /// The connection was deleted: the tab keeps what it read, and the workspace forgets it.
    pub deleted: bool,
    /// The WHERE and ORDER BY fields of Data, with their suggestions.
    pub filter: Field,
    pub order: Field,
    /// The line under the fields: text the app did not send, or what the server said of it.
    pub problem: Option<Problem>,
    /// What the run under way sends, for an error of the server at a place in a field.
    pub sent: Option<Sent>,
    /// What the grid shows: the arrows of its heads, Export, Open in SQL Editor.
    pub shown: Option<Sent>,
    /// The Result of the last run that read, kept while the next one runs and shown again when that
    /// one fails.
    pub previous: Vec<Slot>,
    /// Data ran once: coming back to the tab does not run it again.
    pub ran: bool,
    /// The field open as a box over the grid.
    pub expanded: Option<FilterField>,
    /// The tab a foreign key was followed from to here.
    pub back: Option<Back>,
}

/// Where `←` and `⌘[` go back to: the tab a foreign key was followed from. The workspace does not
/// keep it.
#[derive(Clone, Debug)]
pub struct Back {
    pub tab: WeakEntity<QueryTab>,
    /// The title of that tab when the key was followed: `orders`.
    pub title: SharedString,
}

/// One of the two fields.
pub struct Field {
    pub editor: Entity<EditorState>,
    pub suggest: Entity<Suggest>,
    /// The part of the text an error points at.
    pub mark: Option<TextDecorationCollection>,
}

impl Field {
    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }
}

/// A query of Data and its `SELECT`.
#[derive(Clone, Debug)]
pub struct Sent {
    pub query: TableQuery,
    pub select: TableSelect,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    pub text: SharedString,
    /// The field it is about, and the bytes of its text to mark.
    pub at: Option<(FilterField, Range<usize>)>,
    /// The text needs the whole statement: `;`, another clause.
    pub open_in_editor: bool,
}

impl TableTab {
    pub fn field(&self, which: FilterField) -> &Field {
        match which {
            FilterField::Where => &self.filter,
            FilterField::OrderBy => &self.order,
        }
    }

    pub fn field_mut(&mut self, which: FilterField) -> &mut Field {
        match which {
            FilterField::Where => &mut self.filter,
            FilterField::OrderBy => &mut self.order,
        }
    }

    /// The text of both fields, as Run sends it.
    pub fn query(&self, namespace: &str, relation: &str, cx: &App) -> TableQuery {
        TableQuery {
            namespace: Some(namespace.to_owned()),
            relation: relation.to_owned(),
            filter: self.filter.text(cx),
            order: self.order.text(cx),
        }
    }

    /// Marks `problem` in its field, and clears the other's mark.
    pub fn set_problem(&mut self, problem: Option<Problem>, err: Hsla, cx: &mut App) {
        for which in [FilterField::Where, FilterField::OrderBy] {
            let range = problem
                .as_ref()
                .and_then(|problem| problem.at.clone())
                .filter(|(field, _)| *field == which)
                .map(|(_, range)| range);
            let field = self.field_mut(which);
            let decorations = range.map_or_else(Vec::new, |range| {
                let style = HighlightStyle {
                    underline: Some(UnderlineStyle {
                        color: Some(err),
                        thickness: px(1.),
                        wavy: true,
                    }),
                    ..Default::default()
                };
                vec![TextDecoration::new(range, style)]
            });
            match &field.mark {
                Some(mark) => mark.set(decorations, cx),
                None if !decorations.is_empty() => {
                    let mark = field.editor.update(cx, |editor, cx| {
                        editor.create_decorations_collection(decorations, cx)
                    });
                    field.mark = Some(mark);
                }
                None => {}
            }
        }
        self.problem = problem;
    }
}

/// Double-click, Open Table, Open Properties, View DDL, an item of a table in the tree, or a
/// foreign key followed: the table's tab, at `page`.
#[derive(Clone, Debug)]
pub struct OpenTable {
    pub saved: SavedConnection,
    pub namespace: String,
    pub relation: String,
    pub relation_kind: RelationKind,
    pub page: TablePage,
    /// The part of Properties to show; `None` keeps the one the tab shows.
    pub part: Option<PropertiesPart>,
    /// The row of that part to pick: see [`crate::table_parts::key_id`].
    pub pick: Option<String>,
    /// Opened by following a foreign key: Data runs with its condition.
    pub follow: Option<Followed>,
}

/// A foreign key followed to a table.
#[derive(Clone, Debug)]
pub struct Followed {
    /// The WHERE of the row the key points at, or of the rows that point at a row.
    pub condition: String,
    /// `None` for a key of a table to itself.
    pub back: Option<Back>,
}

/// What Data runs with blank fields.
pub fn select_sql(namespace: &str, relation: &str, kind: DbKind) -> String {
    let query = qd_sql::TableQuery {
        namespace: Some(namespace.to_owned()),
        relation: relation.to_owned(),
        filter: String::new(),
        order: String::new(),
    };
    match qd_sql::table_select(&query, kind) {
        Ok(select) => select.sql,
        Err(_) => format!(
            "select * from {}.{}",
            qd_sql::quote_identifier(namespace, kind),
            qd_sql::quote_identifier(relation, kind)
        ),
    }
}

/// The statement Open in SQL Editor puts in a new tab: the one Data runs, or, when the text does
/// not fit a field, the fields' text as typed, for the user to finish in the editor, where a
/// read-only connection still refuses writes.
pub fn editor_sql(query: &TableQuery, kind: DbKind) -> String {
    if let Ok(select) = qd_sql::table_select(query, kind) {
        return format!("{};\n", select.sql);
    }
    let mut sql = select_sql(
        query.namespace.as_deref().unwrap_or_default(),
        &query.relation,
        kind,
    );
    if !query.filter.trim().is_empty() {
        sql = format!("{sql}\nwhere {}", query.filter.trim());
    }
    if !query.order.trim().is_empty() {
        sql = format!("{sql}\norder by {}", query.order.trim());
    }
    format!("{sql}\n")
}

/// The title of a table tab: its name, and its schema when another tab of the group has a table
/// of the same name (`orders · sales`).
pub fn title(namespace: &str, relation: &str, twin: bool) -> SharedString {
    if twin {
        format!("{relation} · {namespace}").into()
    } else {
        relation.to_owned().into()
    }
}

pub fn icon(kind: RelationKind) -> IconName {
    match kind {
        RelationKind::Table | RelationKind::ForeignTable => IconName::Table2,
        RelationKind::View | RelationKind::MaterializedView => IconName::Eye,
    }
}

/// Data · Properties · Visual, then what the page has on the right: for Data the run's progress and
/// Value Panel, as on the result bar of a SQL tab; for Properties the time it was read and Read
/// Again; for Visual what changes its canvas and takes its statement.
pub fn strip(
    tab: &Entity<QueryTab>,
    panel_open: bool,
    cx: &mut Context<MainWindow>,
) -> impl IntoElement + use<> {
    let tokens = tokens(cx);
    let page = tab.read(cx).table_page().unwrap_or_default();
    let properties = tab.read(cx).properties().cloned();
    let item = |id: &'static str,
                label: SharedString,
                on: bool,
                page: TablePage,
                cx: &mut Context<MainWindow>| {
        ui::tabs::tab(id, on, STRIP, cx)
            .test_support()
            .aria_label(label.clone())
            .aria_selected(on)
            .cursor_pointer()
            .child(label)
            .on_click(cx.listener(move |this, _, window, cx| this.show_page(page, window, cx)))
    };
    let right = properties
        .filter(|_| page == TablePage::Properties)
        .and_then(|properties| {
            let properties = properties.read(cx);
            if !properties.started() {
                return None;
            }
            let off = properties.is_reading() || properties.stale_deleted();
            let again = ui::listen(cx, |this: &mut MainWindow, window, cx| {
                this.read_properties_again(window, cx)
            });
            Some(read_again(properties.read_at(), off, again, cx))
        });
    let visual = tab
        .read(cx)
        .visual()
        .cloned()
        .filter(|visual| page == TablePage::Visual && visual.read(cx).started())
        .map(|visual| visual_tools(&visual, cx));
    let data = (page == TablePage::Data).then(|| {
        h_flex()
            .gap(px(8.))
            .children(result_view::progress(tab.read(cx).results(), cx))
            .child(result_view::value_panel_button(panel_open, cx))
    });
    h_flex()
        .id("table-strip")
        .test_support()
        .flex_none()
        .h(px(STRIP))
        .pl(px(4.))
        .pr(px(8.))
        .bg(color(tokens.panel))
        .border_b_1()
        .border_color(color(tokens.line))
        .child(item(
            "page-data",
            t!("properties.data").into(),
            page == TablePage::Data,
            TablePage::Data,
            cx,
        ))
        .child(item(
            "page-properties",
            t!("properties.properties").into(),
            page == TablePage::Properties,
            TablePage::Properties,
            cx,
        ))
        .child(item(
            "page-visual",
            t!("visual.visual").into(),
            page == TablePage::Visual,
            TablePage::Visual,
            cx,
        ))
        .child(div().flex_1())
        .children(right)
        .children(visual)
        .children(data)
}

/// When Properties was read, and Read Again, in the strip of a table or a collection.
pub(crate) fn read_again(
    at: Option<&str>,
    off: bool,
    again: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let at = at.map(|at| {
        let text: SharedString = t!("properties.read_at", at = at).into();
        div()
            .id("properties-read-at")
            .test_support()
            .aria_label(text.clone())
            .text_size(px(TEXT_SM))
            .text_color(color(tokens(cx).fg2))
            .child(text)
    });
    let button = ui::tooltip::around(
        "read-again-tip",
        ui::button::icon_button(
            "read-again",
            IconName::RefreshCw,
            ICON_SM,
            t!("properties.read_again"),
        )
        .ghost()
        .disabled(off)
        .on_click(move |_, window, cx| again(window, cx)),
        ui::tooltip::Tooltip::new("read-again-tooltip", t!("properties.read_again")),
    );
    h_flex()
        .gap(px(6.))
        .children(at)
        .child(button)
        .into_any_element()
}

/// Undo, Redo, Add Table with its list under it, Show SQL, Open in Query Editor. They leave the
/// focus on the canvas, whose keys go on.
fn visual_tools(visual: &Entity<Visual>, cx: &mut Context<MainWindow>) -> impl IntoElement + use<> {
    use ui::button::{Look, closes_by_press, icon_button, keeps_focus, off, small_button};
    let behind = tokens(cx).panel;
    let read = visual.read(cx);
    let (can_edit, can_undo, can_redo) = (read.can_edit(), read.can_undo(), read.can_redo());
    let (ready, sql_shown) = (read.is_ready(), read.sql_shown());
    let list = read.add_table_list().cloned();
    let closing = visual.clone();
    let on = |act: fn(&mut Visual, &mut Window, &mut Context<Visual>)| {
        let visual = visual.clone();
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            visual.update(cx, |visual, cx| act(visual, window, cx))
        }
    };
    let step = |id: &'static str, icon, label: String, keys: &'static str, can: bool, act| {
        let tip = ui::tooltip::Tooltip::new((id, 1usize), label.clone()).keys(keys);
        let button = icon_button(id, icon, ICON_SM, label)
            .ghost()
            .disabled(!can)
            .on_click(act);
        ui::tooltip::around((id, 2usize), button, tip)
    };
    h_flex()
        .gap(px(6.))
        .child(step(
            "visual-undo",
            IconName::Undo2,
            t!("visual.undo").into_owned(),
            "cmd-z",
            can_undo,
            on(Visual::undo),
        ))
        .child(step(
            "visual-redo",
            IconName::Redo2,
            t!("visual.redo").into_owned(),
            "cmd-shift-z",
            can_redo,
            on(Visual::redo),
        ))
        .child(
            div()
                .relative()
                .child(off(
                    closes_by_press(
                        keeps_focus(small_button(
                            "visual-add-table",
                            Some(IconName::Plus),
                            t!("visual.add_table"),
                            Look::Plain,
                            behind,
                            cx,
                        )),
                        list.is_some(),
                        move |window, cx| {
                            closing.update(cx, |visual, cx| visual.toggle_add_table(window, cx));
                        },
                    )
                    .on_click(on(Visual::toggle_add_table)),
                    !can_edit,
                ))
                .children(list.map(|list| ui::menu::below(list, true))),
        )
        .child(off(
            keeps_focus(small_button(
                "visual-show-sql",
                Some(IconName::Code),
                t!("visual.show_sql"),
                Look::Plain,
                behind,
                cx,
            ))
            .aria_toggled(ui::toggle::toggled(sql_shown))
            .on_click(on(Visual::toggle_sql)),
            !ready,
        ))
        .child(off(
            keeps_focus(small_button(
                "visual-open-editor",
                Some(IconName::SquarePen),
                t!("visual.open_in_editor"),
                Look::Primary,
                behind,
                cx,
            ))
            .on_click(cx.listener(|this, _, window, cx| this.open_visual_in_editor(window, cx))),
            !ready,
        ))
}

/// Keys of a field of Data, before its editor sees them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKey {
    /// `↵`: the suggestion picked, else Data runs; a new line in the FILTER box.
    Enter,
    /// `⌘↵`: as `↵` in Data; the FILTER field reads.
    Run,
    /// `Tab`: the suggestion picked, else the other field.
    Tab,
    Suggestion(SuggestionKey),
}

/// The bar of Data: the WHERE field twice as wide as ORDER BY, the words inside them, the text
/// colored as in the editor; Open in SQL Editor at its end.
pub fn data_bar(
    tab: &Entity<QueryTab>,
    window: &Window,
    cx: &mut Context<MainWindow>,
) -> Option<AnyElement> {
    let tokens = tokens(cx);
    let table = tab.read(cx).table()?;
    let bad = table.problem.as_ref().and_then(|problem| {
        problem
            .at
            .as_ref()
            .map(|(field, _)| (*field, problem.text.clone()))
    });
    let expanded = table.expanded;
    let back = table
        .back
        .as_ref()
        .filter(|back| back.tab.upgrade().is_some())
        .map(|back| back.title.clone());
    let editors = [
        (FilterField::Where, 2., table.filter.editor.clone()),
        (FilterField::OrderBy, 1., table.order.editor.clone()),
    ];
    let fields = editors.map(|(which, grow, editor)| {
        let focused = editor.focus_handle(cx).contains_focused(window, cx);
        let open = expanded == Some(which);
        let cut = (!open && !focused)
            .then(|| cut_text(&editor, window, cx))
            .flatten();
        let problem = bad
            .as_ref()
            .filter(|(field, _)| *field == which)
            .map(|(_, text)| text.clone());
        field_box(
            FieldLook {
                which: BarField::Data(which),
                editor,
                grow,
                focused,
                problem,
                open,
                cut,
            },
            cx,
        )
    });
    let back = back.map(|title| back_button(title, cx));
    let open = ui::tooltip::around(
        "data-open-in-editor-tip",
        ui::button::square(
            "data-open-in-editor",
            IconName::SquarePen,
            t!("data.open_in_editor"),
            false,
            cx,
        )
        .on_click(cx.listener(|this, _, window, cx| this.open_data_in_editor(window, cx))),
        ui::tooltip::Tooltip::new("data-open-in-editor-tooltip", t!("data.open_in_editor")),
    );
    Some(
        h_flex()
            .id("data-bar")
            .test_support()
            .flex_none()
            .gap(px(8.))
            .px(px(8.))
            .py(px(6.))
            .min_w_0()
            .bg(color(tokens.panel))
            .border_b_1()
            .border_color(color(tokens.line))
            .children(back)
            .children(fields)
            .child(open)
            .into_any_element(),
    )
}

/// `← orders` at the start of a bar: to the tab a key was followed from.
pub(crate) fn back_button(title: SharedString, cx: &Context<MainWindow>) -> AnyElement {
    ui::tooltip::around(
        "data-back-tip",
        ui::button::regular(
            "data-back",
            Some(IconName::ArrowLeft),
            title.clone(),
            ui::button::Look::Plain,
            tokens(cx).panel,
            cx,
        )
        .flex_none()
        .on_click(cx.listener(|this, _, window, cx| this.go_back(window, cx))),
        ui::tooltip::Tooltip::new("data-back-tooltip", t!("follow.back_tip", tab = title))
            .keys("cmd-["),
    )
    .into_any_element()
}

/// A field of a bar over a grid: WHERE or ORDER BY of a table's Data, or FILTER of a collection,
/// of points or of documents, which is the same field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarField {
    Data(FilterField),
    Points,
    Documents,
}

impl BarField {
    fn id(self) -> &'static str {
        match self {
            Self::Data(FilterField::Where) => "data-where",
            Self::Data(FilterField::OrderBy) => "data-order",
            Self::Points => "points-filter",
            Self::Documents => "documents-filter",
        }
    }

    fn label(self) -> SharedString {
        match self {
            Self::Data(FilterField::Where) => t!("data.where").into(),
            Self::Data(FilterField::OrderBy) => t!("data.order_by").into(),
            Self::Points | Self::Documents => t!("point_filter.filter_word").into(),
        }
    }
}

/// What a field of a bar shows.
pub(crate) struct FieldLook {
    pub which: BarField,
    pub editor: Entity<EditorState>,
    pub grow: f32,
    pub focused: bool,
    /// What is wrong with its text: the field's border is red, and the open box says it too.
    pub problem: Option<SharedString>,
    /// Open as the box over the grid.
    pub open: bool,
    /// The whole text, when the field cuts it with `…`.
    pub cut: Option<SharedString>,
}

/// The whole text of a field when it is wider than the field, from the field's last layout.
pub(crate) fn cut_text(
    editor: &Entity<EditorState>,
    window: &Window,
    cx: &App,
) -> Option<SharedString> {
    let state = editor.read(cx);
    let width = state.text_bounds()?.size.width;
    let text = state.value();
    if text.is_empty() || text.contains(['\n', '\r']) || width <= px(0.) {
        return None;
    }
    let run = TextRun {
        len: text.len(),
        font: font(theme::code_font(cx)),
        color: Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped =
        window
            .text_system()
            .shape_line(text.clone(), px(theme::code_text_sm(cx)), &[run], None);
    (shaped.width > width).then_some(text)
}

/// The button at the end of a field: Expand on the field, Collapse on its box.
fn expand_button(which: BarField, open: bool, cx: &mut Context<MainWindow>) -> AnyElement {
    let tokens = tokens(cx);
    let (fg, hover, pressed) = (
        color(tokens.fg),
        color(tokens.hover),
        color(tokens.sel_strong),
    );
    let (icon, label) = if open {
        (IconName::ChevronsDownUp, t!("data.collapse"))
    } else {
        (IconName::ChevronsUpDown, t!("data.expand"))
    };
    let id = format!(
        "{}-{}",
        which.id(),
        if open { "collapse" } else { "expand" }
    );
    let button = ui::button::keeps_focus(
        gpui_kit::base::Button::new(SharedString::from(id.clone()))
            .accessibility_label(label.clone())
            .size(px(20.))
            .flex_none()
            .justify_center()
            .text_color(color(tokens.fg2))
            .hover(move |style| style.bg(hover).text_color(fg))
            .active(move |style| style.bg(pressed).text_color(fg))
            .child(Icon::new(icon).size(px(ICON_SM)).flex_none()),
    )
    .on_click(
        cx.listener(move |this, _, window, cx| this.set_field_open(which, !open, true, window, cx)),
    );
    ui::tooltip::around(
        SharedString::from(format!("{id}-tip")),
        button,
        ui::tooltip::Tooltip::new(SharedString::from(format!("{id}-tooltip")), label)
            .keys("alt-enter"),
    )
    .into_any_element()
}

pub(crate) fn field_editor(editor: &Entity<EditorState>, line: f32, cx: &App) -> Editor {
    Editor::new(editor)
        .appearance(false)
        .gutter_style(GutterStyle::default().with_gap(px(0.)))
        .with_size(Size::XSmall)
        .flex_1()
        .min_w_0()
        .font_family(theme::code_font(cx))
        .text_size(px(theme::code_text_sm(cx)))
        .line_height(px(line))
}

/// A field of Data on one line, or open as a box over the grid from the field's top, as wide as the
/// field. The box floats: the bar and the grid keep their places.
pub(crate) fn field_box(look: FieldLook, cx: &mut Context<MainWindow>) -> AnyElement {
    let FieldLook {
        which,
        editor,
        grow,
        focused,
        problem,
        open,
        cut,
    } = look;
    let tokens = tokens(cx);
    let bad = problem.is_some();
    let border = color(match (bad, focused) {
        (true, _) => tokens.err,
        (false, true) => tokens.accent,
        (false, false) => tokens.edge,
    });
    let (id, label) = (which.id(), which.label());
    let word = |height: f32| {
        div()
            .flex_none()
            .h(px(height))
            .flex()
            .items_center()
            .text_size(px(TEXT_XS))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(color(tokens.fg2))
            .child(label.clone())
    };
    let mut text = h_flex()
        .id(SharedString::from(format!("{id}-text")))
        .test_support()
        .relative()
        .flex_1()
        .min_w_0()
        .h_full()
        .gap(px(2.))
        .child(word(26.));
    if open {
        text = text.child(div().flex_1());
    } else {
        text = text.child(field_editor(&editor, 26., cx).h(px(26.)));
    }
    if let Some(whole) = cut {
        text = text
            .child(
                div()
                    .id(SharedString::from(format!("{id}-cut")))
                    .test_support()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .flex()
                    .items_center()
                    .pl(px(2.))
                    .bg(color(tokens.bg))
                    .font_family(theme::code_font(cx))
                    .text_size(px(theme::code_text_sm(cx)))
                    .text_color(color(tokens.fg))
                    .child("…"),
            )
            .tooltip(
                ui::tooltip::Tooltip::new(SharedString::from(format!("{id}-whole")), whole)
                    .code()
                    .max_width(CUT_TIP_WIDTH)
                    .build(),
            );
    }
    let mut field = h_flex()
        .id(id)
        .key_context(FIELD_CONTEXT)
        .test_support()
        .aria_label(label.clone())
        .relative()
        .h(px(28.))
        .min_w_0()
        .pl(px(8.))
        .pr(px(3.))
        .gap(px(2.))
        .bg(color(tokens.bg))
        .border_1()
        .border_color(border)
        .child(text);
    if open {
        let rows = box_rows(editor.read(cx).display_map().wrap_row_count());
        let height = rows as f32 * BOX_LINE;
        let error = problem.map(|text| {
            h_flex()
                .id(SharedString::from(format!("{id}-box-problem")))
                .test_support()
                .aria_label(text.clone())
                .items_start()
                .gap(px(6.))
                .mt(px(4.))
                .px(px(8.))
                .pt(px(4.))
                .pb(px(5.))
                .border_t_1()
                .border_color(color(tokens.line))
                .bg(color(tokens.panel))
                .text_size(px(TEXT_SM))
                .line_height(relative(1.45))
                .text_color(color(tokens.err))
                .child(
                    Icon::new(IconName::CircleX)
                        .size(px(ICON_SM))
                        .flex_none()
                        .mt(px(2.)),
                )
                .child(div().flex_1().min_w_0().child(text))
        });
        let foot = error.is_some();
        let panel = v_flex()
            .id(SharedString::from(format!("{id}-box")))
            .test_support()
            .occlude()
            .w_full()
            .bg(color(tokens.bg))
            .border_1()
            .border_color(border)
            .pt(px(3.))
            .when(!foot, |panel| panel.pb(px(3.)))
            .child(
                h_flex()
                    .items_start()
                    .pl(px(8.))
                    .pr(px(3.))
                    .gap(px(2.))
                    .child(word(BOX_LINE))
                    .child(field_editor(&editor, BOX_LINE, cx).h(px(height)))
                    .child(expand_button(which, true, cx)),
            )
            .children(error)
            .on_mouse_down_out(
                cx.listener(move |this, _, window, cx| this.field_box_out(which, window, cx)),
            );
        field = field.child(
            div()
                .absolute()
                .top(px(-1.))
                .left(px(-1.))
                .right(px(-1.))
                .child(deferred(panel)),
        );
    } else {
        field = field.child(expand_button(which, false, cx));
    }
    let mut field = field
        .capture_action(cx.listener(move |this, action: &Enter, window, cx| {
            let key = if action.secondary {
                FieldKey::Run
            } else {
                FieldKey::Enter
            };
            this.field_key(which, key, window, cx)
        }))
        .capture_action(cx.listener(move |this, _: &IndentInline, window, cx| {
            this.field_key(which, FieldKey::Tab, window, cx)
        }))
        .capture_action(cx.listener(move |this, _: &Escape, window, cx| {
            this.field_key(
                which,
                FieldKey::Suggestion(SuggestionKey::Close),
                window,
                cx,
            )
        }))
        .capture_action(cx.listener(move |this, _: &MoveUp, window, cx| {
            this.field_key(
                which,
                FieldKey::Suggestion(SuggestionKey::Step(-1)),
                window,
                cx,
            )
        }))
        .capture_action(cx.listener(move |this, _: &MoveDown, window, cx| {
            this.field_key(
                which,
                FieldKey::Suggestion(SuggestionKey::Step(1)),
                window,
                cx,
            )
        }))
        .capture_action(cx.listener(move |this, _: &MovePageUp, window, cx| {
            this.field_key(
                which,
                FieldKey::Suggestion(SuggestionKey::Step(-PAGE)),
                window,
                cx,
            )
        }))
        .capture_action(cx.listener(move |this, _: &MovePageDown, window, cx| {
            this.field_key(
                which,
                FieldKey::Suggestion(SuggestionKey::Step(PAGE)),
                window,
                cx,
            )
        }))
        .capture_action(
            cx.listener(move |this, _: &Paste, window, cx| this.field_paste(which, window, cx)),
        )
        .on_action(cx.listener(move |this, _: &ExpandField, window, cx| {
            this.set_field_open(which, !open, true, window, cx)
        }));
    let style = field.style();
    style.flex_grow = Some(grow);
    style.flex_shrink = Some(1.);
    style.flex_basis = Some(relative(0.).into());
    field.into_any_element()
}

/// The line under the bar: text the app did not send, or what the server said of it.
pub fn problem_line(tab: &Entity<QueryTab>, cx: &mut Context<MainWindow>) -> Option<AnyElement> {
    let tokens = tokens(cx);
    let problem = tab.read(cx).table()?.problem.clone()?;
    let open = problem.open_in_editor.then(|| {
        ui::button::small_button(
            "data-problem-open",
            Some(IconName::SquarePen),
            t!("data.open_in_editor"),
            ui::button::Look::Plain,
            tokens.bg,
            cx,
        )
        .flex_none()
        .ml_auto()
        .on_click(cx.listener(|this, _, window, cx| this.open_data_in_editor(window, cx)))
    });
    Some(
        h_flex()
            .id("data-problem")
            .test_support()
            .aria_label(problem.text.clone())
            .flex_none()
            .items_start()
            .gap(px(8.))
            .relative()
            .pl(px(12.))
            .pr(px(10.))
            .pt(px(6.))
            .pb(px(7.))
            .bg(color(tokens.bg))
            .border_b_1()
            .border_color(color(tokens.line))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(3.))
                    .bg(color(tokens.err)),
            )
            .child(
                Icon::new(IconName::CircleX)
                    .size(px(ICON))
                    .flex_none()
                    .mt(px(1.))
                    .text_color(color(tokens.err)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(TEXT))
                    .text_color(color(tokens.fg))
                    .child(problem.text),
            )
            .children(open)
            .into_any_element(),
    )
}

/// A table tab not loaded yet: what Load does, and the button.
pub fn load_area(
    tab: &Entity<QueryTab>,
    name: Option<&str>,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let relation = tab
        .read(cx)
        .table_relation()
        .map(|(ns, rel, _)| format!("{ns}.{rel}"))
        .unwrap_or_default();
    let Some(name) = name else {
        return ui::empty::empty("table-load", t!("table.no_connection"), None, cx)
            .into_any_element();
    };
    load(("table-load", "table-load-button"), &relation, name, cx)
}

/// `relation` is not loaded, and Load, which connects to `name`.
pub fn load(
    (id, button): (&'static str, &'static str),
    relation: &str,
    name: &str,
    cx: &Context<MainWindow>,
) -> AnyElement {
    let tokens = tokens(cx);
    ui::empty::empty(
        id,
        t!("table.not_loaded", relation = relation),
        Some(t!("table.load_hint", name = name).into()),
        cx,
    )
    .child(
        ui::button::regular(
            button,
            Some(IconName::Play),
            t!("table.load"),
            ui::button::Look::Primary,
            tokens.bg,
            cx,
        )
        .on_click(cx.listener(|this, _, window, cx| this.load_table(window, cx)))
        .child(
            div()
                .ml(px(6.))
                .text_size(px(TEXT_SM))
                .opacity(0.8)
                .child(crate::shortcuts::label("cmd-enter")),
        ),
    )
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use qd_core::DbKind;

    use super::{box_rows, one_line, select_sql, title};

    #[test]
    fn data_selects_the_whole_table_quoted_for_its_database() {
        assert_eq!(
            select_sql("public", "orders", DbKind::Postgres),
            "select * from \"public\".\"orders\""
        );
        assert_eq!(
            select_sql("sales", "Odd Name", DbKind::Postgres),
            "select * from \"sales\".\"Odd Name\""
        );
        assert_eq!(
            select_sql("shop", "order items", DbKind::MySql),
            "select * from `shop`.`order items`"
        );
        assert_eq!(
            select_sql("dbo", "Order]s", DbKind::SqlServer),
            "select * from [dbo].[Order]]s]"
        );
        assert_eq!(
            select_sql("main", "orders", DbKind::Sqlite),
            "select * from \"main\".\"orders\""
        );
    }

    #[test]
    fn a_field_is_one_line() {
        assert!(matches!(one_line("status = 'new'"), Cow::Borrowed(_)));
        assert_eq!(one_line("a\nb"), "a b");
        assert_eq!(one_line("a\r\nb\rc\n"), "a b c ");
        assert_eq!(one_line("a\n\nb"), "a  b");
        assert_eq!(one_line(""), "");
    }

    #[test]
    fn the_box_holds_six_to_ten_rows() {
        assert_eq!(box_rows(0), 6);
        assert_eq!(box_rows(1), 6);
        assert_eq!(box_rows(6), 6);
        assert_eq!(box_rows(8), 8);
        assert_eq!(box_rows(10), 10);
        assert_eq!(box_rows(400), 10);
    }

    #[test]
    fn a_title_names_its_schema_only_beside_a_twin() {
        assert_eq!(title("sales", "orders", false), "orders");
        assert_eq!(title("sales", "orders", true), "orders · sales");
    }
}
