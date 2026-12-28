//! The History dialog: search the statements run in the app, filter them by connection and time,
//! read one whole, and open it again in a new draft. A read of a collection opens its tab instead.
//! The store is read on the background executor.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Datelike as _, Local};
use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::{
    DeleteToBeginningOfLine, Editor, EditorState, InputEvent, InputState, MoveDown, MoveUp,
    TextDecoration, TextDecorationCollection,
};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_engine::DocumentTexts;
use qd_store::{
    ConnectionId, Entry, EntryId, EntryKind, HISTORY_PAGE, HistoryConnection, HistoryQuery,
    HistoryStore, Omitted, PointsRead, SavedConnection, Status,
};
use rust_i18n::t;

use crate::bridge::EngineBridge;
use crate::connection_dialog::Kind;
use crate::dialog::{self, Confirm, Dismiss};
use crate::highlight;
use crate::history::History;
use crate::json_layout;
use crate::result;
use crate::theme::{ICON, ICON_SM, TEXT, TEXT_SM, color, tokens};
use crate::ui::Tone;
use crate::ui::button::Look;
use crate::ui::menu::{MenuItem, MenuState};
use crate::ui::{self, Size};
use crate::watchdog;

mod documents;

actions!(history, [DeleteEntry]);

/// Beside `dialog::CONTEXT`: the keys of the list.
pub const CONTEXT: &str = "QdHistory";
const KEYS: &str = "QdDialog QdHistory QdList";

/// Searching waits this long after the last key.
const SEARCH_AFTER: Duration = Duration::from_millis(150);
/// The next page loads when the list shows a row this close to the end.
const LOAD_AHEAD: usize = 20;
/// The list shows only the start of a statement.
const PREVIEW_CHARS: usize = 400;
const LIST_WIDTH: f32 = 390.;
const BODY_HEIGHT: f32 = 420.;
/// What the SQL keeps under an error; the pane scrolls when it has no room for both.
const SQL_UNDER_ERROR: f32 = 96.;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Period {
    #[default]
    Any,
    Today,
    Week,
    Month,
}

impl Period {
    const ALL: [Period; 4] = [Period::Any, Period::Today, Period::Week, Period::Month];

    fn name(self) -> SharedString {
        match self {
            Self::Any => t!("history.any_time"),
            Self::Today => t!("history.today"),
            Self::Week => t!("history.last_7_days"),
            Self::Month => t!("history.last_30_days"),
        }
        .into()
    }

    fn since(self) -> Option<SystemTime> {
        let day = Duration::from_secs(24 * 60 * 60);
        match self {
            Self::Any => None,
            Self::Today => Local::now()
                .date_naive()
                .and_hms_opt(0, 0, 0)
                .and_then(|midnight| midnight.and_local_timezone(Local).earliest())
                .map(SystemTime::from),
            Self::Week => SystemTime::now().checked_sub(day * 7),
            Self::Month => SystemTime::now().checked_sub(day * 30),
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Any => "period-any",
            Self::Today => "period-today",
            Self::Week => "period-week",
            Self::Month => "period-month",
        }
    }
}

/// Kept by the window between two openings, while the app runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Filters {
    pub connection: Option<ConnectionId>,
    pub period: Period,
    /// Statements, imports, table copies or reads of collections; none for all.
    pub kinds: &'static [EntryKind],
}

/// The third filter, in its menu's order.
const KINDS: [(&[EntryKind], &str); 5] = [
    (&[], "kind-all"),
    (&[EntryKind::Statement], "kind-statements"),
    (&[EntryKind::Import], "kind-imports"),
    (&[EntryKind::Copy], "kind-copies"),
    (
        &[
            EntryKind::Points,
            EntryKind::Documents,
            EntryKind::DocumentsWrite,
        ],
        "kind-collections",
    ),
];

fn kind_label(kinds: &[EntryKind]) -> SharedString {
    match kinds.first() {
        None => t!("history.all_entries"),
        Some(EntryKind::Statement) => t!("history.statements"),
        Some(EntryKind::Import) => t!("history.imports"),
        Some(EntryKind::Copy) => t!("history.copies"),
        Some(EntryKind::Points | EntryKind::Documents | EntryKind::DocumentsWrite) => {
            t!("history.collections")
        }
    }
    .into()
}

pub enum HistoryEvent {
    Open(Entry),
    Insert(String),
    /// Copy put the text of the entry on the clipboard: what a toast says of it.
    Copied(SharedString),
    Closed,
}

#[derive(Clone, PartialEq, Eq)]
enum Row {
    Day(SharedString),
    Entry(EntryId),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Menu {
    Connections,
    Period,
    Kind,
}

/// Asked before Clear History.
struct Clearing {
    connection: Option<ConnectionId>,
    name: String,
    count: u64,
}

pub struct HistoryDialog {
    store: Result<Arc<HistoryStore>, String>,
    saved: Vec<SavedConnection>,
    /// Connections with entries that are no longer saved.
    deleted: Vec<HistoryConnection>,
    filters: Filters,
    search: Entity<InputState>,
    /// What the search field holds.
    text: String,
    /// The search text of what the list shows.
    searched: String,
    entries: Vec<Entry>,
    /// Those of the reads of documents, as they are drawn: the stages of each are read for it.
    lines: HashMap<EntryId, Line>,
    rows: Vec<Row>,
    list: ListState,
    pane_scroll: ScrollHandle,
    selected: Option<EntryId>,
    /// The last page was full: there may be more.
    more: bool,
    loading: bool,
    /// A new search makes pages of the one before it useless.
    generation: u64,
    message: Option<SharedString>,
    menu: Option<(Menu, Entity<MenuState>)>,
    /// The question before Clear History, and its Cancel, which has the focus when it opens.
    clear_focus: FocusHandle,
    cancel_focus: FocusHandle,
    viewer: Entity<EditorState>,
    viewer_language: &'static str,
    marks: Option<TextDecorationCollection>,
    /// What the viewer shows: an entry and the search text marked in it.
    shown: Option<(Option<EntryId>, String)>,
    clearing: Option<Clearing>,
    /// A query tab is open for Insert at Cursor.
    can_insert: bool,
    focus: FocusHandle,
    search_work: Option<Task<()>>,
    page_work: Option<Task<()>>,
    connections_work: Option<Task<()>>,
    store_work: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<HistoryEvent> for HistoryDialog {}

impl HistoryDialog {
    pub fn new(
        saved: Vec<SavedConnection>,
        filters: Filters,
        can_insert: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let store = match cx.try_global::<History>() {
            Some(history) => history.store(),
            None => Err("history.sqlite is not open".to_owned()),
        };
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t!("history.search")));
        search.update(cx, |search, cx| search.focus(window, cx));
        let viewer_language = highlight::language(highlight::NO_CONNECTION);
        let viewer = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .line_number(false)
                .language(viewer_language);
            editor.set_highlighter_factory(highlight::factory(), cx);
            editor
        });
        let list = ListState::new(0, ListAlignment::Top, px(200.));
        let weak = cx.entity().downgrade();
        list.set_scroll_handler(move |event: &ListScrollEvent, _, cx| {
            let end = event.visible_range.end;
            let _ = weak.update(cx, |this, cx| this.scrolled(end, cx));
        });
        let subscriptions = vec![
            cx.subscribe(&search, |this, search, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.text = search.read(cx).value().to_string();
                    this.search_soon(cx);
                }
            }),
        ];
        let mut dialog = Self {
            store,
            saved,
            deleted: Vec::new(),
            filters,
            search,
            text: String::new(),
            searched: String::new(),
            entries: Vec::new(),
            lines: HashMap::new(),
            rows: Vec::new(),
            list,
            selected: None,
            more: false,
            loading: false,
            generation: 0,
            message: None,
            menu: None,
            pane_scroll: ScrollHandle::new(),
            clear_focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
            viewer,
            viewer_language,
            marks: None,
            shown: None,
            clearing: None,
            can_insert,
            focus: cx.focus_handle(),
            search_work: None,
            page_work: None,
            connections_work: None,
            store_work: None,
            _subscriptions: subscriptions,
        };
        dialog.read_connections(cx);
        dialog.search(cx);
        dialog
    }

    pub fn filters(&self) -> Filters {
        self.filters
    }

    fn selected_entry(&self) -> Option<&Entry> {
        let id = self.selected?;
        self.entries.iter().find(|entry| entry.id == id)
    }

    fn saved(&self, id: ConnectionId) -> Option<&SavedConnection> {
        self.saved.iter().find(|saved| saved.id == id)
    }

    fn connection_name(&self, id: ConnectionId) -> Option<String> {
        self.saved(id).map(|saved| saved.name.clone()).or_else(|| {
            self.deleted
                .iter()
                .find(|connection| connection.id == id)
                .map(|connection| connection.name.clone())
        })
    }

    /// Saved connections first, then deleted ones that still have entries.
    fn read_connections(&mut self, cx: &mut Context<Self>) {
        let Ok(store) = self.store.clone() else {
            return;
        };
        let reading = cx
            .background_executor()
            .spawn(async move { store.connections() });
        self.connections_work = Some(cx.spawn(async move |this, cx| {
            let connections = reading.await;
            let _ = this.update(cx, |this, cx| {
                match connections {
                    Ok(connections) => {
                        this.deleted = connections
                            .into_iter()
                            .filter(|connection| this.saved(connection.id).is_none())
                            .collect();
                    }
                    Err(error) => {
                        tracing::error!("cannot read the connections of the history: {error}");
                    }
                }
                cx.notify();
            });
        }));
    }

    fn query(&self) -> HistoryQuery {
        HistoryQuery {
            text: self.text.clone(),
            connection: self.filters.connection,
            since: self.filters.period.since(),
            kinds: self.filters.kinds.to_vec(),
            after: None,
            limit: HISTORY_PAGE,
        }
    }

    fn search_soon(&mut self, cx: &mut Context<Self>) {
        self.search_work = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_AFTER).await;
            let _ = this.update(cx, |this, cx| this.search(cx));
        }));
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let Ok(store) = self.store.clone() else {
            return;
        };
        self.generation += 1;
        self.page_work = None;
        let generation = self.generation;
        let query = self.query();
        let text = query.text.clone();
        self.loading = true;
        let found = cx
            .background_executor()
            .spawn(async move { store.search(&query) });
        self.search_work = Some(cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                this.found(generation, Some(text), found, cx);
            });
        }));
        cx.notify();
    }

    fn scrolled(&mut self, visible_end: usize, cx: &mut Context<Self>) {
        if visible_end + LOAD_AHEAD >= self.rows.len() {
            self.load_more(cx);
        }
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        let Ok(store) = self.store.clone() else {
            return;
        };
        if !self.more || self.loading {
            return;
        }
        let mut query = self.query();
        query.text = self.searched.clone();
        query.after = self.entries.last().map(Entry::cursor);
        let generation = self.generation;
        self.loading = true;
        let found = cx
            .background_executor()
            .spawn(async move { store.search(&query) });
        self.page_work = Some(cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| this.found(generation, None, found, cx));
        }));
    }

    /// `text` is `Some` for a new search, `None` for its next page.
    fn found(
        &mut self,
        generation: u64,
        text: Option<String>,
        found: Result<Vec<Entry>, qd_store::StoreError>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            return;
        }
        self.loading = false;
        match found {
            Ok(entries) => {
                self.more = entries.len() == HISTORY_PAGE;
                self.message = None;
                match text {
                    Some(text) => {
                        self.searched = text;
                        self.entries = entries;
                        self.set_rows(true);
                        let first = self.entries.first().map(|entry| entry.id);
                        self.select(first, cx);
                    }
                    None => {
                        self.entries.extend(entries);
                        self.set_rows(false);
                    }
                }
            }
            Err(error) => {
                tracing::error!("cannot search the history: {error}");
                self.message = Some(t!("history.read_failed", reason = error).into());
            }
        }
        cx.notify();
    }

    /// Day headers between the entries, newest first.
    fn set_rows(&mut self, fresh: bool) {
        let mut rows = Vec::with_capacity(self.entries.len() + 8);
        let mut day = None;
        for entry in &self.entries {
            let label = day_label(entry.started_at);
            if day.as_ref() != Some(&label) {
                rows.push(Row::Day(label.to_uppercase().into()));
                day = Some(label);
            }
            rows.push(Row::Entry(entry.id));
        }
        if fresh {
            self.list.reset(rows.len());
        } else {
            let old = &self.rows;
            let same_start = old.iter().zip(&rows).take_while(|(a, b)| a == b).count();
            let same_end = old[same_start..]
                .iter()
                .rev()
                .zip(rows[same_start..].iter().rev())
                .take_while(|(a, b)| a == b)
                .count();
            self.list.splice(
                same_start..old.len() - same_end,
                rows.len() - same_start - same_end,
            );
        }
        self.rows = rows;
    }

    fn select(&mut self, id: Option<EntryId>, cx: &mut Context<Self>) {
        if self.selected != id {
            self.pane_scroll.set_offset(Point::default());
        }
        self.selected = id;
        if let Some(row) = id.and_then(|id| self.rows.iter().position(|row| *row == Row::Entry(id)))
        {
            self.list.scroll_to_reveal_item(row);
        }
        cx.notify();
    }

    /// The viewer follows the selected entry and the searched text; it needs the window.
    fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let showing = (self.selected, self.searched.clone());
        if self.shown.as_ref() == Some(&showing) {
            return;
        }
        self.shown = Some(showing);
        let entry = self.selected_entry();
        let text = entry.and_then(|entry| text_of(entry, cx));
        let text = text.unwrap_or_default();
        let language = entry.map_or(self.viewer_language, |entry| match entry.kind {
            EntryKind::Points => highlight::JSON,
            EntryKind::Documents | EntryKind::DocumentsWrite => highlight::DOCUMENT,
            _ => highlight::language(entry.db_kind.sql().unwrap_or(highlight::NO_CONNECTION)),
        });
        let mark = HighlightStyle {
            background_color: Some(color(tokens(cx).sel_strong)),
            ..Default::default()
        };
        let decorations: Vec<_> = matches(&text, &self.searched)
            .into_iter()
            .map(|range| TextDecoration::new(range, mark))
            .collect();
        let changed = language != self.viewer_language;
        self.viewer_language = language;
        self.viewer.update(cx, |editor, cx| {
            if changed {
                editor.set_highlighter(language, cx);
            }
            editor.set_value(text, window, cx);
        });
        // A collection updates the editor itself, so not from inside its update.
        match &self.marks {
            Some(marks) => marks.set(decorations, cx),
            None => {
                let marks = self.viewer.update(cx, |editor, cx| {
                    editor.create_decorations_collection(decorations, cx)
                });
                self.marks = Some(marks);
            }
        }
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        if self.entries.is_empty() {
            return;
        }
        let at = self
            .selected
            .and_then(|id| self.entries.iter().position(|entry| entry.id == id));
        let next = match at {
            Some(at) => at.saturating_add_signed(by).min(self.entries.len() - 1),
            None if by == isize::MAX => self.entries.len() - 1,
            None => 0,
        };
        let id = self.entries[next].id;
        self.select(Some(id), cx);
        if next + LOAD_AHEAD >= self.entries.len() {
            self.load_more(cx);
        }
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        if let Some(entry) = self.selected_entry().filter(|entry| self.can_open(entry)) {
            cx.emit(HistoryEvent::Open(entry.clone()));
        }
    }

    /// A collection opens on its connection only: without one, no tab can show it.
    fn can_open(&self, entry: &Entry) -> bool {
        let read = match entry.kind {
            EntryKind::Points => points_of(entry).is_some(),
            EntryKind::Documents => documents::read_of(entry).is_some(),
            // No tab takes a command that changes documents.
            EntryKind::DocumentsWrite => return false,
            _ => return entry.sql.is_some(),
        };
        read && self.saved(entry.connection_id).is_some()
    }

    fn insert(&mut self, cx: &mut Context<Self>) {
        if !self.can_insert {
            return;
        }
        let entry = self.selected_entry();
        if let Some(sql) = entry.filter(|entry| is_sql(entry))
            && let Some(sql) = sql.sql.clone()
        {
            cx.emit(HistoryEvent::Insert(sql));
        }
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(entry) = self.selected_entry()
            && let Some(text) = text_of(entry, cx)
        {
            let copied = match entry.kind {
                EntryKind::Points => t!("toast.copied_json"),
                EntryKind::Documents if is_pipeline(entry) => t!("toast.copied_pipeline"),
                EntryKind::Documents => t!("toast.copied_filter"),
                _ => t!("toast.copied_statement"),
            };
            let copied = copied.into();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            cx.emit(HistoryEvent::Copied(copied));
        }
    }

    /// No question asked; the next entry is selected.
    fn delete(&mut self, cx: &mut Context<Self>) {
        let (Ok(store), Some(id)) = (self.store.clone(), self.selected) else {
            return;
        };
        let deleting = cx
            .background_executor()
            .spawn(async move { store.delete(id) });
        self.store_work = Some(cx.spawn(async move |this, cx| {
            let deleted = deleting.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = deleted {
                    tracing::error!("cannot delete an entry of the history: {error}");
                    this.message = Some(t!("history.delete_failed", reason = error).into());
                    cx.notify();
                    return;
                }
                let Some(at) = this.entries.iter().position(|entry| entry.id == id) else {
                    return;
                };
                this.entries.remove(at);
                this.set_rows(false);
                if this.selected == Some(id) {
                    let next = this
                        .entries
                        .get(at)
                        .or_else(|| this.entries.last())
                        .map(|entry| entry.id);
                    this.select(next, cx);
                }
                cx.notify();
            });
        }));
    }

    /// By the connection filter, never by the search or the time.
    fn ask_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(store) = self.store.clone() else {
            return;
        };
        let connection = self.filters.connection;
        let name = connection
            .and_then(|id| self.connection_name(id))
            .unwrap_or_default();
        let counting = cx
            .background_executor()
            .spawn(async move { store.count(connection) });
        self.close_menu(window, cx);
        self.store_work = Some(cx.spawn_in(window, async move |this, cx| {
            let count = counting.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match count {
                    Ok(count) => {
                        this.clearing = Some(Clearing {
                            connection,
                            name,
                            count,
                        });
                        window.focus(&this.cancel_focus, cx);
                    }
                    Err(error) => {
                        this.message = Some(t!("history.clear_failed", reason = error).into());
                    }
                }
                cx.notify();
            });
        }));
    }

    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Ok(store), Some(clearing)) = (self.store.clone(), self.clearing.take()) else {
            return;
        };
        window.focus(&self.focus, cx);
        let connection = clearing.connection;
        let clearing = cx
            .background_executor()
            .spawn(async move { store.clear(connection) });
        self.store_work = Some(cx.spawn(async move |this, cx| {
            let cleared = clearing.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = cleared {
                    tracing::error!("cannot clear the history: {error}");
                    this.message = Some(t!("history.clear_failed", reason = error).into());
                }
                // A deleted connection leaves the filter with its last entry.
                if let Some(id) = connection
                    && this.saved(id).is_none()
                {
                    this.filters.connection = None;
                }
                this.read_connections(cx);
                this.search(cx);
            });
        }));
        cx.notify();
    }

    fn set_filters(&mut self, filters: Filters, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        window.focus(&self.focus, cx);
        if filters != self.filters {
            self.filters = filters;
            self.search(cx);
        }
        cx.notify();
    }

    fn open_menu(&mut self, menu: Menu, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.menu.as_ref().map(|(open, _)| *open);
        self.close_menu(window, cx);
        if open == Some(menu) {
            return;
        }
        let (len, checked) = match menu {
            Menu::Connections => {
                let current = self.filters.connection;
                let ids = self
                    .saved
                    .iter()
                    .map(|saved| saved.id)
                    .chain(self.deleted.iter().map(|connection| connection.id));
                let checked = match current {
                    None => Some(0),
                    Some(id) => ids.clone().position(|other| other == id).map(|ix| ix + 1),
                };
                (1 + ids.count(), checked)
            }
            Menu::Period => (
                Period::ALL.len(),
                Period::ALL
                    .iter()
                    .position(|period| *period == self.filters.period),
            ),
            Menu::Kind => (
                KINDS.len(),
                KINDS
                    .iter()
                    .position(|(kinds, _)| *kinds == self.filters.kinds),
            ),
        };
        self.menu = Some((menu, ui::menu::open(len, checked, window, cx)));
        cx.notify();
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, state)) = self.menu.take() {
            ui::menu::restore_focus(&state, window, cx);
            cx.notify();
        }
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            self.close_menu(window, cx);
        } else if self.clearing.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        } else {
            cx.emit(HistoryEvent::Closed);
        }
    }

    /// `Enter`: Open in New Tab; Cancel while Clear History asks.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.clearing.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        } else if self.menu.is_some() {
            self.close_menu(window, cx);
        } else {
            self.open(cx);
        }
    }

    fn connection_label(&self, connection: Option<ConnectionId>) -> SharedString {
        match connection {
            None => t!("history.all_connections").into(),
            Some(id) => self
                .connection_name(id)
                .unwrap_or_else(|| t!("history.all_connections").into())
                .into(),
        }
    }

    /// The empty list: nothing yet, or nothing that matches the filters; the spinner while the
    /// first page loads.
    fn empty(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Err(reason) = &self.store {
            let text: SharedString = t!("history.not_available", reason = reason).into();
            return ui::empty::empty("history-empty", text, None, cx).into_any_element();
        }
        if self.loading {
            return ui::empty::waiting("history-loading", t!("history.loading"), cx)
                .into_any_element();
        }
        let filtered = !self.searched.is_empty() || self.filters != Filters::default();
        if !filtered {
            return ui::empty::empty(
                "history-empty",
                t!("history.empty"),
                Some(t!("history.empty_hint").into()),
                cx,
            )
            .into_any_element();
        }
        let searched = !self.searched.is_empty();
        let mut text = match (self.filters.kinds.first(), searched) {
            (Some(EntryKind::Import), false) => t!("history.no_imports").to_string(),
            (Some(EntryKind::Import), true) => {
                t!("history.no_imports_text", text = self.searched).to_string()
            }
            (Some(EntryKind::Copy), false) => t!("history.no_copies").to_string(),
            (Some(EntryKind::Copy), true) => {
                t!("history.no_copies_text", text = self.searched).to_string()
            }
            (Some(EntryKind::Points), false) => t!("history.no_collections").to_string(),
            (Some(EntryKind::Points), true) => {
                t!("history.no_collections_text", text = self.searched).to_string()
            }
            (_, false) => t!("history.no_match").to_string(),
            (_, true) => t!("history.no_match_text", text = self.searched).to_string(),
        };
        if let Some(id) = self.filters.connection {
            text.push_str(&t!(
                "history.on_name",
                name = self.connection_label(Some(id))
            ));
        }
        text.push_str(&match self.filters.period {
            Period::Any => String::new(),
            Period::Today => t!("history.in_today").into(),
            Period::Week => t!("history.in_7_days").into(),
            Period::Month => t!("history.in_30_days").into(),
        });
        text.push('.');
        let behind = tokens(cx).bg;
        ui::empty::empty("history-empty", text, None, cx)
            .when(self.filters.period != Period::Any, |area| {
                area.child(
                    ui::button::small_button(
                        "search-any-time",
                        None,
                        t!("history.search_any_time"),
                        Look::Plain,
                        behind,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        let filters = Filters {
                            period: Period::Any,
                            ..this.filters
                        };
                        this.set_filters(filters, window, cx)
                    })),
                )
            })
            .into_any_element()
    }

    fn render_row(&mut self, ix: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let Some(row) = self.rows.get(ix) else {
            return div().into_any_element();
        };
        let id = match row {
            Row::Day(label) => {
                return ui::list::group(("history-day", ix), label.clone(), cx)
                    .w_full()
                    .into_any_element();
            }
            Row::Entry(id) => *id,
        };
        let Some((at, entry)) = self
            .entries
            .iter()
            .enumerate()
            .find(|(_, entry)| entry.id == id)
        else {
            return div().into_any_element();
        };
        let line = (entry.kind == EntryKind::Documents).then(|| {
            let line = self.lines.entry(id);
            line.or_insert_with(|| Line::of(entry, cx)).clone()
        });
        let selected = self.selected == Some(id);
        let saved = self.saved(entry.connection_id);
        let name: SharedString = saved
            .map_or(entry.connection_name.clone(), |saved| saved.name.clone())
            .into();
        let (outcome, tone) = outcome(entry);
        let outcome_color = color(match tone {
            Tone::Ok => tokens.ok,
            Tone::Err => tokens.err,
            Tone::Warn => tokens.warn,
            Tone::Info => tokens.fg2,
        });
        let time: SharedString = local(entry.started_at).format("%H:%M").to_string().into();
        let start = match &line {
            Some(line) => line.text.clone(),
            None => start_of(entry),
        };
        let snippet = match start.clone() {
            Some(text) => {
                let mark = HighlightStyle {
                    background_color: Some(color(tokens.sel_strong)),
                    ..Default::default()
                };
                let highlights: Vec<_> = matches(&text, &self.searched)
                    .into_iter()
                    .map(|range| (range, mark))
                    .collect();
                div()
                    .mt(px(3.))
                    .font_family(crate::theme::code_font(cx))
                    .text_size(px(crate::theme::code_text_sm(cx)))
                    .line_height(relative(1.45))
                    .text_color(color(tokens.fg))
                    .text_ellipsis()
                    .line_clamp(2)
                    .child(StyledText::new(text).with_highlights(highlights))
                    .into_any_element()
            }
            None => {
                let (icon, text) = omitted(entry);
                h_flex()
                    .mt(px(3.))
                    .gap(px(6.))
                    .text_size(px(TEXT_SM))
                    .italic()
                    .text_color(color(tokens.fg2))
                    .child(Icon::new(icon).size(px(ICON_SM)).flex_none())
                    .child(div().truncate().child(text))
                    .into_any_element()
            }
        };
        let label: SharedString = start.map_or_else(|| omitted(entry).1, SharedString::from);
        ui::list::tall_row(("history-entry", at), selected, cx)
            .test_support()
            .aria_label(label)
            .aria_selected(selected)
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.close_menu(window, cx);
                window.focus(&this.focus, cx);
                if this.selected != Some(id) {
                    this.select(Some(id), cx);
                }
                if event.click_count() == 2 {
                    this.open(cx);
                }
            }))
            .child(
                h_flex()
                    .gap(px(8.))
                    .min_w_0()
                    .text_size(px(TEXT_SM))
                    .text_color(color(tokens.fg2))
                    .whitespace_nowrap()
                    .child(div().flex_none().child(time))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color(tokens.fg))
                            .when(saved.is_none(), |this| this.italic())
                            .child(name),
                    )
                    .when(saved.is_none(), |this| {
                        this.child(div().flex_none().child(t!("history.deleted")))
                    })
                    .when(entry.script_run.is_some(), |this| {
                        this.child(ui::label::tag(t!("history.script"), cx))
                    })
                    .when(!is_sql(entry), |this| {
                        let bulk = documents::bulk_of(entry);
                        let tag = match bulk.map(|bulk| bulk.deletes) {
                            Some(true) => t!("history.bulk_delete"),
                            Some(false) => t!("history.bulk_update"),
                            None if line.is_some_and(|line| line.pipeline) => {
                                t!("pipeline.pipeline")
                            }
                            None if documents::index_of(entry).is_some() => t!("history.index"),
                            None => t!("history.collection"),
                        };
                        this.child(ui::label::tag(tag, cx))
                    })
                    .child(div().flex_1())
                    .child(
                        h_flex()
                            .flex_none()
                            .gap(px(4.))
                            .text_color(outcome_color)
                            .when(tone == Tone::Err, |this| {
                                this.child(Icon::new(IconName::CircleX).size(px(ICON_SM)))
                            })
                            .child(outcome),
                    ),
            )
            .child(snippet)
            .into_any_element()
    }

    /// The whole statement of the selected entry, with its error.
    fn pane(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let pane = v_flex()
            .id("history-pane")
            .test_support()
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.pane_scroll)
            .bg(color(tokens.bg));
        let Some(entry) = self.selected_entry() else {
            return pane.into_any_element();
        };
        let saved = self.saved(entry.connection_id);
        let name: SharedString = saved
            .map_or(entry.connection_name.clone(), |saved| saved.name.clone())
            .into();
        let product = match saved {
            Some(saved) => Kind::of(saved).name(),
            None => entry.db_kind.name().into(),
        };
        let when = local(entry.started_at);
        let when: SharedString = format!(
            "{} {}",
            day_label(entry.started_at),
            when.format("%H:%M:%S")
        )
        .into();
        let (outcome, tone) = outcome(entry);
        let outcome_color = color(match tone {
            Tone::Ok => tokens.ok,
            Tone::Err => tokens.err,
            Tone::Warn => tokens.warn,
            Tone::Info => tokens.fg2,
        });
        let (points, documents) = (points_of(entry), documents::read_of(entry));
        let asked = points.as_ref().map(|read| asked(read, None));
        let asked = asked.or_else(|| documents.as_ref().map(documents::detail));
        let asked = asked.or_else(|| Some(documents::write_of(entry)?.name.to_string()));
        let asked: Option<SharedString> = asked.map(Into::into);
        let label = [name.clone(), product.clone()]
            .into_iter()
            .chain(asked.clone())
            .chain([when.clone(), outcome.clone()]);
        let label = label.collect::<Vec<_>>().join(" · ");
        let meta = h_flex()
            .id("history-detail")
            .flex_none()
            .flex_wrap()
            .gap(px(8.))
            .py(px(9.))
            .px(px(14.))
            .border_b_1()
            .border_color(color(tokens.grid))
            .text_size(px(TEXT_SM))
            .text_color(color(tokens.fg2))
            .test_support()
            .aria_label(SharedString::from(label))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color(tokens.fg))
                    .when(saved.is_none(), |this| this.italic())
                    .child(name),
            )
            .child(product)
            .children(asked)
            .child(when)
            .child(div().text_color(outcome_color).child(outcome));
        let error = entry.error.clone().map(|error| {
            div()
                .flex_none()
                .px(px(14.))
                .pt(px(8.))
                .child(ui::message::plain(
                    "history-error",
                    Tone::Err,
                    error.into(),
                    cx,
                ))
        });
        let no_filter = points.is_some_and(|read| read.filter.is_none())
            || documents.is_some_and(|read| documents::has_no_filter(&read));
        let body = match &entry.sql {
            Some(_) if no_filter => div()
                .py(px(10.))
                .px(px(14.))
                .text_size(px(TEXT))
                .text_color(color(tokens.fg2))
                .child(t!("history.no_filter"))
                .into_any_element(),
            Some(_) => div()
                .id("history-sql")
                .test_support()
                .flex_1()
                .min_h_0()
                .when(entry.error.is_some(), |sql| sql.min_h(px(SQL_UNDER_ERROR)))
                .py(px(6.))
                .px(px(6.))
                .child(
                    Editor::new(&self.viewer)
                        .appearance(false)
                        .readonly(true)
                        .h_full()
                        .font_family(crate::theme::code_font(cx))
                        .text_size(px(crate::theme::code_text_sm(cx))),
                )
                .into_any_element(),
            None => {
                let (icon, text) = omitted(entry);
                h_flex()
                    .gap(px(6.))
                    .py(px(10.))
                    .px(px(14.))
                    .text_size(px(TEXT))
                    .italic()
                    .text_color(color(tokens.fg2))
                    .child(Icon::new(icon).size(px(ICON)).flex_none())
                    .child(text)
                    .into_any_element()
            }
        };
        pane.child(meta)
            .children(error)
            .child(body)
            .into_any_element()
    }

    /// A filter: its picker, and its menu under it while open. The last one sits at the right
    /// edge of the dialog, so its menu opens leftwards.
    fn pick(
        &self,
        id: &'static str,
        label: SharedString,
        menu: Menu,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self.menu.as_ref().filter(|(open, _)| *open == menu);
        div()
            .relative()
            .child(
                ui::picker::picker(
                    id,
                    Size::Regular,
                    open.is_some(),
                    dialog::background(cx),
                    ui::listen(cx, move |this: &mut Self, window, cx| {
                        this.open_menu(menu, window, cx)
                    }),
                    cx,
                )
                .accessibility_label(label.clone())
                .child(label)
                .child(ui::picker::chevron(cx)),
            )
            .when_some(open, |this, (_, state)| {
                this.child(ui::menu::below(
                    self.menu(menu, state, cx),
                    menu == Menu::Kind,
                ))
            })
    }

    fn menu(
        &self,
        menu: Menu,
        state: &Entity<MenuState>,
        cx: &mut Context<Self>,
    ) -> ui::menu::Menu {
        let close = ui::listen(cx, |this: &mut Self, window, cx| {
            this.close_menu(window, cx)
        });
        let filter = |cx: &Context<Self>, change: Box<dyn Fn(&mut Filters)>| {
            ui::listen(cx, move |this: &mut Self, window, cx| {
                let mut filters = this.filters;
                change(&mut filters);
                this.set_filters(filters, window, cx)
            })
        };
        match menu {
            Menu::Connections => {
                let current = self.filters.connection;
                let all = MenuItem::new("filter-all", t!("history.all_connections"))
                    .checked(current.is_none())
                    .on_choose(filter(cx, Box::new(|filters| filters.connection = None)));
                let saved = self.saved.iter().enumerate().map(|(ix, saved)| {
                    let id = saved.id;
                    MenuItem::new(("filter-saved", ix), saved.name.clone())
                        .checked(current == Some(id))
                        .trail(Kind::of(saved).name())
                        .rule_before(ix == 0)
                        .on_choose(filter(
                            cx,
                            Box::new(move |filters| filters.connection = Some(id)),
                        ))
                });
                let deleted = self.deleted.iter().enumerate().map(|(ix, connection)| {
                    let id = connection.id;
                    MenuItem::new(("filter-deleted", ix), connection.name.clone())
                        .checked(current == Some(id))
                        .trail(t!("history.deleted"))
                        .italic(true)
                        .rule_before(ix == 0)
                        .on_choose(filter(
                            cx,
                            Box::new(move |filters| filters.connection = Some(id)),
                        ))
                });
                let items: Vec<_> = std::iter::once(all).chain(saved).chain(deleted).collect();
                ui::menu::Menu::new("history-menu", state, 260., close)
                    .items(items)
                    .nothing(|text| t!("menu.no_connections", text = text).into())
            }
            Menu::Kind => {
                let items: Vec<_> = KINDS
                    .into_iter()
                    .map(|(kinds, id)| {
                        MenuItem::new(id, kind_label(kinds))
                            .checked(self.filters.kinds == kinds)
                            .on_choose(filter(cx, Box::new(move |filters| filters.kinds = kinds)))
                    })
                    .collect();
                ui::menu::Menu::new("history-menu", state, 180., close).items(items)
            }
            Menu::Period => {
                let items: Vec<_> = Period::ALL
                    .into_iter()
                    .map(|period| {
                        MenuItem::new(period.id(), period.name())
                            .checked(self.filters.period == period)
                            .on_choose(filter(cx, Box::new(move |filters| filters.period = period)))
                    })
                    .collect();
                ui::menu::Menu::new("history-menu", state, 180., close).items(items)
            }
        }
    }

    /// Asks before Clear History, over the dialog. `Enter` is Cancel.
    fn clear_dialog(&self, clearing: &Clearing, cx: &mut Context<Self>) -> AnyElement {
        let (title, explanation) = match (clearing.connection, clearing.count) {
            (Some(_), 1) => (
                t!("history.clear_title_one", name = clearing.name),
                t!("history.clear_one_single", name = clearing.name),
            ),
            (Some(_), count) => (
                t!("history.clear_title_one", name = clearing.name),
                t!(
                    "history.clear_one",
                    count = result::count(count as usize),
                    name = clearing.name
                ),
            ),
            (None, 1) => (
                t!("history.clear_title_all"),
                t!("history.clear_all_single"),
            ),
            (None, count) => (
                t!("history.clear_title_all"),
                t!("history.clear_all", count = result::count(count as usize)),
            ),
        };
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(48.))
            .bg(color(dialog::scrim(cx)))
            .child(
                dialog::panel("clear-dialog", 460., cx)
                    .test_support()
                    .child(dialog::heading().child(title))
                    .child(dialog::explanation(explanation, cx))
                    .child(dialog::body())
                    .child(
                        dialog::footer(cx)
                            .child(div().flex_1())
                            .child(
                                ui::button::button(
                                    "clear-confirm",
                                    None,
                                    t!("history.clear_confirm"),
                                    Look::Danger,
                                    cx,
                                )
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.clear(window, cx)),
                                ),
                            )
                            .child(
                                ui::button::button(
                                    "clear-cancel",
                                    None,
                                    t!("dialog.cancel"),
                                    Look::Primary,
                                    cx,
                                )
                                .track_focus(&self.cancel_focus)
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.clearing = None;
                                        window.focus(&this.focus, cx);
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .focus_trap("clear-dialog", &self.clear_focus),
            )
            .into_any_element()
    }
}

impl Render for HistoryDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _doing = watchdog::doing("render the history dialog");
        self.show(window, cx);
        let tokens = tokens(cx);
        let entry = self.selected_entry();
        let has_entry = entry.is_some();
        let has_text = entry.is_some_and(has_text);
        let can_open = entry.is_some_and(|entry| self.can_open(entry));
        let can_insert = has_text && self.can_insert && entry.is_some_and(is_sql);
        let open: SharedString = match entry.is_none_or(is_sql) {
            true => t!("history.open").into(),
            false if entry.is_some_and(is_pipeline) => t!("menu.open_pipeline").into(),
            false => t!("history.open_collection").into(),
        };
        let available = self.store.is_ok();
        let connection_label = self.connection_label(self.filters.connection);
        let tools = h_flex()
            .flex_wrap()
            .gap(px(8.))
            .py(px(12.))
            .px(px(20.))
            .child(
                div().flex_1().min_w(px(220.)).child(
                    ui::input::search(&self.search, "history-search", Size::Regular, cx)
                        .disabled(!available),
                ),
            )
            .child(self.pick(
                "history-connection",
                connection_label,
                Menu::Connections,
                cx,
            ))
            .child(self.pick(
                "history-period",
                self.filters.period.name(),
                Menu::Period,
                cx,
            ))
            .child(self.pick(
                "history-kind",
                kind_label(self.filters.kinds),
                Menu::Kind,
                cx,
            ));
        let list = if self.entries.is_empty() {
            self.empty(cx)
        } else {
            list(
                self.list.clone(),
                cx.processor(|this, ix: usize, window, cx| this.render_row(ix, window, cx)),
            )
            .size_full()
            .into_any_element()
        };
        let body = h_flex()
            .h(px(BODY_HEIGHT))
            .min_h_0()
            .items_start()
            .border_t_1()
            .border_color(color(tokens.line))
            .child(
                div()
                    .id("history-list")
                    .test_support()
                    .w(px(LIST_WIDTH))
                    .h_full()
                    .flex_none()
                    .border_r_1()
                    .border_color(color(tokens.line))
                    .bg(color(tokens.bg))
                    .overflow_hidden()
                    .child(list),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(self.pane(cx))
                    .vertical_scrollbar(&self.pane_scroll),
            );
        let footer = dialog::footer(cx)
            .child(ui::button::off(
                ui::button::button("history-clear", None, t!("history.clear"), Look::Danger, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.ask_clear(window, cx))),
                !available,
            ))
            .child(div().flex_1())
            .child(ui::button::off(
                ui::button::button(
                    "history-delete",
                    None,
                    t!("history.delete"),
                    Look::Plain,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.delete(cx))),
                !has_entry,
            ))
            .child(ui::button::off(
                ui::button::button(
                    "history-copy",
                    Some(IconName::Copy),
                    t!("history.copy"),
                    Look::Plain,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
                !has_text,
            ))
            .child(ui::button::off(
                ui::button::button(
                    "history-insert",
                    None,
                    t!("history.insert"),
                    Look::Plain,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.insert(cx))),
                !can_insert,
            ))
            .child(
                ui::button::button(
                    "history-dismiss",
                    None,
                    t!("dialog.cancel"),
                    Look::Plain,
                    cx,
                )
                .on_click(cx.listener(|_, _, _, cx| cx.emit(HistoryEvent::Closed))),
            )
            .child(ui::button::off(
                ui::button::button("history-open", None, open, Look::Primary, cx)
                    .on_click(cx.listener(|this, _, _, cx| this.open(cx))),
                !can_open,
            ));
        let message = self.message.clone().map(|text| {
            div().px(px(20.)).pb(px(10.)).child(ui::message::plain(
                "history-message",
                Tone::Err,
                text,
                cx,
            ))
        });
        dialog::panel("history-dialog-panel", 980., cx)
            .max_h(dialog::max_height(window, cx))
            .relative()
            .key_context(KEYS)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.dismiss(window, cx)))
            .on_action(cx.listener(|this, _: &ui::Up, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &ui::Down, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &ui::First, _, cx| this.step(isize::MIN, cx)))
            .on_action(cx.listener(|this, _: &ui::Last, _, cx| this.step(isize::MAX, cx)))
            .on_action(cx.listener(|this, _: &DeleteEntry, _, cx| this.delete(cx)))
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                if this.search.focus_handle(cx).contains_focused(window, cx) {
                    this.step(-1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                if this.search.focus_handle(cx).contains_focused(window, cx) {
                    this.step(1, cx);
                    cx.stop_propagation();
                }
            }))
            // In the search field, Cmd+Backspace deletes text while there is some.
            .capture_action(cx.listener(|this, _: &DeleteToBeginningOfLine, _, cx| {
                if this.text.is_empty() {
                    this.delete(cx);
                    cx.stop_propagation();
                }
            }))
            .test_support()
            .child(dialog::heading().child(t!("history.title")))
            .child(tools)
            .children(message)
            .child(body)
            .child(footer)
            .when_some(self.clearing.as_ref(), |this, clearing| {
                this.child(self.clear_dialog(clearing, cx))
            })
            .focus_trap("history-dialog", &self.focus)
    }
}

fn local(time: SystemTime) -> DateTime<Local> {
    DateTime::<Local>::from(time)
}

/// Today, Yesterday, else the date.
fn day_label(time: SystemTime) -> String {
    let day = local(time).date_naive();
    let today = Local::now().date_naive();
    if day == today {
        t!("history.today").into()
    } else if today.pred_opt() == Some(day) {
        t!("history.yesterday").into()
    } else if day.year() == today.year() {
        day.format("%A, %B %-d").to_string()
    } else {
        day.format("%B %-d, %Y").to_string()
    }
}

/// `4 rows · 6 ms`, `ERROR 42703 · 4 ms`, `cancelled · 12.1 s`, `stopped · 214,000 of 428,572`.
fn outcome(entry: &Entry) -> (SharedString, Tone) {
    let time = result::time(entry.duration);
    if documents::index_of(entry).is_some_and(|index| index.goes_on) {
        return (t!("history.goes_on", time = time).into(), Tone::Warn);
    }
    let far = documents::bulk_of(entry).zip(entry.row_count);
    let far = far.map(|(bulk, done)| {
        (
            result::count(done as usize),
            result::count(bulk.of as usize),
        )
    });
    match entry.status {
        Status::Error if let Some((done, of)) = far => (
            t!("history.stopped_at", done = done, of = of).into(),
            Tone::Err,
        ),
        Status::Cancelled if let Some((done, of)) = far => (
            t!("history.cancelled_at", done = done, of = of).into(),
            Tone::Warn,
        ),
        Status::Ok if documents::counts_nothing(entry) => (time.into(), Tone::Ok),
        Status::Ok => {
            let rows = entry.row_count.map(|rows| rows as usize);
            let text = match (entry.kind, rows) {
                (_, None) => t!("history.done", time = time),
                (EntryKind::Points, Some(1)) => t!("history.one_point", time = time),
                (EntryKind::Points, Some(rows)) => {
                    t!("history.points", points = result::count(rows), time = time)
                }
                (EntryKind::Documents | EntryKind::DocumentsWrite, Some(1)) => {
                    t!("history.one_document", time = time)
                }
                (EntryKind::Documents | EntryKind::DocumentsWrite, Some(rows)) => t!(
                    "history.documents",
                    documents = result::count(rows),
                    time = time
                ),
                (_, Some(1)) => t!("history.one_row", time = time),
                (_, Some(rows)) => t!("history.rows", rows = result::count(rows), time = time),
            };
            (text.into(), Tone::Ok)
        }
        Status::Error => {
            let code = entry
                .error
                .as_deref()
                .and_then(|error| error.split(':').next())
                .map(str::trim)
                .filter(|code| !code.is_empty() && code.len() <= 24)
                .map_or_else(|| t!("history.error").to_string(), str::to_owned);
            (
                t!("history.failed", error = code, time = time).into(),
                Tone::Err,
            )
        }
        Status::Cancelled => (t!("history.cancelled", time = time).into(), Tone::Warn),
    }
}

/// Why an entry has no text.
fn omitted(entry: &Entry) -> (IconName, SharedString) {
    match entry.omitted {
        Some(Omitted::TooLong) => (
            IconName::FileCode,
            t!("history.too_long", size = size(entry.sql_bytes)).into(),
        ),
        _ => (IconName::Lock, t!("history.password").into()),
    }
}

/// `1.4 MB`, `300 KB`.
fn size(bytes: u64) -> String {
    const MB: f64 = 1024. * 1024.;
    if bytes as f64 >= MB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

fn is_sql(entry: &Entry) -> bool {
    !matches!(
        entry.kind,
        EntryKind::Points | EntryKind::Documents | EntryKind::DocumentsWrite
    )
}

/// The read an entry is of; `None` for a statement, and for a read this querydo cannot tell.
fn points_of(entry: &Entry) -> Option<PointsRead> {
    match entry.kind {
        EntryKind::Points => PointsRead::parse(entry.sql.as_deref()?),
        _ => None,
    }
}

fn is_pipeline(entry: &Entry) -> bool {
    documents::read_of(entry).is_some_and(|read| documents::is_pipeline(&read))
}

/// The words of the database of a read of documents.
fn texts_of(entry: &Entry, cx: &App) -> Option<DocumentTexts> {
    let engine = cx.try_global::<EngineBridge>()?.engine();
    engine.document_texts(entry.db_kind)
}

/// The line of a read of documents in the list.
#[derive(Clone)]
struct Line {
    text: Option<String>,
    pipeline: bool,
}

impl Line {
    fn of(entry: &Entry, cx: &App) -> Self {
        let Some(read) = documents::read_of(entry) else {
            return Self {
                text: start_of(entry),
                pipeline: false,
            };
        };
        Self {
            text: Some(documents::line(&read, texts_of(entry, cx).as_ref())),
            pipeline: documents::is_pipeline(&read),
        }
    }
}

/// What the viewer shows and Copy copies: the statement, or the filter laid out.
fn text_of(entry: &Entry, cx: &App) -> Option<String> {
    match entry.kind {
        EntryKind::Points => {
            let filter = points_of(entry)?.filter?;
            Some(json_layout::laid_out(&filter).unwrap_or(filter))
        }
        EntryKind::Documents => {
            documents::text_of(documents::read_of(entry)?, texts_of(entry, cx).as_ref())
        }
        EntryKind::DocumentsWrite => Some(documents::write_of(entry)?.command),
        _ => entry.sql.clone(),
    }
}

/// [`text_of`] has something.
fn has_text(entry: &Entry) -> bool {
    match entry.kind {
        EntryKind::Points => points_of(entry).is_some_and(|read| read.filter.is_some()),
        EntryKind::Documents => {
            documents::read_of(entry).is_some_and(|read| !documents::has_no_filter(&read))
        }
        EntryKind::DocumentsWrite => documents::write_of(entry).is_some(),
        _ => entry.sql.is_some(),
    }
}

/// The line of an entry in the list; `None` when it has no text.
fn start_of(entry: &Entry) -> Option<String> {
    let sql = entry.sql.as_deref()?;
    if let Some(write) = documents::write_of(entry) {
        return Some(preview(&write.command));
    }
    Some(match points_of(entry) {
        Some(read) => asked(&read, read.filter.as_deref()),
        None => preview(sql),
    })
}

/// `products · filter {…} · sort price descending`, `products · similar to point 5 · 20 results`.
fn asked(read: &PointsRead, filter: Option<&str>) -> String {
    let mut parts = vec![read.collection.clone()];
    if read.visualize {
        parts.push(t!("visualize.visualize").into());
    }
    if let Some(similar) = &read.similar {
        parts.push(t!("history.similar", point = similar.to).into());
        parts.extend(
            similar
                .vector
                .as_ref()
                .map(|vector| t!("history.vector", vector = vector).into()),
        );
        parts.push(match similar.limit {
            1 => t!("history.one_result").into(),
            limit => t!("history.results", results = result::count(limit)).into(),
        });
        if similar.exact {
            parts.push(t!("history.exact").into());
        }
    }
    parts.extend(filter.map(|filter| t!("history.filter", filter = preview(filter)).into()));
    if let Some(order) = &read.order {
        parts.push(match order.descending {
            true => t!("history.sort_descending", key = order.key).into(),
            false => t!("history.sort_ascending", key = order.key).into(),
        });
    }
    parts.join(" · ")
}

/// The start of a statement on one line: runs of whitespace are one space.
fn preview(sql: &str) -> String {
    let end = sql
        .char_indices()
        .nth(PREVIEW_CHARS)
        .map_or(sql.len(), |(at, _)| at);
    sql[..end].split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Where `needle` is in `text`, ignoring the case of ASCII letters as the search does.
fn matches(text: &str, needle: &str) -> Vec<std::ops::Range<usize>> {
    const MAX: usize = 1000;
    if needle.is_empty() {
        return Vec::new();
    }
    let haystack = text.to_ascii_lowercase();
    let needle = needle.to_ascii_lowercase();
    haystack
        .match_indices(&needle)
        .take(MAX)
        .map(|(at, found)| at..at + found.len())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{KEYS, matches, preview, size};

    #[test]
    fn the_keys_include_the_dialog_keys() {
        assert_eq!(
            KEYS,
            format!(
                "{} {} {}",
                crate::dialog::CONTEXT,
                super::CONTEXT,
                crate::ui::LIST
            )
        );
    }

    #[test]
    fn the_preview_is_one_line() {
        assert_eq!(
            preview("select o.id\n  from orders o\n\twhere o.id = 1;"),
            "select o.id from orders o where o.id = 1;"
        );
    }

    #[test]
    fn matches_ignore_ascii_case_only() {
        assert_eq!(matches("Refunded refund", "REFUND"), [0..6, 9..15]);
        assert!(matches("café", "CAFÉ").is_empty());
    }

    #[test]
    fn sizes_read_in_kb_and_mb() {
        assert_eq!(size(1_468_006), "1.4 MB");
        assert_eq!(size(300 * 1024), "300 KB");
    }
}
