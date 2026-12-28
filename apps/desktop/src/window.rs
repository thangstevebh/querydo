//! The main window: toolbar, sidebar, the editor tabs, the result area and the status bar, with the
//! dialogs over them.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::base::{Button as BaseButton, FocusTrapElement as _};
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{
    Copy as CopyText, Cut, Editor, EditorState, Enter, Escape, IndentInline, InputEvent,
    InputState, MoveDown, MovePageDown, MovePageUp, MoveUp, Paste,
};
use gpui_kit::component::table::TableState;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, TitleBar, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{CollectionName, DocumentIndex, FilterField, PointId};
use qd_engine::{DocumentSavePlan, Metadata, SavePlan, SessionHandle, SessionOptions};
use qd_store::{
    CollectionPage, CollectionTab, ConnectionId, DocumentsPage, DocumentsRead, DocumentsTab, Entry,
    EntryKind, EnvironmentColor, EnvironmentId, FileStamp, FolderId, PointsRead, Prompt,
    PropertiesPart, QueryId, ResultsState, SavedConnection, Tab, TabId, TabKind, TablePage,
    WorkspaceIndex,
};
use rust_i18n::t;
use tokio::sync::{mpsc, oneshot};

use crate::about;
use crate::bridge::EngineBridge;
use crate::bulk_dialog::BulkDialog;
use crate::catalogs::Catalogs;
use crate::check::{self, Verdict};
use crate::collection_filter;
use crate::collection_tab::{
    self, Changed, CollectionView, Ended, PageShown, ReadAgain, ShowPanel,
};
use crate::connect::{self, Credentials, Reader};
use crate::connection_dialog::{ConnectionDialog, DialogEvent, Field, Kind};
use crate::copy_run::CopyRun;
use crate::copy_tables::CopyDialog;
use crate::dialog::{self, Confirm, Dismiss};
use crate::documents_tab::{self, DocumentsView, Upto};
use crate::drop_collection_dialog::DropCollectionDialog;
use crate::drop_index_dialog::DropIndexDialog;
use crate::edit;
use crate::environments;
use crate::export_file::Exporting;
use crate::export_tables::TablesDialog;
use crate::filter_field::FilterTab;
use crate::find_bar::FindBar;
use crate::folders::{self, Moves};
use crate::grid::{Edge, Pick, ResultGrid};
use crate::history::{self, History};
use crate::history_dialog::{Filters, HistoryDialog, HistoryEvent};
use crate::host_key::{HostKeyDialog, HostKeyEvent, HostKeyQuestions, TrustRequest, UnknownKey};
use crate::import_dialog::{self, ImportDialog, ImportEvent, ImportTarget};
use crate::index_dialog::IndexDialog;
use crate::key_links::{Way, Ways};
use crate::link_dialog::{LinkAsk, LinkDialog};
use crate::menu_bar;
use crate::menu_row::{self, MenuRow};
use crate::move_dialog::{MoveDialog, MoveEvent, Moving};
use crate::new_collection_dialog::NewCollectionDialog;
use crate::properties::{self, Stale};
use crate::queries;
use crate::reader_export::{ExportEnded, Exports as _};
use crate::result::{self, Shown};
use crate::result_find::ResultFind;
use crate::result_view;
use crate::safety;
use crate::settings_dialog::{Page, SettingsDialog, SettingsEvent};
use crate::shortcuts::System;
use crate::sidebar::{Connections, Sidebar, SidebarEvent};
use crate::sql_file::{self, ReadError};
use crate::suggest::{self, Suggest};
use crate::tab::{self, Band, QueryTab, Removes, Review, RunEnd, RunMode, SessionView, TabEvent};
use crate::tab_groups;
use crate::table_parts::Target;
use crate::table_tab::{self, Back, BarField, FieldKey, Followed, OpenTable};
use crate::tables_run::TablesRun;
use crate::theme::{self, BAR_HEIGHT, ICON, ICON_SM, TEXT, TEXT_SM, TEXT_TITLE, color, tokens};
use crate::transaction::{self, Bar};
use crate::tree;
use crate::ui::Tone;
use crate::ui::button::Look;
use crate::ui::menu::{Menu, MenuItem, MenuState};
use crate::ui::toast::{Toast, Toasts};
use crate::ui::tooltip::Tooltip;
use crate::ui::{self, Size};
use crate::value_panel::{self, PanelEvent, ValuePanel};
use crate::visual::VisualEvent;
use crate::visual::files::CanvasFiles;
use crate::workspace::{self, Kept, Workspaces};
use crate::{
    AutoCommit, CancelRun, CloseTab, Commit, CopyTables, DeleteAll, DeleteConnection,
    DisconnectConnection, DuplicateConnection, EditConnection, ExportResult, ExportTables, Find,
    FindNext, FindPrevious, FormatSql, GoBack, HideResults, LastTab, ManualCommit, MaximizeResults,
    Minimize, MoveToFolder, NewConnection, NewFolder, NewTab, NextTab, OpenFile, PreviousTab, Quit,
    RefreshConnection, ReplaceAll, Rollback, RunScript, RunStatement, SaveFile, SaveFileAs,
    ShowAbout, ShowHistory, ShowReplace, ShowSettings, ShowShortcuts, ShowSuggestions, Tab1, Tab2,
    Tab3, Tab4, Tab5, Tab6, Tab7, Tab8, TestConnection, ToggleSidebar, ToggleValuePanel, UpdateAll,
    Zoom, highlight, watchdog,
};

mod bulk;
mod collections;
mod copies;
mod document_edits;
mod exports;
mod indexes;
mod links;

use bulk::BulkStep;
use exports::{ExportOpen, ReplaceFiles, quit_exports};
use indexes::IndexMenu;

const SIDEBAR_WIDTH: f32 = 248.;
const SIDEBAR_MIN: f32 = 180.;
const SIDEBAR_MAX: f32 = 480.;
const EDITOR_HEIGHT: f32 = 268.;
const PIPELINE_HEIGHT: f32 = 126.;
/// Beside a sidebar that leaves the tab less than this, its longer lines are short.
const NARROW: f32 = 560.;
/// The editor is never lower than this many lines of code, at the size of Settings.
const EDITOR_MIN_LINES: f32 = 3.;
/// The tab bar over the editor: the splitter under the editor is this much further down.
const TAB_BAR: f32 = 32.;
/// Page Up and Page Down in the suggestion menu move by what it shows, less one.
pub(crate) const PAGE: isize = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuggestionKey {
    Step(isize),
    /// Tab.
    Accept,
    /// Enter: takes the item only where [`Suggest::enter`] says.
    Enter,
    Close,
}
/// Quitting waits this long for the sessions to close.
const CLOSE_SESSIONS_WITHIN: Duration = Duration::from_secs(2);

/// The menu of the foreign keys of a cell, and the columns each joins.
struct KeyMenu {
    position: Point<Pixels>,
    state: Entity<MenuState>,
    items: Vec<(Way, String)>,
    grid: WeakEntity<TableState<ResultGrid>>,
}

/// A Test Connection that failed: its text leaves the status bar once the connection opens, or is
/// edited or deleted.
struct FailedTest {
    connection: ConnectionId,
    text: SharedString,
    /// The connection was open when the test failed, so its being open says nothing new.
    was_open: bool,
}

pub struct MainWindow {
    sidebar: Entity<Sidebar>,
    show_sidebar: bool,
    sidebar_width: Pixels,
    /// While the splitter by the sidebar is dragged: where the pointer went down, and the sidebar's
    /// width then.
    splitting: Option<(Pixels, Pixels)>,
    /// The editor's height over the results, one for every tab. A window too low for it shows the
    /// editor lower and keeps this.
    editor_height: Pixels,
    results_state: ResultsState,
    /// While the splitter over the results is dragged: where the pointer went down, the
    /// editor's height then as drawn, and the most it can take.
    splitting_editor: Option<(Pixels, Pixels, Pixels)>,
    /// The same three of the editor of Pipeline, one for every tab of documents.
    pipeline_height: Pixels,
    splitting_pipeline: Option<(Pixels, Pixels, Pixels)>,
    /// As last drawn: the height of that editor, and of the documents under it.
    pipeline_drawn: Rc<Cell<(Pixels, Pixels)>>,
    /// As last drawn: the editor's height, and the height of the column of the tabs, the editor
    /// and the results.
    drawn: Rc<Cell<(Pixels, Pixels)>>,
    /// The results, which take the focus from the editor when it goes out of sight.
    results_focus: FocusHandle,
    /// The value panel beside the grid, one for the window as the rest of the layout.
    value_panel: Entity<ValuePanel>,
    value_panel_open: bool,
    value_panel_width: Pixels,
    /// While the splitter by the value panel is dragged: where the pointer went down, and the
    /// panel's width then.
    splitting_panel: Option<(Pixels, Pixels)>,
    /// The width of the grid and the panel as last drawn: the panel takes half of it at most.
    value_row: Rc<Cell<Pixels>>,
    toasts: Entity<Toasts>,
    /// The line under a grid is drawn this frame: the toast stands above it.
    result_footer: Cell<bool>,
    /// In groups (`tab_groups::order`): a group's tabs sit together.
    tabs: Vec<OpenTab>,
    active: usize,
    /// The strip of the tab bar, which keeps the tab in front in sight.
    tab_scroll: ScrollHandle,
    /// The tab each group showed last, which a click on its label comes back to. Not kept past
    /// quitting.
    group_last: HashMap<Option<ConnectionId>, TabId>,
    /// The right-click menu of a group's label, and where it was opened.
    group_menu: Option<(Option<ConnectionId>, Point<Pixels>, Entity<MenuState>)>,
    /// Close Group, Close Other Groups: the tabs still to close, one at a time as × closes
    /// them, and the one closing now, which a question may hold.
    closing: Vec<TabId>,
    closing_now: Option<TabId>,
    /// As read, so keys this version does not know are written back.
    index: WorkspaceIndex,
    index_write: Option<Task<()>>,
    index_newest: workspace::Newest,
    /// Another querydo holds the workspace.
    in_use: bool,
    connection_dialog: Option<(Entity<ConnectionDialog>, Subscription)>,
    /// Asking before a delete.
    deleting: Option<SavedConnection>,
    /// Delete Folder… of a folder with something inside.
    deleting_folder: Option<FolderQuestion>,
    move_dialog: Option<(Entity<MoveDialog>, Subscription)>,
    link_dialog: Option<(Entity<LinkDialog>, Subscription)>,
    /// Waits for "Connect to …?".
    link_waiting: Option<LinkAsk>,
    /// A folder deleted, or a connection duplicated, in the background.
    folder_work: Option<Task<()>>,
    asking: Option<Ask>,
    dialog_focus: FocusHandle,
    /// The button of `Enter` in a question with no field, which has the focus when it opens.
    enter_focus: FocusHandle,
    /// The connection menu of the toolbar, while open.
    picker: Option<Entity<MenuState>>,
    /// The right-click menu of the grid, where it was opened, and the column whose menu it is when
    /// opened on a column header.
    grid_menu: Option<(Point<Pixels>, Option<usize>, Entity<MenuState>)>,
    /// The text of Copy for the shell, being written.
    copying: Option<Task<()>>,
    /// The menu of a Result tab: the slot, and where it opened.
    result_menu: Option<(u64, Point<Pixels>, Entity<MenuState>)>,
    /// The right-click menu of the editor, where it was opened (02, 7).
    editor_menu: Option<(Point<Pixels>, Entity<MenuState>)>,
    /// The foreign keys of a cell that is part of more than one, under it.
    key_menu: Option<KeyMenu>,
    /// The commit mode menu of the status bar, while open.
    mode_menu: Option<Entity<MenuState>>,
    /// The menu of Change All, while open.
    bulk_menu: Option<Entity<MenuState>>,
    bulk_dialog: Option<(Entity<BulkDialog>, Subscription)>,
    index_dialog: Option<(Entity<IndexDialog>, Subscription)>,
    drop_index_dialog: Option<(Entity<DropIndexDialog>, Subscription)>,
    new_collection_dialog: Option<(Entity<NewCollectionDialog>, Subscription)>,
    drop_collection_dialog: Option<(Entity<DropCollectionDialog>, Subscription)>,
    index_menu: Option<IndexMenu>,
    /// The index to drop after the question to connect again.
    index_waiting: Option<DocumentIndex>,
    /// The error mark of the editor under the mouse, and its tooltip once shown.
    mark_hover: Option<MarkHover>,
    history_dialog: Option<(Entity<HistoryDialog>, Subscription)>,
    /// Over the connection dialog when Manage… opened it.
    settings_dialog: Option<(Entity<SettingsDialog>, Subscription)>,
    export_dialog: Option<ExportOpen>,
    /// Where the save panel of the last export was left, while the app runs.
    export_dir: Option<PathBuf>,
    export_work: Option<Task<()>>,
    tables_dialog: Option<(Entity<TablesDialog>, Subscription)>,
    /// Export Tables while it runs: one at a time.
    tables_run: Option<Entity<TablesRun>>,
    /// The export whose list is open, which may have ended.
    tables_shown: Option<Entity<TablesRun>>,
    copy_dialog: Option<(Entity<CopyDialog>, Subscription)>,
    /// Copy Tables while it runs: one at a time, and not with Export Tables.
    copy_run: Option<Entity<CopyRun>>,
    /// The copy whose list is open, which may have ended.
    copy_shown: Option<Entity<CopyRun>>,
    /// Import CSV… of a table.
    import_dialog: Option<(Entity<ImportDialog>, Subscription)>,
    /// Where the open panel of the last import was left, while the app runs.
    import_dir: Option<PathBuf>,
    import_work: Option<Task<()>>,
    /// Where Save to File… left the save panel last, while the app runs.
    query_dir: Option<PathBuf>,
    /// Changes to queries no tab shows: Rename… and Delete Query… of the tree.
    query_write: Option<Task<()>>,
    query_read: Option<Task<()>>,
    /// The name of a query tab edited in place.
    renaming: Option<Renaming>,
    /// The tab the last single click landed on. It may have scrolled the strip, so the second
    /// click of a double click is for this tab, wherever it lands.
    tab_clicked: Option<TabId>,
    /// The failed write of a query the status bar says, until a write works.
    queries_shown: Option<SharedString>,
    /// About querydo, with the notices of the packaged app, if any.
    about: Option<Option<PathBuf>>,
    /// Kept between two openings of History while the app runs.
    history_filters: Filters,
    /// Names of connections deleted while the app runs, for the notice of their tabs.
    deleted: HashMap<ConnectionId, String>,
    /// Files changed on disk, waiting for their question one at a time.
    changed: Vec<(TabId, FileStamp)>,
    /// Tabs whose run waits for the question before dangerous statements, behind another dialog.
    confirms: Vec<TabId>,
    /// After Review & Save… of the question before a result goes: what goes on once the save went
    /// through.
    after_save: Option<(TabId, Pending)>,
    /// The tables a save's deletes cascade to, read while the preview is open.
    cascade_read: Option<Task<()>>,
    /// Connections disconnected by hand: the next Run or Save asks first. Not kept past quitting.
    disconnected: HashSet<ConnectionId>,
    /// The last Test Connection, Delete, Open or Save to report in the status bar.
    status: Option<(Tone, SharedString)>,
    status_work: Option<Task<()>>,
    failed_test: Option<FailedTest>,
    file_work: Option<Task<()>>,
    history_failures: Option<Task<()>>,
    /// The question about an SSH server's key, over every other dialog.
    trusting: Option<Trusting>,
    /// Other servers' keys, asked about one at a time; a key asked about twice waits once.
    trust_queue: Vec<(UnknownKey, Vec<oneshot::Sender<bool>>)>,
    _trust_requests: Task<()>,
    /// The whole window, which takes the focus when what had it goes away: with nothing focused,
    /// macOS greys out every item of the window's menus.
    root_focus: FocusHandle,
    /// As the menu bar was last set.
    menu_shown: Option<menu_bar::Shown>,
    /// The menus the window draws on Linux.
    menu_row: Entity<MenuRow>,
    _subscriptions: Vec<Subscription>,
}

/// What the commands of the menu bar can do now. The window binds a command only then, so macOS
/// greys out its item; its key did nothing at those times before.
#[derive(Default)]
struct MenuCan {
    /// No dialog is open: the window's own commands.
    window: bool,
    /// The connections are read, from a file the app can write: New Folder.
    new_folder: bool,
    /// The tab holds text: Save, Save to File…, Format SQL, Hide and Maximize Results.
    text: bool,
    export: bool,
    export_tables: bool,
    copy_tables: bool,
    value_panel: bool,
    find: bool,
    find_again: bool,
    run: bool,
    run_script: bool,
    cancel: bool,
    suggestions: bool,
    commit_mode: bool,
    commit: bool,
    rollback: bool,
    connection: bool,
    /// One connection, or the group picked in the tree.
    move_to_folder: bool,
    /// Update All… and Delete All… of documents.
    change_all: bool,
    refresh: bool,
    disconnect: bool,
    switch_tab: bool,
}

/// A mark is part of the editor's text, not an element: gpui's own tooltips cannot follow it, so
/// the window does what they do.
struct MarkHover {
    tab: EntityId,
    range: std::ops::Range<usize>,
    error: String,
    at: Point<Pixels>,
    tip: Option<AnyView>,
    _show: Task<()>,
}

/// As long as gpui's tooltips wait.
const MARK_TIP_AFTER: Duration = Duration::from_millis(500);

/// The question about a host key, and every connection waiting for its answer.
struct Trusting {
    dialog: Entity<HostKeyDialog>,
    replies: Vec<oneshot::Sender<bool>>,
    /// Where the focus goes back to.
    before: Option<FocusHandle>,
    _subscription: Subscription,
}

/// Rename on a tab: `Enter` or a click elsewhere keeps the name, `Esc` drops it.
struct Renaming {
    tab: TabId,
    input: Entity<InputState>,
    _subscription: Subscription,
}

struct OpenTab {
    view: TabView,
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone)]
enum TabView {
    /// A draft, a file, a saved query, or a table.
    Query(Entity<QueryTab>),
    /// A collection of points.
    Collection(Entity<CollectionView>),
    /// A collection of documents.
    Documents(Entity<DocumentsView>),
}

impl OpenTab {
    fn query(&self) -> Option<&Entity<QueryTab>> {
        match &self.view {
            TabView::Query(tab) => Some(tab),
            TabView::Collection(_) | TabView::Documents(_) => None,
        }
    }

    fn collection(&self) -> Option<&Entity<CollectionView>> {
        match &self.view {
            TabView::Collection(view) => Some(view),
            TabView::Query(_) | TabView::Documents(_) => None,
        }
    }

    fn documents(&self) -> Option<&Entity<DocumentsView>> {
        match &self.view {
            TabView::Documents(view) => Some(view),
            TabView::Query(_) | TabView::Collection(_) => None,
        }
    }

    fn id(&self, cx: &App) -> TabId {
        match &self.view {
            TabView::Query(tab) => tab.read(cx).id(),
            TabView::Collection(view) => view.read(cx).id(),
            TabView::Documents(view) => view.read(cx).id(),
        }
    }

    fn editor(&self, cx: &App) -> Option<Entity<EditorState>> {
        Some(self.query()?.read(cx).shown_editor(cx))
    }

    fn find(&self, cx: &App) -> Option<Entity<FindBar>> {
        match &self.view {
            TabView::Query(tab) => Some(tab.read(cx).find_bar(cx)),
            TabView::Collection(view) => view.read(cx).json_find().cloned(),
            TabView::Documents(view) => view.read(cx).text_find().cloned(),
        }
    }

    fn connection(&self, cx: &App) -> Option<ConnectionId> {
        match &self.view {
            TabView::Query(tab) => tab.read(cx).connection(),
            TabView::Collection(view) => Some(view.read(cx).connection()),
            TabView::Documents(view) => Some(view.read(cx).connection()),
        }
    }

    fn shown_table(&self, cx: &App) -> Option<Entity<TableState<ResultGrid>>> {
        match &self.view {
            TabView::Query(tab) => tab.read(cx).shown_table(),
            TabView::Collection(view) => view.read(cx).shown_table(),
            TabView::Documents(view) => view.read(cx).shown_table(),
        }
    }

    fn title(&self, cx: &App) -> SharedString {
        match &self.view {
            TabView::Query(tab) => tab.read(cx).title(),
            TabView::Collection(view) => view.read(cx).title(),
            TabView::Documents(view) => view.read(cx).name().collection.into(),
        }
    }

    fn exporting<'a>(&self, cx: &'a App) -> Option<&'a Exporting> {
        match &self.view {
            TabView::Query(tab) => tab.read(cx).exporting(),
            TabView::Collection(view) => view.read(cx).exporting(),
            TabView::Documents(view) => view.read(cx).exporting(),
        }
    }

    /// A table tab.
    fn table(&self, cx: &App) -> Option<&Entity<QueryTab>> {
        self.query().filter(|tab| tab.read(cx).is_table())
    }
}

/// What Delete Folder… says, as the file was when it asked.
struct FolderQuestion {
    id: FolderId,
    name: String,
    explanation: String,
    /// A line for each folder inside that gets a number on the way.
    renamed: Vec<String>,
}

/// What the window asks about in a dialog.
enum Ask {
    /// A draft with text, or a file with unsaved changes.
    Close(TabId),
    /// The file changed on disk. `saving`: asked before a save, which goes on after Keep Mine.
    Changed {
        tab: TabId,
        stamp: FileStamp,
        saving: bool,
    },
    /// The file is not UTF-8 text, so it does not open.
    NotUtf8(PathBuf),
    /// The question before dangerous statements of a tab's run.
    Dangerous(TabId),
    /// The tab's transaction is open; `then` waits for it to end.
    Transaction { tab: TabId, then: AfterEnd },
    /// Quitting rolls back every open transaction.
    Quit,
    /// The statements that save the edits of a result.
    Save {
        tab: TabId,
        slot: u64,
        plan: SavePlan,
        /// The tables whose rows go with the rows deleted, once read.
        cascade: Option<SharedString>,
    },
    /// The commands that save the edits of documents, and their text.
    SaveDocuments {
        tab: TabId,
        plan: Arc<DocumentSavePlan>,
        text: SharedString,
    },
    /// The tab closes, and many of its documents are being changed.
    StopBulk(TabId),
    /// Tabs on the connection run a statement, or more than one has a transaction.
    Disconnect(ConnectionId),
    /// The first Run or Save after a Disconnect by hand.
    Reconnect {
        tab: TabId,
        connection: ConnectionId,
        then: Reconnect,
    },
    /// Delete Query… of the tree.
    DeleteQuery(QueryId),
    /// Files are there that the save panel did not ask about.
    Replace(Box<ReplaceFiles>),
    /// Results with cells not saved would go; `then` waits.
    Unsaved {
        tab: TabId,
        then: Pending,
        title: SharedString,
        explanation: SharedString,
        /// The result Review & Save… shows, and those Discard Edits clears.
        slot: u64,
        slots: Vec<u64>,
    },
}

/// What waits for the question about cells not saved.
#[derive(Clone, Copy)]
enum Pending {
    Run(RunMode),
    RunAgain(u64),
    Resume,
    Close,
    /// × of a Result tab.
    CloseResult(u64),
    /// Close Other Results of a Result tab's menu.
    CloseOtherResults(u64),
}

/// What waits for "Connect to …?".
#[derive(Clone, Copy)]
enum Reconnect {
    Run(Pending),
    /// Run on the tab of a collection.
    Read,
    /// Run or Run to Stage at Pipeline.
    Stages(Upto),
    /// The names of the question where a key points.
    Names,
    /// A change of many documents.
    Bulk(BulkStep),
    /// Create Index…, or Drop Index… of the one that waits.
    Index {
        drops: bool,
    },
    Save,
}

/// What a question about an open transaction does once it ends.
enum AfterEnd {
    /// Auto-commit, or manual commit.
    Mode(bool),
    Close,
    Switch(Box<SavedConnection>),
    /// Save of the connection being edited; `rest` are the tabs to ask about next.
    Save {
        tested: bool,
        rest: Vec<TabId>,
    },
    Disconnect(ConnectionId),
}

/// Opens the window and logs when its first frame is drawn, with the editor taking keys.
pub fn open(started: Instant, cx: &mut App) {
    let _doing = watchdog::doing("open the main window");
    let mut options = TitleBar::window_options();
    if let Some(titlebar) = options.titlebar.as_mut() {
        titlebar.title = Some("querydo".into());
        titlebar.traffic_light_position = Some(point(px(12.), px(16.)));
    }
    // GNOME on Wayland matches the window to querydo.desktop of the .deb by this id.
    options.app_id = Some("querydo".into());
    options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
        None,
        size(px(1200.), px(760.)),
        cx,
    )));
    options.window_min_size = Some(size(px(720.), px(420.)));
    let opened = gpui_kit::open_window(options, cx, |window, cx| {
        window.on_next_frame(move |_, _| first_frame(started));
        cx.new(|cx| MainWindow::new(window, cx))
    });
    if let Err(error) = opened {
        tracing::error!("cannot open the main window: {error}");
        cx.quit();
    }
}

fn first_frame(started: Instant) {
    let epoch_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    tracing::info!(
        since_main_ms = started.elapsed().as_millis() as u64,
        epoch_ms = epoch_ms as u64,
        "first frame"
    );
}

/// The connection picker of the toolbar keeps one width, so Run and the buttons after it stay put
/// when the tab's connection changes. A window too narrow for the toolbar takes the room from the
/// picker, down to `PICKER_MIN_WIDTH`, so History stays in the window.
const PICKER_WIDTH: f32 = 280.;
const PICKER_MIN_WIDTH: f32 = 160.;
/// The rows of the editor's menu, for the keys.
const EDITOR_MENU_ITEMS: usize = 4;
const GROUP_MENU_ITEMS: usize = 3;
/// Tabs of the open group shrink to this when the strip is full; labels to [`GROUP_MIN`], and are
/// no wider than [`GROUP_MAX`].
const TAB_MIN: f32 = 96.;
/// A tab being renamed keeps the room of its field, and the × after it.
const TAB_RENAMING: f32 = 176.;
const GROUP_MIN: f32 = 80.;
const GROUP_MAX: f32 = 160.;
/// Tabs give up room before labels, which shrink only once the tabs are at [`TAB_MIN`]: flex
/// shares the room to give up by this times the width, against 1 for a label.
const TAB_SHRINK: f32 = 1000.;

struct GroupLook {
    name: SharedString,
    /// The tooltip's first line: name, database, environment.
    about: SharedString,
    color: EnvironmentColor,
}

/// How narrow a label may get: [`GROUP_MIN`], or less when its name and count need less, so a
/// short label is not widened.
fn label_least(name: &str, count: Option<usize>, window: &Window, cx: &App) -> Pixels {
    let family = cx.theme().font_family.clone();
    let width = |text: &str, weight: FontWeight| {
        let run = TextRun {
            len: text.len(),
            font: Font {
                weight,
                ..font(family.clone())
            },
            color: Hsla::default(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        window
            .text_system()
            .shape_line(text.to_owned().into(), px(TEXT_SM), &[run], None)
            .width
    };
    // The cell's padding and border, the fill's padding.
    let mut least = width(name, FontWeight::SEMIBOLD) + px(2. * 6. + 1. + 2. * 8.);
    if let Some(count) = count {
        least += px(6.) + width(&count.to_string(), FontWeight::MEDIUM);
    }
    least.min(px(GROUP_MIN))
}

/// Run to Stage, in the place of Run Script while Pipeline is in front.
fn run_to_stage(view: &DocumentsView, cx: &Context<MainWindow>) -> AnyElement {
    let label: SharedString = t!("pipeline.run_to_stage").into();
    let why = match view.stage_at_cursor(cx) {
        Some(_) => t!("pipeline.to_cursor"),
        None => t!("pipeline.no_stage"),
    };
    let button = ui::button::tool("run-to-stage", None, Some(label))
        .ghost()
        .disabled(!view.can_run_to_stage(cx))
        .on_click(cx.listener(|this, _, window, cx| this.run(RunMode::Script, window, cx)));
    let (key, tip) = ("cmd-shift-enter", Tooltip::new("run-to-stage-tooltip", why));
    let (button, tip) = match cfg!(target_os = "linux") {
        true => (button, tip.keys(key)),
        false => (
            button.child(ui::label::kbd(crate::shortcuts::label(key))),
            tip,
        ),
    };
    ui::tooltip::around("run-to-stage-tip", ui::button::in_title_bar(button), tip)
        .into_any_element()
}

/// Run, Run Script or Cancel of the toolbar, with its key: on the button on macOS; in a tooltip on
/// Linux, where "Ctrl+Shift+Enter" would push History out of the narrowest window.
fn with_key(
    id: &'static str,
    name: SharedString,
    key: &str,
    button: gpui_kit::component::button::Button,
) -> AnyElement {
    if cfg!(target_os = "linux") {
        ui::tooltip::around(
            SharedString::from(format!("{id}-tip")),
            ui::button::in_title_bar(button),
            Tooltip::new(SharedString::from(format!("{id}-tooltip")), name).keys(key),
        )
        .into_any_element()
    } else {
        ui::button::in_title_bar(button.child(ui::label::kbd(crate::shortcuts::label(key))))
            .into_any_element()
    }
}

fn is_connected(tab: &Entity<QueryTab>, cx: &App) -> bool {
    matches!(tab.read(cx).session_view(), SessionView::Connected(_))
}

/// What a toast says of a run that ended in the tab titled `tab`.
fn ended_toast(ended: &RunEnd, tab: SharedString) -> Toast {
    match ended {
        RunEnd::Finished { time, outcome } => Toast::new(
            Tone::Ok,
            t!("toast.finished", tab = tab, time = time, outcome = outcome),
        ),
        RunEnd::Failed(reason) => {
            Toast::new(Tone::Err, t!("toast.failed", tab = tab, reason = reason))
        }
        RunEnd::Told(tone, text) => Toast::new(*tone, t!("toast.told", tab = tab, text = text)),
    }
}

/// The 2 px line under the open group's label and tabs.
fn group_line(fill: Hsla) -> Div {
    div()
        .absolute()
        .bottom_0()
        .left_0()
        .right_0()
        .h(px(2.))
        .bg(fill)
}

#[derive(Clone, Copy)]
enum GroupCommand {
    NewTab,
    Close,
    CloseOthers,
}

impl MainWindow {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sidebar = cx.new(Sidebar::new);
        let (index, restored, in_use) = match cx.try_global::<Workspaces>() {
            Some(workspaces) => {
                let restored = match &workspaces.workspace {
                    Some(workspace) => {
                        let _doing = watchdog::doing("read the workspace");
                        workspace::restore(
                            workspace,
                            &workspaces.index,
                            workspaces.queries.as_deref(),
                        )
                    }
                    None => Vec::new(),
                };
                (workspaces.index.clone(), restored, workspaces.in_use)
            }
            None => (WorkspaceIndex::default(), Vec::new(), false),
        };
        sidebar.update(cx, |sidebar, cx| {
            sidebar.set_open_folders(&index.open_folders, cx)
        });
        watchdog::set_window_visible(window.is_visible());
        let (questions, mut requests) = mpsc::unbounded_channel();
        cx.set_global(HostKeyQuestions(questions));
        let trust_requests = cx.spawn_in(window, async move |this, cx| {
            while let Some(request) = requests.recv().await {
                if this
                    .update_in(cx, |this, window, cx| this.ask_trust(request, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        let subscriptions = vec![
            cx.observe_window_visibility(window, |_, visibility, _, _| {
                watchdog::set_window_visible(visibility.is_visible());
            }),
            cx.observe_window_appearance(window, |_, window, cx| {
                theme::follow_appearance(window, cx);
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.check_files(window, cx);
                }
            }),
            cx.observe(&sidebar, |this, _, cx| {
                this.follow_connections(cx);
                this.follow_failed_test(cx);
                cx.notify();
            }),
            cx.subscribe_in(&sidebar, window, |this, _, event, window, cx| match event {
                SidebarEvent::New(folder) => {
                    this.open_connection_dialog_in(None, *folder, None, window, cx);
                }
                SidebarEvent::Duplicate(saved) => this.duplicate(saved.clone(), window, cx),
                SidebarEvent::MoveToFolder(keys) => this.open_move(keys.clone(), window, cx),
                SidebarEvent::Dropped(keys, to) => this.move_dropped(keys, *to, cx),
                SidebarEvent::DeleteFolder(id) => this.ask_delete_folder(*id, window, cx),
                SidebarEvent::OpenFolders => this.save_index(cx),
                SidebarEvent::Failed(text) => {
                    this.status = Some((Tone::Err, text.clone()));
                    cx.notify();
                }
                SidebarEvent::Pressed(id) => this.open_group(Some(*id), false, window, cx),
                SidebarEvent::NewTab(saved) => {
                    this.new_draft(Some(saved.id), window, cx);
                }
                SidebarEvent::Edit(saved) => {
                    this.open_connection_dialog(Some(saved.clone()), None, window, cx)
                }
                SidebarEvent::Test(saved) => this.test_connection(saved.clone(), window, cx),
                SidebarEvent::Disconnect(saved) => this.ask_disconnect(saved.id, window, cx),
                SidebarEvent::Delete(saved) => this.ask_delete(saved.clone(), window, cx),
                SidebarEvent::CopiedName => {
                    this.toast(Toast::new(Tone::Ok, t!("toast.copied_name")), cx)
                }
                SidebarEvent::OpenQuery(id) => this.open_query(*id, window, cx),
                SidebarEvent::RenameQuery(id, name) => this.rename_query(*id, name.clone(), cx),
                SidebarEvent::SaveQueryToFile(id) => this.save_query_to_file(*id, window, cx),
                SidebarEvent::DeleteQuery(id) => {
                    if !this.dialog_open() {
                        this.ask(Ask::DeleteQuery(*id), window, cx)
                    }
                }
                SidebarEvent::SelectRows(saved, sql) => {
                    this.select_rows(saved.clone(), sql, window, cx)
                }
                SidebarEvent::OpenTable(open) => this.open_table(open.clone(), window, cx),
                SidebarEvent::OpenCollection(saved, name, page) => {
                    this.open_collection(saved.id, name, *page, window, cx)
                }
                SidebarEvent::OpenDocuments(saved, name, page) => {
                    this.open_documents(saved.id, name, *page, window, cx)
                }
                SidebarEvent::ExportCollection(saved, name) => {
                    this.open_collection_export(saved, name, window, cx)
                }
                SidebarEvent::ChangeIndexes {
                    connection,
                    name,
                    collection,
                    drops,
                } => {
                    let drops = drops.clone();
                    this.ask_index_of(*connection, name, collection, drops, window, cx)
                }
                SidebarEvent::NewCollection(saved, database) => {
                    this.ask_new_collection(saved, database, window, cx)
                }
                SidebarEvent::DropCollection(saved, name, collection) => {
                    this.ask_drop_collection(saved, name, collection, window, cx)
                }
                SidebarEvent::ImportCsv {
                    saved,
                    metadata,
                    namespace,
                    table,
                    in_sql,
                } => {
                    if let Some(kind) = saved.config.kind.sql() {
                        let target = ImportTarget {
                            saved: saved.clone(),
                            kind,
                            metadata: metadata.clone(),
                            namespace: namespace.clone(),
                            table: table.clone(),
                            in_sql: in_sql.clone(),
                        };
                        this.open_import(target, window, cx)
                    }
                }
                SidebarEvent::ExportTables {
                    saved,
                    metadata,
                    start,
                } => this.open_export_tables(
                    saved.clone(),
                    metadata.clone(),
                    start.clone(),
                    window,
                    cx,
                ),
                SidebarEvent::CopyTables {
                    saved,
                    metadata,
                    start,
                } => this.open_copy_tables(
                    saved.clone(),
                    metadata.clone(),
                    start.clone(),
                    window,
                    cx,
                ),
            }),
            cx.on_app_quit(|this, cx| {
                this.quit(cx);
                async {}
            }),
            cx.on_release(|this, cx| this.flush(cx)),
        ];
        let value_panel = cx.new(|cx| ValuePanel::new(window, cx));
        let mut subscriptions = subscriptions;
        subscriptions.push(
            cx.subscribe_in(
                &value_panel,
                window,
                |this, _, event, window, cx| match event {
                    PanelEvent::Copied => {
                        this.toast(Toast::new(Tone::Ok, t!("toast.copied_value")), cx)
                    }
                    PanelEvent::CopiedPath => {
                        this.toast(Toast::new(Tone::Ok, t!("toast.copied_path")), cx)
                    }
                    PanelEvent::Close => this.set_value_panel(false, window, cx),
                    PanelEvent::Vectors(pick) => this.read_point(pick.clone(), true, window, cx),
                    PanelEvent::PickDot(pick, dot) => {
                        this.on_graph(pick, |view, cx| view.pick_dot(*dot, cx), cx)
                    }
                    PanelEvent::AddSimilar(pick) => {
                        let dot = pick.row;
                        this.on_graph(pick, |view, cx| view.add_similar(dot, cx), cx)
                    }
                },
            ),
        );
        let layout = index.layout.clone().unwrap_or_default();
        let mut this = Self {
            sidebar,
            show_sidebar: true,
            sidebar_width: px(layout
                .sidebar_width
                .filter(|width| *width > 0.)
                .map_or(SIDEBAR_WIDTH, |width| width.clamp(SIDEBAR_MIN, SIDEBAR_MAX))),
            splitting: None,
            editor_height: px(layout
                .editor_height
                .filter(|height| *height > 0.)
                .unwrap_or(EDITOR_HEIGHT)),
            results_state: layout.results.unwrap_or_default(),
            splitting_editor: None,
            pipeline_height: px(layout
                .pipeline_height
                .filter(|height| *height > 0.)
                .unwrap_or(PIPELINE_HEIGHT)),
            splitting_pipeline: None,
            pipeline_drawn: Rc::default(),
            drawn: Rc::default(),
            results_focus: cx.focus_handle(),
            value_panel,
            value_panel_open: layout.value_panel.unwrap_or(false),
            value_panel_width: px(layout
                .value_panel_width
                .filter(|width| *width > 0.)
                .map_or(value_panel::WIDTH, |width| {
                    width.max(value_panel::MIN_WIDTH)
                })),
            splitting_panel: None,
            value_row: Rc::default(),
            toasts: cx.new(|_| Toasts::new(BAR_HEIGHT)),
            result_footer: Cell::new(false),
            tabs: Vec::new(),
            tab_scroll: ScrollHandle::new(),
            group_last: HashMap::new(),
            group_menu: None,
            result_menu: None,
            closing: Vec::new(),
            closing_now: None,
            active: 0,
            index,
            index_write: None,
            index_newest: workspace::Newest::default(),
            in_use,
            connection_dialog: None,
            deleting: None,
            deleting_folder: None,
            move_dialog: None,
            link_dialog: None,
            link_waiting: None,
            folder_work: None,
            asking: None,
            dialog_focus: cx.focus_handle(),
            enter_focus: cx.focus_handle(),
            picker: None,
            grid_menu: None,
            copying: None,
            editor_menu: None,
            key_menu: None,
            mode_menu: None,
            bulk_menu: None,
            bulk_dialog: None,
            index_dialog: None,
            drop_index_dialog: None,
            new_collection_dialog: None,
            drop_collection_dialog: None,
            index_menu: None,
            index_waiting: None,
            mark_hover: None,
            history_dialog: None,
            settings_dialog: None,
            export_dialog: None,
            tables_dialog: None,
            tables_run: None,
            tables_shown: None,
            copy_dialog: None,
            copy_run: None,
            copy_shown: None,
            export_dir: None,
            export_work: None,
            import_dialog: None,
            import_dir: None,
            import_work: None,
            query_dir: None,
            query_write: None,
            query_read: None,
            renaming: None,
            tab_clicked: None,
            queries_shown: None,
            failed_test: None,
            about: None,
            history_filters: Filters::default(),
            deleted: HashMap::new(),
            changed: Vec::new(),
            confirms: Vec::new(),
            after_save: None,
            cascade_read: None,
            disconnected: HashSet::new(),
            status: None,
            status_work: None,
            file_work: None,
            history_failures: None,
            trusting: None,
            trust_queue: Vec::new(),
            _trust_requests: trust_requests,
            root_focus: cx.focus_handle(),
            menu_shown: None,
            menu_row: cx.new(|_| MenuRow::default()),
            _subscriptions: subscriptions,
        };
        this.follow_history(cx);
        // What had the focus went away, as the tree when the sidebar hides: the focus goes to the
        // editor, else most items of the menu bar would be greyed out.
        let lost = cx.on_focus_lost(window, |this, window, cx| {
            if !this.dialog_open() {
                this.focus_editor(window, cx);
            }
            if !this.root_focus.contains_focused(window, cx) {
                window.focus(&this.root_focus, cx);
            }
        });
        this._subscriptions.push(lost);
        // Alt let go in another window, after Alt+Tab: the menu row's letters stay underlined.
        let left = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.menu_row
                    .update(cx, |row, cx| row.set_modifiers(Modifiers::default(), cx));
            }
        });
        this._subscriptions.push(left);
        this._subscriptions
            .push(cx.observe_global::<Workspaces>(Self::follow_queries));
        let weak = cx.entity().downgrade();
        // The close button quits too: it asks while a transaction is open.
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| this.request_quit(false, window, cx))
                .unwrap_or(true)
        });
        for tab in workspace::in_place(restored, &this.index) {
            match tab {
                Kept::Query(restored) => {
                    this.push_tab(
                        restored.record,
                        &restored.text,
                        restored.bom,
                        restored.name,
                        window,
                        cx,
                    );
                }
                Kept::Collection(record) => {
                    this.push_collection(record, window, cx);
                }
                Kept::Documents(record) => {
                    this.push_documents(record, window, cx);
                }
            }
        }
        if this.tabs.is_empty() {
            this.new_draft(None, window, cx);
        } else {
            let active = this.index.active.and_then(|id| this.position(id, cx));
            this.activate(active.unwrap_or(0), window, cx);
        }
        this
    }

    fn dialog_open(&self) -> bool {
        self.trusting.is_some()
            || self.connection_dialog.is_some()
            || self.deleting.is_some()
            || self.deleting_folder.is_some()
            || self.move_dialog.is_some()
            || self.link_dialog.is_some()
            || self.asking.is_some()
            || self.history_dialog.is_some()
            || self.settings_dialog.is_some()
            || self.export_dialog.is_some()
            || self.tables_dialog.is_some()
            || self.tables_shown.is_some()
            || self.copy_dialog.is_some()
            || self.copy_shown.is_some()
            || self.import_dialog.is_some()
            || self.bulk_dialog.is_some()
            || self.index_dialog.is_some()
            || self.drop_index_dialog.is_some()
            || self.new_collection_dialog.is_some()
            || self.drop_collection_dialog.is_some()
            || self.about.is_some()
    }

    /// A history that did not open, or a write that failed, says so in the status bar until the
    /// next write works.
    fn follow_history(&mut self, cx: &mut Context<Self>) {
        let Some(history) = cx.try_global::<History>() else {
            return;
        };
        let mut shown: Option<SharedString> = None;
        if let Err(reason) = history.store() {
            let text: SharedString = history::not_saved(&reason).into();
            self.status = Some((Tone::Warn, text.clone()));
            shown = Some(text);
        }
        let mut failures = history.failures();
        self.history_failures = Some(cx.spawn(async move |this, cx| {
            while failures.changed().await.is_ok() {
                let failure = failures.borrow_and_update().clone();
                let updated = this.update(cx, |this, cx| {
                    match failure {
                        Some(reason) => {
                            let text: SharedString = history::not_saved(&reason).into();
                            this.status = Some((Tone::Warn, text.clone()));
                            shown = Some(text);
                        }
                        None => {
                            let ours = this
                                .status
                                .as_ref()
                                .is_some_and(|(_, text)| Some(text) == shown.as_ref());
                            if ours {
                                this.status = None;
                            }
                            shown = None;
                        }
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        }));
    }

    pub fn sidebar(&self) -> &Entity<Sidebar> {
        &self.sidebar
    }

    /// The tab in front, when it has a FILTER field.
    fn active_filter(&self) -> Option<FilterTab> {
        let points = self.active_collection().cloned().map(FilterTab::Points);
        points.or_else(|| self.active_documents().cloned().map(FilterTab::Documents))
    }

    /// The collection of documents in front.
    pub fn active_documents(&self) -> Option<&Entity<DocumentsView>> {
        self.tabs.get(self.active)?.documents()
    }

    /// The active tab when it is a collection's.
    pub fn active_collection(&self) -> Option<&Entity<CollectionView>> {
        self.tabs.get(self.active)?.collection()
    }

    /// The grid the active tab shows: of a result, of a part of Properties, or of points.
    fn shown_grid(&self, cx: &App) -> Option<Entity<TableState<ResultGrid>>> {
        self.tabs[self.active].shown_table(cx)
    }

    /// The active tab when it is a draft or a file.
    pub fn active_query(&self) -> Option<&Entity<QueryTab>> {
        self.tabs[self.active].query()
    }

    /// The active tab when it is a table tab.
    pub fn active_table(&self, cx: &App) -> Option<&Entity<QueryTab>> {
        self.tabs.get(self.active)?.table(cx)
    }

    /// The active tab when it holds text: Save, Format, suggestions and the layout of the
    /// results are its own, not a table tab's.
    fn active_text(&self, cx: &App) -> Option<&Entity<QueryTab>> {
        self.active_query().filter(|tab| !tab.read(cx).is_table())
    }

    pub fn menu_row(&self) -> &Entity<MenuRow> {
        &self.menu_row
    }

    /// The editor of the active tab; a collection has none.
    pub fn active_editor(&self, cx: &App) -> Option<Entity<EditorState>> {
        self.tabs[self.active].editor(cx)
    }

    /// The find bar of the active tab's editor, open or not.
    pub fn active_find(&self, cx: &App) -> Option<Entity<FindBar>> {
        self.tabs[self.active].find(cx)
    }

    /// Find, Replace, Find Next and Find Previous go to the active tab's editor, when it shows
    /// and no dialog is open.
    fn find(
        &mut self,
        act: impl FnOnce(&mut FindBar, &mut Window, &mut Context<FindBar>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open()
            || self.results_state == ResultsState::Maximized && self.active_query().is_some()
        {
            return;
        }
        if let Some(find) = self.active_find(cx) {
            find.update(cx, |find, cx| act(find, window, cx));
            cx.notify();
        }
    }

    /// Find in the results: `⌘F` with the focus in the grid opens the bar of the Result tab shown
    /// (`open`); `⌘G` and `⇧⌘G` go on in it while it is open.
    pub(crate) fn find_in_results(
        &mut self,
        open: bool,
        act: impl FnOnce(&mut ResultFind, &mut Window, &mut Context<ResultFind>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let find = match (&self.tabs[self.active].view, open) {
            (TabView::Query(tab), true) => tab.update(cx, |tab, cx| tab.result_find(window, cx)),
            (TabView::Query(tab), false) => tab.read(cx).shown_find(cx),
            (TabView::Collection(view), true) => {
                view.update(cx, |view, cx| view.result_find(window, cx))
            }
            (TabView::Collection(view), false) => view.read(cx).shown_find(cx),
            (TabView::Documents(view), true) => {
                view.update(cx, |view, cx| view.result_find(window, cx))
            }
            (TabView::Documents(view), false) => view.read(cx).shown_find(cx),
        };
        if let Some(find) = find {
            find.update(cx, |find, cx| act(find, window, cx));
            cx.notify();
        }
    }

    fn active_connection(&self, cx: &App) -> Option<ConnectionId> {
        self.tabs[self.active].connection(cx)
    }

    fn position(&self, id: TabId, cx: &App) -> Option<usize> {
        self.tabs.iter().position(|open| open.id(cx) == id)
    }

    fn push_tab(
        &mut self,
        record: Tab,
        text: &str,
        bom: bool,
        name: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let kind = record
            .connection
            .and_then(|id| self.sidebar.read(cx).connection(id))
            .and_then(|saved| saved.config.kind.sql())
            .unwrap_or(highlight::NO_CONNECTION);
        let tab = cx.new(|cx| QueryTab::new(record, text, bom, name, kind, window, cx));
        let subscriptions = vec![
            cx.observe(&tab, |this, _, cx| {
                this.sync_connected(cx);
                cx.notify();
            }),
            cx.subscribe_in(
                &tab,
                window,
                |this, tab, event: &TabEvent, window, cx| match event {
                    TabEvent::Changed => this.save_index(cx),
                    TabEvent::RunStarted => {
                        if this.active_query() == Some(tab) {
                            this.reveal_results(cx);
                        }
                    }
                    TabEvent::Confirm => {
                        this.confirms.push(tab.read(cx).id());
                        this.ask_next_confirm(window, cx);
                    }
                    TabEvent::SaveEnded(saved) => {
                        let id = tab.read(cx).id();
                        if let Some((_, then)) =
                            this.after_save.take_if(|(waiting, _)| *waiting == id)
                            && *saved
                        {
                            this.go_on(id, then, window, cx);
                        }
                    }
                    TabEvent::Opened => {
                        let id = tab.read(cx).id();
                        if !this.dialog_open()
                            && let Some(ix) = this.position(id, cx)
                        {
                            this.activate(ix, window, cx);
                            this.review_edits(window, cx);
                        }
                    }
                    TabEvent::RunEnded(ended) => {
                        let toast = ended_toast(ended, tab.read(cx).title());
                        this.tell_unseen(tab.read(cx).id(), toast, cx)
                    }
                    TabEvent::Exported(done) => {
                        let toast = Toast::new(Tone::Ok, done.clone());
                        this.tell_unseen(tab.read(cx).id(), toast, cx)
                    }
                    TabEvent::ExportEnded(tone, text, file) => {
                        let id = tab.read(cx).id();
                        this.export_ended(id, *tone, text.clone(), file.clone(), window, cx)
                    }
                    TabEvent::QuerySaved(saved) => {
                        if *saved {
                            let tab = tab.read(cx);
                            let place = this.queries_place(tab.connection(), cx);
                            let text = t!("toast.saved_query", name = tab.title(), place = place);
                            this.toast(Toast::new(Tone::Ok, text), cx);
                        }
                    }
                    TabEvent::Follow(target) => {
                        let connection = tab.read(cx).connection();
                        this.follow(connection, target.clone(), window, cx)
                    }
                    TabEvent::Visual(VisualEvent::Copied) => {
                        this.toast(Toast::new(Tone::Ok, t!("visual.sql.copied")), cx)
                    }
                    TabEvent::Visual(VisualEvent::ReadAgain) => {
                        let tab = tab.clone();
                        this.read_visual_again(&tab, window, cx)
                    }
                    TabEvent::RunData => {
                        if this.active_query() == Some(tab) {
                            this.run_with(Pending::Run(RunMode::Statement), window, cx);
                        }
                    }
                },
            ),
        ];
        let ix = tab_groups::insert_at(&self.keys(cx), &tab.read(cx).connection());
        self.insert_tab(
            ix,
            OpenTab {
                view: TabView::Query(tab),
                _subscriptions: subscriptions,
            },
        );
        ix
    }

    /// The toast of an export that no tab says by itself: with the way to its tab, or to its file.
    fn export_ended(
        &mut self,
        id: TabId,
        tone: Tone,
        text: SharedString,
        file: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut toast = Toast::new(tone, text);
        if self.position(id, cx).is_some_and(|ix| ix != self.active) {
            toast = toast.action(t!("toast.show_tab"), self.show_tab(id, cx));
        } else if let Some(file) = file {
            toast = toast.action(
                crate::system::on_linux(
                    t!("export.show_in_finder"),
                    t!("export.show_in_finder_linux"),
                ),
                move |_, cx| cx.reveal_path(&file),
            );
        }
        self.toast(toast, cx);
        self.settle_quit(window, cx);
    }

    /// The tab of a collection, in the group of its connection.
    fn push_collection(
        &mut self,
        record: CollectionTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let connection = record.connection;
        let view = cx.new(|cx| CollectionView::new(record, window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&view, window, |this, view, _: &ReadAgain, window, cx| {
                this.read_collection(view, false, window, cx);
            }),
            cx.subscribe_in(&view, window, |this, _, _: &ShowPanel, window, cx| {
                this.set_value_panel(true, window, cx);
            }),
            cx.subscribe_in(&view, window, |this, view, _: &PageShown, window, cx| {
                let read = view.read(cx);
                // Data of a tab reopened at Visualize waits for Load; behind Open Properties it was
                // asked for, as a table's is.
                if read.page() == CollectionPage::Properties || read.is_woken() {
                    this.wake_collection(false, window, cx);
                }
                this.focus_editor(window, cx);
            }),
            cx.subscribe(&view, |this, _, _: &Changed, cx| this.save_index(cx)),
            cx.observe(&view, |this, _, cx| {
                this.sync_connected(cx);
                cx.notify();
            }),
            cx.subscribe(&view, |this, view, Ended(ended), cx| {
                let toast = ended_toast(ended, view.read(cx).title());
                this.tell_unseen(view.read(cx).id(), toast, cx)
            }),
            cx.subscribe_in(
                &view,
                window,
                |this, view, ExportEnded(tone, text, file), window, cx| {
                    let id = view.read(cx).id();
                    this.export_ended(id, *tone, text.clone(), file.clone(), window, cx)
                },
            ),
        ];
        let ix = tab_groups::insert_at(&self.keys(cx), &Some(connection));
        self.insert_tab(
            ix,
            OpenTab {
                view: TabView::Collection(view),
                _subscriptions: subscriptions,
            },
        );
        ix
    }

    /// Double-click, `Enter`, Open Collection or Open Properties in the tree: the collection's
    /// tab, else a new one. One already there keeps the points it shows.
    fn open_collection(
        &mut self,
        connection: ConnectionId,
        name: &str,
        page: CollectionPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        let ix = self.collection_tab(connection, name, page, window, cx);
        if let Some(view) = self.tabs[ix].collection() {
            view.update(cx, |view, cx| {
                view.wake();
                // Open Collection leaves Visualize in front when it was.
                let properties = CollectionPage::Properties;
                if page == properties || view.page() == properties {
                    view.set_page(page, window, cx);
                }
            });
        }
        self.activate(ix, window, cx);
    }

    /// Open Collection of the history: the tab takes the conditions of the entry.
    fn open_points(
        &mut self,
        connection: ConnectionId,
        read: &PointsRead,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let page = match read.visualize {
            true => CollectionPage::Visualize,
            false => CollectionPage::Data,
        };
        let ix = self.collection_tab(connection, &read.collection, page, window, cx);
        if let Some(view) = self.tabs[ix].collection() {
            view.update(cx, |view, cx| view.fill(read, window, cx));
        }
        self.activate(ix, window, cx);
    }

    /// The tab of a collection, a new one at `page` when none is open.
    fn collection_tab(
        &mut self,
        connection: ConnectionId,
        name: &str,
        page: CollectionPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let found = self.tabs.iter().position(|open| {
            open.collection().is_some_and(|view| {
                let view = view.read(cx);
                view.connection() == connection && view.collection() == name
            })
        });
        found.unwrap_or_else(|| {
            let mut record = CollectionTab::new(TabId::new(), connection, name.to_owned());
            record.page = page;
            self.push_collection(record, window, cx)
        })
    }

    /// The collection in front reads its points: when asked (`force`), once the user asked for them
    /// before, or when its connection is open already.
    fn wake_collection(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_collection() else {
            return;
        };
        let read = view.read(cx);
        let connection = read.connection();
        let known = self.sidebar.read(cx).connection(connection).is_some();
        let asked = force || read.is_woken() || self.sidebar.read(cx).is_connected(connection, cx);
        let blank = match read.page() {
            CollectionPage::Data => read.is_blank() && (force || !read.waits_for_run()),
            // Runs only when asked.
            CollectionPage::Visualize => false,
            CollectionPage::Properties => read.is_properties_blank(),
        };
        if known && blank && asked {
            self.run(RunMode::Statement, window, cx);
        }
    }

    /// The tab of a collection of documents, in the group of its connection.
    fn push_documents(
        &mut self,
        record: DocumentsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let connection = record.connection;
        let database = self.sidebar.read(cx).connection(connection);
        let database = database.map(|saved| saved.config.kind);
        let view = cx.new(|cx| {
            let mut view = DocumentsView::new(record, window, cx);
            if let Some(database) = database {
                view.set_database(database, cx);
            }
            view
        });
        let mut subscriptions = vec![
            cx.subscribe_in(
                &view,
                window,
                |this, view, _: &documents_tab::ReadAgain, window, cx| {
                    this.read_documents(view, window, cx);
                },
            ),
            cx.subscribe_in(
                &view,
                window,
                |this, view, _: &documents_tab::PageShown, window, cx| {
                    let read = view.read(cx);
                    // Picking the part asks for it; a tab reopened there waits for Load.
                    let picked = read.page() == DocumentsPage::Properties
                        && this.sidebar.read(cx).is_connected(read.connection(), cx);
                    this.wake_documents(picked, window, cx);
                    this.focus_editor(window, cx);
                },
            ),
            cx.subscribe(&view, |this, _, _: &documents_tab::Changed, cx| {
                this.save_index(cx)
            }),
            cx.observe(&view, |this, _, cx| {
                this.sync_connected(cx);
                // It may have read that its collection is gone, or is there again.
                this.sync_links(cx);
                cx.notify();
            }),
            cx.subscribe(&view, |this, view, documents_tab::Ended(ended), cx| {
                let read = view.read(cx);
                let toast = ended_toast(ended, read.name().collection.into());
                this.tell_unseen(read.id(), toast, cx)
            }),
            cx.subscribe_in(
                &view,
                window,
                |this, view, ExportEnded(tone, text, file), window, cx| {
                    let id = view.read(cx).id();
                    this.export_ended(id, *tone, text.clone(), file.clone(), window, cx)
                },
            ),
        ];
        subscriptions.extend(Self::watch_edits(&view, window, cx));
        subscriptions.extend(Self::watch_indexes(&view, window, cx));
        subscriptions.push(cx.subscribe_in(
            &view,
            window,
            |this, view, _: &documents_tab::BulkEnded, window, cx| {
                this.bulk_ended(view.read(cx).id(), window, cx)
            },
        ));
        let ix = tab_groups::insert_at(&self.keys(cx), &Some(connection));
        self.insert_tab(
            ix,
            OpenTab {
                view: TabView::Documents(view),
                _subscriptions: subscriptions,
            },
        );
        ix
    }

    /// Double-click, `Enter`, Open Collection, Open Pipeline or Open Properties in the tree: the
    /// collection's tab, else a new one. One already there keeps the documents it shows.
    fn open_documents(
        &mut self,
        connection: ConnectionId,
        name: &CollectionName,
        page: DocumentsPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        let ix = self.documents_tab(connection, name, page, window, cx);
        if let Some(view) = self.tabs[ix].documents() {
            view.update(cx, |view, cx| match page {
                // Open Collection leaves Pipeline in front when it was.
                DocumentsPage::Data => {
                    view.wake();
                    if view.page() == DocumentsPage::Properties {
                        view.set_page(page, window, cx);
                    }
                }
                DocumentsPage::Pipeline => view.set_page(page, window, cx),
                DocumentsPage::Properties => view.show_properties(window, cx),
            });
        }
        self.activate(ix, window, cx);
    }

    /// Open Collection and Open Pipeline of the history: the tab takes the text of the entry, and
    /// waits for Run.
    fn open_documents_read(
        &mut self,
        connection: ConnectionId,
        read: &DocumentsRead,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let page = DocumentsPage::Data;
        let ix = self.documents_tab(connection, &read.name, page, window, cx);
        if let Some(view) = self.tabs[ix].documents() {
            view.update(cx, |view, cx| view.fill(read, window, cx));
        }
        self.activate(ix, window, cx);
    }

    fn documents_at(
        &self,
        connection: ConnectionId,
        name: &CollectionName,
        cx: &App,
    ) -> Option<usize> {
        self.tabs.iter().position(|open| {
            open.documents().is_some_and(|view| {
                let view = view.read(cx);
                view.connection() == connection && view.name() == *name && !view.outlives()
            })
        })
    }

    /// The tab of a collection of documents, a new one at `page` when none is open. One that only
    /// has the documents of a collection that is gone is left with them.
    fn documents_tab(
        &mut self,
        connection: ConnectionId,
        name: &CollectionName,
        page: DocumentsPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let found = self.documents_at(connection, name, cx);
        if let Some(view) = found.and_then(|ix| self.tabs[ix].documents()) {
            view.update(cx, |view, cx| view.look_again(cx));
        }
        found.unwrap_or_else(|| {
            let mut record = DocumentsTab::new(TabId::new(), connection, name.clone());
            record.page = page;
            let ix = self.push_documents(record, window, cx);
            self.sync_links(cx);
            ix
        })
    }

    /// The collection in front reads its documents: when asked (`force`), or once the user asked
    /// for them before. One reopened with the app waits, also when its connection is open: opening
    /// that from another tab asked for nothing here.
    fn wake_documents(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        let wakes = self.active_documents().is_some_and(|view| {
            let view = view.read(cx);
            view.is_blank() && (force || view.is_woken())
        });
        if wakes {
            self.run(RunMode::Statement, window, cx);
        }
    }

    /// The tab at `ix`, the one in front staying in front.
    fn insert_tab(&mut self, ix: usize, open: OpenTab) {
        let before = self.tabs.len();
        self.tabs.insert(ix, open);
        if before > 0 && ix <= self.active {
            self.active += 1;
        }
    }

    /// The group of each tab: its connection.
    fn keys(&self, cx: &App) -> Vec<Option<ConnectionId>> {
        self.tabs.iter().map(|open| open.connection(cx)).collect()
    }

    /// The tab moves to the end of the group of the connection it has now: its connection changed.
    fn rejoin(&mut self, id: TabId, cx: &mut Context<Self>) {
        let Some(ix) = self.position(id, cx) else {
            return;
        };
        let front = self.tabs[self.active].id(cx);
        let open = self.tabs.remove(ix);
        let at = tab_groups::insert_at(&self.keys(cx), &open.connection(cx));
        self.tabs.insert(at, open);
        self.active = self.position(front, cx).unwrap_or(0);
        self.show_front(cx);
        self.save_index(cx);
        cx.notify();
    }

    /// A new draft holding `text`, kept in the workspace like typed text: Select Rows, Copy to
    /// New Tab.
    fn new_draft_with(
        &mut self,
        connection: Option<ConnectionId>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<QueryTab> {
        self.new_draft(connection, window, cx);
        let tab = self.tabs[self.active]
            .query()
            .cloned()
            .expect("a new draft");
        tab.update(cx, |tab, cx| tab.set_text(text, window, cx));
        tab
    }

    /// The table tab of `open.relation`: the tab that shows it, else a new one in the group of its
    /// connection. A tab already there keeps what it shows: Data runs again only from `⌘↵` (and
    /// loads when it never did).
    pub(crate) fn open_table(
        &mut self,
        open: OpenTable,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        let OpenTable {
            saved,
            namespace,
            relation,
            relation_kind,
            page,
            part,
            pick,
            follow,
        } = open;
        let found = self.tabs.iter().position(|open| {
            open.table(cx)
                .is_some_and(|tab| tab.read(cx).shows_table(saved.id, &namespace, &relation))
        });
        let ix = match found {
            Some(ix) => ix,
            None => {
                let mut record = Tab::new(
                    TabId::new(),
                    TabKind::Table {
                        namespace,
                        relation,
                        relation_kind,
                        page,
                        part: part.unwrap_or_default(),
                        filter: String::new(),
                        order: String::new(),
                    },
                );
                record.connection = Some(saved.id);
                self.push_tab(record, "", false, None, window, cx)
            }
        };
        let Some(tab) = self.tabs[ix].query().cloned() else {
            return;
        };
        tab.update(cx, |tab, cx| {
            tab.set_table_page(page, cx);
            if let Some(part) = part {
                tab.set_table_part(part, window, cx);
            }
            if let (Some(part), Some(pick), Some(properties)) = (part, pick, tab.properties()) {
                properties.update(cx, |properties, cx| properties.pick(part, pick, cx));
            }
            if let Some(follow) = follow {
                tab.follow_here(follow, window, cx);
            }
            tab.wake();
        });
        self.activate(ix, window, cx);
        self.save_index(cx);
    }

    /// `⌘↓` or a double-click on a foreign key or a reference in Properties: the other table's tab,
    /// at Properties; from a reference, its key picked in Foreign Keys.
    fn follow(
        &mut self,
        connection: Option<ConnectionId>,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(saved) = connection.and_then(|id| self.sidebar.read(cx).connection(id).cloned())
        else {
            return;
        };
        let (part, pick) = match target.key {
            Some(key) => (Some(PropertiesPart::ForeignKeys), Some(key)),
            None => (None, None),
        };
        let relation_kind =
            self.sidebar
                .read(cx)
                .relation_kind(saved.id, &target.namespace, &target.relation);
        self.open_table(
            OpenTable {
                saved,
                namespace: target.namespace,
                relation: target.relation,
                relation_kind,
                page: TablePage::Properties,
                part,
                pick,
                follow: None,
            },
            window,
            cx,
        );
    }

    /// `⌘↓` in a grid, or the arrow of a cell: a cell of one foreign key opens the row it points
    /// at; of more than one, a menu of the keys under it.
    pub(crate) fn follow_cell_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        let Some(table) = self.shown_grid(cx) else {
            return;
        };
        if let Some((row, col)) = ResultGrid::target_cell(table.read(cx), false) {
            match self.active_documents().is_some() {
                true => self.follow_id_at(row, col, window, cx),
                false => self.follow_key_at(row, col, window, cx),
            }
        }
    }

    /// Follows the foreign keys of the cell at `row` (as loaded) and `col` of the shown grid.
    pub(crate) fn follow_key_at(
        &mut self,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_query().cloned() else {
            return;
        };
        let Some(table) = tab.read(cx).shown_table() else {
            return;
        };
        let grid = table.read(cx).delegate();
        let Ways::Keys(ways) = grid.ways(row, col) else {
            return;
        };
        if let [way] = ways.as_slice() {
            self.follow_way(&tab, way.clone(), window, cx);
            return;
        }
        let position = grid
            .picked_bounds
            .get()
            .map_or_else(|| window.mouse_position(), |bounds| bounds.bottom_left());
        let columns = grid.columns().to_vec();
        let items: Vec<(Way, String)> = ways
            .into_iter()
            .map(|way| {
                let text = way.link.columns_text(&columns);
                (way, text)
            })
            .collect();
        table.update(cx, |table, cx| {
            table.delegate_mut().key_menu = true;
            cx.notify();
        });
        let state = ui::menu::open(items.len(), Some(0), window, cx);
        self.key_menu = Some(KeyMenu {
            position,
            state,
            items,
            grid: table.downgrade(),
        });
        cx.notify();
    }

    /// Opens the table a key leads to at Data, its WHERE the key's condition, with `←` back to
    /// `from`. A key of a table to itself stays in its tab, and keeps the way back it had.
    pub(crate) fn follow_way(
        &mut self,
        from: &Entity<QueryTab>,
        way: Way,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(saved) = from
            .read(cx)
            .connection()
            .and_then(|id| self.sidebar.read(cx).connection(id).cloned())
        else {
            return;
        };
        let Way { link, condition } = way;
        let same = from
            .read(cx)
            .shows_table(saved.id, &link.namespace, &link.relation);
        let back = (!same).then(|| Back {
            tab: from.downgrade(),
            title: from.read(cx).title(),
        });
        let relation_kind =
            self.sidebar
                .read(cx)
                .relation_kind(saved.id, &link.namespace, &link.relation);
        self.open_table(
            OpenTable {
                saved,
                namespace: link.namespace,
                relation: link.relation,
                relation_kind,
                page: TablePage::Data,
                part: None,
                pick: None,
                follow: Some(Followed { condition, back }),
            },
            window,
            cx,
        );
    }

    fn close_key_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.key_menu.take() {
            ui::menu::restore_focus(&menu.state, window, cx);
            menu.grid
                .update(cx, |table, cx| {
                    table.delegate_mut().key_menu = false;
                    cx.notify();
                })
                .ok();
            cx.notify();
        }
    }

    /// `←` of Data's bar, or `⌘[`: to the tab the key was followed from. Its grid kept the cell it
    /// stood on.
    pub(crate) fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        let ix = if let Some(view) = self.active_documents() {
            let from = view.read(cx).back().and_then(|back| back.tab.upgrade());
            from.and_then(|from| {
                let mut tabs = self.tabs.iter();
                tabs.position(|open| open.documents() == Some(&from))
            })
        } else {
            let table = self.active_table(cx).and_then(|tab| tab.read(cx).table());
            let from = table.and_then(|table| table.back.as_ref()?.tab.upgrade());
            from.and_then(|from| {
                let mut tabs = self.tabs.iter();
                tabs.position(|open| open.query() == Some(&from))
            })
        };
        let Some(ix) = ix else {
            return;
        };
        self.activate(ix, window, cx);
        self.focus_grid(window, cx);
        cx.notify();
    }

    /// `⌘↓` in the grid of a part (FollowForeignKey).
    pub(crate) fn follow_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_table(cx).cloned() else {
            return;
        };
        let target = tab
            .read(cx)
            .properties()
            .and_then(|properties| properties.read(cx).picked_target(cx));
        if let Some(target) = target {
            let connection = tab.read(cx).connection();
            self.follow(connection, target, window, cx);
        }
    }

    /// Data, Properties or Visual of the strip.
    pub(crate) fn show_page(
        &mut self,
        page: TablePage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_table(cx).cloned() else {
            return;
        };
        tab.update(cx, |tab, cx| tab.set_table_page(page, cx));
        self.wake_table(false, window, cx);
        self.focus_editor(window, cx);
        cx.notify();
    }

    /// A part of the list of Properties.
    pub(crate) fn show_part(
        &mut self,
        properties: &Entity<properties::Properties>,
        part: PropertiesPart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.active_table(cx).cloned().filter(|tab| {
            tab.read(cx)
                .properties()
                .is_some_and(|shown| shown == properties)
        });
        if let Some(tab) = tab {
            tab.update(cx, |tab, cx| tab.set_table_part(part, window, cx));
            self.focus_editor(window, cx);
        }
    }

    /// Load of a table tab not loaded yet, or `⌘↵` there. Run of an area that has one: Visualize of
    /// a collection.
    pub(crate) fn run_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(RunMode::Statement, window, cx);
    }

    pub(crate) fn load_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wake_table(true, window, cx);
        self.wake_collection(true, window, cx);
        self.wake_documents(true, window, cx);
    }

    /// The table tab in front loads its page: when asked (`force`), once the user asked for it
    /// before, or when its connection is open already.
    fn wake_table(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_table(cx).cloned() else {
            return;
        };
        let Some(saved) = tab
            .read(cx)
            .connection()
            .and_then(|id| self.sidebar.read(cx).connection(id).cloned())
        else {
            return;
        };
        let woken = tab.read(cx).table().is_some_and(|table| table.woken);
        let deleted = tab.read(cx).table().is_some_and(|table| table.deleted);
        if deleted || !(force || woken || self.sidebar.read(cx).is_connected(saved.id, cx)) {
            return;
        }
        tab.update(cx, |tab, _| tab.wake());
        if tab.read(cx).on_properties() {
            if let Some(properties) = tab.read(cx).properties().cloned() {
                properties.update(cx, |properties, cx| {
                    properties.ensure_read(saved, window, cx)
                });
            }
        } else if tab.read(cx).on_visual() {
            if let Some(visual) = tab.read(cx).visual().cloned() {
                visual.update(cx, |visual, cx| visual.ensure_read(saved, window, cx));
            }
        } else if !tab.read(cx).has_run() {
            self.run_with(Pending::Run(RunMode::Statement), window, cx);
        }
    }

    /// Read Again or Retry of Visual: on the connection as saved now, the cache of its tables
    /// too.
    fn read_visual_again(
        &mut self,
        tab: &Entity<QueryTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = tab
            .read(cx)
            .connection()
            .and_then(|id| self.sidebar.read(cx).connection(id).cloned());
        let visual = tab.read(cx).visual().cloned();
        if let (Some(saved), Some(visual)) = (saved, visual) {
            visual.update(cx, |visual, cx| visual.read(saved, true, window, cx));
        }
    }

    /// Read Again of Properties: on the connection as saved now, the cache of the table too.
    pub(crate) fn read_properties_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_table(cx).cloned() else {
            return;
        };
        let saved = tab
            .read(cx)
            .connection()
            .and_then(|id| self.sidebar.read(cx).connection(id).cloned());
        let properties = tab.read(cx).properties().cloned();
        if let (Some(saved), Some(properties)) = (saved, properties)
            && !properties.read(cx).is_reading()
            && !properties.read(cx).stale_deleted()
        {
            properties.update(cx, |properties, cx| {
                properties.read(saved, true, window, cx)
            });
        }
    }

    /// Copy to New Tab of the DDL: a new query on the same connection.
    pub(crate) fn copy_ddl(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_table(cx).cloned() else {
            return;
        };
        let Some(text) = tab
            .read(cx)
            .properties()
            .and_then(|properties| properties.read(cx).ddl_text())
        else {
            return;
        };
        let connection = tab
            .read(cx)
            .connection()
            .filter(|id| self.sidebar.read(cx).connection(*id).is_some());
        self.new_draft_with(connection, &text, window, cx);
    }

    /// Select Rows: a new draft on `saved` that runs `sql`.
    fn select_rows(
        &mut self,
        saved: SavedConnection,
        sql: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        let tab = self.new_draft_with(Some(saved.id), sql, window, cx);
        let options = self.session_options(&saved, cx);
        let environment = self.environment_name(&saved, cx);
        tab.update(cx, |tab, cx| {
            tab.set_environment(environment);
            tab.run(RunMode::Statement, saved, options, window, cx)
        });
    }

    /// Cmd+T, double-click in the sidebar: an empty tab on `connection`, with a query of its own
    /// while the app keeps queries, else a draft. `Query N` counts past every name the app holds. A
    /// connection that takes no SQL is left out.
    fn new_draft(
        &mut self,
        connection: Option<ConnectionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let connection = connection.filter(|id| self.sidebar.read(cx).takes_sql(*id));
        let number = queries::next_number(self.names_held(cx).iter().map(String::as_str));
        let name = t!("tab.draft", number = number).into_owned();
        self.new_draft_called(name, connection, window, cx);
    }

    /// The name of every tab, and of every query the app keeps.
    fn names_held(&self, cx: &App) -> Vec<String> {
        let mut names: Vec<String> = self
            .tabs
            .iter()
            .filter_map(OpenTab::query)
            .map(|tab| tab.read(cx).title().to_string())
            .collect();
        let store = workspace::queries_of(cx);
        names.extend(
            store
                .iter()
                .flat_map(|store| store.list())
                .map(|query| query.name),
        );
        names
    }

    fn new_draft_called(
        &mut self,
        name: String,
        connection: Option<ConnectionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (kind, name) = match workspace::queries_of(cx) {
            Some(_) => (
                TabKind::Query {
                    query: QueryId::new(),
                },
                Some(name),
            ),
            None => (TabKind::Draft { title: name }, None),
        };
        let mut record = Tab::new(TabId::new(), kind);
        record.connection = connection;
        let ix = self.push_tab(record, "", false, name, window, cx);
        if let Some(tab) = self.tabs[ix].query().cloned() {
            tab.update(cx, |tab, cx| tab.create_query(cx));
        }
        self.activate(ix, window, cx);
    }

    /// Open of a query in the tree: its tab when one shows it, else a new tab in the group of its
    /// connection. A query of a deleted connection opens with none, and keeps none.
    fn open_query(&mut self, id: QueryId, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        if let Some(ix) = self.query_position(id, cx) {
            self.activate(ix, window, cx);
            return;
        }
        let Some(store) = workspace::queries_of(cx) else {
            return;
        };
        let Some(saved) = store.get(id) else {
            return;
        };
        let reading = cx.background_executor().spawn({
            let store = store.clone();
            async move { store.read_text(id) }
        });
        self.query_read = Some(cx.spawn_in(window, async move |this, cx| {
            let text = reading.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let text = match text {
                    Ok(text) => text,
                    Err(error) => {
                        this.status = Some((
                            Tone::Err,
                            t!("status.query_unreadable", name = saved.name, reason = error).into(),
                        ));
                        cx.notify();
                        return;
                    }
                };
                if let Some(ix) = this.query_position(id, cx) {
                    this.activate(ix, window, cx);
                    return;
                }
                let connection = saved
                    .connection
                    .filter(|connection| this.sidebar.read(cx).connection(*connection).is_some());
                if connection != saved.connection {
                    this.query_write = Some(workspace::change_queries(
                        this.query_write.take(),
                        "the connection of a query",
                        move |store| store.set_connection(id, None).map(drop),
                        |_, _| {},
                        cx,
                    ));
                }
                let mut record = Tab::new(TabId::new(), TabKind::Query { query: id });
                record.connection = connection;
                let ix = this.push_tab(record, &text, false, Some(saved.name), window, cx);
                this.activate(ix, window, cx);
            });
        }));
    }

    fn query_position(&self, id: QueryId, cx: &App) -> Option<usize> {
        self.tabs.iter().position(|open| {
            open.query()
                .is_some_and(|tab| tab.read(cx).query() == Some(id))
        })
    }

    /// Rename… of the tree; a query a tab shows renames through the tab, after its writes.
    fn rename_query(&mut self, id: QueryId, name: String, cx: &mut Context<Self>) {
        if let Some(ix) = self.query_position(id, cx) {
            if let Some(tab) = self.tabs[ix].query().cloned() {
                tab.update(cx, |tab, cx| tab.rename(name, cx));
            }
            return;
        }
        self.query_write = Some(workspace::change_queries(
            self.query_write.take(),
            "the name of a query",
            move |store| store.rename(id, &name).map(drop),
            |_, _| {},
            cx,
        ));
    }

    /// Delete Query…: the tab showing the query closes first, as × would, and the query goes with
    /// it.
    fn delete_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ask::DeleteQuery(id)) = self.asking.take() else {
            return;
        };
        self.close_dialogs(window, cx);
        if let Some(ix) = self.query_position(id, cx) {
            if let Some(tab) = self.tabs[ix].query().cloned() {
                tab.update(cx, |tab, _| tab.delete_on_close());
            }
            self.ask_close(ix, window, cx);
            return;
        }
        self.query_write = Some(workspace::change_queries(
            self.query_write.take(),
            "the deletion of a query",
            move |store| store.delete(id).map(drop),
            |_, _| {},
            cx,
        ));
    }

    /// A double-click on the name of a query tab edits it in place.
    fn start_rename(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        let Some(tab) = self.tabs.get(ix).and_then(OpenTab::query).cloned() else {
            return;
        };
        if tab.read(cx).query().is_none() {
            return;
        }
        let name = tab.read(cx).title();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(name)
                .validate(|typed, _| queries::fits(typed))
        });
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                    this.finish_rename(true, window, cx)
                }
                InputEvent::Change | InputEvent::Focus => {}
            },
        );
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.renaming = Some(Renaming {
            tab: tab.read(cx).id(),
            input,
            _subscription: subscription,
        });
        cx.notify();
    }

    /// `keep`: the name typed, cleaned; nothing left keeps the old one.
    fn finish_rename(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(renaming) = self.renaming.take() else {
            return;
        };
        if keep
            && let Some(name) = queries::clean_name(&renaming.input.read(cx).value())
            && let Some(tab) = self.tab(renaming.tab, cx)
        {
            tab.update(cx, |tab, cx| tab.rename(name, cx));
        }
        if renaming.input.read(cx).focus_handle(cx).is_focused(window) {
            self.focus_editor(window, cx);
        }
        cx.notify();
    }

    /// Where a query sits in the tree: its connection's name, or No Connection.
    fn queries_place(&self, connection: Option<ConnectionId>, cx: &App) -> String {
        connection
            .and_then(|id| self.sidebar.read(cx).connection(id))
            .map_or_else(
                || t!("tree.no_connection").into_owned(),
                |saved| saved.name.clone(),
            )
    }

    /// Save to File… of the tree: the text of the tab that shows the query, else its file.
    fn save_query_to_file(&mut self, id: QueryId, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        if let Some(tab) = self
            .query_position(id, cx)
            .and_then(|ix| self.tabs[ix].query().cloned())
        {
            let (name, text) = (tab.read(cx).title().to_string(), tab.read(cx).text(cx));
            self.save_copy(name, text, window, cx);
            return;
        }
        let Some(store) = workspace::queries_of(cx) else {
            return;
        };
        let Some(saved) = store.get(id) else {
            return;
        };
        let reading = cx
            .background_executor()
            .spawn(async move { store.read_text(id) });
        self.query_read = Some(cx.spawn_in(window, async move |this, cx| {
            let text = reading.await;
            let _ = this.update_in(cx, |this, window, cx| match text {
                Ok(text) => this.save_copy(saved.name, text, window, cx),
                Err(error) => {
                    this.status = Some((
                        Tone::Err,
                        t!("status.query_unreadable", name = saved.name, reason = error).into(),
                    ));
                    cx.notify();
                }
            });
        }));
    }

    /// Save to File…: a copy in a `.sql` file; the query stays in the app. The panel opens where it
    /// was left last, while the app runs.
    fn save_copy(
        &mut self,
        name: String,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir = self
            .query_dir
            .clone()
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("/"));
        let chosen = cx.prompt_for_new_path(&dir, Some(&queries::file_name(&name)));
        self.file_work = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = chosen.await else {
                return;
            };
            let written = cx
                .background_executor()
                .spawn({
                    let path = path.clone();
                    async move { sql_file::write(&path, &text, false) }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.query_dir = path.parent().map(Path::to_path_buf);
                let file = tab::file_name(&path);
                match written {
                    Ok(_) => this.toast(
                        Toast::new(Tone::Ok, t!("toast.saved_copy", name = name, file = file)),
                        cx,
                    ),
                    Err(error) => {
                        this.status = Some((
                            Tone::Err,
                            t!(
                                "status.save_failed",
                                name = file,
                                reason = connect::reason(error.to_string())
                            )
                            .into(),
                        ));
                        cx.notify();
                    }
                }
            });
        }));
    }

    /// A write to the saved queries that failed says so in the status bar until one works.
    fn follow_queries(&mut self, cx: &mut Context<Self>) {
        let failure = cx
            .try_global::<Workspaces>()
            .and_then(|workspaces| workspaces.query_failure.clone());
        match failure {
            Some(reason) => {
                let text: SharedString = t!("status.queries_failed", reason = reason).into();
                self.status = Some((Tone::Err, text.clone()));
                self.queries_shown = Some(text);
            }
            None => {
                if let Some(shown) = self.queries_shown.take()
                    && self.status.as_ref().is_some_and(|(_, text)| *text == shown)
                {
                    self.status = None;
                }
            }
        }
        cx.notify();
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_with(ix, true, window, cx);
    }

    /// `focus`: the editor takes the keys; not after a click in the sidebar.
    fn activate_with(
        &mut self,
        ix: usize,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active = ix.min(self.tabs.len().saturating_sub(1));
        self.picker = None;
        self.bulk_menu = None;
        self.index_menu = None;
        // Another tab to the front ends Close Group's turn, which a question had stopped.
        if let Some(now) = self.closing_now
            && self.tabs.get(self.active).map(|open| open.id(cx)) != Some(now)
        {
            self.stop_closing();
        }
        if focus {
            self.focus_editor(window, cx);
        }
        let connection = self.active_connection(cx);
        let query = self.active_query().and_then(|tab| tab.read(cx).query());
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.select(connection, query, cx));
        self.show_front(cx);
        self.save_index(cx);
        self.wake_table(false, window, cx);
        self.wake_collection(false, window, cx);
        self.wake_documents(false, window, cx);
        cx.notify();
    }

    /// The group of the tab in front remembers it, and the strip scrolls to it: every group before
    /// it is a label, then come its group's label and its tabs.
    fn show_front(&mut self, cx: &App) {
        let Some(open) = self.tabs.get(self.active) else {
            return;
        };
        let keys = self.keys(cx);
        self.group_last.insert(keys[self.active], open.id(cx));
        let groups = tab_groups::groups(&keys);
        if let Some(at) = groups
            .iter()
            .position(|group| group.tabs.contains(&self.active))
        {
            let child = at + 1 + (self.active - groups[at].tabs.start);
            self.tab_scroll.scroll_to_item(child);
        }
    }

    /// A click on a group's label, or on its connection in the sidebar: the group opens at the tab
    /// it showed last, else at its first. The open group stays as it is.
    fn open_group(
        &mut self,
        key: Option<ConnectionId>,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        let keys = self.keys(cx);
        if keys.get(self.active) == Some(&key) {
            return;
        }
        let Some(first) = keys.iter().position(|other| *other == key) else {
            return;
        };
        let last = self
            .group_last
            .get(&key)
            .and_then(|id| self.position(*id, cx))
            .filter(|ix| keys[*ix] == key);
        self.activate_with(last.unwrap_or(first), focus, window, cx);
    }

    /// `⌘1`–`⌘8`: a tab of the open group.
    fn go_to_nth(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            return;
        }
        if let Some(ix) = tab_groups::nth(&self.keys(cx), self.active, n) {
            self.go_to_tab(ix, window, cx);
        }
    }

    /// The editor takes the keys; in a table tab, the page it shows (Data, Properties, or the
    /// editor of the DDL).
    fn focus_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        let pipeline = self.active_documents().map(|view| view.read(cx));
        if let Some(pipeline) = pipeline.filter(|view| view.is_editing()) {
            let editor = pipeline.pipeline_editor().focus_handle(cx);
            return window.focus(&editor, cx);
        }
        if let Some(tab) = self.active_table(cx) {
            let tab = tab.read(cx);
            let properties = tab
                .properties()
                .filter(|_| tab.on_properties())
                .map(|properties| properties.read(cx));
            match properties {
                Some(properties) if properties.part() == PropertiesPart::Ddl => {
                    let editor = properties.editor().clone();
                    editor.update(cx, |editor, cx| editor.focus(window, cx));
                }
                Some(properties) => {
                    let focus = match properties.shown_table() {
                        Some(table) => table.focus_handle(cx),
                        None => properties.focus_handle().clone(),
                    };
                    window.focus(&focus, cx);
                }
                None => {
                    let visual = tab.visual().filter(|_| tab.on_visual());
                    let focus = visual.map(|visual| visual.focus_handle(cx));
                    window.focus(focus.as_ref().unwrap_or(&self.results_focus), cx)
                }
            }
            return;
        }
        let json = match (self.active_collection(), self.active_documents()) {
            (Some(view), _) => view.read(cx).json_editor().cloned(),
            (_, Some(view)) => view.read(cx).text_editor().cloned(),
            _ => None,
        };
        match json.or_else(|| self.active_editor(cx)) {
            Some(editor) => editor.update(cx, |editor, cx| editor.focus(window, cx)),
            None => {
                let grid = self.shown_grid(cx).map(|table| table.focus_handle(cx));
                window.focus(grid.as_ref().unwrap_or(&self.results_focus), cx)
            }
        }
    }

    /// Tabs follow renames and type changes of their connection.
    fn follow_connections(&mut self, cx: &mut Context<Self>) {
        for view in self.tabs.iter().filter_map(OpenTab::documents) {
            let saved = self.sidebar.read(cx).connection(view.read(cx).connection());
            if let Some(database) = saved.map(|saved| saved.config.kind) {
                view.update(cx, |view, cx| view.set_database(database, cx));
            }
        }
        self.sync_links(cx);
        let kinds: Vec<_> = self
            .tabs
            .iter()
            .map(|open| {
                open.query()?
                    .read(cx)
                    .connection()
                    .and_then(|id| self.sidebar.read(cx).connection(id))
                    .and_then(|saved| saved.config.kind.sql())
            })
            .collect();
        for (open, kind) in self.tabs.iter().zip(kinds) {
            if let (Some(tab), Some(kind)) = (open.query(), kind) {
                tab.update(cx, |tab, cx| tab.set_kind(kind, cx));
            }
        }
    }

    fn save_index(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = workspace_of(cx) else {
            return;
        };
        self.fill_index(cx);
        let index = self.index.clone();
        let stamp = self.index_newest.stamp();
        self.index_write = Some(workspace::write(
            self.index_write.take(),
            "workspace.json",
            move || stamp.write(|| workspace.save_index(&index)),
            cx,
        ));
    }

    /// Hide Results, or Show Results when they are hidden.
    pub(crate) fn hide_results(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = match self.results_state {
            ResultsState::Hidden => ResultsState::Normal,
            ResultsState::Normal | ResultsState::Maximized => ResultsState::Hidden,
        };
        self.set_results_state(state, window, cx);
    }

    /// Maximize Results, or Restore Results when they take the whole area.
    pub(crate) fn maximize_results(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = match self.results_state {
            ResultsState::Maximized => ResultsState::Normal,
            ResultsState::Normal | ResultsState::Hidden => ResultsState::Maximized,
        };
        self.set_results_state(state, window, cx);
    }

    /// Hidden results show again at the height they had: a run starts, or a tab of their bar
    /// is clicked. Results that take the whole area stay so.
    pub(crate) fn reveal_results(&mut self, cx: &mut Context<Self>) {
        if self.results_state == ResultsState::Hidden {
            self.results_state = ResultsState::Normal;
            self.save_layout(cx);
        }
    }

    /// A table tab has no editor to share the area with: nothing to hide or show. The focus
    /// leaves what goes out of sight for the area that stays, so the keys still reach the
    /// window.
    fn set_results_state(
        &mut self,
        state: ResultsState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_text(cx).cloned() else {
            return;
        };
        let editor = tab.read(cx).editor().focus_handle(cx);
        if state == ResultsState::Maximized {
            let suggest = tab.read(cx).suggest().clone();
            suggest.update(cx, |suggest, cx| suggest.close(cx));
        }
        match state {
            ResultsState::Maximized if editor.contains_focused(window, cx) => {
                window.focus(&self.results_focus, cx)
            }
            ResultsState::Hidden if self.results_focus.contains_focused(window, cx) => {
                editor.focus(window, cx)
            }
            _ => {}
        }
        self.results_state = state;
        self.save_layout(cx);
    }

    /// The least the editor shows: three lines of code at the size of Settings, and the
    /// editor's own margin above and below them.
    fn editor_min(cx: &App) -> Pixels {
        px(EDITOR_MIN_LINES * theme::editor_line(cx))
            + gpui_kit::component::Size::default().input_py() * 2.
    }

    fn save_layout(&mut self, cx: &mut Context<Self>) {
        let mut layout = self.index.layout.clone().unwrap_or_default();
        layout.editor_height = Some(f32::from(self.editor_height));
        layout.pipeline_height = Some(f32::from(self.pipeline_height));
        layout.results = Some(self.results_state);
        layout.sidebar_width = Some(f32::from(self.sidebar_width));
        layout.value_panel = Some(self.value_panel_open);
        layout.value_panel_width = Some(f32::from(self.value_panel_width));
        self.index.layout = Some(layout);
        self.save_index(cx);
        cx.notify();
    }

    /// A drag of any splitter ends where the pointer was let go, inside the window or not.
    fn end_split(&mut self, cx: &mut Context<Self>) {
        let sidebar = self.splitting.take().is_some();
        let editor = self.splitting_editor.take().is_some();
        let pipeline = self.splitting_pipeline.take().is_some();
        let panel = self.splitting_panel.take().is_some();
        if sidebar || editor || pipeline || panel {
            self.save_layout(cx);
        }
    }

    /// What the commands of the menus act on: the place with the focus, or the one an open menu
    /// of the menu row took it from.
    fn acting_focus(&self, window: &Window, cx: &App) -> Option<FocusHandle> {
        self.menu_row
            .read(cx)
            .target(cx)
            .or_else(|| window.focused(cx))
    }

    fn in_tree(&self, window: &Window, cx: &App) -> bool {
        self.show_sidebar
            && self.acting_focus(window, cx).is_some_and(|focus| {
                self.sidebar
                    .read(cx)
                    .focus_handle()
                    .contains(&focus, window)
            })
    }

    /// The connection the menu bar's Connection menu acts on: of the row picked while the tree has
    /// the focus, else of the tab.
    fn menu_connection(&self, window: &Window, cx: &App) -> Option<SavedConnection> {
        let sidebar = self.sidebar.read(cx);
        let id = if self.in_tree(window, cx) {
            sidebar.selected_connection()
        } else {
            self.active_connection(cx)
        };
        id.and_then(|id| sidebar.connection(id)).cloned()
    }

    /// The connections picked together in the tree, while it has the focus: of the Connection menu,
    /// only Move to Folder… is for them.
    fn menu_group<'a>(&self, window: &Window, cx: &'a App) -> &'a [ConnectionId] {
        if self.in_tree(window, cx) {
            self.sidebar.read(cx).selected_group()
        } else {
            &[]
        }
    }

    fn menu_shown(
        &self,
        connection: Option<&SavedConnection>,
        window: &Window,
        cx: &App,
    ) -> menu_bar::Shown {
        let tab = self.active_query();
        let group = self.menu_group(window, cx).len();
        menu_bar::Shown {
            sidebar_hidden: !self.show_sidebar,
            results_hidden: self.results_state == ResultsState::Hidden,
            results_maximized: self.results_state == ResultsState::Maximized,
            value_panel_open: self.value_panel_open,
            file: tab.is_some_and(|tab| tab.read(cx).path().is_some()),
            to_stage: self
                .active_documents()
                .is_some_and(|view| view.read(cx).page() == DocumentsPage::Pipeline),
            restore_row: tab
                .and_then(|tab| tab.read(cx).shown_table())
                .is_some_and(|table| ResultGrid::restores(table.read(cx), false)),
            manual_commit: tab.is_some_and(|tab| self.manual_commit_of(tab, cx)),
            matching: self.changes_matching(cx),
            connection: match connection {
                Some(saved) => Some(saved.name.clone().into()),
                None if group > 0 => Some(t!("move_folder.many", count = group).into()),
                None => None,
            },
            window_maximized: menu_row::in_window(cx) && window.is_maximized(),
        }
    }

    fn menu_can(&self, connection: Option<&SavedConnection>, window: &Window, cx: &App) -> MenuCan {
        if self.dialog_open() {
            return MenuCan::default();
        }
        let tab = self.active_query().map(|tab| tab.read(cx));
        let text = tab.filter(|tab| !tab.is_table()).is_some();
        let table = tab.and_then(|tab| tab.table());
        let on_properties = tab.is_some_and(|tab| tab.on_properties());
        let on_visual = tab.is_some_and(|tab| tab.on_visual());
        let on_data = table.is_some() && !on_properties && !on_visual;
        // Visual runs nothing: Run only loads it, the first time.
        let loads = on_properties
            || (on_visual && table.is_some_and(|table| !table.visual.read(cx).started()));
        let busy = tab.is_some_and(|tab| tab.is_running() || tab.is_ending());
        let deleted = table.is_some_and(|table| table.deleted);
        let collection = self.active_collection().map(|view| view.read(cx));
        let documents = self.active_documents().map(|view| view.read(cx));
        let find = (tab.is_some()
            && !(text && self.results_state == ResultsState::Maximized)
            && !on_visual)
            || collection.is_some_and(|view| view.json_find().is_some())
            || documents.is_some_and(|view| view.text_find().is_some());
        let bar = tab.filter(|_| !busy).and_then(|tab| tab.transaction_bar());
        let saved = self
            .active_connection(cx)
            .and_then(|id| self.sidebar.read(cx).connection(id));
        let acting = self.acting_focus(window, cx);
        let in_field = table.is_some_and(|table| {
            [&table.filter, &table.order].into_iter().any(|field| {
                acting
                    .as_ref()
                    .is_some_and(|focus| field.editor.focus_handle(cx).contains(focus, window))
            })
        });
        let in_filter = self.active_filter().is_some_and(|tab| {
            let field = tab.field(cx).editor.focus_handle(cx);
            acting
                .as_ref()
                .is_some_and(|focus| field.contains(focus, window))
        }) || documents.is_some_and(|view| {
            let stages = view.pipeline_editor().focus_handle(cx);
            acting
                .as_ref()
                .is_some_and(|focus| stages.contains(focus, window))
        });
        MenuCan {
            window: true,
            new_folder: cx.has_global::<Connections>() && self.sidebar.read(cx).can_add(),
            text,
            export: tab.filter(|_| !on_visual).is_some_and(|tab| {
                tab.results()
                    .shown_slot()
                    .is_some_and(|slot| tab.can_export(slot.id))
            }) || collection.is_some_and(|view| view.can_export())
                || documents.is_some_and(|view| view.can_export(cx)),
            // One of Export Tables and Copy Tables runs at a time.
            export_tables: (connection.is_some() || self.tables_run.is_some())
                && self.copy_run.is_none(),
            copy_tables: (connection.is_some() || self.copy_run.is_some())
                && self.tables_run.is_none(),
            value_panel: text
                || on_data
                || collection.is_some_and(|view| view.page() != CollectionPage::Properties)
                || documents.is_some_and(|view| view.page() != DocumentsPage::Properties),
            find,
            find_again: find
                && self
                    .active_find(cx)
                    .is_some_and(|find| find.read(cx).has_query(cx)),
            // A table tab runs its `select` at Data, and loads again at Properties.
            run: (text && !busy)
                || loads
                || (on_data && !busy && !deleted)
                || collection.is_some_and(|view| !view.is_running() && !view.is_deleted())
                || documents.is_some_and(|view| !view.is_reading() && !view.is_over()),
            run_script: (text && !busy)
                || loads
                || documents.is_some_and(|view| view.can_run_to_stage(cx)),
            cancel: tab.is_some_and(|tab| tab.is_running() || tab.exporting().is_some())
                || collection.is_some_and(|view| view.is_running() || view.exporting().is_some())
                || documents.is_some_and(|view| view.is_running() || view.exporting().is_some()),
            // In a table tab, the WHERE and ORDER BY fields have suggestions; in a collection, the
            // FILTER field and the stages.
            suggestions: text || in_field || in_filter,
            commit_mode: tab.is_some() && saved.is_some() && !busy,
            commit: matches!(bar, Some(Bar::Open { .. })),
            rollback: matches!(bar, Some(Bar::Open { .. } | Bar::Failed)),
            connection: connection.is_some(),
            move_to_folder: connection.is_some() || !self.menu_group(window, cx).is_empty(),
            change_all: self.can_change_all(cx),
            // In the tree, the tree reads the branch picked again itself.
            refresh: connection.is_some() && !self.in_tree(window, cx),
            disconnect: connection
                .is_some_and(|saved| self.sidebar.read(cx).is_connected(saved.id, cx)),
            switch_tab: self.tabs.len() > 1,
        }
    }

    /// The button of the title bar, `⌃⌘S` and the View menu. Hidden with the focus in it, the
    /// tree gives the focus to the editor.
    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_tree(window, cx) {
            self.focus_editor(window, cx);
        }
        self.show_sidebar = !self.show_sidebar;
        cx.notify();
    }

    /// New Folder of the File menu: where the row picked is, in the sidebar, shown first when
    /// hidden.
    fn new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.show_sidebar {
            self.show_sidebar = true;
            cx.notify();
        }
        self.sidebar.update(cx, |sidebar, cx| {
            let parent = sidebar.default_folder();
            sidebar.new_folder(parent, window, cx)
        });
    }

    /// Test Connection, Disconnect, Edit Connection… and Delete Connection… of the menu bar.
    fn on_menu_connection(
        &mut self,
        act: fn(&mut Self, SavedConnection, &mut Window, &mut Context<Self>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(saved) = self.menu_connection(window, cx) {
            act(self, saved, window, cx);
        }
    }

    pub(crate) fn toggle_value_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_value_panel(!self.value_panel_open, window, cx);
    }

    fn set_value_panel(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if open == self.value_panel_open {
            return;
        }
        let kept = open
            || self
                .value_panel
                .update(cx, |panel, cx| panel.leave_editor(window, cx));
        if !kept {
            return;
        }
        // Closed with the focus in it, the panel gives it to the grid.
        if !open && self.value_panel.read(cx).contains_focus(window, cx) {
            match self.shown_grid(cx) {
                Some(table) => {
                    let focus = table.read(cx).focus_handle(cx);
                    window.focus(&focus, cx);
                }
                None => window.focus(&self.results_focus, cx),
            }
        }
        self.value_panel_open = open;
        self.splitting_panel = None;
        self.save_layout(cx);
    }

    /// `Space` in the grid opens or closes the value panel, as Quick Look. A cell being edited and
    /// Filter… under a header type it, and the cell's menu keeps it.
    pub(crate) fn grid_space(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let keystroke = &event.keystroke;
        if keystroke.key != "space" || keystroke.modifiers.modified() || self.grid_menu.is_some() {
            return false;
        }
        let typing = self.shown_grid(cx).is_some_and(|table| {
            let grid = table.read(cx).delegate();
            grid.is_editing() || grid.has_filter_box()
        });
        if typing {
            return false;
        }
        if !event.is_held {
            self.toggle_value_panel(window, cx);
        }
        true
    }

    pub fn value_panel(&self) -> &Entity<ValuePanel> {
        &self.value_panel
    }

    pub fn value_panel_open(&self) -> bool {
        self.value_panel_open
    }

    /// The width the panel takes: as set, but at most half of the grid and the panel.
    fn value_panel_shown_width(&self) -> Pixels {
        let least = px(value_panel::MIN_WIDTH);
        let width = self.value_panel_width.max(least);
        let row = self.value_row.get();
        if row > px(0.) {
            width.min((row / 2.).max(least))
        } else {
            width
        }
    }

    /// The panel follows the selected cell of the shown result, or the one row picked on the row
    /// numbers.
    fn follow_cell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A text the document can't take keeps its editor, so the panel with it.
        let typing = self.shown_grid(cx).is_some_and(|table| {
            let grid = table.read(cx).delegate();
            grid.tree_row().is_some()
        });
        self.value_panel_open |= typing;
        // Data of a table tab has no bar to hide its results with.
        let hidden = self.results_state == ResultsState::Hidden && self.active_text(cx).is_some();
        if !self.value_panel_open || hidden {
            return;
        }
        let on_map = self
            .active_collection()
            .is_some_and(|view| view.read(cx).page() == CollectionPage::Visualize);
        self.value_panel
            .update(cx, |panel, cx| panel.set_on_map(on_map, cx));
        if let Some(view) = self.active_collection().cloned() {
            match view.read(cx).page() {
                CollectionPage::Data => {}
                CollectionPage::Visualize => return self.follow_dot(&view, window, cx),
                CollectionPage::Properties => return,
            }
        }
        let documents = self.active_documents().map(|view| view.read(cx).page());
        if documents == Some(DocumentsPage::Properties) {
            return;
        }
        let Some(table) = self.shown_grid(cx) else {
            return;
        };
        enum Next {
            Keep(bool),
            Show(value_panel::Cell),
            Row(value_panel::Row),
            Point(value_panel::PointPick),
            Document(value_panel::DocumentPick),
            Same,
            Clear,
        }
        let id = table.entity_id();
        let vectors = self
            .active_collection()
            .map(|view| view.read(cx).info().map(|info| info.vectors.clone()));
        // The grid's own buffer goes when its columns change.
        let documents = self
            .active_documents()
            .and_then(|view| Some((view.downgrade(), view.read(cx).loaded()?.clone())));
        let next = {
            let state = table.read(cx);
            let panel = self.value_panel.read(cx);
            let grid = state.delegate();
            let typed_in = grid.tree_row();
            let cell = ResultGrid::selected_cell(state).or_else(|| grid.editing_cell());
            let cell = cell.filter(|_| typed_in.is_none());
            let numbered = |row: usize| (row, grid.number(row));
            let value = cell.and_then(|(row, col)| {
                grid.with_shown_value(row, col, |value| {
                    (!panel.follows(id, numbered(row), col, value)).then(|| value.clone())
                })
            });
            let one_row = typed_in.or_else(|| ResultGrid::picked_row(state));
            let row_values = one_row.filter(|_| documents.is_none()).and_then(|row| {
                grid.with_shown_row(row, |values| {
                    (!panel.follows_row(id, numbered(row), values)).then(|| {
                        values
                            .iter()
                            .map(|value| value.clone().into_owned())
                            .collect()
                    })
                })
            });
            let point = vectors
                .zip(one_row)
                .map(|(vectors, row)| (row, grid.point(row), vectors));
            let document = documents.zip(one_row);
            match (cell, value) {
                _ if let Some(((source, read), row)) = document => {
                    let loaded = grid.row_at(row);
                    let edited = grid.edit.document(loaded);
                    let read = match grid.edit.added_document(loaded) {
                        Some(added) => (added, 0),
                        None => (&read, loaded),
                    };
                    let (buffer, at) = edited.map_or(read, |edited| (&edited.shown, 0));
                    match panel.follows_document(id, numbered(row), buffer) {
                        true => Next::Same,
                        false => Next::Document(value_panel::DocumentPick {
                            table: table.downgrade(),
                            row,
                            number: grid.number(row),
                            loaded,
                            source,
                            at,
                            buffer: Arc::downgrade(buffer),
                            edited: edited.map(|edited| value_panel::EditedPick {
                                read: (Arc::downgrade(read.0), read.1),
                                before: grid.edit.document_before(loaded).map(Arc::downgrade),
                                changes: edited.changes.clone().into(),
                            }),
                            new: grid.edit.is_new(loaded),
                        }),
                    }
                }
                _ if let Some((row, point, vectors)) = point => match point {
                    Some(point) if panel.follows_point(id, row, &point) => Next::Same,
                    Some(point) => Next::Point(value_panel::PointPick {
                        table: id,
                        row,
                        id: point,
                        vectors: vectors.unwrap_or_default().into(),
                    }),
                    None => Next::Clear,
                },
                _ if let (Some(row), Some(values)) = (one_row, row_values) => match values {
                    Some(values) => Next::Row(value_panel::Row {
                        table: id,
                        row,
                        number: grid.number(row),
                        columns: grid.columns().into(),
                        values,
                    }),
                    None => Next::Same,
                },
                (Some((row, col)), Some(value)) => {
                    let editable = grid.may_edit(grid.row_at(row), col).is_ok();
                    match (value, grid.columns().get(col)) {
                        (None, _) => Next::Keep(editable),
                        (Some(value), Some(column)) => Next::Show(value_panel::Cell {
                            table: id,
                            row,
                            number: grid.number(row),
                            col,
                            column: column.name.clone().into(),
                            type_name: column.type_name.clone().into(),
                            value: Arc::new(value),
                            editable,
                            missing: grid.is_missing(grid.row_at(row), col),
                        }),
                        (Some(_), None) => Next::Clear,
                    }
                }
                _ if panel.is_empty() => return,
                _ => Next::Clear,
            }
        };
        let width = self.value_panel_shown_width();
        let read = match &next {
            Next::Point(pick) => Some(pick.clone()),
            _ => None,
        };
        self.value_panel.update(cx, |panel, cx| {
            panel.set_width(width, window, cx);
            match next {
                Next::Keep(editable) => panel.set_editable(editable, cx),
                Next::Show(cell) => panel.show(Some(cell), window, cx),
                Next::Row(row) => panel.show_row(row, window, cx),
                Next::Point(pick) => panel.show_point(pick, cx),
                Next::Document(pick) => panel.show_document(pick, window, cx),
                Next::Same => {}
                Next::Clear => panel.show(None, window, cx),
            }
        });
        if let Some(pick) = read {
            self.read_point(pick, false, window, cx);
        }
    }

    /// The panel shows the dot picked on the map, from the payload read with it.
    fn follow_dot(
        &mut self,
        view: &Entity<CollectionView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let read = view.read(cx);
        let vectors = read
            .info()
            .map(|info| info.vectors.clone())
            .unwrap_or_default();
        let busy = read.is_adding() || read.is_running();
        let picked = read.shown_chart().and_then(|chart| {
            let shown = chart.read(cx);
            let ix = shown.picked()?;
            let note = shown.graph_note(ix, busy, cx);
            Some((chart.entity_id(), ix, shown.point(ix)?, note))
        });
        let panel = self.value_panel.read(cx);
        let width = self.value_panel_shown_width();
        match picked {
            Some((table, row, point, note)) if !panel.follows_point(table, row, &point.id) => {
                let pick = value_panel::PointPick {
                    table,
                    row,
                    id: point.id.clone(),
                    vectors: vectors.into(),
                };
                self.value_panel.update(cx, |panel, cx| {
                    panel.set_width(width, window, cx);
                    panel.show_point(pick.clone(), cx);
                    panel.point_came(&pick, false, Ok(Some(point)), window, cx);
                    panel.set_graph_note(note, cx);
                });
            }
            Some((.., note)) if panel.graph_note() != note.as_ref() => self
                .value_panel
                .update(cx, |panel, cx| panel.set_graph_note(note, cx)),
            Some(_) => {}
            None if panel.is_empty() => {}
            None => self
                .value_panel
                .update(cx, |panel, cx| panel.show(None, window, cx)),
        }
    }

    /// A button of the panel for the graph its point came from.
    fn on_graph(
        &mut self,
        pick: &value_panel::PointPick,
        then: impl FnOnce(&mut CollectionView, &mut Context<CollectionView>),
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.active_collection().cloned() else {
            return;
        };
        if view.read(cx).owns_pick(pick.table) {
            view.update(cx, then);
        }
    }

    /// The point of a row picked in a collection's tab, on its second connection: its payload, or
    /// its vectors. The panel drops what comes for a point it no longer shows.
    fn read_point(
        &mut self,
        pick: value_panel::PointPick,
        with_vectors: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.active_collection().cloned() else {
            return;
        };
        if !view.read(cx).owns_pick(pick.table) {
            return;
        }
        let read = view.update(cx, |view, cx| {
            view.read_point(pick.id.clone(), with_vectors, cx)
        });
        let panel = self.value_panel.downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let read = read.await;
            let _ = panel.update_in(cx, |panel, window, cx| {
                panel.point_came(&pick, with_vectors, read, window, cx)
            });
        })
        .detach();
    }

    /// The panel and the splitter on its left: its line is the panel's left border.
    fn value_panel_area(&self, cx: &mut Context<Self>) -> AnyElement {
        let dragging = self.splitting_panel.is_some() && cx.has_active_drag();
        let press = ui::listen_with(cx, |this: &mut Self, x: Pixels, _, cx| {
            this.splitting_panel = Some((x, this.value_panel_shown_width()));
            cx.notify();
        });
        div()
            .id("value-panel-area")
            .relative()
            .flex_none()
            .w(self.value_panel_width)
            .min_w(px(value_panel::MIN_WIDTH))
            .max_w(relative(0.5))
            .h_full()
            .border_l_1()
            .border_color(color(tokens(cx).line))
            .test_support()
            // Typing in the tree of a document, as in a cell of the grid.
            .on_action(cx.listener(|this, _: &SaveFile, window, cx| {
                if !this.review_edits(window, cx) {
                    cx.propagate();
                }
            }))
            .child(self.value_panel.clone())
            // Placed from inside the border, which is the line.
            .child(ui::splitter::grab(
                "value-panel-splitter",
                px(-1.),
                dragging,
                move |x, window, cx| press(x, window, cx),
                cx,
            ))
            .into_any_element()
    }

    fn fill_index(&mut self, cx: &App) {
        if let Some(open) = self.sidebar.read(cx).listed_open_folders() {
            self.index.open_folders = open;
        }
        // A table or a collection of a deleted connection is not kept: the tab before it is
        // active next time.
        let kept = |open: &&OpenTab| match &open.view {
            TabView::Query(tab) => !tab.read(cx).table().is_some_and(|table| table.deleted),
            TabView::Collection(view) => !view.read(cx).is_deleted(),
            TabView::Documents(view) => !view.read(cx).is_deleted(),
        };
        self.index.tabs.clear();
        self.index.collections.clear();
        self.index.documents.clear();
        for (place, open) in self.tabs.iter().filter(kept).enumerate() {
            match &open.view {
                TabView::Query(tab) => self.index.tabs.push(tab.read(cx).record(cx)),
                TabView::Collection(view) => {
                    self.index.collections.push(view.read(cx).record(place))
                }
                TabView::Documents(view) => self.index.documents.push(view.read(cx).record(place)),
            }
        }
        self.index.active = self.tabs[..(self.active + 1).min(self.tabs.len())]
            .iter()
            .rev()
            .find(kept)
            .map(|open| open.id(cx));
    }

    /// Everything still waiting goes to disk now: the window or the app is going away.
    fn flush(&mut self, cx: &mut App) {
        for tab in self.tabs.iter().filter_map(OpenTab::query) {
            tab.update(cx, |tab, cx| tab.flush(cx));
        }
        CanvasFiles::flush(cx);
        let Some(workspace) = workspace_of(cx) else {
            return;
        };
        self.fill_index(cx);
        let index = &self.index;
        if let Err(error) = self
            .index_newest
            .stamp()
            .write(|| workspace.save_index(index))
        {
            tracing::error!("cannot write workspace.json: {error}");
        }
    }

    /// Keeps the workspace, then closes every session and metadata connection, waiting at most
    /// two seconds.
    fn quit(&mut self, cx: &mut Context<Self>) {
        self.flush(cx);
        if let Some(run) = &self.tables_run {
            run.read(cx).quit();
        }
        if let Some(run) = &self.copy_run {
            run.read(cx).quit();
        }
        self.stop_bulk_runs(cx);
        let deadline = Instant::now() + CLOSE_SESSIONS_WITHIN;
        let sessions: Vec<_> = self
            .tabs
            .iter()
            .filter_map(OpenTab::query)
            .filter_map(|tab| tab.update(cx, |tab, _| tab.take_session()))
            .collect();
        let mut readers = self.sidebar.update(cx, |sidebar, _| sidebar.take_readers());
        readers.extend(
            self.tabs
                .iter()
                .filter_map(OpenTab::collection)
                .flat_map(|view| view.update(cx, |view, _| view.take_points()))
                .map(Reader::from),
        );
        readers.extend(
            self.tabs
                .iter()
                .filter_map(OpenTab::documents)
                .flat_map(|view| view.update(cx, |view, _| view.take_documents()))
                .map(Reader::from),
        );
        let catalogs = Catalogs::take_all(cx);
        let runtime = cx.global::<EngineBridge>().runtime();
        // Results left open end as the sessions close; their entries come after.
        if !sessions.is_empty() || !catalogs.is_empty() || !readers.is_empty() {
            close_all(sessions, catalogs, readers, &runtime, deadline);
        }
        if let Some(history) = cx.try_global::<History>() {
            history.finish(&runtime, deadline);
        }
    }

    fn run(&mut self, mode: RunMode, window: &mut Window, cx: &mut Context<Self>) {
        self.run_with(Pending::Run(mode), window, cx);
    }

    /// Run Again of a Result tab.
    pub(crate) fn run_again(&mut self, slot: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.run_with(Pending::RunAgain(slot), window, cx);
    }

    /// Continue from Statement N.
    pub(crate) fn resume(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_with(Pending::Resume, window, cx);
    }

    /// Runs on the active tab's connection; without one, asks for it, or for a new one. Results
    /// with cells not saved that the run would remove ask first.
    fn run_with(&mut self, pending: Pending, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        if let Some(view) = self.active_collection().cloned() {
            return self.run_collection(&view, pending, window, cx);
        }
        if let Some(view) = self.active_documents().cloned() {
            let Pending::Run(mode) = pending else {
                return;
            };
            match (view.read(cx).page(), mode) {
                (DocumentsPage::Data, RunMode::Statement) => self.read_documents(&view, window, cx),
                (DocumentsPage::Properties, RunMode::Statement) => {
                    self.read_documents_properties(&view, window, cx)
                }
                (DocumentsPage::Data | DocumentsPage::Properties, RunMode::Script) => {}
                (DocumentsPage::Pipeline, RunMode::Statement) => {
                    self.run_stages(Upto::End, window, cx)
                }
                (DocumentsPage::Pipeline, RunMode::Script) => {
                    if let Some(stage) = view.read(cx).stage_at_cursor(cx) {
                        self.run_stages(Upto::Stage(stage), window, cx)
                    }
                }
            }
            return;
        }
        let Some(tab) = self.active_query().cloned() else {
            return;
        };
        // Also the ones not open: a look still on its way would open the menu after the run.
        for suggest in Self::suggests(&tab, cx) {
            suggest.update(cx, |suggest, cx| suggest.close(cx));
        }
        // A table tab runs its `select` alone, and at Properties or Visual only loads.
        if tab.read(cx).is_table() {
            if tab.read(cx).on_properties() || tab.read(cx).on_visual() {
                self.wake_table(true, window, cx);
                return;
            }
            if matches!(pending, Pending::Run(RunMode::Script)) {
                return;
            }
            if tab.read(cx).table().is_some_and(|table| table.deleted) {
                return;
            }
            tab.update(cx, |tab, _| tab.wake());
        }
        if tab.read(cx).is_running() || tab.read(cx).is_ending() {
            return;
        }
        let saved = tab
            .read(cx)
            .connection()
            .and_then(|id| self.sidebar.read(cx).connection(id).cloned());
        match saved {
            Some(saved) => {
                let (id, connected) = (tab.read(cx).id(), is_connected(&tab, cx));
                if self.ask_reconnect(id, connected, &saved, Reconnect::Run(pending), window, cx)
                    || self.ask_unsaved(&tab, pending, window, cx)
                {
                    return;
                }
                let options = self.session_options(&saved, cx);
                let environment = self.environment_name(&saved, cx);
                tab.update(cx, |tab, cx| {
                    tab.set_environment(environment);
                    match pending {
                        Pending::Run(mode) => tab.run(mode, saved, options, window, cx),
                        Pending::RunAgain(slot) => tab.run_again(slot, saved, options, window, cx),
                        Pending::Resume => tab.resume(saved, options, window, cx),
                        Pending::Close
                        | Pending::CloseResult(_)
                        | Pending::CloseOtherResults(_) => {}
                    }
                })
            }
            None if self.sidebar.read(cx).has_connections() == Some(true) => {
                self.open_picker(window, cx)
            }
            None => self.open_connection_dialog(None, None, window, cx),
        }
    }

    /// Run and Load of a collection: its points from the first one again, or a Run of
    /// Visualize when it is in front. It holds no script.
    fn run_collection(
        &mut self,
        view: &Entity<CollectionView>,
        pending: Pending,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let suggest = view.read(cx).suggest().clone();
        suggest.update(cx, |suggest, cx| suggest.close(cx));
        if matches!(pending, Pending::Run(RunMode::Statement)) {
            self.read_collection(view, true, window, cx);
        }
    }

    /// `page`: the part in front runs; else Data reads, as after its filter or sort changed.
    fn read_collection(
        &mut self,
        view: &Entity<CollectionView>,
        page: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let read = view.read(cx);
        let data = !page || read.page() == CollectionPage::Data;
        let running = if data {
            read.is_reading()
        } else {
            read.is_running()
        };
        if running {
            return;
        }
        let (id, connected) = (read.id(), read.is_connected());
        let Some(saved) = self.sidebar.read(cx).connection(read.connection()).cloned() else {
            return;
        };
        if !self.ask_reconnect(id, connected, &saved, Reconnect::Read, window, cx) {
            view.update(cx, |view, cx| match data {
                true => view.run(&saved, window, cx),
                false => view.run_page(&saved, window, cx),
            });
        }
    }

    /// Run and Load of a collection of documents: from the first one again.
    fn read_documents(
        &mut self,
        view: &Entity<DocumentsView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let suggest = view.read(cx).filter_text().suggest.clone();
        suggest.update(cx, |suggest, cx| suggest.close(cx));
        let read = view.read(cx);
        if read.is_reading() || read.is_over() {
            return;
        }
        let (id, connected) = (read.id(), read.is_connected());
        let Some(saved) = self.sidebar.read(cx).connection(read.connection()).cloned() else {
            return;
        };
        if self.ask_reconnect(id, connected, &saved, Reconnect::Read, window, cx) {
            return;
        }
        let pending = Pending::Run(RunMode::Statement);
        if !self.ask_unsaved_documents(view, pending, window, cx) {
            view.update(cx, |view, cx| view.run(&saved, window, cx));
        }
    }

    /// Load, Read Again and `⌘↵` at Properties of a collection of documents.
    fn read_documents_properties(
        &mut self,
        view: &Entity<DocumentsView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let read = view.read(cx);
        if read.is_running() || read.is_over() {
            return;
        }
        let (id, connected) = (read.id(), read.is_connected());
        let Some(saved) = self.sidebar.read(cx).connection(read.connection()).cloned() else {
            return;
        };
        if !self.ask_reconnect(id, connected, &saved, Reconnect::Read, window, cx) {
            view.update(cx, |view, cx| view.read_properties(&saved, window, cx));
        }
    }

    /// Run at Pipeline, Run to Stage and the arrows beside its editor.
    pub(crate) fn run_stages(&mut self, upto: Upto, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        let Some(view) = self.active_documents().cloned() else {
            return;
        };
        let read = view.read(cx);
        if read.is_reading() || read.is_over() {
            return;
        }
        let (id, connected) = (read.id(), read.is_connected());
        let Some(saved) = self.sidebar.read(cx).connection(read.connection()).cloned() else {
            return;
        };
        if !self.ask_reconnect(id, connected, &saved, Reconnect::Stages(upto), window, cx) {
            view.update(cx, |view, cx| view.run_stages(upto, &saved, window, cx));
        }
    }

    /// Run Again on the line of a result the server let go of.
    pub(crate) fn read_documents_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.active_documents().map(|view| view.read(cx));
        match view.filter(|view| view.page() == DocumentsPage::Pipeline) {
            Some(view) => self.run_stages(view.upto_again(), window, cx),
            None => self.run(RunMode::Statement, window, cx),
        }
    }

    /// A button of the documents in front.
    pub(crate) fn with_documents(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut DocumentsView, &mut Window, &mut Context<DocumentsView>),
    ) {
        if self.dialog_open() {
            return;
        }
        if let Some(view) = self.active_documents().cloned() {
            view.update(cx, |view, cx| act(view, window, cx));
        }
    }

    /// A session opened now runs with the settings of the connection's environment as the file says
    /// them now.
    fn session_options(&self, saved: &SavedConnection, cx: &App) -> SessionOptions {
        connect::session_options(&self.sidebar.read(cx).safety_of(saved))
    }

    /// Whose idle limit ends a transaction, for the notice.
    fn environment_name(&self, saved: &SavedConnection, cx: &App) -> Option<SharedString> {
        self.sidebar
            .read(cx)
            .environment_of(saved)
            .map(|environment| environment.name.clone().into())
    }

    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        match &self.tabs[self.active].view {
            TabView::Query(tab) => tab.update(cx, |tab, cx| tab.cancel(cx)),
            TabView::Collection(view) => view.update(cx, |view, cx| view.cancel(cx)),
            TabView::Documents(view) => view.update(cx, |view, cx| view.cancel(cx)),
        }
    }

    /// Cancel of an export's line.
    pub(crate) fn cancel_export(&mut self, cx: &mut Context<Self>) {
        match self.tabs.get(self.active).map(|open| &open.view) {
            Some(TabView::Query(tab)) => tab.update(cx, |tab, cx| tab.cancel_export(cx)),
            Some(TabView::Collection(view)) => view.update(cx, |view, cx| view.cancel_export(cx)),
            Some(TabView::Documents(view)) => view.update(cx, |view, cx| view.cancel_export(cx)),
            None => {}
        }
    }

    /// Sort Ascending, Sort Descending and Clear Sort (`None`) of a column's menu.
    pub(crate) fn sort_column(
        &mut self,
        col: usize,
        direction: Option<crate::order::Direction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.active_table(cx).cloned() {
            tab.update(cx, |tab, cx| tab.data_sorted(col, direction, window, cx));
            return;
        }
        if let Some(view) = self.active_collection().cloned() {
            view.update(cx, |view, cx| view.sort(Some(col), direction, cx));
            return;
        }
        if let Some(view) = self.active_documents().cloned() {
            view.update(cx, |view, cx| view.sort(col, direction, cx));
            return;
        }
        let Some(table) = self.shown_grid(cx) else {
            return;
        };
        table.update(cx, |table, cx| match direction {
            Some(direction) => ResultGrid::sort_column(table, col, direction, cx),
            None => ResultGrid::unsort_column(table, col, cx),
        });
    }

    /// Filter… of a column's menu: under the column's header.
    pub(crate) fn filter_column(
        &mut self,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.active_collection().cloned() {
            view.update(cx, |view, cx| view.open_filter(col, window, cx));
            return;
        }
        if let Some(view) = self.active_documents().cloned() {
            view.update(cx, |view, cx| view.open_filter(col, window, cx));
            return;
        }
        let Some(table) = self.shown_grid(cx) else {
            return;
        };
        table.update(cx, |table, cx| {
            ResultGrid::open_filter(table, col, crate::grid::Under::Header, window, cx)
        });
    }

    /// Remove Column of a column's menu.
    pub(crate) fn remove_column(
        &mut self,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.with_documents(window, cx, |view, _, cx| view.remove_column(col, cx));
        self.focus_grid(window, cx);
    }

    /// Clear Filter of a column's menu.
    pub(crate) fn unfilter_column(&mut self, col: usize, cx: &mut Context<Self>) {
        let Some(table) = self.shown_grid(cx) else {
            return;
        };
        table.update(cx, |table, cx| ResultGrid::unfilter_column(table, col, cx));
    }

    /// Pin Column and Unpin Column of a column's menu.
    pub(crate) fn pin_column(
        &mut self,
        col: usize,
        pinned: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_grid(window, cx);
        match &self.tabs[self.active].view {
            TabView::Query(tab) => {
                tab.update(cx, |tab, cx| tab.pin_column(col, pinned, window, cx))
            }
            TabView::Collection(view) => {
                view.update(cx, |view, cx| view.pin_column(col, pinned, cx))
            }
            TabView::Documents(view) => {
                view.update(cx, |view, cx| view.pin_column(col, pinned, cx))
            }
        }
    }

    /// Copy Column of a column's menu: the values of the rows shown, in their order.
    pub(crate) fn copy_column(&mut self, col: usize, cx: &mut Context<Self>) {
        let Some(table) = self.shown_grid(cx) else {
            return;
        };
        let grid = table.read(cx).delegate();
        let count = grid.row_count();
        let text = grid.column_text(col);
        // Filtered, the toast counts the values of the rows shown; the strip says they are of the
        // loaded rows.
        let whole = grid.whole() || !grid.filter().is_empty();
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        let said = match (whole, count) {
            (true, 1) => t!("toast.copied_one_value"),
            (true, _) => t!("toast.copied_values", count = result::count(count)),
            (false, 1) => t!("toast.copied_one_loaded_value"),
            (false, _) => t!("toast.copied_loaded_values", count = result::count(count)),
        };
        self.toast(Toast::new(Tone::Ok, said), cx);
    }

    /// Copy Name of a column's menu.
    pub(crate) fn copy_column_name(&mut self, col: usize, cx: &mut Context<Self>) {
        let Some(table) = self.shown_grid(cx) else {
            return;
        };
        let name = table.read(cx).delegate().column_name(col).to_owned();
        cx.write_to_clipboard(ClipboardItem::new_string(name));
        self.toast(Toast::new(Tone::Ok, t!("toast.copied_name")), cx);
    }

    /// Copy of the stages of a view, at its Properties.
    pub(crate) fn copy_definition(&mut self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.toast(Toast::new(Tone::Ok, t!("toast.copied_definition")), cx);
    }

    /// Copy of the JSON part of a collection's Properties.
    pub(crate) fn copy_json(&mut self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.toast(Toast::new(Tone::Ok, t!("toast.copied_json")), cx);
    }

    /// Find Similar Points of a row's menu.
    pub(crate) fn find_similar(
        &mut self,
        to: PointId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_grid_menu(window, cx);
        if let Some(view) = self.active_collection().cloned() {
            view.update(cx, |view, cx| view.find_similar(to, window, cx));
        }
    }

    /// `⌘C` and the bar of the rows picked.
    pub(crate) fn copy(&mut self, cx: &mut Context<Self>) {
        self.copy_cells(false, false, cx);
    }

    /// Copy and Copy with Headers of the grid's menu.
    pub(crate) fn copy_from_menu(&mut self, headers: bool, cx: &mut Context<Self>) {
        self.copy_cells(headers, true, cx);
    }

    fn copy_cells(&mut self, headers: bool, menu: bool, cx: &mut Context<Self>) {
        let copied = match &self.tabs[self.active].view {
            TabView::Query(tab) => tab.read(cx).copy_text(headers, menu, cx),
            TabView::Collection(view) => view.read(cx).copy_text(headers, menu, cx),
            TabView::Documents(view) => view.read(cx).copy_text(headers, menu, cx),
        };
        if let Some((text, pick)) = copied {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            let said = match pick {
                Pick::Cell(..) => t!("toast.copied_cell"),
                Pick::Rows(rows) if rows.len() == 1 => t!("toast.copied_row"),
                Pick::Rows(rows) => t!("toast.copied_rows", rows = result::count(rows.len())),
                Pick::Block(rows, cols) => {
                    t!(
                        "toast.copied_cells",
                        cells = result::count(rows.len() * cols.len())
                    )
                }
            };
            self.toast(Toast::new(Tone::Ok, said), cx);
        }
    }

    /// Copy for the shell of the database, of the menu of a document's cell.
    pub(crate) fn copy_notation(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.active_documents() else {
            return;
        };
        let Some((pick, typed)) = view.read(cx).typed(cx) else {
            return;
        };
        // A column can have a million values.
        let typing = cx.background_executor().spawn(async move { typed.text() });
        self.copying = Some(cx.spawn(async move |this, cx| {
            let (text, values) = typing.await;
            let _ = this.update(cx, |this, cx| {
                if values == 0 {
                    let said = t!("toast.copied_nothing");
                    return this.toast(Toast::new(Tone::Info, said), cx);
                }
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                let said = match (pick, values) {
                    (Pick::Rows(_), 1) => t!("toast.copied_row"),
                    (Pick::Rows(_), rows) => t!("toast.copied_rows", rows = result::count(rows)),
                    (_, 1) => t!("toast.copied_cell"),
                    (_, cells) => t!("toast.copied_cells", cells = result::count(cells)),
                };
                this.toast(Toast::new(Tone::Ok, said), cx);
            });
        }));
    }

    /// A run or an export ended in a tab that is not shown: a toast says so, with Show Tab.
    fn tell_unseen(&self, id: TabId, toast: Toast, cx: &mut Context<Self>) {
        if self.position(id, cx).is_none_or(|ix| ix == self.active) {
            return;
        }
        self.toast(
            toast.action(t!("toast.show_tab"), self.show_tab(id, cx)),
            cx,
        );
    }

    /// Show Tab of a toast: the tab comes to the front, if it is still open.
    fn show_tab(&self, id: TabId, cx: &Context<Self>) -> impl Fn(&mut Window, &mut App) + use<> {
        ui::listen(cx, move |this: &mut Self, window, cx| {
            if let Some(ix) = this.position(id, cx) {
                this.go_to_tab(ix, window, cx);
            }
        })
    }

    /// What was done with no place of its own to say so.
    fn toast(&self, toast: Toast, cx: &mut Context<Self>) {
        self.toasts.update(cx, |toasts, cx| toasts.show(toast, cx));
    }

    /// A right-click in the grid: the menu of the column whose header it was on, else the cells'
    /// one. The header says so after the window hears the click, so the menu opens after it.
    pub(crate) fn open_grid_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.defer_in(window, move |this, window, cx| {
            if this.dialog_open() {
                return;
            }
            let column = this.shown_grid(cx).and_then(|table| {
                table.update(cx, |table, cx| {
                    let grid = table.delegate_mut();
                    let column = grid.header_menu.take();
                    grid.menu_opens(column);
                    cx.notify();
                    column.map(|column| (column, result_view::column_menu_items(grid, column)))
                })
            });
            let (column, items) = match column {
                Some((column, items)) => (Some(column), items),
                None if this.active_collection().is_some() => (None, result_view::POINT_MENU_ITEMS),
                None if this.active_documents().is_some() => {
                    (None, result_view::DOCUMENT_MENU_ITEMS)
                }
                None => (None, result_view::GRID_MENU_ITEMS),
            };
            let state = ui::menu::open(items, None, window, cx);
            this.grid_menu = Some((position, column, state));
            cx.notify();
        });
    }

    pub(crate) fn close_grid_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, _, state)) = self.grid_menu.take() {
            ui::menu::restore_focus(&state, window, cx);
            self.unmark_menu_column(cx);
            cx.notify();
        }
    }

    /// The header of the column whose menu closed loses its underline.
    fn unmark_menu_column(&self, cx: &mut Context<Self>) {
        if let Some(table) = self.shown_grid(cx) {
            table.update(cx, |table, cx| {
                table.delegate_mut().menu_col = None;
                cx.notify();
            });
        }
    }

    /// The keys go to the grid of the shown result.
    pub(crate) fn focus_grid(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.shown_grid(cx) {
            Some(table) => window.focus(&table.focus_handle(cx), cx),
            None => self.focus_editor(window, cx),
        }
    }

    /// Shift and an arrow in the grid: the block of cells grows or shrinks.
    pub(crate) fn extend_selection(&mut self, edge: Edge, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        if let Some(table) = self.shown_grid(cx) {
            table.update(cx, |table, cx| ResultGrid::extend(table, edge, cx));
        }
    }

    /// Select Column of a column's menu.
    pub(crate) fn select_column(
        &mut self,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_grid(window, cx);
        if let Some(table) = self.shown_grid(cx) {
            table.update(cx, |table, cx| ResultGrid::select_column(table, col, cx));
        }
    }

    /// A figure of the bar of a block of cells, clicked.
    pub(crate) fn copy_figure(&mut self, figure: SharedString, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(figure.to_string()));
        self.toast(
            Toast::new(Tone::Ok, t!("toast.copied_figure", figure = figure)),
            cx,
        );
    }

    /// `⌘A` in the grid.
    pub(crate) fn select_all_rows(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        if let Some(table) = self.shown_grid(cx) {
            table.update(cx, ResultGrid::select_all);
        }
    }

    /// `Esc` in the grid, or × of the bar of picked rows: the grid's menu closes first. `false`
    /// with no row picked: `Esc` goes on.
    pub(crate) fn clear_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.grid_menu.is_some() {
            self.close_grid_menu(window, cx);
            return true;
        }
        let Some(table) = self.shown_grid(cx) else {
            return false;
        };
        let cleared = table.update(cx, ResultGrid::clear_picked);
        if cleared {
            self.focus_grid(window, cx);
        }
        cleared
    }

    /// `Enter` in the grid, or Edit Cell of the menu (`menu`).
    pub(crate) fn edit_cell(&mut self, menu: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        let in_tree = !menu
            && self.value_panel_open
            && self
                .value_panel
                .update(cx, |panel, cx| panel.edit_marked(window, cx));
        if in_tree || self.with_edited(cx, |view, cx| view.edit_cell(menu, window, cx)) {
            return;
        }
        if let Some(tab) = self.active_query().cloned() {
            tab.update(cx, |tab, cx| tab.edit_cell(menu, window, cx));
        }
    }

    /// Set to NULL: `Cmd+Shift+N`, or the menu (`menu`).
    pub(crate) fn set_null(&mut self, menu: bool, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        if self.with_edited(cx, |view, cx| view.set_null(menu, cx)) {
            return;
        }
        if let Some(tab) = self.active_query().cloned() {
            tab.update(cx, |tab, cx| tab.set_null(menu, cx));
        }
    }

    /// Add Row (`⌥⌘I`), or the menu (`menu`).
    pub(crate) fn add_row(&mut self, menu: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        if self.with_edited(cx, |view, cx| view.add_row(menu, window, cx)) {
            // Where no column takes a value, the first key is typed in the tree of the panel.
            let table = self.shown_grid(cx);
            if table.is_some_and(|table| table.read(cx).delegate().tree_row().is_some()) {
                self.set_value_panel(true, window, cx);
            }
            return;
        }
        if let Some(tab) = self.active_query().cloned() {
            tab.update(cx, |tab, cx| tab.add_row(menu, window, cx));
        }
    }

    /// Duplicate Row (`⌘D`), or the menu (`menu`).
    pub(crate) fn duplicate_row(
        &mut self,
        menu: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        if self.with_edited(cx, |view, cx| view.duplicate_row(menu, window, cx)) {
            return;
        }
        if let Some(tab) = self.active_query().cloned() {
            tab.update(cx, |tab, cx| tab.duplicate_row(menu, window, cx));
        }
    }

    /// Delete Row and Restore Row (`⌘⌫`), the menu (`menu`), or the bar of picked rows.
    pub(crate) fn delete_row(&mut self, menu: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        let of_documents = self.with_edited(cx, |view, cx| view.delete_row(menu, window, cx));
        if let Some(tab) = self.active_query().filter(|_| !of_documents).cloned() {
            tab.update(cx, |tab, cx| tab.delete_row(menu, window, cx));
        }
        self.focus_grid(window, cx);
    }

    pub(crate) fn revert_cell(&mut self, cx: &mut Context<Self>) {
        if self.with_edited(cx, |view, cx| view.revert_cell(cx)) {
            return;
        }
        if let Some(tab) = self.active_query().cloned() {
            tab.update(cx, |tab, cx| tab.revert_cell(cx));
        }
    }

    pub(crate) fn discard_edits(&mut self, cx: &mut Context<Self>) {
        if self.with_edited(cx, |view, cx| view.discard_edits(cx)) {
            return;
        }
        if let Some(tab) = self.active_query().cloned() {
            tab.update(cx, |tab, cx| tab.discard_edits(cx));
        }
    }

    /// Review & Save…, or `Cmd+S` in the grid. False when the shown result has no edits: `Cmd+S`
    /// saves the file then.
    pub(crate) fn review_edits(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.dialog_open() {
            return false;
        }
        if let Some(view) = self.active_documents().cloned() {
            return self.review_documents(&view, window, cx);
        }
        let Some(tab) = self.active_query().cloned() else {
            return false;
        };
        match tab.update(cx, |tab, cx| tab.review(window, cx)) {
            Review::NoEdits => false,
            Review::Refused => true,
            Review::NotConnected => {
                self.connect_to_save(&tab, window, cx);
                true
            }
            Review::Ready(slot, plan) => {
                let id = tab.read(cx).id();
                let deletes = plan.deletes() > 0;
                self.ask(
                    Ask::Save {
                        tab: id,
                        slot,
                        plan,
                        cascade: None,
                    },
                    window,
                    cx,
                );
                if deletes {
                    self.read_cascades(&tab, cx);
                }
                true
            }
        }
    }

    /// The preview of a save that deletes rows asks the metadata connection which tables delete
    /// their rows with them, and says so once it knows. Not known, it says nothing and the save
    /// goes on.
    fn read_cascades(&mut self, tab: &Entity<QueryTab>, cx: &mut Context<Self>) {
        let tab = tab.read(cx);
        let id = tab.id();
        let target =
            tab.shown_table()
                .and_then(|table| match &table.read(cx).delegate().edit.state {
                    edit::Editability::Yes(target) => {
                        Some((target.namespace.clone(), target.table.clone()))
                    }
                    _ => None,
                });
        let (Some((namespace, relation)), Some(connection)) = (target, tab.connection()) else {
            return;
        };
        // Where foreign keys are checked only when the connection asks, no rows go with them.
        let keys_checked = self.sidebar.read(cx).connection(connection).map(|saved| {
            !saved
                .config
                .kind
                .sql()
                .is_some_and(|kind| kind.capabilities().foreign_keys_by_option)
                || saved.config.options.get("foreign_keys").map(String::as_str) == Some("on")
        });
        if keys_checked == Some(false) {
            return;
        }
        let Some(metadata) = Catalogs::get(connection, cx) else {
            return;
        };
        let asked = cx.global::<EngineBridge>().spawn({
            let (namespace, relation) = (namespace.clone(), relation.clone());
            async move { metadata.cascades(&namespace, &relation).await }
        });
        self.cascade_read = Some(cx.spawn(async move |this, cx| {
            let Ok(Ok(references)) = asked.await else {
                return;
            };
            let mut tables: Vec<String> = references
                .into_iter()
                .map(|reference| {
                    if reference.namespace == namespace {
                        reference.relation
                    } else {
                        format!("{}.{}", reference.namespace, reference.relation)
                    }
                })
                .collect();
            tables.dedup();
            let Some(text) = edit::cascade_text(&relation, &tables) else {
                return;
            };
            this.update(cx, |this, cx| {
                if let Some(Ask::Save { tab, cascade, .. }) = &mut this.asking
                    && *tab == id
                {
                    *cascade = Some(text.into());
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// Save of edited cells on a tab with no session opens one first, as Run does; after a
    /// Disconnect by hand it asks.
    fn connect_to_save(
        &mut self,
        tab: &Entity<QueryTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = tab
            .read(cx)
            .connection()
            .and_then(|id| self.sidebar.read(cx).connection(id).cloned());
        let Some(saved) = saved else {
            return;
        };
        let (id, connected) = (tab.read(cx).id(), is_connected(tab, cx));
        if self.ask_reconnect(id, connected, &saved, Reconnect::Save, window, cx) {
            return;
        }
        let options = self.session_options(&saved, cx);
        tab.update(cx, |tab, cx| tab.connect(saved, options, window, cx));
    }

    /// "Connect to …?" before the first Run or Save on a connection disconnected by hand; true when
    /// it asked.
    fn ask_reconnect(
        &mut self,
        tab: TabId,
        connected: bool,
        saved: &SavedConnection,
        then: Reconnect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if connected || !self.disconnected.contains(&saved.id) {
            return false;
        }
        let ask = Ask::Reconnect {
            tab,
            connection: saved.id,
            then,
        };
        self.ask(ask, window, cx);
        true
    }

    /// Connect and Run, Connect and Save: later runs on the connection do not ask.
    fn reconnect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ask::Reconnect {
            tab,
            connection,
            then,
        }) = self.asking.take()
        else {
            return;
        };
        self.disconnected.remove(&connection);
        let after = self.after_save.take();
        let link = self.link_waiting.take();
        let index = self.index_waiting.take();
        self.close_dialogs(window, cx);
        self.after_save = after;
        let Some(ix) = self.position(tab, cx) else {
            return;
        };
        self.activate(ix, window, cx);
        match then {
            Reconnect::Run(pending) => self.run_with(pending, window, cx),
            Reconnect::Read => self.run_with(Pending::Run(RunMode::Statement), window, cx),
            Reconnect::Stages(upto) => self.run_stages(upto, window, cx),
            Reconnect::Names => {
                if let Some(ask) = link {
                    self.open_link_dialog(ask, window, cx);
                }
            }
            Reconnect::Bulk(step) => self.bulk_reconnected(step, window, cx),
            Reconnect::Index { drops } => self.index_reconnected(drops, index, window, cx),
            Reconnect::Save => {
                self.review_edits(window, cx);
            }
        }
    }

    /// Run N Statements.
    fn run_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ask::Save {
            tab, slot, plan, ..
        }) = &self.asking
        else {
            return;
        };
        let (tab, slot, plan) = (*tab, *slot, plan.clone());
        let after = self.after_save.take();
        self.close_dialogs(window, cx);
        self.after_save = after;
        let Some(tab) = self.tab(tab, cx) else {
            self.after_save = None;
            return;
        };
        let saved = tab
            .read(cx)
            .connection()
            .and_then(|id| self.sidebar.read(cx).connection(id).cloned());
        if let Some(saved) = saved {
            tab.update(cx, |tab, cx| tab.save(slot, plan, saved, window, cx));
        }
    }

    /// Asks when `pending` would remove results of `tab` with cells not saved; true when it asked,
    /// and `pending` waits for the answer.
    fn ask_unsaved(
        &mut self,
        tab: &Entity<QueryTab>,
        pending: Pending,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let entity = tab.read(cx);
        if let Pending::Run(mode) = pending
            && !entity.would_run(mode, cx)
        {
            return false;
        }
        let removes = match pending {
            Pending::RunAgain(slot) => Removes::GroupOf(slot),
            Pending::CloseResult(slot) => Removes::Only(slot),
            Pending::CloseOtherResults(slot) => Removes::OthersOf(slot),
            // A run leaves the pinned results.
            Pending::Run(_) | Pending::Resume => Removes::Unpinned,
            Pending::Close => Removes::All,
        };
        let Some(stake) = entity.edits_at_stake(removes, cx) else {
            return false;
        };
        let explanation = match pending {
            Pending::RunAgain(_) => t!("edit.unsaved_again"),
            Pending::Run(mode) => {
                let same = entity
                    .statement_to_run(mode, cx)
                    .is_some_and(|text| text.trim() == stake.source.trim());
                if same {
                    t!("edit.unsaved_again")
                } else {
                    t!("edit.unsaved_another")
                }
            }
            Pending::Resume => t!("edit.unsaved_another"),
            Pending::Close => t!("edit.unsaved_close"),
            Pending::CloseResult(_) | Pending::CloseOtherResults(_) => {
                t!("edit.unsaved_close_result")
            }
        };
        let title = match stake.rows {
            1 => t!("edit.unsaved_title_one", table = stake.table),
            rows => t!("edit.unsaved_title", rows = rows, table = stake.table),
        };
        let id = entity.id();
        self.ask(
            Ask::Unsaved {
                tab: id,
                then: pending,
                title: title.into(),
                explanation: explanation.into(),
                slot: stake.slot,
                slots: stake.slots,
            },
            window,
            cx,
        );
        true
    }

    /// What the question about cells not saved held back, asked again from the start.
    fn go_on(&mut self, id: TabId, then: Pending, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.position(id, cx) else {
            return;
        };
        if ix != self.active {
            self.activate(ix, window, cx);
        }
        match then {
            Pending::Run(mode) => self.run(mode, window, cx),
            Pending::RunAgain(slot) => self.run_again(slot, window, cx),
            Pending::Resume => self.resume(window, cx),
            Pending::Close => self.ask_close(ix, window, cx),
            Pending::CloseResult(slot) => self.close_result(slot, window, cx),
            Pending::CloseOtherResults(slot) => self.close_other_results(slot, window, cx),
        }
    }

    /// The right button on a Result tab.
    pub(crate) fn open_result_menu(
        &mut self,
        slot: u64,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        self.picker = None;
        self.editor_menu = None;
        self.group_menu = None;
        let state = ui::menu::open(result_view::RESULT_MENU_ITEMS, None, window, cx);
        self.result_menu = Some((slot, position, state));
        cx.notify();
    }

    pub(crate) fn close_result_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, _, state)) = self.result_menu.take() {
            ui::menu::restore_focus(&state, window, cx);
            cx.notify();
        }
    }

    /// Pin Result, Unpin Result: the button on a Result tab, or its menu.
    pub(crate) fn pin_result(&mut self, slot: u64, pinned: bool, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_query().cloned() {
            tab.update(cx, |tab, cx| tab.pin_slot(slot, pinned, cx));
        }
    }

    /// Close Other Results of a Result tab's menu: the pinned tabs stay. Asks first when a result
    /// it closes has cells not saved.
    pub(crate) fn close_other_results(
        &mut self,
        slot: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        let Some(tab) = self.active_query().cloned() else {
            return;
        };
        if self.ask_unsaved(&tab, Pending::CloseOtherResults(slot), window, cx) {
            return;
        }
        tab.update(cx, |tab, cx| tab.close_other_slots(slot, cx));
    }

    /// × of a Result tab: asks first when the result has cells not saved.
    pub(crate) fn close_result(&mut self, slot: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        let Some(tab) = self.active_query().cloned() else {
            return;
        };
        if self.ask_unsaved(&tab, Pending::CloseResult(slot), window, cx) {
            return;
        }
        tab.update(cx, |tab, cx| tab.close_slot(slot, cx));
    }

    /// Discard Edits of the question before a result goes.
    fn discard_unsaved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ask::Unsaved {
            tab, then, slots, ..
        }) = self.asking.take()
        else {
            return;
        };
        self.close_dialogs(window, cx);
        if let Some(entity) = self.tab(tab, cx) {
            entity.update(cx, |entity, cx| entity.discard_slots(&slots, cx));
        }
        if let Some(view) = self.documents_of(tab, cx) {
            view.update(cx, |view, cx| view.discard_edits(cx));
        }
        self.go_on(tab, then, window, cx);
    }

    /// Review & Save… of the question before a result goes: the preview of the result it named;
    /// once saved, what waited goes on.
    fn review_unsaved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ask::Unsaved {
            tab, then, slot, ..
        }) = self.asking.take()
        else {
            return;
        };
        self.close_dialogs(window, cx);
        let (entity, view) = (self.tab(tab, cx), self.documents_of(tab, cx));
        if let Some(entity) = &entity {
            entity.update(cx, |entity, cx| entity.show(Shown::Slot(slot), cx));
        }
        self.review_edits(window, cx);
        // The save may wait for its session, or for "Connect to …?".
        let asks = matches!(
            self.asking,
            Some(Ask::Save { .. } | Ask::SaveDocuments { .. } | Ask::Reconnect { .. })
        );
        let runs = entity.is_some_and(|entity| entity.read(cx).is_running())
            || view.as_ref().is_some_and(|view| view.read(cx).is_reading());
        if asks || runs {
            self.after_save = Some((tab, then));
        } else if view.is_some() {
            self.keep_documents(tab, cx);
        }
    }

    /// Save changes to 2 rows of orders?, Discard Edits, Cancel, Review & Save….
    fn unsaved_dialog(
        &self,
        title: &SharedString,
        explanation: &SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let footer = dialog::footer(cx)
            .child(
                ui::button::button(
                    "unsaved-discard",
                    None,
                    t!("edit.discard_edits"),
                    Look::Plain,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.discard_unsaved(window, cx))),
            )
            .child(div().flex_1())
            .child(
                ui::button::button("cancel", None, t!("dialog.cancel"), Look::Plain, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.close_dialogs(window, cx))),
            )
            .child(
                ui::button::button("unsaved-review", None, t!("edit.review"), Look::Primary, cx)
                    .track_focus(&self.enter_focus)
                    .on_click(cx.listener(|this, _, window, cx| this.review_unsaved(window, cx))),
            );
        dialog::panel("unsaved-dialog", 520., cx)
            .key_context(dialog::CONTEXT)
            .track_focus(&self.dialog_focus)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.close_dialogs(window, cx)))
            .test_support()
            .child(
                dialog::heading()
                    .child(title.clone())
                    .id("unsaved-title")
                    .test_support()
                    .aria_label(title.clone()),
            )
            .child(
                dialog::explanation(explanation.clone(), cx)
                    .id("unsaved-explanation")
                    .test_support()
                    .aria_label(explanation.clone()),
            )
            .child(dialog::body())
            .child(footer)
            .focus_trap("unsaved-dialog", &self.dialog_focus)
            .into_any_element()
    }

    /// `Cmd+Z` in the grid.
    pub(crate) fn undo_edit(&mut self, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        if self.with_edited(cx, |view, cx| view.undo_edit(cx)) {
            return;
        }
        if let Some(tab) = self.active_query().cloned() {
            tab.update(cx, |tab, cx| tab.undo_edit(cx));
        }
    }

    fn copy_save_sql(&mut self, cx: &mut Context<Self>) {
        if let Some(Ask::Save { plan, .. }) = &self.asking {
            cx.write_to_clipboard(ClipboardItem::new_string(plan.statements().join("\n")));
        }
    }

    fn open_group_menu(
        &mut self,
        key: Option<ConnectionId>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        self.picker = None;
        self.editor_menu = None;
        let state = ui::menu::open(GROUP_MENU_ITEMS, None, window, cx);
        self.group_menu = Some((key, position, state));
        cx.notify();
    }

    fn close_group_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.group_menu.take().is_some() {
            self.focus_editor(window, cx);
            cx.notify();
        }
    }

    /// New Query Tab, Close Group, Close Other Groups of a label's menu.
    fn group_command(
        &mut self,
        key: Option<ConnectionId>,
        command: GroupCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.group_menu = None;
        cx.notify();
        if self.dialog_open() {
            return;
        }
        let keys = self.keys(cx);
        let ids = |keep: bool| -> Vec<TabId> {
            keys.iter()
                .zip(&self.tabs)
                .filter(|(other, _)| (**other == key) == keep)
                .map(|(_, open)| open.id(cx))
                .collect()
        };
        match command {
            GroupCommand::NewTab => self.new_draft(key, window, cx),
            GroupCommand::Close => {
                let ids = ids(true);
                self.focus_editor(window, cx);
                self.close_tabs(ids, window, cx);
            }
            GroupCommand::CloseOthers => {
                let ids = ids(false);
                self.open_group(key, true, window, cx);
                self.focus_editor(window, cx);
                self.close_tabs(ids, window, cx);
            }
        }
    }

    fn open_editor_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        self.picker = None;
        let state = ui::menu::open(EDITOR_MENU_ITEMS, None, window, cx);
        self.editor_menu = Some((position, state));
        cx.notify();
    }

    fn close_editor_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor_menu.take().is_some() {
            self.focus_editor(window, cx);
            cx.notify();
        }
    }

    /// Cut, Copy and Paste of the menu go to the editor as its own keys would.
    fn editor_command(
        &mut self,
        action: Box<dyn Action>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_editor_menu(window, cx);
        window.dispatch_action(action, cx);
    }

    /// Shift+Option+F, Format SQL in the editor menu (02, 7).
    fn format_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_editor_menu(window, cx);
        if self.dialog_open() {
            return;
        }
        let Some(tab) = self.active_text(cx).cloned() else {
            return;
        };
        // Formatting follows the database of the connection; a deleted one has none.
        let saved = tab
            .read(cx)
            .connection()
            .is_some_and(|id| self.sidebar.read(cx).connection(id).is_some());
        tab.update(cx, |tab, cx| {
            if saved {
                tab.format(window, cx);
            } else {
                tab.set_note(Tone::Warn, t!("format.no_connection").into(), cx);
            }
        });
    }

    /// Cmd+Y, the clock of the toolbar (02, 6).
    fn show_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        self.picker = None;
        if self.grid_menu.take().is_some() {
            self.unmark_menu_column(cx);
        }
        self.editor_menu = None;
        self.group_menu = None;
        let saved: Vec<SavedConnection> = self
            .sidebar
            .read(cx)
            .connections()
            .map(|connections| connections.cloned().collect())
            .unwrap_or_default();
        let can_insert = self.active_query().is_some();
        let filters = self.history_filters;
        let dialog = cx.new(|cx| HistoryDialog::new(saved, filters, can_insert, window, cx));
        let subscription = cx.subscribe_in(&dialog, window, |this, dialog, event, window, cx| {
            if let HistoryEvent::Copied(copied) = event {
                let copied = copied.clone();
                return this.toast(Toast::new(Tone::Ok, copied).in_dialog(), cx);
            }
            this.history_filters = dialog.read(cx).filters();
            this.history_dialog = None;
            match event {
                HistoryEvent::Open(entry) => this.open_entry(entry, window, cx),
                HistoryEvent::Insert(sql) => this.insert_entry(sql, window, cx),
                HistoryEvent::Copied(_) | HistoryEvent::Closed => {}
            }
            this.close_dialogs(window, cx);
        });
        self.history_dialog = Some((dialog, subscription));
        cx.notify();
    }

    /// Open in New Tab: a draft with the statement, on its connection. A deleted connection leaves
    /// the draft asking for one.
    fn open_entry(&mut self, entry: &Entry, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sql) = &entry.sql else {
            return;
        };
        let saved = self
            .sidebar
            .read(cx)
            .connection(entry.connection_id)
            .is_some();
        match entry.kind {
            EntryKind::Points => {
                if let Some(read) = PointsRead::parse(sql).filter(|_| saved) {
                    self.open_points(entry.connection_id, &read, window, cx);
                }
                return;
            }
            EntryKind::Documents => {
                if let Some(read) = DocumentsRead::parse(sql).filter(|_| saved) {
                    self.open_documents_read(entry.connection_id, &read, window, cx);
                }
                return;
            }
            EntryKind::DocumentsWrite => return,
            EntryKind::Statement | EntryKind::Import | EntryKind::Copy => {}
        }
        if !saved {
            self.deleted
                .entry(entry.connection_id)
                .or_insert_with(|| entry.connection_name.clone());
        }
        let tab = self.new_draft_with(Some(entry.connection_id), sql, window, cx);
        if !saved && let Some(kind) = entry.db_kind.sql() {
            tab.update(cx, |tab, cx| tab.set_kind(kind, cx));
        }
    }

    /// Insert at Cursor: into the active draft or file, as typed there.
    fn insert_entry(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_query() else {
            return;
        };
        let editor = tab.read(cx).editor().clone();
        editor.update(cx, |editor, cx| editor.insert(sql.to_owned(), window, cx));
    }

    fn open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let busy = self
            .active_query()
            .is_none_or(|tab| tab.read(cx).is_running());
        if self.dialog_open() || busy {
            return;
        }
        let current = self.active_connection(cx);
        let connections: Vec<ConnectionId> = self
            .sidebar
            .read(cx)
            .connections()
            .map(|connections| connections.map(|saved| saved.id).collect())
            .unwrap_or_default();
        let checked = connections.iter().position(|id| Some(*id) == current);
        self.picker = Some(ui::menu::open(connections.len() + 1, checked, window, cx));
        cx.notify();
    }

    fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.take().is_some() {
            self.focus_editor(window, cx);
            cx.notify();
        }
    }

    /// The tab runs on `saved` from now on; an open transaction ends first.
    fn pick(&mut self, saved: SavedConnection, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_query().cloned() else {
            return;
        };
        let (id, connection, open) = {
            let tab = tab.read(cx);
            (tab.id(), tab.connection(), tab.open_transaction().is_some())
        };
        if connection != Some(saved.id) && open {
            self.close_picker(window, cx);
            self.ask(
                Ask::Transaction {
                    tab: id,
                    then: AfterEnd::Switch(Box::new(saved)),
                },
                window,
                cx,
            );
            return;
        }
        self.switch(&tab, saved, cx);
        self.close_picker(window, cx);
    }

    fn switch(&mut self, tab: &Entity<QueryTab>, saved: SavedConnection, cx: &mut Context<Self>) {
        let Some(kind) = saved.config.kind.sql() else {
            return;
        };
        tab.update(cx, |tab, cx| tab.set_connection(Some(saved.id), kind, cx));
        self.rejoin(tab.read(cx).id(), cx);
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.select(Some(saved.id), None, cx));
    }

    /// Edit Connection… of a run the read-only flag stopped, or of a connection with no SSH secret
    /// saved, at the field to fill.
    pub fn edit_active_connection(
        &mut self,
        at: Option<Field>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = self
            .active_connection(cx)
            .and_then(|id| self.sidebar.read(cx).connection(id).cloned());
        if let Some(saved) = saved {
            self.open_connection_dialog(Some(saved), at, window, cx);
        }
    }

    /// `editing` is `None` for New Connection, in the folder of the row picked in the tree, else
    /// Edit Connection.
    fn open_connection_dialog(
        &mut self,
        editing: Option<SavedConnection>,
        at: Option<Field>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let folder = match &editing {
            Some(saved) => saved.folder,
            None => self.sidebar.read(cx).default_folder(),
        };
        self.open_connection_dialog_in(editing, folder, at, window, cx);
    }

    /// The same, with the folder New Connection puts it in.
    fn open_connection_dialog_in(
        &mut self,
        editing: Option<SavedConnection>,
        folder: Option<FolderId>,
        at: Option<Field>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ConnectionDialog>> {
        if self.dialog_open() {
            return None;
        }
        self.picker = None;
        let edited = editing.as_ref().map(|saved| saved.id);
        // A connection new or put in another folder shows in the tree; the row of the tab stays
        // picked.
        let was_in = editing.as_ref().map(|saved| saved.folder);
        let sidebar = self.sidebar.read(cx);
        let environments = sidebar.environments().to_vec();
        let folders = sidebar.folders().to_vec();
        let dialog = cx.new(|cx| {
            ConnectionDialog::new(editing, environments, folders, folder, at, window, cx)
        });
        let subscription =
            cx.subscribe_in(
                &dialog,
                window,
                move |this, _, event, window, cx| match event {
                    DialogEvent::Manage(select) => {
                        this.open_settings(Page::Environments, *select, window, cx)
                    }
                    DialogEvent::Saved(saved) => {
                        this.connection_saved(saved, edited.is_some(), cx);
                        this.close_dialogs(window, cx);
                        if was_in != Some(saved.folder) {
                            this.sidebar
                                .update(cx, |sidebar, cx| sidebar.open_to(saved.folder, cx));
                        }
                    }
                    DialogEvent::Saving { id, tested } => {
                        let rest = this.tabs_in_transaction(Some(*id), cx);
                        this.ask_save(*tested, rest, window, cx);
                    }
                    DialogEvent::Closed => this.close_dialogs(window, cx),
                },
            );
        self.connection_dialog = Some((dialog.clone(), subscription));
        cx.notify();
        Some(dialog)
    }

    /// Duplicate: the copy is saved next to the original, picked in the tree, and opens in Edit
    /// Connection with its name selected. macOS may ask before the app reads the original's
    /// secrets; a copy without one says so at its field.
    fn duplicate(&mut self, saved: SavedConnection, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        let Some(store) = cx.try_global::<Connections>().map(|c| c.0.clone()) else {
            return;
        };
        let name = saved.name.clone();
        let copying = cx
            .background_executor()
            .spawn(async move { store.duplicate(&name, None, Prompt::Allowed) });
        let name = saved.name;
        self.folder_work = Some(cx.spawn_in(window, async move |this, cx| {
            let copied = copying.await;
            let _ = this.update_in(cx, |this, window, cx| match copied {
                Ok(copy) => {
                    let select = vec![tree::NodeKey::Connection(copy.saved.id)];
                    this.sidebar
                        .update(cx, |sidebar, cx| sidebar.reload_to(select, cx));
                    let folder = copy.saved.folder;
                    if let Some(dialog) =
                        this.open_connection_dialog_in(Some(copy.saved), folder, None, window, cx)
                    {
                        dialog.update(cx, |dialog, cx| {
                            dialog.duplicated(&name, &copy.missing, window, cx)
                        });
                    }
                }
                Err(error) => {
                    tracing::warn!("cannot duplicate a connection: {error}");
                    this.status = Some((
                        Tone::Err,
                        t!("duplicate.failed", name = name, reason = error).into(),
                    ));
                    cx.notify();
                }
            });
        }));
    }

    /// Move to Folder…: of the rows `keys`, connections and folders.
    fn open_move(&mut self, keys: Vec<tree::NodeKey>, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        let sidebar = self.sidebar.read(cx);
        let mut connections = Vec::new();
        let mut moved_folders = Vec::new();
        let mut names = Vec::new();
        for key in &keys {
            match key {
                tree::NodeKey::Connection(id) => {
                    if let Some(saved) = sidebar.connection(*id) {
                        connections.push((saved.id, saved.folder));
                        names.push(saved.name.clone());
                    }
                }
                tree::NodeKey::Folder(id) => {
                    if let Some(folder) = sidebar.folder(*id) {
                        moved_folders.push(folder.id);
                        names.push(folder.name.clone());
                    }
                }
                _ => {}
            }
        }
        let title = match names.as_slice() {
            [] => return,
            [name] => name.clone(),
            _ => t!("move_folder.many", count = names.len()).into_owned(),
        };
        let moving = Moving {
            connections,
            folders: moved_folders,
            title,
        };
        let folders = sidebar.folders().to_vec();
        self.picker = None;
        let dialog = cx.new(|cx| MoveDialog::new(moving, folders, window, cx));
        let subscription =
            cx.subscribe_in(&dialog, window, |this, _, event, window, cx| match event {
                MoveEvent::Moved(select) => {
                    let select = select.clone();
                    this.close_dialogs(window, cx);
                    this.sidebar
                        .update(cx, |sidebar, cx| sidebar.reload_to(select, cx));
                }
                MoveEvent::Closed => this.close_dialogs(window, cx),
            });
        self.move_dialog = Some((dialog, subscription));
        cx.notify();
    }

    /// Connections, or one folder, dropped on `to` in the tree: what is there already stays, and a
    /// toast offers Undo.
    fn move_dropped(
        &mut self,
        keys: &[tree::NodeKey],
        to: Option<FolderId>,
        cx: &mut Context<Self>,
    ) {
        let sidebar = self.sidebar.read(cx);
        let moves = match keys {
            [tree::NodeKey::Folder(id)] => {
                let Some(folder) = sidebar.folder(*id) else {
                    return;
                };
                let taken = folders::problem(&folder.name, to, Some(*id), sidebar.folders());
                if let Some(problem) = taken {
                    return self.toast(Toast::new(Tone::Warn, problem), cx);
                }
                Moves::Folder(*id, to)
            }
            keys => Moves::Connections(
                keys.iter()
                    .filter_map(|key| sidebar.connection(key.connection()?))
                    .filter(|saved| saved.folder != to)
                    .map(|saved| (saved.id, to))
                    .collect(),
            ),
        };
        let moved = moves.keys();
        if moved.is_empty() {
            return;
        }
        let what = sidebar.name_of(&moved);
        let said = match to {
            Some(to) => t!(
                "move_folder.moved",
                what = what,
                place = folders::path_text(sidebar.folders(), to)
            ),
            None => t!("move_folder.moved_top", what = what),
        };
        self.write_moves(moves, Some(said.into()), cx);
    }

    /// `said`: what the toast with Undo says; `None` for Undo itself, after which the rows stand
    /// picked where they were.
    fn write_moves(&self, moves: Moves, said: Option<SharedString>, cx: &mut Context<Self>) {
        let Some(store) = cx.try_global::<Connections>().map(|c| c.0.clone()) else {
            return;
        };
        let keys = moves.keys();
        let written = cx
            .background_executor()
            .spawn(async move { moves.write(&store) });
        // Not kept: a second drop must not stop the first.
        cx.spawn(async move |this, cx| {
            let written = written.await;
            let _ = this.update(cx, |this, cx| {
                let select = match (written, said) {
                    (Ok(back), Some(said)) => {
                        let undo = ui::listen(cx, move |this: &mut Self, _, cx| {
                            this.write_moves(back.clone(), None, cx)
                        });
                        let toast = Toast::new(Tone::Ok, said).action(t!("move_folder.undo"), undo);
                        this.toast(toast, cx);
                        keys
                    }
                    (Ok(_), None) => keys,
                    (Err(error), said) => {
                        tracing::warn!("cannot move in the tree: {error}");
                        let reason = folders::move_error(&error);
                        let text = match said {
                            Some(_) => t!("move_folder.failed", reason = reason),
                            None => t!("move_folder.undo_failed", reason = reason),
                        };
                        this.toast(Toast::new(Tone::Err, text), cx);
                        Vec::new()
                    }
                };
                this.sidebar
                    .update(cx, |sidebar, cx| sidebar.reload_to(select, cx));
            });
        })
        .detach();
    }

    /// Delete Folder…: what is inside moves up a level; an empty folder goes without asking.
    fn ask_delete_folder(&mut self, id: FolderId, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        let listing = self.sidebar.read(cx).listing();
        let Some(removal) = listing.folder_removal(id) else {
            return;
        };
        if folders::is_empty(&removal) {
            return self.delete_folder_now(id, removal.removed.name, window, cx);
        }
        let (explanation, renamed) = folders::removal_text(&removal, &listing.folders);
        self.deleting_folder = Some(FolderQuestion {
            id,
            name: removal.removed.name,
            explanation,
            renamed,
        });
        window.focus(&self.enter_focus, cx);
        cx.notify();
    }

    fn delete_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(question) = self.deleting_folder.take() else {
            return;
        };
        self.close_dialogs(window, cx);
        self.delete_folder_now(question.id, question.name, window, cx);
    }

    fn delete_folder_now(
        &mut self,
        id: FolderId,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = cx.try_global::<Connections>().map(|c| c.0.clone()) else {
            return;
        };
        let removal = cx
            .background_executor()
            .spawn(async move { store.remove_folder(id) });
        self.folder_work = Some(cx.spawn_in(window, async move |this, cx| {
            let removed = removal.await;
            let _ = this.update(cx, |this, cx| {
                let select = match removed {
                    Ok(removal) => {
                        let parent = removal.removed.parent;
                        parent.into_iter().map(tree::NodeKey::Folder).collect()
                    }
                    Err(error) => {
                        tracing::warn!("cannot delete a folder: {error}");
                        this.status = Some((
                            Tone::Err,
                            t!("delete_folder.failed", name = name, reason = error).into(),
                        ));
                        Vec::new()
                    }
                };
                this.sidebar
                    .update(cx, |sidebar, cx| sidebar.reload_to(select, cx));
                cx.notify();
            });
        }));
    }

    /// An edited connection may point elsewhere now; a new one goes to the tab that had none.
    fn connection_saved(&mut self, saved: &SavedConnection, edited: bool, cx: &mut Context<Self>) {
        let id = saved.id;
        if edited {
            for open in &self.tabs {
                if let Some(tab) = open.query()
                    && tab.read(cx).connection() == Some(id)
                {
                    tab.update(cx, |tab, cx| tab.settings_changed(&saved.name, cx));
                }
            }
            self.connection_gone(id, Stale::Changed, cx);
            return;
        }
        let Some(tab) = self.active_query().cloned() else {
            return;
        };
        let has_one = tab
            .read(cx)
            .connection()
            .is_some_and(|id| self.sidebar.read(cx).connection(id).is_some());
        if !has_one && !tab.read(cx).is_running() && saved.config.kind.sql().is_some() {
            let kind = tab.read(cx).kind();
            tab.update(cx, |tab, cx| tab.set_connection(Some(id), kind, cx));
            self.rejoin(tab.read(cx).id(), cx);
        }
    }

    /// Settings… of the app menu, or Manage… of the connection dialog, which stays under it and
    /// gets the environments back.
    fn open_settings(
        &mut self,
        page: Page,
        select: Option<EnvironmentId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_dialog.is_some()
            || (self.connection_dialog.is_none() && self.dialog_open())
        {
            return;
        }
        self.picker = None;
        let dialog = cx.new(|cx| SettingsDialog::new(page, select, window, cx));
        let subscription =
            cx.subscribe_in(&dialog, window, |this, _, event, window, cx| match event {
                SettingsEvent::EnvironmentsChanged => {
                    let select = this.active_connection(cx);
                    this.sidebar
                        .update(cx, |sidebar, cx| sidebar.reload(select, cx));
                }
                SettingsEvent::Closed(environments) => {
                    this.settings_dialog = None;
                    match &this.connection_dialog {
                        Some((connection_dialog, _)) => {
                            let environments = environments.clone();
                            connection_dialog.update(cx, |dialog, cx| {
                                dialog.set_environments(environments, window, cx)
                            });
                            cx.notify();
                        }
                        None => this.close_dialogs(window, cx),
                    }
                }
            });
        self.settings_dialog = Some((dialog, subscription));
        cx.notify();
    }

    /// The sidebar reads the file again either way: a save may finish after Cancel. Its row
    /// stays the connection of the active tab.
    fn close_dialogs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Cancel of a question about the tab Close Group is closing: the rest stay open.
        let held = match &self.asking {
            Some(
                Ask::Close(tab)
                | Ask::StopBulk(tab)
                | Ask::Transaction { tab, .. }
                | Ask::Unsaved { tab, .. },
            ) => Some(*tab),
            _ => None,
        };
        if held.is_some() && held == self.closing_now {
            self.stop_closing();
        }
        // The preview of a save came from the grid, and the keys go back there.
        let to_grid = matches!(
            self.asking,
            Some(
                Ask::Save { .. }
                    | Ask::SaveDocuments { .. }
                    | Ask::Reconnect {
                        then: Reconnect::Save,
                        ..
                    }
            )
        );
        let kept = match &self.asking {
            Some(Ask::Unsaved { tab, .. }) => Some(*tab),
            _ if to_grid => self.after_save.take().map(|(tab, _)| tab),
            _ => None,
        };
        if let Some(tab) = kept {
            self.keep_documents(tab, cx);
        }
        // Closing the question in any way but Run Anyway is Cancel.
        if let Some(Ask::Dangerous(id)) = &self.asking
            && let Some(tab) = self.tab(*id, cx)
        {
            tab.update(cx, |tab, cx| tab.answer(false, false, window, cx));
        }
        self.connection_dialog = None;
        self.settings_dialog = None;
        self.export_dialog = None;
        self.tables_dialog = None;
        self.tables_shown = None;
        self.copy_dialog = None;
        self.copy_shown = None;
        // A running import is cancelled by its own button only.
        if self
            .import_dialog
            .as_ref()
            .is_none_or(|(dialog, _)| !dialog.read(cx).is_running())
        {
            self.import_dialog = None;
        }
        self.deleting = None;
        self.deleting_folder = None;
        self.move_dialog = None;
        self.link_dialog = None;
        self.link_waiting = None;
        self.bulk_dialog = None;
        self.index_dialog = None;
        self.drop_index_dialog = None;
        self.new_collection_dialog = None;
        self.drop_collection_dialog = None;
        self.index_waiting = None;
        self.about = None;
        self.asking = None;
        self.history_dialog = None;
        let select = self.active_connection(cx);
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.reload(select, cx));
        if to_grid {
            self.focus_grid(window, cx);
        } else {
            self.focus_editor(window, cx);
        }
        cx.notify();
        self.ask_next_change(window, cx);
        self.ask_next_confirm(window, cx);
    }

    /// Import CSV… of a table: macOS asks for the file, then the dialog opens on it.
    fn open_import(&mut self, target: ImportTarget, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() || target.saved.config.read_only {
            return;
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let start = self.import_dir.clone().or_else(|| {
            home.as_ref()
                .map(|home| home.join("Downloads"))
                .filter(|downloads| downloads.is_dir())
                .or(home)
        });
        let chosen = crate::file_panel::choose_file(start, import_dialog::EXTENSIONS, cx);
        self.import_work = Some(cx.spawn_in(window, async move |this, cx| {
            let chosen = chosen.await;
            let Some(path) = chosen else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.dialog_open() {
                    return;
                }
                this.import_dir = path.parent().map(Path::to_path_buf);
                this.picker = None;
                let dialog = cx.new(|cx| ImportDialog::new(target, path, window, cx));
                let subscription =
                    cx.subscribe_in(&dialog, window, |this, _, event, window, cx| match event {
                        ImportEvent::Closed => {
                            this.import_dialog = None;
                            this.close_dialogs(window, cx);
                        }
                        ImportEvent::SelectRows(saved, sql) => {
                            let (saved, sql) = ((**saved).clone(), sql.clone());
                            this.import_dialog = None;
                            this.close_dialogs(window, cx);
                            this.select_rows(saved, &sql, window, cx);
                        }
                    });
                this.import_dialog = Some((dialog, subscription));
                cx.notify();
            });
        }));
    }

    fn ask_delete(&mut self, saved: SavedConnection, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        self.deleting = Some(saved);
        window.focus(&self.enter_focus, cx);
        cx.notify();
    }

    /// About querydo of the app menu.
    fn open_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        self.picker = None;
        self.about = Some(about::licenses_file());
        window.focus(&self.enter_focus, cx);
        cx.notify();
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(saved) = self.deleting.take() else {
            return;
        };
        let Some(store) = cx.try_global::<Connections>().map(|c| c.0.clone()) else {
            return;
        };
        let name = saved.name.clone();
        let id = saved.id;
        let removal = cx
            .background_executor()
            .spawn(async move { store.remove(&saved.name, Prompt::Allowed) });
        self.status_work = Some(cx.spawn_in(window, async move |this, cx| {
            let removed = removal.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.status = match removed {
                    Ok(removal) => {
                        this.deleted.insert(id, name.clone());
                        this.connection_gone(id, Stale::Deleted, cx);
                        CanvasFiles::forget(id, cx);
                        if this.index.forget(id) {
                            this.save_index(cx);
                        }
                        removal.secret_left.map(|error| {
                            tracing::warn!(
                                "the password of {} stays in the keychain: {error}",
                                removal.removed.id
                            );
                            (
                                Tone::Err,
                                crate::system::on_linux(
                                    t!("delete.password_left", name = name, reason = error),
                                    t!("delete.password_left_linux", name = name, reason = error),
                                )
                                .into(),
                            )
                        })
                    }
                    Err(error) => Some((
                        Tone::Err,
                        t!("delete.failed", name = name, reason = error).into(),
                    )),
                };
                this.close_dialogs(window, cx);
            });
        }));
        self.close_dialogs(window, cx);
    }

    /// The result goes to the status bar.
    fn test_connection(
        &mut self,
        saved: SavedConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = saved.id;
        let name = saved.name.clone();
        let config = saved.config.clone();
        let attempt = connect::try_connection(config, Credentials::saved(&saved), cx);
        self.failed_test = None;
        self.status = Some((Tone::Info, t!("status.testing", name = name).into()));
        cx.notify();
        self.status_work = Some(cx.spawn_in(window, async move |this, cx| {
            let status: (Tone, SharedString) = match attempt.await {
                Ok(connected) => {
                    let message = match connected.warning {
                        Some(warning) => format!("{} {warning}", connected.message),
                        None => connected.message.to_string(),
                    };
                    let text = t!("status.tested", name = name, message = message);
                    (Tone::Ok, text.into())
                }
                Err(failure) => (
                    Tone::Err,
                    t!(
                        "status.tested",
                        name = name,
                        message = t!("connection.not_connected", reason = failure.reason)
                    )
                    .into(),
                ),
            };
            let _ = this.update(cx, |this, cx| {
                if status.0 == Tone::Err {
                    this.failed_test = Some(FailedTest {
                        connection: id,
                        text: status.1.clone(),
                        was_open: this.sidebar.read(cx).is_connected(id, cx),
                    });
                }
                this.status = Some(status);
                cx.notify();
            });
        }));
    }

    fn follow_failed_test(&mut self, cx: &mut Context<Self>) {
        let sidebar = self.sidebar.read(cx);
        if let Some(failed) = &self.failed_test
            && !failed.was_open
            && sidebar.is_connected(failed.connection, cx)
        {
            self.forget_failed_test(failed.connection);
        }
    }

    fn forget_failed_test(&mut self, connection: ConnectionId) {
        if let Some(failed) = self
            .failed_test
            .take_if(|failed| failed.connection == connection)
            && self
                .status
                .as_ref()
                .is_some_and(|(_, text)| *text == failed.text)
        {
            self.status = None;
        }
    }

    /// The saved connection was edited or deleted: sessions and the metadata connection close,
    /// its branch of the tree closes, and the Properties of its table tabs say so.
    fn connection_gone(&mut self, id: ConnectionId, stale: Stale, cx: &mut Context<Self>) {
        self.forget_failed_test(id);
        for open in &self.tabs {
            match &open.view {
                TabView::Query(tab) if tab.read(cx).connection() == Some(id) => {
                    match (stale, self.deleted.get(&id)) {
                        (Stale::Deleted, Some(name)) => {
                            tab.update(cx, |tab, cx| tab.connection_deleted(name, cx))
                        }
                        _ => tab.update(cx, |tab, cx| tab.drop_session(cx)),
                    }
                    tab.update(cx, |tab, cx| tab.table_connection_gone(stale, cx));
                }
                TabView::Collection(view) if view.read(cx).connection() == id => {
                    view.update(cx, |view, cx| match stale {
                        Stale::Deleted => view.connection_deleted(cx),
                        _ => view.drop_points(cx),
                    })
                }
                TabView::Documents(view) if view.read(cx).connection() == id => {
                    view.update(cx, |view, cx| match stale {
                        Stale::Deleted => view.connection_deleted(cx),
                        _ => view.drop_documents(cx),
                    })
                }
                TabView::Query(_) | TabView::Collection(_) | TabView::Documents(_) => {}
            }
        }
        Catalogs::forget(id, cx);
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.forget(id, cx));
    }

    /// The sidebar marks the connections a tab holds a session of, and knows the collections that a
    /// tab is writing to.
    fn sync_connected(&mut self, cx: &mut Context<Self>) {
        let mut users: HashMap<ConnectionId, Vec<SharedString>> = HashMap::new();
        for tab in self.tabs.iter().filter_map(OpenTab::query) {
            let tab = tab.read(cx);
            if let (Some(id), SessionView::Connected(_)) = (tab.connection(), tab.session_view()) {
                users.entry(id).or_default().push(tab.title());
            }
        }
        for view in self.tabs.iter().filter_map(OpenTab::collection) {
            let view = view.read(cx);
            if view.is_connected() {
                let titles = users.entry(view.connection()).or_default();
                titles.push(view.title());
            }
        }
        let mut writing = HashSet::new();
        for view in self.tabs.iter().filter_map(OpenTab::documents) {
            let view = view.read(cx);
            if view.is_connected() {
                let titles = users.entry(view.connection()).or_default();
                titles.push(view.name().collection.into());
            }
            if view.is_writing() || view.changing().is_some() {
                writing.insert((view.connection(), view.name()));
            }
        }
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_users(users, cx);
            sidebar.set_writing(writing, cx);
        });
    }

    /// The tables of the connection whose canvas is in front can be dragged to it.
    fn sync_canvas(&mut self, cx: &mut Context<Self>) {
        let canvas = self.active_table(cx).and_then(|tab| {
            let tab = tab.read(cx);
            tab.visual()
                .filter(|_| tab.on_visual())?
                .read(cx)
                .takes_tables_of()
        });
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.set_canvas(canvas, cx));
    }

    /// Tabs on `connection` with a statement running on their session or a transaction open: what
    /// Disconnect asks about. A session still opening is given up without asking.
    fn busy_tabs(&self, connection: ConnectionId, cx: &App) -> Vec<TabId> {
        self.tabs
            .iter()
            .filter_map(OpenTab::query)
            .map(|tab| tab.read(cx))
            .filter(|tab| tab.connection() == Some(connection))
            .filter(|tab| {
                let ready = matches!(tab.session_view(), SessionView::Connected(_));
                (ready && tab.is_running()) || tab.open_transaction().is_some()
            })
            .map(|tab| tab.id())
            .collect()
    }

    /// Disconnect of the sidebar: with nothing running and no transaction open it disconnects; one
    /// tab's transaction asks like closing that tab; more, or a statement running, list the tabs.
    fn ask_disconnect(
        &mut self,
        connection: ConnectionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        let busy = self.busy_tabs(connection, cx);
        match busy.as_slice() {
            [] => self.disconnect(connection, window, cx),
            [id] if self
                .tab(*id, cx)
                .is_some_and(|tab| !tab.read(cx).is_running()) =>
            {
                let id = *id;
                if let Some(ix) = self.position(id, cx) {
                    self.activate(ix, window, cx);
                }
                let then = AfterEnd::Disconnect(connection);
                self.ask(Ask::Transaction { tab: id, then }, window, cx);
            }
            _ => self.ask(Ask::Disconnect(connection), window, cx),
        }
    }

    /// The sessions of the connection's tabs close, and its metadata connection with the tree's
    /// branch; the next Run or Save asks first.
    fn disconnect(
        &mut self,
        connection: ConnectionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self
            .sidebar
            .read(cx)
            .connection(connection)
            .map(|saved| saved.name.clone())
            .unwrap_or_default();
        for tab in self.tabs.iter().filter_map(OpenTab::query) {
            if tab.read(cx).connection() == Some(connection) {
                tab.update(cx, |tab, cx| tab.disconnected(&name, cx));
            }
        }
        Catalogs::forget(connection, cx);
        for tab in self.tabs.iter().filter_map(OpenTab::query) {
            if tab.read(cx).connection() == Some(connection) {
                tab.update(cx, |tab, cx| tab.table_disconnected(window, cx));
            }
        }
        for view in self.tabs.iter().filter_map(OpenTab::collection) {
            if view.read(cx).connection() == connection {
                view.update(cx, |view, cx| view.drop_points(cx));
            }
        }
        for view in self.tabs.iter().filter_map(OpenTab::documents) {
            if view.read(cx).connection() == connection {
                view.update(cx, |view, cx| view.drop_documents(cx));
            }
        }
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.forget(connection, cx));
        self.disconnected.insert(connection);
        self.sync_connected(cx);
        cx.notify();
    }

    /// Disconnect of the question that lists the tabs.
    fn disconnect_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Ask::Disconnect(connection)) = self.asking.take() {
            self.close_dialogs(window, cx);
            self.disconnect(connection, window, cx);
        }
    }

    /// A connection met an SSH server not seen before. Another connection waiting on the same key
    /// gets the same answer.
    fn ask_trust(&mut self, request: TrustRequest, window: &mut Window, cx: &mut Context<Self>) {
        let TrustRequest { key, reply } = request;
        if let Some(trusting) = &mut self.trusting {
            if *trusting.dialog.read(cx).key() == key {
                trusting.replies.push(reply);
            } else if let Some((_, replies)) = self
                .trust_queue
                .iter_mut()
                .find(|(queued, _)| *queued == key)
            {
                replies.push(reply);
            } else {
                self.trust_queue.push((key, vec![reply]));
            }
            return;
        }
        let before = window.focused(cx);
        self.show_trust(key, vec![reply], before, window, cx);
    }

    fn show_trust(
        &mut self,
        key: UnknownKey,
        replies: Vec<oneshot::Sender<bool>>,
        before: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker = None;
        let dialog = cx.new(|cx| HostKeyDialog::new(key, window, cx));
        let subscription = cx.subscribe_in(&dialog, window, |this, _, event, window, cx| {
            let HostKeyEvent::Answered(trust) = event;
            this.answer_trust(*trust, window, cx);
        });
        self.trusting = Some(Trusting {
            dialog,
            replies,
            before,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn answer_trust(&mut self, trust: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(trusting) = self.trusting.take() else {
            return;
        };
        for reply in trusting.replies {
            let _ = reply.send(trust);
        }
        if !self.trust_queue.is_empty() {
            let (key, replies) = self.trust_queue.remove(0);
            self.show_trust(key, replies, trusting.before, window, cx);
            return;
        }
        match trusting.before {
            Some(before) => window.focus(&before, cx),
            None if !self.dialog_open() => self.focus_editor(window, cx),
            None => {}
        }
        cx.notify();
    }

    fn ask(&mut self, ask: Ask, window: &mut Window, cx: &mut Context<Self>) {
        self.picker = None;
        self.asking = Some(ask);
        window.focus(&self.enter_focus, cx);
        cx.notify();
    }

    fn tab(&self, id: TabId, cx: &App) -> Option<Entity<QueryTab>> {
        self.tabs
            .iter()
            .filter_map(OpenTab::query)
            .find(|tab| tab.read(cx).id() == id)
            .cloned()
    }

    fn select_tab(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() || self.tabs.is_empty() {
            return;
        }
        let len = self.tabs.len() as isize;
        let ix = (self.active as isize + step).rem_euclid(len) as usize;
        self.activate(ix, window, cx);
    }

    fn go_to_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dialog_open() && ix < self.tabs.len() {
            self.activate(ix, window, cx);
        }
    }

    /// Asks first for a draft with text or a file with unsaved changes. The open transaction first,
    /// then the text.
    fn ask_close(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() || ix >= self.tabs.len() {
            return;
        }
        if self.ask_stop_bulk(ix, window, cx) {
            return;
        }
        // Cells not saved come first.
        if let Some(tab) = self.tabs[ix].query().cloned()
            && tab.read(cx).has_edits(cx)
        {
            self.activate(ix, window, cx);
            if self.ask_unsaved(&tab, Pending::Close, window, cx) {
                return;
            }
        }
        if let Some(view) = self.tabs[ix].documents().cloned() {
            // It closes once the save has ended, if nothing is left to save.
            if view.read(cx).is_writing() {
                self.after_save = Some((view.read(cx).id(), Pending::Close));
                return;
            }
            if view.read(cx).has_edits(cx) {
                self.activate(ix, window, cx);
                if self.ask_unsaved_documents(&view, Pending::Close, window, cx) {
                    return;
                }
            }
        }
        let id = self.tabs[ix].id(cx);
        let open = self.tabs[ix]
            .query()
            .is_some_and(|tab| tab.read(cx).open_transaction().is_some());
        if open {
            self.activate(ix, window, cx);
            let then = AfterEnd::Close;
            self.ask(Ask::Transaction { tab: id, then }, window, cx);
        } else {
            self.ask_close_text(ix, window, cx);
        }
    }

    fn ask_close_text(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() || ix >= self.tabs.len() {
            return;
        }
        let id = self.tabs[ix].id(cx);
        let asks = self.tabs[ix].query().is_some_and(|tab| {
            let tab = tab.read(cx);
            match tab.draft_title() {
                Some(_) => !tab.is_empty(cx),
                None => tab.unsaved(),
            }
        });
        if asks {
            self.activate(ix, window, cx);
            self.ask(Ask::Close(id), window, cx);
        } else {
            self.close_tab(id, window, cx);
        }
    }

    fn close_tab(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.position(id, cx) else {
            return;
        };
        let next = tab_groups::after_close(&self.keys(cx), self.active, ix);
        // Close Group goes on with its next tab once this one is closed.
        let going_on = self.closing_now.take_if(|now| *now == id).is_some();
        let open = self.tabs.remove(ix);
        if let Some(view) = open.documents() {
            let view = view.read(cx);
            self.tell_goes_on(&view.name(), view.index_runs(), cx);
        }
        match &open.view {
            TabView::Query(tab) => tab.update(cx, |tab, cx| tab.close(cx)),
            TabView::Collection(view) => view.update(cx, |view, cx| {
                view.stop_export();
                view.drop_points(cx)
            }),
            TabView::Documents(view) => view.update(cx, |view, cx| {
                view.stop_export();
                view.stop_bulk();
                view.drop_documents(cx)
            }),
        }
        self.sync_connected(cx);
        match next {
            Some(next) => self.activate(next, window, cx),
            None => {
                self.active = 0;
                self.new_draft(None, window, cx);
            }
        }
        if going_on {
            cx.defer_in(window, |this, window, cx| this.close_next(window, cx));
        }
    }

    /// Close Group, Close Other Groups: each tab closes as its × would, asking first where × asks;
    /// Cancel there keeps the tabs not closed yet.
    fn close_tabs(&mut self, ids: Vec<TabId>, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        self.closing = ids;
        self.close_next(window, cx);
    }

    /// The tab being closed stays: Close Group leaves the rest open.
    fn stop_closing(&mut self) {
        self.closing.clear();
        self.closing_now = None;
    }

    fn close_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.closing_now = None;
        if self.dialog_open() {
            self.stop_closing();
            return;
        }
        while !self.closing.is_empty() {
            let id = self.closing.remove(0);
            if let Some(ix) = self.position(id, cx) {
                self.closing_now = Some(id);
                self.ask_close(ix, window, cx);
                return;
            }
        }
    }

    fn open_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        self.file_work = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            for path in paths {
                let open = this
                    .update_in(cx, |this, window, cx| {
                        let ix = this.tabs.iter().position(|open| {
                            open.query()
                                .is_some_and(|tab| tab.read(cx).path() == Some(path.as_path()))
                        });
                        ix.map(|ix| this.activate(ix, window, cx)).is_some()
                    })
                    .unwrap_or(true);
                if open {
                    continue;
                }
                let read = cx
                    .background_executor()
                    .spawn({
                        let path = path.clone();
                        async move { sql_file::read(&path) }
                    })
                    .await;
                let stop = this
                    .update_in(cx, |this, window, cx| match read {
                        Ok(file) => {
                            let mut record = Tab::new(
                                TabId::new(),
                                TabKind::File {
                                    path,
                                    unsaved: false,
                                    seen: Some(file.stamp),
                                },
                            );
                            record.connection = this
                                .active_connection(cx)
                                .filter(|id| this.sidebar.read(cx).takes_sql(*id));
                            let ix = this.push_tab(record, &file.text, file.bom, None, window, cx);
                            this.activate(ix, window, cx);
                            false
                        }
                        Err(ReadError::NotUtf8) => {
                            this.ask(Ask::NotUtf8(path), window, cx);
                            true
                        }
                        Err(ReadError::Io(error)) => {
                            this.status = Some((
                                Tone::Err,
                                t!(
                                    "status.open_failed",
                                    name = tab::file_name(&path),
                                    reason = connect::reason(error.to_string())
                                )
                                .into(),
                            ));
                            cx.notify();
                            true
                        }
                    })
                    .unwrap_or(true);
                if stop {
                    break;
                }
            }
        }));
    }

    /// Cmd+S: a query is written now; a draft goes to Save As; a file changed on disk asks first.
    fn save(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_text(cx).cloned() else {
            return;
        };
        if tab.read(cx).query().is_some() {
            tab.update(cx, |tab, cx| tab.save_query(cx));
            return;
        }
        let Some(path) = tab.read(cx).path().map(Path::to_path_buf) else {
            self.save_as(close, window, cx);
            return;
        };
        let id = tab.read(cx).id();
        let seen = tab.read(cx).seen();
        let stamp = cx.background_executor().spawn({
            let path = path.clone();
            async move { sql_file::stamp(&path) }
        });
        self.file_work = Some(cx.spawn_in(window, async move |this, cx| {
            let stamp = stamp.await;
            let _ = this.update_in(cx, |this, window, cx| match stamp {
                Ok(Some(stamp)) if Some(stamp) != seen => this.ask(
                    Ask::Changed {
                        tab: id,
                        stamp,
                        saving: true,
                    },
                    window,
                    cx,
                ),
                Ok(None) => this.save_as(close, window, cx),
                _ => this.write_file(id, path, close, window, cx),
            });
        }));
    }

    /// Save As…; of a query, Save to File….
    fn save_as(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_text(cx).cloned() else {
            return;
        };
        if tab.read(cx).query().is_some() {
            let (name, text) = (tab.read(cx).title().to_string(), tab.read(cx).text(cx));
            self.save_copy(name, text, window, cx);
            return;
        }
        let id = tab.read(cx).id();
        let (dir, name) = match tab.read(cx).path() {
            Some(path) => (path.parent().map(Path::to_path_buf), tab::file_name(path)),
            None => (None, format!("{}.sql", tab.read(cx).title())),
        };
        let dir = dir
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("/"));
        let chosen = cx.prompt_for_new_path(&dir, Some(&name));
        self.file_work = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = chosen.await else {
                if close {
                    let _ = this.update(cx, |this, _| this.stop_closing());
                }
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.write_file(id, path, close, window, cx)
            });
        }));
    }

    fn write_file(
        &mut self,
        id: TabId,
        path: PathBuf,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tab(id, cx) else {
            return;
        };
        let text = tab.read(cx).text(cx);
        let bom = tab.read(cx).bom();
        let written = cx.background_executor().spawn({
            let path = path.clone();
            async move { sql_file::write(&path, &text, bom) }
        });
        self.file_work = Some(cx.spawn_in(window, async move |this, cx| {
            let written = written.await;
            let _ = this.update_in(cx, |this, window, cx| match written {
                Ok(stamp) => {
                    tab.update(cx, |tab, cx| tab.saved_as(path, stamp, bom, cx));
                    if close {
                        this.close_tab(id, window, cx);
                    }
                }
                Err(error) => {
                    if close {
                        this.stop_closing();
                    }
                    this.status = Some((
                        Tone::Err,
                        t!(
                            "status.save_failed",
                            name = tab::file_name(&path),
                            reason = connect::reason(error.to_string())
                        )
                        .into(),
                    ));
                    cx.notify();
                }
            });
        }));
    }

    /// When the window comes to the front: files changed elsewhere ask; a file gone keeps its text
    /// in the tab, to save somewhere else.
    fn check_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let files: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|open| {
                let tab = open.query()?.read(cx);
                Some((tab.id(), tab.path()?.to_path_buf(), tab.seen()))
            })
            .collect();
        if files.is_empty() {
            return;
        }
        let stamps = cx.background_executor().spawn(async move {
            files
                .into_iter()
                .map(|(id, path, seen)| (id, seen, sql_file::stamp(&path)))
                .collect::<Vec<_>>()
        });
        self.file_work = Some(cx.spawn_in(window, async move |this, cx| {
            let stamps = stamps.await;
            let _ = this.update_in(cx, |this, window, cx| {
                for (id, seen, stamp) in stamps {
                    let Some(tab) = this.tab(id, cx) else {
                        continue;
                    };
                    match stamp {
                        Ok(None) if seen.is_some() => {
                            tab.update(cx, |tab, cx| tab.keep_mine(None, cx));
                        }
                        Ok(Some(stamp))
                            if Some(stamp) != seen
                                && !this.changed.iter().any(|(tab, _)| *tab == id) =>
                        {
                            this.changed.push((id, stamp));
                        }
                        _ => {}
                    }
                }
                this.ask_next_change(window, cx);
            });
        }));
    }

    fn ask_next_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while !self.dialog_open() && !self.confirms.is_empty() {
            let id = self.confirms.remove(0);
            let asks = self
                .tab(id, cx)
                .is_some_and(|tab| tab.read(cx).confirming().is_some());
            if let (true, Some(ix)) = (asks, self.position(id, cx)) {
                self.activate(ix, window, cx);
                self.ask(Ask::Dangerous(id), window, cx);
            }
        }
    }

    /// Run Anyway, or Go to Line, which answers Cancel.
    fn answer_dangerous(&mut self, run: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Ask::Dangerous(id)) = self.asking.take() {
            if let Some(tab) = self.tab(id, cx) {
                tab.update(cx, |tab, cx| tab.answer(run, !run, window, cx));
            }
            self.close_dialogs(window, cx);
        }
    }

    fn ask_next_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() || self.changed.is_empty() {
            return;
        }
        let (tab, stamp) = self.changed.remove(0);
        if let Some(ix) = self.position(tab, cx) {
            self.activate(ix, window, cx);
            self.ask(
                Ask::Changed {
                    tab,
                    stamp,
                    saving: false,
                },
                window,
                cx,
            );
        }
    }

    /// Keep Mine: the app's text stays; with `saving`, the save goes on and writes over.
    fn keep_mine(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ask::Changed { tab, stamp, saving }) = self.asking.take() else {
            return;
        };
        if let Some(entity) = self.tab(tab, cx) {
            entity.update(cx, |entity, cx| entity.keep_mine(Some(stamp), cx));
            if saving && let Some(path) = entity.read(cx).path().map(Path::to_path_buf) {
                self.write_file(tab, path, false, window, cx);
            }
        }
        self.close_dialogs(window, cx);
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ask::Changed { tab, .. }) = self.asking.take() else {
            return;
        };
        self.close_dialogs(window, cx);
        let Some(entity) = self.tab(tab, cx) else {
            return;
        };
        let Some(path) = entity.read(cx).path().map(Path::to_path_buf) else {
            return;
        };
        let read = cx
            .background_executor()
            .spawn(async move { sql_file::read(&path).map(|file| (path, file)) });
        self.file_work = Some(cx.spawn_in(window, async move |this, cx| {
            let read = read.await;
            let _ = this.update_in(cx, |this, window, cx| match read {
                Ok((_, file)) => entity.update(cx, |tab, cx| {
                    tab.reload(file.text, file.bom, file.stamp, window, cx)
                }),
                Err(ReadError::NotUtf8) => {
                    if let Some(path) = entity.read(cx).path().map(Path::to_path_buf) {
                        this.ask(Ask::NotUtf8(path), window, cx);
                    }
                }
                Err(ReadError::Io(error)) => {
                    this.status = Some((
                        Tone::Err,
                        t!(
                            "status.open_failed",
                            name = entity.read(cx).title(),
                            reason = connect::reason(error.to_string())
                        )
                        .into(),
                    ));
                    cx.notify();
                }
            });
        }));
    }

    /// The main button of the dialog asking now: Enter.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.asking {
            Some(Ask::Close(id)) => {
                let id = *id;
                self.asking = None;
                self.close_dialogs(window, cx);
                if let Some(ix) = self.position(id, cx) {
                    self.activate(ix, window, cx);
                    self.save(true, window, cx);
                }
            }
            Some(Ask::Changed { .. }) => self.reload(window, cx),
            // Enter is Cancel: running takes a click, so does ending a transaction.
            Some(Ask::Transaction { .. } | Ask::Quit | Ask::Disconnect(_)) => {
                self.cancel_question(window, cx)
            }
            // Deleting takes a click, as for a connection.
            Some(Ask::DeleteQuery(_) | Ask::Replace(_) | Ask::StopBulk(_)) => {
                self.close_dialogs(window, cx)
            }
            Some(Ask::Reconnect { .. }) => self.reconnect(window, cx),
            // The user pressed Save and is reading the statements.
            Some(Ask::Save { .. }) => self.run_save(window, cx),
            Some(Ask::SaveDocuments { .. }) => self.confirm_documents_save(window, cx),
            Some(Ask::Unsaved { .. }) => self.review_unsaved(window, cx),
            Some(Ask::NotUtf8(_) | Ask::Dangerous(_)) | None => self.close_dialogs(window, cx),
        }
    }

    /// Delete Query, Discard Changes.
    fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Ask::Close(id)) = self.asking.take() {
            self.close_dialogs(window, cx);
            self.close_tab(id, window, cx);
        }
    }

    fn delete_dialog(&self, saved: &SavedConnection, cx: &mut Context<Self>) -> AnyElement {
        dialog::panel("delete-dialog", 440., cx)
            .key_context(dialog::CONTEXT)
            .track_focus(&self.dialog_focus)
            // Enter is Cancel here: deleting takes a click.
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.close_dialogs(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.close_dialogs(window, cx)))
            .test_support()
            .child(dialog::heading().child(t!("delete.title", name = saved.name)))
            .child(dialog::rich_explanation(
                "delete-explanation",
                &self.delete_explanation(saved, cx),
                cx,
            ))
            .child(dialog::body())
            .child(
                dialog::footer(cx)
                    .child(div().flex_1())
                    .child(
                        ui::button::button(
                            "confirm-delete",
                            None,
                            t!("delete.confirm"),
                            Look::Danger,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx))),
                    )
                    .child(
                        ui::button::button("cancel", None, t!("dialog.cancel"), Look::Primary, cx)
                            .track_focus(&self.enter_focus)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_dialogs(window, cx)),
                            ),
                    ),
            )
            .focus_trap("delete-dialog", &self.dialog_focus)
            .into_any_element()
    }

    /// What moves where, a line for each folder that gets a number, Delete Folder red, Cancel the
    /// button of `Enter`.
    fn delete_folder_dialog(
        &self,
        question: &FolderQuestion,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let renamed: Vec<AnyElement> = question
            .renamed
            .iter()
            .map(|line| {
                ui::message::plain("delete-folder-renamed", Tone::Info, line.clone().into(), cx)
            })
            .collect();
        dialog::panel("delete-folder-dialog", 440., cx)
            .key_context(dialog::CONTEXT)
            .track_focus(&self.dialog_focus)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.close_dialogs(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.close_dialogs(window, cx)))
            .test_support()
            .child(dialog::heading().child({
                let title: SharedString = t!("delete_folder.title", name = question.name).into();
                div()
                    .id("delete-folder-title")
                    .test_support()
                    .aria_label(title.clone())
                    .child(title)
            }))
            .child(
                dialog::explanation(question.explanation.clone(), cx)
                    .id("delete-folder-explanation")
                    .test_support()
                    .aria_label(SharedString::from(question.explanation.clone())),
            )
            .child(dialog::body().child(v_flex().gap(px(8.)).children(renamed)))
            .child(
                dialog::footer(cx)
                    .child(div().flex_1())
                    .child(
                        ui::button::button(
                            "confirm-delete-folder",
                            None,
                            t!("delete_folder.confirm"),
                            Look::Danger,
                            cx,
                        )
                        .on_click(
                            cx.listener(|this, _, window, cx| this.delete_folder(window, cx)),
                        ),
                    )
                    .child(
                        ui::button::button("cancel", None, t!("dialog.cancel"), Look::Primary, cx)
                            .track_focus(&self.enter_focus)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_dialogs(window, cx)),
                            ),
                    ),
            )
            .focus_trap("delete-folder-dialog", &self.dialog_focus)
            .into_any_element()
    }

    /// What deleting a connection removes, and its queries that move to No Connection.
    fn delete_explanation(&self, saved: &SavedConnection, cx: &App) -> String {
        let explanation = t!("delete.explanation");
        let count = workspace::queries_of(cx).map_or(0, |store| store.count_for(saved.id));
        match count {
            0 => explanation.into_owned(),
            1 => format!("{explanation} {}", t!("delete.queries_one")),
            count => format!("{explanation} {}", t!("delete.queries", count = count)),
        }
    }

    /// Delete red, Cancel the button of `Enter`.
    fn delete_query_dialog(&self, id: QueryId, cx: &mut Context<Self>) -> AnyElement {
        let saved = workspace::queries_of(cx).and_then(|store| store.get(id));
        let (name, connection, changed) = saved
            .map(|saved| {
                (
                    saved.name,
                    saved.connection,
                    queries::full_time(saved.modified, chrono::Local::now()),
                )
            })
            .unwrap_or_default();
        let place = self.queries_place(connection, cx);
        dialog::panel("delete-query-dialog", 440., cx)
            .key_context(dialog::CONTEXT)
            .track_focus(&self.dialog_focus)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.close_dialogs(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.close_dialogs(window, cx)))
            .test_support()
            .child(dialog::heading().child(t!("delete_query.title", name = name)))
            .child(dialog::explanation(t!("delete_query.explanation"), cx))
            .child(dialog::body().child(dialog::facts(
                "delete-query-facts",
                vec![
                    (t!("delete_query.connection").into(), place.into()),
                    (t!("delete_query.changed").into(), changed.into()),
                ],
                cx,
            )))
            .child(
                dialog::footer(cx)
                    .child(div().flex_1())
                    .child(
                        ui::button::button(
                            "confirm-delete-query",
                            None,
                            t!("delete.confirm"),
                            Look::Danger,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.delete_query(window, cx))),
                    )
                    .child(
                        ui::button::button("cancel", None, t!("dialog.cancel"), Look::Primary, cx)
                            .track_focus(&self.enter_focus)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_dialogs(window, cx)),
                            ),
                    ),
            )
            .focus_trap("delete-query-dialog", &self.dialog_focus)
            .into_any_element()
    }

    /// No heading of its own; `Enter` is OK. Third-Party Licenses opens the notices in the default
    /// browser, and is off outside the packaged app.
    fn about_dialog(&self, licenses: Option<PathBuf>, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let line = |id: &'static str, text: String| {
            div()
                .id(id)
                .test_support()
                .aria_label(text.clone())
                .text_color(color(tokens.fg2))
                .child(text)
        };
        let available = licenses.is_some();
        let open = ui::button::off(
            ui::button::button(
                "about-licenses",
                None,
                t!("about.licenses"),
                Look::Plain,
                cx,
            )
            .on_click(cx.listener(move |_, _, _, cx| {
                if let Some(file) = &licenses {
                    cx.open_with_system(file);
                }
            })),
            !available,
        );
        let open = div()
            .id("about-licenses-tip")
            .test_support()
            .when(!available, |this| {
                this.tooltip(Tooltip::new("about-licenses-off", t!("about.licenses_off")).build())
            })
            .child(open);
        dialog::panel("about-dialog", 380., cx)
            .key_context(dialog::CONTEXT)
            .track_focus(&self.dialog_focus)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.close_dialogs(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.close_dialogs(window, cx)))
            .test_support()
            .child(
                v_flex()
                    .items_center()
                    .gap(px(4.))
                    .pt(px(24.))
                    .px(px(20.))
                    .pb(px(18.))
                    .child(
                        div()
                            .id("about-icon")
                            .test_support()
                            .size(px(64.))
                            .mb(px(8.))
                            .child(img(about::icon()).size_full()),
                    )
                    .child(
                        div()
                            .text_size(px(TEXT_TITLE))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("querydo"),
                    )
                    .child(line("about-version", about::version_line()))
                    .child(line("about-built", about::built_line())),
            )
            .child(
                dialog::footer(cx).child(open).child(div().flex_1()).child(
                    ui::button::button("about-ok", None, t!("about.ok"), Look::Primary, cx)
                        .track_focus(&self.enter_focus)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.close_dialogs(window, cx)),
                        ),
                ),
            )
            .focus_trap("about-dialog", &self.dialog_focus)
            .into_any_element()
    }

    /// The questions about a draft and a file: before closing, changed on disk, not UTF-8.
    fn ask_dialog(&self, ask: &Ask, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let cancel = |cx: &mut Context<Self>| {
            ui::button::button("cancel", None, t!("dialog.cancel"), Look::Plain, cx)
                .on_click(cx.listener(|this, _, window, cx| this.close_dialogs(window, cx)))
        };
        let (id, heading, explanation, body, footer) = match ask {
            Ask::Close(tab) => {
                let entity = self.tab(*tab, cx);
                let (title, draft, preview) = entity
                    .map(|entity| {
                        let tab = entity.read(cx);
                        (
                            tab.title(),
                            tab.draft_title().is_some(),
                            preview(&tab.text(cx)),
                        )
                    })
                    .unwrap_or_default();
                let explanation: SharedString = if draft {
                    t!("close.draft").into()
                } else {
                    t!("close.file", name = title).into()
                };
                let (left, main) = if draft {
                    (t!("close.delete"), t!("close.save_as"))
                } else {
                    (t!("close.discard"), t!("close.save"))
                };
                (
                    "close-dialog",
                    dialog::heading().child(t!("close.title", name = title)),
                    explanation,
                    draft.then(|| dialog::code("close-preview", preview, cx)),
                    dialog::footer(cx)
                        .child(
                            ui::button::button("discard", None, left, Look::Plain, cx).on_click(
                                cx.listener(|this, _, window, cx| this.discard(window, cx)),
                            ),
                        )
                        .child(div().flex_1())
                        .child(cancel(cx))
                        .child(
                            ui::button::button("save", None, main, Look::Primary, cx)
                                .track_focus(&self.enter_focus)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.confirm(window, cx)),
                                ),
                        ),
                )
            }
            Ask::StopBulk(tab) => {
                let (title, explanation, run, footer) = self.stop_bulk_dialog(*tab, cx);
                let heading = dialog::heading()
                    .child(title.clone())
                    .id("stop-bulk-title")
                    .test_support()
                    .aria_label(title);
                let heading = div().child(heading);
                ("stop-bulk-dialog", heading, explanation, Some(run), footer)
            }
            Ask::Changed { tab, .. } => {
                let (title, unsaved) = self
                    .tab(*tab, cx)
                    .map(|entity| (entity.read(cx).title(), entity.read(cx).unsaved()))
                    .unwrap_or_default();
                let mut explanation = t!("changed.explanation").to_string();
                if unsaved {
                    explanation = format!("{explanation} {}", t!("changed.discards"));
                }
                (
                    "changed-dialog",
                    dialog::heading().child(t!("changed.title", name = title)),
                    explanation.into(),
                    None,
                    dialog::footer(cx)
                        .child(div().flex_1())
                        .child(
                            ui::button::button("keep", None, t!("changed.keep"), Look::Plain, cx)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.keep_mine(window, cx)),
                                ),
                        )
                        .child(
                            ui::button::button(
                                "reload",
                                None,
                                t!("changed.reload"),
                                Look::Primary,
                                cx,
                            )
                            .track_focus(&self.enter_focus)
                            .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
                        ),
                )
            }
            Ask::Dangerous(tab) => return self.confirm_dialog(*tab, cx),
            Ask::Transaction { tab, then } => return self.transaction_dialog(*tab, then, cx),
            Ask::Quit => return self.quit_dialog(cx),
            Ask::Disconnect(connection) => return self.disconnect_dialog(*connection, cx),
            Ask::DeleteQuery(id) => return self.delete_query_dialog(*id, cx),
            Ask::Replace(replace) => return self.replace_dialog(replace, cx),
            Ask::Reconnect {
                connection, then, ..
            } => return self.reconnect_dialog(*connection, *then, cx),
            Ask::Save {
                tab, plan, cascade, ..
            } => return self.save_dialog(*tab, plan, cascade.clone(), window, cx),
            Ask::SaveDocuments { tab, plan, text } => {
                return self.save_documents_dialog(*tab, plan, text, window, cx);
            }
            Ask::Unsaved {
                title, explanation, ..
            } => return self.unsaved_dialog(title, explanation, cx),
            Ask::NotUtf8(path) => {
                let name = tab::file_name(path);
                let converted = match name.rsplit_once('.') {
                    Some((stem, extension)) => format!("{stem}-utf8.{extension}"),
                    None => format!("{name}-utf8"),
                };
                (
                    "not-utf8-dialog",
                    dialog::heading().child(t!("not_utf8.title", name = name)),
                    t!("not_utf8.explanation").into(),
                    Some(dialog::code(
                        "iconv-command",
                        t!("not_utf8.command", name = name, converted = converted),
                        cx,
                    )),
                    dialog::footer(cx).child(div().flex_1()).child(
                        ui::button::button("ok", None, t!("not_utf8.ok"), Look::Primary, cx)
                            .track_focus(&self.enter_focus)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_dialogs(window, cx)),
                            ),
                    ),
                )
            }
        };
        dialog::panel(id, 460., cx)
            .key_context(dialog::CONTEXT)
            .track_focus(&self.dialog_focus)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.close_dialogs(window, cx)))
            .test_support()
            .child(heading)
            .child(dialog::explanation(explanation, cx))
            .child(dialog::body().children(body))
            .child(footer)
            .focus_trap(id, &self.dialog_focus)
            .into_any_element()
    }

    /// The statements that save the edits, as they will run; Run N Statements is the main button,
    /// since the user pressed Save and is reading them.
    fn save_dialog(
        &self,
        id: TabId,
        plan: &SavePlan,
        cascade: Option<SharedString>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab = self.tab(id, cx);
        let kind = tab
            .as_ref()
            .map_or(highlight::NO_CONNECTION, |tab| tab.read(cx).kind());
        let place = tab
            .and_then(|tab| tab.read(cx).connection())
            .and_then(|connection| self.sidebar.read(cx).connection(connection))
            .map(|saved| saved.name.clone())
            .unwrap_or_default();
        let title: SharedString = edit::review_title(plan).into();
        let explanation = edit::review_explanation(plan, &place);
        let footer = dialog::footer(cx)
            .child(
                ui::button::button(
                    "copy-sql",
                    Some(IconName::Copy),
                    t!("edit.copy_sql"),
                    Look::Plain,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.copy_save_sql(cx))),
            )
            .child(div().flex_1())
            .child(
                ui::button::button("cancel", None, t!("dialog.cancel"), Look::Plain, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.close_dialogs(window, cx))),
            )
            .child(
                ui::button::button(
                    "run-save",
                    None,
                    edit::run_label(plan.writes()),
                    Look::Primary,
                    cx,
                )
                .track_focus(&self.enter_focus)
                .on_click(cx.listener(|this, _, window, cx| this.run_save(window, cx))),
            );
        dialog::panel("save-dialog", 700., cx)
            .max_h(dialog::max_height(window, cx))
            .key_context(dialog::CONTEXT)
            .track_focus(&self.dialog_focus)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.close_dialogs(window, cx)))
            .test_support()
            .child(
                dialog::heading()
                    .child(title.clone())
                    .id("save-title")
                    .test_support()
                    .aria_label(title),
            )
            .child(dialog::rich_explanation(
                "save-explanation",
                &explanation,
                cx,
            ))
            // The statements give way in a low window; the warning and the buttons stay.
            .child(dialog::body().min_h_0().child(dialog::sql(
                "save-sql",
                plan.statements().join("\n"),
                kind,
                cx,
            )))
            .when_some(cascade, |this, cascade| {
                this.child(div().px(px(20.)).pb(px(12.)).child(ui::message::plain(
                    "save-cascade",
                    Tone::Warn,
                    cascade,
                    cx,
                )))
            })
            .child(footer)
            .focus_trap("save-dialog", &self.dialog_focus)
            .into_any_element()
    }

    /// The question before dangerous statements, one or more: the dangerous statements, Cancel, Run
    /// Anyway.
    fn confirm_dialog(&self, id: TabId, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let Some(tab) = self.tab(id, cx) else {
            return div().into_any_element();
        };
        let tab = tab.read(cx);
        let Some(confirming) = tab.confirming() else {
            return div().into_any_element();
        };
        let confirm = &confirming.confirm;
        let single = safety::single(confirm);
        let explanation = safety::explanation(confirm, &confirming.place);
        let title: SharedString = safety::title(confirm).into();
        let body = if single {
            let statement = confirm
                .dangers()
                .first()
                .map(|danger| safety::statement(&danger.statement))
                .unwrap_or_default();
            dialog::code("confirm-statement", statement, cx)
        } else {
            let mono = theme::code_font(cx);
            let code_size = px(theme::code_text_sm(cx));
            let rows = confirm.dangers().iter().enumerate().map(|(ix, danger)| {
                let line = confirming.lines_before + danger.line;
                let first = safety::statement(&danger.statement)
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                let line_text = t!("safety.line", line = line);
                h_flex()
                    .id(("danger", ix))
                    .test_support()
                    .aria_label(format!("{line_text} {} {first}", danger.danger.title()))
                    .gap(px(10.))
                    .py(px(6.))
                    .px(px(10.))
                    .when(ix > 0, |row| row.border_t_1())
                    .border_color(color(tokens.grid))
                    .text_size(px(TEXT_SM))
                    .child(
                        div()
                            .w(px(54.))
                            .flex_none()
                            .text_color(color(tokens.fg2))
                            .child(line_text),
                    )
                    .child(
                        div()
                            .w(px(150.))
                            .flex_none()
                            .text_color(color(tokens.err))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(danger.danger.title()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .text_size(code_size)
                            .child(first),
                    )
            });
            v_flex()
                .id("dangers")
                .max_h(px(240.))
                .overflow_y_scroll()
                .bg(color(tokens.bg))
                .border_1()
                .border_color(color(tokens.line))
                .children(rows)
                .into_any_element()
        };
        let first_line = confirm
            .dangers()
            .first()
            .map_or(1, |danger| confirming.lines_before + danger.line);
        let footer = dialog::footer(cx)
            .when(!single, |footer| {
                footer.child(
                    ui::button::button(
                        "go-to-line",
                        None,
                        t!("safety.go_to_line", line = first_line),
                        Look::Plain,
                        cx,
                    )
                    .on_click(
                        cx.listener(|this, _, window, cx| this.answer_dangerous(false, window, cx)),
                    ),
                )
            })
            .child(div().flex_1())
            .child(
                ui::button::button(
                    "run-anyway",
                    None,
                    t!("safety.run_anyway"),
                    Look::Danger,
                    cx,
                )
                .on_click(
                    cx.listener(|this, _, window, cx| this.answer_dangerous(true, window, cx)),
                ),
            )
            .child(
                ui::button::button("cancel", None, t!("dialog.cancel"), Look::Primary, cx)
                    .track_focus(&self.enter_focus)
                    .on_click(cx.listener(|this, _, window, cx| this.close_dialogs(window, cx))),
            );
        dialog::panel("confirm-dialog", if single { 540. } else { 640. }, cx)
            .key_context(dialog::CONTEXT)
            .track_focus(&self.dialog_focus)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.close_dialogs(window, cx)))
            .test_support()
            .child(
                dialog::title(IconName::ShieldAlert, Some(tokens.err), title.clone())
                    .id("confirm-title")
                    .test_support()
                    .aria_label(title),
            )
            .child(dialog::rich_explanation(
                "confirm-explanation",
                &explanation,
                cx,
            ))
            .child(dialog::body().child(body))
            .child(footer)
            .focus_trap("confirm-dialog", &self.dialog_focus)
            .into_any_element()
    }

    /// Query tabs of `connection`, or of every connection, with a transaction open.
    fn tabs_in_transaction(&self, connection: Option<ConnectionId>, cx: &App) -> Vec<TabId> {
        self.tabs
            .iter()
            .filter_map(OpenTab::query)
            .map(|tab| tab.read(cx))
            .filter(|tab| {
                connection.is_none_or(|id| tab.connection() == Some(id))
                    && tab.open_transaction().is_some()
            })
            .map(|tab| tab.id())
            .collect()
    }

    /// The question about the next tab of `rest`, over the connection dialog; with none left, the
    /// dialog saves.
    fn ask_save(
        &mut self,
        tested: bool,
        mut rest: Vec<TabId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        rest.retain(|id| {
            self.tab(*id, cx)
                .is_some_and(|tab| tab.read(cx).open_transaction().is_some())
        });
        if rest.is_empty() {
            self.asking = None;
            if let Some((dialog, _)) = &self.connection_dialog {
                dialog.update(cx, |dialog, cx| {
                    dialog.focus(window, cx);
                    dialog.save_now(tested, window, cx)
                });
            }
            cx.notify();
            return;
        }
        let tab = rest.remove(0);
        if let Some(ix) = self.position(tab, cx) {
            self.activate(ix, window, cx);
        }
        let then = AfterEnd::Save { tested, rest };
        self.ask(Ask::Transaction { tab, then }, window, cx);
    }

    /// Cancel, `Esc` and `Enter` of the question about an open transaction. Over the connection
    /// dialog, only the question closes.
    fn cancel_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match (&self.asking, &self.connection_dialog) {
            (Some(Ask::Transaction { .. }), Some((dialog, _))) => {
                self.asking = None;
                dialog.update(cx, |dialog, cx| dialog.focus(window, cx));
                cx.notify();
            }
            _ => self.close_dialogs(window, cx),
        }
    }

    /// Rollback… and Commit… of that question: the transaction ends, then what was asked goes on. A
    /// failed Commit stops there, and Messages says why.
    fn end_and_go_on(&mut self, commit: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.asking, Some(Ask::Transaction { .. })) {
            return;
        }
        let saving = self.connection_dialog.is_some();
        let Some(Ask::Transaction { tab: id, then }) = (if saving {
            let ask = self.asking.take();
            if let Some((dialog, _)) = &self.connection_dialog {
                dialog.update(cx, |dialog, cx| dialog.focus(window, cx));
            }
            cx.notify();
            ask
        } else {
            let ask = self.asking.take();
            self.close_dialogs(window, cx);
            ask
        }) else {
            return;
        };
        let Some(tab) = self.tab(id, cx) else {
            return;
        };
        let ended = tab.update(cx, |tab, cx| tab.end_transaction(commit, cx));
        cx.spawn_in(window, async move |this, cx| {
            if !ended.await && commit {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| this.after_end(id, then, window, cx));
        })
        .detach();
    }

    fn after_end(
        &mut self,
        id: TabId,
        then: AfterEnd,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match then {
            AfterEnd::Mode(manual) => {
                if let Some(tab) = self.tab(id, cx) {
                    tab.update(cx, |tab, cx| tab.set_manual_commit(manual, cx));
                }
            }
            AfterEnd::Close => {
                if let Some(ix) = self.position(id, cx) {
                    self.ask_close_text(ix, window, cx);
                }
            }
            AfterEnd::Switch(saved) => {
                if let Some(tab) = self.tab(id, cx) {
                    self.switch(&tab, *saved, cx);
                }
            }
            AfterEnd::Save { tested, rest } => self.ask_save(tested, rest, window, cx),
            AfterEnd::Disconnect(connection) => self.ask_disconnect(connection, window, cx),
        }
    }

    /// Commit and Rollback of the status bar.
    fn end_from_bar(&mut self, commit: bool, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        if let Some(tab) = self.active_query().cloned() {
            tab.update(cx, |tab, cx| tab.end_transaction(commit, cx))
                .detach();
        }
    }

    /// `Cmd+Q`, Quit, and the close button. With transactions open, or cells not saved, it asks
    /// first, and gives that the window stays.
    fn request_quit(&mut self, quit: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.quit_asks(cx) {
            if quit {
                cx.quit();
            }
            return true;
        }
        if !matches!(self.asking, Some(Ask::Quit)) {
            let behind = self.asking.take();
            self.close_dialogs(window, cx);
            // Questions a run or a file waits for come back after Cancel.
            for ask in [behind, self.asking.take()].into_iter().flatten() {
                match ask {
                    Ask::Dangerous(id) => self.confirms.insert(0, id),
                    Ask::Changed { tab, stamp, .. } => self.changed.insert(0, (tab, stamp)),
                    _ => {}
                }
            }
            self.ask(Ask::Quit, window, cx);
        }
        false
    }

    fn quit_asks(&self, cx: &App) -> bool {
        !self.tabs_in_transaction(None, cx).is_empty()
            || !self.tabs_with_edits(cx).is_empty()
            || !self.documents_with_edits(cx).is_empty()
            || !self.documents_changing(cx).is_empty()
            || !self.tabs_exporting(cx).is_empty()
            || self.tables_run.is_some()
            || self.copy_run.is_some()
    }

    /// What the question before quitting is about ended while it was open.
    fn settle_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.asking, Some(Ask::Quit)) {
            if !self.quit_asks(cx) {
                self.cancel_question(window, cx);
            }
            cx.notify();
        }
    }

    fn tabs_exporting(&self, cx: &App) -> Vec<TabId> {
        self.tabs
            .iter()
            .filter(|open| open.exporting(cx).is_some())
            .map(|open| open.id(cx))
            .collect()
    }

    fn open_mode_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        self.picker = None;
        if self.mode_menu.is_some() {
            return self.close_mode_menu(window, cx);
        }
        let manual = self
            .active_query()
            .is_some_and(|tab| self.manual_commit_of(tab, cx));
        self.mode_menu = Some(ui::menu::open(2, Some(usize::from(manual)), window, cx));
        cx.notify();
    }

    fn close_mode_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode_menu.take().is_some() {
            self.focus_editor(window, cx);
            cx.notify();
        }
    }

    fn manual_commit_of(&self, tab: &Entity<QueryTab>, cx: &App) -> bool {
        let tab = tab.read(cx);
        let default = tab
            .connection()
            .and_then(|id| self.sidebar.read(cx).connection(id))
            .is_some_and(|saved| self.sidebar.read(cx).safety_of(saved).manual_commit);
        tab.manual_commit(default)
    }

    /// A choice of the mode menu: an open transaction ends first.
    fn choose_mode(&mut self, manual: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.close_mode_menu(window, cx);
        let Some(tab) = self.active_query().cloned() else {
            return;
        };
        if self.manual_commit_of(&tab, cx) == manual {
            return;
        }
        if tab.read(cx).open_transaction().is_some() {
            let id = tab.read(cx).id();
            let then = AfterEnd::Mode(manual);
            self.ask(Ask::Transaction { tab: id, then }, window, cx);
        } else {
            tab.update(cx, |tab, cx| tab.set_manual_commit(manual, cx));
        }
    }

    fn mode_menu(&self, state: &Entity<MenuState>, cx: &mut Context<Self>) -> Menu {
        let manual = self
            .active_query()
            .is_some_and(|tab| self.manual_commit_of(tab, cx));
        Menu::new(
            "mode-menu",
            state,
            200.,
            ui::listen(cx, |this: &mut Self, window, cx| {
                this.close_mode_menu(window, cx)
            }),
        )
        .heading(t!("transaction.menu"))
        .item(
            MenuItem::new("mode-auto", t!("transaction.auto_commit"))
                .checked(!manual)
                .on_choose(ui::listen(cx, |this: &mut Self, window, cx| {
                    this.choose_mode(false, window, cx)
                })),
        )
        .item(
            MenuItem::new("mode-manual", t!("transaction.manual_commit"))
                .checked(manual)
                .on_choose(ui::listen(cx, |this: &mut Self, window, cx| {
                    this.choose_mode(true, window, cx)
                })),
        )
    }

    /// Right of the mode: the transaction, with Rollback and Commit while one is open.
    fn transaction_part(&self, state: Bar, busy: bool, cx: &Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let text: SharedString = state.text().into();
        let tone = match &state {
            Bar::NoneOpen => tokens.fg2,
            _ if state.red() => tokens.err,
            _ => tokens.warn,
        };
        let failed = matches!(state, Bar::Failed);
        let small = |button: BaseButton| {
            let button = ui::button::keeps_focus(button);
            if busy {
                button.opacity(0.45).cursor_default()
            } else {
                button
            }
        };
        let look = if failed { Look::Primary } else { Look::Plain };
        let rollback = small(ui::button::bar_button(
            "status-rollback",
            None,
            t!("transaction.rollback"),
            look,
            cx,
        ))
        .when(!busy, |button| {
            button.on_click(cx.listener(|this, _, _, cx| this.end_from_bar(false, cx)))
        });
        let commit = small(ui::button::bar_button(
            "status-commit",
            Some(IconName::GitCommitHorizontal),
            t!("transaction.commit"),
            Look::Primary,
            cx,
        ))
        .when(!busy, |button| {
            button.on_click(cx.listener(|this, _, _, cx| this.end_from_bar(true, cx)))
        });
        h_flex()
            .flex_none()
            .gap(px(8.))
            .child(
                div()
                    .id("status-transaction")
                    .flex_none()
                    .test_support()
                    .aria_label(text.clone())
                    .text_color(color(tone))
                    .when(!matches!(state, Bar::NoneOpen), |text| {
                        text.font_weight(FontWeight::SEMIBOLD)
                    })
                    .child(text),
            )
            .when(matches!(state, Bar::Open { .. } | Bar::Failed), |part| {
                part.child(rollback)
            })
            .when(matches!(state, Bar::Open { .. }), |part| part.child(commit))
            .into_any_element()
    }

    /// End the transaction first?, Close…?, Switch…?, Save…? A failed transaction has only
    /// Rollback, as the bar.
    fn transaction_dialog(&self, id: TabId, then: &AfterEnd, cx: &mut Context<Self>) -> AnyElement {
        let Some(tab) = self.tab(id, cx) else {
            return div().into_any_element();
        };
        let tab = tab.read(cx);
        let name = tab.title();
        let state = tab.open_transaction();
        let count = state.as_ref().map_or(0, |state| state.statements);
        let statements = transaction::statements(count);
        let failed = state
            .as_ref()
            .is_some_and(|state| state.status == qd_core::TransactionStatus::Failed);
        let place = tab
            .connection()
            .and_then(|id| self.sidebar.read(cx).connection(id))
            .map(|saved| saved.name.clone())
            .unwrap_or_default();
        let (title, explanation, rollback, commit) = match then {
            AfterEnd::Mode(manual) => {
                let mode = if *manual {
                    t!("transaction.manual_commit")
                } else {
                    t!("transaction.auto_commit")
                };
                (
                    t!("transaction.end_first"),
                    t!(
                        "transaction.end_first_explanation",
                        tab = name,
                        statements = statements,
                        place = place,
                        mode = mode
                    ),
                    t!("transaction.rollback"),
                    t!("transaction.commit"),
                )
            }
            AfterEnd::Close => (
                t!("transaction.close_title", tab = name),
                match count {
                    1 => t!(
                        "transaction.close_explanation_one",
                        tab = name,
                        place = place
                    ),
                    _ => t!(
                        "transaction.close_explanation",
                        tab = name,
                        place = place,
                        statements = statements
                    ),
                },
                t!("transaction.rollback_close"),
                t!("transaction.commit_close"),
            ),
            AfterEnd::Switch(to) => (
                t!("transaction.switch_title", tab = name, to = to.name),
                match count {
                    1 => t!(
                        "transaction.switch_explanation_one",
                        tab = name,
                        place = place
                    ),
                    _ => t!(
                        "transaction.switch_explanation",
                        tab = name,
                        place = place,
                        statements = statements
                    ),
                },
                t!("transaction.rollback_switch"),
                t!("transaction.commit_switch"),
            ),
            AfterEnd::Disconnect(_) => (
                t!("transaction.disconnect_title", name = place),
                match count {
                    1 => t!(
                        "transaction.disconnect_explanation_one",
                        tab = name,
                        place = place
                    ),
                    _ => t!(
                        "transaction.disconnect_explanation",
                        tab = name,
                        place = place,
                        statements = statements
                    ),
                },
                t!("transaction.rollback_disconnect"),
                t!("transaction.commit_disconnect"),
            ),
            AfterEnd::Save { .. } => (
                t!("transaction.save_title", name = place),
                t!(
                    "transaction.save_explanation",
                    tab = name,
                    statements = statements
                ),
                t!("transaction.rollback_save"),
                t!("transaction.commit_save"),
            ),
        };
        let title: SharedString = title.into();
        let footer = dialog::footer(cx)
            .child(div().flex_1())
            .when(!failed, |footer| {
                footer.child(
                    ui::button::button("end-commit", None, commit, Look::Plain, cx).on_click(
                        cx.listener(|this, _, window, cx| this.end_and_go_on(true, window, cx)),
                    ),
                )
            })
            .child(
                ui::button::button("end-rollback", None, rollback, Look::Plain, cx).on_click(
                    cx.listener(|this, _, window, cx| this.end_and_go_on(false, window, cx)),
                ),
            )
            .child(
                ui::button::button("cancel", None, t!("dialog.cancel"), Look::Primary, cx)
                    .track_focus(&self.enter_focus)
                    .on_click(cx.listener(|this, _, window, cx| this.cancel_question(window, cx))),
            );
        dialog::panel("transaction-dialog", 500., cx)
            .key_context(dialog::CONTEXT)
            .track_focus(&self.dialog_focus)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(window, cx)))
            .on_action(
                cx.listener(|this, _: &Dismiss, window, cx| this.cancel_question(window, cx)),
            )
            .test_support()
            .child(
                dialog::heading()
                    .child(title.clone())
                    .id("transaction-title")
                    .test_support()
                    .aria_label(title),
            )
            .child(dialog::rich_explanation(
                "transaction-explanation",
                &explanation,
                cx,
            ))
            .child(dialog::body())
            .child(footer)
            .focus_trap("transaction-dialog", &self.dialog_focus)
            .into_any_element()
    }

    /// Disconnect from orders-prod? Each tab running a statement or with a transaction open, and no
    /// Commit All.
    fn disconnect_dialog(&self, connection: ConnectionId, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let name = self
            .sidebar
            .read(cx)
            .connection(connection)
            .map(|saved| saved.name.clone())
            .unwrap_or_default();
        let title: SharedString = t!("transaction.disconnect_title", name = name).into();
        let explanation: SharedString = t!("disconnect.explanation").into();
        let now = tokio::time::Instant::now();
        let mut rows = Vec::new();
        for id in self.busy_tabs(connection, cx) {
            let Some(tab) = self.tab(id, cx) else {
                continue;
            };
            let tab = tab.read(cx);
            let (kind, detail) = match (tab.running_detail(), tab.open_transaction()) {
                (Some(detail), _) => (t!("disconnect.running"), detail),
                (None, Some(state)) => (
                    t!("disconnect.transaction"),
                    t!(
                        "transaction.quit_row",
                        statements = transaction::statements(state.statements),
                        time = transaction::elapsed(transaction::open_for(&state, now))
                    )
                    .into_owned(),
                ),
                (None, None) => continue,
            };
            let title = tab.title();
            let first = rows.is_empty();
            rows.push(
                h_flex()
                    .id(("disconnect-tab", rows.len()))
                    .test_support()
                    .aria_label(format!("{title} {kind} {detail}"))
                    .gap(px(10.))
                    .py(px(6.))
                    .px(px(10.))
                    .when(!first, |row| row.border_t_1())
                    .border_color(color(tokens.grid))
                    .text_size(px(TEXT_SM))
                    .child(div().w(px(90.)).flex_none().truncate().child(title))
                    .child(div().w(px(120.)).flex_none().child(kind))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(color(tokens.fg2))
                            .child(detail),
                    ),
            );
        }
        let footer = dialog::footer(cx)
            .child(div().flex_1())
            .child(
                ui::button::button(
                    "disconnect-now",
                    None,
                    t!("disconnect.disconnect"),
                    Look::Danger,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.disconnect_now(window, cx))),
            )
            .child(
                ui::button::button("cancel", None, t!("dialog.cancel"), Look::Primary, cx)
                    .track_focus(&self.enter_focus)
                    .on_click(cx.listener(|this, _, window, cx| this.cancel_question(window, cx))),
            );
        dialog::panel("disconnect-dialog", 560., cx)
            .key_context(dialog::CONTEXT)
            .track_focus(&self.dialog_focus)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(window, cx)))
            .on_action(
                cx.listener(|this, _: &Dismiss, window, cx| this.cancel_question(window, cx)),
            )
            .test_support()
            .child(
                dialog::heading()
                    .child(title.clone())
                    .id("disconnect-title")
                    .test_support()
                    .aria_label(title),
            )
            .child(
                dialog::explanation(explanation.clone(), cx)
                    .id("disconnect-explanation")
                    .test_support()
                    .aria_label(explanation),
            )
            .child(
                dialog::body().child(
                    v_flex()
                        .id("disconnect-tabs")
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .bg(color(tokens.bg))
                        .border_1()
                        .border_color(color(tokens.line))
                        .children(rows),
                ),
            )
            .child(footer)
            .focus_trap("disconnect-dialog", &self.dialog_focus)
            .into_any_element()
    }

    /// Connect to orders-prod? `Enter` connects.
    fn reconnect_dialog(
        &self,
        connection: ConnectionId,
        then: Reconnect,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = self
            .sidebar
            .read(cx)
            .connection(connection)
            .map(|saved| saved.name.clone())
            .unwrap_or_default();
        let title: SharedString = t!("reconnect.title", name = name).into();
        let (explanation, button) = match then {
            Reconnect::Run(Pending::Run(RunMode::Script) | Pending::Resume) => (
                t!("reconnect.run_script", name = name),
                t!("reconnect.connect_run_script"),
            ),
            Reconnect::Run(_) => (
                t!("reconnect.run", name = name),
                t!("reconnect.connect_run"),
            ),
            Reconnect::Read => (
                t!("reconnect.read", name = name),
                t!("reconnect.connect_run"),
            ),
            Reconnect::Stages(_) => (
                t!("reconnect.stages", name = name),
                t!("reconnect.connect_run"),
            ),
            Reconnect::Names => (
                t!("reconnect.names", name = name),
                t!("reconnect.connect_names"),
            ),
            Reconnect::Bulk(step) => {
                let (text, button) = step.reconnects(&name);
                (text.into(), button.into())
            }
            Reconnect::Index { drops } => (
                match drops {
                    true => t!("reconnect.drop_index", name = name),
                    false => t!("reconnect.index", name = name),
                },
                t!("reconnect.connect_names"),
            ),
            Reconnect::Save => (
                t!("reconnect.save", name = name),
                t!("reconnect.connect_save"),
            ),
        };
        let footer = dialog::footer(cx)
            .child(div().flex_1())
            .child(
                ui::button::button("cancel", None, t!("dialog.cancel"), Look::Plain, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.close_dialogs(window, cx))),
            )
            .child(
                ui::button::button("reconnect", None, button, Look::Primary, cx)
                    .track_focus(&self.enter_focus)
                    .on_click(cx.listener(|this, _, window, cx| this.reconnect(window, cx))),
            );
        dialog::panel("reconnect-dialog", 500., cx)
            .key_context(dialog::CONTEXT)
            .track_focus(&self.dialog_focus)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.close_dialogs(window, cx)))
            .test_support()
            .child(
                dialog::heading()
                    .child(title.clone())
                    .id("reconnect-title")
                    .test_support()
                    .aria_label(title),
            )
            .child(dialog::rich_explanation(
                "reconnect-explanation",
                &explanation,
                cx,
            ))
            .child(dialog::body())
            .child(footer)
            .focus_trap("reconnect-dialog", &self.dialog_focus)
            .into_any_element()
    }

    /// Query tabs with cells not saved.
    fn tabs_with_edits(&self, cx: &App) -> Vec<TabId> {
        self.tabs
            .iter()
            .filter_map(OpenTab::query)
            .map(|tab| tab.read(cx))
            .filter(|tab| tab.has_edits(cx))
            .map(|tab| tab.id())
            .collect()
    }

    /// Quit with open transactions? Every tab with one, with no Commit All; then the tabs with
    /// cells not saved. With only those, Quit with unsaved edits?.
    fn quit_dialog(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let ids = self.tabs_in_transaction(None, cx);
        let edited = self.tabs_with_edits(cx);
        let documents = self.documents_with_edits(cx);
        let exporting = self.tabs_exporting(cx);
        let tables = self.tables_run.as_ref().map(|run| run.read(cx));
        let copying = self.copy_run.as_ref().map(|run| run.read(cx));
        let exports = match copying {
            Some(run) => Some(copies::quit_copy(run.counts(), exporting.len())),
            None => quit_exports(tables.map(|run| run.counts()), exporting.len()),
        };
        let changing = self.documents_changing(cx);
        let runs = changing.iter().filter_map(|view| view.read(cx).changing());
        let runs: Vec<documents_tab::Changing> = runs.collect();
        let changes = bulk::quit_changes(&runs);
        // What stops with the app, when nothing is lost that the user could still save.
        let stops = changes.clone().or_else(|| exports.clone());
        let saved = edited.is_empty() && documents.is_empty();
        let (title, mut explanation): (SharedString, SharedString) = match ids.len() {
            0 if saved && stops.is_some() => stops.unwrap_or_default(),
            0 => (
                t!("edit.quit_title").into(),
                t!("edit.quit_explanation").into(),
            ),
            1 => (
                t!("transaction.quit_title_one").into(),
                t!("transaction.quit_explanation_one").into(),
            ),
            count => (
                t!("transaction.quit_title", count = count).into(),
                t!("transaction.quit_explanation").into(),
            ),
        };
        for (_, also) in [changes, exports].into_iter().flatten() {
            if also != explanation {
                explanation = format!("{explanation} {also}").into();
            }
        }
        let now = tokio::time::Instant::now();
        // `place`: what the middle says instead of the connection's name.
        let line = |id: (&'static str, usize),
                    first: bool,
                    title: SharedString,
                    connection: Option<ConnectionId>,
                    place: Option<String>,
                    detail: String,
                    cx: &App| {
            let saved = connection.and_then(|id| self.sidebar.read(cx).connection(id));
            let name = place
                .or_else(|| saved.map(|saved| saved.name.clone()))
                .unwrap_or_default();
            let environment = saved
                .and_then(|saved| self.sidebar.read(cx).environment_of(saved))
                .map(|environment| environment.color);
            h_flex()
                .id(id)
                .test_support()
                .aria_label(format!("{title} {name} {detail}"))
                .gap(px(10.))
                .py(px(6.))
                .px(px(10.))
                .when(!first, |row| row.border_t_1())
                .border_color(color(tokens.grid))
                .text_size(px(TEXT_SM))
                .child(div().w(px(90.)).flex_none().truncate().child(title))
                .child(
                    h_flex()
                        .w(px(180.))
                        .flex_none()
                        .gap(px(6.))
                        .children(
                            environment.map(|environment| environments::dot(environment, 8., cx)),
                        )
                        .child(div().min_w_0().truncate().child(name)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(color(tokens.fg2))
                        .child(detail),
                )
        };
        let row = |id, first, tab: &QueryTab, detail, cx: &App| {
            line(id, first, tab.title(), tab.connection(), None, detail, cx)
        };
        let mut rows = Vec::new();
        for (ix, id) in ids.iter().enumerate() {
            let Some(tab) = self.tab(*id, cx) else {
                continue;
            };
            let tab = tab.read(cx);
            let Some(state) = tab.open_transaction() else {
                continue;
            };
            let detail = t!(
                "transaction.quit_row",
                statements = transaction::statements(state.statements),
                time = transaction::elapsed(transaction::open_for(&state, now))
            )
            .to_string();
            let first = rows.is_empty();
            rows.push(row(("quit-tab", ix), first, tab, detail, cx));
        }
        for (ix, id) in edited.iter().enumerate() {
            let Some(tab) = self.tab(*id, cx) else {
                continue;
            };
            let tab = tab.read(cx);
            let detail = match tab.unsaved_rows(cx) {
                1 => t!("edit.quit_row_one").to_string(),
                rows => t!("edit.quit_row", rows = rows).to_string(),
            };
            let first = rows.is_empty();
            rows.push(row(("quit-edits", ix), first, tab, detail, cx));
        }
        for (ix, view) in documents.iter().enumerate() {
            let view = view.read(cx);
            rows.push(line(
                ("quit-documents", ix),
                rows.is_empty(),
                view.name().collection.into(),
                Some(view.connection()),
                None,
                Self::quit_detail(view.unsaved_rows(cx)),
                cx,
            ));
        }
        for (ix, (view, run)) in changing.iter().zip(&runs).enumerate() {
            rows.push(line(
                ("quit-bulk", ix),
                rows.is_empty(),
                bulk::verb_said(run.verb).into(),
                Some(view.read(cx).connection()),
                Some(self.changing_place(view, cx)),
                bulk::far(run),
                cx,
            ));
        }
        if let Some(run) = tables {
            let counts = run.counts();
            let detail = t!(
                "export_tables.quit_row",
                done = result::count(counts.done),
                total = result::count(counts.total)
            );
            rows.push(line(
                ("quit-tables", 0),
                rows.is_empty(),
                t!("export_tables.title").into(),
                Some(run.connection),
                None,
                detail.into(),
                cx,
            ));
        }
        if let Some(run) = copying {
            let counts = run.counts();
            let detail = t!(
                "copy_tables.quit_row",
                done = result::count(counts.done),
                total = result::count(counts.total)
            );
            let place = t!(
                "copy_tables.quit_place",
                from = run.from_name(),
                to = run.to_name()
            );
            rows.push(line(
                ("quit-copy", 0),
                rows.is_empty(),
                t!("copy_tables.title").into(),
                Some(run.target),
                Some(place.into()),
                detail.into(),
                cx,
            ));
        }
        for (ix, id) in exporting.iter().enumerate() {
            let Some(open) = self.tabs.iter().find(|open| open.id(cx) == *id) else {
                continue;
            };
            let Some(export) = open.exporting(cx) else {
                continue;
            };
            let detail = t!("export_tables.quit_result_row", file = export.file()).into();
            let (title, connection) = (open.title(cx), open.connection(cx));
            rows.push(line(
                ("quit-export", ix),
                rows.is_empty(),
                title,
                connection,
                None,
                detail,
                cx,
            ));
        }
        // Closing the sessions rolls the transactions back on the servers.
        let quit = if ids.is_empty() {
            ui::button::button("quit-only", None, t!("edit.quit"), Look::Danger, cx)
        } else {
            ui::button::button(
                "rollback-quit",
                None,
                t!("transaction.rollback_quit"),
                Look::Danger,
                cx,
            )
        }
        .on_click(|_, _, cx| cx.quit());
        let footer = dialog::footer(cx).child(div().flex_1()).child(quit).child(
            ui::button::button("cancel", None, t!("dialog.cancel"), Look::Primary, cx)
                .track_focus(&self.enter_focus)
                .on_click(cx.listener(|this, _, window, cx| this.cancel_question(window, cx))),
        );
        dialog::panel("quit-dialog", 560., cx)
            .key_context(dialog::CONTEXT)
            .track_focus(&self.dialog_focus)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(window, cx)))
            .on_action(
                cx.listener(|this, _: &Dismiss, window, cx| this.cancel_question(window, cx)),
            )
            .test_support()
            .child(
                dialog::heading()
                    .child(title.clone())
                    .id("quit-title")
                    .test_support()
                    .aria_label(title),
            )
            .child(
                dialog::explanation(explanation.clone(), cx)
                    .id("quit-explanation")
                    .test_support()
                    .aria_label(explanation),
            )
            .child(
                dialog::body().child(
                    v_flex()
                        .id("quit-tabs")
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .bg(color(tokens.bg))
                        .border_1()
                        .border_color(color(tokens.line))
                        .children(rows),
                ),
            )
            .child(footer)
            .focus_trap("quit-dialog", &self.dialog_focus)
            .into_any_element()
    }

    fn toolbar(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let sidebar_label: SharedString = if self.show_sidebar {
            t!("toolbar.hide_sidebar").into()
        } else {
            t!("toolbar.show_sidebar").into()
        };
        let query = self.active_query().map(|tab| tab.read(cx));
        // A table tab runs its `select` from Data only, never a script, on its own connection.
        let table = query.is_some_and(|tab| tab.is_table());
        let no_run = query.is_some_and(|tab| {
            tab.on_properties() || tab.on_visual() || tab.table().is_some_and(|table| table.deleted)
        });
        // A collection is read from its own connection, and has no script.
        let collection = self.active_collection().map(|view| view.read(cx));
        let documents = self.active_documents().map(|view| view.read(cx));
        let table = table || collection.is_some() || documents.is_some();
        let to_stage = documents
            .filter(|view| view.page() == DocumentsPage::Pipeline)
            .map(|view| run_to_stage(view, cx));
        let no_run = no_run
            || documents
                .is_some_and(|view| view.is_over() || view.page() == DocumentsPage::Properties)
            || collection
                .is_some_and(|view| view.is_deleted() || view.page() == CollectionPage::Properties);
        let running = query.is_some_and(|tab| tab.is_running())
            || collection.is_some_and(|view| view.is_running())
            || documents.is_some_and(|view| view.is_running());
        let counting = documents.is_some_and(|view| view.is_running() && !view.is_reading());
        let cancelling = query.is_some_and(|tab| tab.is_cancelling())
            || collection.is_some_and(|view| view.is_cancelling())
            || documents.is_some_and(|view| view.is_cancelling());
        let script = to_stage.unwrap_or_else(|| {
            with_key(
                "run-script",
                t!("toolbar.run_script").into(),
                "cmd-shift-enter",
                ui::button::tool("run-script", None, Some(t!("toolbar.run_script").into()))
                    .ghost()
                    .disabled(running || table)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.run(RunMode::Script, window, cx)),
                    ),
            )
        });
        // A tab free while its export runs elsewhere: Cancel stops the export.
        let export_stoppable = !running
            && self
                .tabs
                .get(self.active)
                .and_then(|open| open.exporting(cx))
                .is_some_and(|exporting| !exporting.stopping);
        let current = self
            .active_connection(cx)
            .and_then(|id| self.sidebar.read(cx).connection(id));
        let environment = current.and_then(|saved| self.sidebar.read(cx).environment_of(saved));
        let caret = ui::picker::toolbar_chevron(cx);
        let row = h_flex().w_full().min_w_0().gap(px(8.));
        let picker_button = ui::picker::picker(
            "connection",
            Size::Regular,
            self.picker.is_some(),
            tokens.chrome,
            ui::listen(cx, |this: &mut Self, window, cx| {
                if this.picker.is_some() {
                    this.close_picker(window, cx);
                } else {
                    this.open_picker(window, cx);
                }
            }),
            cx,
        )
        .w_full();
        let picker_button = match current {
            // The environment's color and label, and a lock for the read-only flag.
            Some(saved) => picker_button.accessibility_label(saved.name.clone()).child(
                row.when_some(environment, |row, environment| {
                    row.child(environments::dot(environment.color, 8., cx).flex_none())
                })
                .child(div().min_w_0().truncate().child(saved.name.clone()))
                .child(
                    // The name keeps its room: the type gives way first, as in the sidebar.
                    div()
                        .min_w_0()
                        .flex_shrink(1000.)
                        .truncate()
                        .text_size(px(TEXT_SM))
                        .text_color(color(tokens.fg2))
                        .child(Kind::of(saved).name()),
                )
                .when_some(environment, |row, environment| {
                    row.child(
                        environments::badge(&environment.label, environment.color, cx)
                            .flex_none()
                            .id("toolbar-environment")
                            .test_support()
                            .aria_label(environment.label.clone()),
                    )
                })
                .when(saved.config.read_only, |row| {
                    row.child(
                        div()
                            .id("toolbar-read-only")
                            .flex_none()
                            .test_support()
                            .aria_label(t!("status.read_only"))
                            .child(
                                Icon::new(IconName::Lock)
                                    .size(px(ICON))
                                    .text_color(color(tokens.fg2)),
                            ),
                    )
                })
                .child(div().flex_1())
                .child(caret),
            ),
            None => picker_button
                .accessibility_label(t!("toolbar.choose_connection"))
                .child(
                    row.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(t!("toolbar.choose_connection")),
                    )
                    .child(div().flex_1())
                    .child(caret),
                ),
        };
        let picker_button = ui::button::off(picker_button, running || table);
        // The title bar's own row never shrinks below what its children ask for, so the buttons
        // ask for nothing and share what the window leaves.
        let controls = h_flex()
            .flex_1()
            .w_0()
            .min_w_0()
            .pr(px(8.))
            .gap(px(8.))
            .child(ui::tooltip::around(
                "toggle-sidebar-tip",
                ui::button::in_title_bar(
                    ui::button::tool("toggle-sidebar", Some(IconName::PanelLeft), None)
                        .ghost()
                        .toggled(self.show_sidebar)
                        .accessibility_label(sidebar_label.clone())
                        .on_click(
                            cx.listener(|this, _, window, cx| this.toggle_sidebar(window, cx)),
                        ),
                ),
                Tooltip::new("toggle-sidebar-tooltip", sidebar_label),
            ))
            .child(
                div()
                    .relative()
                    .w(px(PICKER_WIDTH))
                    .min_w(px(PICKER_MIN_WIDTH))
                    .flex_shrink(1.)
                    .child(ui::button::in_title_bar(picker_button))
                    .when_some(self.picker.as_ref(), |this, state| {
                        this.child(ui::menu::below(self.picker_menu(state, cx), false))
                    }),
            )
            .child(with_key(
                "run",
                t!("toolbar.run").into(),
                "cmd-enter",
                ui::button::tool("run", Some(IconName::Play), Some(t!("toolbar.run").into()))
                    .primary()
                    .disabled((running && !counting) || no_run)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.run(RunMode::Statement, window, cx)),
                    ),
            ))
            .child(script)
            .child(with_key(
                "cancel",
                t!("toolbar.cancel").into(),
                "cmd-.",
                ui::button::tool(
                    "cancel",
                    Some(IconName::Square),
                    Some(t!("toolbar.cancel").into()),
                )
                .outline()
                .disabled((!running || cancelling) && !export_stoppable)
                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            ));
        let history = div().pr(px(10.)).child(ui::tooltip::around(
            "history-tip",
            ui::button::in_title_bar(
                ui::button::tool("history", Some(IconName::RotateCcwClock), None)
                    .ghost()
                    .accessibility_label(t!("toolbar.history"))
                    .on_click(cx.listener(|this, _, window, cx| this.show_history(window, cx))),
            ),
            Tooltip::new("history-tooltip", t!("toolbar.history")).keys("cmd-y"),
        ));
        if menu_row::in_window(cx) {
            return menu_row::toolbar(window, cx)
                .h(px(46.))
                .bg(color(tokens.chrome))
                .border_color(color(tokens.line))
                .child(controls)
                .child(history)
                .into_any_element();
        }
        TitleBar::new()
            .h(px(46.))
            .bg(color(tokens.chrome))
            .border_color(color(tokens.line))
            .child(controls)
            .child(history)
            .into_any_element()
    }

    /// 02, 7: the editor's right-click menu. A DDL tab only copies. The keys of a cell that is part
    /// of more than one: the table each leads to, and the columns at both ends.
    fn key_menu(&self, menu: &KeyMenu, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tab = self.active_query().cloned();
        let items = menu.items.iter().enumerate().map(|(ix, (way, text))| {
            let way = way.clone();
            let tab = tab.clone();
            MenuItem::new(("key-menu-item", ix), way.link.relation.clone())
                .icon(IconName::Link)
                .detail(text.clone())
                .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                    if let Some(tab) = &tab {
                        this.follow_way(tab, way.clone(), window, cx);
                    }
                }))
        });
        let menu_element = Menu::new(
            "key-menu",
            &menu.state,
            300.,
            ui::listen(cx, |this: &mut Self, window, cx| {
                this.close_key_menu(window, cx)
            }),
        )
        .heading(t!("follow.heading"))
        .items(items);
        ui::menu::at(menu.position, menu_element)
    }

    fn editor_menu(
        &self,
        position: Point<Pixels>,
        state: &Entity<MenuState>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let ddl = self.active_table(cx).is_some();
        let selection = self
            .active_editor(cx)
            .is_some_and(|editor| !editor.read(cx).selected_range().is_empty());
        let command = |cx: &Context<Self>, action: fn() -> Box<dyn Action>| {
            ui::listen(cx, move |this: &mut Self, window, cx| {
                this.editor_command(action(), window, cx)
            })
        };
        let menu = Menu::new(
            "editor-menu",
            state,
            230.,
            ui::listen(cx, |this: &mut Self, window, cx| {
                this.close_editor_menu(window, cx)
            }),
        )
        .item(
            MenuItem::new("menu-cut", t!("editor.cut"))
                .keys(crate::shortcuts::label("cmd-x"))
                .disabled(ddl || !selection)
                .on_choose(command(cx, || Box::new(Cut))),
        )
        .item(
            MenuItem::new("menu-copy", t!("editor.copy"))
                .keys(crate::shortcuts::label("cmd-c"))
                .disabled(!selection)
                .on_choose(command(cx, || Box::new(CopyText))),
        )
        .item(
            MenuItem::new("menu-paste", t!("editor.paste"))
                .keys(crate::shortcuts::label("cmd-v"))
                .disabled(ddl)
                .on_choose(command(cx, || Box::new(Paste))),
        )
        .item(
            MenuItem::new("menu-format", t!("editor.format"))
                .icon(IconName::TextAlignStart)
                .keys(crate::shortcuts::label("shift-alt-f"))
                .disabled(ddl)
                .rule_before(true)
                .on_choose(ui::listen(cx, |this: &mut Self, window, cx| {
                    this.format_sql(window, cx)
                })),
        );
        ui::menu::at(position, menu)
    }

    /// The connection of the tab, with ✓ at the current one.
    fn picker_menu(&self, state: &Entity<MenuState>, cx: &mut Context<Self>) -> Menu {
        let current = self.active_connection(cx);
        let connections: Vec<SavedConnection> = self
            .sidebar
            .read(cx)
            .connections()
            .map(|connections| connections.cloned().collect())
            .unwrap_or_default();
        let folders = self.sidebar.read(cx).folders().to_vec();
        let items: Vec<_> = connections
            .into_iter()
            .enumerate()
            .map(|(ix, saved)| {
                // Where it is, `Acme › Shop`, rather than its type; the filter finds a connection
                // by its folders too.
                let path = saved
                    .folder
                    .map(|id| folders::path_text(&folders, id))
                    .filter(|path| !path.is_empty());
                let item = MenuItem::new(("pick", ix), saved.name.clone())
                    .checked(current == Some(saved.id));
                let item = match path {
                    Some(path) => item.trail(path.clone()).also(path),
                    None => item.trail(Kind::of(&saved).name()),
                };
                if saved.config.kind.sql().is_none() {
                    let name = Kind::of(&saved).name();
                    return item
                        .disabled(true)
                        .detail(t!("menu.no_sql", database = name));
                }
                item.on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                    this.pick(saved.clone(), window, cx)
                }))
            })
            .collect();
        Menu::new(
            "connection-picker",
            state,
            PICKER_WIDTH,
            ui::listen(cx, |this: &mut Self, window, cx| {
                this.close_picker(window, cx)
            }),
        )
        .items(items)
        .item(
            MenuItem::new("pick-new", t!("toolbar.new_connection"))
                .checked(false)
                .keys(crate::shortcuts::label("cmd-n"))
                .rule_before(true)
                .on_choose(ui::listen(cx, |this: &mut Self, window, cx| {
                    this.picker = None;
                    this.open_connection_dialog(None, None, window, cx)
                })),
        )
        .nothing(|text| t!("menu.no_connections", text = text).into())
    }

    /// Under the toolbar.
    fn notices(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let tokens = tokens(cx);
        let sidebar = self.sidebar.read(cx);
        let collection = self.active_collection().is_some() || self.active_documents().is_some();
        let deleted = self
            .active_connection(cx)
            .filter(|id| sidebar.connections().is_some() && sidebar.connection(*id).is_none())
            .and_then(|id| match (self.deleted.get(&id), collection) {
                (Some(name), false) => Some(t!("notice.deleted", name = name)),
                (None, false) => Some(t!("notice.deleted_unknown")),
                (Some(name), true) => Some(t!("table.deleted", name = name)),
                // The page says so, having no points to show.
                (None, true) => None,
            });
        if deleted.is_none() && !self.in_use {
            return None;
        }
        Some(
            v_flex()
                .flex_none()
                .gap(px(6.))
                .py(px(6.))
                .px(px(10.))
                .bg(color(tokens.bg))
                .border_b_1()
                .border_color(color(tokens.line))
                .when_some(deleted, |this, text| {
                    this.child(ui::message::plain(
                        "deleted-notice",
                        Tone::Info,
                        text.into(),
                        cx,
                    ))
                })
                .when(self.in_use, |this| {
                    this.child(ui::message::plain(
                        "in-use-notice",
                        Tone::Warn,
                        workspace::in_use_notice(workspace::OLD_APP_OPEN.load(Ordering::Relaxed))
                            .into(),
                        cx,
                    ))
                }),
        )
    }

    /// A group's label: the connection's name, its environment's color, gray without one; a deleted
    /// connection keeps the name it had.
    fn group_look(&self, key: Option<ConnectionId>, cx: &App) -> GroupLook {
        let sidebar = self.sidebar.read(cx);
        let Some(id) = key else {
            return GroupLook {
                name: t!("tab_group.no_connection").into(),
                about: t!("tab_group.no_connection").into(),
                color: EnvironmentColor::Gray,
            };
        };
        // The list of connections is read after the window opens: until then a name is not
        // known, and the connection is not deleted.
        if sidebar.connections().is_none() {
            return GroupLook {
                name: "…".into(),
                about: "…".into(),
                color: EnvironmentColor::Gray,
            };
        }
        match sidebar.connection(id) {
            Some(saved) => {
                let environment = sidebar.environment_of(saved);
                let mut about = format!("{} · {}", saved.name, Kind::of(saved).name());
                if let Some(environment) = environment {
                    about.push_str(" · ");
                    about.push_str(&environment.name);
                }
                GroupLook {
                    name: saved.name.clone().into(),
                    about: about.into(),
                    color: environment
                        .map_or(EnvironmentColor::Gray, |environment| environment.color),
                }
            }
            None => {
                let name: SharedString = match self.deleted.get(&id) {
                    Some(name) => name.clone().into(),
                    None => t!("tab_group.deleted").into(),
                };
                GroupLook {
                    about: t!("tab_group.deleted_about", name = name).into(),
                    name,
                    color: EnvironmentColor::Gray,
                }
            }
        }
    }

    /// The name of the tab as its label says it.
    fn tab_label(&self, ix: usize, cx: &App) -> SharedString {
        let tab = match &self.tabs[ix].view {
            TabView::Query(tab) => tab.read(cx),
            TabView::Collection(view) => return view.read(cx).title(),
            TabView::Documents(view) => return self.documents_label(ix, view.read(cx), cx),
        };
        let Some((namespace, relation, _)) = tab.table_relation() else {
            return tab.title();
        };
        // Two tables of one name in a group: each says its schema (`orders · sales`).
        let twin = self.tabs.iter().enumerate().any(|(other, open)| {
            other != ix
                && open.connection(cx) == tab.connection()
                && open.table(cx).is_some_and(|other| {
                    other
                        .read(cx)
                        .table_relation()
                        .is_some_and(|(ns, rel, _)| rel == relation && ns != namespace)
                })
        });
        table_tab::title(namespace, relation, twin)
    }

    /// Two collections of one name in a group: each says its database (`orders · shop`).
    fn documents_label(&self, ix: usize, view: &DocumentsView, cx: &App) -> SharedString {
        let CollectionName {
            database,
            collection,
        } = view.name();
        let twin = self.tabs.iter().enumerate().any(|(other, open)| {
            other != ix
                && open.documents().is_some_and(|other| {
                    let other = other.read(cx);
                    let name = other.name();
                    other.connection() == view.connection()
                        && name.collection == collection
                        && name.database != database
                })
        });
        table_tab::title(&database, &collection, twin)
    }

    /// The tooltip of a tab: its name, for a table its schema, and for a table or a collection
    /// its connection.
    fn tab_tip(&self, ix: usize, cx: &App) -> SharedString {
        let label = self.tab_label(ix, cx);
        let open = &self.tabs[ix];
        let name = || {
            let id = open.connection(cx)?;
            let saved = self.sidebar.read(cx).connection(id);
            saved
                .map(|saved| saved.name.clone())
                .or_else(|| self.deleted.get(&id).cloned())
        };
        let name = name().unwrap_or_default();
        if open.collection().is_some() {
            return t!("collection.tip", collection = label, name = name).into();
        }
        if let Some(view) = open.documents() {
            let place = view.read(cx).name().to_string();
            return t!("collection.tip", collection = place, name = name).into();
        }
        let Some(tab) = open.table(cx) else {
            return label;
        };
        match tab.read(cx).table_relation() {
            Some((namespace, relation, _)) => t!(
                "table.tip",
                relation = relation,
                namespace = namespace,
                name = name
            )
            .into(),
            None => label,
        }
    }

    fn group_label(
        &self,
        gix: usize,
        group: &tab_groups::Group<ConnectionId>,
        open: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let tokens = tokens(cx);
        let look = self.group_look(group.key, cx);
        let fill = theme::environment_color(look.color, cx);
        let count = group.tabs.len();
        let least = label_least(&look.name, (!open).then_some(count), window, cx);
        let names: Vec<SharedString> = group
            .tabs
            .clone()
            .map(|ix| self.tab_label(ix, cx))
            .collect();
        let (shown, more) = tab_groups::named(&names);
        let mut list = shown.join(", ");
        if more > 0 {
            list = t!("tab_group.more", names = list, count = more).into();
        }
        let tabs: SharedString = if count == 1 {
            t!("tab_group.tabs_one", names = list).into()
        } else {
            t!("tab_group.tabs", count = count, names = list).into()
        };
        let key = group.key;
        let hover = SharedString::from(format!("tab-group-{gix}"));
        h_flex()
            .id(("tab-group", gix))
            .relative()
            .min_w(least)
            .h_full()
            .px(px(6.))
            .border_r_1()
            .border_color(color(tokens.line))
            .cursor_pointer()
            .group(hover.clone())
            .when(open, |this| this.child(group_line(fill)))
            .child(
                h_flex()
                    .id(("tab-group-color", gix))
                    .min_w_0()
                    .max_w(px(GROUP_MAX))
                    .h(px(20.))
                    .gap(px(6.))
                    .px(px(8.))
                    .bg(fill)
                    .text_color(theme::on_environment_color(cx))
                    .text_size(px(TEXT_SM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .group_hover(hover, move |this| {
                        this.bg(fill.blend(hsla(0., 0., 0., 0.14)))
                    })
                    .test_support()
                    .aria_label(environments::color_name(look.color))
                    .child(div().min_w_0().truncate().child(look.name.clone()))
                    .when(!open, |this| {
                        this.child(
                            div()
                                .id(("tab-group-count", gix))
                                .flex_none()
                                .font_weight(FontWeight::MEDIUM)
                                .opacity(0.85)
                                .test_support()
                                .aria_label(SharedString::from(count.to_string()))
                                .child(count.to_string()),
                        )
                    }),
            )
            // The pointer still rests on the label while its menu is open.
            .when(self.group_menu.is_none(), |this| {
                this.tooltip(
                    Tooltip::new(("tab-group-tooltip", gix), look.about)
                        .line(tabs)
                        .build(),
                )
            })
            .on_click(
                cx.listener(move |this, _, window, cx| this.open_group(key, true, window, cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    this.open_group_menu(key, event.position, window, cx)
                }),
            )
            .test_support()
            .aria_label(look.name)
            .aria_selected(open)
    }

    /// A tab of the open group: it shrinks to [`TAB_MIN`] when the strip is full, its name cut and
    /// whole in the tooltip.
    fn tab_view(&self, ix: usize, fill: Hsla, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tokens = tokens(cx);
        let open = &self.tabs[ix];
        let active = ix == self.active;
        let label = self.tab_label(ix, cx);
        let tip = self.tab_tip(ix, cx);
        let (unsaved, edits, icon) = match &open.view {
            TabView::Query(tab) => {
                let tab = tab.read(cx);
                (
                    tab.unsaved(),
                    tab.has_edits(cx),
                    tab.table_relation()
                        .map(|(_, _, kind)| table_tab::icon(kind)),
                )
            }
            TabView::Collection(_) => (false, false, Some(IconName::Table2)),
            TabView::Documents(view) => {
                let view = view.read(cx);
                let icon = match view.is_view() {
                    true => IconName::Eye,
                    false => IconName::Table2,
                };
                (false, view.has_edits(cx), Some(icon))
            }
        };
        let title = label.clone();
        let renaming = self.renaming.as_ref().filter(|renaming| {
            open.query()
                .is_some_and(|tab| tab.read(cx).id() == renaming.tab)
        });
        h_flex()
            .id(("tab", ix))
            .relative()
            .flex_shrink(TAB_SHRINK)
            .min_w(px(if renaming.is_some() {
                TAB_RENAMING
            } else {
                TAB_MIN
            }))
            .h_full()
            .gap(px(8.))
            .pl(px(12.))
            .pr(px(4.))
            .border_r_1()
            .border_color(color(tokens.line))
            .text_size(px(TEXT))
            .child(group_line(fill))
            .when(active, |this| {
                this.bg(color(tokens.bg))
                    .text_color(color(tokens.fg))
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .h(px(2.))
                            .bg(fill),
                    )
            })
            .when(!active, |this| {
                this.text_color(color(tokens.fg2))
                    .hover(|style| style.bg(color(tokens.hover)))
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if event.click_count() == 1 {
                    this.tab_clicked = this.tabs.get(ix).map(|open| open.id(cx));
                }
                if !this.dialog_open() {
                    this.activate(ix, window, cx)
                }
            }))
            .test_support()
            .aria_label(label.clone())
            .aria_selected(active)
            .when(unsaved, |this| this.aria_description(t!("tab.unsaved")))
            .when_some(icon, |this, icon| {
                this.child(
                    Icon::new(icon)
                        .size(px(ICON_SM))
                        .flex_none()
                        .text_color(color(tokens.fg2)),
                )
            })
            .child(match renaming {
                Some(renaming) => div()
                    .id(("tab-rename", ix))
                    .test_support()
                    .min_w(px(120.))
                    .flex_1()
                    .key_context(dialog::CONTEXT)
                    .on_action(cx.listener(|this, _: &Dismiss, window, cx| {
                        this.finish_rename(false, window, cx)
                    }))
                    // Pressing anywhere else keeps the name, also where nothing takes
                    // the focus.
                    .on_mouse_down_out(
                        cx.listener(|this, _, window, cx| this.finish_rename(true, window, cx)),
                    )
                    // A click in the field stays there: the tab would give the editor the focus.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(ui::input::input(
                        &renaming.input,
                        ("tab-rename-input", ix),
                        Size::Small,
                    ))
                    .into_any_element(),
                None => div()
                    .id(("tab-title", ix))
                    .test_support()
                    .min_w_0()
                    .truncate()
                    .child(title)
                    .tooltip(Tooltip::new(("tab-title-tooltip", ix), tip).build())
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() == 2 {
                            // The tab would give the editor the focus the field just took.
                            cx.stop_propagation();
                            let clicked = this.tab_clicked.and_then(|id| this.position(id, cx));
                            this.start_rename(clicked.unwrap_or(ix), window, cx);
                        }
                    }))
                    .into_any_element(),
            })
            .when(unsaved, |this| {
                this.child(
                    div()
                        .id(("unsaved", ix))
                        .test_support()
                        .size(px(7.))
                        .flex_none()
                        .rounded_full()
                        .bg(color(tokens.fg2)),
                )
            })
            // A result of the tab has cells edited and not saved.
            .when(edits, |this| {
                this.child(
                    div()
                        .id(("edits", ix))
                        .test_support()
                        .aria_label(t!("tab.edits"))
                        .size(px(7.))
                        .flex_none()
                        .rounded_full()
                        .bg(color(tokens.warn)),
                )
            })
            .child({
                let close = Tooltip::new(("close-tab-tooltip", ix), t!("tab.close"));
                div().flex_none().ml_auto().child(ui::tooltip::around(
                    ("close-tab-tip", ix),
                    ui::button::icon_button(
                        ("close-tab", ix),
                        IconName::X,
                        ICON_SM,
                        t!("tab.close"),
                    )
                    .ghost()
                    .text_color(color(tokens.fg2))
                    .on_click(cx.listener(
                        move |this, event: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            if event.click_count() == 1 {
                                this.tab_clicked = None;
                            }
                            match this.tab_clicked.and_then(|id| this.position(id, cx)) {
                                Some(clicked) => this.start_rename(clicked, window, cx),
                                None => this.ask_close(ix, window, cx),
                            }
                        },
                    )),
                    // ⌘W closes the tab in front.
                    if active { close.keys("cmd-w") } else { close },
                ))
            })
    }

    /// Each group a label, the open group's tabs after its label.
    fn tab_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let groups = tab_groups::groups(&self.keys(cx));
        let mut strip: Vec<AnyElement> = Vec::new();
        for (gix, group) in groups.iter().enumerate() {
            let open = group.tabs.contains(&self.active);
            strip.push(
                self.group_label(gix, group, open, window, cx)
                    .into_any_element(),
            );
            if open {
                let look = self.group_look(group.key, cx);
                let fill = theme::environment_color(look.color, cx);
                for ix in group.tabs.clone() {
                    strip.push(self.tab_view(ix, fill, cx).into_any_element());
                }
            }
        }
        h_flex()
            .h(px(32.))
            .flex_none()
            .items_stretch()
            .bg(color(tokens.panel))
            .border_b_1()
            .border_color(color(tokens.line))
            .child(
                h_flex()
                    .id("tab-strip")
                    .min_w_0()
                    .items_stretch()
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_scroll)
                    .test_support()
                    .children(strip),
            )
            .child(
                h_flex().px(px(4.)).flex_none().child(ui::tooltip::around(
                    "new-tab-tip",
                    ui::button::icon_button("new-tab", IconName::Plus, ICON, t!("tab.new"))
                        .ghost()
                        .on_click(cx.listener(|this, _, window, cx| {
                            let connection = this.active_connection(cx);
                            this.new_draft(connection, window, cx)
                        })),
                    Tooltip::new("new-tab-tooltip", t!("tab.new")).keys("cmd-t"),
                )),
            )
            .children(
                self.group_menu
                    .as_ref()
                    .map(|(key, position, state)| self.group_menu(*key, *position, state, cx)),
            )
    }

    /// The menu of a group's label.
    fn group_menu(
        &self,
        key: Option<ConnectionId>,
        position: Point<Pixels>,
        state: &Entity<MenuState>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let command = |cx: &Context<Self>, command: GroupCommand| {
            ui::listen(cx, move |this: &mut Self, window, cx| {
                this.group_command(key, command, window, cx)
            })
        };
        let menu = Menu::new(
            "group-menu",
            state,
            200.,
            ui::listen(cx, |this: &mut Self, window, cx| {
                this.close_group_menu(window, cx)
            }),
        )
        .item(
            MenuItem::new("group-new-tab", t!("tab.new"))
                .icon(IconName::Plus)
                .on_choose(command(cx, GroupCommand::NewTab)),
        )
        .item(
            MenuItem::new("group-close", t!("tab_group.close"))
                .rule_before(true)
                .on_choose(command(cx, GroupCommand::Close)),
        )
        .item(
            MenuItem::new("group-close-others", t!("tab_group.close_others"))
                .disabled(tab_groups::groups(&self.keys(cx)).len() < 2)
                .on_choose(command(cx, GroupCommand::CloseOthers)),
        );
        ui::menu::at(position, menu)
    }

    /// The splitter between the editor and the results, over both: the line is the top border of
    /// the results. It sits where the editor ended in the last frame. Over the editor: where the
    /// mouse is, for the tooltip of an error mark. Its hitbox takes nothing from the editor's.
    fn mark_canvas(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tip = self.mark_tip(cx);
        let this = cx.entity().downgrade();
        canvas(
            move |area, window, _| {
                if let Some((view, mouse_position)) = tip {
                    window.set_tooltip(AnyTooltip {
                        view,
                        mouse_position,
                        check_visible_and_update: Rc::new(|_, _, _| true),
                    });
                }
                window.insert_hitbox(area, HitboxBehavior::Normal)
            },
            move |area, hitbox, window, _| {
                let moved = this.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble {
                        let at = hitbox.is_hovered(window).then_some(event.position);
                        let _ = moved.update(cx, |this, cx| this.hover_mark(at, area, cx));
                    }
                });
                // As gpui's tooltips: gone at a click or a scroll, back at the next move.
                let clicked = this.clone();
                window.on_mouse_event(move |_: &MouseDownEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = clicked.update(cx, |this, cx| this.hover_mark(None, area, cx));
                    }
                });
                let scrolled = this;
                window.on_mouse_event(move |_: &ScrollEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = scrolled.update(cx, |this, cx| this.hover_mark(None, area, cx));
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    fn editor_splitter(&self, editor_min: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
        let (drawn, _) = self.drawn.get();
        let editor = if drawn > px(0.) {
            drawn
        } else {
            self.editor_height.max(editor_min)
        };
        let dragging = self.splitting_editor.is_some() && cx.has_active_drag();
        let press = ui::listen_with(cx, move |this: &mut Self, y: Pixels, _, cx| {
            let (editor, main) = this.drawn.get();
            let most = (main - px(TAB_BAR) - result_view::results_min(this.active_query(), cx))
                .max(editor_min);
            this.splitting_editor = Some((y, editor, most));
            cx.notify();
        });
        let double = ui::listen(cx, |this: &mut Self, _, cx| {
            this.splitting_editor = None;
            this.editor_height = px(EDITOR_HEIGHT);
            this.save_layout(cx);
        });
        ui::splitter::grab_across(
            "editor-splitter",
            px(TAB_BAR) + editor,
            dragging,
            move |y, window, cx| press(y, window, cx),
            move |window, cx| double(window, cx),
            cx,
        )
    }

    fn results(&self, tab: &Entity<QueryTab>, cx: &mut Context<Self>) -> AnyElement {
        self.results_with(tab, true, cx)
    }

    /// `bar`: the Result tabs and Messages over the grid; Data of a table tab has its strip
    /// instead, and one result.
    fn results_with(
        &self,
        tab: &Entity<QueryTab>,
        bar: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let first_run = self.sidebar.read(cx).has_connections() == Some(false);
        let menu = self
            .grid_menu
            .as_ref()
            .map(|(position, column, state)| (*position, *column, state));
        let panel = self
            .value_panel_open
            .then(|| (self.value_panel_area(cx), self.value_row.clone()));
        let state = if bar {
            self.results_state
        } else {
            ResultsState::Normal
        };
        self.result_footer
            .set(result_view::has_footer(state, tab.read(cx).results().shown));
        if let Some(table) = tab.read(cx).shown_table() {
            table.update(cx, |table, cx| table.delegate_mut().refresh_tally(cx));
        }
        result_view::render(
            tab,
            first_run,
            state,
            bar,
            &self.results_focus,
            menu,
            self.result_menu
                .as_ref()
                .map(|(slot, position, state)| (*slot, *position, state)),
            self.value_panel_open,
            panel,
            cx,
        )
    }

    /// Cmd+I: suggestions at the cursor, connecting first when needed.
    fn show_suggestions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_filter() {
            let field = tab.field(cx);
            let focus = field.editor.focus_handle(cx);
            if focus.contains_focused(window, cx) {
                let suggest = field.suggest.clone();
                suggest.update(cx, |suggest, cx| suggest.open(None, cx));
            }
            return;
        }
        if let Some(tab) = self.active_table(cx).cloned() {
            let saved = tab
                .read(cx)
                .connection()
                .and_then(|id| self.sidebar.read(cx).connection(id).cloned());
            let field = tab.read(cx).table().and_then(|table| {
                [&table.filter, &table.order]
                    .into_iter()
                    .find(|field| field.editor.focus_handle(cx).contains_focused(window, cx))
                    .map(|field| field.suggest.clone())
            });
            if let Some(suggest) = field {
                suggest.update(cx, |suggest, cx| suggest.open(saved, cx));
            }
            return;
        }
        let Some(tab) = self.active_text(cx).cloned() else {
            return;
        };
        let tab = tab.read(cx);
        let saved = tab
            .connection()
            .and_then(|id| self.sidebar.read(cx).connection(id).cloned());
        let editor = tab.editor().clone();
        let suggest = tab.suggest().clone();
        editor.update(cx, |editor, cx| editor.focus(window, cx));
        suggest.update(cx, |suggest, cx| suggest.open(saved, cx));
    }

    /// While the menu is open, these keys are its own, not the editor's.
    fn suggestion_key(&mut self, key: SuggestionKey, window: &mut Window, cx: &mut Context<Self>) {
        let Some(suggest) = self
            .active_query()
            .and_then(|tab| Self::open_suggest(tab, cx))
        else {
            return;
        };
        let used = suggest.update(cx, |suggest, cx| match key {
            SuggestionKey::Step(by) => {
                suggest.step(by, cx);
                true
            }
            SuggestionKey::Accept => suggest.accept(window, cx),
            SuggestionKey::Enter => suggest.enter(window, cx),
            SuggestionKey::Close => {
                suggest.close(cx);
                true
            }
        });
        if used {
            cx.stop_propagation();
        }
    }

    /// The suggestions of `tab`: its editor's, and each field's of Data.
    fn suggests(tab: &Entity<QueryTab>, cx: &App) -> Vec<Entity<Suggest>> {
        let tab = tab.read(cx);
        let fields = tab
            .table()
            .into_iter()
            .flat_map(|table| [&table.filter.suggest, &table.order.suggest]);
        std::iter::once(tab.suggest())
            .chain(fields)
            .cloned()
            .collect()
    }

    /// The one of them whose menu is open.
    fn open_suggest(tab: &Entity<QueryTab>, cx: &App) -> Option<Entity<Suggest>> {
        Self::suggests(tab, cx)
            .into_iter()
            .find(|suggest| suggest.read(cx).is_open())
    }

    /// A key in a field of Data, before the field's editor sees it: the menu of suggestions takes
    /// it while open; `↵` runs, `Tab` goes to the other field.
    pub(crate) fn field_key(
        &mut self,
        which: BarField,
        key: FieldKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let which = match which {
            BarField::Data(which) => which,
            BarField::Points | BarField::Documents => {
                return self.filter_field_key(key, window, cx);
            }
        };
        let Some(tab) = self.active_table(cx).cloned() else {
            return;
        };
        let other = match which {
            FilterField::Where => FilterField::OrderBy,
            FilterField::OrderBy => FilterField::Where,
        };
        let Some((suggest, other)) = tab.read(cx).table().map(|table| {
            (
                table.field(which).suggest.clone(),
                table.field(other).editor.clone(),
            )
        }) else {
            return;
        };
        let open = suggest.read(cx).is_open();
        let taken = open
            && suggest.update(cx, |suggest, cx| match key {
                FieldKey::Enter | FieldKey::Run | FieldKey::Suggestion(SuggestionKey::Enter) => {
                    suggest.enter(window, cx)
                }
                FieldKey::Tab | FieldKey::Suggestion(SuggestionKey::Accept) => {
                    suggest.accept(window, cx)
                }
                FieldKey::Suggestion(_) => false,
            });
        if taken {
            cx.stop_propagation();
            return;
        }
        match key {
            FieldKey::Enter | FieldKey::Run => {
                suggest.update(cx, |suggest, cx| suggest.close(cx));
                self.run_with(Pending::Run(RunMode::Statement), window, cx);
            }
            FieldKey::Tab => other.update(cx, |editor, cx| editor.focus(window, cx)),
            // `Esc` closes the suggestions first, then the open box.
            FieldKey::Suggestion(SuggestionKey::Close)
                if !open
                    && tab.read(cx).table().and_then(|table| table.expanded) == Some(which) =>
            {
                tab.update(cx, |tab, cx| tab.set_expanded(which, false, window, cx));
            }
            FieldKey::Suggestion(_) if !open => return,
            FieldKey::Suggestion(SuggestionKey::Step(by)) => {
                suggest.update(cx, |suggest, cx| suggest.step(by, cx))
            }
            FieldKey::Suggestion(_) => suggest.update(cx, |suggest, cx| suggest.close(cx)),
        }
        cx.stop_propagation();
    }

    /// A key in the FILTER field of a collection: `⌘↵` reads, `Esc` closes the open box; in the box
    /// `↵` and `Tab` are the editor's, a new line and an indent. The menu of suggestions takes them
    /// first while open.
    fn filter_field_key(&mut self, key: FieldKey, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_filter() else {
            return;
        };
        let open = tab.field(cx).expanded;
        let suggest = tab.field(cx).suggest.clone();
        if suggest.read(cx).is_open() {
            let taken = suggest.update(cx, |suggest, cx| match key {
                FieldKey::Enter | FieldKey::Suggestion(SuggestionKey::Enter) => {
                    suggest.enter(window, cx)
                }
                FieldKey::Tab | FieldKey::Suggestion(SuggestionKey::Accept) => {
                    suggest.accept(window, cx)
                }
                FieldKey::Suggestion(SuggestionKey::Step(by)) => {
                    suggest.step(by, cx);
                    true
                }
                FieldKey::Suggestion(SuggestionKey::Close) => {
                    suggest.close(cx);
                    true
                }
                FieldKey::Run => false,
            });
            if taken {
                cx.stop_propagation();
                return;
            }
        }
        match key {
            FieldKey::Run => self.run(RunMode::Statement, window, cx),
            FieldKey::Enter | FieldKey::Suggestion(SuggestionKey::Enter) | FieldKey::Tab
                if open =>
            {
                return;
            }
            FieldKey::Enter | FieldKey::Suggestion(SuggestionKey::Enter) | FieldKey::Tab => {
                tab.set_expanded(true, true, window, cx);
            }
            FieldKey::Suggestion(SuggestionKey::Close) if open => tab.leave(window, cx),
            FieldKey::Suggestion(_) => return,
        }
        cx.stop_propagation();
    }

    /// The button at the end of a field, `⌥↵`: the field opens as a box over the grid, or comes
    /// back to one line. `focus` puts the caret in it, as a click on the button does.
    pub(crate) fn set_field_open(
        &mut self,
        which: BarField,
        open: bool,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let which = match which {
            BarField::Data(which) => which,
            BarField::Points | BarField::Documents => {
                if let Some(tab) = self.active_filter() {
                    match open {
                        true => tab.set_expanded(true, focus, window, cx),
                        false => tab.leave(window, cx),
                    }
                }
                return;
            }
        };
        let Some(tab) = self.active_table(cx).cloned() else {
            return;
        };
        let Some(editor) = tab
            .read(cx)
            .table()
            .map(|table| table.field(which).editor.clone())
        else {
            return;
        };
        tab.update(cx, |tab, cx| tab.set_expanded(which, open, window, cx));
        if focus {
            editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
    }

    /// A press outside the open box closes it, unless it is in the box's suggestions.
    pub(crate) fn field_box_out(
        &mut self,
        which: BarField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let suggesting = match which {
            BarField::Data(field) => self.active_table(cx).is_some_and(|tab| {
                tab.read(cx)
                    .table()
                    .is_some_and(|table| table.field(field).suggest.read(cx).is_open())
            }),
            BarField::Points | BarField::Documents => self
                .active_filter()
                .is_some_and(|tab| tab.field(cx).suggest.read(cx).is_open()),
        };
        if !suggesting {
            self.set_field_open(which, false, false, window, cx);
        }
    }

    /// A paste into a field of Data with line breaks: each becomes a space, as the text of a field
    /// is one line. Text without one is the editor's to paste, and so is all text pasted in the
    /// FILTER box.
    pub(crate) fn field_paste(
        &mut self,
        which: BarField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let std::borrow::Cow::Owned(line) = table_tab::one_line(&text) else {
            return;
        };
        let editor = match which {
            BarField::Data(which) => self.active_table(cx).and_then(|tab| {
                tab.read(cx)
                    .table()
                    .map(|table| table.field(which).editor.clone())
            }),
            BarField::Points | BarField::Documents => return,
        };
        let Some(editor) = editor else {
            return;
        };
        editor.update(cx, |editor, cx| editor.replace(line, window, cx));
        cx.stop_propagation();
    }

    /// Open in SQL Editor of Data: a new query on the table's connection with the statement the
    /// fields make.
    pub(crate) fn open_data_in_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        let Some(tab) = self.active_table(cx).cloned() else {
            return;
        };
        let text = {
            let tab = tab.read(cx);
            let (Some((namespace, relation, _)), Some(table)) = (tab.table_relation(), tab.table())
            else {
                return;
            };
            table_tab::editor_sql(&table.query(namespace, relation, cx), tab.kind())
        };
        let connection = tab
            .read(cx)
            .connection()
            .filter(|id| self.sidebar.read(cx).connection(*id).is_some());
        self.new_draft_with(connection, &text, window, cx);
    }

    /// Open in Query Editor of Visual: a new query with the statement, which does not run. A canvas
    /// with places to fix shows them instead.
    pub(crate) fn open_visual_in_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        let Some(tab) = self.active_table(cx).cloned() else {
            return;
        };
        let Some(visual) = tab.read(cx).visual().cloned() else {
            return;
        };
        visual.update(cx, |visual, cx| visual.settle(window, cx));
        let Some(text) = visual.read(cx).statement().map(|sql| format!("{sql}\n")) else {
            visual.update(cx, |visual, cx| visual.show_problems(window, cx));
            return;
        };
        let connection = tab
            .read(cx)
            .connection()
            .filter(|id| self.sidebar.read(cx).connection(*id).is_some());
        let first = t!("visual.tab_title", table = tab.read(cx).title()).into_owned();
        let held = self.names_held(cx);
        let name = std::iter::once(first.clone())
            .chain((2..).map(|number| format!("{first} {number}")))
            .find(|name| !held.contains(name))
            .unwrap_or(first);
        self.new_draft_called(name, connection, window, cx);
        if let Some(tab) = self.active_query().cloned() {
            tab.update(cx, |tab, cx| tab.set_text(&text, window, cx));
        }
    }

    fn suggestions(&self, tab: &Entity<QueryTab>, window: &Window, cx: &App) -> Option<AnyElement> {
        let suggest = Self::open_suggest(tab, cx)?;
        let tab = tab.read(cx);
        let saved = tab
            .connection()
            .and_then(|id| self.sidebar.read(cx).connection(id));
        let name = saved.map(|saved| saved.name.clone()).unwrap_or_default();
        let product = saved.map(|saved| (saved.config.kind, Kind::of(saved).name()));
        let lock = product
            .as_ref()
            .and_then(|(kind, product)| tree::lock_product(*kind, product));
        suggest::menu(&suggest, &name, lock, window, cx)
    }

    /// The page of a table tab under its strip: Data, Properties, Visual, or Load while it waits.
    fn table_page(
        &self,
        tab: &Entity<QueryTab>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let read = tab.read(cx);
        let saved = read
            .connection()
            .and_then(|id| self.sidebar.read(cx).connection(id));
        let deleted = read.table().is_some_and(|table| table.deleted);
        let woken = read.table().is_some_and(|table| table.woken);
        let properties = read.properties().cloned().filter(|_| read.on_properties());
        let visual = read.visual().cloned().filter(|_| read.on_visual());
        let started = match (&properties, &visual) {
            (Some(properties), _) => properties.read(cx).started(),
            (None, Some(visual)) => visual.read(cx).started(),
            (None, None) => read.has_run(),
        };
        let waiting = !started && (deleted || saved.is_none() || !woken);
        let focus = match (&properties, &visual) {
            (Some(properties), _) => properties.read(cx).focus_handle().clone(),
            (None, Some(visual)) => visual.focus_handle(cx),
            (None, None) => self.results_focus.clone(),
        };
        let on_data = properties.is_none() && visual.is_none();
        let body = if waiting {
            let name = saved.map(|saved| saved.name.clone()).filter(|_| !deleted);
            table_tab::load_area(tab, name.as_deref(), cx)
        } else {
            match (properties, visual) {
                (Some(properties), _) => properties::render(&properties, cx),
                (None, Some(visual)) => visual.into_any_element(),
                (None, None) => self.results_with(tab, false, cx),
            }
        };
        let (bar, problem) = if on_data && !deleted {
            (
                table_tab::data_bar(tab, window, cx),
                table_tab::problem_line(tab, cx),
            )
        } else {
            (None, None)
        };
        let tokens = tokens(cx);
        // Waiting for Load, the page holds the focus of what it will show, so `⌘↵` reaches the
        // window.
        v_flex()
            .id("table-page")
            .test_support()
            .when(waiting, |this| this.track_focus(&focus))
            .flex_1()
            .min_h_0()
            .bg(color(tokens.bg))
            .children(bar)
            .children(problem)
            .child(body)
            .into_any_element()
    }

    fn collection_page(
        &self,
        view: &Entity<CollectionView>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let read = view.read(cx);
        let name = self
            .sidebar
            .read(cx)
            .connection(read.connection())
            .map(|saved| saved.name.clone());
        let shown = read
            .shown_table()
            .filter(|_| read.page() == CollectionPage::Data);
        self.result_footer.set(shown.is_some());
        if let Some(table) = shown {
            table.update(cx, |table, cx| table.delegate_mut().refresh_tally(cx));
        }
        let menu = self
            .grid_menu
            .as_ref()
            .map(|(position, column, state)| (*position, *column, state));
        let panel = self
            .value_panel_open
            .then(|| (self.value_panel_area(cx), self.value_row.clone()));
        let similar = collection_tab::similar::bar(view, cx);
        let bar = collection_filter::bar(view, window, cx);
        let lines = collection_filter::lines(view, cx);
        let page =
            collection_tab::page(view, name.as_deref(), &self.results_focus, menu, panel, cx);
        v_flex()
            .id("collection-area")
            .flex_1()
            .min_h_0()
            .bg(color(tokens(cx).bg))
            .children(similar)
            .children(bar)
            .children(lines)
            .child(page)
            .children(suggest::menu(view.read(cx).suggest(), "", None, window, cx))
            .into_any_element()
    }

    /// The line between the editor of Pipeline and the documents, `strip` under the top of what
    /// holds both.
    fn pipeline_splitter(
        &self,
        view: &Entity<DocumentsView>,
        strip: Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let (drawn, _) = self.pipeline_drawn.get();
        let editor = match drawn > px(0.) {
            true => drawn,
            false => self.pipeline_height.max(Self::editor_min(cx)),
        };
        let dragging = self.splitting_pipeline.is_some() && cx.has_active_drag();
        let least = view.read(cx).page_min(cx);
        let press = ui::listen_with(cx, move |this: &mut Self, y: Pixels, _, cx| {
            let (editor, page) = this.pipeline_drawn.get();
            let most = (editor + page - least).max(Self::editor_min(cx));
            this.splitting_pipeline = Some((y, editor, most));
            cx.notify();
        });
        let double = ui::listen(cx, |this: &mut Self, _, cx| {
            this.splitting_pipeline = None;
            this.pipeline_height = px(PIPELINE_HEIGHT);
            this.save_layout(cx);
        });
        ui::splitter::grab_across(
            "pipeline-splitter",
            strip + editor,
            dragging,
            move |y, window, cx| press(y, window, cx),
            move |window, cx| double(window, cx),
            cx,
        )
    }

    fn documents_page(
        &self,
        view: &Entity<DocumentsView>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let read = view.read(cx);
        let name = self
            .sidebar
            .read(cx)
            .connection(read.connection())
            .map(|saved| saved.name.clone());
        let properties = read.page() == DocumentsPage::Properties;
        let shown = read.shown_table().filter(|_| !properties);
        self.result_footer.set(shown.is_some());
        if let Some(table) = shown {
            table.update(cx, |table, cx| table.delegate_mut().refresh_tally(cx));
        }
        let menu = self
            .grid_menu
            .as_ref()
            .map(|(position, column, state)| (*position, *column, state));
        let panel = self
            .value_panel_open
            .then(|| (self.value_panel_area(cx), self.value_row.clone()));
        let sidebar = if self.show_sidebar {
            self.sidebar_width
        } else {
            px(0.)
        };
        let narrow = window.viewport_size().width - sidebar < px(NARROW);
        let focus = &self.results_focus;
        if properties {
            let create = self.create_index_button(view, cx);
            let page = documents_tab::properties_page(view, name.as_deref(), focus, create, cx);
            return v_flex()
                .id("collection-area")
                .flex_1()
                .min_h_0()
                .bg(color(tokens(cx).bg))
                .child(page)
                .children(self.index_menu(view, cx))
                .into_any_element();
        }
        let page = documents_tab::page(view, name.as_deref(), focus, menu, panel, narrow, cx);
        if view.read(cx).page() == DocumentsPage::Pipeline {
            return self.pipeline_page(view, page, window, cx);
        }
        let change_all = self.change_all_button(view, cx);
        let bar = documents_tab::bar(view, change_all, window, cx);
        let problem = view.read(cx).filter_text().problem.as_ref();
        let problem = problem.map(|problem| problem.text.clone()).map(|text| {
            collection_filter::problem_line("documents-filter-problem", text, None, cx)
        });
        let suggest = &view.read(cx).filter_text().suggest;
        let suggestions = suggest::menu(suggest, "", None, window, cx);
        v_flex()
            .id("collection-area")
            .flex_1()
            .min_h_0()
            .bg(color(tokens(cx).bg))
            .children(bar)
            .children(problem)
            .child(page)
            .children(suggestions)
            .into_any_element()
    }

    /// The stages over `page`, the documents that came out of them.
    fn pipeline_page(
        &self,
        view: &Entity<DocumentsView>,
        page: AnyElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let suggest = view.read(cx).pipeline_suggest();
        let suggestions = suggest::menu(suggest, "", None, window, cx);
        let editing = view.read(cx).is_editing();
        let drawn = self.pipeline_drawn.clone();
        let (height, least) = (self.pipeline_height, Self::editor_min(cx));
        let pane = documents_tab::pane(view, height, least, drawn.clone(), cx);
        let splitter = editing.then(|| self.pipeline_splitter(view, px(table_tab::STRIP), cx));
        let area = canvas(
            |_, _, _| {},
            move |area, _, _, _| drawn.set((drawn.get().0, area.size.height)),
        );
        v_flex()
            .id("collection-area")
            .relative()
            .flex_1()
            .min_h_0()
            .bg(color(tokens(cx).bg))
            .children(pane)
            .child(
                v_flex()
                    .relative()
                    .flex_1()
                    .min_h(view.read(cx).page_min(cx))
                    .child(area.absolute().size_full())
                    .child(page),
            )
            .children(splitter)
            .children(suggestions)
            .into_any_element()
    }

    /// The mouse moved to `position` over the editor of the active tab, or left it.
    fn hover_mark(
        &mut self,
        position: Option<Point<Pixels>>,
        area: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let found = position
            .zip(self.active_query())
            .and_then(|(position, tab)| {
                let id = tab.entity_id();
                let tab = tab.read(cx);
                let mark =
                    check::mark_under(tab.checks().marks(), tab.editor().read(cx), position, area)?;
                let (error, _) = mark.error()?;
                Some((id, mark.range.clone(), result::error_text(error), position))
            });
        match (found, self.mark_hover.as_mut()) {
            (Some((tab, range, error, at)), Some(hover))
                if hover.tab == tab && hover.range == range && hover.error == error =>
            {
                if hover.tip.is_none() {
                    hover.at = at;
                }
            }
            (None, None) => {}
            (found, _) => {
                let shown = self
                    .mark_hover
                    .take()
                    .is_some_and(|hover| hover.tip.is_some());
                if let Some((tab, range, error, at)) = found {
                    let show = cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(MARK_TIP_AFTER).await;
                        let _ = this.update(cx, |this, cx| this.show_mark_tip(cx));
                    });
                    self.mark_hover = Some(MarkHover {
                        tab,
                        range,
                        error,
                        at,
                        tip: None,
                        _show: show,
                    });
                }
                if shown {
                    cx.notify();
                }
            }
        }
    }

    fn show_mark_tip(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.active_query().cloned() else {
            return;
        };
        let Some(hover) = self
            .mark_hover
            .as_ref()
            .filter(|hover| hover.tab == tab.entity_id())
        else {
            return;
        };
        let tab = tab.read(cx);
        let Some(mark) = tab.checks().mark_of(&hover.range) else {
            return;
        };
        let product = self.product_of(tab, cx);
        let text = tab.editor().read(cx).value();
        let Some((head, lines, note)) = check::tooltip_lines(mark, &product, &text) else {
            return;
        };
        let mut tip = Tooltip::new("check-tooltip", head).max_width(400.);
        for line in lines {
            tip = tip.line(line);
        }
        if let Some(note) = note {
            tip = tip.note(note);
        }
        let tip = cx.new(|_| tip).into();
        if let Some(hover) = self.mark_hover.as_mut() {
            hover.tip = Some(tip);
        }
        cx.notify();
    }

    /// The tooltip of the mark under the mouse, while its mark is as it was.
    fn mark_tip(&self, cx: &App) -> Option<(AnyView, Point<Pixels>)> {
        let hover = self.mark_hover.as_ref()?;
        let tab = self.active_query()?;
        if tab.entity_id() != hover.tab {
            return None;
        }
        let (error, _) = tab.read(cx).checks().mark_of(&hover.range)?.error()?;
        (result::error_text(error) == hover.error)
            .then(|| Some((hover.tip.clone()?, hover.at)))
            .flatten()
    }

    /// The server's product for the tab: of its session, else of the tree's connection, else of
    /// the kind of connection.
    fn product_of(&self, tab: &QueryTab, cx: &App) -> String {
        tab.product(cx)
            .or_else(|| {
                let saved = self.sidebar.read(cx).connection(tab.connection()?)?;
                Some(Kind::of(saved).name().to_string())
            })
            .unwrap_or_default()
    }

    fn status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let collection = self.active_collection().map(|view| view.read(cx));
        let documents = self.active_documents().map(|view| view.read(cx));
        let read_from = collection
            .map(|view| view.collection().to_owned())
            .or_else(|| documents.map(|view| view.name().to_string()));
        // A table tab names its table where the editor's cursor would be, and a collection's its
        // collection.
        let table = self.active_table(cx).map(|tab| tab.read(cx));
        let guarded = table.is_some_and(|tab| tab.reads_guarded());
        let position: SharedString = match table.and_then(|tab| tab.table_relation()) {
            Some((namespace, relation, _)) if guarded => {
                t!("data.read_only", table = format!("{namespace}.{relation}")).into()
            }
            Some((namespace, relation, _)) => format!("{namespace}.{relation}").into(),
            None => match (&read_from, self.active_editor(cx)) {
                (Some(collection), _) => {
                    let edits = documents.is_some_and(|view| {
                        let saved = self.sidebar.read(cx).connection(view.connection());
                        !document_edits::only_reads(view, saved, cx)
                    });
                    match edits {
                        true => collection.clone().into(),
                        false => t!("data.read_only", table = collection).into(),
                    }
                }
                (None, Some(editor)) => {
                    let position = editor.read(cx).cursor_position();
                    t!(
                        "status.position",
                        line = position.line + 1,
                        column = position.character + 1
                    )
                    .into()
                }
                (None, None) => SharedString::default(),
            },
        };
        let query = self.active_query().map(|tab| tab.read(cx));
        let saved = self
            .active_connection(cx)
            .and_then(|id| self.sidebar.read(cx).connection(id));
        let (connection, session): (SharedString, Option<SharedString>) = match saved {
            None => (t!("status.no_connection").into(), None),
            Some(saved) => {
                let view = query
                    .map(|tab| tab.session_view())
                    .or_else(|| collection.map(|view| view.session_view()))
                    .or_else(|| documents.map(|view| view.session_view()));
                let server = match &view {
                    Some(SessionView::Connected(server)) => format!(
                        "{} {}",
                        server.product,
                        connect::short_version(&server.version)
                    ),
                    _ => Kind::of(saved).name().to_string(),
                };
                let config = &saved.config;
                let database = match &config.path {
                    Some(path) => Some(tab::file_name(path)),
                    None if config.kind.sql().is_none() => Some(connect::place_of(config)),
                    None => config.database.clone(),
                };
                let mut text = format!("{} {server}", saved.name);
                if let Some(database) = database {
                    text = format!("{text} · {database}");
                }
                let session = view.map(|view| match view {
                    SessionView::NotConnected => t!("status.not_connected").into(),
                    SessionView::Connecting => t!("status.connecting").into(),
                    SessionView::Connected(_) => t!("status.connected").into(),
                });
                (text.into(), session)
            }
        };
        let environment = saved
            .and_then(|saved| self.sidebar.read(cx).environment_of(saved))
            .map(|environment| environment.color);
        // A collection says it where the cursor's place would be.
        let read_only = read_from.is_none() && saved.is_some_and(|saved| saved.config.read_only);
        let untested = documents.is_some_and(|view| view.is_untested());
        let plain_text = query.is_some_and(|tab| tab.plain_text());
        // The commit mode and the transaction of a query tab.
        let transaction = query.zip(saved).map(|(tab, saved)| {
            let default = self.sidebar.read(cx).safety_of(saved).manual_commit;
            (
                tab.manual_commit(default),
                tab.transaction_bar(),
                tab.is_running() || tab.is_ending(),
            )
        });
        // An export whose result no longer shows goes on in the bar.
        let export = query
            .and_then(|tab| Some(tab).zip(tab.exporting()))
            .filter(|(tab, _)| !tab.export_in_view() || self.results_state == ResultsState::Hidden)
            .map(|(_, exporting)| exporting)
            .or_else(|| {
                let view = collection.filter(|view| !view.export_in_view())?;
                view.exporting()
            })
            .or_else(|| {
                let view = documents.filter(|view| !view.export_in_view())?;
                view.exporting()
            })
            .map(|exporting| (exporting.status_text(), exporting.stopping));
        // The statement at the cursor: its error, or why it was not checked.
        let check =
            query
                .and_then(|tab| tab.mark_at_cursor())
                .and_then(|mark| match &mark.verdict {
                    Verdict::Error { error, .. } => {
                        // A crowded bar cuts the error short; the tooltip keeps all of it.
                        let text = result::error_text(error).replace('\n', " ");
                        Some((true, SharedString::from(text.clone()), Some(text)))
                    }
                    verdict @ Verdict::NotChecked { .. } => Some((
                        false,
                        t!("check.not_checked").into(),
                        check::reason_text(verdict, saved.map_or("", |saved| &saved.name)),
                    )),
                    Verdict::Quiet => None,
                });
        // A Format note is about the text as it is now; it gives way at the next edit.
        let message = query
            .and_then(|tab| tab.note())
            .map(|note| (note.tone, note.text.clone()))
            .or_else(|| self.status.clone());
        h_flex()
            .id("status-bar")
            .test_support()
            .h(px(BAR_HEIGHT))
            .flex_none()
            .px(px(10.))
            .gap(px(12.))
            .bg(color(tokens.chrome))
            .border_t_1()
            .border_color(color(tokens.line))
            .text_size(px(TEXT_SM))
            .text_color(color(tokens.fg2))
            .when_some(environment, |bar, environment| {
                bar.child(
                    environments::dot(environment, 8., cx)
                        .id("status-environment")
                        .test_support()
                        .aria_label(environments::color_name(environment)),
                )
            })
            .child(
                div()
                    .id("status-connection")
                    .flex_none()
                    .test_support()
                    .aria_label(connection.clone())
                    .child(connection),
            )
            .when(untested, |bar| {
                bar.child(
                    h_flex()
                        .id("status-untested")
                        .flex_none()
                        .gap(px(4.))
                        .test_support()
                        .aria_label(t!("status.untested"))
                        .text_color(color(tokens.warn))
                        .child(Icon::new(Tone::Warn.icon()).size(px(ICON_SM)))
                        .child(t!("status.untested")),
                )
            })
            .when_some(session, |bar, session| {
                bar.child(
                    div()
                        .id("status-session")
                        .flex_none()
                        .test_support()
                        .aria_label(session.clone())
                        .child(session),
                )
            })
            .when(read_only, |bar| {
                bar.child(
                    h_flex()
                        .id("status-read-only")
                        .flex_none()
                        .gap(px(4.))
                        .test_support()
                        .aria_label(t!("status.read_only"))
                        .child(Icon::new(IconName::Lock).size(px(ICON_SM)))
                        .child(t!("status.read_only")),
                )
            })
            .when_some(transaction, |bar, (manual, state, busy)| {
                let mode: SharedString = if manual {
                    t!("transaction.manual_commit").into()
                } else {
                    t!("transaction.auto_commit").into()
                };
                bar.child(
                    div()
                        .relative()
                        .flex_none()
                        .child(
                            ui::button::off(
                                ui::picker::picker(
                                    "status-mode",
                                    Size::Small,
                                    self.mode_menu.is_some(),
                                    tokens.chrome,
                                    ui::listen(cx, |this: &mut Self, window, cx| {
                                        this.open_mode_menu(window, cx)
                                    }),
                                    cx,
                                ),
                                busy,
                            )
                            .accessibility_label(mode.clone())
                            .child(mode)
                            .child(ui::picker::chevron(cx)),
                        )
                        .when_some(self.mode_menu.as_ref(), |this, state| {
                            this.child(ui::menu::above(self.mode_menu(state, cx)))
                        }),
                )
                .children(state.map(|state| self.transaction_part(state, busy, cx)))
            })
            .when_some(message.as_ref(), |bar, (tone, text)| {
                // The bar's only Info is Testing…: a wait.
                let mark = match tone {
                    Tone::Info => ui::spinner::spinner(cx).into_any_element(),
                    tone => Icon::new(tone.icon())
                        .size(px(ICON_SM))
                        .flex_none()
                        .text_color(color(tone.color(tokens)))
                        .into_any_element(),
                };
                bar.child(
                    h_flex()
                        .id("status-message")
                        .min_w_0()
                        .gap(px(6.))
                        .test_support()
                        .aria_label(text.clone())
                        .child(mark)
                        .child(div().truncate().child(text.clone())),
                )
            })
            .child(div().flex_1())
            .when_some(export, |bar, (text, stopping)| {
                bar.child(
                    h_flex()
                        .id("status-export")
                        .min_w_0()
                        .gap(px(6.))
                        .test_support()
                        .aria_label(text.clone())
                        .child(ui::spinner::spinner(cx))
                        .child(div().truncate().child(text))
                        .child(result_view::export_cancel(
                            "status-export-cancel",
                            stopping,
                            cx,
                        )),
                )
            })
            .when(plain_text, |bar| {
                bar.child(
                    div()
                        .id("plain-text")
                        .flex_none()
                        .test_support()
                        .child(t!("status.plain_text")),
                )
            })
            .when_some(check, |bar, (error, text, reason)| {
                let tone = if error { tokens.err } else { tokens.fg2 };
                let icon = if error {
                    IconName::CircleX
                } else {
                    IconName::Info
                };
                bar.child(
                    h_flex()
                        .id("status-check")
                        .min_w_0()
                        .max_w(px(520.))
                        .gap(px(6.))
                        .text_color(color(tone))
                        .test_support()
                        .aria_label(text.clone())
                        .child(Icon::new(icon).size(px(ICON_SM)).flex_none())
                        .child(div().truncate().child(text))
                        .when(error, |this| {
                            this.cursor_pointer().on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| {
                                    if let Some(tab) = this.active_query().cloned() {
                                        tab.update(cx, |tab, cx| tab.go_to_mark(window, cx));
                                    }
                                },
                            ))
                        })
                        .when_some(reason, |this, reason| {
                            this.tooltip(
                                Tooltip::new("status-check-tooltip", reason)
                                    .max_width(400.)
                                    .build(),
                            )
                        }),
                )
            })
            .child(
                div()
                    .id("cursor-position")
                    .flex_none()
                    .test_support()
                    .aria_label(position.clone())
                    .child(position),
            )
    }
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _doing = watchdog::doing("render the main window");
        crate::frames::drawn();
        let held = self.dialog_open();
        self.toasts.update(cx, |toasts, _| toasts.hold(held));
        let menu_connection = self.menu_connection(window, cx);
        let shown = self.menu_shown(menu_connection.as_ref(), window, cx);
        let row_lists = menu_row::in_window(cx).then(|| menu_bar::lists(&shown, System::Linux));
        if self.menu_shown.as_ref() != Some(&shown) {
            self.menu_shown = Some(shown.clone());
            cx.defer(move |cx| {
                let _doing = watchdog::doing("set the menu bar");
                cx.set_menus(menu_bar::menus(&shown));
            });
        }
        let can = self.menu_can(menu_connection.as_ref(), window, cx);
        let row = row_lists.map(|lists| {
            // The close button asks first, as Quit does.
            let close = ui::listen(cx, |this: &mut Self, window, cx| {
                if this.request_quit(false, window, cx) {
                    window.remove_window();
                }
            });
            menu_row::Row::new(&self.menu_row, lists, close)
        });
        self.result_footer.set(false);
        self.follow_cell(window, cx);
        self.sync_canvas(cx);
        let tokens = tokens(cx);
        let editor = self.active_editor(cx);
        let find = self.active_find(cx);
        let query = self.active_query().cloned();
        let table = self.active_table(cx).cloned();
        let collection = self.active_collection().cloned();
        let documents = self.active_documents().cloned();
        let query = query.filter(|_| table.is_none());
        let band = query.as_ref().and_then(|tab| tab.read(cx).band());
        let band_color = color(tokens.run);
        // A table tab has no editor: its page takes the whole area, with no splitter.
        let state = query.as_ref().map(|_| self.results_state);
        let maximized = state == Some(ResultsState::Maximized);
        if maximized
            && editor
                .as_ref()
                .is_some_and(|editor| editor.focus_handle(cx).contains_focused(window, cx))
        {
            window.focus(&self.results_focus, cx);
        }
        let drawn = self.drawn.clone();
        // The find bar takes its room from the editor, which keeps its three lines.
        let find_height = find.as_ref().map_or(px(0.), |find| find.read(cx).height());
        let editor_min = Self::editor_min(cx) + find_height;
        // A table tab and a collection show their page in place of the editor.
        let editing = editor.zip(find).filter(|_| !maximized && query.is_some());
        let main = v_flex()
            .id("main")
            .relative()
            .size_full()
            .min_w_0()
            .child(self.tab_bar(window, cx))
            .when_some(table.clone(), |this, tab| {
                this.child(table_tab::strip(&tab, self.value_panel_open, cx))
                    .child(self.table_page(&tab, window, cx))
            })
            .when_some(collection, |this, view| {
                this.child(collection_tab::strip(&view, self.value_panel_open, cx))
                    .child(self.collection_page(&view, window, cx))
            })
            .when_some(documents, |this, view| {
                this.child(documents_tab::strip(&view, self.value_panel_open, cx))
                    .child(self.documents_page(&view, window, cx))
            })
            .when_some(editing, |this, (editor, find)| {
                this.child(
                    v_flex()
                        .id("editor-area")
                        .test_support()
                        .relative()
                        .map(|this| match state {
                            Some(ResultsState::Normal) => {
                                this.h(self.editor_height).flex_shrink(1.).min_h(editor_min)
                            }
                            _ => this.flex_1().min_h_0(),
                        })
                        .bg(color(tokens.bg))
                        .child(
                            canvas(|_, _, _| {}, {
                                let drawn = drawn.clone();
                                move |area, _, _, _| drawn.set((area.size.height, drawn.get().1))
                            })
                            .absolute()
                            .size_full(),
                        )
                        .when(find.read(cx).is_open(), |this| this.child(find.clone()))
                        .child(
                            div()
                                .id("editor-pane")
                                .test_support()
                                .relative()
                                .flex_1()
                                .min_h_0()
                                .child(
                                    canvas(|_, _, _| {}, {
                                        let editor = editor.clone();
                                        move |area, _, window, cx| {
                                            if let Some(band) = band_bounds(&editor, band, area, cx)
                                            {
                                                window.paint_quad(fill(band, band_color));
                                            }
                                        }
                                    })
                                    .absolute()
                                    .size_full(),
                                )
                                .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                                    this.suggestion_key(SuggestionKey::Step(-1), window, cx)
                                }))
                                .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                                    this.suggestion_key(SuggestionKey::Step(1), window, cx)
                                }))
                                .capture_action(cx.listener(|this, _: &MovePageUp, window, cx| {
                                    this.suggestion_key(SuggestionKey::Step(-PAGE), window, cx)
                                }))
                                .capture_action(cx.listener(
                                    |this, _: &MovePageDown, window, cx| {
                                        this.suggestion_key(SuggestionKey::Step(PAGE), window, cx)
                                    },
                                ))
                                .capture_action(cx.listener(|this, enter: &Enter, window, cx| {
                                    if !enter.secondary && !enter.shift {
                                        this.suggestion_key(SuggestionKey::Enter, window, cx)
                                    }
                                }))
                                .capture_action(cx.listener(
                                    |this, _: &IndentInline, window, cx| {
                                        this.suggestion_key(SuggestionKey::Accept, window, cx)
                                    },
                                ))
                                .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                                    this.suggestion_key(SuggestionKey::Close, window, cx)
                                }))
                                .child(
                                    Editor::new(&editor)
                                        .appearance(false)
                                        .h_full()
                                        .font_family(theme::code_font(cx))
                                        .text_size(px(theme::code_text(cx)))
                                        .line_height(px(theme::editor_line(cx)))
                                        .context_menu({
                                            let this = cx.entity().downgrade();
                                            move |menu, window, cx| {
                                                let position = window.mouse_position();
                                                let _ = this.update(cx, |this, cx| {
                                                    this.open_editor_menu(position, window, cx)
                                                });
                                                // Empty: the menu is drawn by the window, not the OS.
                                                menu
                                            }
                                        }),
                                )
                                .child(self.mark_canvas(cx)),
                        ),
                )
            })
            .when_some(query.clone(), |this, tab| {
                this.child(self.results(&tab, cx))
            })
            .when(state == Some(ResultsState::Normal), |this| {
                this.child(self.editor_splitter(editor_min, cx))
            })
            .child(
                canvas(|_, _, _| {}, {
                    let drawn = drawn.clone();
                    move |area, _, _, _| drawn.set((drawn.get().0, area.size.height))
                })
                .absolute()
                .size_full(),
            )
            .children(
                query
                    .or_else(|| table.clone())
                    .and_then(|tab| self.suggestions(&tab, window, cx)),
            )
            .children(
                self.editor_menu
                    .as_ref()
                    .map(|(position, state)| self.editor_menu(*position, state, cx)),
            )
            .children(self.key_menu.as_ref().map(|menu| self.key_menu(menu, cx)));

        // Over the connection dialog: Manage…, and the question before its Save.
        let top = if let Some((dialog, _)) = &self.settings_dialog {
            Some(dialog::overlay(dialog.clone(), cx))
        } else if self.connection_dialog.is_some()
            && let Some(ask) = &self.asking
        {
            let panel = self.ask_dialog(ask, window, cx);
            Some(dialog::overlay(panel, cx))
        } else {
            None
        };
        let on_top = top.map(|top| {
            div()
                .id("dialog-layer")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .child(top)
        });
        let overlay = if let Some((connection_dialog, _)) = &self.connection_dialog {
            Some(dialog::overlay(connection_dialog.clone(), cx))
        } else if let Some(open) = &self.export_dialog {
            Some(dialog::overlay(open.dialog.clone(), cx))
        } else if let Some((tables_dialog, _)) = &self.tables_dialog {
            Some(dialog::overlay(tables_dialog.clone(), cx))
        } else if let Some(run) = &self.tables_shown {
            Some(dialog::overlay(run.clone(), cx))
        } else if let Some((copy_dialog, _)) = &self.copy_dialog {
            Some(dialog::overlay(copy_dialog.clone(), cx))
        } else if let Some(run) = &self.copy_shown {
            Some(dialog::overlay(run.clone(), cx))
        } else if let Some((import_dialog, _)) = &self.import_dialog {
            Some(dialog::overlay(import_dialog.clone(), cx))
        } else if let Some((history_dialog, _)) = &self.history_dialog {
            Some(dialog::overlay(history_dialog.clone(), cx))
        } else if let Some(saved) = &self.deleting {
            let panel = self.delete_dialog(saved, cx);
            Some(dialog::overlay(panel, cx))
        } else if let Some(question) = &self.deleting_folder {
            let panel = self.delete_folder_dialog(question, cx);
            Some(dialog::overlay(panel, cx))
        } else if let Some((move_dialog, _)) = &self.move_dialog {
            Some(dialog::overlay(move_dialog.clone(), cx))
        } else if let Some((link_dialog, _)) = &self.link_dialog {
            Some(dialog::overlay(link_dialog.clone(), cx))
        } else if let Some((bulk_dialog, _)) = &self.bulk_dialog {
            Some(dialog::overlay(bulk_dialog.clone(), cx))
        } else if let Some((index_dialog, _)) = &self.index_dialog {
            Some(dialog::overlay(index_dialog.clone(), cx))
        } else if let Some((drop_index_dialog, _)) = &self.drop_index_dialog {
            Some(dialog::overlay(drop_index_dialog.clone(), cx))
        } else if let Some((new_collection_dialog, _)) = &self.new_collection_dialog {
            Some(dialog::overlay(new_collection_dialog.clone(), cx))
        } else if let Some((drop_collection_dialog, _)) = &self.drop_collection_dialog {
            Some(dialog::overlay(drop_collection_dialog.clone(), cx))
        } else if let Some(licenses) = &self.about {
            let panel = self.about_dialog(licenses.clone(), cx);
            Some(dialog::overlay(panel, cx))
        } else {
            self.asking.as_ref().map(|ask| {
                let panel = self.ask_dialog(ask, window, cx);
                dialog::overlay(panel, cx)
            })
        };
        let lift = if self.result_footer.get() {
            BAR_HEIGHT
        } else {
            0.
        };
        self.toasts.update(cx, |toasts, _| toasts.lift(lift));

        v_flex()
            .relative()
            .size_full()
            .bg(color(tokens.bg))
            .text_color(color(tokens.fg))
            .text_size(px(theme::FONT_SIZE))
            .track_focus(&self.root_focus)
            .when(row.is_some(), |this| {
                menu_row::keys(this, &self.menu_row).on_modifiers_changed(cx.listener(
                    |this, event: &ModifiersChangedEvent, _, cx| {
                        let modifiers = event.modifiers;
                        this.menu_row
                            .update(cx, |row, cx| row.set_modifiers(modifiers, cx));
                    },
                ))
            })
            .on_action(cx.listener(|this, _: &Quit, window, cx| {
                this.request_quit(true, window, cx);
            }))
            .on_action(|_: &Minimize, window, _| window.minimize_window())
            // Not in the menu bar: these keep their own checks.
            .on_action(cx.listener(|this, _: &Tab1, window, cx| this.go_to_nth(0, window, cx)))
            .on_action(cx.listener(|this, _: &Tab2, window, cx| this.go_to_nth(1, window, cx)))
            .on_action(cx.listener(|this, _: &Tab3, window, cx| this.go_to_nth(2, window, cx)))
            .on_action(cx.listener(|this, _: &Tab4, window, cx| this.go_to_nth(3, window, cx)))
            .on_action(cx.listener(|this, _: &Tab5, window, cx| this.go_to_nth(4, window, cx)))
            .on_action(cx.listener(|this, _: &Tab6, window, cx| this.go_to_nth(5, window, cx)))
            .on_action(cx.listener(|this, _: &Tab7, window, cx| this.go_to_nth(6, window, cx)))
            .on_action(cx.listener(|this, _: &Tab8, window, cx| this.go_to_nth(7, window, cx)))
            .on_action(cx.listener(|this, _: &LastTab, window, cx| {
                if !this.tabs.is_empty() {
                    let last = tab_groups::last(&this.keys(cx), this.active);
                    this.go_to_tab(last, window, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &ReplaceAll, window, cx| {
                this.find(|find, window, cx| find.replace_all(window, cx), window, cx)
            }))
            .on_action(cx.listener(|this, _: &GoBack, window, cx| this.go_back(window, cx)))
            // The menu bar's commands: bound only while they can do something.
            .when(can.window, |this| {
                this.on_action(cx.listener(|this, _: &NewConnection, window, cx| {
                    this.open_connection_dialog(None, None, window, cx)
                }))
                .when(can.new_folder, |this| {
                    this.on_action(
                        cx.listener(|this, _: &NewFolder, window, cx| this.new_folder(window, cx)),
                    )
                })
                .on_action(cx.listener(|this, _: &NewTab, window, cx| {
                    let connection = this.active_connection(cx);
                    this.new_draft(connection, window, cx);
                }))
                .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                    this.ask_close(this.active, window, cx)
                }))
                .on_action(cx.listener(|this, _: &OpenFile, window, cx| this.open_file(window, cx)))
                .on_action(
                    cx.listener(|this, _: &ShowHistory, window, cx| this.show_history(window, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &ShowAbout, window, cx| this.open_about(window, cx)),
                )
                .on_action(cx.listener(|this, _: &ShowSettings, window, cx| {
                    let select = this
                        .active_connection(cx)
                        .and_then(|id| this.sidebar.read(cx).connection(id))
                        .and_then(|saved| saved.environment);
                    this.open_settings(Page::Appearance, select, window, cx)
                }))
                .on_action(cx.listener(|this, _: &ShowShortcuts, window, cx| {
                    this.open_settings(Page::Shortcuts, None, window, cx)
                }))
                .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
                    this.toggle_sidebar(window, cx)
                }))
                .on_action(|_: &Zoom, window, _| window.zoom_window())
            })
            .when(can.text, |this| {
                this.on_action(
                    cx.listener(|this, _: &SaveFile, window, cx| this.save(false, window, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &SaveFileAs, window, cx| this.save_as(false, window, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &FormatSql, window, cx| this.format_sql(window, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &HideResults, window, cx| this.hide_results(window, cx)),
                )
                .on_action(cx.listener(|this, _: &MaximizeResults, window, cx| {
                    this.maximize_results(window, cx)
                }))
            })
            .when(can.export, |this| {
                this.on_action(
                    cx.listener(|this, _: &ExportResult, window, cx| this.open_export(window, cx)),
                )
            })
            .when(can.export_tables, |this| {
                this.on_action(cx.listener(|this, _: &ExportTables, window, cx| {
                    this.export_tables_of_menu(window, cx)
                }))
            })
            .when(can.copy_tables, |this| {
                this.on_action(cx.listener(|this, _: &CopyTables, window, cx| {
                    this.copy_tables_of_menu(window, cx)
                }))
            })
            .when(can.change_all, |this| {
                this.on_action(cx.listener(|this, _: &UpdateAll, window, cx| {
                    this.ask_change_all(false, window, cx)
                }))
                .on_action(cx.listener(|this, _: &DeleteAll, window, cx| {
                    this.ask_change_all(true, window, cx)
                }))
            })
            .when(can.value_panel, |this| {
                this.on_action(cx.listener(|this, _: &ToggleValuePanel, window, cx| {
                    this.toggle_value_panel(window, cx)
                }))
            })
            .when(can.find, |this| {
                this.on_action(cx.listener(|this, _: &Find, window, cx| {
                    this.find(|find, window, cx| find.show(false, window, cx), window, cx)
                }))
                .on_action(cx.listener(|this, _: &ShowReplace, window, cx| {
                    this.find(|find, window, cx| find.show(true, window, cx), window, cx)
                }))
            })
            .when(can.find_again, |this| {
                this.on_action(cx.listener(|this, _: &FindNext, window, cx| {
                    this.find(|find, _, cx| find.step(true, cx), window, cx)
                }))
                .on_action(cx.listener(|this, _: &FindPrevious, window, cx| {
                    this.find(|find, _, cx| find.step(false, cx), window, cx)
                }))
            })
            .when(can.run, |this| {
                this.on_action(cx.listener(|this, _: &RunStatement, window, cx| {
                    this.run(RunMode::Statement, window, cx)
                }))
            })
            .when(can.run_script, |this| {
                this.on_action(cx.listener(|this, _: &RunScript, window, cx| {
                    this.run(RunMode::Script, window, cx)
                }))
            })
            .when(can.cancel, |this| {
                this.on_action(cx.listener(|this, _: &CancelRun, _, cx| this.cancel(cx)))
            })
            .when(can.suggestions, |this| {
                this.on_action(cx.listener(|this, _: &ShowSuggestions, window, cx| {
                    this.show_suggestions(window, cx)
                }))
            })
            .when(can.commit_mode, |this| {
                this.on_action(cx.listener(|this, _: &AutoCommit, window, cx| {
                    this.choose_mode(false, window, cx)
                }))
                .on_action(cx.listener(|this, _: &ManualCommit, window, cx| {
                    this.choose_mode(true, window, cx)
                }))
            })
            .when(can.commit, |this| {
                this.on_action(cx.listener(|this, _: &Commit, _, cx| this.end_from_bar(true, cx)))
            })
            .when(can.rollback, |this| {
                this.on_action(
                    cx.listener(|this, _: &Rollback, _, cx| this.end_from_bar(false, cx)),
                )
            })
            .when(can.connection, |this| {
                this.on_action(cx.listener(|this, _: &TestConnection, window, cx| {
                    this.on_menu_connection(Self::test_connection, window, cx)
                }))
                .on_action(cx.listener(|this, _: &EditConnection, window, cx| {
                    this.on_menu_connection(
                        |this, saved, window, cx| {
                            this.open_connection_dialog(Some(saved), None, window, cx)
                        },
                        window,
                        cx,
                    )
                }))
                .on_action(cx.listener(|this, _: &DeleteConnection, window, cx| {
                    this.on_menu_connection(Self::ask_delete, window, cx)
                }))
                .on_action(cx.listener(
                    |this, _: &DuplicateConnection, window, cx| {
                        this.on_menu_connection(Self::duplicate, window, cx)
                    },
                ))
            })
            .when(can.move_to_folder, |this| {
                this.on_action(cx.listener(|this, _: &MoveToFolder, window, cx| {
                    let mut ids = this.menu_group(window, cx).to_vec();
                    if ids.is_empty() {
                        ids.extend(this.menu_connection(window, cx).map(|saved| saved.id));
                    }
                    let keys = ids.into_iter().map(tree::NodeKey::Connection).collect();
                    this.open_move(keys, window, cx)
                }))
            })
            .when(can.refresh, |this| {
                this.on_action(cx.listener(|this, _: &RefreshConnection, window, cx| {
                    if let Some(saved) = this.menu_connection(window, cx) {
                        this.sidebar
                            .update(cx, |sidebar, cx| sidebar.refresh_connection(saved.id, cx));
                    }
                }))
            })
            .when(can.disconnect, |this| {
                this.on_action(cx.listener(|this, _: &DisconnectConnection, window, cx| {
                    this.on_menu_connection(
                        |this, saved, window, cx| this.ask_disconnect(saved.id, window, cx),
                        window,
                        cx,
                    )
                }))
            })
            .when(can.switch_tab, |this| {
                this.on_action(
                    cx.listener(|this, _: &NextTab, window, cx| this.select_tab(1, window, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &PreviousTab, window, cx| {
                        this.select_tab(-1, window, cx)
                    }),
                )
            })
            .children(row)
            .child(
                v_flex()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(self.toolbar(window, cx))
                    .children(self.notices(cx))
                    .child(
                        h_flex()
                            .id("body")
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .items_stretch()
                            .on_drag_move(cx.listener(
                                |this, event: &DragMoveEvent<ui::splitter::Drag>, _, cx| {
                                    let position = event.event.position;
                                    if let Some((from, width)) = this.splitting {
                                        let width = (width + position.x - from)
                                            .clamp(px(SIDEBAR_MIN), px(SIDEBAR_MAX));
                                        if width != this.sidebar_width {
                                            this.sidebar_width = width;
                                            cx.notify();
                                        }
                                    } else if let Some((from, height, most)) = this.splitting_editor
                                    {
                                        let least = Self::editor_min(cx);
                                        let height =
                                            (height + position.y - from).min(most).max(least);
                                        if height != this.editor_height {
                                            this.editor_height = height;
                                            cx.notify();
                                        }
                                    } else if let Some((from, height, most)) =
                                        this.splitting_pipeline
                                    {
                                        let least = Self::editor_min(cx);
                                        let height =
                                            (height + position.y - from).min(most).max(least);
                                        if height != this.pipeline_height {
                                            this.pipeline_height = height;
                                            cx.notify();
                                        }
                                    } else if let Some((from, width)) = this.splitting_panel {
                                        let least = px(value_panel::MIN_WIDTH);
                                        let most = (this.value_row.get() / 2.).max(least);
                                        let width =
                                            (width - (position.x - from)).min(most).max(least);
                                        if width != this.value_panel_width {
                                            this.value_panel_width = width;
                                            cx.notify();
                                        }
                                    }
                                },
                            ))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.end_split(cx)),
                            )
                            .on_mouse_up_out(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.end_split(cx)),
                            )
                            .when(self.show_sidebar, |body| {
                                body.child(
                                    div()
                                        .w(self.sidebar_width)
                                        .h_full()
                                        .flex_none()
                                        .child(self.sidebar.clone()),
                                )
                                .child(ui::splitter::line(cx))
                            })
                            .child(div().flex_1().min_w_0().h_full().child(main))
                            .when(self.show_sidebar, |body| {
                                let dragging = self.splitting.is_some() && cx.has_active_drag();
                                let press =
                                    ui::listen_with(cx, |this: &mut Self, x: Pixels, _, cx| {
                                        this.splitting = Some((x, this.sidebar_width));
                                        cx.notify();
                                    });
                                body.child(ui::splitter::grab(
                                    "sidebar-splitter",
                                    self.sidebar_width,
                                    dragging,
                                    move |x, window, cx| press(x, window, cx),
                                    cx,
                                ))
                            }),
                    )
                    .child(self.status_bar(cx))
                    .children(overlay)
                    .children(on_top)
                    .child(self.toasts.clone())
                    .children(self.trusting.as_ref().map(|trusting| {
                        div()
                            .id("trust-layer")
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                            .child(dialog::overlay(trusting.dialog.clone(), cx))
                    })),
            )
    }
}

/// The band of the statement at the cursor across the editor, behind the text (the editor's own
/// fills stop where each line's text ends). Only its visible lines: the editor lays out no others.
fn band_bounds(
    editor: &Entity<EditorState>,
    band: Option<Arc<Band>>,
    area: Bounds<Pixels>,
    cx: &App,
) -> Option<Bounds<Pixels>> {
    let band = band?;
    let editor = editor.read(cx);
    let rows = editor.visible_row_range().filter(|rows| !rows.is_empty())?;
    let lines = editor.display_map();
    let from = band.line.max(lines.display_row_to_buffer_line(rows.start));
    let to = band
        .last_line()
        .min(lines.display_row_to_buffer_line(rows.end - 1));
    if from > to {
        return None;
    }
    let start = band.starts[from - band.line];
    let end = match band.starts.get(to - band.line + 1) {
        Some(next) => next - 1,
        None => band.end,
    };
    let lines = editor.range_to_bounds(&(start..end))?;
    let top = lines.top().max(area.top());
    let bottom = lines.bottom().min(area.bottom());
    (top < bottom).then(|| {
        Bounds::from_corners(
            point((lines.left() - px(8.)).max(area.left()), top),
            point(area.right(), bottom),
        )
    })
}

/// Closes every session and metadata connection, waiting until `deadline` at most.
fn close_all(
    sessions: Vec<SessionHandle>,
    catalogs: Vec<Metadata>,
    readers: Vec<Reader>,
    runtime: &tokio::runtime::Handle,
    deadline: Instant,
) {
    let mut closing: Vec<_> = sessions
        .into_iter()
        .map(|session| {
            runtime.spawn(async move {
                let _ = session.close().await;
            })
        })
        .collect();
    closing.extend(catalogs.into_iter().map(|metadata| {
        runtime.spawn(async move {
            let _ = metadata.close().await;
        })
    }));
    closing.extend(
        readers
            .into_iter()
            .map(|reader| runtime.spawn(reader.stop())),
    );
    let within = deadline.saturating_duration_since(Instant::now());
    runtime.block_on(async move {
        let _ = tokio::time::timeout(within, async move {
            for close in closing {
                let _ = close.await;
            }
        })
        .await;
    });
}

fn workspace_of(cx: &App) -> Option<Arc<qd_store::Workspace>> {
    cx.try_global::<Workspaces>()
        .and_then(|workspaces| workspaces.workspace.clone())
}

/// The start of the SQL for the question before closing: its first line with text, cut short.
fn preview(text: &str) -> String {
    const LIMIT: usize = 60;
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let more = text.trim().len() > line.len();
    match line.char_indices().nth(LIMIT) {
        Some((at, _)) => format!("{} …", line[..at].trim_end()),
        None if more => format!("{line} …"),
        None => line.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::preview;

    #[test]
    fn the_preview_is_the_first_line() {
        assert_eq!(
            preview("\n  select * from orders where status = 'refunded'\n  order by id;"),
            "select * from orders where status = 'refunded' …"
        );
        assert_eq!(preview("select 1;"), "select 1;");
        assert_eq!(preview(&"x".repeat(70)), format!("{} …", "x".repeat(60)));
    }
}
