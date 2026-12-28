//! Saved connections, and the schema tree under each, with the saved queries of each, in folders.

pub(crate) mod readers;
mod unreadable;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::SystemTime;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{self, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{CollectionName, DocumentCollection, DocumentIndex, Error, RelationKind, SshRoute};
use qd_engine::{Catalog, Load, Metadata, Node};
use qd_store::{
    CollectionPage, ConnectionFolder, ConnectionId, ConnectionStore, DocumentsPage, Environment,
    FolderId, Listing, PropertiesPart, QueryId, Safety, SavedConnection, TablePage,
};
use rust_i18n::t;
use tokio::sync::watch;

use crate::RefreshConnection;
use crate::bridge::EngineBridge;
use crate::catalogs::Catalogs;
use crate::connect;
use crate::connection_dialog::Kind;
use crate::dialog::{self, Dismiss};
use crate::environments;
use crate::export_tables::Start;
use crate::folders;
use crate::picked::Picked;
use crate::queries;
use crate::settings::{self, AppSettings};
use crate::sidebar::readers::ReadTree;
use crate::sidebar::unreadable::Trouble;
use crate::table_parts;
use crate::table_tab::OpenTable;
use crate::theme::{self, HIT, ICON, ICON_SM, TEXT_SM, TEXT_XS, color, tokens};
use crate::tree::{
    self, Draft, Group, Line, NodeKey, NotLoaded, Note, Part, Phase, QueryItem, Row, Source,
    TableOrder, Wait, Want,
};
use crate::tree_drag::{self, Drag, DragLabel, DraggedTable, Over, Press, RowDrag};
use crate::ui;
use crate::ui::menu::{MenuItem, MenuState};
use crate::ui::tooltip::Tooltip;
use crate::watchdog;
use crate::workspace::Workspaces;

/// The key context of the tree: arrows, `Enter`, `Cmd+R`, `Cmd+C`, `Cmd+F`.
pub const TREE_CONTEXT: &str = "SchemaTree";

actions!(
    tree,
    [
        SelectPrevious,
        SelectNext,
        OpenNode,
        CloseNode,
        ActivateNode,
        CopyName,
        FilterTree,
    ]
);

/// 16 rather than 14 since the arrow's target grew to 24.
const INDENT: f32 = 16.;

/// A row's height under the last one, however long the tree: pressing there unpicks the row.
const SPACE_UNDER: f32 = 24.;

/// The least room a row's note shows in, its gap of 10 included: two letters and `…`.
const NOTE_LEAST: f32 = 36.;

/// The saved connections, shared by the views. Absent when there is no config directory.
pub struct Connections(pub Arc<ConnectionStore>);

impl Global for Connections {}

/// What the sidebar asks the window to do.
pub enum SidebarEvent {
    /// New Connection…, in this folder or at the top.
    New(Option<FolderId>),
    /// A click on a connection's row: the window opens the connection's group of tabs.
    Pressed(ConnectionId),
    /// Double-click, or New Query Tab in the menu: a new tab on this connection.
    NewTab(SavedConnection),
    Edit(SavedConnection),
    Test(SavedConnection),
    /// Disconnect in the menu, or a click on the green plug.
    Disconnect(SavedConnection),
    Delete(SavedConnection),
    /// Duplicate of a connection's menu.
    Duplicate(SavedConnection),
    /// Move to Folder… of a connection's or a folder's menu: the rows it moves.
    MoveToFolder(Vec<NodeKey>),
    /// Connections, or one folder, dropped on a folder or out of all of them.
    Dropped(Vec<NodeKey>, Option<FolderId>),
    /// Delete Folder… of a folder's menu.
    DeleteFolder(FolderId),
    /// A folder opened or closed, or went: the window keeps the open ones.
    OpenFolders,
    /// A folder could not be saved: the words for the status bar.
    Failed(SharedString),
    /// Copy Name put the name on the clipboard.
    CopiedName,
    /// Select Rows of a table or view: a new query running `sql`.
    SelectRows(SavedConnection, String),
    /// Double-click or `Enter` on a table, a view or a row under one; Open Table, Open Properties,
    /// View DDL, Open <table>: its table tab.
    OpenTable(OpenTable),
    /// Double-click or `Enter` on a collection, Open Collection or Open Properties: its tab.
    OpenCollection(SavedConnection, String, CollectionPage),
    /// The same for a collection of documents, or a view of one.
    OpenDocuments(SavedConnection, CollectionName, DocumentsPage),
    /// Export Collection… of a collection of documents, or of a view.
    ExportCollection(SavedConnection, CollectionName),
    /// Create Index… of the indexes of a collection of documents, and Drop Index… of one of them.
    ChangeIndexes {
        connection: ConnectionId,
        name: CollectionName,
        collection: DocumentCollection,
        drops: Option<DocumentIndex>,
    },
    /// New Collection… of this database.
    NewCollection(SavedConnection, String),
    /// Drop Collection… of a collection of documents, or Drop View….
    DropCollection(SavedConnection, CollectionName, DocumentCollection),
    /// Import CSV… of a table. `metadata` reads its columns.
    ImportCsv {
        saved: SavedConnection,
        metadata: Metadata,
        namespace: String,
        table: String,
        /// As Select Rows writes it.
        in_sql: String,
    },
    /// Export Tables… of a schema or its Tables branch, Export Table… of a table.
    ExportTables {
        saved: SavedConnection,
        metadata: Metadata,
        start: Start,
    },
    /// Copy Tables To… of a schema or its Tables branch, Copy Table To… of a table.
    CopyTables {
        saved: SavedConnection,
        metadata: Metadata,
        start: Start,
    },
    /// Open of a saved query: double-click, `Enter` or its menu.
    OpenQuery(QueryId),
    /// Rename… of a query, done in place: the name as typed, cleaned.
    RenameQuery(QueryId, String),
    SaveQueryToFile(QueryId),
    DeleteQuery(QueryId),
}

/// What runs in the background and keeps the other of Export Tables and Copy Tables off: one at a
/// time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Busy {
    Exporting,
    Copying,
}

pub struct Sidebar {
    /// `None` until `connections.toml` is read; the last ones read while it cannot be.
    connections: Option<Vec<ConnectionRow>>,
    /// Why `connections.toml` cannot be read, in place of the tree.
    unreadable: Option<Trouble>,
    /// The entries of it that cannot, over the tree.
    skipped: Option<Trouble>,
    busy: Option<Busy>,
    /// In file order.
    environments: Vec<Environment>,
    /// In file order.
    folders: Vec<ConnectionFolder>,
    /// The connections inside each folder, its folders' included, for the plug of a closed one.
    members: HashMap<FolderId, Vec<ConnectionId>>,
    picked: Picked,
    /// The press a drag would start from, until the next one.
    press: Option<Press>,
    drag: Option<Drag>,
    /// The connection whose tables the canvas in front takes: only they can be dragged.
    canvas: Option<ConnectionId>,
    open: HashSet<NodeKey>,
    /// Namespaces opened before: their Tables group opens with them only the first time.
    visited: HashSet<NodeKey>,
    trees: HashMap<ConnectionId, ConnectionTree>,
    /// The same of the databases without SQL.
    readers: HashMap<ConnectionId, ReadTree>,
    /// The collections of documents the app is writing to: they can't be dropped meanwhile.
    writing: HashSet<(ConnectionId, CollectionName)>,
    /// The row of a collection just made, until it was read and is in view.
    shows: Option<NodeKey>,
    /// Titles of the tabs holding a session of each connection, in tab order.
    users: HashMap<ConnectionId, Vec<SharedString>>,
    /// The marks follow every metadata connection, opened by the tree or by a tab's run.
    watching: HashMap<ConnectionId, (watch::Receiver<u64>, Task<()>)>,
    /// The mark just clicked shows no tooltip until the pointer leaves it.
    quiet_mark: Option<ConnectionId>,
    rows: Vec<Row>,
    list: ListState,
    filter: Option<Filter>,
    menu: Option<Menu>,
    focus: FocusHandle,
    /// The saved queries as the tree shows them, read again after each write.
    queries: tree::Queries,
    /// The first line of each query's text, for its tooltip, as of its last change.
    first_lines: HashMap<QueryId, (SystemTime, Arc<str>)>,
    reading_lines: Option<Task<()>>,
    /// A query's name edited in place.
    renaming: Option<Renaming>,
    /// The name of a new folder, or of one renamed, edited in place.
    naming: Option<Naming>,
    /// Of the Tables branch of every connection, from `settings.toml`.
    order: TableOrder,
    _listing: Option<Task<()>>,
    _catalogs: Subscription,
    _queries: Subscription,
    _settings: Subscription,
}

/// Rename… of a query: `Enter` or a click elsewhere keeps the name, `Esc` drops it.
struct Renaming {
    query: QueryId,
    input: Entity<InputState>,
    _subscription: Subscription,
}

/// New Folder and Rename… of a folder: `Enter` or a click elsewhere keeps the name, `Esc` drops it;
/// a name the store refuses keeps the field open, with why under it.
struct Naming {
    /// `None`: a new folder.
    folder: Option<FolderId>,
    parent: Option<FolderId>,
    /// The rows picked before, picked again when a new folder is dropped.
    before: Picked,
    /// What a new folder's field started with: its row stands where that name goes.
    start: String,
    input: Entity<InputState>,
    problem: Option<String>,
    _subscription: Subscription,
}

impl Naming {
    /// The row of the field.
    fn key(&self) -> NodeKey {
        match self.folder {
            Some(id) => NodeKey::Folder(id),
            None => NodeKey::NewFolder(self.parent),
        }
    }
}

struct ConnectionRow {
    saved: SavedConnection,
    name: SharedString,
    kind: SharedString,
}

/// The metadata of one connection, as far as the tree got with it.
struct ConnectionTree {
    metadata: Metadata,
    phase: Phase,
    /// Errors of reads the cache does not keep, by the node that shows them.
    errors: HashMap<NodeKey, Arc<str>>,
    /// Reads asked for and not answered, so a redraw does not ask twice.
    asked: HashSet<Want>,
    /// Waiting for the connection to open.
    queued: Vec<Job>,
    /// The default schema opens after the first read of the schemas.
    open_default: bool,
    /// By the node that shows the result and the read: the triggers and the limits on them show in
    /// the same place.
    jobs: HashMap<(NodeKey, Option<Want>), Task<()>>,
    connecting: Option<Task<()>>,
    _changes: Task<()>,
}

enum Job {
    Read(Want),
    Refresh(Node, NodeKey),
}

struct Filter {
    input: Entity<InputState>,
    pattern: String,
    /// What is not read yet, which the filter cannot search.
    not_loaded: NotLoaded,
    _subscription: Subscription,
}

/// The right-click menu of one node, or of the space under the tree.
struct Menu {
    key: Option<NodeKey>,
    /// The connections picked together, when the node is one of them.
    group: Vec<ConnectionId>,
    position: Point<Pixels>,
    state: Entity<MenuState>,
}

impl EventEmitter<SidebarEvent> for Sidebar {}

impl Sidebar {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut sidebar = Self {
            connections: None,
            unreadable: None,
            skipped: None,
            busy: None,
            environments: Vec::new(),
            folders: Vec::new(),
            members: HashMap::new(),
            picked: Picked::default(),
            press: None,
            drag: None,
            canvas: None,
            open: HashSet::new(),
            visited: HashSet::new(),
            trees: HashMap::new(),
            readers: HashMap::new(),
            writing: HashSet::new(),
            shows: None,
            users: HashMap::new(),
            watching: HashMap::new(),
            quiet_mark: None,
            rows: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(200.)).measure_all(),
            filter: None,
            menu: None,
            focus: cx.focus_handle(),
            queries: tree::Queries::default(),
            first_lines: HashMap::new(),
            reading_lines: None,
            renaming: None,
            naming: None,
            order: settings::get(cx).table_order,
            _listing: None,
            _catalogs: cx.observe_global::<Catalogs>(Self::watch_catalogs),
            _queries: cx.observe_global::<Workspaces>(|this, cx| {
                this.read_queries(cx);
                this.rebuild(cx);
            }),
            // Sort by of another window's tree.
            _settings: cx.observe_global::<AppSettings>(|this, cx| {
                let order = settings::get(cx).table_order;
                if order != this.order {
                    this.order = order;
                    this.rebuild(cx);
                }
            }),
        };
        sidebar.watch_catalogs(cx);
        sidebar.reload(None, cx);
        sidebar
    }

    /// Reads `connections.toml` again; `select` picks a connection once it is listed. The folders
    /// stay as they are: a tab's connection inside a closed one does not open it.
    pub fn reload(&mut self, select: Option<ConnectionId>, cx: &mut Context<Self>) {
        self.read_listing(
            select.map(NodeKey::Connection).into_iter().collect(),
            false,
            cx,
        );
    }

    /// Reads `connections.toml` again; `select` picks connections or a folder once they are
    /// listed, and the folders they are in open, so they show: what was just made or moved.
    pub fn reload_to(&mut self, select: Vec<NodeKey>, cx: &mut Context<Self>) {
        self.read_listing(select, true, cx);
    }

    fn read_listing(&mut self, select: Vec<NodeKey>, reveal: bool, cx: &mut Context<Self>) {
        let store = cx.try_global::<Connections>().map(|c| c.0.clone());
        self._listing = Some(cx.spawn(async move |this, cx| {
            let listed = match store {
                Some(store) => {
                    cx.background_executor()
                        .spawn(async move {
                            let listing = store.list()?;
                            let skipped = Trouble::of_entries(&store.path(), &listing);
                            Ok((listing, skipped))
                        })
                        .await
                }
                None => Ok(Default::default()),
            };
            let (listing, skipped) = match listed {
                Ok((listing, skipped)) => {
                    if !listing.skipped.is_empty() {
                        tracing::warn!(
                            "{} connections in connections.toml cannot be read",
                            listing.skipped.len()
                        );
                    }
                    if !listing.skipped_environments.is_empty() {
                        tracing::warn!(
                            "{} environments in connections.toml cannot be read",
                            listing.skipped_environments.len()
                        );
                    }
                    if !listing.skipped_folders.is_empty() {
                        tracing::warn!(
                            "{} folders in connections.toml cannot be read",
                            listing.skipped_folders.len()
                        );
                    }
                    (listing, skipped)
                }
                Err(error) => {
                    tracing::error!("cannot read the saved connections: {error}");
                    let _ = this.update(cx, |this, cx| {
                        this.unreadable = Some(Trouble::of_file(&error));
                        this.menu = None;
                        cx.notify();
                    });
                    return;
                }
            };
            let _ = this.update(cx, |this, cx| {
                this.unreadable = None;
                this.skipped = skipped;
                this.listed(listing, select, reveal, cx)
            });
        }));
    }

    fn listed(
        &mut self,
        listing: Listing,
        mut select: Vec<NodeKey>,
        reveal: bool,
        cx: &mut Context<Self>,
    ) {
        let rows = connection_rows(listing.connections);
        let listed: HashSet<ConnectionId> = rows.iter().map(|row| row.saved.id).collect();
        let folders: HashSet<FolderId> = listing.folders.iter().map(|folder| folder.id).collect();
        let kept = |key: &NodeKey| {
            key.connection().is_none_or(|id| listed.contains(&id))
                && key.folder().is_none_or(|id| folders.contains(&id))
        };
        self.trees.retain(|id, _| listed.contains(id));
        self.drop_readers(|id| !listed.contains(&id), cx);
        let open_folders = self.open_folder_keys();
        self.open.retain(kept);
        self.members = tree::members(
            &listing.folders,
            rows.iter().map(|row| (row.saved.id, row.saved.folder)),
        );
        self.folders = listing.folders;
        if let Some(naming) = &self.naming
            && naming
                .folder
                .into_iter()
                .chain(naming.parent)
                .any(|id| !folders.contains(&id))
        {
            self.naming = None;
        }
        // The row whose name is typed stays picked.
        select.retain(|key| self.naming.is_none() && kept(key));
        if reveal {
            for key in &select {
                let folder = match key {
                    NodeKey::Folder(id) => self.folder(*id).and_then(|folder| folder.parent),
                    key => key
                        .connection()
                        .and_then(|id| rows.iter().find(|row| row.saved.id == id))
                        .and_then(|row| row.saved.folder),
                };
                self.reveal(folder);
            }
        }
        if !select.is_empty() {
            self.picked.set_all(&select);
        }
        self.picked.keep(|id| listed.contains(&id));
        let gone = |key: &NodeKey| match key {
            NodeKey::NewFolder(_) => self.naming.is_none(),
            key => !kept(key),
        };
        if self.picked.lead().is_some_and(gone) {
            self.picked.set(None);
        }
        self.connections = Some(rows);
        self.environments = listing.environments;
        self.read_queries(cx);
        self.rebuild(cx);
        self.pick_what_is_left();
        if self.open_folder_keys() != open_folders {
            cx.emit(SidebarEvent::OpenFolders);
        }
    }

    fn open_folder_keys(&self) -> HashSet<FolderId> {
        self.open.iter().filter_map(NodeKey::folder).collect()
    }

    /// Opens `folder` and the folders around it.
    fn reveal(&mut self, folder: Option<FolderId>) {
        if let Some(folder) = folder {
            let path: Vec<FolderId> = folders::path(&self.folders, folder)
                .iter()
                .map(|folder| folder.id)
                .collect();
            self.open.extend(path.into_iter().map(NodeKey::Folder));
        }
    }

    /// Opens `folder` and the folders around it, and leaves the picked row as it is.
    pub fn open_to(&mut self, folder: Option<FolderId>, cx: &mut Context<Self>) {
        let open_folders = self.open_folder_keys();
        self.reveal(folder);
        if self.open_folder_keys() != open_folders {
            self.rebuild(cx);
            cx.emit(SidebarEvent::OpenFolders);
        }
    }

    pub fn folders(&self) -> &[ConnectionFolder] {
        &self.folders
    }

    pub fn folder(&self, id: FolderId) -> Option<&ConnectionFolder> {
        self.folders.iter().find(|folder| folder.id == id)
    }

    /// The connections and folders as the file has them now, for Delete Folder… and Move to
    /// Folder….
    pub fn listing(&self) -> Listing {
        Listing {
            connections: self.connections().into_iter().flatten().cloned().collect(),
            environments: self.environments.clone(),
            folders: self.folders.clone(),
            ..Listing::default()
        }
    }

    /// The folders open in the tree, in the order of the file, for `workspace.json`.
    pub fn open_folders(&self) -> Vec<FolderId> {
        self.folders
            .iter()
            .map(|folder| folder.id)
            .filter(|id| self.open.contains(&NodeKey::Folder(*id)))
            .collect()
    }

    /// The same, once `connections.toml` is read: before, the folders are not known.
    pub fn listed_open_folders(&self) -> Option<Vec<FolderId>> {
        self.connections.is_some().then(|| self.open_folders())
    }

    /// The folders `workspace.json` says were open; those not in the file stay closed.
    pub fn set_open_folders(&mut self, open: &[FolderId], cx: &mut Context<Self>) {
        self.open.retain(|key| key.folder().is_none());
        self.open.extend(open.iter().copied().map(NodeKey::Folder));
        if self.connections.is_some() {
            let folders: HashSet<FolderId> = self.folders.iter().map(|folder| folder.id).collect();
            self.open
                .retain(|key| key.folder().is_none_or(|id| folders.contains(&id)));
        }
        self.rebuild(cx);
    }

    /// Where New Connection… and New Folder put what they make: the folder of the row picked, or
    /// the row itself when it is a folder.
    pub fn default_folder(&self) -> Option<FolderId> {
        self.folder_of(self.picked.lead()?)
    }

    /// The folder a row stands for: itself, or the one its connection is in.
    fn folder_of(&self, key: &NodeKey) -> Option<FolderId> {
        let folder = match key {
            NodeKey::Folder(id) => Some(*id),
            NodeKey::NewFolder(parent) => *parent,
            key => self.connection(key.connection()?)?.folder,
        }?;
        self.folder(folder).map(|folder| folder.id)
    }

    /// New Folder and New Connection write `connections.toml`, which has to be read for that.
    pub fn can_add(&self) -> bool {
        self.connections.is_some() && self.unreadable.is_none()
    }

    pub fn has_connections(&self) -> Option<bool> {
        self.connections.as_ref().map(|rows| !rows.is_empty())
    }

    /// `None` until `connections.toml` is read; then by name, as listed.
    pub fn connections(&self) -> Option<impl Iterator<Item = &SavedConnection>> {
        self.connections
            .as_ref()
            .map(|rows| rows.iter().map(|row| &row.saved))
    }

    pub fn environments(&self) -> &[Environment] {
        &self.environments
    }

    /// `None` without an environment, and when the one it names is gone.
    pub fn environment_of(&self, saved: &SavedConnection) -> Option<&Environment> {
        let id = saved.environment?;
        self.environments
            .iter()
            .find(|environment| environment.id == id)
    }

    /// What a session of `saved` runs with, as the file says now.
    pub fn safety_of(&self, saved: &SavedConnection) -> Safety {
        Safety::of(self.environment_of(saved))
    }

    pub fn connection(&self, id: ConnectionId) -> Option<&SavedConnection> {
        self.connections
            .iter()
            .flatten()
            .find(|row| row.saved.id == id)
            .map(|row| &row.saved)
    }

    /// A link of the connection was saved or removed: known at once, before the file is read again.
    pub fn links_changed(&mut self, saved: &SavedConnection, cx: &mut Context<Self>) {
        let mut rows = self.connections.iter_mut().flatten();
        if let Some(row) = rows.find(|row| row.saved.id == saved.id) {
            row.saved.links = saved.links.clone();
            cx.notify();
        }
    }

    /// The row of the tab's query stands out when it shows, else the row of the tab's connection,
    /// unless a node inside it is selected, or a group that holds it.
    pub fn select(
        &mut self,
        id: Option<ConnectionId>,
        query: Option<QueryId>,
        cx: &mut Context<Self>,
    ) {
        let shown = query.and_then(|query| {
            self.rows
                .iter()
                .find(|row| row.is_node() && row.key.query() == Some(query))
        });
        if let Some(row) = shown {
            self.picked.set(Some(row.key.clone()));
            cx.notify();
            return;
        }
        let inside = id.is_some_and(|id| {
            self.picked.group().contains(&id)
                || self.picked.lead().and_then(NodeKey::connection) == Some(id)
        });
        if !inside {
            self.picked.set(id.map(NodeKey::Connection));
            cx.notify();
        }
    }

    /// The saved connection was edited or deleted: its branch closes and what it read goes.
    pub fn forget(&mut self, id: ConnectionId, cx: &mut Context<Self>) {
        self.trees.remove(&id);
        self.drop_readers(|gone| gone == id, cx);
        self.open.retain(|key| key.connection() != Some(id));
        self.visited.retain(|key| key.connection() != Some(id));
        self.read_queries(cx);
        self.rebuild(cx);
    }

    /// The saved queries with text, by connection; those of a connection not listed go under No
    /// Connection. Without the app's workspace, a window that keeps nothing, there is no Queries
    /// branch.
    fn read_queries(&mut self, cx: &mut Context<Self>) {
        let Some(workspaces) = cx.try_global::<Workspaces>() else {
            self.queries = tree::Queries::default();
            return;
        };
        let store = workspaces.queries.clone();
        let problem = workspaces.queries_problem.clone();
        let now = chrono::Local::now();
        let no_connection = t!("tree.no_connection");
        let mut lists: HashMap<Option<ConnectionId>, Vec<QueryItem>> = HashMap::new();
        let mut unread = Vec::new();
        for query in store.iter().flat_map(|store| store.list()) {
            if query.blank {
                continue;
            }
            let saved = query
                .connection
                .and_then(|id| self.connection(id))
                // A query cannot run there, and its branch has no Queries.
                .filter(|saved| saved.config.kind.sql().is_some());
            let group = saved.map(|saved| saved.id);
            let place = saved.map_or(no_connection.as_ref(), |saved| saved.name.as_str());
            let first = match self.first_lines.get(&query.id) {
                Some((modified, line)) if *modified == query.modified => line.to_string(),
                _ => {
                    unread.push((query.id, query.modified));
                    String::new()
                }
            };
            let mut tip = format!(
                "{}\n{place}\n{}",
                query.name,
                t!(
                    "tree.query_changed",
                    time = queries::full_time(query.modified, now)
                )
            );
            if !first.is_empty() {
                tip.push('\n');
                tip.push_str(&first);
            }
            lists.entry(group).or_default().push(QueryItem {
                id: query.id,
                name: query.name.as_str().into(),
                when: queries::when(query.modified, now).into(),
                tip: tip.into(),
            });
        }
        self.queries = tree::Queries {
            lists,
            problem: problem.map(Into::into),
            shown: true,
        };
        if let Some(store) = store
            && !unread.is_empty()
            && self.reading_lines.is_none()
        {
            let read = cx.background_executor().spawn(async move {
                unread
                    .into_iter()
                    .map(|(id, modified)| {
                        let line = queries::first_line_in(&store.text_path(id));
                        (id, modified, Arc::<str>::from(line.unwrap_or_default()))
                    })
                    .collect::<Vec<_>>()
            });
            self.reading_lines = Some(cx.spawn(async move |this, cx| {
                let lines = read.await;
                let _ = this.update(cx, |this, cx| {
                    this.reading_lines = None;
                    for (id, modified, line) in lines {
                        this.first_lines.insert(id, (modified, line));
                    }
                    this.read_queries(cx);
                    this.rebuild(cx);
                });
            }));
        }
    }

    /// The window says which tabs hold a session of which connection.
    pub fn set_users(
        &mut self,
        users: HashMap<ConnectionId, Vec<SharedString>>,
        cx: &mut Context<Self>,
    ) {
        if self.users != users {
            self.users = users;
            cx.notify();
        }
    }

    pub fn set_canvas(&mut self, canvas: Option<ConnectionId>, cx: &mut Context<Self>) {
        if self.canvas != canvas {
            self.canvas = canvas;
            cx.notify();
        }
    }

    /// The other connections in use whose saved way through SSH is `ssh`: the engine opens one SSH
    /// session for them. Two names in `~/.ssh/config` for one server share it too, which only the
    /// engine knows.
    fn sharing_ssh(&self, id: ConnectionId, ssh: &SshRoute, cx: &App) -> Vec<&str> {
        self.connections
            .iter()
            .flatten()
            .map(|row| &row.saved)
            .filter(|other| other.id != id && other.config.ssh.as_ref() == Some(ssh))
            .filter(|other| self.is_connected(other.id, cx))
            .map(|other| other.name.as_str())
            .collect()
    }

    /// A tab's session or the metadata connection is open. Connecting does not count.
    pub fn is_connected(&self, id: ConnectionId, cx: &App) -> bool {
        self.users.contains_key(&id) || self.tree_connected(id, cx)
    }

    fn tree_connected(&self, id: ConnectionId, cx: &App) -> bool {
        self.readers.get(&id).is_some_and(ReadTree::is_connected)
            || Catalogs::get(id, cx).is_some_and(|metadata| metadata.is_connected())
    }

    fn watch_catalogs(&mut self, cx: &mut Context<Self>) {
        let all = Catalogs::all(cx);
        self.watching.retain(|id, (changes, _)| {
            all.iter()
                .any(|(listed, metadata)| listed == id && metadata.changes().same_channel(changes))
        });
        for (id, metadata) in all {
            if self.watching.contains_key(&id) {
                continue;
            }
            let changes = metadata.changes();
            let mut following = changes.clone();
            let task = cx.spawn(async move |this, cx| {
                while following.changed().await.is_ok() {
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            });
            self.watching.insert(id, (changes, task));
        }
        cx.notify();
    }

    /// The connection of the row picked, or of the branch it is in: the menu bar's Connection menu
    /// acts on it while the tree has the focus.
    pub fn selected_connection(&self) -> Option<ConnectionId> {
        self.picked.only()?.connection()
    }

    /// The connections picked together; empty with one row or none.
    pub fn selected_group(&self) -> &[ConnectionId] {
        self.picked.group()
    }

    pub fn drag(&self) -> Option<&Drag> {
        self.drag.as_ref()
    }

    /// Refresh of the menu bar away from the tree: the whole connection.
    pub fn refresh_connection(&mut self, id: ConnectionId, cx: &mut Context<Self>) {
        self.refresh(&NodeKey::Connection(id), cx);
    }

    pub fn set_busy(&mut self, busy: Option<Busy>, cx: &mut Context<Self>) {
        if self.busy != busy {
            self.busy = busy;
            cx.notify();
        }
    }

    /// Copy Tables made or filled tables in `namespace`: it is read again where it was read, so the
    /// new tables show. A connection the tree never opened is left closed.
    pub fn tables_changed(&mut self, id: ConnectionId, namespace: &str, cx: &mut Context<Self>) {
        let Some(saved) = self.connection(id) else {
            return;
        };
        let metadata = Catalogs::of(saved, cx);
        if !metadata.is_connected() {
            return;
        }
        if self.trees.contains_key(&id) {
            return self.refresh(&NodeKey::Namespace(id, namespace.into()), cx);
        }
        let node = Node::Namespace(namespace.to_owned());
        cx.global::<EngineBridge>().spawn(async move {
            if let Err(error) = metadata.refresh(node).await {
                tracing::warn!("the tables of a copy were not read again: {error}");
            }
        });
    }

    /// Show in Tree of Copy Tables: the Tables branch of `namespace` opens, read when it was not,
    /// with the folders and nodes above it, and is picked.
    pub fn show_tables(&mut self, id: ConnectionId, namespace: &str, cx: &mut Context<Self>) {
        let Some(folder) = self.connection(id).map(|saved| saved.folder) else {
            return;
        };
        let folders = self.open_folder_keys();
        self.reveal(folder);
        let namespace: Arc<str> = namespace.into();
        let tables = NodeKey::Group(id, namespace.clone(), Group::Tables);
        for key in [
            NodeKey::Connection(id),
            NodeKey::Namespace(id, namespace),
            tables.clone(),
        ] {
            self.set_open(&key, true, cx);
        }
        self.picked.set(Some(tables.clone()));
        self.rebuild(cx);
        if let Some(ix) = self.position(&tables) {
            self.list.scroll_to_reveal_item(ix);
        }
        if self.open_folder_keys() != folders {
            cx.emit(SidebarEvent::OpenFolders);
        }
    }

    /// The window focuses the tree, as a click on a row does.
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let wants = self.build_rows();
        let connecting = self.connecting();
        for (id, want) in wants {
            self.want(id, want, cx);
        }
        // A want may start a connection: its rows then say Connecting rather than Loading.
        if self.connecting() != connecting {
            self.build_rows();
        }
        cx.notify();
    }

    fn connecting(&self) -> usize {
        let trees = self.trees.values().map(|tree| &tree.phase);
        let readers = self.readers.values().map(|tree| &tree.phase);
        trees
            .chain(readers)
            .filter(|&phase| *phase == Phase::Connecting)
            .count()
    }

    fn build_rows(&mut self) -> Vec<(ConnectionId, Want)> {
        let (rows, wants) = {
            let Some(connections) = &self.connections else {
                return Vec::new();
            };
            let snapshots: Vec<Option<Arc<Catalog>>> = connections
                .iter()
                .map(|row| {
                    self.trees
                        .get(&row.saved.id)
                        .map(|tree| tree.metadata.snapshot())
                })
                .collect();
            let no_errors = HashMap::new();
            let sources: Vec<Source> = connections
                .iter()
                .zip(&snapshots)
                .map(|(row, snapshot)| {
                    let tree = self.trees.get(&row.saved.id);
                    let reader = self.readers.get(&row.saved.id);
                    let phase = tree.map(|tree| &tree.phase);
                    Source {
                        id: row.saved.id,
                        folder: row.saved.folder,
                        name: &row.name,
                        kind: &row.kind,
                        db: row.saved.config.kind,
                        phase: phase
                            .or(reader.map(|tree| &tree.phase))
                            .unwrap_or(&Phase::Closed),
                        catalog: snapshot.as_deref(),
                        collections: reader.map(|tree| &tree.collections),
                        databases: reader.map(|tree| &tree.databases),
                        database: row.saved.config.database.as_deref(),
                        errors: tree.map_or(&no_errors, |tree| &tree.errors),
                    }
                })
                .collect();
            match self.filter.as_mut() {
                Some(filter) if !filter.pattern.is_empty() => {
                    let (rows, not_loaded) = tree::filtered(
                        &sources,
                        &self.folders,
                        &filter.pattern,
                        &self.queries,
                        &self.open,
                    );
                    filter.not_loaded = not_loaded;
                    (rows, Vec::new())
                }
                _ => {
                    let draft = self
                        .naming
                        .as_ref()
                        .filter(|naming| naming.folder.is_none())
                        .map(|naming| Draft {
                            parent: naming.parent,
                            name: &naming.start,
                        });
                    tree::rows(
                        &sources,
                        &self.folders,
                        draft.as_ref(),
                        &self.open,
                        &self.queries,
                        self.order,
                    )
                }
            }
        };
        let rows = self.with_problem(rows);
        self.set_rows(rows);
        wants
    }

    /// The line under the folder being named that says why the store would refuse the name.
    fn with_problem(&self, mut rows: Vec<Row>) -> Vec<Row> {
        let Some(naming) = &self.naming else {
            return rows;
        };
        let Some(problem) = &naming.problem else {
            return rows;
        };
        let key = naming.key();
        if let Some(ix) = rows.iter().position(|row| row.is_node() && row.key == key) {
            let depth = rows[ix].depth;
            rows.insert(
                ix + 1,
                Row {
                    key,
                    depth,
                    line: Line::Problem(problem.as_str().into()),
                },
            );
        }
        rows
    }

    /// Only the rows that changed are measured again, so the list keeps its place.
    fn set_rows(&mut self, rows: Vec<Row>) {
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
        self.rows = rows;
        if !self.picked.group().is_empty() {
            let shown: HashSet<ConnectionId> = shown_connections(&self.rows).collect();
            self.picked.keep(|id| shown.contains(&id));
        }
    }

    fn tree_of(&mut self, id: ConnectionId, cx: &mut Context<Self>) -> Option<&mut ConnectionTree> {
        if !self.trees.contains_key(&id) {
            let saved = self.connection(id)?.clone();
            let metadata = Catalogs::of(&saved, cx);
            let mut changes = metadata.changes();
            let watch = cx.spawn(async move |this, cx| {
                while changes.changed().await.is_ok() {
                    if this.update(cx, |this, cx| this.rebuild(cx)).is_err() {
                        break;
                    }
                }
            });
            self.trees.insert(
                id,
                ConnectionTree {
                    metadata,
                    phase: Phase::Closed,
                    errors: HashMap::new(),
                    asked: HashSet::new(),
                    queued: Vec::new(),
                    open_default: true,
                    jobs: HashMap::new(),
                    connecting: None,
                    _changes: watch,
                },
            );
        }
        self.trees.get_mut(&id)
    }

    /// A part an open node shows is not read: read it, connecting first when needed.
    fn want(&mut self, id: ConnectionId, want: Want, cx: &mut Context<Self>) {
        if !self.takes_sql(id) {
            return self.want_read(id, want, cx);
        }
        let Some(tree) = self.tree_of(id, cx) else {
            return;
        };
        if !tree.asked.insert(want.clone()) {
            return;
        }
        self.run(id, Job::Read(want), cx);
    }

    fn run(&mut self, id: ConnectionId, job: Job, cx: &mut Context<Self>) {
        let Some(tree) = self.trees.get_mut(&id) else {
            return;
        };
        match &tree.phase {
            Phase::Connecting => {
                tree.queued.push(job);
                return;
            }
            Phase::Failed(_) => {
                if let Job::Read(want) = &job {
                    tree.asked.remove(want);
                }
                return;
            }
            Phase::Closed | Phase::Open if !tree.metadata.is_connected() => {
                tree.queued.push(job);
                self.connect(id, cx);
                return;
            }
            Phase::Closed | Phase::Open => {}
        }
        let metadata = tree.metadata.clone();
        let bridge = cx.global::<EngineBridge>();
        let (owner, reading) = match job {
            Job::Read(want) => {
                let owner = want.owner(id);
                let asked = want.clone();
                let reading = bridge.spawn(async move {
                    match asked {
                        Want::Namespaces => metadata.namespaces().await.map(|_| true),
                        Want::Relations(ns) => metadata.relations(&ns).await.map(|_| true),
                        Want::Details(ns, rel) => metadata
                            .details(&ns, &rel)
                            .await
                            .map(|details| details.is_some()),
                        Want::References(ns, rel) => metadata
                            .references(&ns, &rel)
                            .await
                            .map(|found| found.is_some()),
                        Want::Triggers(ns, rel) => metadata
                            .triggers(&ns, &rel)
                            .await
                            .map(|found| found.is_some()),
                        Want::Properties(ns, rel) => metadata
                            .properties(&ns, &rel)
                            .await
                            .map(|found| found.is_some()),
                        Want::Sizes(ns) => metadata.sizes(&ns).await.map(|_| true),
                        Want::Collections
                        | Want::Collection(_)
                        | Want::Databases
                        | Want::DocumentCollections(_)
                        | Want::DocumentIndexes(..) => Ok(true),
                    }
                });
                (owner, (reading, Some(want)))
            }
            Job::Refresh(node, owner) => {
                let reading = bridge.spawn(async move {
                    match metadata.refresh(node).await {
                        Ok(()) => Ok(true),
                        Err(error) => Err(error),
                    }
                });
                let want = want_of(&owner);
                (owner, (reading, want))
            }
        };
        let (reading, want) = reading;
        if let Some(want) = &want {
            tree.asked.insert(want.clone());
        }
        let key = (owner.clone(), want.clone());
        let task = cx.spawn(async move |this, cx| {
            let result = reading.await;
            let _ = this.update(cx, |this, cx| this.done(id, owner, want, result, cx));
        });
        tree.jobs.insert(key, task);
    }

    fn done(
        &mut self,
        id: ConnectionId,
        owner: NodeKey,
        want: Option<Want>,
        result: Result<Result<bool, Error>, tokio::task::JoinError>,
        cx: &mut Context<Self>,
    ) {
        let Some(tree) = self.trees.get_mut(&id) else {
            return;
        };
        tree.jobs.remove(&(owner.clone(), want.clone()));
        if let Some(want) = &want {
            tree.asked.remove(want);
        }
        match result {
            Ok(Ok(true)) => {
                tree.errors.remove(&owner);
            }
            Ok(Ok(false)) => {
                tree.errors.insert(owner, t!("tree.gone").as_ref().into());
            }
            Ok(Err(error)) => {
                let kind = self
                    .connections
                    .iter()
                    .flatten()
                    .find(|row| row.saved.id == id)
                    .map(|row| (row.saved.config.kind, row.kind.clone()));
                let product = kind
                    .as_ref()
                    .and_then(|(db, product)| tree::lock_product(*db, product));
                let text = tree::error_text(&error, product);
                if let Some(tree) = self.trees.get_mut(&id) {
                    tree.errors.insert(owner, text.as_str().into());
                }
            }
            Err(_) => {
                tree.errors
                    .insert(owner, t!("connection.engine_stopped").as_ref().into());
            }
        }
        self.open_default(id);
        self.rebuild(cx);
    }

    /// The first time the schemas of a connection are read, its default schema opens.
    fn open_default(&mut self, id: ConnectionId) {
        let Some(tree) = self.trees.get_mut(&id) else {
            return;
        };
        if !tree.open_default {
            return;
        }
        let Load::Loaded(namespaces) = tree.metadata.snapshot().namespaces() else {
            return;
        };
        tree.open_default = false;
        if let Some(default) = namespaces.iter().find(|namespace| namespace.is_default) {
            let key = NodeKey::Namespace(id, default.name.as_str().into());
            self.visit(&key);
            self.open.insert(key);
        }
    }

    /// The Tables group opens with its schema the first time.
    fn visit(&mut self, key: &NodeKey) {
        if let NodeKey::Namespace(id, ns) = key
            && self.visited.insert(key.clone())
        {
            self.open
                .insert(NodeKey::Group(*id, ns.clone(), Group::Tables));
        }
    }

    fn connect(&mut self, id: ConnectionId, cx: &mut Context<Self>) {
        let Some(saved) = self.connection(id).cloned() else {
            return;
        };
        let Some(tree) = self.trees.get_mut(&id) else {
            return;
        };
        if tree.phase == Phase::Connecting {
            return;
        }
        tree.phase = Phase::Connecting;
        let connecting = connect::connect_metadata(saved, tree.metadata.clone(), cx);
        tree.connecting = Some(cx.spawn(async move |this, cx| {
            let result = connecting.await.map_err(|failure| failure.reason);
            let _ = this.update(cx, |this, cx| this.connected(id, result, cx));
        }));
        cx.notify();
    }

    fn connected(
        &mut self,
        id: ConnectionId,
        result: Result<(), SharedString>,
        cx: &mut Context<Self>,
    ) {
        let Some(tree) = self.trees.get_mut(&id) else {
            return;
        };
        tree.connecting = None;
        match result {
            Ok(()) => {
                tree.phase = Phase::Open;
                let jobs = std::mem::take(&mut tree.queued);
                for job in jobs {
                    self.run(id, job, cx);
                }
            }
            Err(reason) => {
                tree.phase = Phase::Failed(
                    t!("connection.not_connected", reason = reason)
                        .as_ref()
                        .into(),
                );
                tree.queued.clear();
                tree.asked.clear();
            }
        }
        self.rebuild(cx);
    }

    fn set_open(&mut self, key: &NodeKey, open: bool, cx: &mut Context<Self>) {
        if open {
            self.visit(key);
            self.open.insert(key.clone());
            if let NodeKey::Connection(id) = key
                && !self.takes_sql(*id)
            {
                self.retry_reader(*id);
            } else if let NodeKey::Connection(id) = key {
                if let Some(tree) = self.tree_of(*id, cx)
                    && matches!(tree.phase, Phase::Failed(_))
                {
                    tree.phase = Phase::Closed;
                }
                self.open_default(*id);
            }
        } else {
            self.open.remove(key);
        }
        self.rebuild(cx);
        if key.folder().is_some() {
            cx.emit(SidebarEvent::OpenFolders);
        }
    }

    fn toggle(&mut self, key: &NodeKey, cx: &mut Context<Self>) {
        if self.filtering() {
            return;
        }
        let open = !self.open.contains(key);
        self.set_open(key, open, cx);
    }

    /// Refresh and Retry: forget the node and what is under it, then read it again. A connection
    /// that failed to open tries again.
    fn refresh(&mut self, key: &NodeKey, cx: &mut Context<Self>) {
        if let Some(id) = key.connection()
            && !self.takes_sql(id)
        {
            return self.refresh_read(id, key, cx);
        }
        let (Some(node), Some(owner)) = (key.refresh(), key.owner()) else {
            return;
        };
        let Some(id) = key.connection() else {
            return;
        };
        let Some(tree) = self.tree_of(id, cx) else {
            return;
        };
        tree.errors.retain(|key, _| !key.is_under(&owner));
        // A read under the node still on its way would answer after Refresh and put back the
        // error just taken away: a failed read of sizes would then keep the tree from asking.
        for ((_, want), _) in tree.jobs.extract_if(|(key, _), _| key.is_under(&owner)) {
            if let Some(want) = want {
                tree.asked.remove(&want);
            }
        }
        if matches!(tree.phase, Phase::Failed(_)) {
            tree.phase = Phase::Closed;
            self.rebuild(cx);
            return;
        }
        self.run(id, Job::Refresh(node, owner), cx);
        self.rebuild(cx);
    }

    /// Sort by Name and Sort by Size: every connection's Tables branch, in every window, and the
    /// next time the app opens. A file that cannot be written keeps the order for this run.
    fn set_order(&mut self, order: TableOrder, cx: &mut Context<Self>) {
        if let Err(error) = settings::change(cx, |settings| settings.table_order = order) {
            tracing::warn!("cannot write the settings: {error}");
        }
        self.order = order;
        self.rebuild(cx);
    }

    fn filtering(&self) -> bool {
        self.filter
            .as_ref()
            .is_some_and(|filter| !filter.pattern.is_empty())
    }

    fn open_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(filter) = &self.filter {
            let input = filter.input.clone();
            input.update(cx, |input, cx| input.focus(window, cx));
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("tree.filter")));
        let subscription = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let pattern = input.read(cx).value().trim().to_owned();
                if let Some(filter) = this.filter.as_mut() {
                    filter.pattern = pattern;
                }
                this.rebuild(cx);
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.filter = Some(Filter {
            input,
            pattern: String::new(),
            not_loaded: NotLoaded::default(),
            _subscription: subscription,
        });
        cx.notify();
    }

    fn close_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.filter.take().is_some() {
            window.focus(&self.focus, cx);
            self.rebuild(cx);
        }
    }

    fn position(&self, key: &NodeKey) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| row.is_node() && &row.key == key)
    }

    fn select_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.get(ix) {
            self.picked.set(Some(row.key.clone()));
            self.list.scroll_to_reveal_item(ix);
            cx.notify();
        }
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let nodes: Vec<usize> = (0..self.rows.len())
            .filter(|&ix| self.rows[ix].is_node())
            .collect();
        let Some(&first) = nodes.first() else {
            return;
        };
        let current = self
            .picked
            .lead()
            .and_then(|key| self.position(key))
            .and_then(|ix| nodes.iter().position(|&node| node == ix));
        let next = match (current, forward) {
            (None, _) => first,
            (Some(at), true) => nodes[(at + 1).min(nodes.len() - 1)],
            (Some(at), false) => nodes[at.saturating_sub(1)],
        };
        self.select_row(next, cx);
    }

    fn is_under_rows(&self, position: Point<Pixels>) -> bool {
        let Some(last) = self.rows.len().checked_sub(1) else {
            return true;
        };
        self.list
            .bounds_for_item(last)
            .is_some_and(|row| position.y >= row.bottom())
    }

    /// No row picked: New Folder and New Connection then go to the top. The row whose name is typed
    /// stays picked; the press keeps the name, as one anywhere else does.
    fn unpick(&mut self, cx: &mut Context<Self>) {
        if self.naming.is_none() && self.renaming.is_none() && self.picked.lead().is_some() {
            self.picked.set(None);
            cx.notify();
        }
    }

    /// `⌘` adds a connection to those picked or takes it out, `⇧` picks from the first one to this
    /// one, and neither opens its tabs. On any other row they are a plain click.
    fn click_row(
        &mut self,
        key: &NodeKey,
        clicks: usize,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        cx.notify();
        if let NodeKey::Connection(id) = key {
            if modifiers.shift {
                let shown: Vec<ConnectionId> = shown_connections(&self.rows).collect();
                return self.picked.extend(*id, &shown);
            }
            if modifiers.secondary(cx) {
                return self.picked.toggle(*id);
            }
        }
        self.picked.set(Some(key.clone()));
        if let NodeKey::Connection(id) = key {
            cx.emit(SidebarEvent::Pressed(*id));
        }
        if clicks == 2 {
            self.activate(key, window, cx);
        }
    }

    /// The pointer went to `at` with the button down, or the tree scrolled under it.
    fn drag_to(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        match &mut self.drag {
            Some(drag) => drag.at = at,
            None => {
                let Some(press) = self.press.as_ref().filter(|press| press.is_drag(at)) else {
                    return;
                };
                let key = press.key.clone();
                self.start_drag(key, at, cx);
            }
        }
        self.aim(window, cx);
        self.scroll_at_edge(cx);
        cx.notify();
    }

    /// A row of the group picked takes the group along; any other goes alone and is picked.
    fn start_drag(&mut self, key: NodeKey, at: Point<Pixels>, cx: &mut Context<Self>) {
        if !self.picked.holds(&key) {
            self.picked.set(Some(key.clone()));
        }
        let keys: Vec<NodeKey> = match self.picked.group() {
            [] => vec![key],
            group => group.iter().copied().map(NodeKey::Connection).collect(),
        };
        let moving: Vec<FolderId> = keys.iter().filter_map(NodeKey::folder).collect();
        let sidebar = cx.weak_entity();
        self.drag = Some(Drag {
            label: self.name_of(&keys),
            keys,
            barred: folders::with_inside(&self.folders, &moving),
            at,
            over: Over::Nothing,
            opening: None,
            scrolling: None,
            _escape: cx.intercept_keystrokes(move |event, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    let _ = sidebar.update(cx, |this, cx| this.stop_drag(window, cx));
                }
            }),
        });
    }

    /// "shop-dev", or "3 connections".
    pub fn name_of(&self, keys: &[NodeKey]) -> SharedString {
        match keys {
            [NodeKey::Connection(id)] => self.connection(*id).map(|saved| saved.name.clone()),
            [NodeKey::Folder(id)] => self.folder(*id).map(|folder| folder.name.clone()),
            [NodeKey::Relation(_, _, name)] => Some(name.to_string()),
            keys => Some(t!("move_folder.many", count = keys.len()).into_owned()),
        }
        .unwrap_or_default()
        .into()
    }

    fn stop_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drag = None;
        self.press = None;
        cx.stop_active_drag(window);
        cx.notify();
    }

    /// The row the pointer is on; `None` under the last one and outside the tree.
    fn row_at(&self, at: Point<Pixels>) -> Option<usize> {
        if !self.list.viewport_bounds().contains(&at) {
            return None;
        }
        (self.list.logical_scroll_top().item_ix..self.rows.len()).find(|&ix| {
            self.list
                .bounds_for_item(ix)
                .is_some_and(|row| at.y < row.bottom())
        })
    }

    /// Where a release now would put the rows, and the closed folder the pointer is on, which
    /// opens when it rests there.
    fn aim(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = &self.drag else {
            return;
        };
        let row = self.row_at(drag.at).map(|ix| &self.rows[ix]);
        let place = match row {
            // A table has no place in the tree but its own.
            _ if matches!(drag.keys.as_slice(), [NodeKey::Relation(..)]) => None,
            Some(row) => Some(self.folder_of(&row.key)),
            None if self.list.viewport_bounds().contains(&drag.at) => Some(None),
            None => None,
        };
        let over = match place {
            Some(Some(id)) if drag.barred.contains(&id) => Over::Barred,
            Some(place) if drag.keys.iter().any(|key| self.parent_of(key) != place) => {
                Over::Place(place)
            }
            _ => Over::Nothing,
        };
        let closed = row
            .filter(|row| {
                over != Over::Barred
                    && place.is_some()
                    && !self.filtering()
                    && matches!(
                        row.line,
                        Line::Node {
                            open: Some(false),
                            ..
                        }
                    )
            })
            .and_then(|row| row.key.folder());
        let cursor = match over {
            Over::Barred => CursorStyle::OperationNotAllowed,
            _ => CursorStyle::Arrow,
        };
        cx.set_active_drag_cursor_style(cursor, window);
        let Some(drag) = &mut self.drag else {
            return;
        };
        drag.over = over;
        if drag.opening.as_ref().map(|(id, _)| *id) != closed {
            drag.opening = closed.map(|id| {
                let opening = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(tree_drag::OPENS_AFTER).await;
                    let _ = this.update(cx, |this, cx| {
                        if let Some(drag) = &mut this.drag {
                            drag.opening = None;
                            this.set_open(&NodeKey::Folder(id), true, cx);
                        }
                    });
                });
                (id, opening)
            });
        }
    }

    /// The folder a connection or a folder is in.
    fn parent_of(&self, key: &NodeKey) -> Option<FolderId> {
        match key {
            NodeKey::Folder(id) => self.folder(*id)?.parent,
            key => self.folder_of(key),
        }
    }

    fn edge_speed(&self) -> Pixels {
        let tree = self.list.viewport_bounds();
        match &self.drag {
            Some(drag) if (tree.left()..tree.right()).contains(&drag.at.x) => {
                tree_drag::scroll_speed(drag.at.y, tree.top(), tree.bottom())
            }
            _ => px(0.),
        }
    }

    fn hidden_above(&self) -> Pixels {
        -self.list.scroll_px_offset_for_scrollbar().y
    }

    /// With the space under the last row, which the list leaves out of its own length.
    fn hidden_below(&self) -> Pixels {
        self.rows
            .len()
            .checked_sub(1)
            .and_then(|last| self.list.bounds_for_item(last))
            .map_or(px(0.), |last| {
                let end = last.bottom() + px(8. + SPACE_UNDER);
                (end - self.list.viewport_bounds().bottom()).max(px(0.))
            })
    }

    /// Near the top or the bottom of the tree the pointer scrolls it, for as long as it stays.
    fn scroll_at_edge(&mut self, cx: &mut Context<Self>) {
        let still = self.edge_speed() == px(0.);
        let Some(drag) = &mut self.drag else {
            return;
        };
        if still {
            drag.scrolling = None;
        } else if drag.scrolling.is_none() {
            drag.scrolling = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(tree_drag::SCROLL_TICK).await;
                    let scrolled = this.update(cx, |this, cx| {
                        let by = this
                            .edge_speed()
                            .clamp(-this.hidden_above(), this.hidden_below());
                        if by != px(0.) {
                            this.list.scroll_by(by);
                            cx.notify();
                        }
                    });
                    if scrolled.is_err() {
                        break;
                    }
                }
            }));
        }
    }

    /// The button went up over the sidebar.
    fn drop_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let at = window.mouse_position();
        self.drag_to(at, window, cx);
        cx.notify();
        let press = self.press.take();
        match self.drag.take() {
            Some(Drag {
                keys,
                over: Over::Place(place),
                ..
            }) => cx.emit(SidebarEvent::Dropped(keys, place)),
            Some(_) => {}
            // GPUI's drag took the press, and the pointer had not gone far enough for this one.
            None => {
                if let Some(press) = press
                    && self
                        .row_at(at)
                        .is_some_and(|ix| self.rows[ix].is_node() && self.rows[ix].key == press.key)
                {
                    self.click_row(&press.key, press.clicks, press.modifiers, window, cx);
                }
            }
        }
    }

    /// `→` opens the node, or goes to its first child when it is open; `←` closes it, or goes to
    /// its parent.
    fn open_or_close(&mut self, open: bool, cx: &mut Context<Self>) {
        if !self.picked.group().is_empty() {
            return;
        }
        let Some(key) = self.picked.only().cloned() else {
            return self.step(true, cx);
        };
        let Some(ix) = self.position(&key) else {
            return;
        };
        let (depth, state) = match &self.rows[ix].line {
            Line::Node { open, .. } => (self.rows[ix].depth, *open),
            _ => return,
        };
        match (open, state) {
            (true, Some(false)) => self.set_open(&key, true, cx),
            (true, Some(true)) => {
                if let Some(child) = self.rows[ix + 1..]
                    .iter()
                    .take_while(|row| row.depth > depth)
                    .position(Row::is_node)
                {
                    self.select_row(ix + 1 + child, cx);
                }
            }
            (false, Some(true)) => self.set_open(&key, false, cx),
            (false, _) => {
                if let Some(parent) = self.rows[..ix]
                    .iter()
                    .rposition(|row| row.is_node() && row.depth < depth)
                {
                    self.select_row(parent, cx);
                }
            }
            (true, None) => {}
        }
    }

    /// Double-click and `Enter`: a new tab on a connection, the table tab of a table or view at
    /// Data, of a column, key, index or trigger at its part of Properties with its row picked; Open
    /// on a query; other nodes open or close.
    fn activate(&mut self, key: &NodeKey, window: &mut Window, cx: &mut Context<Self>) {
        match key {
            // No tab to write a query in: its collections show. The filter lists only what it
            // finds, so it closes first.
            NodeKey::Connection(id) if !self.takes_sql(*id) => {
                if self.filtering() {
                    self.close_filter(window, cx);
                }
                self.set_open(key, true, cx);
                if let Some(ix) = self.position(key) {
                    self.select_row(ix, cx);
                }
            }
            NodeKey::Connection(id) => {
                if let Some(saved) = self.connection(*id).cloned() {
                    cx.emit(SidebarEvent::NewTab(saved));
                }
            }
            NodeKey::Collection(..) => self.open_collection(key, CollectionPage::Data, cx),
            NodeKey::Relation(..) => self.open_table(key, TablePage::Data, None, None, cx),
            NodeKey::Column(.., column) => {
                let pick = Some(column.to_string());
                let part = Some(PropertiesPart::Columns);
                self.open_table(key, TablePage::Properties, part, pick, cx)
            }
            NodeKey::Item(_, _, _, part, _) => {
                let pick = self.item_id(key);
                let part = Some(properties_part(*part));
                self.open_table(key, TablePage::Properties, part, pick, cx)
            }
            NodeKey::Query(_, id) => cx.emit(SidebarEvent::OpenQuery(*id)),
            NodeKey::Namespace(..)
            | NodeKey::Group(..)
            | NodeKey::Part(..)
            | NodeKey::Queries(_)
            | NodeKey::NoConnection
            | NodeKey::Folder(_)
            | NodeKey::CollectionPart(..)
            | NodeKey::Database(..)
            | NodeKey::DocumentIndexes(..) => self.toggle(key, cx),
            NodeKey::Documents(..) => self.open_documents(key, DocumentsPage::Data, cx),
            NodeKey::NewFolder(_)
            | NodeKey::Vector(..)
            | NodeKey::PayloadIndex(..)
            | NodeKey::DocumentIndex(..) => {}
        }
    }

    /// The table tab of the table or view `key` is, or is under: `part` of Properties to show,
    /// and the row to `pick` there.
    fn open_table(
        &mut self,
        key: &NodeKey,
        page: TablePage,
        part: Option<PropertiesPart>,
        pick: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some((ns, rel)) = key.relation() else {
            return;
        };
        let Some(saved) = self.saved_of(key).cloned() else {
            return;
        };
        let relation_kind = self.relation_kind(saved.id, ns, rel);
        cx.emit(SidebarEvent::OpenTable(OpenTable {
            saved,
            namespace: ns.to_string(),
            relation: rel.to_string(),
            relation_kind,
            page,
            part,
            pick,
            follow: None,
        }));
    }

    /// Whether a relation is a table or a view, as the tree read it; a table until then.
    pub fn relation_kind(&self, id: ConnectionId, ns: &str, rel: &str) -> RelationKind {
        self.trees
            .get(&id)
            .and_then(|tree| {
                tree.metadata
                    .snapshot()
                    .relations(ns)
                    .loaded()?
                    .iter()
                    .find(|relation| relation.name == rel)
                    .map(|relation| relation.kind)
            })
            .unwrap_or(RelationKind::Table)
    }

    /// How Properties names the row of an item: see [`table_parts::key_id`].
    fn item_id(&self, key: &NodeKey) -> Option<String> {
        let NodeKey::Item(id, ns, rel, part, ix) = key else {
            return None;
        };
        let catalog = self.trees.get(id)?.metadata.snapshot();
        match part {
            Part::Constraints | Part::ForeignKeys => Some(table_parts::key_id(
                catalog.details(ns, rel).loaded()?.keys.get(*ix)?,
            )),
            Part::Indexes => Some(
                catalog
                    .details(ns, rel)
                    .loaded()?
                    .indexes
                    .get(*ix)?
                    .name
                    .clone(),
            ),
            Part::References => Some(table_parts::reference_id(
                catalog.references(ns, rel).loaded()?.get(*ix)?,
            )),
            Part::Triggers => Some(catalog.triggers(ns, rel).loaded()?.get(*ix)?.name.clone()),
            Part::Columns => None,
        }
    }

    /// The saved connection a node is under.
    fn saved_of(&self, key: &NodeKey) -> Option<&SavedConnection> {
        self.connection(key.connection()?)
    }

    /// The name of a query as the tree lists it.
    fn query_name(&self, id: QueryId) -> Option<Arc<str>> {
        self.queries
            .lists
            .values()
            .flatten()
            .find(|item| item.id == id)
            .map(|item| item.name.clone())
    }

    /// Rename… of a query's menu: its row holds a field with the name, selected.
    fn start_rename(&mut self, key: &NodeKey, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = key.query() else {
            return;
        };
        let Some(name) = self.query_name(id) else {
            return;
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(name.to_string())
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
        self.picked.set(Some(key.clone()));
        self.renaming = Some(Renaming {
            query: id,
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
            && self.query_name(renaming.query).as_deref() != Some(name.as_str())
        {
            cx.emit(SidebarEvent::RenameQuery(renaming.query, name));
        }
        if renaming.input.read(cx).focus_handle(cx).is_focused(window) {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    /// New Folder: a folder in `parent`, or at the top, whose name is typed in its row.
    pub fn new_folder(
        &mut self,
        parent: Option<FolderId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cx.try_global::<Connections>().is_none() || !self.can_add() {
            return;
        }
        if !self.name_typed(window, cx) {
            return;
        }
        let parent = parent.filter(|id| self.folder(*id).is_some());
        if self.filter.is_some() {
            self.close_filter(window, cx);
        }
        self.reveal(parent);
        let name = folders::new_name(parent, &self.folders);
        self.start_naming(None, parent, name, window, cx);
    }

    /// Rename… of a folder's menu: its row holds a field with the name, selected.
    fn rename_folder(&mut self, id: FolderId, window: &mut Window, cx: &mut Context<Self>) {
        if !self.name_typed(window, cx) {
            return;
        }
        let Some(folder) = self.folder(id).cloned() else {
            return;
        };
        self.start_naming(Some(id), folder.parent, folder.name, window, cx);
    }

    fn start_naming(
        &mut self,
        folder: Option<FolderId>,
        parent: Option<FolderId>,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.renaming = None;
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(name.clone())
                .validate(|typed, _| folders::fits(typed))
        });
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                    this.finish_naming(true, window, cx)
                }
                InputEvent::Change => this.check_name(cx),
                InputEvent::Focus => {}
            },
        );
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        let naming = Naming {
            folder,
            parent,
            before: std::mem::take(&mut self.picked),
            start: name,
            input,
            problem: None,
            _subscription: subscription,
        };
        let key = naming.key();
        self.naming = Some(naming);
        self.picked.set(Some(key.clone()));
        self.rebuild(cx);
        if let Some(ix) = self.position(&key) {
            self.list.scroll_to_reveal_item(ix);
        }
    }

    /// Keeps the name being typed before another field opens; `false`: it cannot be kept.
    fn name_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.finish_naming(true, window, cx);
        self.naming.is_none()
    }

    /// The line under the field follows what is typed.
    fn check_name(&mut self, cx: &mut Context<Self>) {
        let Some(naming) = self.naming.as_mut() else {
            return;
        };
        let typed = naming.input.read(cx).value();
        let problem = folders::clean(&typed)
            .and_then(|name| folders::problem(&name, naming.parent, naming.folder, &self.folders));
        if naming.problem != problem {
            naming.problem = problem;
            self.rebuild(cx);
        }
    }

    /// `keep`: the name typed, cleaned, unless the store would refuse it: then the field stays
    /// open. Nothing left drops a new folder, and keeps a renamed one's name.
    fn finish_naming(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(naming) = &self.naming else {
            return;
        };
        let name = folders::clean(&naming.input.read(cx).value());
        if keep
            && let Some(name) = &name
            && folders::problem(name, naming.parent, naming.folder, &self.folders).is_some()
        {
            return self.check_name(cx);
        }
        let Some(naming) = self.naming.take() else {
            return;
        };
        let focused = naming.input.read(cx).focus_handle(cx).is_focused(window);
        let parent = naming.parent;
        match (keep.then_some(name).flatten(), naming.folder) {
            (Some(name), None) => {
                self.picked = naming.before;
                self.write_folder(move |store| store.add_folder(&name, parent), cx);
            }
            (Some(name), Some(id)) if self.folder(id).is_some_and(|folder| folder.name != name) => {
                self.write_folder(move |store| store.rename_folder(id, &name), cx);
            }
            (_, Some(id)) => self.picked.set(Some(NodeKey::Folder(id))),
            (None, None) => self.picked = naming.before,
        }
        if focused {
            window.focus(&self.focus, cx);
        }
        self.rebuild(cx);
    }

    /// Writes a folder in the background, then picks it in the tree read again.
    fn write_folder(
        &mut self,
        write: impl FnOnce(&ConnectionStore) -> Result<ConnectionFolder, qd_store::StoreError>
        + Send
        + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = cx.try_global::<Connections>().map(|c| c.0.clone()) else {
            return;
        };
        let written = cx.background_executor().spawn(async move { write(&store) });
        // Not kept: a second write must not stop the first.
        cx.spawn(async move |this, cx| {
            let written = written.await;
            let _ = this.update(cx, |this, cx| match written {
                Ok(folder) => this.reload_to(vec![NodeKey::Folder(folder.id)], cx),
                Err(error) => {
                    tracing::warn!("cannot save a folder: {error}");
                    cx.emit(SidebarEvent::Failed(
                        t!("folder.failed", reason = error).into(),
                    ));
                    this.reload_to(Vec::new(), cx);
                }
            });
        })
        .detach();
    }

    fn select_rows(&mut self, key: &NodeKey, cx: &mut Context<Self>) {
        let Some(name) = self.name_in_sql(key) else {
            return;
        };
        if let Some(saved) = self.saved_of(key).cloned() {
            cx.emit(SidebarEvent::SelectRows(
                saved,
                format!("select * from {name};"),
            ));
        }
    }

    fn import_csv(&mut self, key: &NodeKey, cx: &mut Context<Self>) {
        let Some((ns, rel)) = key.relation() else {
            return;
        };
        let Some(saved) = self.saved_of(key).cloned() else {
            return;
        };
        if saved.config.read_only {
            return;
        }
        let (Some(tree), Some(in_sql)) = (self.trees.get(&saved.id), self.name_in_sql(key)) else {
            return;
        };
        cx.emit(SidebarEvent::ImportCsv {
            metadata: tree.metadata.clone(),
            saved,
            namespace: ns.to_string(),
            table: rel.to_string(),
            in_sql,
        });
    }

    fn export_tables(&mut self, key: &NodeKey, cx: &mut Context<Self>) {
        let Some(start) = export_start(key) else {
            return;
        };
        let Some(saved) = self.saved_of(key).cloned() else {
            return;
        };
        if let Some(tree) = self.trees.get(&saved.id) {
            cx.emit(SidebarEvent::ExportTables {
                metadata: tree.metadata.clone(),
                saved,
                start,
            });
        }
    }

    fn copy_tables(&mut self, key: &NodeKey, cx: &mut Context<Self>) {
        let Some(start) = export_start(key) else {
            return;
        };
        let Some(saved) = self.saved_of(key).cloned() else {
            return;
        };
        if let Some(tree) = self.trees.get(&saved.id) {
            cx.emit(SidebarEvent::CopyTables {
                metadata: tree.metadata.clone(),
                saved,
                start,
            });
        }
    }

    /// The schema of the row selected, for File › Export Tables… and Copy Tables To….
    pub fn selected_namespace(&self) -> Option<&str> {
        namespace_of(self.picked.only()?)
    }

    /// Tables take an import, views do not.
    fn is_table(&self, key: &NodeKey) -> bool {
        self.relation_is(key, &[RelationKind::Table, RelationKind::ForeignTable])
    }

    fn relation_is(&self, key: &NodeKey, kinds: &[RelationKind]) -> bool {
        let Some((ns, rel)) = key.relation() else {
            return false;
        };
        let Some(id) = key.connection() else {
            return false;
        };
        self.trees.get(&id).is_some_and(|tree| {
            tree.metadata
                .snapshot()
                .relations(ns)
                .loaded()
                .is_some_and(|relations| {
                    relations
                        .iter()
                        .any(|relation| *relation.name == **rel && kinds.contains(&relation.kind))
                })
        })
    }

    fn menu_items(&self, key: Option<&NodeKey>) -> Vec<Item> {
        let Some(key) = key else {
            return vec![Item::NewConnection, Item::NewFolder];
        };
        let mut items = menu_items(key);
        if !self.is_table(key) {
            items.retain(|item| *item != Item::ImportCsv);
        }
        // Only a plain table is copied: a foreign table's rows are elsewhere.
        if !self.relation_is(key, &[RelationKind::Table]) {
            items.retain(|item| *item != Item::CopyTable);
        }
        if self.other_end(key).is_none() {
            items.retain(|item| *item != Item::OpenOther);
        }
        if matches!(key, NodeKey::Item(..)) && self.name_in_sql(key).is_none() {
            items.retain(|item| *item != Item::CopyName);
        }
        items
    }

    /// Copy Name: the name as it is written in SQL; as it is for a query, and where there is no
    /// SQL.
    fn copy_name(&mut self, key: &NodeKey, cx: &mut Context<Self>) {
        let name = match key {
            NodeKey::Query(_, id) => self.query_name(*id).map(|name| name.to_string()),
            NodeKey::Collection(_, name)
            | NodeKey::Vector(_, _, Some(name))
            | NodeKey::PayloadIndex(_, _, name)
            | NodeKey::Database(_, name)
            | NodeKey::Documents(_, _, name)
            | NodeKey::DocumentIndex(_, _, _, name) => Some(name.to_string()),
            _ => self.name_in_sql(key),
        };
        if let Some(name) = name {
            cx.write_to_clipboard(ClipboardItem::new_string(name));
            cx.emit(SidebarEvent::CopiedName);
        }
    }

    fn name_in_sql(&self, key: &NodeKey) -> Option<String> {
        let kind = self.saved_of(key)?.config.kind.sql()?;
        match key {
            NodeKey::Namespace(_, ns) => Some(qd_sql::quote_identifier(ns, kind).into_owned()),
            NodeKey::Relation(id, ns, rel) => {
                Some(tree::qualified(ns, rel, self.is_default(*id, ns), kind))
            }
            NodeKey::Column(_, _, _, column) => {
                Some(qd_sql::quote_identifier(column, kind).into_owned())
            }
            // A reference stands for the table that points here.
            NodeKey::Item(_, _, _, Part::References, _) => {
                let other = self.other_end(key)?;
                self.name_in_sql(&other)
            }
            NodeKey::Item(..) => {
                let name = self.item_name(key)?;
                Some(qd_sql::quote_identifier(&name, kind).into_owned())
            }
            _ => None,
        }
    }

    fn is_default(&self, id: ConnectionId, ns: &str) -> bool {
        self.trees.get(&id).is_some_and(|tree| {
            tree.metadata
                .snapshot()
                .namespaces()
                .loaded()
                .is_some_and(|all| {
                    all.iter()
                        .any(|namespace| namespace.is_default && namespace.name == ns)
                })
        })
    }

    /// The name of the constraint, index or trigger a row under a part stands for; `None` for a
    /// constraint SQLite keeps no name for.
    fn item_name(&self, key: &NodeKey) -> Option<String> {
        let NodeKey::Item(id, ns, rel, part, ix) = key else {
            return None;
        };
        let catalog = self.trees.get(id)?.metadata.snapshot();
        match part {
            Part::Constraints | Part::ForeignKeys => catalog
                .details(ns, rel)
                .loaded()?
                .keys
                .get(*ix)?
                .name
                .clone(),
            Part::Indexes => Some(
                catalog
                    .details(ns, rel)
                    .loaded()?
                    .indexes
                    .get(*ix)?
                    .name
                    .clone(),
            ),
            Part::Triggers => Some(catalog.triggers(ns, rel).loaded()?.get(*ix)?.name.clone()),
            Part::Columns | Part::References => None,
        }
    }

    /// The table at the other end of a foreign key, or the one a reference comes from.
    fn other_end(&self, key: &NodeKey) -> Option<NodeKey> {
        let NodeKey::Item(id, ns, rel, part, ix) = key else {
            return None;
        };
        let catalog = self.trees.get(id)?.metadata.snapshot();
        let (namespace, relation) = match part {
            Part::ForeignKeys => match &catalog.details(ns, rel).loaded()?.keys.get(*ix)?.kind {
                qd_core::KeyKind::Foreign {
                    namespace,
                    relation,
                    ..
                } => (namespace.clone(), relation.clone()),
                _ => return None,
            },
            Part::References => {
                let references = catalog.references(ns, rel).loaded()?.clone();
                let reference = references.get(*ix)?;
                (reference.namespace.clone(), reference.relation.clone())
            }
            _ => return None,
        };
        Some(NodeKey::Relation(*id, namespace.into(), relation.into()))
    }

    /// Open <table> of a foreign key or a reference: that table's tab, at Data.
    fn open_other(&mut self, key: &NodeKey, cx: &mut Context<Self>) {
        if let Some(other) = self.other_end(key) {
            self.open_table(&other, TablePage::Data, None, None, cx);
        }
    }

    /// `Open customers`; with its schema when it lives in another.
    fn open_other_label(&self, key: &NodeKey) -> Option<SharedString> {
        let NodeKey::Relation(_, other_ns, other_rel) = self.other_end(key)? else {
            return None;
        };
        let name = match key.namespace() {
            Some(ns) if *ns == other_ns => other_rel.to_string(),
            _ => format!("{other_ns}.{other_rel}"),
        };
        Some(t!("menu.open_relation", relation = name).into())
    }

    /// `key`: `None` for the space under the tree, which leaves the rows picked as they are, as
    /// a node of the group picked does.
    fn open_menu(
        &mut self,
        key: Option<NodeKey>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut group = Vec::new();
        if let Some(key) = &key {
            if self.picked.holds(key) {
                group = self.picked.group().to_vec();
            } else {
                self.picked.set(Some(key.clone()));
            }
        }
        let items = self.menu_items(key.as_ref()).len() + usize::from(!group.is_empty());
        if items == 0 {
            cx.notify();
            return;
        }
        let state = ui::menu::open(items, None, window, cx);
        self.menu = Some(Menu {
            key,
            group,
            position,
            state,
        });
        cx.notify();
    }

    /// The tree takes the focus, with the row the menu was for selected, so its keys act on it.
    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    fn choose(
        &mut self,
        key: Option<NodeKey>,
        group: Vec<ConnectionId>,
        item: Item,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_menu(window, cx);
        if !group.is_empty() {
            if item == Item::MoveToFolder {
                let keys = group.into_iter().map(NodeKey::Connection).collect();
                cx.emit(SidebarEvent::MoveToFolder(keys));
            }
            return;
        }
        let folder = key.as_ref().and_then(NodeKey::folder);
        match item {
            Item::NewConnection => return cx.emit(SidebarEvent::New(folder)),
            Item::NewFolder => return self.new_folder(folder, window, cx),
            Item::RenameFolder => {
                return folder
                    .into_iter()
                    .for_each(|id| self.rename_folder(id, window, cx));
            }
            Item::DeleteFolder => {
                return folder
                    .into_iter()
                    .for_each(|id| cx.emit(SidebarEvent::DeleteFolder(id)));
            }
            _ => {}
        }
        let Some(key) = key else {
            return;
        };
        let saved = self.saved_of(&key).cloned();
        if let Some(id) = key.query() {
            match item {
                Item::OpenQuery => cx.emit(SidebarEvent::OpenQuery(id)),
                Item::RenameQuery => self.start_rename(&key, window, cx),
                Item::SaveToFile => cx.emit(SidebarEvent::SaveQueryToFile(id)),
                Item::DeleteQuery => cx.emit(SidebarEvent::DeleteQuery(id)),
                Item::CopyName => self.copy_name(&key, cx),
                _ => {}
            }
            return;
        }
        match item {
            Item::NewTab | Item::Edit | Item::Test | Item::Delete | Item::Duplicate => {
                if let Some(saved) = saved {
                    cx.emit(match item {
                        Item::NewTab => SidebarEvent::NewTab(saved),
                        Item::Edit => SidebarEvent::Edit(saved),
                        Item::Test => SidebarEvent::Test(saved),
                        Item::Duplicate => SidebarEvent::Duplicate(saved),
                        _ => SidebarEvent::Delete(saved),
                    });
                }
            }
            Item::MoveToFolder => cx.emit(SidebarEvent::MoveToFolder(vec![key])),
            Item::NewConnection | Item::NewFolder | Item::RenameFolder | Item::DeleteFolder => {}
            Item::Disconnect => {
                if let Some(saved) = saved.filter(|saved| self.is_connected(saved.id, cx)) {
                    cx.emit(SidebarEvent::Disconnect(saved));
                }
            }
            Item::OpenQuery | Item::RenameQuery | Item::SaveToFile | Item::DeleteQuery => {}
            Item::Refresh => self.refresh(&key, cx),
            Item::SortByName => self.set_order(TableOrder::Name, cx),
            Item::SortBySize => self.set_order(TableOrder::Size, cx),
            Item::OpenTable => self.open_table(&key, TablePage::Data, None, None, cx),
            Item::OpenCollection if matches!(key, NodeKey::Documents(..)) => {
                self.open_documents(&key, DocumentsPage::Data, cx)
            }
            Item::OpenPipeline => self.open_documents(&key, DocumentsPage::Pipeline, cx),
            Item::OpenCollection => self.open_collection(&key, CollectionPage::Data, cx),
            Item::OpenProperties if matches!(key, NodeKey::Collection(..)) => {
                self.open_collection(&key, CollectionPage::Properties, cx)
            }
            Item::OpenProperties if matches!(key, NodeKey::Documents(..)) => {
                self.open_documents(&key, DocumentsPage::Properties, cx)
            }
            Item::OpenProperties => self.open_table(&key, TablePage::Properties, None, None, cx),
            Item::ViewDdl => {
                let ddl = Some(PropertiesPart::Ddl);
                self.open_table(&key, TablePage::Properties, ddl, None, cx)
            }
            Item::SelectRows => self.select_rows(&key, cx),
            Item::OpenOther => self.open_other(&key, cx),
            Item::CopyName => self.copy_name(&key, cx),
            Item::ImportCsv => self.import_csv(&key, cx),
            Item::ExportTable | Item::ExportTables => self.export_tables(&key, cx),
            Item::ExportCollection => self.export_collection(&key, cx),
            Item::CreateIndex | Item::DropIndex => self.change_indexes(&key, cx),
            Item::NewCollection => self.new_collection(&key, cx),
            Item::DropCollection => self.drop_collection(&key, cx),
            Item::CopyTable | Item::CopyTables => self.copy_tables(&key, cx),
        }
    }

    fn on_selected(
        &mut self,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Self, &NodeKey, &mut Context<Self>),
    ) {
        if let Some(key) = self.picked.only().cloned() {
            act(self, &key, cx);
        }
    }

    fn menu(&self, menu: &Menu, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let connection = matches!(menu.key, Some(NodeKey::Connection(_)));
        let connected = menu
            .key
            .as_ref()
            .and_then(NodeKey::connection)
            .is_some_and(|id| self.is_connected(id, cx));
        let read_only = menu
            .key
            .as_ref()
            .and_then(|key| self.saved_of(key))
            .is_some_and(|saved| saved.config.read_only);
        // A database without SQL has no tab to write a query in.
        let no_sql = menu
            .key
            .as_ref()
            .and_then(NodeKey::connection)
            .filter(|id| !self.takes_sql(*id))
            .and_then(|id| {
                self.connections
                    .iter()
                    .flatten()
                    .find(|row| row.saved.id == id)
            })
            .map(|row| t!("menu.no_sql", database = row.kind));
        let items = self.menu_items(menu.key.as_ref());
        let other_label = menu.key.as_ref().and_then(|key| self.open_other_label(key));
        let of_view = menu.key.as_ref();
        let of_view = of_view.is_some_and(|key| self.is_document_view(key));
        let grouped = !menu.group.is_empty();
        // Their number heads the menu, as in the menu bar.
        let heading = grouped.then(|| {
            let count = menu.group.len();
            MenuItem::new("menu-group", t!("move_folder.many", count = count)).disabled(true)
        });
        let rows = items.iter().enumerate().map(|(ix, &item)| {
            let (id, icon, label, keys) = item.look();
            let label = match (item, &other_label) {
                (Item::OpenOther, Some(other)) => other.clone(),
                (Item::DropCollection, _) if of_view => t!("collections.drop_view").into(),
                _ => label,
            };
            let before = ix.checked_sub(1).map(|before| items[before]);
            // What opens, then what copies, then Refresh; Copy Name and Delete Query… apart; a
            // connection's and a folder's in three groups.
            let rule = matches!(
                item,
                Item::Delete
                    | Item::DeleteQuery
                    | Item::DeleteFolder
                    | Item::RenameFolder
                    | Item::DropIndex
                    | Item::DropCollection
            ) || (item == Item::Edit && connection)
                || (ix == 0 && grouped)
                // What takes the rows in or out stands apart. An import is not there for a view.
                || item == Item::ImportCsv
                || (item == Item::ExportTable && before != Some(Item::ImportCsv))
                || item == Item::ExportCollection
                || (item == Item::Refresh
                    && ix > 0
                    && !connection
                    && before != Some(Item::CopyName))
                || item == Item::SortByName
                || (item == Item::CopyName
                    && matches!(
                        before,
                        Some(
                            Item::ViewDdl
                                | Item::OpenOther
                                | Item::SaveToFile
                                | Item::ExportTables
                                | Item::CopyTables
                        )
                    ))
                || (item == Item::CopyName
                    && matches!(menu.key, Some(NodeKey::Collection(..))))
                || (item == Item::Refresh
                    && matches!(
                        menu.key,
                        Some(NodeKey::Collection(..) | NodeKey::Documents(..))
                    ))
                || (item == Item::Refresh && before == Some(Item::NewTab) && no_sql.is_some());
            // Off, not hidden, so every connection's and table's menu keeps its order.
            let writes = matches!(
                item,
                Item::ImportCsv
                    | Item::CreateIndex
                    | Item::DropIndex
                    | Item::NewCollection
                    | Item::DropCollection
            );
            let import_off = writes && read_only;
            // One of Export Tables and Copy Tables runs at a time; the other says why it is off.
            let busy = match (item, self.busy) {
                (Item::ExportTable | Item::ExportTables, Some(Busy::Copying)) => {
                    Some(t!("copy_tables.busy"))
                }
                (Item::CopyTable | Item::CopyTables, Some(Busy::Exporting)) => {
                    Some(t!("export_tables.busy"))
                }
                (Item::NewTab, _) => no_sql.clone(),
                (Item::CreateIndex | Item::DropIndex, _) if !read_only => {
                    menu.key.as_ref().and_then(|key| self.indexes_off(key))
                }
                (Item::NewCollection, _) if !read_only => {
                    let key = menu.key.as_ref();
                    key.and_then(|key| self.new_collection_off(key, cx))
                }
                (Item::DropCollection, _) if !read_only => {
                    let key = menu.key.as_ref();
                    key.and_then(|key| self.drop_collection_off(key, cx))
                }
                _ => None,
            };
            let off = (item == Item::Disconnect && !connected)
                || import_off
                || busy.is_some()
                || (grouped && item != Item::MoveToFolder);
            let keys: Option<SharedString> = if import_off {
                Some(t!("status.read_only").into())
            } else if item == Item::NewConnection && menu.key.is_some() {
                // ⌘N makes it where the row picked is; a folder's makes it inside.
                None
            } else {
                keys.map(|key| crate::shortcuts::label(key).into())
            };
            let key = menu.key.clone();
            let group = menu.group.clone();
            let row = MenuItem::new(id, label)
                .icon(icon)
                .danger(matches!(
                    item,
                    Item::Delete
                        | Item::DeleteQuery
                        | Item::DeleteFolder
                        | Item::DropIndex
                        | Item::DropCollection
                ))
                .disabled(off)
                .rule_before(rule)
                .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                    this.choose(key.clone(), group.clone(), item, window, cx)
                }));
            let row = match busy {
                Some(busy) => row.detail(busy),
                None => row,
            };
            let row = match item {
                Item::SortByName => row.checked(self.order == TableOrder::Name),
                Item::SortBySize => row.checked(self.order == TableOrder::Size),
                _ => row,
            };
            match keys {
                Some(keys) => row.keys(keys),
                None => row,
            }
        });
        let items: Vec<_> = heading.into_iter().chain(rows).collect();
        let width = match menu.key {
            Some(NodeKey::Relation(..) | NodeKey::Item(..) | NodeKey::Query(..)) => 240.,
            _ => 220.,
        };
        let panel = ui::menu::Menu::new(
            "connection-menu",
            &menu.state,
            width,
            ui::listen(cx, |this: &mut Self, window, cx| {
                this.close_menu(window, cx)
            }),
        )
        .items(items);
        ui::menu::at(menu.position, panel)
    }

    /// The end of a connection's row: a green plug that disconnects while the connection is in use,
    /// else a grey one that is not a button.
    fn mark(
        &self,
        ix: usize,
        connection: ConnectionId,
        users: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = tokens(cx);
        let (head, click): (SharedString, bool) = match users {
            Some(users) => (t!("disconnect.connected", users = users).into(), true),
            None => (t!("disconnect.not_connected").into(), false),
        };
        // The SSH server the connection goes through; the connections in use that go the same way
        // share its session.
        let through: Option<SharedString> = self
            .connection(connection)
            .and_then(|saved| saved.config.ssh.as_ref())
            .map(|ssh| {
                let shared = self.sharing_ssh(connection, ssh, cx);
                if click && !shared.is_empty() {
                    t!(
                        "disconnect.through_shared",
                        ssh = ssh.host(),
                        names = shared.join(", ")
                    )
                } else {
                    t!("disconnect.through", ssh = ssh.host())
                }
                .into()
            });
        // GPUI shows a tooltip still waiting for its delay even under the dialog a click
        // opened; only an element with no tooltip drops it.
        let quiet = self.quiet_mark == Some(connection);
        div()
            .id(("connection-mark", ix))
            .test_support()
            .aria_label(head.clone())
            .flex_none()
            .size(px(HIT))
            .flex()
            .items_center()
            .justify_center()
            .when(!quiet, |this| {
                this.tooltip(mark_tip(head.clone(), through, click).build())
            })
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if !hovered && this.quiet_mark == Some(connection) {
                    this.quiet_mark = None;
                    cx.notify();
                }
            }))
            .when(click, |this| {
                this.hover(|style| style.bg(color(tokens.hover)))
                    // As on the arrow: not a press of the row, and the tree still takes the focus.
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            window.prevent_default();
                            window.focus(&this.focus, cx);
                        }),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.quiet_mark = Some(connection);
                        cx.notify();
                        if let Some(saved) = this.connection(connection).cloned() {
                            cx.emit(SidebarEvent::Disconnect(saved));
                        }
                    }))
            })
            .child(
                Icon::new(if click {
                    IconName::Plug
                } else {
                    IconName::Unplug
                })
                .size(px(ICON))
                .text_color(color(if click { tokens.ok } else { tokens.edge })),
            )
            .into_any_element()
    }

    /// The names of the connections in use inside a folder, its folders' included.
    fn folder_users(&self, id: FolderId, cx: &App) -> Option<Vec<SharedString>> {
        let users: Vec<SharedString> = self
            .connections
            .iter()
            .flatten()
            .filter(|row| {
                self.members
                    .get(&id)
                    .is_some_and(|members| members.contains(&row.saved.id))
                    && self.is_connected(row.saved.id, cx)
            })
            .map(|row| row.name.clone())
            .collect();
        (!users.is_empty()).then_some(users)
    }

    fn render_row(&mut self, ix: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(ix).cloned() else {
            return div().into_any_element();
        };
        let tokens = tokens(cx);
        let indent = px(row.depth as f32 * INDENT);
        let conn_ix = match &row.key {
            NodeKey::Connection(id) if row.is_node() => self
                .connections
                .iter()
                .flatten()
                .position(|connection| connection.saved.id == *id),
            _ => None,
        };
        let id: ElementId = match conn_ix {
            Some(conn_ix) => ("connection", conn_ix).into(),
            None => ("tree-row", ix).into(),
        };
        match row.line {
            Line::Node {
                icon,
                name,
                matched,
                note,
                open,
                failed,
                dim,
                tip,
            } => {
                let picked = self.picked.holds(&row.key);
                let receives = self.drag.as_ref().is_some_and(|drag| {
                    matches!((&row.key, drag.over), (NodeKey::Folder(id), Over::Place(Some(to))) if *id == to)
                });
                let strong = picked || receives;
                let key = row.key.clone();
                let menu_key = row.key.clone();
                let toggle_key = row.key.clone();
                let saved = conn_ix
                    .and_then(|ix| self.connections.as_ref()?.get(ix))
                    .map(|row| &row.saved);
                let read_only = saved.is_some_and(|saved| saved.config.read_only);
                let mark = saved.map(|saved| {
                    let id = saved.id;
                    let users = self.users.get(&id).map(Vec::as_slice).unwrap_or_default();
                    let tree = self.tree_connected(id, cx);
                    (
                        id,
                        (!users.is_empty() || tree).then(|| users_text(users, tree)),
                    )
                });
                let connected = mark.as_ref().is_some_and(|(_, users)| users.is_some());
                let marked = saved
                    .and_then(|saved| self.environment_of(saved))
                    .map(|environment| environment.color)
                    .filter(|_| !failed);
                let (icon_name, icon_color) = match marked {
                    _ if failed => (IconName::CircleX, color(tokens.err)),
                    Some(marked) => (icon_of(icon), theme::environment_color(marked, cx)),
                    None => (icon_of(icon), color(tokens.fg2)),
                };
                let label: SharedString = name.to_string().into();
                let text = match matched {
                    Some(range) => StyledText::new(label.clone())
                        .with_highlights([(
                            range,
                            HighlightStyle {
                                background_color: Some(color(tokens.sel_strong)),
                                ..Default::default()
                            },
                        )])
                        .into_any_element(),
                    None => label.clone().into_any_element(),
                };
                // *default*: the server gave the vector no name.
                let unnamed = matches!(row.key, NodeKey::Vector(_, _, None));
                let is_default = note == Note::Default;
                let waiting = note == Note::Waiting;
                let locked = note == Note::Locked;
                let renaming = self
                    .renaming
                    .as_ref()
                    .filter(|renaming| row.key.query() == Some(renaming.query))
                    .map(|renaming| (renaming.input.clone(), false, false))
                    .or_else(|| {
                        self.naming
                            .as_ref()
                            .filter(|naming| naming.key() == row.key)
                            .map(|naming| (naming.input.clone(), true, naming.problem.is_some()))
                    });
                // A closed folder stands for the connections in use inside it.
                let folder_users = match (&row.key, open) {
                    (NodeKey::Folder(id), Some(false)) => self.folder_users(*id, cx),
                    _ => None,
                };
                let note_text: Option<SharedString> = match &note {
                    _ if renaming.is_some() => None,
                    Note::None | Note::Waiting | Note::Locked => None,
                    Note::Default => Some(t!("tree.default").into()),
                    Note::Count(count) => Some(tree::count_text(*count).into()),
                    Note::Detail(detail) | Note::Size { text: detail, .. } => {
                        Some(detail.to_string().into())
                    }
                };
                // On the number only, as the name keeps its own.
                let note_tip = match &note {
                    Note::Size { tip, .. } if self.menu.is_none() => Some(tip.clone()),
                    _ => None,
                };
                // A number cut to `32…` could be KB or MB: it shows whole or not at all.
                let whole = matches!(note, Note::Size { .. });
                let mark_ix = conn_ix.unwrap_or_default();
                let dragged = match &row.key {
                    NodeKey::Relation(id, namespace, relation) if self.canvas == Some(*id) => {
                        Some(DraggedTable {
                            connection: *id,
                            namespace: namespace.clone(),
                            relation: relation.clone(),
                        })
                    }
                    _ => None,
                };
                let moves = (dragged.is_some()
                    || matches!(row.key, NodeKey::Connection(_) | NodeKey::Folder(_)))
                    && self.naming.is_none()
                    && self.renaming.is_none();
                let press_key = row.key.clone();
                h_flex()
                    .id(id)
                    .relative()
                    .w_full()
                    .h(px(24.))
                    .pl(indent)
                    .pr(px(8.))
                    .gap(px(4.))
                    .text_color(color(if dim {
                        theme::secondary(strong, tokens)
                    } else {
                        tokens.fg
                    }))
                    .when(strong, |this| this.bg(color(tokens.sel_strong)))
                    // The pointer still rests on the row while its menu is open.
                    .when_some(
                        tip.filter(|_| self.menu.is_none() && renaming.is_none()),
                        |this, tip| {
                            // A query's: its name in bold, then a line each.
                            let mut lines = tip.split('\n');
                            let head = lines.next().unwrap_or_default().to_owned();
                            let bold = if tip.contains('\n') { head.len() } else { 0 };
                            let tooltip = lines.fold(
                                Tooltip::new("tree-tip", head).bold(bold),
                                |tooltip, line| tooltip.line(line.to_owned()),
                            );
                            this.tooltip(tooltip.build())
                        },
                    )
                    .when(connected || folder_users.is_some(), |this| {
                        this.child(
                            div()
                                .id(match folder_users {
                                    Some(_) => ElementId::from(("folder-bar", ix)),
                                    None => ElementId::from(("connected-bar", mark_ix)),
                                })
                                .test_support()
                                .absolute()
                                .left_0()
                                .top_0()
                                .bottom_0()
                                .w(px(3.))
                                .bg(color(tokens.ok)),
                        )
                    })
                    .when(receives, |this| {
                        this.child(outline(("tree-receives", ix).into(), tokens))
                    })
                    .when(!strong, |this| {
                        this.hover(|style| style.bg(color(tokens.hover)))
                    })
                    .when(moves, |this| {
                        let sidebar = cx.weak_entity();
                        this.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, _, _| {
                                this.press = Some(Press {
                                    key: press_key.clone(),
                                    at: event.position,
                                    clicks: event.click_count,
                                    modifiers: event.modifiers,
                                });
                            }),
                        )
                        .on_drag(
                            RowDrag { table: dragged },
                            move |_, grabbed, _, cx| {
                                cx.new(|_| DragLabel::new(sidebar.clone(), grabbed))
                            },
                        )
                    })
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.click_row(&key, event.click_count(), event.modifiers(), window, cx)
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            // The menu takes focus, not the tree around the row.
                            window.prevent_default();
                            // The space under the tree has a menu of its own.
                            cx.stop_propagation();
                            this.open_menu(Some(menu_key.clone()), event.position, window, cx)
                        }),
                    )
                    .test_support()
                    .aria_label(label.clone())
                    .when_some(note_text.clone(), |this, note| this.aria_description(note))
                    .aria_selected(picked)
                    .when_some(open, |this, open| this.aria_expanded(open))
                    .child(
                        div()
                            .id(("tree-toggle", ix))
                            .test_support()
                            .flex_none()
                            .size(px(HIT))
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(open.is_some(), |this| {
                                this.child(
                                    Icon::new(if open == Some(true) {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    })
                                    .size(px(ICON_SM))
                                    .text_color(color(tokens.fg2)),
                                )
                                // A drag of the row would take its press.
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.picked.set(Some(toggle_key.clone()));
                                        window.focus(&this.focus, cx);
                                        this.toggle(&toggle_key, cx);
                                    },
                                ))
                            }),
                    )
                    .child(
                        div()
                            .id(("node-icon", ix))
                            .flex_none()
                            .test_support()
                            .when_some(marked, |this, marked| {
                                this.aria_label(environments::color_name(marked))
                            })
                            .child(Icon::new(icon_name).size(px(ICON)).text_color(icon_color)),
                    )
                    .child(match renaming {
                        Some((input, folder, bad)) => div()
                            .id(("tree-rename", ix))
                            .flex_1()
                            .min_w_0()
                            .key_context(dialog::CONTEXT)
                            .on_action(cx.listener(move |this, _: &Dismiss, window, cx| {
                                if folder {
                                    this.finish_naming(false, window, cx)
                                } else {
                                    this.finish_rename(false, window, cx)
                                }
                            }))
                            // The field passes these keys on, and the tree would act on its row.
                            .on_action(|_: &ActivateNode, _, _| {})
                            .on_action(|_: &SelectPrevious, _, _| {})
                            .on_action(|_: &SelectNext, _, _| {})
                            .on_mouse_down_out(cx.listener(move |this, _, window, cx| {
                                if folder {
                                    this.finish_naming(true, window, cx)
                                } else {
                                    this.finish_rename(true, window, cx)
                                }
                            }))
                            // A click in the field stays there: the row would take the focus.
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child({
                                let field = ui::input::input(
                                    &input,
                                    ("tree-rename-input", ix),
                                    ui::Size::Small,
                                );
                                if bad {
                                    field.focus_bordered(false).border_color(color(tokens.err))
                                } else {
                                    field
                                }
                            })
                            .into_any_element(),
                        None => div()
                            .min_w_0()
                            .truncate()
                            .when(connected, |this| this.font_weight(FontWeight::SEMIBOLD))
                            .when(unnamed, |this| this.italic())
                            .child(text)
                            .into_any_element(),
                    })
                    .when(read_only, |this| {
                        this.child(
                            div()
                                .id(("read-only", ix))
                                .flex_none()
                                .test_support()
                                .aria_label(t!("status.read_only"))
                                .child(
                                    Icon::new(IconName::Lock)
                                        .size(px(ICON_SM))
                                        .text_color(color(theme::secondary(strong, tokens))),
                                ),
                        )
                    })
                    .when(mark.is_some() && note_text.is_none(), |this| {
                        this.child(div().flex_1())
                    })
                    .when_some(note_text, |this, note| {
                        // The database's name is the third sign of a connection in use; on the
                        // selected row green falls under 4.5: 1, so it takes `fg` there.
                        let note_color = match (connected, strong) {
                            (true, false) => tokens.ok,
                            (true, true) => tokens.fg,
                            (false, _) => theme::secondary(strong, tokens),
                        };
                        let note_div = div()
                            .text_size(px(TEXT_SM))
                            .text_color(color(note_color))
                            .when(connected, |this| this.font_weight(FontWeight::SEMIBOLD));
                        if is_default {
                            this.child(note_div.flex_none().child(note))
                        } else {
                            // The name keeps its room: the note gives way first, and with too
                            // little room left it wraps onto a second line the row clips, so no
                            // lone `…` is left.
                            this.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .overflow_hidden()
                                    .flex()
                                    .flex_wrap()
                                    .content_start()
                                    .items_center()
                                    .when(whole, |this| this.justify_end())
                                    .child(div().h_full())
                                    .child(
                                        div()
                                            .map(|this| {
                                                if whole {
                                                    this.flex_none()
                                                } else {
                                                    this.flex_1()
                                                        .flex_basis(px(NOTE_LEAST))
                                                        .min_w_0()
                                                }
                                            })
                                            .pl(px(10.))
                                            .flex()
                                            .justify_end()
                                            .child(
                                                note_div
                                                    .id(("tree-note", ix))
                                                    .test_support()
                                                    .when(!whole, |this| this.min_w_0().truncate())
                                                    .when(whole, |this| this.whitespace_nowrap())
                                                    .when_some(note_tip, |this, tip| {
                                                        this.tooltip(
                                                            Tooltip::new("tree-size-tip", tip)
                                                                .build(),
                                                        )
                                                    })
                                                    .child(note),
                                            ),
                                    ),
                            )
                        }
                    })
                    .when(waiting, |this| {
                        this.child(div().flex_1()).child(ui::spinner::spinner(cx))
                    })
                    .when(locked, |this| {
                        this.child(div().flex_1()).child(
                            div()
                                .id(("tree-locked", ix))
                                .flex_none()
                                .test_support()
                                .aria_label(t!("tree.locked"))
                                .child(
                                    Icon::new(IconName::Lock)
                                        .size(px(ICON_SM))
                                        .text_color(color(theme::secondary(strong, tokens))),
                                ),
                        )
                    })
                    .when_some(mark, |this, (connection, users)| {
                        this.child(self.mark(mark_ix, connection, users, cx))
                    })
                    .when_some(folder_users, |this, users| {
                        this.child(folder_mark(ix, users, cx))
                    })
                    .into_any_element()
            }
            Line::Wait(wait) => {
                let text: SharedString = match wait {
                    Wait::Connecting => t!("connection.connecting").into(),
                    Wait::Loading | Wait::Part => t!("tree.loading").into(),
                };
                h_flex()
                    .id(id)
                    .h(px(24.))
                    .pl(indent + px(HIT + 4.))
                    .gap(px(4.))
                    .text_color(color(tokens.fg2))
                    .test_support()
                    .aria_label(text.clone())
                    .child(
                        h_flex()
                            .size(px(ICON))
                            .flex_none()
                            .justify_center()
                            .when(wait != Wait::Part, |this| {
                                this.child(ui::spinner::spinner(cx))
                            }),
                    )
                    .child(text)
                    .into_any_element()
            }
            Line::Message(text) => {
                let text: SharedString = text.to_string().into();
                v_flex()
                    .id(id)
                    .pt(px(2.))
                    .pb(px(8.))
                    .pr(px(8.))
                    .pl(indent + px(HIT + 4.))
                    .text_size(px(TEXT_SM))
                    .line_height(relative(1.45))
                    .text_color(color(tokens.fg2))
                    .test_support()
                    .aria_label(text.clone())
                    .child(div().w_full().child(text))
                    .into_any_element()
            }
            Line::Problem(text) => {
                let text: SharedString = text.to_string().into();
                v_flex()
                    .id(("tree-problem", ix))
                    .pt(px(2.))
                    .pb(px(8.))
                    .pr(px(8.))
                    .pl(indent + px(HIT + 4.))
                    .text_size(px(TEXT_SM))
                    .line_height(relative(1.45))
                    .text_color(color(tokens.err))
                    .test_support()
                    .aria_label(text.clone())
                    .child(div().w_full().child(text))
                    .into_any_element()
            }
            line @ (Line::Empty | Line::NoQueries | Line::NoConnections | Line::Nothing(_)) => {
                let text: SharedString = match line {
                    Line::NoQueries => t!("tree.no_queries").into(),
                    Line::NoConnections => t!("tree.no_connections").into(),
                    Line::Nothing(nothing) => nothing.text().to_string().into(),
                    _ => t!("tree.empty").into(),
                };
                h_flex()
                    .id(id)
                    .h(px(24.))
                    .pl(indent + px(HIT + 4.))
                    .text_color(color(tokens.fg2))
                    .test_support()
                    .aria_label(text.clone())
                    .child(text)
                    .into_any_element()
            }
            Line::Error { text, edit } => {
                let text: SharedString = text.to_string().into();
                let retry_key = row.key.clone();
                let edit_id = row.key.connection();
                v_flex()
                    .id(id)
                    .pt(px(2.))
                    .pb(px(8.))
                    .pr(px(8.))
                    .pl(indent + px(HIT + 4.))
                    .text_size(px(TEXT_SM))
                    .line_height(relative(1.45))
                    .text_color(color(tokens.err))
                    .test_support()
                    .aria_label(text.clone())
                    .child(div().w_full().child(text))
                    .child(
                        h_flex()
                            .gap(px(4.))
                            .pt(px(6.))
                            .child(
                                ui::button::small(("tree-retry", ix), t!("tree.retry"))
                                    .outline()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.refresh(&retry_key, cx)
                                    })),
                            )
                            .when(edit, |this| {
                                this.child(
                                    ui::button::small(("tree-edit", ix), t!("menu.edit"))
                                        .outline()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(saved) =
                                                edit_id.and_then(|id| this.connection(id)).cloned()
                                            {
                                                cx.emit(SidebarEvent::Edit(saved));
                                            }
                                        })),
                                )
                            }),
                    )
                    .into_any_element()
            }
        }
    }
}

/// What a node's menu offers, in order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Item {
    NewTab,
    /// As a double click: the table tab at Data.
    OpenTable,
    OpenProperties,
    /// A new query running `select *`.
    SelectRows,
    /// The table tab at the DDL part of Properties.
    ViewDdl,
    /// As a double click: the tab of a collection.
    OpenCollection,
    /// The tab of a collection of documents at Pipeline, which runs nothing.
    OpenPipeline,
    CopyName,
    ImportCsv,
    ExportTable,
    ExportTables,
    /// Every document of a collection.
    ExportCollection,
    /// Of the indexes of a collection of documents, and of one of them.
    CreateIndex,
    DropIndex,
    /// Of a database of documents.
    NewCollection,
    /// Of a collection of documents, or of a view.
    DropCollection,
    CopyTable,
    CopyTables,
    /// The table at the other end of a foreign key or a reference: its tab, at Data.
    OpenOther,
    Refresh,
    /// Of the Tables branch: how every connection's tables are ordered.
    SortByName,
    SortBySize,
    Edit,
    Test,
    Disconnect,
    /// A copy of the connection, saved next to it.
    Duplicate,
    MoveToFolder,
    Delete,
    /// Of a folder, and of the space under the tree.
    NewConnection,
    NewFolder,
    RenameFolder,
    DeleteFolder,
    /// Of a saved query.
    OpenQuery,
    RenameQuery,
    SaveToFile,
    DeleteQuery,
}

impl Item {
    fn look(self) -> (&'static str, IconName, SharedString, Option<&'static str>) {
        match self {
            Self::NewTab => (
                "menu-new-tab",
                IconName::FileCode,
                t!("menu.new_tab").into(),
                None,
            ),
            Self::OpenTable => (
                "menu-open-table",
                IconName::Table2,
                t!("menu.open_table").into(),
                Some("enter"),
            ),
            Self::OpenCollection => (
                "menu-open-collection",
                IconName::Table2,
                t!("menu.open_collection").into(),
                Some("enter"),
            ),
            Self::OpenPipeline => (
                "menu-open-pipeline",
                IconName::ListOrdered,
                t!("menu.open_pipeline").into(),
                None,
            ),
            Self::OpenProperties => (
                "menu-open-properties",
                IconName::Info,
                t!("menu.open_properties").into(),
                None,
            ),
            Self::SelectRows => (
                "menu-select-rows",
                IconName::Play,
                t!("menu.select_rows").into(),
                None,
            ),
            Self::ViewDdl => (
                "menu-view-ddl",
                IconName::FileCode,
                t!("menu.view_ddl").into(),
                None,
            ),
            Self::CopyName => (
                "menu-copy-name",
                IconName::Copy,
                t!("menu.copy_name").into(),
                Some("cmd-c"),
            ),
            Self::ImportCsv => (
                "menu-import-csv",
                IconName::FileUp,
                t!("menu.import_csv").into(),
                None,
            ),
            Self::ExportTable => (
                "menu-export-table",
                IconName::Download,
                t!("menu.export_table").into(),
                None,
            ),
            Self::ExportCollection => (
                "menu-export-collection",
                IconName::Download,
                t!("menu.export_collection").into(),
                None,
            ),
            Self::CreateIndex => (
                "menu-create-index",
                IconName::Plus,
                t!("indexes.create").into(),
                None,
            ),
            Self::DropIndex => (
                "menu-drop-index",
                IconName::Trash,
                t!("indexes.drop").into(),
                None,
            ),
            Self::NewCollection => (
                "menu-new-collection",
                IconName::Plus,
                t!("collections.create").into(),
                None,
            ),
            Self::DropCollection => (
                "menu-drop-collection",
                IconName::Trash,
                t!("collections.drop").into(),
                None,
            ),
            Self::ExportTables => (
                "menu-export-tables",
                IconName::Download,
                t!("menu.export_tables").into(),
                None,
            ),
            Self::CopyTable => (
                "menu-copy-table",
                IconName::ArrowRightToLine,
                t!("menu.copy_table").into(),
                None,
            ),
            Self::CopyTables => (
                "menu-copy-tables",
                IconName::ArrowRightToLine,
                t!("menu.copy_tables").into(),
                None,
            ),
            // The label names the table; `Sidebar::menu` writes it.
            Self::OpenOther => ("menu-open-other", IconName::Table2, "".into(), None),
            Self::Refresh => (
                "menu-refresh",
                IconName::RefreshCw,
                t!("menu.refresh").into(),
                Some("cmd-r"),
            ),
            Self::SortByName => (
                "menu-sort-by-name",
                IconName::ArrowDownAZ,
                t!("menu.sort_by_name").into(),
                None,
            ),
            Self::SortBySize => (
                "menu-sort-by-size",
                IconName::ArrowDownWideNarrow,
                t!("menu.sort_by_size").into(),
                None,
            ),
            Self::Edit => ("menu-edit", IconName::Pencil, t!("menu.edit").into(), None),
            Self::Test => ("menu-test", IconName::PlugZap, t!("menu.test").into(), None),
            Self::Disconnect => (
                "menu-disconnect",
                IconName::Unplug,
                t!("menu.disconnect").into(),
                None,
            ),
            Self::Duplicate => (
                "menu-duplicate",
                IconName::CopyPlus,
                t!("menu.duplicate").into(),
                None,
            ),
            Self::MoveToFolder => (
                "menu-move-to-folder",
                IconName::FolderInput,
                t!("menu.move_to_folder").into(),
                None,
            ),
            Self::Delete => ("menu-delete", IconName::X, t!("menu.delete").into(), None),
            Self::NewConnection => (
                "menu-new-connection",
                IconName::Plus,
                t!("menu.new_connection").into(),
                Some("cmd-n"),
            ),
            Self::NewFolder => (
                "menu-new-folder",
                IconName::FolderPlus,
                t!("menu.new_folder").into(),
                None,
            ),
            Self::RenameFolder => (
                "menu-rename-folder",
                IconName::Pencil,
                t!("menu.rename").into(),
                None,
            ),
            Self::DeleteFolder => (
                "menu-delete-folder",
                IconName::X,
                t!("menu.delete_folder").into(),
                None,
            ),
            Self::OpenQuery => (
                "menu-open-query",
                IconName::FileCode,
                t!("menu.open").into(),
                Some("enter"),
            ),
            Self::RenameQuery => (
                "menu-rename-query",
                IconName::Pencil,
                t!("menu.rename").into(),
                None,
            ),
            Self::SaveToFile => (
                "menu-save-to-file",
                IconName::Download,
                t!("menu.save_to_file").into(),
                None,
            ),
            Self::DeleteQuery => (
                "menu-delete-query",
                IconName::Trash,
                t!("menu.delete_query").into(),
                None,
            ),
        }
    }
}

fn namespace_of(key: &NodeKey) -> Option<&str> {
    match key {
        NodeKey::Namespace(_, ns)
        | NodeKey::Group(_, ns, _)
        | NodeKey::Relation(_, ns, _)
        | NodeKey::Column(_, ns, ..)
        | NodeKey::Part(_, ns, ..)
        | NodeKey::Item(_, ns, ..) => Some(ns),
        _ => None,
    }
}

/// The tables a row of the tree stands for in Export Tables.
fn export_start(key: &NodeKey) -> Option<Start> {
    match key {
        NodeKey::Relation(_, ns, rel) => Some(Start::Table(ns.to_string(), rel.to_string())),
        key => namespace_of(key).map(|ns| Start::Schema(ns.to_owned())),
    }
}

fn menu_items(key: &NodeKey) -> Vec<Item> {
    match key {
        NodeKey::Connection(_) => vec![
            Item::NewTab,
            Item::Refresh,
            Item::Test,
            Item::Disconnect,
            Item::Edit,
            Item::Duplicate,
            Item::MoveToFolder,
            Item::Delete,
        ],
        NodeKey::Folder(_) => vec![
            Item::NewConnection,
            Item::NewFolder,
            Item::RenameFolder,
            Item::MoveToFolder,
            Item::DeleteFolder,
        ],
        NodeKey::Namespace(..) => vec![
            Item::ExportTables,
            Item::CopyTables,
            Item::CopyName,
            Item::Refresh,
        ],
        NodeKey::Relation(..) => vec![
            Item::OpenTable,
            Item::OpenProperties,
            Item::SelectRows,
            Item::ViewDdl,
            Item::CopyName,
            Item::ImportCsv,
            Item::ExportTable,
            Item::CopyTable,
            Item::Refresh,
        ],
        NodeKey::Column(..) => vec![Item::CopyName],
        NodeKey::Group(_, _, tree::Group::Tables) => vec![
            Item::ExportTables,
            Item::CopyTables,
            Item::Refresh,
            Item::SortByName,
            Item::SortBySize,
        ],
        NodeKey::Group(..) | NodeKey::Part(..) => vec![Item::Refresh],
        NodeKey::Query(..) => vec![
            Item::OpenQuery,
            Item::RenameQuery,
            Item::SaveToFile,
            Item::CopyName,
            Item::DeleteQuery,
        ],
        NodeKey::Collection(..) => vec![
            Item::OpenCollection,
            Item::OpenProperties,
            Item::CopyName,
            Item::Refresh,
        ],
        NodeKey::CollectionPart(..) => vec![Item::Refresh],
        NodeKey::DocumentIndexes(..) => vec![Item::CreateIndex, Item::Refresh],
        NodeKey::Database(..) => vec![Item::NewCollection, Item::Refresh, Item::CopyName],
        NodeKey::Documents(..) => vec![
            Item::OpenCollection,
            Item::OpenPipeline,
            Item::OpenProperties,
            Item::ExportCollection,
            Item::CopyName,
            Item::Refresh,
            Item::DropCollection,
        ],
        NodeKey::DocumentIndex(..) => vec![Item::CopyName, Item::DropIndex],
        NodeKey::Vector(_, _, Some(_)) | NodeKey::PayloadIndex(..) => vec![Item::CopyName],
        NodeKey::Queries(_)
        | NodeKey::NoConnection
        | NodeKey::NewFolder(_)
        | NodeKey::Vector(_, _, None) => Vec::new(),
        NodeKey::Item(_, _, _, Part::ForeignKeys | Part::References, _) => {
            vec![Item::OpenOther, Item::CopyName]
        }
        NodeKey::Item(..) => vec![Item::CopyName],
    }
}

/// The end of a closed folder's row with connections in use inside: a green plug that is not a
/// button; Disconnect is on each connection's own row.
fn folder_mark(ix: usize, users: Vec<SharedString>, cx: &App) -> AnyElement {
    let names: Vec<&str> = users.iter().map(SharedString::as_ref).collect();
    let tip: SharedString = folders::connected_text(&names).into();
    div()
        .id(("folder-mark", ix))
        .test_support()
        .aria_label(tip.clone())
        .flex_none()
        .size(px(HIT))
        .flex()
        .items_center()
        .justify_center()
        .tooltip(Tooltip::new("folder-mark-tip", tip).build())
        .child(
            Icon::new(IconName::Plug)
                .size(px(ICON))
                .text_color(color(tokens(cx).ok)),
        )
        .into_any_element()
}

/// Where what is dragged goes: 2 px of the accent, inside its edges.
fn outline(id: ElementId, tokens: &theme::Tokens) -> impl IntoElement + use<> {
    div()
        .id(id)
        .test_support()
        .absolute()
        .inset_0()
        .border_2()
        .border_color(color(tokens.accent))
}

fn shown_connections(rows: &[Row]) -> impl Iterator<Item = ConnectionId> {
    rows.iter().filter_map(|row| match row.key {
        NodeKey::Connection(id) if row.is_node() => Some(id),
        _ => None,
    })
}

/// Who uses a connection, for its mark: the tabs, then the tree; past three tabs, a count.
fn users_text(users: &[SharedString], tree: bool) -> String {
    if users.len() > 3 {
        let names: Vec<&str> = users[..2].iter().map(SharedString::as_ref).collect();
        return t!(
            "disconnect.more_tabs",
            names = names.join(", "),
            count = users.len() - 2
        )
        .into_owned();
    }
    let mut parts: Vec<String> = users.iter().map(ToString::to_string).collect();
    if tree {
        parts.push(t!("disconnect.tree").into_owned());
    }
    parts.join(", ")
}

/// The tooltip of a connection's mark: who uses it, and what a click does.
fn mark_tip(head: SharedString, through: Option<SharedString>, click: bool) -> Tooltip {
    let state: SharedString = t!("status.connected").into();
    let bold = if click && head.starts_with(state.as_ref()) {
        state.len()
    } else {
        0
    };
    let tip = Tooltip::new("mark-tip", head).bold(bold);
    let tip = match through {
        Some(through) => tip.line(through),
        None => tip,
    };
    if click {
        tip.note(t!("disconnect.click"))
    } else {
        tip
    }
}

/// The read whose part `owner` shows.
fn want_of(owner: &NodeKey) -> Option<Want> {
    match owner {
        NodeKey::Connection(_) => Some(Want::Namespaces),
        NodeKey::Namespace(_, ns) => Some(Want::Relations(ns.clone())),
        NodeKey::Relation(_, ns, rel) => Some(Want::Details(ns.clone(), rel.clone())),
        _ => None,
    }
}

fn icon_of(icon: tree::Icon) -> IconName {
    match icon {
        tree::Icon::Connection => IconName::Database,
        tree::Icon::Namespace => IconName::Layers,
        tree::Icon::Folder => IconName::Folder,
        tree::Icon::FolderOpen => IconName::FolderOpen,
        tree::Icon::Table => IconName::Table2,
        tree::Icon::View => IconName::Eye,
        tree::Icon::Column => IconName::Columns3,
        tree::Icon::KeyColumn | tree::Icon::Key => IconName::KeyRound,
        tree::Icon::Check => IconName::Check,
        tree::Icon::ForeignKey => IconName::Link,
        tree::Icon::Reference => IconName::CornerDownRight,
        tree::Icon::Index => IconName::ListOrdered,
        tree::Icon::Trigger => IconName::Zap,
        tree::Icon::Query => IconName::FileCode,
        tree::Icon::Vector => IconName::Binary,
    }
}

fn connection_rows(mut saved: Vec<SavedConnection>) -> Vec<ConnectionRow> {
    saved.sort_by_cached_key(|saved| saved.name.to_lowercase());
    saved
        .into_iter()
        .map(|saved| ConnectionRow {
            name: saved.name.clone().into(),
            kind: Kind::of(&saved).name(),
            saved,
        })
        .collect()
}

impl Sidebar {
    /// Where `connections.toml` is, and a read of it again once the mistake is gone.
    fn file_buttons(&self, cx: &mut Context<Self>) -> Div {
        let path = cx.try_global::<Connections>().map(|c| c.0.path());
        h_flex()
            .flex_wrap()
            .gap(px(6.))
            .children(path.map(|path| {
                ui::button::small_button(
                    "connections-show-file",
                    None,
                    crate::system::on_linux(
                        t!("export.show_in_finder"),
                        t!("export.show_in_finder_linux"),
                    ),
                    ui::button::Look::Plain,
                    tokens(cx).chrome,
                    cx,
                )
                .on_click(move |_, _, cx| cx.reveal_path(&path))
            }))
            .child(
                ui::button::small_button(
                    "connections-retry",
                    None,
                    t!("connection.unreadable.retry"),
                    ui::button::Look::Plain,
                    tokens(cx).chrome,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.reload(None, cx))),
            )
    }
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _doing = watchdog::doing("render sidebar");
        let tokens = tokens(cx);
        let readable = self.unreadable.is_none();
        let has_rows = readable && self.has_connections() == Some(true);
        if self.drag.is_some() {
            if cx.has_active_drag() {
                // The rows may have moved under a still pointer: a wheel, a folder that opened.
                self.aim(window, cx);
            } else {
                // GPUI ends a drag by itself: a release outside the sidebar.
                self.drag = None;
            }
        }
        let header = h_flex()
            .h(px(32.))
            .pl(px(12.))
            .pr(px(4.))
            .gap(px(2.))
            .text_size(px(TEXT_XS))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(color(tokens.fg2))
            .child(t!("connection.title").to_uppercase())
            .child(div().flex_1())
            .when(has_rows, |this| {
                this.child(ui::tooltip::around(
                    "filter-tree-tip",
                    ui::button::icon_button(
                        "filter-tree",
                        IconName::Search,
                        ICON,
                        t!("tree.filter"),
                    )
                    .ghost()
                    .text_color(color(tokens.fg2))
                    .toggled(self.filter.is_some())
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.filter.is_some() {
                            this.close_filter(window, cx);
                        } else {
                            this.open_filter(window, cx);
                        }
                    })),
                    // ⌘F filters while the tree has the focus.
                    Tooltip::new("filter-tree-tooltip", t!("tree.filter")).keys("cmd-f"),
                ))
            })
            .when(readable, |this| {
                this.child(ui::tooltip::around(
                    "new-folder-tip",
                    ui::button::icon_button(
                        "new-folder-icon",
                        IconName::FolderPlus,
                        ICON,
                        t!("menu.new_folder"),
                    )
                    .ghost()
                    .text_color(color(tokens.fg2))
                    .on_click(cx.listener(|this, _, window, cx| {
                        let parent = this.default_folder();
                        this.new_folder(parent, window, cx)
                    })),
                    Tooltip::new("new-folder-tooltip", t!("menu.new_folder")),
                ))
                .child(ui::tooltip::around(
                    "new-connection-tip",
                    ui::button::icon_button(
                        "new-connection-icon",
                        IconName::Plus,
                        ICON,
                        t!("connection.new"),
                    )
                    .ghost()
                    .text_color(color(tokens.fg2))
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.emit(SidebarEvent::New(this.default_folder()))
                    })),
                    Tooltip::new("new-connection-tooltip", t!("connection.new")).keys("cmd-n"),
                ))
            });

        let filter = self.filter.as_ref().filter(|_| readable).map(|filter| {
            div()
                .id("tree-filter")
                .test_support()
                .px(px(8.))
                .pb(px(6.))
                .key_context(dialog::CONTEXT)
                .on_action(
                    cx.listener(|this, _: &Dismiss, window, cx| this.close_filter(window, cx)),
                )
                .child(ui::input::search(
                    &filter.input,
                    "tree-filter-input",
                    ui::Size::Small,
                    cx,
                ))
        });
        let note = self
            .filter
            .as_ref()
            .filter(|filter| readable && !filter.pattern.is_empty())
            .map(|filter| {
                let text: SharedString = filter.not_loaded.text().into();
                div()
                    .id("tree-filter-note")
                    .px(px(12.))
                    .py(px(6.))
                    .text_size(px(TEXT_SM))
                    .line_height(relative(1.45))
                    .text_color(color(tokens.fg2))
                    .test_support()
                    .aria_label(text.clone())
                    .child(text)
            });

        let skipped = self.skipped.as_ref().filter(|_| readable).map(|trouble| {
            v_flex()
                .flex_none()
                .pb(px(8.))
                .border_b_1()
                .border_color(color(tokens.line))
                .child(ui::message::with_fix(
                    "connections-skipped",
                    ui::message::Tone::Warn,
                    None,
                    trouble.title.clone(),
                    Some(trouble.reason.clone()),
                    None,
                    cx,
                ))
                .child(self.file_buttons(cx).pl(px(36.)))
        });
        let body = match &self.connections {
            _ if let Some(trouble) = &self.unreadable => v_flex()
                .items_center()
                .gap(px(10.))
                .pt(px(60.))
                .px(px(16.))
                .child(
                    v_flex()
                        .id("connections-unreadable")
                        .test_support()
                        .aria_label(format!("{}\n{}", trouble.title, trouble.reason))
                        .w_full()
                        .items_center()
                        .gap(px(10.))
                        .text_center()
                        .text_size(px(TEXT_SM))
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .size(px(22.))
                                .text_color(color(tokens.warn)),
                        )
                        .child(trouble.title.clone())
                        .child(
                            div()
                                .w_full()
                                .line_height(relative(1.45))
                                .text_color(color(tokens.fg2))
                                .child(trouble.reason.clone()),
                        ),
                )
                .child(self.file_buttons(cx).justify_center())
                .into_any_element(),
            None => div().into_any_element(),
            // Queries with no connection still show, under No Connection.
            Some(rows) if rows.is_empty() && self.rows.is_empty() => v_flex()
                .items_center()
                .gap(px(10.))
                .pt(px(60.))
                .px(px(16.))
                .text_size(px(TEXT_SM))
                .text_color(color(tokens.fg2))
                .child(
                    Icon::new(IconName::Database)
                        .size(px(22.))
                        .text_color(color(tokens.fg2)),
                )
                .child(t!("connection.none_yet"))
                .child(
                    ui::button::tool(
                        "new-connection",
                        Some(IconName::Plus),
                        Some(t!("connection.new").into()),
                    )
                    .primary()
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SidebarEvent::New(None)))),
                )
                .into_any_element(),
            Some(_) if self.filtering() && self.rows.is_empty() => {
                ui::empty::empty("tree-no-match", t!("tree.no_match"), None, cx).into_any_element()
            }
            Some(_) => list(
                self.list.clone(),
                cx.processor(|this, ix: usize, window, cx| this.render_row(ix, window, cx)),
            )
            .size_full()
            .px(px(4.))
            .pb(px(8. + SPACE_UNDER))
            .into_any_element(),
        };

        let to_top = self
            .drag
            .as_ref()
            .is_some_and(|drag| drag.over == Over::Place(None));
        let refreshable = self
            .picked
            .only()
            .is_some_and(|key| key.connection().is_some() && key.can_refresh());
        v_flex()
            .id("sidebar")
            .size_full()
            .bg(cx.theme().sidebar)
            .when(readable, |this| this.key_context(TREE_CONTEXT))
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &OpenNode, _, cx| this.open_or_close(true, cx)))
            .on_action(cx.listener(|this, _: &CloseNode, _, cx| this.open_or_close(false, cx)))
            .on_action(cx.listener(|this, _: &ActivateNode, window, cx| {
                this.on_selected(cx, |this, key, cx| this.activate(key, window, cx))
            }))
            // `Cmd+R` and Refresh of the menu bar read the branch picked again; on a leaf, which
            // has no Refresh, they do nothing and the item is greyed out.
            .when(refreshable, |this| {
                this.on_action(cx.listener(|this, _: &RefreshConnection, _, cx| {
                    this.on_selected(cx, Self::refresh)
                }))
            })
            .on_action(
                cx.listener(|this, _: &CopyName, _, cx| this.on_selected(cx, Self::copy_name)),
            )
            // Copy of the menu bar's Edit menu.
            .when(self.picked.only().is_some(), |this| {
                this.on_action(
                    cx.listener(|this, _: &input::Copy, _, cx| {
                        this.on_selected(cx, Self::copy_name)
                    }),
                )
            })
            .on_action(cx.listener(|this, _: &FilterTree, window, cx| this.open_filter(window, cx)))
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<RowDrag>, window, cx| {
                    this.drag_to(event.event.position, window, cx)
                }),
            )
            .on_drop(cx.listener(|this, _: &RowDrag, window, cx| this.drop_rows(window, cx)))
            .test_support()
            .child(header)
            .children(filter)
            .children(skipped)
            .child(
                div()
                    .id("connections")
                    .test_support()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            if this.is_under_rows(event.position) {
                                this.unpick(cx);
                            }
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            window.prevent_default();
                            if this.unreadable.is_none() {
                                this.open_menu(None, event.position, window, cx)
                            }
                        }),
                    )
                    .child(body)
                    .when(to_top, |this| {
                        this.child(outline("tree-receives-top".into(), tokens))
                    }),
            )
            .children(note)
            .when_some(self.menu.as_ref(), |this, menu| {
                this.child(self.menu(menu, cx))
            })
    }
}

/// The part of Properties a branch of the tree opens at.
fn properties_part(part: Part) -> PropertiesPart {
    match part {
        Part::Columns => PropertiesPart::Columns,
        Part::Constraints => PropertiesPart::Constraints,
        Part::ForeignKeys => PropertiesPart::ForeignKeys,
        Part::References => PropertiesPart::References,
        Part::Indexes => PropertiesPart::Indexes,
        Part::Triggers => PropertiesPart::Triggers,
    }
}
