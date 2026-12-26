//! The schema tree of the sidebar: the rows it shows, from the folders and the saved connections,
//! the metadata cache of each, the saved queries, and which nodes are open. No GPUI here, so the
//! rules are tested on their own.

mod collections;
mod documents;

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use qd_core::{
    ColumnInfo, Database, DbKind, Error, FkAction, IndexInfo, KeyInfo, KeyKind, MetadataLimit,
    Namespace, Reads, Reference, Relation, RelationDetails, RelationKind, RelationProperties,
    TableSize, TriggerEvent, TriggerInfo, TriggerTiming,
};
use qd_engine::{Catalog, Load, Node};
use qd_store::{ConnectionFolder, ConnectionId, FolderId, QueryId};
use rust_i18n::t;

pub use collections::{CollectionPart, Collections, Nothing, is_gone, vector_text};
pub use documents::{Databases, index_text};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    Tables,
    Views,
}

impl Group {
    fn of(kind: RelationKind) -> Self {
        match kind {
            RelationKind::Table | RelationKind::ForeignTable => Self::Tables,
            RelationKind::View | RelationKind::MaterializedView => Self::Views,
        }
    }
}

/// How the Tables branch orders its tables: by name, or largest first with the tables that have no
/// size last, by name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TableOrder {
    #[default]
    Name,
    Size,
}

/// The branches under a table, in the order they show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Part {
    Columns,
    /// Primary key, unique, check.
    Constraints,
    ForeignKeys,
    /// Foreign keys of other tables that point at this one.
    References,
    Indexes,
    Triggers,
}

impl Part {
    pub const ALL: [Self; 6] = [
        Self::Columns,
        Self::Constraints,
        Self::ForeignKeys,
        Self::References,
        Self::Indexes,
        Self::Triggers,
    ];
}

/// A node of the tree. Names are as the server gives them.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum NodeKey {
    Connection(ConnectionId),
    Namespace(ConnectionId, Arc<str>),
    Group(ConnectionId, Arc<str>, Group),
    Relation(ConnectionId, Arc<str>, Arc<str>),
    Column(ConnectionId, Arc<str>, Arc<str>, Arc<str>),
    Part(ConnectionId, Arc<str>, Arc<str>, Part),
    /// A row under a part other than Columns, by its place in the list the part shows from:
    /// the keys for Constraints and Foreign Keys.
    Item(ConnectionId, Arc<str>, Arc<str>, Part, usize),
    /// The Queries branch of a connection, or of No Connection (`None`).
    Queries(Option<ConnectionId>),
    Query(Option<ConnectionId>, QueryId),
    /// The last branch, for queries with no connection or one deleted since.
    NoConnection,
    /// A folder of connections.
    Folder(FolderId),
    /// The folder New Folder is naming, not saved yet, in this folder or at the top.
    NewFolder(Option<FolderId>),
    /// A collection of a database without SQL, its two branches, and their rows.
    Collection(ConnectionId, Arc<str>),
    CollectionPart(ConnectionId, Arc<str>, CollectionPart),
    /// `None`: the one vector of a collection that names none.
    Vector(ConnectionId, Arc<str>, Option<Arc<str>>),
    PayloadIndex(ConnectionId, Arc<str>, Arc<str>),
    /// A database of a document database, a collection in it, and the branch and the rows of the
    /// collection's indexes.
    Database(ConnectionId, Arc<str>),
    Documents(ConnectionId, Arc<str>, Arc<str>),
    DocumentIndexes(ConnectionId, Arc<str>, Arc<str>),
    DocumentIndex(ConnectionId, Arc<str>, Arc<str>, Arc<str>),
}

impl NodeKey {
    /// The connection the node is under; `None` under No Connection.
    pub fn connection(&self) -> Option<ConnectionId> {
        match self {
            Self::Connection(id)
            | Self::Namespace(id, ..)
            | Self::Group(id, ..)
            | Self::Relation(id, ..)
            | Self::Column(id, ..)
            | Self::Part(id, ..)
            | Self::Item(id, ..)
            | Self::Collection(id, _)
            | Self::CollectionPart(id, ..)
            | Self::Vector(id, ..)
            | Self::PayloadIndex(id, ..)
            | Self::Database(id, _)
            | Self::Documents(id, ..)
            | Self::DocumentIndexes(id, ..)
            | Self::DocumentIndex(id, ..) => Some(*id),
            Self::Queries(group) | Self::Query(group, _) => *group,
            Self::NoConnection | Self::Folder(_) | Self::NewFolder(_) => None,
        }
    }

    pub fn folder(&self) -> Option<FolderId> {
        match self {
            Self::Folder(id) => Some(*id),
            _ => None,
        }
    }

    /// The collection the node is, or is inside.
    pub fn collection(&self) -> Option<&Arc<str>> {
        match self {
            Self::Collection(_, name)
            | Self::CollectionPart(_, name, _)
            | Self::Vector(_, name, _)
            | Self::PayloadIndex(_, name, _) => Some(name),
            _ => None,
        }
    }

    /// The database of a document database the node is, or is inside.
    pub fn database(&self) -> Option<&Arc<str>> {
        match self {
            Self::Database(_, database)
            | Self::Documents(_, database, _)
            | Self::DocumentIndexes(_, database, _)
            | Self::DocumentIndex(_, database, ..) => Some(database),
            _ => None,
        }
    }

    /// The database and the name of the collection of documents the node is, or is inside.
    pub fn documents(&self) -> Option<(&Arc<str>, &Arc<str>)> {
        match self {
            Self::Documents(_, database, name)
            | Self::DocumentIndexes(_, database, name)
            | Self::DocumentIndex(_, database, name, _) => Some((database, name)),
            _ => None,
        }
    }

    pub fn query(&self) -> Option<QueryId> {
        match self {
            Self::Query(_, id) => Some(*id),
            _ => None,
        }
    }

    pub fn namespace(&self) -> Option<&Arc<str>> {
        match self {
            Self::Connection(_)
            | Self::Queries(_)
            | Self::Query(..)
            | Self::NoConnection
            | Self::Folder(_)
            | Self::NewFolder(_)
            | Self::Collection(..)
            | Self::CollectionPart(..)
            | Self::Vector(..)
            | Self::PayloadIndex(..)
            | Self::Database(..)
            | Self::Documents(..)
            | Self::DocumentIndexes(..)
            | Self::DocumentIndex(..) => None,
            Self::Namespace(_, ns)
            | Self::Group(_, ns, _)
            | Self::Relation(_, ns, _)
            | Self::Column(_, ns, ..)
            | Self::Part(_, ns, ..)
            | Self::Item(_, ns, ..) => Some(ns),
        }
    }

    /// The table or view the node is, or is inside.
    pub fn relation(&self) -> Option<(&Arc<str>, &Arc<str>)> {
        match self {
            Self::Relation(_, ns, rel)
            | Self::Column(_, ns, rel, _)
            | Self::Part(_, ns, rel, _)
            | Self::Item(_, ns, rel, ..) => Some((ns, rel)),
            _ => None,
        }
    }

    /// What Refresh reads again of a SQL database: groups stand for their namespace or relation;
    /// leaves have no Refresh.
    pub fn refresh(&self) -> Option<Node> {
        match self {
            Self::Connection(_) => Some(Node::Connection),
            Self::Namespace(_, ns) | Self::Group(_, ns, _) => Some(Node::Namespace(ns.to_string())),
            Self::Relation(_, ns, rel) | Self::Part(_, ns, rel, _) => Some(Node::Relation {
                namespace: ns.to_string(),
                relation: rel.to_string(),
            }),
            Self::Column(..)
            | Self::Item(..)
            | Self::Queries(_)
            | Self::Query(..)
            | Self::NoConnection
            | Self::Folder(_)
            | Self::NewFolder(_)
            | Self::Collection(..)
            | Self::CollectionPart(..)
            | Self::Vector(..)
            | Self::PayloadIndex(..)
            | Self::Database(..)
            | Self::Documents(..)
            | Self::DocumentIndexes(..)
            | Self::DocumentIndex(..) => None,
        }
    }

    /// Whether Refresh of the menu bar reads it again.
    pub fn can_refresh(&self) -> bool {
        self.refresh().is_some()
            || matches!(
                self,
                Self::Collection(..)
                    | Self::CollectionPart(..)
                    | Self::Database(..)
                    | Self::Documents(..)
                    | Self::DocumentIndexes(..)
            )
    }

    /// The node that owns the read Refresh starts, where its error shows.
    pub fn owner(&self) -> Option<NodeKey> {
        match self {
            Self::Connection(_) => Some(self.clone()),
            Self::Namespace(id, ns) | Self::Group(id, ns, _) => {
                Some(Self::Namespace(*id, ns.clone()))
            }
            Self::Relation(id, ns, rel) | Self::Part(id, ns, rel, _) => {
                Some(Self::Relation(*id, ns.clone(), rel.clone()))
            }
            Self::Column(..)
            | Self::Item(..)
            | Self::Queries(_)
            | Self::Query(..)
            | Self::NoConnection
            | Self::Folder(_)
            | Self::NewFolder(_)
            | Self::Vector(..)
            | Self::PayloadIndex(..)
            | Self::DocumentIndex(..) => None,
            Self::Collection(id, name) | Self::CollectionPart(id, name, _) => {
                Some(Self::Collection(*id, name.clone()))
            }
            Self::Database(..) => Some(self.clone()),
            Self::Documents(id, database, name) | Self::DocumentIndexes(id, database, name) => {
                Some(Self::Documents(*id, database.clone(), name.clone()))
            }
        }
    }

    /// Whether `self` is `node` or inside it. Folders hold connections, not their nodes: a
    /// folder is under nothing but itself.
    pub fn is_under(&self, node: &NodeKey) -> bool {
        if self.connection() != node.connection() {
            return false;
        }
        match node {
            Self::Connection(_) => true,
            Self::NoConnection => matches!(
                self,
                Self::NoConnection | Self::Queries(None) | Self::Query(None, _)
            ),
            Self::Namespace(_, ns) => self.namespace() == Some(ns),
            Self::Relation(_, ns, rel) => self.relation() == Some((ns, rel)),
            Self::Queries(_) => matches!(self, Self::Queries(_) | Self::Query(..)),
            Self::Collection(_, name) => self.collection() == Some(name),
            Self::Database(_, name) => self.database() == Some(name),
            Self::Documents(_, database, name) => self.documents() == Some((database, name)),
            _ => self == node,
        }
    }
}

/// A read the tree needs: a part of the cache that an open node shows and nobody read yet.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Want {
    Namespaces,
    Relations(Arc<str>),
    Details(Arc<str>, Arc<str>),
    References(Arc<str>, Arc<str>),
    Triggers(Arc<str>, Arc<str>),
    /// What the server keeps from the account; the tree reads it on MySQL and MariaDB only, for the
    /// triggers they list only to accounts with `TRIGGER`.
    Properties(Arc<str>, Arc<str>),
    /// The sizes of the tables of a namespace, once its names are read.
    Sizes(Arc<str>),
    /// Of a database without SQL: the names of its collections, and what one of them holds.
    Collections,
    Collection(Arc<str>),
    /// Of a document database: the names of its databases, the collections of one, and the indexes
    /// of a collection.
    Databases,
    DocumentCollections(Arc<str>),
    DocumentIndexes(Arc<str>, Arc<str>),
}

impl Want {
    /// The node whose row shows the error of this read.
    pub fn owner(&self, id: ConnectionId) -> NodeKey {
        let part =
            |ns: &Arc<str>, rel: &Arc<str>, part| NodeKey::Part(id, ns.clone(), rel.clone(), part);
        match self {
            Self::Namespaces => NodeKey::Connection(id),
            Self::Relations(ns) => NodeKey::Namespace(id, ns.clone()),
            Self::Details(ns, rel) => NodeKey::Relation(id, ns.clone(), rel.clone()),
            Self::References(ns, rel) => part(ns, rel, Part::References),
            Self::Triggers(ns, rel) | Self::Properties(ns, rel) => part(ns, rel, Part::Triggers),
            // No row shows its error: kept there, it stops the tree asking again until Refresh of
            // the namespace or the connection.
            Self::Sizes(ns) => NodeKey::Group(id, ns.clone(), Group::Tables),
            Self::Collections => NodeKey::Connection(id),
            Self::Collection(name) => NodeKey::Collection(id, name.clone()),
            Self::Databases => NodeKey::Connection(id),
            Self::DocumentCollections(name) => NodeKey::Database(id, name.clone()),
            Self::DocumentIndexes(database, name) => {
                NodeKey::Documents(id, database.clone(), name.clone())
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Connection,
    Namespace,
    Folder,
    FolderOpen,
    Table,
    View,
    Column,
    KeyColumn,
    /// A primary key or unique constraint.
    Key,
    Check,
    ForeignKey,
    /// A foreign key of another table, pointing here.
    Reference,
    Index,
    Trigger,
    /// A saved query.
    Query,
    Vector,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Note {
    None,
    /// The type of a connection, the server's type of a column, what a key or index is.
    Detail(Arc<str>),
    /// The default schema.
    Default,
    /// Items in a group.
    Count(usize),
    /// A part under a table still being read: a spinner where the count goes.
    Waiting,
    /// A part the server keeps from this account: a lock where the count goes.
    Locked,
    /// The size of a table on disk, with data and indexes apart in its tooltip.
    Size {
        text: Arc<str>,
        tip: Arc<str>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    Connecting,
    Loading,
    /// Under an open part being read: the text alone, the spinner being on the part.
    Part,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    Node {
        icon: Icon,
        name: Arc<str>,
        /// The part of the name the filter found.
        matched: Option<Range<usize>>,
        note: Note,
        /// `None` for a leaf.
        open: Option<bool>,
        failed: bool,
        /// In the secondary text color: a disabled trigger.
        dim: bool,
        /// The whole text, for a row whose note cannot hold it.
        tip: Option<Arc<str>>,
    },
    Wait(Wait),
    /// "No tables or views."
    Empty,
    /// The error of `key`'s read, word for word; `edit` offers Edit… for a connection error.
    Error {
        text: Arc<str>,
        edit: bool,
    },
    /// Why a part shows nothing: what the server keeps from the account. Not an error.
    Message(Arc<str>),
    /// "No saved queries." under an open Queries branch.
    NoQueries,
    /// "No connections." under an open folder with nothing in it.
    NoConnections,
    Nothing(Nothing),
    /// What is wrong with the name typed in the row above, such as a name the folder has, or with
    /// the collection above, with no button to put it right.
    Problem(Arc<str>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The node of the row, or the node a wait, empty or error row belongs to.
    pub key: NodeKey,
    pub depth: usize,
    pub line: Line,
}

impl Row {
    pub fn is_node(&self) -> bool {
        matches!(self.line, Line::Node { .. })
    }
}

/// How far the metadata connection of one saved connection got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Closed,
    Connecting,
    /// "Could not connect: …."
    Failed(Arc<str>),
    Open,
}

/// One saved connection as the tree draws it.
pub struct Source<'a> {
    pub id: ConnectionId,
    /// `None` at the top, also when the file names a folder it does not have.
    pub folder: Option<FolderId>,
    pub name: &'a str,
    /// "PostgreSQL", "MariaDB".
    pub kind: &'a str,
    pub db: Database,
    pub phase: &'a Phase,
    pub catalog: Option<&'a Catalog>,
    /// Of a database without SQL, once the tree asked for them.
    pub collections: Option<&'a Collections>,
    /// The same of a document database.
    pub databases: Option<&'a Databases>,
    /// The database the settings name.
    pub database: Option<&'a str>,
    /// Errors of reads the cache does not keep, such as a lost connection, by owner.
    pub errors: &'a HashMap<NodeKey, Arc<str>>,
}

/// A saved query as its row shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryItem {
    pub id: QueryId,
    pub name: Arc<str>,
    /// `14:02`, `Yesterday`, `Dec 3`.
    pub when: Arc<str>,
    /// Name, connection, time, first line, a line each.
    pub tip: Arc<str>,
}

/// The saved queries with text, changed last first, as the tree shows them.
#[derive(Default)]
pub struct Queries {
    /// By connection; `None` holds those with no connection or one deleted since.
    pub lists: HashMap<Option<ConnectionId>, Vec<QueryItem>>,
    /// Why there are none to show: the store cannot be read, or another app holds it.
    pub problem: Option<Arc<str>>,
    /// A window that keeps nothing, as in tests without a workspace, has no Queries branch.
    pub shown: bool,
}

impl Queries {
    fn of(&self, group: Option<ConnectionId>) -> &[QueryItem] {
        self.lists.get(&group).map_or(&[], Vec::as_slice)
    }
}

/// A part of the cache as one row shows it.
enum State<T> {
    Waiting,
    Failed(Arc<str>),
    Ready(Arc<T>),
}

fn state<T>(load: Load<T>, error: Option<&Arc<str>>, source: &Source) -> State<T> {
    if let Some(error) = error {
        return State::Failed(error.clone());
    }
    match load {
        Load::NotLoaded | Load::Loading => State::Waiting,
        Load::Failed(error) => {
            State::Failed(error_text(&error, lock_product(source.db, source.kind)).into())
        }
        Load::Loaded(value) => State::Ready(value),
    }
}

/// The folder New Folder is naming: where it goes, and the name it started with, which places it
/// among the folders until it is saved.
pub struct Draft<'a> {
    pub parent: Option<FolderId>,
    pub name: &'a str,
}

/// The folders and connections of each folder (`None`: the top), in the order the tree shows them:
/// folders first, then connections, each by name without regard to case.
struct Places<'s, 'a> {
    folders: HashMap<Option<FolderId>, Vec<&'s ConnectionFolder>>,
    connections: HashMap<Option<FolderId>, Vec<&'s Source<'a>>>,
    /// Connections inside each folder, its folders' included.
    counts: HashMap<FolderId, usize>,
}

impl<'s, 'a> Places<'s, 'a> {
    /// `sources` come sorted by name.
    fn new(sources: &'s [Source<'a>], folders: &'s [ConnectionFolder]) -> Self {
        let known: HashSet<FolderId> = folders.iter().map(|folder| folder.id).collect();
        let mut by_parent: HashMap<Option<FolderId>, Vec<&ConnectionFolder>> = HashMap::new();
        for folder in folders {
            let parent = folder.parent.filter(|parent| known.contains(parent));
            by_parent.entry(parent).or_default().push(folder);
        }
        for list in by_parent.values_mut() {
            list.sort_by_cached_key(|folder| (folder.name.to_lowercase(), folder.id));
        }
        let mut connections: HashMap<Option<FolderId>, Vec<&Source>> = HashMap::new();
        for source in sources {
            let folder = source.folder.filter(|folder| known.contains(folder));
            connections.entry(folder).or_default().push(source);
        }
        let mut places = Self {
            folders: by_parent,
            connections,
            counts: HashMap::new(),
        };
        for folder in folders {
            places.count(folder.id);
        }
        places
    }

    fn count(&mut self, folder: FolderId) -> usize {
        if let Some(count) = self.counts.get(&folder) {
            return *count;
        }
        // Placed in the map first, so a loop of parents, which the store never gives, ends.
        self.counts.insert(folder, 0);
        let children: Vec<FolderId> = self
            .folders(Some(folder))
            .iter()
            .map(|child| child.id)
            .collect();
        let count = self.connections(Some(folder)).len()
            + children
                .into_iter()
                .map(|child| self.count(child))
                .sum::<usize>();
        self.counts.insert(folder, count);
        count
    }

    fn folders(&self, parent: Option<FolderId>) -> &[&'s ConnectionFolder] {
        self.folders.get(&parent).map_or(&[], Vec::as_slice)
    }

    fn connections(&self, folder: Option<FolderId>) -> &[&'s Source<'a>] {
        self.connections.get(&folder).map_or(&[], Vec::as_slice)
    }
}

/// The connections inside each folder, its folders' included: what a closed folder's plug stands
/// for.
pub fn members(
    folders: &[ConnectionFolder],
    connections: impl IntoIterator<Item = (ConnectionId, Option<FolderId>)>,
) -> HashMap<FolderId, Vec<ConnectionId>> {
    let parents: HashMap<FolderId, Option<FolderId>> = folders
        .iter()
        .map(|folder| (folder.id, folder.parent))
        .collect();
    let mut members: HashMap<FolderId, Vec<ConnectionId>> = HashMap::new();
    for (id, folder) in connections {
        let mut seen = HashSet::new();
        let mut at = folder.filter(|folder| parents.contains_key(folder));
        while let Some(folder) = at {
            if !seen.insert(folder) {
                break;
            }
            members.entry(folder).or_default().push(id);
            at = parents.get(&folder).copied().flatten();
        }
    }
    members
}

/// The rows of the tree, and the reads its open nodes wait for. Folders and connections as
/// [`Places`] orders them; No Connection comes last, while it has queries.
pub fn rows(
    sources: &[Source],
    folders: &[ConnectionFolder],
    draft: Option<&Draft>,
    open: &HashSet<NodeKey>,
    queries: &Queries,
    order: TableOrder,
) -> (Vec<Row>, Vec<(ConnectionId, Want)>) {
    let places = Places::new(sources, folders);
    let mut rows = Vec::new();
    let mut wants = Vec::new();
    let shown = Shown {
        open,
        queries,
        order,
    };
    place_rows(&places, None, 0, draft, &shown, &mut rows, &mut wants);
    if queries.shown && !queries.of(None).is_empty() {
        let key = NodeKey::NoConnection;
        let is_open = open.contains(&key);
        rows.push(no_connection_row(is_open));
        if is_open {
            query_rows(None, 1, open, queries, &mut rows);
        }
    }
    (rows, wants)
}

/// What the tree shows besides the connections: the nodes open, the saved queries, the order of
/// tables.
struct Shown<'a> {
    open: &'a HashSet<NodeKey>,
    queries: &'a Queries,
    order: TableOrder,
}

fn place_rows(
    places: &Places,
    parent: Option<FolderId>,
    depth: usize,
    draft: Option<&Draft>,
    shown: &Shown,
    rows: &mut Vec<Row>,
    wants: &mut Vec<(ConnectionId, Want)>,
) {
    let open = shown.open;
    let mut draft_here = draft.filter(|draft| draft.parent == parent);
    for folder in places.folders(parent) {
        if let Some(draft) =
            draft_here.take_if(|draft| draft.name.to_lowercase() < folder.name.to_lowercase())
        {
            rows.push(draft_row(draft, depth));
        }
        let key = NodeKey::Folder(folder.id);
        let is_open = open.contains(&key);
        let count = places.counts.get(&folder.id).copied().unwrap_or_default();
        rows.push(folder_row(folder, depth, Note::Count(count), is_open, None));
        if is_open {
            let start = rows.len();
            place_rows(
                places,
                Some(folder.id),
                depth + 1,
                draft,
                shown,
                rows,
                wants,
            );
            if rows.len() == start {
                rows.push(no_connections_row(folder.id, depth + 1));
            }
        }
    }
    if let Some(draft) = draft_here {
        rows.push(draft_row(draft, depth));
    }
    for source in places.connections(parent) {
        let start = rows.len();
        connection_rows(source, shown, rows, wants);
        deeper(&mut rows[start..], depth);
    }
}

fn deeper(rows: &mut [Row], by: usize) {
    for row in rows {
        row.depth += by;
    }
}

fn folder_row(
    folder: &ConnectionFolder,
    depth: usize,
    note: Note,
    open: bool,
    matched: Option<Range<usize>>,
) -> Row {
    Row {
        key: NodeKey::Folder(folder.id),
        depth,
        line: Line::Node {
            icon: if open { Icon::FolderOpen } else { Icon::Folder },
            name: folder.name.as_str().into(),
            matched,
            note,
            open: Some(open),
            failed: false,
            dim: false,
            tip: None,
        },
    }
}

fn draft_row(draft: &Draft, depth: usize) -> Row {
    Row {
        key: NodeKey::NewFolder(draft.parent),
        depth,
        line: Line::Node {
            icon: Icon::Folder,
            name: draft.name.into(),
            matched: None,
            note: Note::None,
            open: Some(false),
            failed: false,
            dim: false,
            tip: None,
        },
    }
}

fn no_connections_row(folder: FolderId, depth: usize) -> Row {
    Row {
        key: NodeKey::Folder(folder),
        depth,
        line: Line::NoConnections,
    }
}

fn no_connection_row(open: bool) -> Row {
    Row {
        key: NodeKey::NoConnection,
        depth: 0,
        line: Line::Node {
            icon: if open { Icon::FolderOpen } else { Icon::Folder },
            name: t!("tree.no_connection").as_ref().into(),
            matched: None,
            note: Note::None,
            open: Some(open),
            failed: false,
            dim: false,
            tip: None,
        },
    }
}

/// The Queries branch, the first under a connection and shown before it connects, and its queries
/// when open.
fn query_rows(
    group: Option<ConnectionId>,
    depth: usize,
    open: &HashSet<NodeKey>,
    queries: &Queries,
    rows: &mut Vec<Row>,
) {
    let key = NodeKey::Queries(group);
    let is_open = open.contains(&key);
    let items = queries.of(group);
    rows.push(queries_row(group, depth, items.len(), is_open));
    if !is_open {
        return;
    }
    if let Some(problem) = &queries.problem {
        rows.push(Row {
            key,
            depth: depth + 1,
            line: Line::Message(problem.clone()),
        });
    } else if items.is_empty() {
        rows.push(Row {
            key,
            depth: depth + 1,
            line: Line::NoQueries,
        });
    }
    for item in items {
        rows.push(query_row(group, depth + 1, item, None));
    }
}

fn queries_row(group: Option<ConnectionId>, depth: usize, count: usize, open: bool) -> Row {
    Row {
        key: NodeKey::Queries(group),
        depth,
        line: Line::Node {
            icon: if open { Icon::FolderOpen } else { Icon::Folder },
            name: t!("tree.queries").as_ref().into(),
            matched: None,
            note: if count > 0 {
                Note::Count(count)
            } else {
                Note::None
            },
            open: Some(open),
            failed: false,
            dim: false,
            tip: None,
        },
    }
}

fn query_row(
    group: Option<ConnectionId>,
    depth: usize,
    item: &QueryItem,
    matched: Option<Range<usize>>,
) -> Row {
    Row {
        key: NodeKey::Query(group, item.id),
        depth,
        line: Line::Node {
            icon: Icon::Query,
            name: item.name.clone(),
            matched,
            note: Note::Detail(item.when.clone()),
            open: None,
            failed: false,
            dim: false,
            tip: Some(item.tip.clone()),
        },
    }
}

fn connection_rows(
    source: &Source,
    shown: &Shown,
    rows: &mut Vec<Row>,
    wants: &mut Vec<(ConnectionId, Want)>,
) {
    let (open, queries) = (shown.open, shown.queries);
    match source.db.reads() {
        Reads::Statements => {}
        Reads::Points => return collections::connection_rows(source, open, rows, wants),
        Reads::Documents => return documents::connection_rows(source, open, rows, wants),
    }
    let id = source.id;
    let key = NodeKey::Connection(id);
    let is_open = open.contains(&key);
    let namespaces = match source.catalog {
        Some(catalog) => state(catalog.namespaces(), source.errors.get(&key), source),
        None => state(Load::NotLoaded, source.errors.get(&key), source),
    };
    let failed = matches!(source.phase, Phase::Failed(_)) || matches!(namespaces, State::Failed(_));
    rows.push(Row {
        key: key.clone(),
        depth: 0,
        line: Line::Node {
            icon: Icon::Connection,
            name: source.name.into(),
            matched: None,
            note: Note::Detail(source.kind.into()),
            open: Some(is_open),
            failed,
            dim: false,
            tip: None,
        },
    });
    if !is_open {
        return;
    }
    if queries.shown {
        query_rows(Some(id), 1, open, queries, rows);
    }
    if let Phase::Failed(text) = source.phase {
        rows.push(error_row(&key, 0, text.clone(), true));
        return;
    }
    let connecting = *source.phase == Phase::Connecting;
    if connecting {
        rows.push(wait_row(&key, 1, Wait::Connecting));
    }
    match namespaces {
        State::Waiting => {
            if !connecting {
                rows.push(wait_row(&key, 1, Wait::Loading));
            }
            wants.push((id, Want::Namespaces));
        }
        State::Failed(text) => rows.push(error_row(&key, 0, text, false)),
        State::Ready(namespaces) => {
            for namespace in namespaces.iter() {
                namespace_rows(source, namespace, shown, rows, wants);
            }
        }
    }
}

fn namespace_rows(
    source: &Source,
    namespace: &Namespace,
    shown: &Shown,
    rows: &mut Vec<Row>,
    wants: &mut Vec<(ConnectionId, Want)>,
) {
    let open = shown.open;
    let id = source.id;
    let ns: Arc<str> = namespace.name.as_str().into();
    let key = NodeKey::Namespace(id, ns.clone());
    let is_open = open.contains(&key);
    rows.push(Row {
        key: key.clone(),
        depth: 1,
        line: Line::Node {
            icon: Icon::Namespace,
            name: ns.clone(),
            matched: None,
            note: if namespace.is_default {
                Note::Default
            } else {
                Note::None
            },
            open: Some(is_open),
            failed: false,
            dim: false,
            tip: None,
        },
    });
    if !is_open {
        return;
    }
    let relations = match source.catalog {
        Some(catalog) => state(catalog.relations(&ns), source.errors.get(&key), source),
        None => State::Waiting,
    };
    // Until the names are read, the Tables group stands alone, holding the wait or the error.
    let tables = NodeKey::Group(id, ns.clone(), Group::Tables);
    let lone_tables = |failed: bool, rows: &mut Vec<Row>| {
        let is_open = open.contains(&tables);
        rows.push(group_row(&tables, 2, Group::Tables, None, is_open, failed));
        is_open
    };
    match relations {
        State::Waiting => {
            if lone_tables(false, rows) {
                rows.push(wait_row(&tables, 3, Wait::Loading));
            }
            wants.push((id, Want::Relations(ns)));
        }
        State::Failed(text) => {
            lone_tables(true, rows);
            rows.push(error_row(&key, 2, text, false));
        }
        State::Ready(relations) if relations.is_empty() => rows.push(Row {
            key,
            depth: 2,
            line: Line::Empty,
        }),
        State::Ready(relations) => {
            let sizes = sizes_of(source, &ns, wants);
            let size = |relation: &Relation| sizes.as_ref()?.get(&relation.name).copied();
            for group in [Group::Tables, Group::Views] {
                let mut members: Vec<&Relation> = relations
                    .iter()
                    .filter(|relation| Group::of(relation.kind) == group)
                    .collect();
                if members.is_empty() {
                    continue;
                }
                if group == Group::Tables && shown.order == TableOrder::Size {
                    by_size(&mut members, size);
                }
                let group_key = NodeKey::Group(id, ns.clone(), group);
                let is_open = open.contains(&group_key);
                rows.push(group_row(
                    &group_key,
                    2,
                    group,
                    Some(members.len()),
                    is_open,
                    false,
                ));
                if is_open {
                    for relation in members {
                        let size = size(relation);
                        relation_rows(source, &ns, relation, size, open, rows, wants);
                    }
                }
            }
        }
    }
}

fn relation_rows(
    source: &Source,
    ns: &Arc<str>,
    relation: &Relation,
    size: Option<TableSize>,
    open: &HashSet<NodeKey>,
    rows: &mut Vec<Row>,
    wants: &mut Vec<(ConnectionId, Want)>,
) {
    let id = source.id;
    let rel: Arc<str> = relation.name.as_str().into();
    let key = NodeKey::Relation(id, ns.clone(), rel.clone());
    let is_open = open.contains(&key);
    let details = match source.catalog {
        Some(catalog) if is_open => {
            state(catalog.details(ns, &rel), source.errors.get(&key), source)
        }
        _ => State::Waiting,
    };
    rows.push(Row {
        key: key.clone(),
        depth: 3,
        line: Line::Node {
            icon: relation_icon(relation.kind),
            name: rel.clone(),
            matched: None,
            note: size.map_or(Note::None, size_note),
            open: Some(is_open),
            failed: matches!(details, State::Failed(_)),
            dim: false,
            tip: None,
        },
    });
    if !is_open {
        return;
    }
    let details = match details {
        State::Waiting => {
            rows.push(wait_row(&key, 4, Wait::Loading));
            wants.push((id, Want::Details(ns.clone(), rel.clone())));
            None
        }
        State::Failed(text) => {
            rows.push(error_row(&key, 3, text, false));
            return;
        }
        State::Ready(details) => Some(details),
    };
    // A view shows what its details hold, as they were before keys and triggers were read: no
    // References, no Triggers.
    let more =
        (Group::of(relation.kind) == Group::Tables).then(|| More::read(source, ns, &rel, wants));
    if let Some(details) = details {
        let table = Table {
            id,
            ns,
            rel: &rel,
            product: source.kind,
            open,
        };
        table_rows(&table, &details, more.as_ref(), rows);
    }
}

/// The table whose parts are being drawn.
struct Table<'a> {
    id: ConnectionId,
    ns: &'a Arc<str>,
    rel: &'a Arc<str>,
    /// "MySQL", "MariaDB": who keeps the triggers from the account.
    product: &'a str,
    open: &'a HashSet<NodeKey>,
}

impl Table<'_> {
    fn part(&self, part: Part) -> NodeKey {
        NodeKey::Part(self.id, self.ns.clone(), self.rel.clone(), part)
    }

    fn item(&self, part: Part, ix: usize) -> NodeKey {
        NodeKey::Item(self.id, self.ns.clone(), self.rel.clone(), part, ix)
    }

    /// The name of another relation as this one's rows write it: with its schema when it lives
    /// in another.
    fn other(&self, namespace: &str, relation: &str) -> String {
        if namespace == &**self.ns {
            relation.to_owned()
        } else {
            format!("{namespace}.{relation}")
        }
    }
}

/// The triggers of a table, and whether the server keeps them from the account.
struct Triggers {
    list: Arc<Vec<TriggerInfo>>,
    /// MySQL and MariaDB list a table's triggers only to accounts with `TRIGGER` on it.
    hidden: bool,
}

/// References and triggers, each read on its own, so one that waits or fails leaves the other parts
/// as they are.
struct More {
    references: State<Vec<Reference>>,
    triggers: State<Triggers>,
}

impl More {
    fn read(
        source: &Source,
        ns: &Arc<str>,
        rel: &Arc<str>,
        wants: &mut Vec<(ConnectionId, Want)>,
    ) -> Self {
        let id = source.id;
        let error = |part| {
            source
                .errors
                .get(&NodeKey::Part(id, ns.clone(), rel.clone(), part))
        };
        let mut ask = |state: &dyn Fn() -> bool, want: Want| {
            if state() {
                wants.push((id, want));
            }
        };
        let (references, triggers, properties) = match source.catalog {
            Some(catalog) => (
                catalog.references(ns, rel),
                catalog.triggers(ns, rel),
                catalog.properties(ns, rel),
            ),
            None => (Load::NotLoaded, Load::NotLoaded, Load::NotLoaded),
        };
        let references = state(references, error(Part::References), source);
        ask(
            &|| matches!(references, State::Waiting),
            Want::References(ns.clone(), rel.clone()),
        );
        let triggers = state(triggers, error(Part::Triggers), source);
        ask(
            &|| matches!(triggers, State::Waiting),
            Want::Triggers(ns.clone(), rel.clone()),
        );
        let limited = source
            .db
            .sql()
            .is_some_and(|kind| kind.capabilities().triggers_need_privilege);
        let limits = limited.then(|| state(properties, error(Part::Triggers), source));
        ask(
            &|| matches!(limits, Some(State::Waiting)),
            Want::Properties(ns.clone(), rel.clone()),
        );
        let triggers = triggers_state(triggers, limits);
        Self {
            references,
            triggers,
        }
    }
}

/// The triggers with what the server keeps from the account, which MySQL and MariaDB read
/// beside them (`limits`); elsewhere `None`. Waiting or failed while either is.
fn triggers_state(
    triggers: State<Vec<TriggerInfo>>,
    limits: Option<State<RelationProperties>>,
) -> State<Triggers> {
    match (triggers, limits) {
        (State::Failed(text), _) | (_, Some(State::Failed(text))) => State::Failed(text),
        (State::Waiting, _) | (_, Some(State::Waiting)) => State::Waiting,
        (State::Ready(list), limits) => State::Ready(Arc::new(Triggers {
            list,
            hidden: matches!(limits, Some(State::Ready(properties))
                if properties.limits.contains(&MetadataLimit::TriggersNeedPrivilege)),
        })),
    }
}

/// The six parts under an open table, in their fixed order. A part with nothing in it is left out,
/// but Columns.
fn table_rows(table: &Table, details: &RelationDetails, more: Option<&More>, rows: &mut Vec<Row>) {
    for part in Part::ALL {
        let key = table.part(part);
        let is_open = table.open.contains(&key);
        let items: Vec<(usize, Line)> = match part {
            Part::Columns => {
                // PostgreSQL allows a table with no columns: it still shows Columns 0.
                let count = details.columns.len();
                rows.push(part_row(key, part, Note::Count(count), is_open, false));
                if is_open {
                    let primary = primary_columns(details);
                    for column in &details.columns {
                        rows.push(column_row(
                            table.id, table.ns, table.rel, column, &primary, None,
                        ));
                    }
                }
                continue;
            }
            Part::Constraints => details
                .keys
                .iter()
                .enumerate()
                .filter(|(_, key)| !matches!(key.kind, KeyKind::Foreign { .. }))
                .map(|(ix, key)| (ix, constraint_line(key)))
                .collect(),
            Part::ForeignKeys => details
                .keys
                .iter()
                .enumerate()
                .filter(|(_, key)| matches!(key.kind, KeyKind::Foreign { .. }))
                .map(|(ix, key)| (ix, foreign_key_line(table, key)))
                .collect(),
            Part::Indexes => details
                .indexes
                .iter()
                .enumerate()
                .map(|(ix, index)| (ix, index_line(index)))
                .collect(),
            Part::References => {
                let Some(more) = more else { continue };
                let Some(references) = read_part(table, part, &more.references, rows) else {
                    continue;
                };
                references
                    .iter()
                    .enumerate()
                    .map(|(ix, reference)| (ix, reference_line(table, reference)))
                    .collect()
            }
            Part::Triggers => {
                let Some(more) = more else { continue };
                let Some(triggers) = read_part(table, part, &more.triggers, rows) else {
                    continue;
                };
                if triggers.list.is_empty() && triggers.hidden {
                    rows.push(part_row(key.clone(), part, Note::Locked, is_open, false));
                    if is_open {
                        let text = t!(
                            "tree.triggers_hidden",
                            product = table.product,
                            relation = table.rel
                        );
                        rows.push(Row {
                            key,
                            depth: 4,
                            line: Line::Message(text.as_ref().into()),
                        });
                    }
                    continue;
                }
                triggers
                    .list
                    .iter()
                    .enumerate()
                    .map(|(ix, trigger)| (ix, trigger_line(trigger)))
                    .collect()
            }
        };
        if items.is_empty() {
            continue;
        }
        rows.push(part_row(
            key,
            part,
            Note::Count(items.len()),
            is_open,
            false,
        ));
        if is_open {
            rows.extend(items.into_iter().map(|(ix, line)| Row {
                key: table.item(part, ix),
                depth: 5,
                line,
            }));
        }
    }
}

/// A part read on its own: what it holds once read. Until then, the rows it shows while read
/// (only when open, so a part that turns out empty does not show and go) or after it failed.
fn read_part<'a, T>(
    table: &Table,
    part: Part,
    state: &'a State<T>,
    rows: &mut Vec<Row>,
) -> Option<&'a Arc<T>> {
    let key = table.part(part);
    let is_open = table.open.contains(&key);
    match state {
        State::Ready(value) => return Some(value),
        State::Waiting if is_open => {
            rows.push(part_row(key.clone(), part, Note::Waiting, true, false));
            rows.push(wait_row(&key, 5, Wait::Part));
        }
        State::Waiting => {}
        State::Failed(text) => {
            rows.push(part_row(key.clone(), part, Note::None, is_open, true));
            if is_open {
                let text = match part {
                    Part::Triggers => {
                        t!("tree.triggers_failed", relation = table.rel, reason = text)
                    }
                    _ => t!(
                        "tree.references_failed",
                        relation = table.rel,
                        reason = text
                    ),
                };
                rows.push(error_row(&key, 4, text.as_ref().into(), false));
            }
        }
    }
    None
}

fn part_row(key: NodeKey, part: Part, note: Note, open: bool, failed: bool) -> Row {
    Row {
        key,
        depth: 4,
        line: Line::Node {
            icon: if open { Icon::FolderOpen } else { Icon::Folder },
            name: match part {
                Part::Columns => t!("tree.columns"),
                Part::Constraints => t!("tree.constraints"),
                Part::ForeignKeys => t!("tree.foreign_keys"),
                Part::References => t!("tree.references"),
                Part::Indexes => t!("tree.indexes"),
                Part::Triggers => t!("tree.triggers"),
            }
            .as_ref()
            .into(),
            matched: None,
            note,
            open: Some(open),
            failed,
            dim: false,
            tip: None,
        },
    }
}

fn column_row(
    id: ConnectionId,
    ns: &Arc<str>,
    rel: &Arc<str>,
    column: &ColumnInfo,
    primary: &HashSet<&str>,
    matched: Option<Range<usize>>,
) -> Row {
    let icon = if primary.contains(column.name.as_str()) {
        Icon::KeyColumn
    } else {
        Icon::Column
    };
    let name: Arc<str> = column.name.as_str().into();
    Row {
        key: NodeKey::Column(id, ns.clone(), rel.clone(), name.clone()),
        depth: 5,
        line: Line::Node {
            icon,
            name,
            matched,
            note: Note::Detail(column.type_name.as_str().into()),
            open: None,
            failed: false,
            dim: false,
            tip: None,
        },
    }
}

fn primary_columns(details: &RelationDetails) -> HashSet<&str> {
    details
        .keys
        .iter()
        .filter(|key| key.kind == KeyKind::Primary)
        .flat_map(|key| key.columns.iter().map(String::as_str))
        .collect()
}

/// A row under a part: the name, the main of what it is on the right, all of it in the tooltip.
fn leaf(icon: Icon, name: Arc<str>, note: String, tip: String) -> Line {
    Line::Node {
        icon,
        name,
        matched: None,
        note: if note.is_empty() {
            Note::None
        } else {
            Note::Detail(note.into())
        },
        open: None,
        failed: false,
        dim: false,
        tip: Some(tip.into()),
    }
}

/// `name: ` before the rest of a tooltip, when the database keeps a name.
fn named(name: Option<&str>, rest: String) -> String {
    match name {
        Some(name) => format!("{name}: {rest}"),
        None => rest,
    }
}

/// SQLite keeps no name for a constraint written without `CONSTRAINT`: its columns stand in,
/// or the expression of a check.
pub fn key_name(key: &KeyInfo) -> Arc<str> {
    if let Some(name) = &key.name {
        return name.as_str().into();
    }
    if !key.columns.is_empty() {
        return format!("({})", key.columns.join(", ")).into();
    }
    match &key.kind {
        KeyKind::Check { expression, .. } if !expression.is_empty() => expression.as_str().into(),
        _ => t!("tree.unnamed").as_ref().into(),
    }
}

/// `primary · id`, `unique · customer_id, placed_at`, `check`, `check · not validated`.
fn constraint_line(key: &KeyInfo) -> Line {
    let columns = key.columns.join(", ");
    let (icon, note, tip) = match &key.kind {
        KeyKind::Primary => (
            Icon::Key,
            t!("tree.primary", columns = columns).into_owned(),
            format!("primary key ({columns})"),
        ),
        KeyKind::Unique => (
            Icon::Key,
            t!("tree.unique", columns = columns).into_owned(),
            format!("unique ({columns})"),
        ),
        KeyKind::Check {
            expression,
            enforced,
            validated,
        } => {
            let mut note = t!("tree.check").into_owned();
            let mut tip = if expression.is_empty() {
                "check".to_owned()
            } else {
                format!("check ({expression})")
            };
            if *enforced == Some(false) {
                tip = format!("{tip} · {}", t!("tree.not_enforced"));
            }
            if *validated == Some(false) {
                note = format!("{note} · {}", t!("tree.not_validated"));
                tip = format!("{tip} · {}", t!("tree.not_validated"));
            }
            (Icon::Check, note, tip)
        }
        KeyKind::Foreign { .. } => unreachable!("foreign keys have a part of their own"),
    };
    leaf(icon, key_name(key), note, named(key.name.as_deref(), tip))
}

/// `→ customers`; the tooltip has both ends and the rules:
/// `orders_customer_id_fkey: customer_id → customers (id) · on delete restrict`.
fn foreign_key_line(table: &Table, key: &KeyInfo) -> Line {
    let KeyKind::Foreign {
        namespace,
        relation,
        columns,
        on_delete,
        on_update,
        deferrable,
        enforced,
        validated,
    } = &key.kind
    else {
        unreachable!("only foreign keys are in Foreign Keys");
    };
    let target = table.other(namespace, relation);
    let mut note = t!("tree.points_to", relation = target).into_owned();
    if *validated == Some(false) {
        note = format!("{note} · {}", t!("tree.not_validated"));
    }
    let mut tip = format!(
        "{} → {target} ({})",
        key.columns.join(", "),
        columns.join(", ")
    );
    tip.push_str(&rules(*on_delete, *on_update));
    match deferrable {
        Some(qd_core::Deferrable::InitiallyImmediate) => tip.push_str(" · deferrable"),
        Some(qd_core::Deferrable::InitiallyDeferred) => {
            tip.push_str(" · deferrable initially deferred");
        }
        None => {}
    }
    if *enforced == Some(false) {
        tip = format!("{tip} · {}", t!("tree.not_enforced"));
    }
    if *validated == Some(false) {
        tip = format!("{tip} · {}", t!("tree.not_validated"));
    }
    leaf(
        Icon::ForeignKey,
        key_name(key),
        note,
        named(key.name.as_deref(), tip),
    )
}

/// ` · on delete cascade · on update set null`, leaving out `no action`, which every database
/// takes when the key does not say.
fn rules(on_delete: Option<FkAction>, on_update: Option<FkAction>) -> String {
    let mut text = String::new();
    for (when, action) in [("on delete", on_delete), ("on update", on_update)] {
        let word = match action {
            None | Some(FkAction::NoAction) => continue,
            Some(FkAction::Restrict) => "restrict",
            Some(FkAction::Cascade) => "cascade",
            Some(FkAction::SetNull) => "set null",
            Some(FkAction::SetDefault) => "set default",
        };
        text.push_str(&format!(" · {when} {word}"));
    }
    text
}

/// The table that points here, and its columns: `order_items` `order_id`.
fn reference_line(table: &Table, reference: &Reference) -> Line {
    let from = table.other(&reference.namespace, &reference.relation);
    let columns = reference.columns.join(", ");
    let tip = format!(
        "{from} ({columns}) → {} ({}){}",
        table.rel,
        reference.referenced.join(", "),
        rules(reference.on_delete, reference.on_update)
    );
    leaf(
        Icon::Reference,
        from.into(),
        columns,
        named(reference.name.as_deref(), tip),
    )
}

/// `btree · status`, `unique · btree · customer_id, placed_at`; the tooltip adds the `include`
/// columns, the `where` of a partial index and whether the server uses it.
fn index_line(index: &IndexInfo) -> Line {
    let columns: Vec<String> = index
        .columns
        .iter()
        .enumerate()
        .map(|(ix, column)| {
            if index.descending.get(ix) == Some(&true) {
                format!("{column} desc")
            } else {
                column.clone()
            }
        })
        .collect();
    let columns = columns.join(", ");
    let kind = if index.primary {
        Some("primary")
    } else if index.unique {
        Some("unique")
    } else {
        None
    };
    let method = index.method.as_deref().map(str::to_lowercase);
    let note: Vec<&str> = kind
        .into_iter()
        .chain(method.as_deref())
        .chain([columns.as_str()])
        .collect();
    let mut tip = kind
        .into_iter()
        .chain(method.as_deref())
        .collect::<Vec<_>>()
        .join(" ");
    if !tip.is_empty() {
        tip.push(' ');
    }
    tip.push_str(&format!("({columns})"));
    if !index.include.is_empty() {
        tip.push_str(&format!(" include ({})", index.include.join(", ")));
    }
    if let Some(predicate) = &index.predicate {
        tip.push_str(&format!(" where {predicate}"));
    }
    if !index.usable {
        tip = format!("{tip} · {}", t!("tree.unusable"));
    }
    leaf(
        Icon::Index,
        index.name.as_str().into(),
        note.join(" · "),
        named(Some(&index.name), tip),
    )
}

/// `before update`, `after insert, update, delete`; a disabled trigger is dim and says so.
fn trigger_line(trigger: &TriggerInfo) -> Line {
    let timing = match trigger.timing {
        TriggerTiming::Before => "before",
        TriggerTiming::After => "after",
        TriggerTiming::InsteadOf => "instead of",
    };
    let events: Vec<&str> = trigger
        .events
        .iter()
        .map(|event| match event {
            TriggerEvent::Insert => "insert",
            TriggerEvent::Update => "update",
            TriggerEvent::Delete => "delete",
            TriggerEvent::Truncate => "truncate",
        })
        .collect();
    let mut note = format!("{timing} {}", events.join(", "));
    let mut tip = format!(
        "{note}, {}",
        if trigger.row_level {
            "for each row"
        } else {
            "for each statement"
        }
    );
    if let Some(function) = &trigger.function {
        tip.push_str(&format!(" · {function}()"));
    }
    if !trigger.enabled {
        let disabled = t!("tree.disabled");
        note = format!("{note} · {disabled}");
        tip = format!("{tip} · {disabled}");
    }
    let mut line = leaf(
        Icon::Trigger,
        trigger.name.as_str().into(),
        note,
        named(Some(&trigger.name), tip),
    );
    if let Line::Node { dim, .. } = &mut line {
        *dim = !trigger.enabled;
    }
    line
}

/// The sizes of the tables of `ns`, asked for once its names are read. A read that fails leaves the
/// rows without a number and shows no error.
fn sizes_of(
    source: &Source,
    ns: &Arc<str>,
    wants: &mut Vec<(ConnectionId, Want)>,
) -> Option<Arc<BTreeMap<String, TableSize>>> {
    let load = source.catalog?.sizes(ns);
    let want = Want::Sizes(ns.clone());
    match load {
        Load::Loaded(sizes) => Some(sizes),
        Load::NotLoaded if !source.errors.contains_key(&want.owner(source.id)) => {
            wants.push((source.id, want));
            None
        }
        Load::NotLoaded | Load::Loading | Load::Failed(_) => None,
    }
}

/// Largest first, those without a size last. The sort is stable, so tables of one size, and those
/// without one, keep the order the server gave them: by name.
fn by_size(tables: &mut [&Relation], size: impl Fn(&Relation) -> Option<TableSize>) {
    tables.sort_by_key(|relation| match size(relation) {
        Some(size) => (false, Reverse(size.total_bytes)),
        None => (true, Reverse(0)),
    });
}

/// `2.4 GB`, and `2.4 GB in all: 1.9 GB data, 512 MB indexes` in its tooltip, as Properties writes
/// them.
pub fn size_note(size: TableSize) -> Note {
    let [total, data, indexes] =
        [size.total_bytes, size.data_bytes, size.index_bytes].map(crate::table_parts::size);
    Note::Size {
        tip: t!(
            "properties.size_split",
            total = total,
            data = data,
            indexes = indexes
        )
        .as_ref()
        .into(),
        text: total.into(),
    }
}

fn relation_icon(kind: RelationKind) -> Icon {
    match Group::of(kind) {
        Group::Tables => Icon::Table,
        Group::Views => Icon::View,
    }
}

fn group_row(
    key: &NodeKey,
    depth: usize,
    group: Group,
    count: Option<usize>,
    open: bool,
    failed: bool,
) -> Row {
    Row {
        key: key.clone(),
        depth,
        line: Line::Node {
            icon: if open { Icon::FolderOpen } else { Icon::Folder },
            name: match group {
                Group::Tables => t!("tree.tables"),
                Group::Views => t!("tree.views"),
            }
            .as_ref()
            .into(),
            matched: None,
            note: count.map_or(Note::None, Note::Count),
            open: Some(open),
            failed,
            dim: false,
            tip: None,
        },
    }
}

fn wait_row(key: &NodeKey, depth: usize, wait: Wait) -> Row {
    Row {
        key: key.clone(),
        depth,
        line: Line::Wait(wait),
    }
}

fn error_row(key: &NodeKey, depth: usize, text: Arc<str>, edit: bool) -> Row {
    Row {
        key: key.clone(),
        depth,
        line: Line::Error { text, edit },
    }
}

/// The queries of `group` whose names match, under their Queries branch, open.
fn matched_queries(
    group: Option<ConnectionId>,
    depth: usize,
    queries: &Queries,
    pattern: &str,
) -> Vec<Row> {
    let items = queries.of(group);
    let found: Vec<Row> = items
        .iter()
        .filter_map(|item| {
            let range = find(&item.name, pattern)?;
            Some(query_row(group, depth + 1, item, Some(range)))
        })
        .collect();
    if found.is_empty() {
        return found;
    }
    let mut rows = vec![queries_row(group, depth, items.len(), true)];
    rows.extend(found);
    rows
}

/// What the filter cannot search yet: schemas whose tables are not read, and databases whose
/// collections are not.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NotLoaded {
    pub schemas: usize,
    pub databases: usize,
    /// No open connection has schemas.
    pub only_databases: bool,
}

impl NotLoaded {
    /// The line under the filter.
    pub fn text(self) -> String {
        match (self.schemas, self.databases) {
            (0, 0) if self.only_databases => t!("tree.searching_databases"),
            (0, 0) => t!("tree.searching_loaded"),
            (1, 0) => t!("tree.searching_loaded_one"),
            (count, 0) => t!("tree.searching_loaded_some", count = count),
            (0, 1) => t!("tree.searching_databases_one"),
            (0, count) => t!("tree.searching_databases_some", count = count),
            (schemas, databases) => {
                t!("tree.searching_both_some", count = schemas + databases)
            }
        }
        .into_owned()
    }
}

/// The rows that match `pattern` in what is loaded, with their parents, and how many schemas are
/// not loaded yet. Columns count only where the table was opened. Query names match on every
/// connection, connected or not. Connection and folder names match in closed folders too: the
/// folders above a match show, open and without a count, only to say where it is; a folder whose
/// name matches shows with what is directly inside it, its folders open as the user left them.
pub fn filtered(
    sources: &[Source],
    folders: &[ConnectionFolder],
    pattern: &str,
    queries: &Queries,
    open: &HashSet<NodeKey>,
) -> (Vec<Row>, NotLoaded) {
    let mut not_loaded = NotLoaded {
        only_databases: sources.iter().any(|source| {
            source
                .databases
                .is_some_and(|read| read.names.loaded().is_some())
        }) && sources.iter().all(|source| source.catalog.is_none()),
        ..NotLoaded::default()
    };
    let blocks: HashMap<ConnectionId, Vec<Row>> = sources
        .iter()
        .filter_map(|source| {
            let block = connection_matches(source, pattern, queries, &mut not_loaded);
            (!block.is_empty()).then_some((source.id, block))
        })
        .collect();
    let places = Places::new(sources, folders);
    let mut rows = Vec::new();
    filtered_place(&places, None, 0, pattern, &blocks, open, &mut rows);
    let lost = matched_queries(None, 1, queries, pattern);
    if !lost.is_empty() {
        rows.push(no_connection_row(true));
        rows.extend(lost);
    }
    (rows, not_loaded)
}

fn filtered_place(
    places: &Places,
    parent: Option<FolderId>,
    depth: usize,
    pattern: &str,
    blocks: &HashMap<ConnectionId, Vec<Row>>,
    open: &HashSet<NodeKey>,
    rows: &mut Vec<Row>,
) {
    for folder in places.folders(parent) {
        if let Some(range) = find(&folder.name, pattern) {
            rows.push(folder_row(folder, depth, Note::None, true, Some(range)));
            let start = rows.len();
            folder_content(places, folder.id, depth + 1, pattern, blocks, open, rows);
            if rows.len() == start {
                rows.push(no_connections_row(folder.id, depth + 1));
            }
        } else {
            let mut inside = Vec::new();
            filtered_place(
                places,
                Some(folder.id),
                depth + 1,
                pattern,
                blocks,
                open,
                &mut inside,
            );
            if !inside.is_empty() {
                rows.push(folder_row(folder, depth, Note::None, true, None));
                rows.extend(inside);
            }
        }
    }
    for source in places.connections(parent) {
        if let Some(block) = blocks.get(&source.id) {
            let start = rows.len();
            rows.extend(block.iter().cloned());
            deeper(&mut rows[start..], depth);
        }
    }
}

/// What a folder whose name matches shows: its folders as the tree shows them, and its
/// connections, closed unless something under them matches.
fn folder_content(
    places: &Places,
    folder: FolderId,
    depth: usize,
    pattern: &str,
    blocks: &HashMap<ConnectionId, Vec<Row>>,
    open: &HashSet<NodeKey>,
    rows: &mut Vec<Row>,
) {
    for child in places.folders(Some(folder)) {
        let is_open = open.contains(&NodeKey::Folder(child.id));
        let count = places.counts.get(&child.id).copied().unwrap_or_default();
        let matched = find(&child.name, pattern);
        rows.push(folder_row(
            child,
            depth,
            Note::Count(count),
            is_open,
            matched,
        ));
        if is_open {
            let start = rows.len();
            folder_content(places, child.id, depth + 1, pattern, blocks, open, rows);
            if rows.len() == start {
                rows.push(no_connections_row(child.id, depth + 1));
            }
        }
    }
    for source in places.connections(Some(folder)) {
        let start = rows.len();
        match blocks.get(&source.id) {
            Some(block) => rows.extend(block.iter().cloned()),
            None => rows.push(plain_connection_row(source, None, false)),
        }
        deeper(&mut rows[start..], depth);
    }
}

fn plain_connection_row(source: &Source, matched: Option<Range<usize>>, open: bool) -> Row {
    Row {
        key: NodeKey::Connection(source.id),
        depth: 0,
        line: Line::Node {
            icon: Icon::Connection,
            name: source.name.into(),
            matched,
            note: Note::Detail(source.kind.into()),
            open: Some(open),
            failed: false,
            dim: false,
            tip: None,
        },
    }
}

/// The rows of one connection that match, at depth 0 under its own row: its name, its
/// queries' names and what is loaded. Empty when nothing matches.
fn connection_matches(
    source: &Source,
    pattern: &str,
    queries: &Queries,
    not_loaded: &mut NotLoaded,
) -> Vec<Row> {
    let mut rows = Vec::new();
    {
        let id = source.id;
        let mut connection = matched_queries(Some(id), 1, queries, pattern);
        connection.extend(collections::matched(source, pattern));
        let (databases, unread) = documents::matched(source, pattern);
        connection.extend(databases);
        not_loaded.databases += unread;
        let loaded = source
            .catalog
            .and_then(|catalog| match catalog.namespaces() {
                Load::Loaded(namespaces) => Some((catalog, namespaces)),
                _ => None,
            });
        for (catalog, namespace) in loaded
            .iter()
            .flat_map(|(catalog, all)| all.iter().map(move |namespace| (*catalog, namespace)))
        {
            let ns: Arc<str> = namespace.name.as_str().into();
            let Load::Loaded(relations) = catalog.relations(&ns) else {
                not_loaded.schemas += 1;
                continue;
            };
            let sizes = catalog.sizes(&ns);
            let mut schema = Vec::new();
            for group in [Group::Tables, Group::Views] {
                let mut members = Vec::new();
                for relation in relations.iter().filter(|r| Group::of(r.kind) == group) {
                    let rel: Arc<str> = relation.name.as_str().into();
                    let found = find(&rel, pattern);
                    let mut columns = Vec::new();
                    if let Load::Loaded(details) = catalog.details(&ns, &rel) {
                        let primary = primary_columns(&details);
                        for column in &details.columns {
                            if let Some(range) = find(&column.name, pattern) {
                                columns.push(column_row(
                                    id,
                                    &ns,
                                    &rel,
                                    column,
                                    &primary,
                                    Some(range),
                                ));
                            }
                        }
                    }
                    if found.is_none() && columns.is_empty() {
                        continue;
                    }
                    let size = sizes.loaded().and_then(|sizes| sizes.get(&*rel)).copied();
                    members.push(Row {
                        key: NodeKey::Relation(id, ns.clone(), rel.clone()),
                        depth: 3,
                        line: Line::Node {
                            icon: relation_icon(relation.kind),
                            name: rel.clone(),
                            matched: found,
                            note: size.map_or(Note::None, size_note),
                            open: Some(!columns.is_empty()),
                            failed: false,
                            dim: false,
                            tip: None,
                        },
                    });
                    if !columns.is_empty() {
                        let key = NodeKey::Part(id, ns.clone(), rel, Part::Columns);
                        members.push(part_row(key, Part::Columns, Note::None, true, false));
                        members.extend(columns);
                    }
                }
                if !members.is_empty() {
                    let key = NodeKey::Group(id, ns.clone(), group);
                    schema.push(group_row(&key, 2, group, None, true, false));
                    schema.extend(members);
                }
            }
            if !schema.is_empty() {
                connection.push(Row {
                    key: NodeKey::Namespace(id, ns.clone()),
                    depth: 1,
                    line: Line::Node {
                        icon: Icon::Namespace,
                        name: ns,
                        matched: None,
                        note: Note::None,
                        open: Some(true),
                        failed: false,
                        dim: false,
                        tip: None,
                    },
                });
                connection.extend(schema);
            }
        }
        let named = find(source.name, pattern);
        if named.is_some() || !connection.is_empty() {
            rows.push(plain_connection_row(source, named, !connection.is_empty()));
            rows.extend(connection);
        }
    }
    rows
}

/// Where `pattern` is in `name`, ignoring case, as a byte range of `name`.
pub fn find(name: &str, pattern: &str) -> Option<Range<usize>> {
    if pattern.is_empty() {
        return None;
    }
    let pattern: Vec<char> = pattern.chars().flat_map(char::to_lowercase).collect();
    'start: for (start, _) in name.char_indices() {
        let mut wanted = pattern.iter();
        for (at, c) in name[start..].char_indices() {
            for lower in c.to_lowercase() {
                if wanted.next() != Some(&lower) {
                    continue 'start;
                }
            }
            if wanted.as_slice().is_empty() {
                return Some(start..start + at + c.len_utf8());
            }
        }
        return None;
    }
    None
}

/// The name as it is written in SQL: quoted where needed, with its schema unless that is the
/// default one.
pub fn qualified(
    namespace: &str,
    relation: &str,
    namespace_is_default: bool,
    kind: DbKind,
) -> String {
    let relation = qd_sql::quote_identifier(relation, kind);
    if namespace_is_default {
        relation.into_owned()
    } else {
        format!("{}.{relation}", qd_sql::quote_identifier(namespace, kind))
    }
}

/// The error of a read, as the row under the node shows it: the server's words. `product` names a
/// MySQL or MariaDB server, which may wait for a lock held by an `ALTER TABLE`.
pub fn error_text(error: &Error, product: Option<&str>) -> String {
    match error {
        Error::Database(error) => error.message.clone(),
        Error::TimedOut { after } => {
            let text = t!("tree.timed_out", seconds = after.as_secs());
            match product {
                Some(product) => format!("{text} {}", t!("tree.lock_wait", product = product)),
                None => text.into_owned(),
            }
        }
        other => other.to_string(),
    }
}

/// The product to name when a read times out: one whose metadata waits for locks.
pub fn lock_product(kind: Database, product: &str) -> Option<&str> {
    let waits = kind
        .sql()
        .is_some_and(|kind| kind.capabilities().metadata_waits_for_locks);
    waits.then_some(product)
}

/// Counts with a comma every three digits: 1,003.
pub fn count_text(count: usize) -> String {
    let digits = count.to_string();
    let mut out = String::new();
    for (ix, c) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_ignores_case_and_returns_bytes_of_the_name() {
        assert_eq!(find("order_items", "ord"), Some(0..3));
        assert_eq!(find("v_open_orders", "ORD"), Some(7..10));
        assert_eq!(find("Říz_káva", "káva"), Some(6..11));
        assert_eq!(find("ŘÍZ", "říz"), Some(0.."ŘÍZ".len()));
        assert_eq!(find("orders", "x"), None);
        assert_eq!(find("orders", ""), None);
        assert_eq!(find("ab", "abc"), None);
    }

    #[test]
    fn counts_have_commas() {
        assert_eq!(count_text(7), "7");
        assert_eq!(count_text(1003), "1,003");
        assert_eq!(count_text(1_234_567), "1,234,567");
    }

    #[test]
    fn names_are_qualified_outside_the_default_schema() {
        assert_eq!(
            qualified("public", "orders", true, DbKind::Postgres),
            "orders"
        );
        assert_eq!(
            qualified("audit", "Order Items", false, DbKind::Postgres),
            "audit.\"Order Items\""
        );
        assert_eq!(
            qualified("shop", "order", false, DbKind::MySql),
            "shop.`order`"
        );
        assert_eq!(qualified("aux", "t", false, DbKind::Sqlite), "aux.t");
    }

    #[test]
    fn refresh_reads_the_owner_again() {
        let id = ConnectionId::new();
        let ns: Arc<str> = "public".into();
        let rel: Arc<str> = "orders".into();
        let constraints = NodeKey::Part(id, ns.clone(), rel.clone(), Part::Constraints);
        assert_eq!(
            constraints.refresh(),
            Some(Node::Relation {
                namespace: "public".into(),
                relation: "orders".into()
            })
        );
        assert_eq!(
            constraints.owner(),
            Some(NodeKey::Relation(id, ns.clone(), rel.clone()))
        );
        let tables = NodeKey::Group(id, ns.clone(), Group::Tables);
        assert_eq!(tables.refresh(), Some(Node::Namespace("public".into())));
        assert_eq!(
            NodeKey::Column(id, ns.clone(), rel.clone(), "id".into()).refresh(),
            None
        );
        let item = NodeKey::Item(id, ns.clone(), rel.clone(), Part::Triggers, 0);
        assert_eq!((item.refresh(), item.owner()), (None, None));
        assert_eq!(item.relation(), Some((&ns, &rel)));
        assert!(item.is_under(&NodeKey::Relation(id, ns.clone(), rel.clone())));
        assert!(constraints.is_under(&NodeKey::Namespace(id, ns.clone())));
        assert!(constraints.is_under(&NodeKey::Connection(id)));
        assert!(!constraints.is_under(&NodeKey::Namespace(id, "audit".into())));
        assert!(!constraints.is_under(&NodeKey::Connection(ConnectionId::new())));
    }

    /// Each part's error shows under it; the triggers and the limits on them under Triggers.
    #[test]
    fn each_read_has_its_own_owner() {
        let id = ConnectionId::new();
        let (ns, rel): (Arc<str>, Arc<str>) = ("public".into(), "orders".into());
        let part = |part| NodeKey::Part(id, ns.clone(), rel.clone(), part);
        assert_eq!(
            Want::Details(ns.clone(), rel.clone()).owner(id),
            NodeKey::Relation(id, ns.clone(), rel.clone())
        );
        assert_eq!(
            Want::References(ns.clone(), rel.clone()).owner(id),
            part(Part::References)
        );
        assert_eq!(
            Want::Triggers(ns.clone(), rel.clone()).owner(id),
            part(Part::Triggers)
        );
        assert_eq!(
            Want::Properties(ns.clone(), rel.clone()).owner(id),
            part(Part::Triggers)
        );
    }

    fn column(name: &str, primary_key: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            type_name: "integer".into(),
            nullable: !primary_key,
            default: None,
            comment: None,
            primary_key,
            ..ColumnInfo::default()
        }
    }

    fn key(name: Option<&str>, kind: KeyKind, columns: &[&str]) -> KeyInfo {
        KeyInfo {
            name: name.map(str::to_owned),
            kind,
            columns: columns.iter().map(|c| (*c).to_owned()).collect(),
        }
    }

    fn foreign(namespace: &str, relation: &str, columns: &[&str]) -> KeyKind {
        KeyKind::Foreign {
            namespace: namespace.into(),
            relation: relation.into(),
            columns: columns.iter().map(|c| (*c).to_owned()).collect(),
            on_delete: None,
            on_update: None,
            deferrable: None,
            enforced: None,
            validated: None,
        }
    }

    fn index(name: &str, columns: &[&str], method: Option<&str>) -> IndexInfo {
        IndexInfo {
            name: name.into(),
            columns: columns.iter().map(|c| (*c).to_owned()).collect(),
            method: method.map(str::to_owned),
            usable: true,
            ..IndexInfo::default()
        }
    }

    fn trigger(name: &str, timing: TriggerTiming, events: &[TriggerEvent]) -> TriggerInfo {
        TriggerInfo {
            name: name.into(),
            timing,
            events: events.to_vec(),
            row_level: true,
            enabled: true,
            definition: None,
            function: None,
        }
    }

    /// `orders`: a primary key, a unique key on two columns, two checks, two foreign keys (one to
    /// another schema, not validated), three indexes.
    fn orders() -> RelationDetails {
        let mut to_customers = foreign("public", "customers", &["id"]);
        if let KeyKind::Foreign { on_delete, .. } = &mut to_customers {
            *on_delete = Some(FkAction::Restrict);
        }
        let mut to_users = foreign("auth", "users", &["id"]);
        if let KeyKind::Foreign {
            on_update,
            validated,
            enforced,
            deferrable,
            ..
        } = &mut to_users
        {
            *on_update = Some(FkAction::Cascade);
            *validated = Some(false);
            *enforced = Some(false);
            *deferrable = Some(qd_core::Deferrable::InitiallyDeferred);
        }
        let mut placed = index(
            "orders_customer_placed_key",
            &["customer_id", "placed_at"],
            Some("btree"),
        );
        placed.unique = true;
        placed.descending = vec![false, true];
        let mut pkey = index("orders_pkey", &["id"], Some("btree"));
        pkey.primary = true;
        pkey.unique = true;
        let mut note = index("orders_note_trgm_idx", &["note"], Some("GIN"));
        note.include = vec!["status".into()];
        note.predicate = Some("note is not null".into());
        note.usable = false;
        RelationDetails {
            columns: vec![column("id", true), column("customer_id", false)],
            indexes: vec![pkey, placed, note],
            keys: vec![
                key(Some("orders_pkey"), KeyKind::Primary, &["id"]),
                key(
                    Some("orders_customer_placed_key"),
                    KeyKind::Unique,
                    &["customer_id", "placed_at"],
                ),
                key(
                    Some("orders_customer_id_fkey"),
                    to_customers,
                    &["customer_id"],
                ),
                key(Some("orders_user_fkey"), to_users, &["user_id"]),
                key(
                    Some("orders_status_check"),
                    KeyKind::Check {
                        expression: "status in ('new', 'paid')".into(),
                        enforced: None,
                        validated: None,
                    },
                    &["status"],
                ),
                key(
                    None,
                    KeyKind::Check {
                        expression: String::new(),
                        enforced: None,
                        validated: None,
                    },
                    &[],
                ),
            ],
        }
    }

    fn references() -> Vec<Reference> {
        vec![
            Reference {
                name: Some("order_items_order_id_fkey".into()),
                namespace: "public".into(),
                relation: "order_items".into(),
                columns: vec!["order_id".into()],
                referenced: vec!["id".into()],
                on_delete: Some(FkAction::Cascade),
                on_update: Some(FkAction::NoAction),
            },
            Reference {
                name: None,
                namespace: "audit".into(),
                relation: "status_history".into(),
                columns: vec!["order_id".into(), "tenant".into()],
                referenced: vec!["id".into(), "tenant".into()],
                on_delete: None,
                on_update: None,
            },
        ]
    }

    fn triggers() -> Vec<TriggerInfo> {
        let mut audit = trigger(
            "orders_audit",
            TriggerTiming::After,
            &[
                TriggerEvent::Insert,
                TriggerEvent::Update,
                TriggerEvent::Delete,
            ],
        );
        audit.enabled = false;
        audit.function = Some("audit.log".into());
        let mut touch = trigger(
            "orders_touch",
            TriggerTiming::Before,
            &[TriggerEvent::Update],
        );
        touch.row_level = false;
        vec![audit, touch]
    }

    fn ready<T>(value: T) -> State<T> {
        State::Ready(Arc::new(value))
    }

    fn more(references: State<Vec<Reference>>, triggers: State<Triggers>) -> More {
        More {
            references,
            triggers,
        }
    }

    fn listed(list: Vec<TriggerInfo>, hidden: bool) -> State<Triggers> {
        ready(Triggers {
            list: Arc::new(list),
            hidden,
        })
    }

    /// The rows under `public.orders` with the parts in `open` open.
    fn draw(
        details: &RelationDetails,
        more: Option<&More>,
        open: &[Part],
        product: &str,
    ) -> Vec<Row> {
        let id = ConnectionId::new();
        let (ns, rel): (Arc<str>, Arc<str>) = ("public".into(), "orders".into());
        let open: HashSet<NodeKey> = open
            .iter()
            .map(|part| NodeKey::Part(id, ns.clone(), rel.clone(), *part))
            .collect();
        let table = Table {
            id,
            ns: &ns,
            rel: &rel,
            product,
            open: &open,
        };
        let mut rows = Vec::new();
        table_rows(&table, details, more, &mut rows);
        rows
    }

    /// Each row as `depth name : note`, with `!` for failed, `~` for dim, a lock or a spinner
    /// for the count.
    fn text(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|row| {
                let line = match &row.line {
                    Line::Node {
                        name,
                        note,
                        failed,
                        dim,
                        ..
                    } => {
                        let note = match note {
                            Note::None => String::new(),
                            Note::Count(count) => format!(" ({count})"),
                            Note::Detail(detail) => format!(" : {detail}"),
                            Note::Waiting => " (…)".to_owned(),
                            Note::Locked => " (locked)".to_owned(),
                            Note::Default => " (default)".to_owned(),
                            Note::Size { text, .. } => format!(" [{text}]"),
                        };
                        let failed = if *failed { " !" } else { "" };
                        let dim = if *dim { " ~" } else { "" };
                        format!("{name}{note}{failed}{dim}")
                    }
                    Line::Wait(wait) => format!("wait {wait:?}"),
                    Line::Error { text, .. } => format!("error: {text}"),
                    Line::Message(text) => format!("message: {text}"),
                    Line::Empty => "empty".to_owned(),
                    Line::NoQueries => "no queries".to_owned(),
                    Line::NoConnections => "no connections".to_owned(),
                    Line::Nothing(nothing) => nothing.text().to_string(),
                    Line::Problem(text) => format!("problem: {text}"),
                };
                format!("{} {line}", row.depth)
            })
            .collect()
    }

    fn tips(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .filter_map(|row| match &row.line {
                Line::Node { tip: Some(tip), .. } => Some(tip.to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_table_with_no_columns_still_shows_columns() {
        let rows = draw(&RelationDetails::default(), None, &[], "PostgreSQL");
        assert_eq!(text(&rows), ["4 Columns (0)"]);
        assert!(matches!(
            rows[0].line,
            Line::Node {
                open: Some(false),
                icon: Icon::Folder,
                ..
            }
        ));
    }

    #[test]
    fn six_parts_in_order_closed_with_their_counts() {
        let more = more(ready(references()), listed(triggers(), false));
        let rows = draw(&orders(), Some(&more), &[], "PostgreSQL");
        assert_eq!(
            text(&rows),
            [
                "4 Columns (2)",
                "4 Constraints (4)",
                "4 Foreign Keys (2)",
                "4 References (2)",
                "4 Indexes (3)",
                "4 Triggers (2)",
            ]
        );
        let names: Vec<NodeKey> = rows.iter().map(|row| row.key.clone()).collect();
        let parts: Vec<Part> = names
            .iter()
            .map(|key| match key {
                NodeKey::Part(.., part) => *part,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(parts, Part::ALL);
    }

    #[test]
    fn empty_parts_hide_but_columns() {
        let details = RelationDetails {
            columns: vec![column("id", false)],
            ..RelationDetails::default()
        };
        let more = more(ready(Vec::new()), listed(Vec::new(), false));
        assert_eq!(
            text(&draw(&details, Some(&more), &[], "SQLite")),
            ["4 Columns (1)"]
        );
        // A view: no References, no Triggers read.
        assert_eq!(
            text(&draw(&orders(), None, &[], "PostgreSQL")),
            [
                "4 Columns (2)",
                "4 Constraints (4)",
                "4 Foreign Keys (2)",
                "4 Indexes (3)",
            ]
        );
    }

    #[test]
    fn open_parts_show_names_and_the_main_on_the_right() {
        let more = more(ready(references()), listed(triggers(), false));
        let rows = draw(&orders(), Some(&more), &Part::ALL, "PostgreSQL");
        assert_eq!(
            text(&rows),
            [
                "4 Columns (2)",
                "5 id : integer",
                "5 customer_id : integer",
                "4 Constraints (4)",
                "5 orders_pkey : primary · id",
                "5 orders_customer_placed_key : unique · customer_id, placed_at",
                "5 orders_status_check : check",
                "5 (unnamed) : check",
                "4 Foreign Keys (2)",
                "5 orders_customer_id_fkey : → customers",
                "5 orders_user_fkey : → auth.users · not validated",
                "4 References (2)",
                "5 order_items : order_id",
                "5 audit.status_history : order_id, tenant",
                "4 Indexes (3)",
                "5 orders_pkey : primary · btree · id",
                "5 orders_customer_placed_key : unique · btree · customer_id, placed_at desc",
                "5 orders_note_trgm_idx : gin · note",
                "4 Triggers (2)",
                "5 orders_audit : after insert, update, delete · disabled ~",
                "5 orders_touch : before update",
            ]
        );
        let icons: Vec<Icon> = rows
            .iter()
            .filter(|row| row.depth == 5)
            .filter_map(|row| match row.line {
                Line::Node { icon, .. } => Some(icon),
                _ => None,
            })
            .collect();
        assert_eq!(
            icons,
            [
                Icon::KeyColumn,
                Icon::Column,
                Icon::Key,
                Icon::Key,
                Icon::Check,
                Icon::Check,
                Icon::ForeignKey,
                Icon::ForeignKey,
                Icon::Reference,
                Icon::Reference,
                Icon::Index,
                Icon::Index,
                Icon::Index,
                Icon::Trigger,
                Icon::Trigger,
            ]
        );
    }

    /// Rows under a part are keyed by their place in the list they come from: keys for
    /// Constraints and Foreign Keys, so a check after the foreign keys keeps its place.
    #[test]
    fn items_keep_their_place_in_the_list() {
        let more = more(ready(references()), listed(triggers(), false));
        let rows = draw(
            &orders(),
            Some(&more),
            &[Part::Constraints, Part::ForeignKeys],
            "PostgreSQL",
        );
        let places: Vec<(Part, usize)> = rows
            .iter()
            .filter_map(|row| match &row.key {
                NodeKey::Item(.., part, ix) => Some((*part, *ix)),
                _ => None,
            })
            .collect();
        assert_eq!(
            places,
            [
                (Part::Constraints, 0),
                (Part::Constraints, 1),
                (Part::Constraints, 4),
                (Part::Constraints, 5),
                (Part::ForeignKeys, 2),
                (Part::ForeignKeys, 3),
            ]
        );
    }

    #[test]
    fn tooltips_hold_the_whole_text() {
        let more = more(ready(references()), listed(triggers(), false));
        let rows = draw(&orders(), Some(&more), &Part::ALL, "PostgreSQL");
        assert_eq!(
            tips(&rows),
            [
                "orders_pkey: primary key (id)",
                "orders_customer_placed_key: unique (customer_id, placed_at)",
                "orders_status_check: check (status in ('new', 'paid'))",
                "check",
                "orders_customer_id_fkey: customer_id → customers (id) · on delete restrict",
                "orders_user_fkey: user_id → auth.users (id) · on update cascade · deferrable \
                 initially deferred · not enforced · not validated",
                "order_items_order_id_fkey: order_items (order_id) → orders (id) · on delete cascade",
                "audit.status_history (order_id, tenant) → orders (id, tenant)",
                "orders_pkey: primary btree (id)",
                "orders_customer_placed_key: unique btree (customer_id, placed_at desc)",
                "orders_note_trgm_idx: gin (note) include (status) where note is not null · not \
                 used by the server",
                "orders_audit: after insert, update, delete, for each row · audit.log() · disabled",
                "orders_touch: before update, for each statement",
            ]
        );
    }

    /// A check added `NOT VALID`, or not trusted on SQL Server, says so as a foreign key does.
    #[test]
    fn a_check_not_validated_says_so() {
        let mut details = orders();
        for key in &mut details.keys {
            if let KeyKind::Check {
                enforced,
                validated,
                ..
            } = &mut key.kind
                && key.name.is_some()
            {
                *enforced = Some(false);
                *validated = Some(false);
            }
        }
        let rows = draw(&details, None, &[Part::Constraints], "PostgreSQL");
        assert!(
            text(&rows).contains(&"5 orders_status_check : check · not validated".to_owned()),
            "{:#?}",
            text(&rows)
        );
        assert!(
            tips(&rows).contains(
                &"orders_status_check: check (status in ('new', 'paid')) · not enforced · not \
              validated"
                    .to_owned()
            )
        );
    }

    #[test]
    fn sqlite_keeps_no_names_nor_methods() {
        let details = RelationDetails {
            columns: vec![column("id", true)],
            indexes: vec![index("orders_customer", &["customer_id"], None)],
            keys: vec![
                key(None, KeyKind::Primary, &["id"]),
                key(
                    None,
                    foreign("main", "customers", &["id"]),
                    &["customer_id"],
                ),
                key(
                    None,
                    KeyKind::Check {
                        expression: "amount >= 0".into(),
                        enforced: None,
                        validated: None,
                    },
                    &[],
                ),
            ],
        };
        let rows = draw(
            &details,
            None,
            &[Part::Constraints, Part::ForeignKeys, Part::Indexes],
            "SQLite",
        );
        assert_eq!(
            text(&rows)[1..],
            [
                "4 Constraints (2)",
                "5 (id) : primary · id",
                "5 amount >= 0 : check",
                "4 Foreign Keys (1)",
                "5 (customer_id) : → main.customers",
                "4 Indexes (1)",
                "5 orders_customer : customer_id",
            ]
        );
        assert_eq!(
            tips(&rows),
            [
                "primary key (id)",
                "check (amount >= 0)",
                "customer_id → main.customers (id)",
                "orders_customer: (customer_id)",
            ]
        );
    }

    /// Until read, References and Triggers show only when open, with a spinner for the count, so
    /// a part that turns out empty does not show and go.
    #[test]
    fn a_part_being_read_shows_only_when_open() {
        let waiting = more(State::Waiting, State::Waiting);
        let rows = draw(&orders(), Some(&waiting), &[], "MariaDB");
        assert!(
            !text(&rows)
                .iter()
                .any(|row| row.contains("References") || row.contains("Triggers")),
            "{:#?}",
            text(&rows)
        );
        let rows = draw(
            &orders(),
            Some(&waiting),
            &[Part::References, Part::Triggers],
            "MariaDB",
        );
        let shown = text(&rows);
        let at = shown
            .iter()
            .position(|row| row == "4 References (…)")
            .unwrap();
        assert_eq!(shown[at + 1], "5 wait Part");
        assert_eq!(shown[shown.len() - 2..], ["4 Triggers (…)", "5 wait Part"]);
    }

    #[test]
    fn a_part_that_failed_names_what_could_not_be_read() {
        let failed = more(
            State::Failed("Timed out after 30 s.".into()),
            State::Failed("permission denied for table pg_trigger".into()),
        );
        let shown = text(&draw(&orders(), Some(&failed), &[], "PostgreSQL"));
        assert!(shown.contains(&"4 References !".to_owned()), "{shown:#?}");
        assert!(shown.contains(&"4 Triggers !".to_owned()), "{shown:#?}");
        let shown = text(&draw(
            &orders(),
            Some(&failed),
            &[Part::References, Part::Triggers],
            "PostgreSQL",
        ));
        let at = shown
            .iter()
            .position(|row| row == "4 References !")
            .unwrap();
        assert_eq!(
            shown[at + 1],
            "4 error: Could not read the references to orders: Timed out after 30 s."
        );
        assert_eq!(
            shown[shown.len() - 2..],
            [
                "4 Triggers !",
                "4 error: Could not read the triggers of orders: permission denied for table \
                 pg_trigger",
            ]
        );
        // The other parts are as they were.
        assert!(shown.contains(&"4 Indexes (3)".to_owned()));
    }

    /// No trigger listed, and the account lacks `TRIGGER`: a lock for the count, and why.
    #[test]
    fn triggers_kept_from_the_account_show_a_lock() {
        let hidden = more(ready(Vec::new()), listed(Vec::new(), true));
        let rows = draw(&orders(), Some(&hidden), &[], "MySQL");
        assert_eq!(text(&rows).last().unwrap(), "4 Triggers (locked)");
        let rows = draw(&orders(), Some(&hidden), &[Part::Triggers], "MariaDB");
        assert_eq!(
            text(&rows)[rows.len() - 2..],
            [
                "4 Triggers (locked)",
                "4 message: MariaDB lists triggers only to accounts with the TRIGGER privilege \
                 on orders. This account does not have it.",
            ]
        );
        // Listed triggers show as they are, whatever the limit says.
        let listed_anyway = more(ready(Vec::new()), listed(triggers(), true));
        let rows = draw(&orders(), Some(&listed_anyway), &[], "MySQL");
        assert_eq!(text(&rows).last().unwrap(), "4 Triggers (2)");
    }

    #[test]
    fn the_limits_wait_and_fail_with_the_triggers() {
        let limited = RelationProperties {
            limits: vec![
                MetadataLimit::ForeignKeyRulesHidden,
                MetadataLimit::TriggersNeedPrivilege,
            ],
            ..RelationProperties::default()
        };
        let hidden = |state: &State<Triggers>| match state {
            State::Ready(triggers) => Some(triggers.hidden),
            _ => None,
        };
        let state = triggers_state(ready(Vec::new()), Some(ready(limited.clone())));
        assert_eq!(hidden(&state), Some(true));
        let state = triggers_state(
            ready(Vec::new()),
            Some(ready(RelationProperties::default())),
        );
        assert_eq!(hidden(&state), Some(false));
        let state = triggers_state(ready(Vec::new()), None);
        assert_eq!(
            hidden(&state),
            Some(false),
            "PostgreSQL lists every trigger"
        );
        assert!(matches!(
            triggers_state(ready(Vec::new()), Some(State::Waiting)),
            State::Waiting
        ));
        assert!(matches!(
            triggers_state(State::Waiting, Some(ready(limited.clone()))),
            State::Waiting
        ));
        assert!(matches!(
            triggers_state(ready(Vec::new()), Some(State::Failed("denied".into()))),
            State::Failed(text) if &*text == "denied"
        ));
        assert!(matches!(
            triggers_state(State::Failed("lost".into()), Some(State::Waiting)),
            State::Failed(text) if &*text == "lost"
        ));
    }

    /// Sort by Size: largest first; tables of one size keep their order by name, and those without
    /// a size, a foreign table or one the read left out, come last by name.
    #[test]
    fn tables_by_size_put_the_largest_first_and_those_without_last() {
        let table = |name: &str| Relation {
            name: name.to_owned(),
            kind: RelationKind::Table,
            comment: None,
        };
        let all = ["accounts", "audit", "events", "notes", "orders", "remote"].map(table);
        let sizes: HashMap<&str, u64> = [
            ("accounts", 8_192),
            ("events", 2_576_980_378),
            ("notes", 8_192),
            ("orders", 851_443_712),
        ]
        .into();
        let mut tables: Vec<&Relation> = all.iter().collect();
        by_size(&mut tables, |relation| {
            sizes.get(relation.name.as_str()).map(|&total| TableSize {
                total_bytes: total,
                data_bytes: total,
                index_bytes: 0,
            })
        });
        let names: Vec<&str> = tables.iter().map(|table| table.name.as_str()).collect();
        assert_eq!(
            names,
            ["events", "orders", "accounts", "notes", "audit", "remote"]
        );
    }

    /// The number and its tooltip read as Properties writes them.
    #[test]
    fn a_size_reads_as_properties_writes_it() {
        let note = size_note(TableSize {
            total_bytes: 2_576_980_378,
            data_bytes: 2_040_109_466,
            index_bytes: 536_870_912,
        });
        assert_eq!(
            note,
            Note::Size {
                text: "2.4 GB".into(),
                tip: "2.4 GB in all: 1.9 GB data, 512 MB indexes".into(),
            }
        );
        let Note::Size { text, .. } = size_note(TableSize::default()) else {
            unreachable!()
        };
        assert_eq!(&*text, "0 B");
    }

    /// The error of a read of sizes is kept on the Tables branch, which no row reads it from, and
    /// Refresh of the schema or the connection forgets it.
    #[test]
    fn a_failed_read_of_sizes_is_kept_out_of_sight() {
        let id = ConnectionId::new();
        let ns: Arc<str> = "public".into();
        let owner = Want::Sizes(ns.clone()).owner(id);
        assert_eq!(owner, NodeKey::Group(id, ns.clone(), Group::Tables));
        for refreshed in [
            NodeKey::Namespace(id, ns.clone()),
            NodeKey::Group(id, ns.clone(), Group::Tables),
            NodeKey::Connection(id),
        ] {
            let forgets = refreshed.owner().unwrap();
            assert!(owner.is_under(&forgets), "{refreshed:?}");
        }
        let other = NodeKey::Namespace(id, "sales".into());
        assert!(!owner.is_under(&other));
    }

    #[test]
    fn a_timeout_on_mysql_names_the_lock() {
        let error = Error::TimedOut {
            after: std::time::Duration::from_secs(30),
        };
        assert_eq!(
            error_text(&error, lock_product(DbKind::MySql.into(), "MariaDB")),
            "Timed out after 30 s. MariaDB may be waiting for a lock held by a running ALTER TABLE."
        );
        assert_eq!(
            error_text(&error, lock_product(DbKind::Postgres.into(), "PostgreSQL")),
            "Timed out after 30 s."
        );
    }

    fn folder(name: &str, parent: Option<FolderId>) -> ConnectionFolder {
        ConnectionFolder {
            id: FolderId::new(),
            name: name.to_owned(),
            parent,
        }
    }

    /// Connections sorted by name, as the sidebar gives them.
    fn sources<'a>(
        list: &'a [(ConnectionId, Option<FolderId>, &'a str)],
        errors: &'a HashMap<NodeKey, Arc<str>>,
    ) -> Vec<Source<'a>> {
        list.iter()
            .map(|(id, folder, name)| Source {
                id: *id,
                folder: *folder,
                name,
                kind: "SQLite",
                db: DbKind::Sqlite.into(),
                phase: &Phase::Closed,
                catalog: None,
                collections: None,
                databases: None,
                database: None,
                errors,
            })
            .collect()
    }

    fn names(rows: &[Row]) -> Vec<String> {
        text(rows)
            .into_iter()
            .map(|row| row.replace(" : SQLite", ""))
            .collect()
    }

    /// Folders before connections in each folder, each by name without regard to case; the count
    /// takes in the folders inside; a closed folder hides what is in it; an open empty one says so;
    /// a connection deeper in moves its branch over.
    #[test]
    fn folders_come_first_and_count_what_is_inside() {
        let acme = folder("Acme", None);
        let shop = folder("shop", Some(acme.id));
        let blog = folder("Blog", Some(acme.id));
        let delta = folder("Delta Foods", None);
        let empty = folder("empty", Some(acme.id));
        let folders = vec![
            delta.clone(),
            shop.clone(),
            acme.clone(),
            blog.clone(),
            empty.clone(),
        ];
        let ids: Vec<ConnectionId> = (0..5).map(|_| ConnectionId::new()).collect();
        let list = [
            (ids[0], None, "analytics"),
            (ids[1], Some(acme.id), "crm-prod"),
            (ids[2], Some(blog.id), "blog-dev"),
            (ids[3], Some(shop.id), "shop-dev"),
            (ids[4], Some(shop.id), "shop-prod"),
        ];
        let errors = HashMap::new();
        let sources = sources(&list, &errors);
        let queries = Queries::default();
        let mut open = HashSet::new();
        let (shown, _) = rows(&sources, &folders, None, &open, &queries, TableOrder::Name);
        assert_eq!(
            names(&shown),
            ["0 Acme (4)", "0 Delta Foods (0)", "0 analytics"]
        );

        open.insert(NodeKey::Folder(acme.id));
        open.insert(NodeKey::Folder(shop.id));
        open.insert(NodeKey::Folder(empty.id));
        open.insert(NodeKey::Folder(delta.id));
        open.insert(NodeKey::Connection(ids[3]));
        let (shown, wants) = rows(&sources, &folders, None, &open, &queries, TableOrder::Name);
        assert_eq!(
            names(&shown),
            [
                "0 Acme (4)",
                "1 Blog (1)",
                "1 empty (0)",
                "2 no connections",
                "1 shop (2)",
                "2 shop-dev",
                "3 wait Loading",
                "2 shop-prod",
                "1 crm-prod",
                "0 Delta Foods (0)",
                "1 no connections",
                "0 analytics",
            ]
        );
        assert_eq!(wants, [(ids[3], Want::Namespaces)]);
        assert_eq!(shown[5].key, NodeKey::Connection(ids[3]));
        assert_eq!(shown[3].key, NodeKey::Folder(empty.id));
        let icon = |row: &Row| match row.line {
            Line::Node { icon, .. } => Some(icon),
            _ => None,
        };
        assert_eq!(icon(&shown[0]), Some(Icon::FolderOpen));
        assert_eq!(icon(&shown[1]), Some(Icon::Folder));
    }

    /// A connection that names a folder the file does not have, and a folder whose parent is
    /// gone, stand at the top.
    #[test]
    fn what_names_a_missing_folder_stands_at_the_top() {
        let orphan = folder("Orphan", Some(FolderId::new()));
        let id = ConnectionId::new();
        let list = [(id, Some(FolderId::new()), "lost")];
        let errors = HashMap::new();
        let sources = sources(&list, &errors);
        let (shown, _) = rows(
            &sources,
            &[orphan],
            None,
            &HashSet::new(),
            &Queries::default(),
            TableOrder::Name,
        );
        assert_eq!(names(&shown), ["0 Orphan (0)", "0 lost"]);
    }

    /// New Folder stands among the folders where its first name puts it, open folder or top.
    #[test]
    fn the_new_folder_stands_where_its_name_goes() {
        let acme = folder("Acme", None);
        let blog = folder("Blog", Some(acme.id));
        let shop = folder("Shop", Some(acme.id));
        let folders = vec![acme.clone(), blog, shop];
        let id = ConnectionId::new();
        let list = [(id, Some(acme.id), "crm-prod")];
        let errors = HashMap::new();
        let sources = sources(&list, &errors);
        let open = HashSet::from([NodeKey::Folder(acme.id)]);
        let queries = Queries::default();
        let draft = Draft {
            parent: Some(acme.id),
            name: "New Folder",
        };
        let (shown, _) = rows(
            &sources,
            &folders,
            Some(&draft),
            &open,
            &queries,
            TableOrder::Name,
        );
        assert_eq!(
            names(&shown),
            [
                "0 Acme (1)",
                "1 Blog (0)",
                "1 New Folder",
                "1 Shop (0)",
                "1 crm-prod"
            ]
        );
        assert_eq!(shown[2].key, NodeKey::NewFolder(Some(acme.id)));
        let last = Draft {
            parent: None,
            name: "Zeta",
        };
        let (shown, _) = rows(
            &sources,
            &folders,
            Some(&last),
            &HashSet::new(),
            &queries,
            TableOrder::Name,
        );
        assert_eq!(names(&shown), ["0 Acme (1)", "0 Zeta"]);
        let first = Draft {
            parent: Some(acme.id),
            name: "apps",
        };
        let (shown, _) = rows(
            &sources,
            &folders,
            Some(&first),
            &open,
            &queries,
            TableOrder::Name,
        );
        assert_eq!(
            shown[1].key,
            NodeKey::NewFolder(Some(acme.id)),
            "{:?}",
            names(&shown)
        );
    }

    /// Names of connections match in closed folders, the folders above shown open without a count;
    /// a folder's name shows it with what is directly inside, its folders as the user left them;
    /// nothing matching shows nothing.
    #[test]
    fn the_filter_finds_connections_and_folders_in_closed_folders() {
        let acme = folder("Acme", None);
        let shop = folder("Shop", Some(acme.id));
        let bakery = folder("Blue Bakery", None);
        let erp = folder("ERP", Some(bakery.id));
        let web = folder("Website", Some(bakery.id));
        let folders = vec![
            acme.clone(),
            shop.clone(),
            bakery.clone(),
            erp.clone(),
            web.clone(),
        ];
        let ids: Vec<ConnectionId> = (0..5).map(|_| ConnectionId::new()).collect();
        let list = [
            (ids[0], Some(acme.id), "crm-prod"),
            (ids[1], Some(shop.id), "shop-dev"),
            (ids[2], Some(shop.id), "shop-prod"),
            (ids[3], Some(erp.id), "erp-db"),
            (ids[4], None, "prod-local"),
        ];
        let errors = HashMap::new();
        let sources = sources(&list, &errors);
        let queries = Queries::default();
        let open = HashSet::new();
        let (rows, _) = filtered(&sources, &folders, "prod", &queries, &open);
        assert_eq!(
            names(&rows),
            [
                "0 Acme",
                "1 Shop",
                "2 shop-prod",
                "1 crm-prod",
                "0 prod-local"
            ]
        );
        let matched = |row: &Row| match &row.line {
            Line::Node { matched, open, .. } => (matched.clone(), *open),
            _ => (None, None),
        };
        assert_eq!(matched(&rows[0]), (None, Some(true)));
        assert_eq!(matched(&rows[2]), (Some(5..9), Some(false)));

        let (rows, _) = filtered(&sources, &folders, "blue", &queries, &open);
        assert_eq!(
            names(&rows),
            ["0 Blue Bakery", "1 ERP (1)", "1 Website (0)"]
        );
        assert_eq!(matched(&rows[0]), (Some(0..4), Some(true)));

        let open = HashSet::from([NodeKey::Folder(erp.id), NodeKey::Folder(web.id)]);
        let (rows, _) = filtered(&sources, &folders, "BAKERY", &queries, &open);
        assert_eq!(
            names(&rows),
            [
                "0 Blue Bakery",
                "1 ERP (1)",
                "2 erp-db",
                "1 Website (0)",
                "2 no connections"
            ]
        );

        let (rows, _) = filtered(&sources, &folders, "nothing", &queries, &open);
        assert!(rows.is_empty());
    }

    #[test]
    fn a_folder_holds_the_connections_of_its_folders() {
        let acme = folder("Acme", None);
        let shop = folder("Shop", Some(acme.id));
        let other = folder("Other", None);
        let (a, b, c) = (
            ConnectionId::new(),
            ConnectionId::new(),
            ConnectionId::new(),
        );
        let members = members(
            &[acme.clone(), shop.clone(), other.clone()],
            [
                (a, Some(shop.id)),
                (b, Some(acme.id)),
                (c, None),
                (ConnectionId::new(), Some(FolderId::new())),
            ],
        );
        assert_eq!(members[&shop.id], [a]);
        assert_eq!(members[&acme.id], [a, b]);
        assert!(!members.contains_key(&other.id));
        assert_eq!(members.len(), 2);
    }

    #[test]
    fn a_folder_is_under_nothing_but_itself() {
        let id = FolderId::new();
        let folder = NodeKey::Folder(id);
        assert!(folder.is_under(&folder));
        assert!(!folder.is_under(&NodeKey::NoConnection));
        assert!(!NodeKey::NewFolder(None).is_under(&NodeKey::NoConnection));
        assert!(NodeKey::Queries(None).is_under(&NodeKey::NoConnection));
        assert_eq!(
            (folder.connection(), folder.refresh(), folder.owner()),
            (None, None, None)
        );
        assert_eq!(folder.folder(), Some(id));
    }

    #[test]
    fn what_a_timeout_says_of_each_database() {
        let error = Error::TimedOut {
            after: std::time::Duration::from_secs(30),
        };
        let mut said = String::new();
        for kind in DbKind::ALL {
            let text = error_text(&error, lock_product(kind.into(), "PRODUCT"));
            said.push_str(&format!("{kind:?}: {text}\n"));
        }
        insta::assert_snapshot!(said);
    }
}
