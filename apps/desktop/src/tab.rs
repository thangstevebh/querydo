//! One editor tab: a saved query, a draft or a `.sql` file, its connection and its own session, the
//! runs in it and their results.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{EditorState, InputEvent};
use gpui_kit::component::table::{TableEvent, TableState};
use gpui_kit::*;
use qd_core::{
    ConnectionConfig, DbKind, Error, FilterField, RelationKind, ServerInfo, TransactionStatus,
};
use qd_engine::{
    Blocked, Check, ColumnEdit, Confirm, EditTarget, Editable, Metadata, OnError, Outcome, Run,
    RunState, RunStatus, SaveError, SavePlan, Saved, SessionHandle, SessionOptions, TransactionEnd,
    TransactionState,
};
use qd_export::InsertOptions;
use qd_sql::TableQuery;
use qd_store::{
    ConnectionId, ExportChoices, FileStamp, PropertiesPart, QueryId, QueryStore, SavedConnection,
    StoreError, Tab, TabKind, TablePage, Workspace,
};
use rust_i18n::t;
use tokio::sync::{oneshot, watch};

use crate::bridge::EngineBridge;
use crate::catalogs::Catalogs;
use crate::check::{self, Checks, Mark};
use crate::connect::{self, Credentials, Failure};
use crate::connection_dialog::{Field, hint};
use crate::edit::{self, EditNotice, Editability, Unread};
use crate::export::{self, Claim, InsertFor, InsertTable, OnlyLoaded, Shared, Via};
use crate::export_file::{
    self, Exported, Exporting, FileJob, PickedRow, Reading, Rows, Unit, write_export,
};
use crate::export_form::file_options;
use crate::find_bar::FindBar;
use crate::grid::{Asked, Pick, ResultGrid, Served};
use crate::highlight::{self, PLAIN_TEXT_OVER};
use crate::history::{self, Follow, Recorder, Target as HistoryTarget};
use crate::key_links::{KeyLinks, Links};
use crate::properties::{Properties, PropertiesEvent, Stale};
use crate::result::{
    self, ClosedBy, ErrorAt, Icon, Line, Notice, Phase, Progress, Results, Resume, Shown, Slot,
    Source,
};
use crate::result_find::ResultFind;
use crate::safety;
use crate::settings::{self, AppSettings};
use crate::suggest::Suggest;
use crate::table_data;
use crate::table_parts::Target;
use crate::table_tab::{self, Followed, Problem, Sent, TableTab};
use crate::theme::{color, tokens};
use crate::transaction::{self, Said};
use crate::ui::Tone;
use crate::visual::{Visual, VisualEvent};
use crate::workspace::{self, Workspaces};

/// Typing is kept this long after the last key: in the query's file, or in `tabs/<id>.sql`.
const KEEP_AFTER: Duration = Duration::from_secs(1);
const TICK: Duration = Duration::from_millis(100);
/// The transaction bar counts in seconds.
const BAR_TICK: Duration = Duration::from_secs(1);
/// How long the check of whether a result can be edited waits for the metadata connection,
/// which opens with the session's password (`connect::open_session`).
const METADATA_WAIT: Duration = Duration::from_secs(10);

pub enum TabEvent {
    /// Something `workspace.json` keeps changed: unsaved, the file, the connection.
    Changed,
    /// A run waits for the answer to [`QueryTab::confirming`].
    Confirm,
    /// A statement or a script starts to run: hidden results show again.
    RunStarted,
    /// A save of edited cells ended: saved, or not.
    SaveEnded(bool),
    /// The session Save asked for is open: the statements can be shown now. When it does not open,
    /// [`TabEvent::SaveEnded`] says the save ended.
    Opened,
    /// A run ended by itself, not by Cancel: the window tells of it when the tab is not the one
    /// shown.
    RunEnded(RunEnd),
    /// An export finished: `Exported 1,204 rows to orders.csv in 1.2 s.`
    Exported(SharedString),
    /// `⌘S` of a query tab wrote its text, or could not.
    QuerySaved(bool),
    /// A foreign key or a reference followed in Properties: the other table's tab.
    Follow(Target),
    /// A click on a head, Sort or Filter… of Data wrote in its fields: Data runs again.
    RunData,
    /// The Visual page of a table tab asks for something.
    Visual(VisualEvent),
    /// An export ended where Messages does not say it: Data has no Messages, and a result no longer
    /// shown leaves Messages behind. A toast says how, with the file to show when it was written.
    /// Also an export that did not start.
    ExportEnded(Tone, SharedString, Option<PathBuf>),
}

/// How a run ended, in the words of a toast.
#[derive(Clone, Debug, PartialEq)]
pub enum RunEnd {
    /// `time` the run took, and what it gave: `1,204 rows`, `3 of 3 statements ran`.
    Finished {
        time: String,
        outcome: String,
    },
    Failed(String),
}

/// Results with cells not saved that something is about to remove. Which results a step removes.
#[derive(Clone, Copy)]
pub enum Removes {
    /// Closing the tab.
    All,
    /// Any run but Run Again: the results not pinned.
    Unpinned,
    /// Run Again of a result: those of its group.
    GroupOf(u64),
    /// × of a Result tab.
    Only(u64),
    /// Close Other Results of a Result tab: the others not pinned.
    OthersOf(u64),
}

pub struct AtStake {
    /// The one the question names: the shown one when it is among them.
    pub slot: u64,
    pub table: String,
    pub rows: usize,
    /// The statement that made it.
    pub source: String,
    pub slots: Vec<u64>,
}

/// The question before dangerous statements, while it waits for an answer.
pub struct Confirming {
    pub confirm: Confirm,
    /// The connection, as the question names it.
    pub place: String,
    /// Lines of the editor above the checked text: the question names lines of the editor.
    pub lines_before: usize,
    reply: Option<Reply>,
}

enum Reply {
    /// The job of a run that opened its session waits for the answer.
    Job(oneshot::Sender<bool>),
    /// A run on an open session starts in the update that answers, so the tab never looks
    /// idle between the answer and the run.
    Start(Box<(Work, SavedConnection, SessionOptions)>),
}

/// What Review & Save… found.
pub enum Review {
    /// The shown result has no edits: `Cmd+S` saves the file instead.
    NoEdits,
    /// The grid says why, or a save runs.
    Refused,
    /// The slot, and the statements to show.
    Ready(u64, SavePlan),
    /// The tab has no session: Save connects first, as Run does.
    NotConnected,
}

/// Why a run sent nothing.
enum NotRun {
    Blocked(Blocked),
    Cancelled,
    /// The session could not be made read-only; the text says so.
    ReadOnlyFailed(SharedString),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RunMode {
    /// The statement at the cursor, or the selection as one statement.
    Statement,
    /// The whole tab, or the selection.
    Script,
}

/// The session as the status bar names it.
pub enum SessionView<'a> {
    NotConnected,
    Connecting,
    Connected(&'a ServerInfo),
}

enum Session {
    Closed,
    Opening,
    Ready(SessionHandle, ServerInfo),
    /// The connection dropped; the next run opens a new session.
    Lost,
}

/// A line of the status bar about the tab's text, until the text changes (Format, 7).
pub struct Note {
    pub tone: Tone,
    pub text: SharedString,
    /// The text it is about.
    version: u64,
}

/// Whole lines of the text, by where each starts.
#[derive(Debug, PartialEq)]
pub struct Band {
    /// The first line, from 0.
    pub line: usize,
    /// The byte where each line starts.
    pub starts: Vec<usize>,
    /// The byte after the last line.
    pub end: usize,
}

impl Band {
    fn of(text: &str, lines: Range<usize>) -> Self {
        let mut starts = vec![lines.start];
        starts.extend(
            text[lines.clone()]
                .match_indices('\n')
                .map(|(at, _)| lines.start + at + 1),
        );
        Self {
            line: text[..lines.start].matches('\n').count(),
            starts,
            end: lines.end,
        }
    }

    pub fn last_line(&self) -> usize {
        self.line + self.starts.len() - 1
    }
}

pub struct QueryTab {
    record: Tab,
    /// Of a query tab: the name of its query.
    name: Option<String>,
    /// The hash of the text the app put in a new query tab (Select Rows, Copy to New Tab, Open in
    /// New Tab): closed with that text still, the tab drops its query, which the app can make
    /// again. A change the editor has not told of yet still counts.
    filled: Option<u64>,
    /// Delete Query… of the tree waits for the tab to close.
    delete_on_close: bool,
    bom: bool,
    editor: Entity<EditorState>,
    find: Entity<FindBar>,
    suggest: Entity<Suggest>,
    kind: DbKind,
    plain_text: bool,
    /// The lines of the statement Run runs; the window paints them.
    band: Option<Arc<Band>>,
    /// The statement at the cursor, when no text is selected.
    at: Option<Range<usize>>,
    marked: Option<(u64, usize, bool)>,
    text_version: u64,
    session: Session,
    /// Counts the sessions opened, so a result knows whether the open one read it.
    sessions: u64,
    /// The open session ran nothing but plain reads, so a new one reads the same.
    plain_reads: bool,
    /// The run or script under way, until its last statement has rows or ends.
    job: Option<Task<()>>,
    running: bool,
    /// The connection changed during the run: the session closes when the run ends.
    stale: bool,
    /// The session opens for Save, with nothing to run: Cancel leaves the results.
    opening_only: bool,
    /// The idle limit the session was opened with.
    session_idle: Option<Duration>,
    /// Auto-commit or manual commit as picked in the status bar for this tab; `None` follows the
    /// environment.
    manual: Option<bool>,
    /// The session's transaction, kept when the session is lost so the bar can say so.
    transaction: Option<watch::Receiver<TransactionState>>,
    /// The state Messages last spoke for: each end is said once.
    noted: Option<TransactionState>,
    follow: Option<Task<()>>,
    /// Repaints the bar while a transaction is open: its time, the countdown.
    tick: Option<Task<()>>,
    /// The app's Commit or Rollback is under way.
    ending: bool,
    /// The environment of the connection, which the idle rollback names.
    environment: Option<SharedString>,
    confirming: Option<Confirming>,
    cancelling: bool,
    /// When the run under way started: the toast says how long it took.
    run_started: Option<Instant>,
    exporting: Option<Exporting>,
    results: Results,
    /// The checks before a run, and the marks of errors.
    checks: Checks,
    keep_text: Option<Task<()>>,
    write: Option<Task<()>>,
    text_newest: workspace::Newest,
    note: Option<Note>,
    format_job: Option<Task<()>>,
    /// Of a table tab: its Properties, and whether it may load.
    table: Option<TableTab>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TabEvent> for QueryTab {}

impl QueryTab {
    pub fn new(
        record: Tab,
        text: &str,
        bom: bool,
        name: Option<String>,
        kind: DbKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .line_number(true)
                .language(highlight::language(kind));
            editor.set_highlighter_factory(highlight::factory(), cx);
            editor.set_value(text.to_owned(), window, cx);
            let cursor = floor_char_boundary(text, record.cursor);
            editor.set_selected_range(cursor..cursor, cx);
            editor
        });
        let subscriptions = vec![
            cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.edited(cx);
                }
            }),
            cx.observe(&editor, |this, _, cx| {
                this.mark_statement(cx);
                cx.notify();
            }),
            cx.observe_global::<AppSettings>(|this, cx| {
                if settings::get(cx).check_statements {
                    this.schedule_check(cx);
                } else {
                    this.checks.forget_checks(&this.editor, cx);
                }
                cx.notify();
            }),
            cx.observe_global::<Catalogs>(|this, cx| this.schedule_check(cx)),
        ];
        let mut subscriptions = subscriptions;
        let table = match &record.kind {
            TabKind::Table {
                namespace,
                relation,
                relation_kind,
                part,
                filter,
                order,
                ..
            } => {
                let name = format!(
                    "{}.{}",
                    qd_sql::quote_identifier(namespace, kind),
                    qd_sql::quote_identifier(relation, kind)
                );
                let connection = record.connection;
                let mut field = |which: FilterField, text: &str, prefix: String| {
                    let editor = cx.new(|cx| {
                        let mut editor = EditorState::new(window, cx)
                            .line_number(false)
                            .folding(false)
                            .indent_guides(false)
                            .scroll_beyond_last_line(Some(0))
                            .cursor_surrounding_lines(Some(0))
                            .language(highlight::language(kind));
                        editor.set_soft_wrap(false, window, cx);
                        editor.set_highlighter_factory(highlight::factory(), cx);
                        editor.set_value(table_tab::one_line(text).into_owned(), window, cx);
                        editor
                    });
                    subscriptions.push(cx.subscribe(
                        &editor,
                        move |this: &mut Self, _, event: &InputEvent, cx| {
                            if matches!(event, InputEvent::Change) {
                                this.field_edited(which, cx);
                            }
                        },
                    ));
                    subscriptions.push(cx.on_focus_out(
                        &editor.focus_handle(cx),
                        window,
                        move |this: &mut Self, _, window, cx| this.field_left(which, window, cx),
                    ));
                    let suggest = cx.new(|cx| {
                        let mut suggest = Suggest::new(editor.clone(), kind, connection, cx);
                        suggest.set_prefix(prefix);
                        if which == FilterField::Where {
                            suggest.set_space();
                        }
                        suggest
                    });
                    table_tab::Field {
                        editor,
                        suggest,
                        mark: None,
                    }
                };
                let filter = field(
                    FilterField::Where,
                    filter,
                    format!("select * from {name} where "),
                );
                let order = field(
                    FilterField::OrderBy,
                    order,
                    format!("select * from {name} order by "),
                );
                let properties = cx.new(|cx| {
                    Properties::new(
                        namespace.clone(),
                        relation.clone(),
                        *relation_kind,
                        *part,
                        kind,
                        window,
                        cx,
                    )
                });
                subscriptions.push(cx.subscribe(
                    &properties,
                    |_, _, event: &PropertiesEvent, cx| match event {
                        PropertiesEvent::Open(target) => cx.emit(TabEvent::Follow(target.clone())),
                    },
                ));
                subscriptions.push(cx.observe(&properties, |_, _, cx| cx.notify()));
                let visual = cx.new(|cx| {
                    Visual::new(
                        namespace.clone(),
                        relation.clone(),
                        *relation_kind,
                        kind,
                        window,
                        cx,
                    )
                });
                subscriptions.push(cx.subscribe(&visual, |_, _, event: &VisualEvent, cx| {
                    cx.emit(TabEvent::Visual(*event))
                }));
                subscriptions.push(cx.observe(&visual, |_, _, cx| cx.notify()));
                Some(TableTab {
                    properties,
                    visual,
                    woken: false,
                    deleted: false,
                    filter,
                    order,
                    problem: None,
                    sent: None,
                    shown: None,
                    previous: Vec::new(),
                    ran: false,
                    expanded: None,
                    back: None,
                })
            }
            _ => None,
        };
        let connection = record.connection;
        let suggest = cx.new(|cx| Suggest::new(editor.clone(), kind, connection, cx));
        let find = cx.new(|cx| FindBar::new(editor.clone(), true, window, cx));
        let checks = Checks::new(&editor, cx);
        let mut tab = Self {
            record,
            name,
            filled: None,
            delete_on_close: false,
            bom,
            editor,
            find,
            suggest,
            kind,
            plain_text: text.len() > PLAIN_TEXT_OVER,
            band: None,
            at: None,
            marked: None,
            text_version: 0,
            session: Session::Closed,
            sessions: 0,
            plain_reads: false,
            job: None,
            running: false,
            stale: false,
            opening_only: false,
            session_idle: None,
            manual: None,
            transaction: None,
            noted: None,
            follow: None,
            tick: None,
            ending: false,
            environment: None,
            confirming: None,
            cancelling: false,
            run_started: None,
            exporting: None,
            results: Results::default(),
            checks,
            keep_text: None,
            write: None,
            text_newest: workspace::Newest::default(),
            note: None,
            format_job: None,
            table,
            _subscriptions: subscriptions,
        };
        tab.mark_statement(cx);
        tab
    }

    pub fn id(&self) -> qd_store::TabId {
        self.record.id
    }

    pub fn editor(&self) -> &Entity<EditorState> {
        &self.editor
    }

    pub fn suggest(&self) -> &Entity<Suggest> {
        &self.suggest
    }

    pub fn find(&self) -> &Entity<FindBar> {
        &self.find
    }

    pub fn is_table(&self) -> bool {
        self.table.is_some()
    }

    /// Data reads in a read-only transaction of its own until its result is final: the status bar
    /// says so.
    pub fn reads_guarded(&self) -> bool {
        self.table.is_some()
            && self
                .results
                .shown_slot()
                .is_some_and(|slot| !slot.is_final() && slot.run().is_some_and(Run::is_guarded))
    }

    pub fn table(&self) -> Option<&TableTab> {
        self.table.as_ref()
    }

    pub fn properties(&self) -> Option<&Entity<Properties>> {
        self.table.as_ref().map(|table| &table.properties)
    }

    pub fn visual(&self) -> Option<&Entity<Visual>> {
        self.table.as_ref().map(|table| &table.visual)
    }

    /// The table or view a table tab shows.
    pub fn table_relation(&self) -> Option<(&str, &str, RelationKind)> {
        match &self.record.kind {
            TabKind::Table {
                namespace,
                relation,
                relation_kind,
                ..
            } => Some((namespace, relation, *relation_kind)),
            _ => None,
        }
    }

    pub fn shows_table(&self, connection: ConnectionId, namespace: &str, relation: &str) -> bool {
        self.record.connection == Some(connection)
            && self
                .table_relation()
                .is_some_and(|(ns, rel, _)| ns == namespace && rel == relation)
    }

    pub fn table_page(&self) -> Option<TablePage> {
        match &self.record.kind {
            TabKind::Table { page, .. } => Some(*page),
            _ => None,
        }
    }

    /// The page of a table tab shows Properties.
    pub fn on_properties(&self) -> bool {
        self.table_page() == Some(TablePage::Properties)
    }

    /// The page of a table tab shows Visual.
    pub fn on_visual(&self) -> bool {
        self.table_page() == Some(TablePage::Visual)
    }

    pub fn set_table_page(&mut self, to: TablePage, cx: &mut Context<Self>) {
        if let TabKind::Table { page, .. } = &mut self.record.kind
            && *page != to
        {
            *page = to;
            cx.emit(TabEvent::Changed);
            cx.notify();
        }
    }

    pub fn set_table_part(
        &mut self,
        to: PropertiesPart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let TabKind::Table { part, .. } = &mut self.record.kind
            && *part != to
        {
            *part = to;
            cx.emit(TabEvent::Changed);
        }
        if let Some(table) = &self.table {
            table
                .properties
                .update(cx, |properties, cx| properties.set_part(to, window, cx));
        }
        cx.notify();
    }

    pub fn wake(&mut self) {
        if let Some(table) = &mut self.table {
            table.woken = true;
        }
    }

    /// A foreign key followed to this table: WHERE takes the key's condition and ORDER BY goes, as
    /// edits `⌘Z` takes back. A tab that read before runs again; a new one reads them when it comes
    /// to the front.
    pub fn follow_here(&mut self, follow: Followed, window: &mut Window, cx: &mut Context<Self>) {
        let ran = self.has_run();
        let Some(table) = &mut self.table else {
            return;
        };
        if follow.back.is_some() {
            table.back = follow.back;
        }
        for (which, text) in [
            (FilterField::Where, follow.condition),
            (FilterField::OrderBy, String::new()),
        ] {
            let editor = table.field(which).editor.clone();
            editor.update(cx, |editor, cx| {
                if editor.value().as_ref() != text.as_str() {
                    let all = 0..editor.value().len();
                    editor.set_selected_range(all, cx);
                    editor.replace(text, window, cx);
                }
            });
        }
        if ran {
            cx.emit(TabEvent::RunData);
        }
    }

    /// Data of a table tab ran, or runs.
    pub fn has_run(&self) -> bool {
        self.running
            || !self.results.slots.is_empty()
            || self.table.as_ref().is_some_and(|table| table.ran)
    }

    /// The editor the tab shows: the DDL of a table tab at Properties, DDL.
    pub fn shown_editor(&self, cx: &App) -> Entity<EditorState> {
        match self.properties() {
            Some(properties) if self.on_properties() => properties.read(cx).editor().clone(),
            _ => self.editor.clone(),
        }
    }

    /// Find of the editor the tab shows.
    pub fn find_bar(&self, cx: &App) -> Entity<FindBar> {
        match self.properties() {
            Some(properties) if self.on_properties() => properties.read(cx).find_bar().clone(),
            _ => self.find.clone(),
        }
    }

    pub fn title(&self) -> SharedString {
        match &self.record.kind {
            TabKind::Draft { title } => title.clone().into(),
            TabKind::File { path, .. } => file_name(path).into(),
            TabKind::Table { relation, .. } => relation.clone().into(),
            TabKind::Query { query } => self
                .name
                .clone()
                .unwrap_or_else(|| query.to_string())
                .into(),
        }
    }

    /// The saved query the tab shows.
    pub fn query(&self) -> Option<QueryId> {
        match self.record.kind {
            TabKind::Query { query } => Some(query),
            _ => None,
        }
    }

    pub fn draft_title(&self) -> Option<&str> {
        match &self.record.kind {
            TabKind::Draft { title } => Some(title),
            TabKind::File { .. } | TabKind::Table { .. } | TabKind::Query { .. } => None,
        }
    }

    pub fn path(&self) -> Option<&Path> {
        match &self.record.kind {
            TabKind::Draft { .. } | TabKind::Table { .. } | TabKind::Query { .. } => None,
            TabKind::File { path, .. } => Some(path),
        }
    }

    /// A file tab with changes not saved to its file (the gray square of its tab).
    pub fn unsaved(&self) -> bool {
        matches!(self.record.kind, TabKind::File { unsaved: true, .. })
    }

    pub fn seen(&self) -> Option<FileStamp> {
        match &self.record.kind {
            TabKind::File { seen, .. } => *seen,
            TabKind::Draft { .. } | TabKind::Table { .. } | TabKind::Query { .. } => None,
        }
    }

    pub fn connection(&self) -> Option<ConnectionId> {
        self.record.connection
    }

    pub fn kind(&self) -> DbKind {
        self.kind
    }

    pub fn plain_text(&self) -> bool {
        self.plain_text
    }

    pub fn band(&self) -> Option<Arc<Band>> {
        self.band.clone()
    }

    /// While the text is the one the note is about.
    pub fn note(&self) -> Option<&Note> {
        self.note
            .as_ref()
            .filter(|note| note.version == self.text_version)
    }

    pub fn set_note(&mut self, tone: Tone, text: SharedString, cx: &mut Context<Self>) {
        self.note = Some(Note {
            tone,
            text,
            version: self.text_version,
        });
        cx.notify();
    }

    /// Format SQL: the selection, else the statement at the cursor, as one step of Undo. It runs
    /// off the main thread; typing in the meantime wins.
    pub fn format(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let text = editor.value();
        let selection = editor.selected_range();
        let selecting = !selection.is_empty();
        let range = if selecting {
            selection
        } else {
            match qd_sql::statement_at(&text, editor.cursor(), self.kind) {
                Some(statement) => statement.range,
                None => return,
            }
        };
        let part = text[range.clone()].to_owned();
        if part.trim().is_empty() {
            return;
        }
        let lines_before = text[..range.start].matches('\n').count();
        let kind = self.kind;
        let version = self.text_version;
        let formatting = cx.background_executor().spawn(async move {
            let formatted = qd_sql::format(&part, kind);
            (part, formatted)
        });
        self.format_job = Some(cx.spawn_in(window, async move |this, cx| {
            let (part, formatted) = formatting.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.format_job = None;
                if this.text_version != version {
                    return;
                }
                let changed = formatted.text != part;
                if changed {
                    let start = range.start;
                    let end = start + formatted.text.len();
                    this.editor.update(cx, |editor, cx| {
                        editor.set_selected_range(range.clone(), cx);
                        editor.replace(formatted.text.clone(), window, cx);
                        editor.set_selected_range(
                            if selecting { start..end } else { start..start },
                            cx,
                        );
                    });
                }
                // The edit of the replace arrives after this update.
                let version = this.text_version + u64::from(changed);
                this.note = kept_note(&formatted, lines_before).map(|text| Note {
                    tone: Tone::Warn,
                    text,
                    version,
                });
                cx.notify();
            });
        }));
    }

    /// Sent and not yet answered: the first rows, the end, or an error. A result open for more
    /// rows does not count; the next statement closes it.
    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn session_view(&self) -> SessionView<'_> {
        match &self.session {
            Session::Opening => SessionView::Connecting,
            Session::Ready(_, server) => SessionView::Connected(server),
            Session::Closed | Session::Lost => SessionView::NotConnected,
        }
    }

    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }

    pub fn is_empty(&self, cx: &App) -> bool {
        self.editor.read(cx).text().chars().all(char::is_whitespace)
    }

    /// The tab as `workspace.json` keeps it, with the cursor as it is now.
    pub fn record(&self, cx: &App) -> Tab {
        let mut record = self.record.clone();
        record.cursor = self.editor.read(cx).cursor();
        record
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        self.text_version += 1;
        self.plain_text = self.editor.read(cx).text().len() > PLAIN_TEXT_OVER;
        self.checks.edited(&self.editor, cx);
        if let TabKind::File { unsaved, .. } = &mut self.record.kind
            && !*unsaved
        {
            *unsaved = true;
            cx.emit(TabEvent::Changed);
        }
        self.keep_text = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(KEEP_AFTER).await;
            let _ = this.update(cx, |this, cx| this.keep_text_now(cx));
        }));
        cx.notify();
    }

    /// Puts the text in the query's file, or in `tabs/<id>.sql` for a draft or a file tab with
    /// unsaved changes.
    fn keep_text_now(&mut self, cx: &mut Context<Self>) {
        self.keep_text = None;
        if self.query().is_some() {
            self.store_text(|_, _| {}, cx);
            return;
        }
        let Some(workspace) = workspace_of(cx) else {
            return;
        };
        if !self.keeps_text() {
            return;
        }
        let id = self.record.id;
        let text = self.text(cx);
        let stamp = self.text_newest.stamp();
        self.write = Some(workspace::write(
            self.write.take(),
            "the text of a tab",
            move || stamp.write(|| workspace.save_tab(id, &text)),
            cx,
        ));
    }

    fn keeps_text(&self) -> bool {
        matches!(
            self.record.kind,
            TabKind::Draft { .. } | TabKind::File { unsaved: true, .. }
        )
    }

    /// The query's text goes to its file after the writes before it; `then` learns whether it
    /// worked. The query is made again if it went missing, so the text is never lost to it.
    fn store_text(&mut self, then: impl FnOnce(bool, &mut App) + 'static, cx: &mut Context<Self>) {
        let Some(id) = self.query() else {
            return;
        };
        let (name, connection, text) = (self.title(), self.record.connection, self.text(cx));
        let stamp = self.text_newest.stamp();
        self.write = Some(workspace::change_queries(
            self.write.take(),
            "the text of a query",
            move |store| stamp.write(|| store_text(store, id, &name, connection, &text)),
            then,
            cx,
        ));
    }

    /// A new query tab: its query, with no text or with what the app filled it with.
    pub fn create_query(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.query() else {
            return;
        };
        let (name, connection, text) = (self.title(), self.record.connection, self.text(cx));
        let stamp = self.text_newest.stamp();
        self.write = Some(workspace::change_queries(
            self.write.take(),
            "a new query",
            move |store| {
                stamp.write(|| match store.create(id, &name, connection, &text) {
                    Err(StoreError::QueryExists(_)) => {
                        store_text(store, id, &name, connection, &text)
                    }
                    other => other.map(drop),
                })
            },
            |_, _| {},
            cx,
        ));
    }

    /// `⌘S` of a query tab: the text goes now; the window says when it is written.
    pub fn save_query(&mut self, cx: &mut Context<Self>) {
        self.keep_text = None;
        self.filled = None;
        let this = cx.entity().downgrade();
        self.store_text(
            move |ok, cx| {
                let _ = this.update(cx, |_, cx| cx.emit(TabEvent::QuerySaved(ok)));
            },
            cx,
        );
    }

    /// Rename… of a query, on its tab or in the tree.
    pub fn rename(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(id) = self.query() else {
            return;
        };
        if self.name.as_deref() == Some(name.as_str()) {
            return;
        }
        self.name = Some(name.clone());
        self.filled = None;
        self.write = Some(workspace::change_queries(
            self.write.take(),
            "the name of a query",
            move |store| store.rename(id, &name).map(drop),
            |_, _| {},
            cx,
        ));
        cx.emit(TabEvent::Changed);
        cx.notify();
    }

    /// Delete Query… of the tree: the query goes once the tab closes.
    pub fn delete_on_close(&mut self) {
        self.delete_on_close = true;
    }

    /// The app filled a query tab and it shows that text still.
    fn untouched(&self, cx: &App) -> bool {
        self.filled == Some(text_hash(&self.text(cx)))
    }

    /// The canvas of Visual goes to its file without waiting for its second.
    fn keep_canvas(&self, cx: &mut App) {
        if let Some(visual) = self.visual() {
            visual.update(cx, |visual, cx| visual.keep_now(cx));
        }
    }

    /// On quit: what is still waiting for its second goes to disk now, before the app ends. A
    /// query's text is written whatever waits: a write queued earlier may not run, and the
    /// same text leaves the file alone.
    pub fn flush(&mut self, cx: &mut App) {
        self.keep_canvas(cx);
        if let Some(id) = self.query() {
            self.keep_text = None;
            if let Some(store) = workspace::queries_of(cx) {
                let (name, connection, text) =
                    (self.title(), self.record.connection, self.text(cx));
                let stamp = self.text_newest.stamp();
                if let Err(error) = stamp.write(|| store_text(&store, id, &name, connection, &text))
                {
                    tracing::error!("cannot keep the text of query {id}: {error}");
                }
            }
            return;
        }
        let Some(workspace) = workspace_of(cx) else {
            return;
        };
        if self.keep_text.take().is_none() {
            return;
        }
        let (id, text) = (self.record.id, self.text(cx));
        if self.keeps_text()
            && let Err(error) = self
                .text_newest
                .stamp()
                .write(|| workspace.save_tab(id, &text))
        {
            tracing::error!("cannot keep the text of tab {}: {error}", self.record.id);
        }
    }

    /// Fills a new tab (Select Rows, Copy to New Tab), with the cursor at the end; the text is
    /// kept as if typed.
    pub fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            editor.set_value(text.to_owned(), window, cx);
            editor.set_selected_range(text.len()..text.len(), cx);
        });
        self.edited(cx);
        self.keep_text_now(cx);
        self.filled = Some(text_hash(text));
    }

    /// The tab's file as kept in `tabs/` is no longer needed.
    fn drop_kept_text(&mut self, cx: &mut Context<Self>) {
        self.keep_text = None;
        let Some(workspace) = workspace_of(cx) else {
            return;
        };
        let id = self.record.id;
        self.write = Some(workspace::write(
            self.write.take(),
            "the text of a tab",
            move || workspace.remove_tab(id),
            cx,
        ));
    }

    /// The tab is closing: its session closes and its kept text goes. A query keeps its text,
    /// unless it has none, the app filled it and nobody changed it, or Delete Query… asked.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.stop_export();
        self.keep_canvas(cx);
        self.job = None;
        self.running = false;
        self.close_session(cx);
        let Some(id) = self.query() else {
            self.drop_kept_text(cx);
            return;
        };
        self.keep_text = None;
        // The tab goes away with its tasks: these writes must not go with it.
        if self.delete_on_close || self.untouched(cx) || self.is_empty(cx) {
            workspace::change_queries(
                self.write.take(),
                "the deletion of a query",
                move |store| store.delete(id).map(drop),
                |_, _| {},
                cx,
            )
            .detach();
            return;
        }
        // Typing the editor has not told of yet is written too; the same text is left alone.
        self.store_text(|_, _| {}, cx);
        if let Some(write) = self.write.take() {
            write.detach();
        }
    }

    /// Saved to `path` (Save, Save As): the tab is that file now, with nothing unsaved.
    pub fn saved_as(&mut self, path: PathBuf, stamp: FileStamp, bom: bool, cx: &mut Context<Self>) {
        self.record.kind = TabKind::File {
            path,
            unsaved: false,
            seen: Some(stamp),
        };
        self.bom = bom;
        self.drop_kept_text(cx);
        cx.emit(TabEvent::Changed);
        cx.notify();
    }

    pub fn bom(&self) -> bool {
        self.bom
    }

    /// Reload: the file's text replaces the tab's.
    pub fn reload(
        &mut self,
        text: String,
        bom: bool,
        stamp: FileStamp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cursor = self.editor.read(cx).cursor();
        self.editor.update(cx, |editor, cx| {
            let cursor = floor_char_boundary(&text, cursor);
            editor.set_value(text, window, cx);
            editor.set_selected_range(cursor..cursor, cx);
        });
        self.text_version += 1;
        self.plain_text = self.editor.read(cx).text().len() > PLAIN_TEXT_OVER;
        if let TabKind::File { path, .. } = &self.record.kind {
            self.saved_as(path.clone(), stamp, bom, cx);
        }
    }

    /// Keep Mine; or the file went away: the tab's text stays as unsaved changes, and the next save
    /// writes over the file.
    pub fn keep_mine(&mut self, stamp: Option<FileStamp>, cx: &mut Context<Self>) {
        if let TabKind::File { unsaved, seen, .. } = &mut self.record.kind {
            *unsaved = true;
            *seen = stamp;
        }
        self.keep_text = Some(Task::ready(()));
        self.keep_text_now(cx);
        cx.emit(TabEvent::Changed);
        cx.notify();
    }

    /// The tab runs on `connection` from now on; its session closes.
    pub fn set_connection(
        &mut self,
        connection: Option<ConnectionId>,
        kind: DbKind,
        cx: &mut Context<Self>,
    ) {
        if self.record.connection != connection {
            self.record.connection = connection;
            self.manual = None;
            self.close_session(cx);
            self.checks.forget_checks(&self.editor, cx);
            if let Some(id) = self.query() {
                self.write = Some(workspace::change_queries(
                    self.write.take(),
                    "the connection of a query",
                    move |store| store.set_connection(id, connection).map(drop),
                    |_, _| {},
                    cx,
                ));
            }
            cx.emit(TabEvent::Changed);
        }
        self.set_kind(kind, cx);
        self.suggest
            .update(cx, |suggest, cx| suggest.set_target(kind, connection, cx));
        cx.notify();
    }

    /// Highlighting and splitting follow the database of the connection.
    pub fn set_kind(&mut self, kind: DbKind, cx: &mut Context<Self>) {
        if self.kind == kind {
            return;
        }
        self.kind = kind;
        self.editor.update(cx, |editor, cx| {
            editor.set_highlighter(highlight::language(kind), cx)
        });
        self.marked = None;
        self.mark_statement(cx);
    }

    /// The connection changed or went away: the next run opens a new session. A run under way
    /// keeps the session until it ends.
    pub fn drop_session(&mut self, cx: &mut Context<Self>) {
        if self.running {
            self.stale = true;
        } else {
            self.job = None;
            self.close_session(cx);
        }
    }

    /// The connection was saved: the session closes, and Messages says so when there was one.
    pub fn settings_changed(&mut self, name: &str, cx: &mut Context<Self>) {
        if matches!(self.session, Session::Ready(..) | Session::Opening) {
            let text = t!("messages.settings_changed", name = name);
            self.results.push_line(Line::event(text.into(), false));
        }
        self.drop_session(cx);
        cx.notify();
    }

    /// On quit, for the window to close every session before the runtime stops.
    pub fn take_session(&mut self) -> Option<SessionHandle> {
        self.stop_export();
        self.job = None;
        self.running = false;
        match std::mem::replace(&mut self.session, Session::Closed) {
            Session::Ready(session, _) => Some(session),
            _ => None,
        }
    }

    fn close_session(&mut self, cx: &mut Context<Self>) {
        if matches!(self.session, Session::Ready(..)) {
            self.settle_saved(true, cx);
        }
        self.forget_transaction();
        if let Session::Ready(session, _) = std::mem::replace(&mut self.session, Session::Closed) {
            drop(cx.global::<EngineBridge>().spawn(session.close()));
        }
    }

    /// The statement Run runs gets a band; none while text is selected.
    fn mark_statement(&mut self, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let cursor = editor.cursor();
        let selecting = !editor.selected_range().is_empty();
        let key = (self.text_version, cursor, selecting);
        if self.marked == Some(key) {
            return;
        }
        self.marked = Some(key);
        (self.at, self.band) = if selecting || self.plain_text {
            (None, None)
        } else {
            let text = editor.value();
            match qd_sql::statement_at(&text, cursor, self.kind) {
                Some(statement) => (
                    Some(statement.range.clone()),
                    Some(Arc::new(Band::of(
                        &text,
                        whole_lines(&text, statement.range),
                    ))),
                ),
                None => (None, None),
            }
        };
        self.schedule_check(cx);
    }

    /// The server's product: of the session, else of the tree's connection.
    pub fn product(&self, cx: &App) -> Option<String> {
        match &self.session {
            Session::Ready(_, server) => Some(server.product.clone()),
            _ => self
                .record
                .connection
                .and_then(|id| Catalogs::get(id, cx))
                .and_then(|metadata| metadata.server())
                .map(|server| server.product),
        }
    }

    pub fn checks(&self) -> &Checks {
        &self.checks
    }

    /// The mark of the statement at the cursor.
    pub fn mark_at_cursor(&self) -> Option<&Mark> {
        self.checks.mark_of(self.at.as_ref()?)
    }

    /// A click on the error in the status bar: the cursor goes where the server says.
    pub fn go_to_mark(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.checks.edited(&self.editor, cx);
        if let Some(spot) = self.mark_at_cursor().map(Mark::spot) {
            self.select_text(spot, window, cx);
        }
    }

    fn may_check(&self, cx: &App) -> bool {
        self.table.is_none()
            && !self.plain_text
            && self.record.connection.is_some()
            && settings::get(cx).check_statements
    }

    /// A second after the typing or the cursor stops, the statement at the cursor is checked,
    /// unless it was as it is now.
    fn schedule_check(&mut self, cx: &mut Context<Self>) {
        if !self.may_check(cx) {
            self.checks.wait = None;
            return;
        }
        self.checks.wait = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(check::CHECK_AFTER).await;
            let _ = this.update(cx, |this, cx| this.check_now(cx));
        }));
    }

    fn check_now(&mut self, cx: &mut Context<Self>) {
        self.checks.wait = None;
        if !self.may_check(cx) {
            return;
        }
        let editor = self.editor.read(cx);
        if !editor.selected_range().is_empty() {
            return;
        }
        let text = editor.value();
        let Some(statement) = qd_sql::statement_at(&text, editor.cursor(), self.kind) else {
            return;
        };
        let range = statement.range;
        let sql = text[range.clone()].to_owned();
        if self.checks.knows(&range, &sql) {
            return;
        }
        let kind = self.kind;
        self.checks.ask(range.clone(), sql.clone());
        // Typing never opens the metadata connection: the tree does.
        let Some(metadata) = self.record.connection.and_then(|id| Catalogs::get(id, cx)) else {
            let not_connected = qd_core::Checked::Unchecked(qd_core::Unchecked::NotConnected);
            self.checks
                .answer((range, sql), not_connected, None, kind, &self.editor, cx);
            return;
        };
        let names = match &self.session {
            Session::Ready(session, _) => session.check_names(),
            _ => true,
        };
        let origin = self.checks.origin();
        let product = metadata.server().map(|server| server.product);
        let asked = {
            let (metadata, sql) = (metadata.clone(), sql.clone());
            cx.global::<EngineBridge>()
                .spawn(async move { metadata.check(origin, &sql, names).await })
        };
        self.checks.asking = Some(cx.spawn(async move |this, cx| {
            let Ok(checked) = asked.await else {
                return;
            };
            let lost = matches!(
                checked,
                qd_core::Checked::Unchecked(
                    qd_core::Unchecked::NotConnected | qd_core::Unchecked::ConnectionLost
                )
            );
            let _ = this.update(cx, |this, cx| {
                this.checks
                    .answer((range, sql), checked, product, kind, &this.editor, cx);
                cx.notify();
            });
            if !lost {
                return;
            }
            // Statements are checked once the connection is.
            let connected = cx.update(|cx| {
                cx.global::<EngineBridge>().spawn(async move {
                    let mut changes = metadata.changes();
                    while !metadata.is_connected() {
                        if changes.changed().await.is_err() {
                            return false;
                        }
                    }
                    true
                })
            });
            if connected.await.unwrap_or(false) {
                let _ = this.update(cx, |this, cx| this.schedule_check(cx));
            }
        }));
    }

    pub fn results(&self) -> &Results {
        &self.results
    }

    /// Find of the Result tab shown, made at its first `⌘F`.
    pub fn result_find(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ResultFind>> {
        if self.on_properties() {
            let properties = self.properties()?.clone();
            return properties.update(cx, |properties, cx| properties.result_find(window, cx));
        }
        if self.on_visual() {
            return None;
        }
        let Some(Shown::Slot(id)) = self.results.shown else {
            return None;
        };
        let slot = self.results.slot_mut(id)?;
        let table = slot.table.clone()?;
        let find = slot
            .find
            .get_or_insert_with(|| cx.new(|cx| ResultFind::new(table, window, cx)));
        Some(find.clone())
    }

    /// Find of the Result tab shown, while its bar is open.
    pub fn shown_find(&self, cx: &App) -> Option<Entity<ResultFind>> {
        if self.on_properties() {
            return self.properties()?.read(cx).shown_find(cx);
        }
        let Some(Shown::Slot(id)) = self.results.shown else {
            return None;
        };
        self.results
            .slot(id)?
            .find
            .clone()
            .filter(|find| find.read(cx).is_open())
    }

    pub fn confirming(&self) -> Option<&Confirming> {
        self.confirming.as_ref()
    }

    fn question(
        &mut self,
        confirm: Confirm,
        place: String,
        lines_before: usize,
        reply: Reply,
        cx: &mut Context<Self>,
    ) {
        self.confirming = Some(Confirming {
            confirm,
            place,
            lines_before,
            reply: Some(reply),
        });
        cx.emit(TabEvent::Confirm);
        cx.notify();
    }

    /// Run Anyway (`run`), Cancel, or Go to Line, which puts the cursor on the line of the first
    /// dangerous statement.
    pub fn answer(
        &mut self,
        run: bool,
        go_to_line: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut confirming) = self.confirming.take() else {
            return;
        };
        if go_to_line && let Some(first) = confirming.confirm.dangers().first() {
            let above = confirming.lines_before + first.line - 1;
            let text = self.editor.read(cx).value();
            let at = text.split_inclusive('\n').take(above).map(str::len).sum();
            self.select_text(at..at, window, cx);
        }
        match confirming.reply.take() {
            Some(Reply::Job(reply)) => {
                let _ = reply.send(run);
            }
            Some(Reply::Start(start)) => {
                let (work, saved, options) = *start;
                if run {
                    self.start(work, saved, options, Some(confirming.confirm), window, cx);
                } else {
                    self.not_run(NotRun::Cancelled, &work, None, cx);
                }
            }
            None => {}
        }
        cx.notify();
    }

    /// Lines of the editor above the text of `work`, while the editor still holds it.
    fn lines_before(&self, work: &Work, cx: &App) -> usize {
        let start = match work {
            Work::One { source, .. } => source
                .at
                .as_ref()
                .filter(|(_, version)| *version == self.text_version)
                .map(|(range, _)| range.start),
            Work::Script { at, .. } => at
                .filter(|(_, version)| *version == self.text_version)
                .map(|(start, _)| start),
        };
        let text = self.editor.read(cx).value();
        start
            .filter(|start| text.is_char_boundary(*start))
            .map_or(0, |start| text[..start].matches('\n').count())
    }

    /// Nothing of the run was sent. A run that had no session yet drops the Result tab it made
    /// while connecting; the results of an earlier run stay.
    fn not_run(&mut self, why: NotRun, work: &Work, slot: Option<u64>, cx: &mut Context<Self>) {
        let lines_before = self.lines_before(work, cx);
        let statements = match work {
            Work::Script {
                text,
                before,
                total,
                ..
            } => Some((
                *before,
                total.unwrap_or(before + qd_sql::split(text, self.kind).len()),
            )),
            Work::One { .. } => None,
        };
        let results = &mut self.results;
        if let Some(id) = slot {
            results.slots.retain(|slot| slot.id != id);
            results.renumber();
        }
        results.notice = None;
        results.shown = Some(Shown::Messages);
        let edit_connection =
            (!matches!((&why, statements), (NotRun::Blocked(_), Some(_)))).then_some(Field::Name);
        let stopped = match why {
            NotRun::Cancelled => {
                results.push_line(Line::event(t!("safety.cancelled").into(), false));
                cx.notify();
                return;
            }
            NotRun::Blocked(blocked) => {
                let line = lines_before + blocked.line;
                safety::blocked(&blocked, line, statements.is_some()).into()
            }
            NotRun::ReadOnlyFailed(text) => text,
        };
        match (work, statements) {
            (_, Some((ran, total))) => {
                results.push_summary(t!("script.done", ran = ran, total = total).into(), None);
            }
            (Work::One { source, .. }, None) => {
                let number = results.next_number();
                results.push_line(Line {
                    time: result::clock(),
                    number: Some(number),
                    head: source.head(self.kind),
                    result: t!("safety.not_run").into(),
                    detail: None,
                    error: true,
                    source: Some(source.clone()),
                    slot: None,
                });
            }
            (Work::Script { .. }, None) => {}
        }
        results.set_notice(Notice {
            text: stopped,
            detail: None,
            also: None,
            error: None,
            resume: None,
            edit_connection,
            look: None,
            reveal: None,
        });
        results.error = true;
        cx.notify();
    }

    /// Runs on `saved`, the tab's connection, opening the session first when there is none,
    /// with `options`.
    pub fn run(
        &mut self,
        mode: RunMode,
        saved: SavedConnection,
        options: SessionOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.running {
            return;
        }
        if self.table.is_some() {
            self.run_table(saved, options, window, cx);
            return;
        }
        if let Some(work) = self.work(mode, cx) {
            self.start(work, saved, options, None, window, cx);
        }
    }

    /// Data with the text of its fields: text that does not fit is not sent, and the line under the
    /// fields says why.
    fn run_table(
        &mut self,
        saved: SavedConnection,
        options: SessionOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((namespace, relation, _)) = self.table_relation() else {
            return;
        };
        let (namespace, relation) = (namespace.to_owned(), relation.to_owned());
        let kind = self.kind;
        let err = color(tokens(cx).err);
        let Some(table) = &mut self.table else {
            return;
        };
        let query = table.query(&namespace, &relation, cx);
        match qd_sql::table_select(&query, kind) {
            Err(problem) => {
                let text = match problem.field {
                    FilterField::Where => &query.filter,
                    FilterField::OrderBy => &query.order,
                };
                let (sentence, open_in_editor) = table_data::problem_text(text, &problem);
                let problem = Problem {
                    text: sentence.into(),
                    at: Some((problem.field, table_data::problem_range(text, &problem))),
                    open_in_editor,
                };
                table.set_problem(Some(problem), err, cx);
                cx.notify();
            }
            Ok(select) => {
                table.set_problem(None, err, cx);
                table.ran = true;
                let work = Work::One {
                    source: Source {
                        text: select.sql.clone(),
                        at: None,
                    },
                    replace: None,
                    table: Some(query.clone()),
                };
                table.sent = Some(Sent { query, select });
                self.start(work, saved, options, None, window, cx);
            }
        }
    }

    /// A field of Data changed: the workspace keeps its text, and the line under the fields goes.
    fn field_edited(&mut self, which: FilterField, cx: &mut Context<Self>) {
        let err = color(tokens(cx).err);
        let Some(table) = &mut self.table else {
            return;
        };
        let text = table.field(which).text(cx);
        if let TabKind::Table { filter, order, .. } = &mut self.record.kind {
            let kept = match which {
                FilterField::Where => filter,
                FilterField::OrderBy => order,
            };
            if *kept != text {
                *kept = text;
                cx.emit(TabEvent::Changed);
            }
        }
        if table.problem.is_some() {
            table.set_problem(None, err, cx);
        }
        cx.notify();
    }

    /// Opens `which` as the box over the grid, or brings it back to one line; one field is open at
    /// a time. Open, the text wraps; on one line it scrolls sideways with the caret.
    pub(crate) fn set_expanded(
        &mut self,
        which: FilterField,
        expanded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(table) = &mut self.table else {
            return;
        };
        let next = match (expanded, table.expanded) {
            (true, _) => Some(which),
            (false, Some(open)) if open == which => None,
            (false, open) => open,
        };
        if next == table.expanded {
            return;
        }
        let before = std::mem::replace(&mut table.expanded, next);
        for field in [before, next].into_iter().flatten() {
            let editor = table.field(field).editor.clone();
            let wrap = next == Some(field);
            editor.update(cx, |editor, cx| {
                editor.set_soft_wrap(wrap, window, cx);
                if editor.focus_handle(cx).is_focused(window) {
                    let caret = editor.cursor_position();
                    editor.set_cursor_position(caret, window, cx);
                }
            });
        }
        cx.notify();
    }

    /// The focus left a field of Data: an open box closes, and the field shows its text from the
    /// start again, cut with `…`.
    fn field_left(&mut self, which: FilterField, window: &mut Window, cx: &mut Context<Self>) {
        self.set_expanded(which, false, window, cx);
        if let Some(table) = &self.table {
            table.field(which).editor.update(cx, |editor, cx| {
                editor.set_scroll_offset(point(px(0.), px(0.)), cx)
            });
        }
    }

    /// A run of Data failed: the line under the fields says why, the place the server named marked
    /// in its field, and the grid shows again the rows it showed before.
    fn table_failed(&mut self, error: &Error, cx: &mut Context<Self>) {
        self.connection_lost(error);
        let kind = self.kind;
        let err = color(tokens(cx).err);
        let Some(table) = &mut self.table else {
            return;
        };
        let text: String = match error {
            Error::TableDataRefused(db) => t!("data.refused", reason = db.message.trim()).into(),
            Error::Cancelled => t!("data.cancelled").into(),
            Error::Database(db) => db.message.trim().to_owned(),
            other => result::error_text(other),
        };
        let position = match error {
            Error::Database(db) | Error::TableDataRefused(db) => db.position,
            _ => None,
        };
        let at = position
            .zip(table.sent.as_ref())
            .and_then(|(position, sent)| {
                let (field, byte) = sent.select.field_at(position)?;
                let text = match field {
                    FilterField::Where => &sent.query.filter,
                    FilterField::OrderBy => &sent.query.order,
                };
                Some((field, table_data::mark_at(text, byte, kind)))
            });
        let problem = Problem {
            text: text.into(),
            at,
            open_in_editor: false,
        };
        table.set_problem(Some(problem), err, cx);
        let previous = std::mem::take(&mut table.previous);
        let failed = std::mem::replace(&mut self.results.slots, previous);
        let closing = self.results.close(&failed);
        drop(failed);
        let bridge = cx.global::<EngineBridge>();
        for run in closing {
            drop(bridge.spawn(async move { run.close().await }));
        }
        self.results.renumber();
        self.results.shown = self.results.slots.first().map(|slot| Shown::Slot(slot.id));
        self.results.notice = None;
        cx.notify();
    }

    /// What Run would run in `mode`; `None` for nothing.
    fn work(&self, mode: RunMode, cx: &App) -> Option<Work> {
        if let (Some((namespace, relation, _)), Some(table)) = (self.table_relation(), &self.table)
        {
            let query = table.query(namespace, relation, cx);
            let text = match qd_sql::table_select(&query, self.kind) {
                Ok(select) => select.sql,
                Err(_) => table_tab::select_sql(namespace, relation, self.kind),
            };
            return Some(Work::One {
                source: Source { text, at: None },
                replace: None,
                table: Some(query),
            });
        }
        let editor = self.editor.read(cx);
        let text = editor.value().to_string();
        let selection = editor.selected_range();
        let cursor = editor.cursor();
        let version = self.text_version;
        let work = match (mode, selection.is_empty()) {
            (RunMode::Statement, false) => Work::One {
                source: Source {
                    text: text[selection.clone()].to_owned(),
                    at: Some((selection, version)),
                },
                replace: None,
                table: None,
            },
            (RunMode::Script, false) => Work::Script {
                text: text[selection.clone()].to_owned(),
                at: Some((selection.start, version)),
                before: 0,
                total: None,
            },
            (RunMode::Statement, true) => {
                let statement = qd_sql::statement_at(&text, cursor, self.kind)?;
                Work::One {
                    source: Source {
                        text: statement.text(&text).to_owned(),
                        at: Some((statement.range, version)),
                    },
                    replace: None,
                    table: None,
                }
            }
            (RunMode::Script, true) => Work::Script {
                text,
                at: Some((0, version)),
                before: 0,
                total: None,
            },
        };
        let empty = match &work {
            Work::One { source, .. } => source.text.trim().is_empty(),
            Work::Script { text, .. } => text.trim().is_empty(),
        };
        (!empty).then_some(work)
    }

    pub fn would_run(&self, mode: RunMode, cx: &App) -> bool {
        self.work(mode, cx).is_some()
    }

    /// The statement Run would run alone in `mode`; `None` for a script or nothing.
    pub fn statement_to_run(&self, mode: RunMode, cx: &App) -> Option<String> {
        match self.work(mode, cx)? {
            Work::One { source, .. } => Some(source.text),
            Work::Script { .. } => None,
        }
    }

    /// The results with cells not saved that a step would remove.
    pub fn edits_at_stake(&self, removes: Removes, cx: &App) -> Option<AtStake> {
        let removed = |slot: &Slot| match removes {
            Removes::All => true,
            Removes::Unpinned => slot.pinned.is_none(),
            Removes::OthersOf(id) => slot.id != id && slot.pinned.is_none(),
            Removes::GroupOf(id) => self
                .results
                .slot(id)
                .is_some_and(|again| again.group == slot.group),
            Removes::Only(id) => slot.id == id,
        };
        let slots: Vec<&Slot> = self
            .results
            .slots
            .iter()
            .filter(|slot| removed(slot))
            .filter(|slot| {
                slot.table
                    .as_ref()
                    .is_some_and(|table| !table.read(cx).delegate().edit.is_empty())
            })
            .collect();
        let named = slots
            .iter()
            .find(|slot| self.results.shown == Some(Shown::Slot(slot.id)))
            .or(slots.first())?;
        let grid = named.table.as_ref()?.read(cx).delegate();
        let table = match &grid.edit.state {
            Editability::Yes(target) => target.table.clone(),
            _ => String::new(),
        };
        Some(AtStake {
            slot: named.id,
            table,
            rows: grid.edit.counts().0,
            source: named.source.text.clone(),
            slots: slots.iter().map(|slot| slot.id).collect(),
        })
    }

    /// Rows with cells not saved, in every result of the tab.
    pub fn unsaved_rows(&self, cx: &App) -> usize {
        self.results
            .slots
            .iter()
            .filter_map(|slot| slot.table.as_ref())
            .map(|table| table.read(cx).delegate().edit.counts().0)
            .sum()
    }

    /// Discard Edits of the question before a result goes: the cells not saved of `slots` go.
    pub fn discard_slots(&mut self, slots: &[u64], cx: &mut Context<Self>) {
        for id in slots {
            if let Some(table) = self.results.slot(*id).and_then(|slot| slot.table.clone()) {
                table.update(cx, ResultGrid::discard_edits);
            }
        }
        cx.notify();
    }

    /// Run Again of a Result tab: its statement alone; the result takes the same tab.
    pub fn run_again(
        &mut self,
        slot: u64,
        saved: SavedConnection,
        options: SessionOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(source) = self.results.slot(slot).map(|slot| slot.source.clone()) {
            let work = Work::One {
                source,
                replace: Some(slot),
                table: None,
            };
            self.start(work, saved, options, None, window, cx);
        }
    }

    /// Continue from Statement N: the script from the statement after the error.
    pub fn resume(
        &mut self,
        saved: SavedConnection,
        options: SessionOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(resume) = self
            .results
            .notice
            .as_ref()
            .and_then(|notice| notice.resume.clone())
        else {
            return;
        };
        let work = Work::Script {
            text: resume.text,
            at: resume.at,
            before: resume.before,
            total: Some(resume.total),
        };
        self.start(work, saved, options, None, window, cx);
    }

    /// `confirmed`: the user said Run Anyway to the question about this text.
    fn start(
        &mut self,
        work: Work,
        saved: SavedConnection,
        options: SessionOptions,
        confirmed: Option<Confirm>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.running || self.confirming.is_some() {
            return;
        }
        let plain = plain_work(&work, self.kind);
        // With a session, the check comes before anything changes: a run that sends nothing leaves
        // the results of the last one.
        if confirmed.is_none()
            && let Session::Ready(session, _) = &self.session
        {
            match session.check(work.text()) {
                Check::Ok => {}
                Check::Blocked(blocked) => {
                    self.not_run(NotRun::Blocked(blocked), &work, None, cx);
                    return;
                }
                Check::NeedsConfirm(confirm) => {
                    let lines_before = self.lines_before(&work, cx);
                    let place = saved.name.clone();
                    let reply = Reply::Start(Box::new((work, saved, options)));
                    self.question(confirm, place, lines_before, reply, cx);
                    return;
                }
            }
        }
        // A new session gets the limit of `options`; an open one keeps its own.
        if !matches!(self.session, Session::Ready(..)) {
            self.session_idle = options.idle_close;
        }
        self.results.idle_close = self.session_idle;
        // Data keeps the rows it shows until the next read has its own.
        if matches!(work, Work::One { table: Some(_), .. })
            && let Some(table) = &mut self.table
        {
            let shown = std::mem::take(&mut self.results.slots);
            for old in std::mem::replace(&mut table.previous, shown) {
                release(&old, cx);
            }
        }
        let replaced = match &work {
            Work::One {
                replace: Some(id), ..
            } => self.results.slot(*id).map(|slot| slot.group),
            _ => None,
        };
        for slot in &self.results.slots {
            let goes = match replaced {
                Some(group) => slot.group == group,
                None => slot.pinned.is_none(),
            };
            if goes {
                release(slot, cx);
            }
        }
        self.checks.forget_runs(&self.editor, cx);
        self.cancelling = false;
        let results = &mut self.results;
        results.notice = None;
        results.error = false;
        results.summary = None;
        results.picked = None;
        results.follow = false;
        let mut closing = Vec::new();
        let one = match &work {
            Work::One {
                source, replace, ..
            } => {
                let group = results.next_id();
                let kept = replace.and_then(|id| results.slot(id).map(|slot| (id, slot.group)));
                let id = match kept {
                    Some((id, old)) => {
                        let mut kept = Vec::new();
                        let mut gone = Vec::new();
                        for slot in std::mem::take(&mut results.slots) {
                            if slot.group == old && slot.id != id {
                                gone.push(slot);
                            } else {
                                kept.push(slot);
                            }
                        }
                        closing.extend(results.close(&gone));
                        if let Some(slot) = kept.iter().find(|slot| slot.id == id) {
                            closing.extend(results.close(std::slice::from_ref(slot)));
                        }
                        // The session closes them when the statement runs again.
                        let number = results.coming_number();
                        for slot in &mut kept {
                            if slot.id != id && !slot.is_final() {
                                slot.closed_by = Some(ClosedBy::Statement(number));
                            }
                        }
                        results.slots = kept;
                        let idle_close = results.idle_close;
                        // A pinned tab keeps its title; another is named as a new one is.
                        let pinned_name = results
                            .slot(id)
                            .filter(|slot| slot.pinned.is_some())
                            .map(|slot| slot.name.clone());
                        if let Some(slot) = results.slot_mut(id) {
                            slot.name = None;
                        }
                        let name =
                            pinned_name.unwrap_or_else(|| results.name_of(&source.text, self.kind));
                        if let Some(slot) = results.slot_mut(id) {
                            let (place, pinned, number) = (slot.place, slot.pinned, slot.number);
                            *slot = Slot::new(id, group, source.clone(), 1, idle_close);
                            (slot.place, slot.pinned, slot.number) = (place, pinned, number);
                            slot.name = name;
                        }
                        id
                    }
                    None => {
                        closing.extend(results.drop_unpinned());
                        let id = results.next_id();
                        let mut slot = Slot::new(id, group, source.clone(), 1, results.idle_close);
                        slot.name = results.name_of(&source.text, self.kind);
                        results.slots.push(slot);
                        id
                    }
                };
                results.renumber();
                results.shown = Some(Shown::Slot(id));
                Some((id, group))
            }
            Work::Script { .. } => {
                closing.extend(results.drop_unpinned());
                results.shown = Some(Shown::Messages);
                results.follow = true;
                None
            }
        };
        let bridge = cx.global::<EngineBridge>();
        for run in closing {
            drop(bridge.spawn(async move { run.close().await }));
        }

        let session = match &self.session {
            Session::Ready(session, _) => Some(session.clone()),
            _ => None,
        };
        if session.is_some() {
            self.plain_reads &= plain;
        }
        let reconnect = matches!(self.session, Session::Lost);
        let read_only = saved.config.read_only;
        let name: SharedString = saved.name.clone().into();
        let ssh = through(&saved);
        let check_when_open = confirmed.is_none() && session.is_none();
        let opening = session.is_none().then(|| {
            self.session = Session::Opening;
            self.forget_transaction();
            let options = SessionOptions {
                manual_commit: self.manual.unwrap_or(options.manual_commit),
                ..options
            };
            self.results.progress = Some(Progress::Connecting(name.clone(), ssh.clone()));
            if let Some(slot) = one.and_then(|(id, _)| self.results.slot_mut(id)) {
                slot.phase = Phase::Connecting(name.clone());
            }
            let share = Catalogs::of(&saved, cx);
            connect::open_session(
                saved.config.clone(),
                Credentials::saved(&saved),
                Some(share),
                options,
                cx,
            )
        });
        let config = saved.config.clone();
        let runtime = cx.global::<EngineBridge>().runtime();
        let changes_schema = changes_schema(&work, self.kind);
        let connection = saved.id;
        // Data of a table tab is a statement the user wrote when a field has text.
        let written = match &work {
            Work::One {
                table: Some(query), ..
            } => !query.filter.trim().is_empty() || !query.order.trim().is_empty(),
            _ => self.table.is_none(),
        };
        let recorder = written
            .then(|| Recorder::new(HistoryTarget::of(&saved), cx))
            .flatten();
        self.running = true;
        self.run_started = Some(Instant::now());
        cx.emit(TabEvent::RunStarted);
        let script = matches!(work, Work::Script { .. });
        let shown_slot = one.map(|(id, _)| id);
        self.job = Some(cx.spawn_in(window, async move |this, cx| {
            let session = match (session, opening) {
                (Some(session), _) => session,
                (None, Some(opening)) => match opening.await {
                    Ok((session, _)) => {
                        let kept = session.clone();
                        let _ = this.update(cx, |this, cx| {
                            this.opened(kept, reconnect, read_only, &name, ssh.as_deref(), cx);
                            this.plain_reads &= plain;
                        });
                        session
                    }
                    Err(failure) => {
                        let _ = this.update(cx, |this, cx| {
                            this.session = Session::Closed;
                            let slot = one.map(|(id, _)| id);
                            if let Some(text) =
                                safety::read_only_failed(&name, failure.reason.as_ref())
                            {
                                this.not_run(NotRun::ReadOnlyFailed(text.into()), &work, slot, cx);
                                this.finish(cx);
                                return;
                            }
                            this.not_connected(failure, &config, slot, cx);
                            this.end_run(script, slot, cx);
                        });
                        return;
                    }
                },
                (None, None) => return,
            };
            let mut confirmed = confirmed;
            if check_when_open {
                let slot = one.map(|(id, _)| id);
                match session.check(work.text()) {
                    Check::Ok => {}
                    Check::Blocked(blocked) => {
                        let _ = this.update(cx, |this, cx| {
                            this.not_run(NotRun::Blocked(blocked), &work, slot, cx);
                            this.finish(cx);
                        });
                        return;
                    }
                    Check::NeedsConfirm(confirm) => {
                        let (reply, answer) = oneshot::channel();
                        let asked = this.update(cx, |this, cx| {
                            this.results.progress = None;
                            let lines_before = this.lines_before(&work, cx);
                            let reply = Reply::Job(reply);
                            this.question(
                                confirm.clone(),
                                name.to_string(),
                                lines_before,
                                reply,
                                cx,
                            );
                        });
                        if asked.is_err() {
                            return;
                        }
                        if !answer.await.unwrap_or(false) {
                            let _ = this.update(cx, |this, cx| {
                                this.not_run(NotRun::Cancelled, &work, slot, cx);
                                this.finish(cx);
                            });
                            return;
                        }
                        confirmed = Some(confirm);
                    }
                }
            }
            match work {
                Work::One { source, table, .. } => {
                    if let Some(slot) = one {
                        let send = Send {
                            source,
                            confirmed,
                            table,
                        };
                        run_one(&this, session, send, slot, recorder, runtime, cx).await;
                    }
                }
                Work::Script {
                    text,
                    at,
                    before,
                    total,
                } => {
                    let script = ScriptWork {
                        text,
                        at,
                        before,
                        total,
                    };
                    run_script(&this, session, script, confirmed, recorder, runtime, cx).await;
                }
            }
            let _ = this.update(cx, |this, cx| {
                // Once the run stops, a script too.
                if changes_schema && let Some(metadata) = Catalogs::get(connection, cx) {
                    metadata.invalidate();
                }
                this.end_run(script, shown_slot, cx)
            });
        }));
        cx.notify();
    }

    /// The session is open: Messages says so.
    fn opened(
        &mut self,
        session: SessionHandle,
        reconnect: bool,
        read_only: bool,
        name: &str,
        through: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let server = session.server().clone();
        self.follow_transaction(&session, cx);
        self.session = Session::Ready(session, server);
        self.sessions += 1;
        self.plain_reads = true;
        let text = match (reconnect, read_only, through) {
            (false, false, None) => t!("messages.connected", name = name),
            (false, true, None) => t!("messages.connected_read_only", name = name),
            (true, false, None) => t!("messages.reconnected", name = name),
            (true, true, None) => t!("messages.reconnected_read_only", name = name),
            (false, false, Some(ssh)) => t!("messages.connected_through", name = name, ssh = ssh),
            (false, true, Some(ssh)) => {
                t!(
                    "messages.connected_through_read_only",
                    name = name,
                    ssh = ssh
                )
            }
            (true, false, Some(ssh)) => {
                t!("messages.reconnected_through", name = name, ssh = ssh)
            }
            (true, true, Some(ssh)) => {
                t!(
                    "messages.reconnected_through_read_only",
                    name = name,
                    ssh = ssh
                )
            }
        };
        self.results.push_line(Line::event(text.into(), false));
        cx.notify();
    }

    /// "Could not connect: …" in Messages, and in the result of a single statement. An error with a
    /// way out goes to Messages with it, as a run the read-only flag stopped: its second line, or
    /// Edit Connection… at the SSH secret to save.
    fn not_connected(
        &mut self,
        failure: Failure,
        config: &ConnectionConfig,
        slot: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let text: SharedString = t!("connection.not_connected", reason = failure.reason).into();
        self.results.push_line(Line::event(text.clone(), true));
        self.results.error = true;
        let (detail, edit_connection) = match failure.error.as_deref() {
            Some(Error::SshSecretMissing { hop, secret }) => {
                (None, Some(hint::secret_field(*hop, secret, config)))
            }
            Some(error) => (hint::of(error, config).and_then(|hint| hint.text), None),
            None => (None, None),
        };
        let results = &mut self.results;
        let way_out = detail.is_some() || edit_connection.is_some();
        match slot
            .filter(|_| !way_out)
            .and_then(|id| results.slot_mut(id))
        {
            Some(slot) => slot.phase = Phase::Failed(text),
            None => {
                if let Some(id) = slot.filter(|_| way_out) {
                    results.slots.retain(|slot| slot.id != id);
                    results.renumber();
                    results.shown = Some(Shown::Messages);
                }
                results.set_notice(Notice {
                    text,
                    detail,
                    also: None,
                    error: None,
                    resume: None,
                    edit_connection,
                    look: None,
                    reveal: None,
                });
            }
        }
        cx.notify();
    }

    /// Opens a session with nothing to run, for Save of edited cells. [`TabEvent::Opened`] follows
    /// when it opens.
    pub fn connect(
        &mut self,
        saved: SavedConnection,
        options: SessionOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.running || matches!(self.session, Session::Ready(..)) {
            return;
        }
        let reconnect = matches!(self.session, Session::Lost);
        let read_only = saved.config.read_only;
        let name: SharedString = saved.name.clone().into();
        let ssh = through(&saved);
        self.session_idle = options.idle_close;
        self.results.idle_close = self.session_idle;
        self.session = Session::Opening;
        self.forget_transaction();
        let options = SessionOptions {
            manual_commit: self.manual.unwrap_or(options.manual_commit),
            ..options
        };
        self.results.progress = Some(Progress::Connecting(name.clone(), ssh.clone()));
        let share = Catalogs::of(&saved, cx);
        let opening = connect::open_session(
            saved.config.clone(),
            Credentials::saved(&saved),
            Some(share),
            options,
            cx,
        );
        self.running = true;
        self.cancelling = false;
        self.opening_only = true;
        self.job = Some(cx.spawn_in(window, async move |this, cx| {
            let opened = opening.await;
            let _ = this.update(cx, |this, cx| {
                let ok = match opened {
                    Ok((session, _)) => {
                        this.opened(session, reconnect, read_only, &name, ssh.as_deref(), cx);
                        true
                    }
                    Err(failure) => {
                        this.session = Session::Closed;
                        let text: SharedString =
                            t!("connection.not_connected", reason = failure.reason).into();
                        this.results.push_line(Line::event(text.clone(), true));
                        this.results.error = true;
                        if let Some(table) = this.shown_table() {
                            table.update(cx, |table, cx| {
                                table.delegate_mut().edit.notice = Some(EditNotice {
                                    tone: Tone::Err,
                                    text,
                                    discard: false,
                                });
                                cx.notify();
                            });
                        }
                        false
                    }
                };
                this.finish(cx);
                cx.emit(if ok {
                    TabEvent::Opened
                } else {
                    TabEvent::SaveEnded(false)
                });
            });
        }));
        cx.notify();
    }

    /// The run's job ended: [`TabEvent::RunEnded`] tells how, unless Cancel ended it.
    fn end_run(&mut self, script: bool, slot: Option<u64>, cx: &mut Context<Self>) {
        let ended = (!self.cancelling)
            .then(|| self.run_end(script, slot))
            .flatten();
        self.finish(cx);
        if let Some(ended) = ended {
            cx.emit(TabEvent::RunEnded(ended));
        }
    }

    fn run_end(&self, script: bool, slot: Option<u64>) -> Option<RunEnd> {
        let results = &self.results;
        if results.error {
            let line = results.lines.iter().rev().find(|line| line.error)?;
            let reason = if line.result.is_empty() {
                &line.head
            } else {
                &line.result
            };
            return Some(RunEnd::Failed(reason.to_string()));
        }
        let outcome = if script {
            results.summary.as_ref()?.to_string()
        } else {
            result::outcome(results.slot(slot?)?.status.as_ref()?)?
        };
        Some(RunEnd::Finished {
            time: result::time(self.run_started?.elapsed()),
            outcome,
        })
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        self.running = false;
        self.opening_only = false;
        self.note_transaction(false, None, cx);
        self.settle_saved(false, cx);
        if std::mem::take(&mut self.stale) {
            self.close_session(cx);
        }
        self.cancelling = false;
        self.results.progress = None;
        self.job = None;
        cx.notify();
    }

    /// Cancel (4): before the session is open it gives up the connection; then it stops the
    /// statement on the server, and the script with it.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if !self.running || self.exporting.as_ref().is_some_and(|e| e.holds_tab) {
            self.cancel_export(cx);
            return;
        }
        match &self.session {
            Session::Opening => {
                self.session = Session::Closed;
                let saving = self.opening_only;
                if !saving {
                    drop(self.results.drop_unpinned());
                }
                self.finish(cx);
                if saving {
                    cx.emit(TabEvent::SaveEnded(false));
                }
            }
            Session::Ready(session, _) => {
                self.cancelling = true;
                let session = session.clone();
                drop(
                    cx.global::<EngineBridge>()
                        .spawn(async move { session.cancel().await }),
                );
                cx.notify();
            }
            Session::Closed | Session::Lost => {}
        }
    }

    pub fn is_cancelling(&self) -> bool {
        self.cancelling
    }

    /// Cancel of the export's line: the export stops, whatever else the tab runs. Its statement
    /// stops on the server where it runs.
    pub fn cancel_export(&mut self, cx: &mut Context<Self>) {
        let Some(exporting) = &mut self.exporting else {
            return;
        };
        exporting.shared.stop.store(true, Ordering::Relaxed);
        exporting.stopping = true;
        // From memory the session may still read another result, which a cancel would close.
        let reading = match (&exporting.own, &self.session) {
            (Some(own), _) => Some(own.clone()),
            (None, Session::Ready(session, _)) if exporting.again && exporting.holds_tab => {
                Some(Reading::Session(session.clone()))
            }
            _ => None,
        };
        if exporting.holds_tab {
            self.cancelling = true;
        }
        if let Some(reading) = reading {
            drop(cx.global::<EngineBridge>().spawn(reading.cancel()));
        }
        cx.notify();
    }

    pub fn show(&mut self, shown: Shown, cx: &mut Context<Self>) {
        self.results.shown = Some(shown);
        self.results.follow = false;
        cx.notify();
    }

    /// × of a Result tab: its rows go, and the memory with them.
    pub fn close_slot(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(ix) = self.results.slots.iter().position(|slot| slot.id == id) else {
            return;
        };
        let slot = self.results.slots.remove(ix);
        release(&slot, cx);
        if !slot.is_final()
            && let Some(run) = slot.run().cloned()
        {
            drop(
                cx.global::<EngineBridge>()
                    .spawn(async move { run.close().await }),
            );
        }
        if self.results.shown == Some(Shown::Slot(id)) {
            let next = self
                .results
                .slots
                .get(ix)
                .or_else(|| ix.checked_sub(1).and_then(|ix| self.results.slots.get(ix)));
            self.results.shown = match next {
                Some(slot) => Some(Shown::Slot(slot.id)),
                None if self.results.has_lines() => Some(Shown::Messages),
                None => None,
            };
        }
        cx.notify();
    }

    /// Pin Result, Unpin Result.
    pub fn pin_slot(&mut self, id: u64, pinned: bool, cx: &mut Context<Self>) {
        self.results.pin(id, pinned);
        cx.notify();
    }

    /// Close Other Results: every Result tab but `id` and the pinned ones.
    pub fn close_other_slots(&mut self, id: u64, cx: &mut Context<Self>) {
        let others: Vec<u64> = self
            .results
            .slots
            .iter()
            .filter(|slot| slot.id != id && slot.pinned.is_none())
            .map(|slot| slot.id)
            .collect();
        for other in others {
            self.close_slot(other, cx);
        }
        self.results.shown = Some(Shown::Slot(id));
        cx.notify();
    }

    /// What `Cmd+C`, Copy and Copy with Headers of the grid put on the clipboard, and what they
    /// took.
    pub fn copy_text(&self, headers: bool, cx: &App) -> Option<(String, Pick)> {
        if self.on_properties() {
            return self.properties()?.read(cx).copy_text(headers, cx);
        }
        if self.on_visual() {
            return None;
        }
        let table = self.results.shown_slot()?.table.as_ref()?.read(cx);
        let pick = ResultGrid::pick(table)?;
        Some((table.delegate().copy_text(&pick, headers), pick))
    }

    /// Go to Error: the underlined name, else the whole statement.
    pub fn go_to_error(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(error) = self
            .results
            .notice
            .as_ref()
            .and_then(|notice| notice.error.clone())
        else {
            return;
        };
        // The text may have changed since the editor last told the tab, in this same update.
        self.checks.edited(&self.editor, cx);
        let underlined = error.token.as_ref().and_then(|_| {
            self.checks
                .ran()
                .and_then(|mark| mark.error())
                .and_then(|(_, token)| token.cloned())
        });
        if let Some(range) = underlined.or_else(|| self.locate(&error.statement, cx)) {
            self.select_text(range, window, cx);
        }
    }

    /// A click on a line of Messages selects its statement in the editor.
    pub fn pick_line(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.results.picked = Some(ix);
        let source = self
            .results
            .lines
            .get(ix)
            .and_then(|line| line.source.clone());
        if let Some(range) = source.and_then(|source| self.locate(&source, cx)) {
            self.select_text(range, window, cx);
        }
        cx.notify();
    }

    /// Where `source` is in the editor now: where it ran, while the text there is the same.
    fn locate(&self, source: &Source, cx: &App) -> Option<Range<usize>> {
        let (range, version) = source.at.clone()?;
        if version == self.text_version {
            return Some(range);
        }
        let text = self.editor.read(cx).value();
        (text.get(range.clone()) == Some(source.text.as_str())).then_some(range)
    }

    fn select_text(&mut self, range: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(range, cx);
            editor.focus(window, cx);
        });
    }

    fn connection_lost(&mut self, error: &Error) {
        if matches!(
            error,
            Error::ConnectionLost { .. } | Error::TransactionLost { .. }
        ) {
            self.session = Session::Lost;
        }
    }

    /// An error of `source`: underlined when the server says where (PostgreSQL), and for a
    /// statement run alone, the message under Messages (4).
    fn on_error(
        &mut self,
        error: &Error,
        source: &Source,
        alone: bool,
        cx: &mut Context<Self>,
    ) -> ErrorAt {
        self.connection_lost(error);
        self.results.error = true;
        let mut token = None;
        if let Some(range) = self.locate(source, cx) {
            token = result::error_byte(error, &source.text).map(|at| {
                let local = result::token_at(&source.text, at, self.kind);
                range.start + local.start..range.start + local.end
            });
            self.checks.ran_into(
                range,
                source.text.clone(),
                error.clone(),
                token.clone(),
                &self.editor,
                cx,
            );
        }
        let at = ErrorAt {
            statement: source.clone(),
            token: token.clone(),
        };
        if alone {
            let mut text = result::error_text(error);
            if let Some(token) = &token {
                let (line, column) =
                    result::line_column(&self.editor.read(cx).value(), token.start);
                text = format!("{text} {}", t!("result.at", line = line, column = column));
            }
            let lost = matches!(error, Error::TransactionLost { .. });
            self.results.set_notice(Notice {
                text: text.into(),
                detail: result::error_detail(error),
                also: None,
                error: (!lost).then(|| at.clone()),
                resume: None,
                edit_connection: None,
                look: None,
                reveal: None,
            });
            self.results.shown = Some(Shown::Messages);
        }
        at
    }

    /// The run of a statement has its first rows, or ended: it gets a Result tab when it has rows,
    /// and a line in Messages. Gives the slot of its rows.
    #[allow(clippy::too_many_arguments)]
    fn settled(
        &mut self,
        slot: Option<u64>,
        group: u64,
        number: usize,
        source: &Source,
        run: Run,
        status: RunStatus,
        alone: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Option<u64>, Option<ErrorAt>) {
        let rows = matches!(status.outcome, Some(Outcome::Rows { .. }));
        let id = match slot {
            Some(id) => Some(id),
            None if rows => {
                let id = self.results.next_id();
                let mut slot =
                    Slot::new(id, group, source.clone(), number, self.results.idle_close);
                slot.number = Some(self.results.unpinned() + 1);
                slot.name = self.results.name_of(&source.text, self.kind);
                slot.place = self.results.next_place(group);
                self.results.slots.push(slot);
                if alone {
                    self.results.renumber();
                    self.relabel_lines();
                }
                if alone || self.results.follow {
                    self.results.shown = Some(Shown::Slot(id));
                    self.results.follow = false;
                }
                Some(id)
            }
            None => None,
        };
        if let Some(id) = id {
            let table = rows.then(|| {
                let mut grid = ResultGrid::new(run.buffer().clone(), Some(run.clone()));
                grid.served = self.served(grid.columns(), cx);
                let place = self.results.slot(id).map_or(0, |slot| slot.place);
                self.results.pin_again(place, &mut grid);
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
                let events = cx.subscribe_in(
                    &table,
                    window,
                    |this, table, event: &TableEvent, window, cx| {
                        table.update(cx, |table, cx| {
                            result::follow_table(event, table);
                            cx.notify();
                        });
                        if let TableEvent::DoubleClickedCell(row, col) = event {
                            let grid = table.read(cx).delegate();
                            let row = grid.row_at(*row);
                            if let Some(col) = grid.result_col(*col) {
                                this.edit_at(table, row, col, window, cx);
                            }
                        }
                    },
                );
                (table, events)
            });
            let watch = (!status.state.is_final()).then(|| self.watch(id, run.clone(), window, cx));
            let mut check = None;
            let session = self.sessions;
            if let Some(slot) = self.results.slot_mut(id) {
                slot.phase = Phase::Run(run);
                slot.session = session;
                slot.status = Some(status.clone());
                if let Some((table, events)) = table {
                    table.update(cx, |table, _| table.delegate_mut().set_state(&status.state));
                    slot.table = Some(table.clone());
                    slot._events = Some(events);
                    check = Some(table);
                }
                slot.watch = watch;
            }
            if let Some(table) = check {
                self.check_editable(&table, &source.text, cx);
            }
        }
        let label = id.and_then(|id| self.slot_label(id));
        let (result, detail, error) = result::line_result(&status, label.as_deref());
        self.results.push_line(Line {
            time: result::clock(),
            number: Some(number),
            head: source.head(self.kind),
            result,
            detail,
            error,
            source: Some(source.clone()),
            slot: id,
        });
        let failed = match &status.state {
            RunState::Failed(failure) if self.table.is_some() => {
                self.table_failed(failure, cx);
                None
            }
            // Stopped before a row came: nothing read takes the place of what the grid showed.
            RunState::Cancelled if self.table.is_some() && status.loaded == 0 => {
                self.table_failed(&Error::Cancelled, cx);
                None
            }
            RunState::Failed(failure) => Some(self.on_error(failure, source, alone, cx)),
            _ => {
                self.table_read(cx);
                None
            }
        };
        self.note_transaction(false, Some(&source.text), cx);
        cx.notify();
        (id.filter(|_| rows), failed)
    }

    /// A second Result tab of a statement (a `CALL`) names the first in its line too.
    fn relabel_lines(&mut self) {
        let lines: Vec<_> = self
            .results
            .slots
            .iter()
            .filter_map(|slot| {
                let status = slot.status.as_ref()?;
                let label = slot.label();
                Some((slot.id, result::line_result(status, label.as_deref())))
            })
            .collect();
        for (id, (result, _, error)) in lines {
            self.results.update_line(id, result, error);
        }
    }

    /// The name of a slot in a line of Messages, once there is more than one Result tab.
    fn slot_label(&self, id: u64) -> Option<String> {
        self.results.slot(id)?.label()
    }

    /// Follows an open result: more rows, then its end (closed, capped, cancelled).
    fn watch(
        &mut self,
        id: u64,
        run: Run,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            let mut status = run.status();
            loop {
                let now = status.borrow_and_update().clone();
                let open = this
                    .update(cx, |this, cx| this.slot_status(id, now.clone(), cx))
                    .is_ok();
                if !open || now.state.is_final() || status.changed().await.is_err() {
                    return;
                }
            }
        })
    }

    fn slot_status(&mut self, id: u64, status: RunStatus, cx: &mut Context<Self>) {
        let label = self.slot_label(id);
        let Some(slot) = self.results.slot_mut(id) else {
            return;
        };
        if slot.status.as_ref() == Some(&status) {
            return;
        }
        slot.status = Some(status.clone());
        if let Some(table) = &slot.table {
            table.update(cx, |table, cx| {
                table.delegate_mut().set_state(&status.state);
                ResultGrid::rows_came(table, cx);
                cx.notify();
            });
        }
        let source = slot.source.clone();
        let (result, _, error) = result::line_result(&status, label.as_deref());
        self.results.update_line(id, result, error);
        if let RunState::Failed(failure) = &status.state {
            self.on_error(failure, &source, true, cx);
        }
        cx.notify();
    }

    fn failed_to_send(
        &mut self,
        slot: Option<u64>,
        number: usize,
        source: &Source,
        error: &Error,
        alone: bool,
        cx: &mut Context<Self>,
    ) -> ErrorAt {
        let text: SharedString = result::error_text(error).into();
        if let Some(slot) = slot.and_then(|id| self.results.slot_mut(id)) {
            slot.phase = Phase::Failed(text.clone());
        }
        let result = match error {
            Error::TransactionLost { .. } => t!("safety.not_run").into(),
            _ => text,
        };
        self.results.push_line(Line {
            time: result::clock(),
            number: Some(number),
            head: source.head(self.kind),
            result,
            detail: result::error_detail(error),
            error: true,
            source: Some(source.clone()),
            slot: None,
        });
        if self.table.is_some() {
            self.table_failed(error, cx);
            self.note_transaction(false, Some(&source.text), cx);
            return ErrorAt {
                statement: source.clone(),
                token: None,
            };
        }
        let at = self.on_error(error, source, alone, cx);
        self.note_transaction(false, Some(&source.text), cx);
        cx.notify();
        at
    }

    /// A run of Data read: the rows shown before go, and the grid's heads follow its ORDER BY. What
    /// the grid of Data does in place of arranging the rows, for the run sent: its arrows and the
    /// words of no rows.
    fn served(&self, columns: &[qd_core::Column], cx: &mut Context<Self>) -> Option<Served> {
        let sent = self.table.as_ref()?.sent.as_ref()?;
        let names: Vec<String> = columns.iter().map(|column| column.name.clone()).collect();
        let empty = if sent.query.filter.trim().is_empty() {
            t!("data.no_rows")
        } else {
            t!("data.no_rows_where")
        };
        let tab = cx.entity().downgrade();
        Some(Served {
            score: None,
            no_similar: None,
            arrows: table_data::arrows(&sent.query.order, &names, self.kind),
            empty: empty.into(),
            ask: Some(Rc::new(move |asked, window, cx| {
                let _ = tab.update(cx, |tab, cx| tab.data_asked(asked, window, cx));
            })),
            filtered: Vec::new(),
            unsortable: Vec::new(),
        })
    }

    /// A click on a head or Apply of Filter… in Data: the fields take it, then Data runs.
    fn data_asked(&mut self, asked: Asked, window: &mut Window, cx: &mut Context<Self>) {
        let kind = self.kind;
        let Some(columns) = self.shown_columns() else {
            return;
        };
        let Some(table) = &self.table else {
            return;
        };
        let (which, text) = match asked {
            Asked::Click { col, shift } => {
                let names: Vec<String> = columns.iter().map(|column| column.name.clone()).collect();
                let order = table.order.text(cx);
                let text = table_data::clicked_order(&order, &names, col, shift, kind);
                (FilterField::OrderBy, text)
            }
            Asked::Filter(condition) => {
                let Some(column) = columns.get(condition.col) else {
                    return;
                };
                let filter = table.filter.text(cx);
                let text = table_data::filtered(
                    &filter,
                    &column.name,
                    &column.type_name,
                    &condition,
                    kind,
                );
                (FilterField::Where, text)
            }
        };
        self.set_field(which, text, window, cx);
    }

    /// Sort Ascending, Sort Descending and Clear Sort (`None`) of a column's menu in Data: the
    /// ORDER BY becomes that column alone, or nothing, then Data runs.
    pub fn data_sorted(
        &mut self,
        col: usize,
        direction: Option<crate::order::Direction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self
            .shown_columns()
            .and_then(|columns| Some(columns.get(col)?.name.clone()))
        else {
            return;
        };
        let text = table_data::sorted_order(&name, direction, self.kind);
        self.set_field(FilterField::OrderBy, text, window, cx);
    }

    /// The columns of the result shown, from its rows: the grid may be in the middle of the
    /// click that asks for them.
    fn shown_columns(&self) -> Option<Vec<qd_core::Column>> {
        let run = self.results.shown_slot()?.run()?;
        Some(run.buffer().columns().to_vec())
    }

    fn set_field(
        &mut self,
        which: FilterField,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(table) = &self.table else {
            return;
        };
        let editor = table.field(which).editor.clone();
        // As an edit: the workspace keeps it and `⌘Z` takes it back.
        editor.update(cx, |editor, cx| {
            let all = 0..editor.value().len();
            editor.set_selected_range(all, cx);
            editor.replace(text, window, cx);
        });
        cx.emit(TabEvent::RunData);
    }

    fn table_read(&mut self, cx: &mut Context<Self>) {
        let Some(table) = &mut self.table else {
            return;
        };
        for old in std::mem::take(&mut table.previous) {
            release(&old, cx);
        }
        table.shown = table.sent.clone();
    }

    /// The commit mode the status bar shows: picked for this tab, else the session's, else
    /// `default`, the environment's.
    pub fn manual_commit(&self, default: bool) -> bool {
        self.manual
            .unwrap_or_else(|| match (&self.session, &self.transaction) {
                (Session::Ready(..), Some(changes)) => changes.borrow().manual_commit,
                _ => default,
            })
    }

    /// From the next statement; a tab with no session takes it when the session opens. The window
    /// ends an open transaction first: the engine refuses to switch inside one.
    pub fn set_manual_commit(&mut self, on: bool, cx: &mut Context<Self>) {
        self.manual = Some(on);
        if let Session::Ready(session, _) = &self.session {
            let session = session.clone();
            let set = cx
                .global::<EngineBridge>()
                .spawn(async move { session.set_manual_commit(on).await });
            cx.spawn(async move |this, cx| {
                if let Ok(Err(error)) = set.await {
                    tracing::warn!("the commit mode stays: {error}");
                    let _ = this.update(cx, |this, cx| {
                        this.manual = None;
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        cx.notify();
    }

    /// The transaction open on the tab's session, if any.
    pub fn open_transaction(&self) -> Option<TransactionState> {
        if !matches!(self.session, Session::Ready(..)) {
            return None;
        }
        let state = self.transaction.as_ref()?.borrow().clone();
        state.is_open().then_some(state)
    }

    /// What the bar says right of the mode; `None` with no session, or in auto-commit with nothing
    /// open.
    pub fn transaction_bar(&self) -> Option<transaction::Bar> {
        let state = self.transaction.as_ref()?.borrow().clone();
        let lost = matches!(self.session, Session::Lost);
        transaction::bar(&state, lost, tokio::time::Instant::now())
    }

    pub fn is_ending(&self) -> bool {
        self.ending
    }

    pub fn set_environment(&mut self, environment: Option<SharedString>) {
        self.environment = environment;
    }

    /// Commit or Rollback of the bar and of the questions. The task gives whether it ended as
    /// asked; with no session there is nothing to end.
    pub fn end_transaction(&mut self, commit: bool, cx: &mut Context<Self>) -> Task<bool> {
        let Session::Ready(session, _) = &self.session else {
            return Task::ready(true);
        };
        if self.running || self.ending {
            return Task::ready(false);
        }
        self.ending = true;
        let session = session.clone();
        let ended = cx.global::<EngineBridge>().spawn(async move {
            if commit {
                session.commit().await
            } else {
                session.rollback().await
            }
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let ended = ended.await;
            this.update(cx, |this, cx| {
                this.ending = false;
                let error = match ended {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) => Some(error),
                    Err(_) => Some(Error::Cancelled),
                };
                this.note_transaction(true, None, cx);
                this.settle_saved(false, cx);
                if let Some(error) = &error {
                    this.ended_with(error);
                }
                cx.notify();
                error.is_none()
            })
            .unwrap_or(false)
        })
    }

    /// Disconnect: a statement running stops and the session closes, or a session still opening is
    /// given up. Messages says what that rolled back, then that the tab is disconnected.
    pub fn disconnected(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Some(state) = self.open_transaction() {
            let text = t!(
                "transaction.rolled_back",
                statements = transaction::statements(state.statements)
            );
            self.results.push_line(Line::event(text.into(), false));
        }
        if matches!(self.session, Session::Ready(..)) {
            let text = t!("messages.disconnected", name = name);
            self.results.push_line(Line::event(text.into(), false));
        }
        if self.running {
            self.cancel(cx);
        }
        self.drop_session(cx);
        cx.notify();
    }

    /// The statement running and for how long, for the question before Disconnect; `None` when
    /// nothing runs.
    pub fn running_detail(&self) -> Option<String> {
        if !self.running {
            return None;
        }
        let slot = self
            .results
            .slots
            .iter()
            .rev()
            .find(|slot| !slot.is_final());
        let started = match (&self.results.progress, slot) {
            (Some(Progress::Running(started) | Progress::Script { started, .. }), _) => {
                Some(*started)
            }
            (_, Some(slot)) => Some(slot.started),
            _ => None,
        };
        let time = started.map(|started| transaction::elapsed(started.elapsed()));
        Some(match (slot.map(|slot| slot.source.head(self.kind)), time) {
            (Some(head), Some(time)) => format!("{head} · {time}"),
            (Some(head), None) => head.to_string(),
            (None, Some(time)) => time,
            (None, None) => String::new(),
        })
    }

    /// The saved connection of a table tab was edited or deleted: Properties and Visual say so;
    /// deleted, the tab is not kept for the next launch.
    pub fn table_connection_gone(&mut self, stale: Stale, cx: &mut Context<Self>) {
        if let Some(table) = &mut self.table {
            table.deleted |= stale == Stale::Deleted;
            table
                .properties
                .update(cx, |properties, cx| properties.mark(stale, cx));
            table.visual.update(cx, |visual, cx| visual.mark(stale, cx));
            cx.emit(TabEvent::Changed);
        }
    }

    /// The connection was disconnected: Properties and Visual follow the schema cache it has now.
    pub fn table_disconnected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(table) = &self.table {
            table
                .properties
                .update(cx, |properties, cx| properties.catalog_closed(window, cx));
            table
                .visual
                .update(cx, |visual, cx| visual.catalog_closed(window, cx));
        }
    }

    /// The connection was deleted: the session closes, and Messages says what that rolled back.
    pub fn connection_deleted(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Some(state) = self.open_transaction() {
            let text = t!(
                "transaction.deleted",
                statements = transaction::statements(state.statements),
                name = name
            );
            self.results.push_line(Line::event(text.into(), false));
        }
        self.drop_session(cx);
        cx.notify();
    }

    fn follow_transaction(&mut self, session: &SessionHandle, cx: &mut Context<Self>) {
        let mut changes = session.transaction();
        self.noted = Some(changes.borrow_and_update().clone());
        self.transaction = Some(changes.clone());
        self.follow = Some(cx.spawn(async move |this, cx| {
            while changes.changed().await.is_ok() {
                let changed = this.update(cx, |this, cx| {
                    // A run says what its statements ended in its own order.
                    if !this.running && !this.ending {
                        this.note_transaction(false, None, cx);
                    }
                    this.settle_saved(false, cx);
                    this.keep_ticking(cx);
                    cx.notify();
                });
                if changed.is_err() {
                    return;
                }
            }
        }));
        self.keep_ticking(cx);
    }

    fn forget_transaction(&mut self) {
        self.transaction = None;
        self.noted = None;
        self.follow = None;
        self.tick = None;
        self.ending = false;
    }

    fn keep_ticking(&mut self, cx: &mut Context<Self>) {
        let open = self
            .transaction
            .as_ref()
            .is_some_and(|changes| changes.borrow().status == TransactionStatus::Active);
        if !open {
            self.tick = None;
        } else if self.tick.is_none() {
            self.tick = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(BAR_TICK).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }
            }));
        }
    }

    /// Says in Messages how the transaction ended, once: `by_app` when the bar or a question ended
    /// it.
    fn note_transaction(&mut self, by_app: bool, statement: Option<&str>, cx: &mut Context<Self>) {
        let Some(now) = self
            .transaction
            .as_ref()
            .map(|changes| changes.borrow().clone())
        else {
            return;
        };
        let before = self.noted.replace(now.clone());
        let Some(end) = &now.ended else {
            return;
        };
        // An end already said; one after another opened and closed unseen is new.
        if before.is_some_and(|before| !before.is_open() && before.ended == now.ended) {
            return;
        }
        // A run that found the connection gone said so in `on_error`; the engine's idle
        // rollback finds it with nothing running, and only the bar would change.
        if let TransactionEnd::Lost { statements } = end
            && !matches!(self.session, Session::Lost)
        {
            self.ended_with(&Error::TransactionLost {
                statements: *statements,
            });
            self.keep_ticking(cx);
            cx.notify();
            return;
        }
        let product = match &self.session {
            Session::Ready(_, server) => server.product.as_str(),
            _ => "",
        };
        let end = match (end, statement) {
            (TransactionEnd::ImplicitCommit { statements, verb }, Some(sql)) => {
                TransactionEnd::ImplicitCommit {
                    statements: *statements,
                    verb: transaction::statement_name(verb, sql, self.kind),
                }
            }
            (end, _) => end.clone(),
        };
        match transaction::said(&end, by_app, product, self.environment.as_deref()) {
            Some(Said::Line(text)) => self.results.push_line(Line::event(text.into(), false)),
            Some(Said::Warning { text, clock }) => {
                let icon = if clock { Icon::Clock } else { Icon::Warn };
                self.results.set_notice(Notice::warning(text.into(), icon));
                self.results.shown = Some(Shown::Messages);
            }
            None => {}
        }
        self.keep_ticking(cx);
        cx.notify();
    }

    /// Asks the metadata connection whether the cells of `table` can be edited. It opens with the
    /// session's password, so the check waits for it a while.
    fn check_editable(
        &mut self,
        table: &Entity<TableState<ResultGrid>>,
        sql: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(metadata) = self.connection().and_then(|id| Catalogs::get(id, cx)) else {
            table.update(cx, |table, cx| {
                table.delegate_mut().edit.state =
                    Editability::No(t!("edit.read_only", reason = t!("edit.no_schema")).into());
                cx.notify();
            });
            return;
        };
        let columns = table.read(cx).delegate().columns().to_vec();
        // Data reads `select *` of its table: its columns are the table's, named as they are.
        let data =
            self.table
                .as_ref()
                .and(self.table_relation())
                .map(|(namespace, relation, _)| KeySource {
                    namespace: namespace.to_owned(),
                    relation: relation.to_owned(),
                    columns: columns
                        .iter()
                        .map(|column| Some(column.name.clone()))
                        .collect(),
                });
        if data.is_some() {
            table.update(cx, |table, _| table.delegate_mut().links = Links::Reading);
        }
        let kind = self.kind;
        let keys = metadata.clone();
        let sql = sql.to_owned();
        let asked = cx.global::<EngineBridge>().spawn(async move {
            let mut changes = metadata.changes();
            let _ = tokio::time::timeout(METADATA_WAIT, async {
                while !metadata.is_connected() {
                    if changes.changed().await.is_err() {
                        return;
                    }
                }
            })
            .await;
            metadata.editable(&columns, &sql).await
        });
        let table = table.downgrade();
        cx.spawn(async move |_, cx| {
            let state = match asked.await {
                Ok(Ok(Editable::Yes(target))) => Editability::Yes(target),
                Ok(Ok(Editable::No(reason))) => Editability::No(edit::not_editable(&reason).into()),
                Ok(Err(error)) => Editability::No(
                    t!(
                        "edit.read_only",
                        reason = connect::reason(error.to_string())
                    )
                    .into(),
                ),
                Err(_) => Editability::No(
                    t!("edit.read_only", reason = t!("connection.engine_stopped")).into(),
                ),
            };
            let source = data.or_else(|| match &state {
                Editability::Yes(target) => Some(KeySource::of(target)),
                _ => None,
            });
            let _ = table.update(cx, |table, cx| {
                let grid = table.delegate_mut();
                grid.edit.state = state;
                if source.is_some() {
                    grid.links = Links::Reading;
                }
                cx.notify();
            });
            if let Some(source) = source {
                let read = read_links(keys, source, kind, cx).await;
                let _ = table.update(cx, |table, cx| {
                    table.delegate_mut().links = read;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn shown_table(&self) -> Option<Entity<TableState<ResultGrid>>> {
        self.results.shown_slot()?.table.clone()
    }

    /// Pin Column and Unpin Column on the shown result.
    pub fn pin_column(
        &mut self,
        col: usize,
        pinned: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((place, table)) = self
            .results
            .shown_slot()
            .and_then(|slot| Some((slot.place, slot.table.clone()?)))
        else {
            return;
        };
        let (names, edited) = table.update(cx, |table, cx| {
            ResultGrid::pin_column(table, col, pinned, cx);
            let grid = table.delegate_mut();
            (grid.pin_names(), grid.menu_edit.take())
        });
        self.results.keep_pins(place, names);
        if let Some((row, col)) = edited {
            self.edit_at(&table, row, col, window, cx);
        }
    }

    /// A cell of the shown result goes into editing, unless a save runs.
    fn edit_at(
        &mut self,
        table: &Entity<TableState<ResultGrid>>,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.running {
            return;
        }
        table.update(cx, |table, cx| {
            let _ = ResultGrid::begin_edit(table, row, col, window, cx);
        });
    }

    /// `Enter` in the grid, or Edit Cell of the menu (`menu`).
    pub fn edit_cell(&mut self, menu: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.shown_table() else {
            return;
        };
        if let Some((row, col)) = ResultGrid::target_cell(table.read(cx), menu) {
            self.edit_at(&table, row, col, window, cx);
        }
    }

    /// Set to NULL: `Cmd+Shift+N`, or the menu (`menu`).
    pub fn set_null(&mut self, menu: bool, cx: &mut Context<Self>) {
        let Some(table) = self.shown_table().filter(|_| !self.running) else {
            return;
        };
        table.update(cx, |table, cx| {
            if let Some((row, col)) = ResultGrid::target_cell(table, menu) {
                let _ = ResultGrid::set_null(table, row, col, cx);
            }
        });
    }

    /// Add Row: `⌥⌘I`, or the menu (`menu`).
    pub fn add_row(&mut self, menu: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.shown_table().filter(|_| !self.running) else {
            return;
        };
        table.update(cx, |table, cx| {
            let _ = ResultGrid::add_row(table, menu, window, cx);
        });
        cx.notify();
    }

    /// Duplicate Row: `⌘D`, or the menu (`menu`).
    pub fn duplicate_row(&mut self, menu: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.shown_table().filter(|_| !self.running) else {
            return;
        };
        table.update(cx, |table, cx| {
            let _ = ResultGrid::duplicate_rows(table, menu, window, cx);
        });
        cx.notify();
    }

    /// Delete Row and Restore Row: `⌘⌫`, the menu (`menu`), or the bar of picked rows.
    pub fn delete_row(&mut self, menu: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.shown_table().filter(|_| !self.running) else {
            return;
        };
        table.update(cx, |table, cx| {
            let _ = ResultGrid::delete_rows(table, menu, window, cx);
        });
        cx.notify();
    }

    /// Revert Cell of the menu.
    pub fn revert_cell(&mut self, cx: &mut Context<Self>) {
        let Some(table) = self.shown_table().filter(|_| !self.running) else {
            return;
        };
        table.update(cx, |table, cx| {
            if let Some((row, col)) = ResultGrid::target_cell(table, true) {
                ResultGrid::revert(table, row, col, cx);
            }
        });
    }

    /// `Cmd+Z` in the grid.
    pub fn undo_edit(&mut self, cx: &mut Context<Self>) {
        let Some(table) = self.shown_table().filter(|_| !self.running) else {
            return;
        };
        table.update(cx, ResultGrid::undo);
    }

    /// Cells saved in a transaction follow how it ended: kept by a commit, edits again after a
    /// rollback, an idle rollback or a lost connection. `closing`: the session closes now, which
    /// rolls an open transaction back.
    fn settle_saved(&mut self, closing: bool, cx: &mut Context<Self>) {
        let state = self
            .transaction
            .as_ref()
            .map(|changes| changes.borrow().clone());
        let committed = match state {
            Some(state) if state.is_open() && closing => false,
            Some(state) if state.is_open() => return,
            Some(state) => match state.ended {
                Some(TransactionEnd::Committed { .. } | TransactionEnd::ImplicitCommit { .. }) => {
                    true
                }
                Some(_) => false,
                None => return,
            },
            None => return,
        };
        for table in self
            .results
            .slots
            .iter()
            .filter_map(|slot| slot.table.clone())
        {
            table.update(cx, |table, cx| {
                if table.delegate().edit.has_uncommitted() {
                    table.delegate_mut().transaction_ended(committed);
                    cx.notify();
                }
            });
        }
    }

    /// Discard of the edit bar, and Discard Edits after a save that failed.
    pub fn discard_edits(&mut self, cx: &mut Context<Self>) {
        let Some(table) = self.shown_table().filter(|_| !self.running) else {
            return;
        };
        table.update(cx, ResultGrid::discard_edits);
    }

    /// A result of the tab has cells edited and not saved: the tab's yellow dot.
    pub fn has_edits(&self, cx: &App) -> bool {
        self.results.slots.iter().any(|slot| {
            slot.table
                .as_ref()
                .is_some_and(|table| !table.read(cx).delegate().edit.is_empty())
        })
    }

    /// Review & Save…: the statements that would save the edits of the shown result, or why they
    /// can't be made (the same row twice, no session).
    pub fn review(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Review {
        let Some((id, table)) = self
            .results
            .shown_slot()
            .and_then(|slot| Some((slot.id, slot.table.clone()?)))
        else {
            return Review::NoEdits;
        };
        if table.read(cx).delegate().is_editing() {
            table.update(cx, |table, cx| {
                ResultGrid::finish_edit(table, true, true, window, cx)
            });
        }
        let grid = table.read(cx).delegate();
        if grid.edit.is_empty() {
            return Review::NoEdits;
        }
        if self.running {
            return Review::Refused;
        }
        let Editability::Yes(target) = &grid.edit.state else {
            return Review::Refused;
        };
        // The edit bar says so, and Review & Save… is off.
        if grid.edit.tally().too_many() {
            return Review::Refused;
        }
        // New rows read back are checked against the WHERE the rows were loaded with, not the text
        // in the field now.
        let filter = self
            .table
            .as_ref()
            .and_then(|table| table.shown.as_ref())
            .map(|shown| shown.query.filter.trim().to_owned())
            .filter(|filter| !filter.is_empty());
        let (edits, pending) = grid.edit.engine_edits(
            target,
            grid.columns(),
            |row| grid.row(row),
            |row| grid.engine_row(row),
            grid.new_rows(),
            filter,
        );
        let Session::Ready(session, _) = &self.session else {
            return Review::NotConnected;
        };
        let planned = session
            .prepare_save(&edits)
            .map_err(|error| error.to_string());
        match planned {
            Ok(plan) => {
                table.update(cx, |table, _| {
                    table.delegate_mut().edit.pending = Some(pending)
                });
                Review::Ready(id, plan)
            }
            Err(text) => {
                table.update(cx, |table, cx| {
                    table.delegate_mut().edit.notice = Some(EditNotice {
                        tone: Tone::Err,
                        text: text.into(),
                        discard: false,
                    });
                    cx.notify();
                });
                Review::Refused
            }
        }
    }

    /// Runs the statements the user read on the tab's session; the result read on it closes first.
    /// Cancel stops it like a run.
    pub fn save(
        &mut self,
        slot: u64,
        plan: SavePlan,
        saved: SavedConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.running {
            return;
        }
        let Some(table) = self.results.slot(slot).and_then(|slot| slot.table.clone()) else {
            return;
        };
        let Session::Ready(session, _) = &self.session else {
            table.update(cx, |table, cx| {
                table.delegate_mut().edit.notice = Some(EditNotice {
                    tone: Tone::Err,
                    text: t!("edit.not_connected").into(),
                    discard: false,
                });
                cx.notify();
            });
            return;
        };
        let session = session.clone();
        self.plain_reads = false;
        for slot in &mut self.results.slots {
            if slot.run().is_some() && !slot.is_final() {
                slot.closed_by = Some(ClosedBy::Save);
            }
        }
        table.update(cx, |table, cx| {
            table.delegate_mut().edit.notice = None;
            cx.notify();
        });
        let written = edit::written(&plan);
        let name = plan.table().to_owned();
        let recorder = Recorder::new(HistoryTarget::of(&saved), cx);
        self.running = true;
        self.cancelling = false;
        self.results.progress = Some(Progress::Running(Instant::now()));
        let saving = cx
            .global::<EngineBridge>()
            .spawn(async move { session.save(plan).await });
        self.job = Some(cx.spawn_in(window, async move |this, cx| {
            let result = saving
                .await
                .unwrap_or(Err(SaveError::Query(Error::Cancelled)));
            let _ = this.update(cx, |this, cx| {
                let ok = result.is_ok();
                this.saved(&table, result, &written, &name, recorder, cx);
                this.finish(cx);
                cx.emit(TabEvent::SaveEnded(ok));
            });
        }));
        cx.notify();
    }

    /// What came of a save: the grid, Messages, the history. `written`: each statement that writes,
    /// with what Messages says it did.
    fn saved(
        &mut self,
        table: &Entity<TableState<ResultGrid>>,
        result: Result<Saved, SaveError>,
        written: &[(String, String)],
        name: &str,
        recorder: Option<Recorder>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(saved) => {
                let kind = self.kind;
                let applied = table.update(cx, |table, cx| ResultGrid::saved(table, &saved, cx));
                let unread: Vec<Unread> = match &table.read(cx).delegate().edit.state {
                    Editability::Yes(target) => applied
                        .unread
                        .iter()
                        .map(|typed| edit::unread(kind, target, typed))
                        .collect(),
                    _ => vec![Unread::Other; applied.unread.len()],
                };
                let text = edit::saved_text(&applied, &unread, kind.name(), name, saved.elapsed);
                table.update(cx, |table, cx| {
                    table.delegate_mut().edit.notice = Some(EditNotice {
                        tone: Tone::Ok,
                        text: text.into(),
                        discard: false,
                    });
                    cx.notify();
                });
                for (statement, done) in written {
                    let number = self.results.next_number();
                    self.results.push_line(Line {
                        time: result::clock(),
                        number: Some(number),
                        head: result::head(statement),
                        result: done.clone().into(),
                        detail: None,
                        error: false,
                        source: None,
                        slot: None,
                    });
                }
                if let Some(recorder) = recorder {
                    let statements: Vec<String> = written
                        .iter()
                        .map(|(statement, _)| statement.clone())
                        .collect();
                    recorder.saved(&statements, saved.elapsed);
                }
            }
            Err(error) => {
                let pending = table
                    .update(cx, |table, _| table.delegate_mut().edit.pending.take())
                    .unwrap_or_default();
                // The row of the grid the error names, and the statement that wrote it.
                let (row, statement) = match &error {
                    SaveError::Changed { row, .. } | SaveError::Database { row, .. } => {
                        let at = pending.rows.get(row).copied();
                        let mut updated: Vec<usize> = pending
                            .rows
                            .iter()
                            .filter(|(_, at)| !pending.deleted.contains(at))
                            .map(|(number, _)| *number)
                            .collect();
                        updated.sort_unstable();
                        let groups = written
                            .len()
                            .saturating_sub(updated.len() + pending.added.len());
                        let statement = match at
                            .and_then(|at| pending.deleted.iter().position(|&row| row == at))
                        {
                            Some(ix) => written.get(ix / qd_sql::DELETE_GROUP),
                            None => updated
                                .iter()
                                .position(|number| number == row)
                                .and_then(|ix| written.get(groups + ix)),
                        };
                        (at, statement)
                    }
                    SaveError::NewRow { new_row, .. } => {
                        let at = pending.added.get(*new_row).copied();
                        let statement = written
                            .len()
                            .checked_sub(pending.added.len())
                            .and_then(|first| written.get(first + new_row));
                        (at, statement)
                    }
                    _ => (None, None),
                };
                let statement = statement
                    .or(written.first())
                    .map(|(statement, _)| statement);
                if let SaveError::Query(lost) = &error {
                    self.connection_lost(lost);
                }
                let text: SharedString = error.to_string().into();
                let failed = matches!(error, SaveError::Database { .. } | SaveError::NewRow { .. })
                    .then_some(row)
                    .flatten();
                let discard = matches!(error, SaveError::Changed { .. });
                table.update(cx, |table, cx| {
                    let grid = table.delegate_mut();
                    grid.edit.failed = failed;
                    grid.edit.notice = Some(EditNotice {
                        tone: Tone::Err,
                        text: text.clone(),
                        discard,
                    });
                    cx.notify();
                });
                let number = self.results.next_number();
                self.results.push_line(Line {
                    time: result::clock(),
                    number: Some(number),
                    head: statement
                        .map(|statement| result::head(statement))
                        .unwrap_or_default(),
                    result: text,
                    detail: None,
                    error: true,
                    source: None,
                    slot: None,
                });
                self.results.error = true;
            }
        }
    }

    /// A transaction that did not end as asked: Messages says why, without a statement to go to.
    fn ended_with(&mut self, error: &Error) {
        self.connection_lost(error);
        self.results.set_notice(Notice {
            text: result::error_text(error).into(),
            detail: result::error_detail(error),
            also: None,
            error: None,
            resume: None,
            edit_connection: None,
            look: None,
            reveal: None,
        });
        self.results.error = true;
        self.results.shown = Some(Shown::Messages);
    }

    pub fn exporting(&self) -> Option<&Exporting> {
        self.exporting.as_ref()
    }

    /// Export… of `slot`: a result with rows loaded, while nothing runs on the tab and the tab
    /// exports nothing else.
    pub fn can_export(&self, slot: u64) -> bool {
        !self.running
            && self.exporting.is_none()
            && self.results.slot(slot).is_some_and(|slot| {
                slot.run().is_some()
                    && slot.has_rows()
                    && slot.status.as_ref().is_some_and(|status| status.loaded > 0)
            })
    }

    fn export_from(&self, slot: &Slot, saved: Option<&SavedConnection>) -> Option<ExportFrom> {
        let status = slot.status.as_ref()?;
        if status.state == RunState::Done {
            return Some(ExportFrom::Memory);
        }
        if qd_sql::classify(&slot.source.text, self.kind).read != qd_sql::ReadCheck::Reads {
            return Some(ExportFrom::Loaded(OnlyLoaded::Changes));
        }
        Some(match &self.session {
            Session::Ready(..) if slot.session == self.sessions => ExportFrom::Again {
                via: self.export_via(saved),
            },
            _ => ExportFrom::Loaded(OnlyLoaded::SessionGone),
        })
    }

    /// Where a statement runs again: a new connection, unless the tab's session holds what the
    /// statement reads. Data always reads its table alike.
    fn export_via(&self, saved: Option<&SavedConnection>) -> Via {
        if self.open_transaction().is_some() {
            Via::Transaction
        } else if saved.is_some_and(|saved| connect::in_memory(&saved.config)) {
            Via::Memory
        } else if self.table.is_none() && !self.plain_reads {
            Via::Session
        } else {
            Via::NewConnection
        }
    }

    /// Export… runs the statement of `slot` again and writes every row.
    pub fn exports_again(&self, slot: u64) -> bool {
        self.results
            .slot(slot)
            .and_then(|slot| self.export_from(slot, None))
            .is_some_and(|from| matches!(from, ExportFrom::Again { .. }))
    }

    /// The result an export writes shows, with the line under it: not replaced, not behind Messages
    /// or another result, not behind Properties or Visual.
    pub fn export_in_view(&self) -> bool {
        self.exporting
            .as_ref()
            .is_some_and(|exporting| self.slot_in_view(exporting.slot))
    }

    fn slot_in_view(&self, slot: u64) -> bool {
        self.results.shown == Some(Shown::Slot(slot)) && !self.on_properties() && !self.on_visual()
    }

    /// What the Export dialog says of `slot`: where its rows come from, and the rows with cells not
    /// saved.
    pub fn export_source(
        &self,
        slot: u64,
        saved: Option<&SavedConnection>,
        cx: &App,
    ) -> Option<(export::Source, usize)> {
        if !self.can_export(slot) {
            return None;
        }
        let slot = self.results.slot(slot)?;
        let loaded = slot.status.as_ref()?.loaded;
        // What the database has of the rows loaded.
        let (added, gone) = slot
            .table
            .as_ref()
            .map_or((0, 0), |table| table.read(cx).delegate().edit.saved_rows());
        let rows = (loaded + added).saturating_sub(gone);
        let source = match self.export_from(slot, saved)? {
            ExportFrom::Memory => export::Source::Memory { rows },
            ExportFrom::Again { via } => export::Source::Again {
                loaded: rows,
                connection: saved.map(|saved| saved.name.clone()).unwrap_or_default(),
                via,
            },
            ExportFrom::Loaded(why) => export::Source::Loaded { rows, why },
        };
        let unsaved = slot.table.as_ref().map_or(0, |table| {
            let tally = table.read(cx).delegate().edit.tally();
            tally.changed + tally.deleted
        });
        Some((source, unsaved))
    }

    /// The file of `slot` gets a MySQL `FLOAT` in 6 digits: Exact FLOAT values is off on the tab's
    /// session, which read the rows, or on the new connection that reads them again.
    pub fn short_floats(
        &self,
        slot: u64,
        source: &export::Source,
        saved: Option<&SavedConnection>,
    ) -> bool {
        let Some(run) = self.results.slot(slot).and_then(|slot| slot.run()) else {
            return false;
        };
        let exact = match (source, &self.session) {
            (
                export::Source::Again {
                    via: Via::NewConnection,
                    ..
                },
                _,
            )
            | (_, Session::Closed | Session::Opening | Session::Lost) => {
                saved.is_none_or(|saved| saved.config.exact_floats())
            }
            (_, Session::Ready(session, _)) => session.exact_floats(),
        };
        !exact
            && run
                .buffer()
                .columns()
                .iter()
                .any(|column| qd_sql::is_float_type(&column.type_name, self.kind))
    }

    /// The rows added that a file of `slot` from memory leaves out: of the rows `picked`, or of all
    /// of them.
    pub fn skipped_rows(&self, slot: u64, picked: Option<&[usize]>, cx: &App) -> export::Skipped {
        self.results
            .slot(slot)
            .and_then(|slot| slot.table.as_ref())
            .map(|table| table.read(cx).delegate().edit.skipped(picked))
            .unwrap_or_default()
    }

    /// The rows picked in `slot`, as loaded or added, in the order they show: what Export
    /// Selection… writes, but new rows.
    pub fn picked_rows(&self, slot: u64, cx: &App) -> Option<Arc<[usize]>> {
        let table = self.results.slot(slot)?.table.as_ref()?.read(cx);
        let grid = table.delegate();
        let rows: Vec<usize> = grid
            .picked_shown()
            .into_iter()
            .map(|at| grid.row_at(at))
            .collect();
        (!rows.is_empty()).then(|| rows.into())
    }

    /// What the Export dialog says of rows picked in `slot`: they come from memory, and so many of
    /// them have cells not saved.
    pub fn picked_source(
        &self,
        slot: u64,
        rows: &[usize],
        cx: &App,
    ) -> Option<(export::Source, usize)> {
        if !self.can_export(slot) {
            return None;
        }
        let table = self.results.slot(slot)?.table.as_ref()?.read(cx);
        let edit = &table.delegate().edit;
        let unsaved = rows
            .iter()
            .filter(|row| edit.unsaved_in_file(**row))
            .count();
        let skipped = edit.skipped(Some(rows));
        let written = rows.len() - skipped.new - skipped.unread;
        Some((export::Source::Picked { rows: written }, unsaved))
    }

    /// What SQL INSERT knows of `slot`: Data reads its table, an editable result shows one; any
    /// other result names none.
    pub fn insert_for(&self, slot: u64, cx: &App) -> Option<InsertFor> {
        let slot = self.results.slot(slot)?;
        let columns = slot.run()?.buffer().columns().to_vec();
        let edit = slot
            .table
            .as_ref()
            .map(|table| &table.read(cx).delegate().edit.state);
        let (table, names) = match (self.table_relation(), edit) {
            (Some((namespace, relation, _)), _) => (
                Some(InsertTable {
                    schema: Some(namespace.to_owned()),
                    table: relation.to_owned(),
                }),
                Vec::new(),
            ),
            (None, Some(Editability::Yes(target))) => {
                let names = target
                    .columns
                    .iter()
                    .zip(&columns)
                    .map(|(edit, column)| match edit {
                        ColumnEdit::Editable { column } => column.clone(),
                        ColumnEdit::ReadOnly(_) => column.name.clone(),
                    })
                    .collect();
                let table = InsertTable {
                    schema: Some(target.namespace.clone()),
                    table: target.table.clone(),
                };
                (Some(table), names)
            }
            _ => (None, Vec::new()),
        };
        Some(InsertFor {
            kind: self.kind,
            table,
            columns,
            names,
        })
    }

    /// Writes the rows of `slot` to `path`: from memory, with the values saved since the read, or
    /// by running the statement again, outside the history. Again means on a new connection to
    /// `saved` when the tab's session holds nothing the statement needs, so the tab goes on
    /// running; else on that session. The file appears only once every row is in it. `picked`, the
    /// rows of Export Selection…, come from memory. Another export writing `path` keeps this one
    /// from starting.
    #[allow(clippy::too_many_arguments)]
    pub fn export(
        &mut self,
        slot: u64,
        path: PathBuf,
        choices: ExportChoices,
        insert: Option<InsertOptions>,
        picked: Option<Arc<[usize]>>,
        saved: Option<SavedConnection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_export(slot) {
            return;
        }
        let Some(target) = self.results.slot(slot) else {
            return;
        };
        let (Some(from), Some(run)) = (
            self.export_from(target, saved.as_ref()),
            target.run().cloned(),
        ) else {
            return;
        };
        let files = file_options(&choices);
        let path = files.path(&path);
        let first = files.file(&path, 1);
        let Some(claim) = Claim::take(&first) else {
            let text = t!("export.same_file", file = export::display_name(&first));
            cx.emit(TabEvent::ExportEnded(Tone::Warn, text.into(), None));
            return;
        };
        let data = self
            .table
            .as_ref()
            .and_then(|table| table.shown.as_ref())
            .map(|shown| shown.query.clone());
        let sql = target.source.text.clone();
        // A new row is not in the database; a row a save added is, as the grid holds it.
        let picked = picked.map(|picked| -> Arc<[PickedRow]> {
            let grid = target.table.as_ref().map(|table| table.read(cx).delegate());
            picked
                .iter()
                .filter_map(|&row| match grid {
                    Some(grid) if crate::edit::is_added(row) => match grid.edit.added(row)? {
                        crate::edit::Added::Stored(values) => {
                            Some(PickedRow::Added(row, values.clone()))
                        }
                        _ => None,
                    },
                    _ => Some(PickedRow::Loaded(row)),
                })
                .collect()
        });
        let (rows, via) = match (picked, &from, &self.session) {
            (Some(picked), ..) => (Rows::Picked(picked), None),
            (None, ExportFrom::Again { via }, Session::Ready(session, _)) => (
                Rows::Again(session.clone(), sql.clone(), data.clone()),
                Some(*via),
            ),
            (None, ..) => (Rows::Loaded, None),
        };
        let opening = match (via, &saved) {
            (Some(Via::NewConnection), Some(saved)) => Some(connect::open_session(
                saved.config.clone(),
                Credentials::saved(saved),
                None,
                cx.global::<EngineBridge>().engine().session_options(),
                cx,
            )),
            _ => None,
        };
        let loaded = target.status.as_ref().map_or(0, |status| status.loaded);
        let total = match (&rows, &target.table) {
            (Rows::Picked(picked), _) => picked.len(),
            (Rows::Loaded, Some(table)) => {
                let (added, gone) = table.read(cx).delegate().edit.saved_rows();
                (loaded + added).saturating_sub(gone)
            }
            _ => loaded,
        };
        let again = matches!(rows, Rows::Again(..));
        let mut stored = match (again, &target.table) {
            (false, Some(table)) => table.read(cx).delegate().edit.stored_by_row(),
            _ => HashMap::new(),
        };
        // The sink counts the rows it is given: a value saved since the read goes by the place
        // of its row in the file.
        if let Rows::Picked(picked) = &rows {
            stored = picked
                .iter()
                .enumerate()
                .filter_map(|(at, row)| Some((at, stored.remove(&row.id())?)))
                .collect();
        }
        // A file of the rows loaded leaves out those a save deleted, and has those saves added.
        let (gone, added) = match (&rows, &target.table) {
            (Rows::Loaded, Some(table)) => {
                let grid = table.read(cx).delegate();
                (grid.edit.gone_rows().clone(), grid.saved_added_rows())
            }
            _ => (HashSet::new(), Vec::new()),
        };
        if again && opening.is_none() {
            self.close_open_results();
        }
        let shared = Arc::new(Shared::default());
        // Busy while the new connection opens: if it does not, the export runs on the session.
        self.running = true;
        self.cancelling = false;
        let job = FileJob {
            path: path.clone(),
            files,
            choices: (choices, insert),
            run,
            shared: shared.clone(),
            stored,
            saved: (gone, added),
            claim,
        };
        let shown_path = path.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let (rows, own) = match opening {
                None => (Ok(rows), None),
                Some(opening) => match opening.await {
                    Ok((session, _)) => {
                        let _ = this.update(cx, |this, cx| this.export_connected(&session, cx));
                        let own = Reading::Session(session.clone());
                        (Ok(Rows::Again(session, sql, data)), Some(own))
                    }
                    Err(failure) => {
                        let tab = this
                            .update(cx, |this, _| this.export_on_tab())
                            .ok()
                            .flatten();
                        match tab {
                            Some(session) => (Ok(Rows::Again(session, sql, data)), None),
                            None => (Err(failure.reason.to_string()), None),
                        }
                    }
                },
            };
            let writing = match rows {
                Ok(rows) => this
                    .update(cx, |_, cx| {
                        cx.global::<EngineBridge>()
                            .spawn(write_export(job, rows, own))
                    })
                    .ok(),
                Err(reason) => {
                    drop(job);
                    let _ = this.update(cx, |this, cx| {
                        this.export_ended(Exported::failed(reason), &path, cx)
                    });
                    return;
                }
            };
            let Some(writing) = writing else {
                return;
            };
            let tick = |cx: &mut AsyncWindowContext| this.update(cx, |_, cx| cx.notify()).is_ok();
            if let Some(ended) = export_file::follow(writing, cx, tick).await {
                let _ = this.update(cx, |this, cx| this.export_ended(ended, &path, cx));
            }
        });
        self.exporting = Some(Exporting {
            slot,
            unit: Unit::Rows,
            path: shown_path,
            files,
            again,
            total,
            via: via.filter(|_| again),
            holds_tab: true,
            stopping: false,
            own: None,
            runtime: cx.global::<EngineBridge>().runtime(),
            shared,
            _task: task,
        });
        cx.notify();
    }

    /// The statement runs again on the tab's session: the results still open for more rows close.
    fn close_open_results(&mut self) {
        for slot in &mut self.results.slots {
            if slot.run().is_some() && !slot.is_final() {
                slot.closed_by = Some(ClosedBy::Export);
            }
        }
    }

    /// The export's own connection is open: the tab is free again. A Cancel before it opened stops
    /// the export before it sends anything.
    fn export_connected(&mut self, session: &SessionHandle, cx: &mut Context<Self>) {
        let Some(exporting) = &mut self.exporting else {
            return;
        };
        exporting.own = Some(Reading::Session(session.clone()));
        if exporting.shared.stop.load(Ordering::Relaxed) {
            return;
        }
        exporting.holds_tab = false;
        self.running = false;
        self.cancelling = false;
        cx.notify();
    }

    /// The new connection did not open: the export runs on the tab's session, which it keeps busy.
    fn export_on_tab(&mut self) -> Option<SessionHandle> {
        let exporting = self.exporting.as_mut()?;
        let Session::Ready(session, _) = &self.session else {
            return None;
        };
        exporting.via = Some(Via::Session);
        let session = session.clone();
        self.close_open_results();
        Some(session)
    }

    fn export_ended(&mut self, ended: Exported, path: &Path, cx: &mut Context<Self>) {
        let holds_tab = self
            .exporting
            .as_ref()
            .is_none_or(|exporting| exporting.holds_tab);
        let done = self.exported(ended, path, cx);
        if holds_tab {
            self.finish(cx);
        } else {
            cx.notify();
        }
        if let Some(done) = done {
            cx.emit(TabEvent::Exported(done));
        }
    }

    /// Says how the export ended. Where it was shown, Messages says it and comes to the front; Data
    /// has no Messages, and a result no longer shown leaves Messages where it is: a toast says it
    /// then, and Messages of a query tab keeps a line of it. The words of a finished export come
    /// back for the toast of a tab not shown.
    fn exported(
        &mut self,
        ended: Exported,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Option<SharedString> {
        let exporting = self.exporting.take();
        let shown = exporting
            .as_ref()
            .is_some_and(|exporting| self.slot_in_view(exporting.slot));
        let on_tab = exporting
            .as_ref()
            .is_none_or(|exporting| exporting.own.is_none());
        let split = exporting
            .as_ref()
            .is_some_and(|exporting| exporting.files.split_rows.is_some());
        let said = ended.said(Unit::Rows, path, split);
        let done = (said.tone == Tone::Ok).then(|| said.text.clone());
        if said.tone == Tone::Err {
            if let Some(error) = said.lost.as_ref().filter(|_| on_tab) {
                self.connection_lost(error);
            }
            self.results.error = true;
        }
        if self.table.is_some() || !shown {
            if self.table.is_none() {
                self.results
                    .push_line(Line::event(said.text.clone(), said.tone == Tone::Err));
            }
            cx.emit(TabEvent::ExportEnded(said.tone, said.whole(), said.file));
            return None;
        }
        let notice = match said.tone {
            Tone::Ok => Notice {
                look: Some((Tone::Ok, Icon::Done)),
                also: said.also.map(Into::into),
                reveal: said.file,
                ..Notice::error(said.text)
            },
            Tone::Warn => Notice::warning(said.text, Icon::Warn),
            _ => Notice::error(said.text),
        };
        self.results.set_notice(notice);
        self.results.shown = Some(Shown::Messages);
        self.results.follow = false;
        done
    }

    fn stop_export(&mut self) {
        if let Some(exporting) = self.exporting.take() {
            exporting.stop();
        }
    }
}

/// Where the rows of an export come from, before the connection is named.
enum ExportFrom {
    Memory,
    Again { via: Via },
    Loaded(OnlyLoaded),
}

enum Work {
    One {
        source: Source,
        replace: Option<u64>,
        /// Data of a table tab: read as table data, not run as typed.
        table: Option<TableQuery>,
    },
    Script {
        text: String,
        at: Option<(usize, u64)>,
        before: usize,
        total: Option<usize>,
    },
}

impl Work {
    fn text(&self) -> &str {
        match self {
            Work::One { source, .. } => &source.text,
            Work::Script { text, .. } => text,
        }
    }
}

struct ScriptWork {
    text: String,
    /// Where the text starts in the editor, and the editor's version then.
    at: Option<(usize, u64)>,
    /// Statements of the script that ran before this part (Continue).
    before: usize,
    total: Option<usize>,
}

/// Until the run has its first rows or ends, with the clock of the result tabs going (4).
async fn settle(
    this: &WeakEntity<QueryTab>,
    run: &Run,
    cx: &mut AsyncWindowContext,
) -> Option<RunStatus> {
    let mut status = run.status();
    loop {
        let now = status.borrow_and_update().clone();
        if now.state == RunState::Reading || now.state.is_final() {
            return Some(now);
        }
        this.update(cx, |_, cx| cx.notify()).ok()?;
        let tick = cx.background_executor().timer(TICK);
        tokio::select! {
            biased;
            changed = status.changed() => {
                if changed.is_err() {
                    return Some(status.borrow().clone());
                }
            }
            _ = tick => {}
        }
    }
}

/// The SSH server a connection goes through, for Messages.
fn through(saved: &SavedConnection) -> Option<SharedString> {
    saved
        .config
        .ssh
        .as_ref()
        .map(|ssh| SharedString::from(ssh.host().to_owned()))
}

/// Whether the run may change the schema, so the metadata cache is forgotten after it. The relation
/// a grid's rows come from, and the column of it each column of the result shows.
struct KeySource {
    namespace: String,
    relation: String,
    columns: Vec<Option<String>>,
}

impl KeySource {
    fn of(target: &EditTarget) -> Self {
        Self {
            namespace: target.namespace.clone(),
            relation: target.table.clone(),
            columns: target
                .columns
                .iter()
                .map(|column| match column {
                    ColumnEdit::Editable { column } => Some(column.clone()),
                    ColumnEdit::ReadOnly(_) => None,
                })
                .collect(),
        }
    }
}

/// The foreign keys of `source` and the keys that point at it, from the metadata cache or read
/// once. Keys that can't be read lead nowhere; the references that can't say why in Show
/// Referencing Rows.
async fn read_links(
    metadata: Metadata,
    source: KeySource,
    kind: DbKind,
    cx: &mut AsyncApp,
) -> Links {
    let KeySource {
        namespace,
        relation,
        columns,
    } = source;
    let (ns, rel) = (namespace.clone(), relation.clone());
    let read = cx.update(|cx| {
        cx.global::<EngineBridge>().spawn(async move {
            let details = metadata.details(&ns, &rel).await;
            let references = metadata.references(&ns, &rel).await;
            (details, references)
        })
    });
    let (details, references) = match read.await {
        Ok(read) => read,
        Err(_) => return Links::Failed(t!("connection.engine_stopped").into()),
    };
    let details = match details {
        Ok(details) => details,
        Err(error) => {
            return Links::Failed(
                t!("follow.failed", reason = connect::reason(error.to_string())).into(),
            );
        }
    };
    let names: Vec<Option<&str>> = columns.iter().map(Option::as_deref).collect();
    let (references, failed) = match &references {
        Ok(references) => (references.as_deref().map(Vec::as_slice), None),
        Err(error) => (None, Some(connect::reason(error.to_string()))),
    };
    let mut links = KeyLinks::new(kind, &names, details.as_deref(), references);
    links.back_failed = failed;
    Links::Ready(Rc::new(links))
}

fn changes_schema(work: &Work, kind: DbKind) -> bool {
    match work {
        Work::One { source, .. } => qd_sql::changes_schema(&source.text, kind),
        Work::Script { text, .. } => qd_sql::split(text, kind)
            .iter()
            .any(|statement| qd_sql::changes_schema(statement.text(text), kind)),
    }
}

/// Whether `work` leaves the session as a new one would be: Data reads its table; typed text counts
/// by [`qd_sql::only_plain_reads`], a script by all of it, run or not.
fn plain_work(work: &Work, kind: DbKind) -> bool {
    match work {
        Work::One { table: Some(_), .. } => true,
        Work::One { source, .. } => qd_sql::only_plain_reads(&source.text, kind),
        Work::Script { text, .. } => qd_sql::only_plain_reads(text, kind),
    }
}

/// What [`run_one`] sends: a statement as typed, or Data of a table tab.
struct Send {
    source: Source,
    confirmed: Option<Confirm>,
    table: Option<TableQuery>,
}

async fn run_one(
    this: &WeakEntity<QueryTab>,
    session: SessionHandle,
    send: Send,
    (slot, group): (u64, u64),
    recorder: Option<Recorder>,
    runtime: tokio::runtime::Handle,
    cx: &mut AsyncWindowContext,
) {
    let started = Instant::now();
    let Ok(number) = this.update(cx, |this, cx| {
        this.results.progress = Some(Progress::Running(started));
        if let Some(slot) = this.results.slot_mut(slot) {
            slot.phase = Phase::Sent;
            slot.started = started;
        }
        cx.notify();
        this.results.next_number()
    }) else {
        return;
    };
    let Send {
        source,
        confirmed,
        table,
    } = send;
    let sql = source.text.clone();
    let sender = session.clone();
    let sent = runtime.spawn(async move {
        match (confirmed, table) {
            (_, Some(query)) => sender.table_data(&query).await,
            (Some(confirm), None) => sender.run_confirmed(confirm).await,
            (None, None) => sender.run(&sql).await,
        }
    });
    let mut run = match sent.await {
        Ok(Ok(run)) => {
            // A Cancel pressed before the statement reached the session found nothing to stop.
            if this.update(cx, |this, _| this.cancelling).unwrap_or(false) {
                drop(runtime.spawn(async move { session.cancel().await }));
            }
            run
        }
        Ok(Err(error)) => {
            let _ = this.update(cx, |this, cx| {
                this.failed_to_send(Some(slot), number, &source, &error, true, cx)
            });
            return;
        }
        Err(_) => return,
    };
    let follow = recorder.map(|recorder| recorder.follow(&source.text, None, run.clone()));
    let mut slot = Some(slot);
    let mut rows_slot = None;
    loop {
        let Some(status) = settle(this, &run, cx).await else {
            return;
        };
        let more = status.more_sets;
        let settled = this.update_in(cx, |this, window, cx| {
            this.settled(
                slot,
                group,
                number,
                &source,
                run.clone(),
                status,
                true,
                window,
                cx,
            )
        });
        let Ok((rows, _)) = settled else {
            return;
        };
        rows_slot = rows.or(rows_slot);
        slot = None;
        let cancelling = this.update(cx, |this, _| this.cancelling).unwrap_or(true);
        if !more || cancelling {
            return;
        }
        let previous = run.clone();
        let next = runtime
            .spawn(async move { previous.next_set().await })
            .await;
        let Ok(Some(next)) = next else {
            return;
        };
        if let Some(follow) = &follow {
            follow.next_set(next.clone());
        }
        let _ = this.update(cx, |this, _| {
            let number = this.results.slots.len() + 1;
            if let Some(slot) = rows_slot.and_then(|id| this.results.slot_mut(id)) {
                slot.closed_by = Some(ClosedBy::ResultSet(number));
            }
        });
        run = next;
    }
}

async fn run_script(
    this: &WeakEntity<QueryTab>,
    session: SessionHandle,
    work: ScriptWork,
    confirmed: Option<Confirm>,
    recorder: Option<Recorder>,
    runtime: tokio::runtime::Handle,
    cx: &mut AsyncWindowContext,
) {
    let started = Instant::now();
    let script_run = Some(history::script_run());
    let mut follow: Option<Follow> = None;
    let mut script = match confirmed {
        Some(confirm) => session.script_confirmed(confirm, OnError::Stop),
        None => session.script(&work.text, OnError::Stop),
    };
    let ranges: Vec<Range<usize>> = script
        .statements()
        .iter()
        .map(|statement| statement.range.clone())
        .collect();
    if ranges.is_empty() {
        return;
    }
    let total = work.total.unwrap_or(work.before + ranges.len());
    let mut group = 0;
    let mut rows_slot: Option<u64> = None;
    let mut failure: Option<(usize, ErrorAt)> = None;
    // The engine checks the whole script first: refused, none of it ran.
    let mut refused = false;
    // The statements a lost connection took with it.
    let mut lost = None;
    let mut number = 0;
    loop {
        if this.update(cx, |this, _| this.cancelling).unwrap_or(true) {
            break;
        }
        let at = (work.before + script.started() + 1).min(total);
        let mut next = runtime.spawn(async move {
            let next = script.next().await;
            (script, next)
        });
        let joined = loop {
            let progress = Progress::Script { at, total, started };
            if this
                .update(cx, |this, cx| {
                    this.results.progress = Some(progress);
                    cx.notify();
                })
                .is_err()
            {
                return;
            }
            let tick = cx.background_executor().timer(TICK);
            tokio::select! {
                biased;
                joined = &mut next => break joined,
                _ = tick => {}
            }
        };
        let Ok((back, next)) = joined else {
            return;
        };
        script = back;
        let index = script.started();
        let statement = work.before + index;
        let range = ranges[index - 1].clone();
        let source = Source {
            text: work.text[range.clone()].to_owned(),
            at: work
                .at
                .map(|(start, version)| (start + range.start..start + range.end, version)),
        };
        match next {
            None => break,
            Some(Err(error)) => {
                refused = matches!(error, Error::ReadOnly { .. } | Error::NeedsConfirm { .. });
                if let Error::TransactionLost { statements } = error {
                    lost = Some(statements);
                }
                let Ok(at) = this.update(cx, |this, cx| {
                    let number = this.results.next_number();
                    this.failed_to_send(None, number, &source, &error, false, cx)
                }) else {
                    return;
                };
                failure = Some((statement, at));
                break;
            }
            Some(Ok(run)) => {
                let set = run.set_number();
                if set > 1 {
                    if let Some(follow) = &follow {
                        follow.next_set(run.clone());
                    }
                } else if let Some(recorder) = &recorder {
                    follow = Some(recorder.follow(&source.text, script_run, run.clone()));
                }
                let _ = this.update(cx, |this, _| {
                    // The sets of one statement go together: Run Again replaces them all.
                    if set == 1 {
                        number = this.results.next_number();
                        group = this.results.next_id();
                    }
                    let next_slot = this.results.slots.len() + 1;
                    if let Some(slot) = rows_slot.take().and_then(|id| this.results.slot_mut(id)) {
                        slot.closed_by = Some(if set > 1 {
                            ClosedBy::ResultSet(next_slot)
                        } else {
                            ClosedBy::Statement(statement)
                        });
                    }
                });
                let Some(status) = settle(this, &run, cx).await else {
                    return;
                };
                let settled = this.update_in(cx, |this, window, cx| {
                    this.settled(
                        None,
                        group,
                        number,
                        &source,
                        run.clone(),
                        status,
                        false,
                        window,
                        cx,
                    )
                });
                let Ok((rows, failed)) = settled else {
                    return;
                };
                rows_slot = rows;
                if let Some(at) = failed {
                    failure = Some((statement, at));
                }
            }
        }
    }
    let ran = if refused {
        work.before
    } else {
        work.before + script.started()
    };
    let elapsed: SharedString = result::time(started.elapsed()).into();
    let _ = this.update(cx, |this, cx| {
        let cancelled = this.cancelling;
        // Statements before the error are committed only in auto-commit with no transaction open.
        let committing = this.transaction.as_ref().is_none_or(|changes| {
            let state = changes.borrow();
            !state.manual_commit && !state.is_open() && lost.is_none()
        });
        let results = &mut this.results;
        match failure {
            Some((at, error)) if !cancelled => {
                let next = at - work.before;
                let resume = ranges
                    .get(next)
                    .filter(|_| !refused && lost.is_none())
                    .map(|range| Resume {
                        number: at + 1,
                        text: work.text[range.start..].to_owned(),
                        at: work
                            .at
                            .map(|(start, version)| (start + range.start, version)),
                        before: at,
                        total,
                    });
                let from = work.before + 1;
                let committed = if refused || !committing { 0 } else { at - from };
                let stopped: SharedString = match (lost, committed) {
                    (Some(statements), _) => transaction::lost(statements).into(),
                    (None, 0) => t!("script.stopped", at = at, total = total).into(),
                    (None, 1) => t!(
                        "script.stopped_one_committed",
                        at = at,
                        total = total,
                        statement = from
                    )
                    .into(),
                    (None, _) => t!(
                        "script.stopped_committed",
                        at = at,
                        total = total,
                        from = from,
                        to = at - 1
                    )
                    .into(),
                };
                results.set_notice(Notice {
                    text: stopped,
                    detail: None,
                    also: None,
                    error: lost.is_none().then_some(error),
                    resume,
                    edit_connection: None,
                    look: None,
                    reveal: None,
                });
                results.push_summary(
                    t!("script.failed", ran = ran, total = total).into(),
                    Some(elapsed),
                );
                results.shown = Some(Shown::Messages);
                results.error = true;
            }
            _ if cancelled => {
                results.push_summary(
                    t!("script.cancelled", ran = ran, total = total).into(),
                    Some(elapsed),
                );
            }
            _ => {
                results.push_summary(
                    t!("script.done", ran = ran, total = total).into(),
                    Some(elapsed),
                );
            }
        }
        cx.notify();
    });
}

/// `Formatted 2 of 3 statements. Line 9 was left as is: …` (7), with lines of the editor.
fn kept_note(formatted: &qd_sql::Formatted, lines_before: usize) -> Option<SharedString> {
    let lines: Vec<String> = formatted
        .kept
        .iter()
        .map(|kept| (lines_before + kept.line).to_string())
        .collect();
    let left = match lines.as_slice() {
        [] => return None,
        [line] => t!("format.kept_one", line = line),
        [rest @ .., last] => t!("format.kept_many", lines = rest.join(", "), last = last),
    };
    let done = formatted.statements - lines.len();
    Some(if done == 0 {
        left.into()
    } else {
        let formatted = t!(
            "format.formatted",
            done = done,
            total = formatted.statements
        );
        format!("{formatted} {left}").into()
    })
}

/// The rows of a Result tab that goes: their memory returns to the caps before the next run
/// reads its first batch.
fn release(slot: &Slot, cx: &mut App) {
    if let Some(table) = &slot.table {
        table.update(cx, |table, _| table.delegate_mut().release());
    }
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn text_hash(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// Saves the text, making the query again when it is missing: its first write failed, or the
/// app stopped before it.
fn store_text(
    store: &QueryStore,
    id: QueryId,
    name: &str,
    connection: Option<ConnectionId>,
    text: &str,
) -> Result<(), StoreError> {
    match store.save_text(id, text) {
        Err(StoreError::QueryNotFound(_)) => store.create(id, name, connection, text).map(drop),
        other => other.map(drop),
    }
}

fn workspace_of(cx: &App) -> Option<Arc<Workspace>> {
    cx.try_global::<Workspaces>()
        .and_then(|workspaces| workspaces.workspace.clone())
}

fn floor_char_boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// From the start of the statement's first line to the end of its last.
fn whole_lines(text: &str, range: Range<usize>) -> Range<usize> {
    let start = text[..range.start].rfind('\n').map_or(0, |at| at + 1);
    let end = text[range.end..]
        .find('\n')
        .map_or(text.len(), |at| range.end + at);
    start..end
}

#[cfg(test)]
mod tests {
    use super::{Band, floor_char_boundary, whole_lines};

    #[test]
    fn the_band_takes_whole_lines() {
        let text = "select 1;\n  select\n  2;\nselect 3;";
        let start = text.find("select\n").unwrap();
        let end = text.find("2;").unwrap() + 1;
        let lines = whole_lines(text, start..end);
        assert_eq!(&text[lines.clone()], "  select\n  2;");
        let band = Band::of(text, lines);
        assert_eq!((band.line, band.last_line()), (1, 2));
        assert_eq!(band.starts, [10, 19]);
        assert_eq!(band.end, 23);
        assert_eq!(floor_char_boundary("é", 1), 0);
    }
}
