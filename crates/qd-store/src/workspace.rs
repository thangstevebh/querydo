//! The desktop app's open tabs: `workspace.json` and one `.sql` file per tab.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use qd_core::{CollectionName, RelationKind};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::StoreError;
use crate::folder::FolderId;
use crate::old_name::folder_in;
use crate::private::{create_dir, hold_lock, read_json, write_file};
use crate::queries::QueryId;
use crate::store::ConnectionId;

pub const WORKSPACE_VERSION: i64 = 1;

const INDEX_NAME: &str = "workspace.json";
const LOCK_NAME: &str = "workspace.lock";
const TABS_DIR: &str = "tabs";
/// Read by [`data_dir`]: tests, and two sets of data kept apart.
pub(crate) const DATA_DIR_VARIABLE: &str = "QD_DATA_DIR";

/// `QD_DATA_DIR`, else `<data_dir>/querydo` (`~/Library/Application Support/querydo` on macOS), or
/// the old `querydesk` folder until it moves: the workspace, and the app's logs.
pub fn data_dir() -> Result<PathBuf, StoreError> {
    if let Some(dir) = std::env::var_os(DATA_DIR_VARIABLE).filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    directories::BaseDirs::new()
        .map(|dirs| folder_in(dirs.data_dir()))
        .ok_or(StoreError::NoDataDir)
}

/// Fixed for the life of a tab; names the tab's `.sql` file, so renaming a tab moves nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TabId(Uuid);

impl TabId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    pub(crate) fn uuid(self) -> Uuid {
        self.0
    }
}

impl Default for TabId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for TabId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.hyphenated().fmt(f)
    }
}

impl FromStr for TabId {
    type Err = uuid::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(text).map(Self)
    }
}

/// `workspace.json`. Keys this version does not know are kept when it is saved again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceIndex {
    version: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<TabId>,
    #[serde(default)]
    pub tabs: Vec<Tab>,
    /// The tabs of collections, apart from `tabs`: a querydo from before them refuses the whole
    /// file for a kind of tab it does not know, and keeps a key it does not know. An entry this
    /// version cannot read is dropped alone.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "lenient_list"
    )]
    pub collections: Vec<CollectionTab>,
    /// The tabs of collections of documents, apart from both for the same reason.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "lenient_list"
    )]
    pub documents: Vec<DocumentsTab>,
    /// A value this version cannot read is dropped rather than failing the whole workspace.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub export: Option<ExportChoices>,
    /// Read leniently like `export`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub layout: Option<Layout>,
    /// The folders open in the tree of connections. An entry this version cannot read is dropped
    /// alone.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "lenient_list"
    )]
    pub open_folders: Vec<FolderId>,
    /// Where Export Tables last wrote the tables of each connection. An entry this version cannot
    /// read is dropped alone.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "lenient_map"
    )]
    pub export_folders: BTreeMap<ConnectionId, PathBuf>,
    /// Where Copy Tables last copied the tables of each source connection. An entry this version
    /// cannot read is dropped alone.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "lenient_map"
    )]
    pub copy: BTreeMap<ConnectionId, CopyTarget>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl WorkspaceIndex {
    /// Drops what the index remembers of a deleted connection: its export folder, its copy
    /// target, and the copies that went into it. Whether anything was dropped.
    pub fn forget(&mut self, connection: ConnectionId) -> bool {
        let before = (self.export_folders.len(), self.copy.len());
        self.export_folders.remove(&connection);
        self.copy
            .retain(|source, target| *source != connection && target.connection != connection);
        before != (self.export_folders.len(), self.copy.len())
    }
}

/// The connection and schema Copy Tables copied into last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyTarget {
    pub connection: ConnectionId,
    pub namespace: String,
}

impl Default for WorkspaceIndex {
    fn default() -> Self {
        Self {
            version: WORKSPACE_VERSION,
            active: None,
            tabs: Vec::new(),
            collections: Vec::new(),
            documents: Vec::new(),
            export: None,
            layout: None,
            open_folders: Vec::new(),
            export_folders: BTreeMap::new(),
            copy: BTreeMap::new(),
            extra: Map::new(),
        }
    }
}

/// How the main window shares its room, in logical pixels. A value this version cannot read is
/// `None` on its own, so the app takes its default for that value and keeps the others. Keys this
/// version does not know are kept when it is saved again.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub editor_height: Option<f32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub results: Option<ResultsState>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub sidebar_width: Option<f32>,
    /// Whether the value panel beside the results is open.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub value_panel: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub value_panel_width: Option<f32>,
    /// Of the text of a pipeline, over its documents.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub pipeline_height: Option<f32>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

/// Whether the results under the editor are shown, hidden down to their bar, or take the whole
/// area.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResultsState {
    #[default]
    Normal,
    Hidden,
    Maximized,
}

/// The format and options of the last export, of a result or of tables, offered again the next
/// time. A missing key takes its default, which is `qd`'s.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportChoices {
    pub format: ExportFormat,
    /// CSV only.
    pub delimiter: char,
    /// CSV and TSV.
    pub header: bool,
    pub csv_null: String,
    pub tsv_null: String,
    /// CSV only.
    pub bom: bool,
    /// SQL INSERT only: one row in each statement rather than up to 1,000.
    pub insert_one_row: bool,
    pub gzip: bool,
    /// Another file after every `split_rows` rows; the number stays while this is off.
    pub split: bool,
    pub split_rows: u64,
}

impl Default for ExportChoices {
    fn default() -> Self {
        Self {
            format: ExportFormat::Csv,
            delimiter: ',',
            header: true,
            csv_null: String::new(),
            tsv_null: "\\N".to_owned(),
            bom: false,
            insert_one_row: false,
            gzip: false,
            split: false,
            split_rows: 1_000_000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    Csv,
    Tsv,
    Json,
    #[serde(rename = "jsonl")]
    JsonLines,
    /// SQL INSERT statements.
    Insert,
}

fn lenient_list<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Array(items) => items
            .into_iter()
            .filter_map(|item| serde_json::from_value(item).ok())
            .collect(),
        _ => Vec::new(),
    })
}

fn lenient_map<'de, D, K, T>(deserializer: D) -> Result<BTreeMap<K, T>, D::Error>
where
    D: serde::Deserializer<'de>,
    K: serde::de::DeserializeOwned + Ord,
    T: serde::de::DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Object(entries) => entries
            .into_iter()
            .filter_map(|(key, value)| {
                Some((
                    serde_json::from_value(Value::String(key)).ok()?,
                    serde_json::from_value(value).ok()?,
                ))
            })
            .collect(),
        _ => BTreeMap::new(),
    })
}

fn lenient<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RawTab", into = "RawTab")]
pub struct Tab {
    pub id: TabId,
    pub kind: TabKind,
    /// The `id` of a saved connection, not its name: renaming the connection keeps the tab on
    /// it. It may name a connection deleted since.
    pub connection: Option<ConnectionId>,
    /// A byte offset in the tab's text.
    pub cursor: usize,
    extra: Map<String, Value>,
}

impl Tab {
    pub fn new(id: TabId, kind: TabKind) -> Self {
        Self {
            id,
            kind,
            connection: None,
            cursor: 0,
            extra: Map::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TabKind {
    /// Not tied to a file; its text is always in `tabs/<id>.sql`. The kind of the app before
    /// the query store: [`QueryStore::move_drafts`](crate::QueryStore::move_drafts) turns it
    /// into [`TabKind::Query`].
    Draft { title: String },
    /// A query of the [`QueryStore`](crate::QueryStore): its name and text are there, not in this
    /// folder.
    Query { query: QueryId },
    /// A `.sql` file of the user's. Its text is in `tabs/<id>.sql` only while it has changes
    /// not saved to `path`.
    File {
        path: PathBuf,
        unsaved: bool,
        /// The file as the app last read or wrote it, to notice a change made elsewhere.
        seen: Option<FileStamp>,
    },
    /// A table or view of the tab's connection: its data and its properties. It has no text, so no
    /// `tabs/<id>.sql`.
    Table {
        namespace: String,
        relation: String,
        /// For the tab's icon before the connection opens.
        relation_kind: RelationKind,
        page: TablePage,
        /// The part of Properties last shown, kept while the tab shows Data.
        part: PropertiesPart,
        /// The WHERE field of Data as typed; empty reads every row.
        filter: String,
        /// The ORDER BY field of Data as typed; empty leaves the order to the server.
        order: String,
    },
}

/// A tab of a collection of a database without SQL. It has no text, so no `tabs/<id>.sql`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollectionTab {
    pub id: TabId,
    pub connection: ConnectionId,
    pub collection: String,
    /// Its place among all the tabs, those of `tabs` too, from 0. Past the last one when a
    /// version that does not know collections closed some of the others.
    #[serde(default, deserialize_with = "lenient_place")]
    pub place: usize,
    /// The filter in the words of the server, or the JSON field's text as typed; empty for none.
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "lenient_text"
    )]
    pub filter: String,
    /// The JSON field shows the filter, not the form.
    #[serde(
        default,
        skip_serializing_if = "is_false",
        deserialize_with = "lenient_flag"
    )]
    pub json: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub order: Option<CollectionOrder>,
    /// The part in front.
    #[serde(
        default,
        skip_serializing_if = "CollectionPage::is_data",
        deserialize_with = "lenient_default"
    )]
    pub page: CollectionPage,
    /// Points, Vector and Color by of Visualize; not the map, which takes a Run.
    #[serde(
        default,
        skip_serializing_if = "MapChoices::is_default",
        deserialize_with = "lenient_default"
    )]
    pub visualize: MapChoices,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl CollectionTab {
    pub fn new(id: TabId, connection: ConnectionId, collection: String) -> Self {
        Self {
            id,
            connection,
            collection,
            place: 0,
            filter: String::new(),
            json: false,
            order: None,
            page: CollectionPage::Data,
            visualize: MapChoices::default(),
            extra: Map::new(),
        }
    }
}

/// A tab of a collection of documents.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentsTab {
    pub id: TabId,
    pub connection: ConnectionId,
    pub database: String,
    pub collection: String,
    /// As that of [`CollectionTab`].
    #[serde(default, deserialize_with = "lenient_place")]
    pub place: usize,
    /// The text of the FILTER field as typed; empty for none.
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "lenient_text"
    )]
    pub filter: String,
    /// What the server sorts by, the first key first.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "lenient_list"
    )]
    pub order: Vec<DocumentSort>,
    /// The keys given a column beside those every tab has: `["address", "city"]`.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "lenient_list"
    )]
    pub columns: Vec<Vec<String>>,
    /// The part in front.
    #[serde(
        default,
        skip_serializing_if = "DocumentsPage::is_data",
        deserialize_with = "lenient_default"
    )]
    pub page: DocumentsPage,
    /// The text of the pipeline as typed; empty for none.
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "lenient_text"
    )]
    pub pipeline: String,
    /// The server had no such collection when it was last asked.
    #[serde(
        default,
        skip_serializing_if = "is_false",
        deserialize_with = "lenient_default"
    )]
    pub gone: bool,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

/// What a tab of documents shows under its strip. A value this version cannot read is
/// [`DocumentsPage::Data`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DocumentsPage {
    #[default]
    Data,
    Pipeline,
    Properties,
}

impl DocumentsPage {
    fn is_data(&self) -> bool {
        *self == Self::Data
    }
}

/// A key the documents of a tab are sorted by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentSort {
    /// The names on the way to it, since a name may hold a dot.
    pub key: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub descending: bool,
}

impl DocumentsTab {
    pub fn new(id: TabId, connection: ConnectionId, name: CollectionName) -> Self {
        Self {
            id,
            connection,
            database: name.database,
            collection: name.collection,
            place: 0,
            filter: String::new(),
            order: Vec::new(),
            columns: Vec::new(),
            page: DocumentsPage::Data,
            pipeline: String::new(),
            gone: false,
            extra: Map::new(),
        }
    }

    pub fn name(&self) -> CollectionName {
        CollectionName::new(&*self.database, &*self.collection)
    }
}

/// What a collection tab shows under its strip. A value this version cannot read is
/// [`CollectionPage::Data`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CollectionPage {
    #[default]
    Data,
    Visualize,
    Properties,
}

impl CollectionPage {
    fn is_data(&self) -> bool {
        *self == Self::Data
    }
}

/// The choices over the map of a collection. A field this version cannot read takes its default;
/// one it does not know is kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapChoices {
    /// The points to sample: 500, 1,000, 2,000 or 5,000.
    #[serde(default = "map_points", deserialize_with = "lenient_points")]
    pub points: usize,
    /// A named vector; `None` for the collection's first one, or its one without a name.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub vector: Option<String>,
    /// The payload key the dots are colored by; `None` for one color.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub color_by: Option<String>,
    /// Map or Graph.
    #[serde(
        default,
        skip_serializing_if = "ChartView::is_map",
        deserialize_with = "lenient_default"
    )]
    pub view: ChartView,
    #[serde(
        default,
        skip_serializing_if = "GraphChoices::is_default",
        deserialize_with = "lenient_default"
    )]
    pub graph: GraphChoices,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl MapChoices {
    pub const POINTS: usize = 1_000;

    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Default for MapChoices {
    fn default() -> Self {
        Self {
            points: Self::POINTS,
            vector: None,
            color_by: None,
            view: ChartView::Map,
            graph: GraphChoices::default(),
            extra: Map::new(),
        }
    }
}

fn map_points() -> usize {
    MapChoices::POINTS
}

/// Which picture Visualize shows. A value this version cannot read is [`ChartView::Map`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChartView {
    #[default]
    Map,
    Graph,
}

impl ChartView {
    fn is_map(&self) -> bool {
        *self == Self::Map
    }
}

/// The choices of the graph; not its dots moved, the points added, the focus or the groups hidden.
/// A field this version cannot read takes its default; one it does not know is kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphChoices {
    /// 100, 300 or 500.
    #[serde(default = "graph_points", deserialize_with = "lenient_graph_points")]
    pub points: usize,
    /// Links each: 3, 5 or 10.
    #[serde(default = "graph_links", deserialize_with = "lenient_links")]
    pub links: usize,
    /// Tree instead of All.
    #[serde(
        default,
        skip_serializing_if = "is_false",
        deserialize_with = "lenient_flag"
    )]
    pub tree: bool,
    #[serde(
        default,
        skip_serializing_if = "DotSize::is_links_in",
        deserialize_with = "lenient_default"
    )]
    pub dot_size: DotSize,
    #[serde(
        default,
        skip_serializing_if = "GraphLabel::is_id",
        deserialize_with = "lenient_default"
    )]
    pub label: GraphLabel,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl GraphChoices {
    pub const POINTS: usize = 300;
    pub const LINKS: usize = 5;

    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Default for GraphChoices {
    fn default() -> Self {
        Self {
            points: Self::POINTS,
            links: Self::LINKS,
            tree: false,
            dot_size: DotSize::LinksIn,
            label: GraphLabel::Id,
            extra: Map::new(),
        }
    }
}

fn graph_points() -> usize {
    GraphChoices::POINTS
}

fn graph_links() -> usize {
    GraphChoices::LINKS
}

fn lenient_graph_points<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<usize, D::Error> {
    Ok(lenient(deserializer)?.unwrap_or(GraphChoices::POINTS))
}

fn lenient_links<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<usize, D::Error> {
    Ok(lenient(deserializer)?.unwrap_or(GraphChoices::LINKS))
}

/// Dot size of the graph. A value this version cannot read is [`DotSize::LinksIn`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DotSize {
    /// Bigger for points that more others name as near.
    #[default]
    LinksIn,
    Same,
}

impl DotSize {
    fn is_links_in(&self) -> bool {
        *self == Self::LinksIn
    }
}

/// What the labels of the graph say: `"id"`, `"none"` or `{"key": "name"}`. A value this
/// version cannot read is [`GraphLabel::Id`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GraphLabel {
    #[default]
    Id,
    None,
    Key(String),
}

impl GraphLabel {
    fn is_id(&self) -> bool {
        *self == Self::Id
    }
}

fn lenient_points<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<usize, D::Error> {
    Ok(lenient(deserializer)?.unwrap_or(MapChoices::POINTS))
}

fn lenient_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    Ok(lenient(deserializer)?.unwrap_or_default())
}

/// The key the points of a collection tab are sorted by, on the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionOrder {
    pub key: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub descending: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

fn lenient_text<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(lenient(deserializer)?.unwrap_or_default())
}

fn lenient_flag<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    Ok(lenient(deserializer)?.unwrap_or_default())
}

fn lenient_place<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<usize, D::Error> {
    Ok(lenient(deserializer)?.unwrap_or(usize::MAX))
}

/// What a table tab shows. A value this version cannot read is [`TablePage::Data`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TablePage {
    #[default]
    Data,
    Properties,
    Visual,
}

/// A part of Properties. A value this version cannot read is [`PropertiesPart::Columns`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PropertiesPart {
    #[default]
    Columns,
    Constraints,
    ForeignKeys,
    References,
    Indexes,
    Triggers,
    Ddl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub modified: SystemTime,
    pub len: u64,
}

impl FileStamp {
    pub fn of(metadata: &Metadata) -> io::Result<Self> {
        Ok(Self {
            modified: metadata.modified()?,
            len: metadata.len(),
        })
    }
}

/// The JSON form of a tab. Nanoseconds rather than a date: two saves within one second must
/// still differ.
#[derive(Serialize, Deserialize)]
struct RawTab {
    id: TabId,
    kind: RawKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    query: Option<QueryId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connection: Option<ConnectionId>,
    #[serde(default)]
    cursor: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    unsaved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file: Option<RawStamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relation: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    relation_kind: Option<RawRelationKind>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    page: Option<TablePage>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    part: Option<PropertiesPart>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    filter: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    order: Option<String>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum RawKind {
    Draft,
    Query,
    File,
    Table,
}

/// [`RelationKind`] in `workspace.json`; `qd-core` has no serde.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RawRelationKind {
    Table,
    View,
    MaterializedView,
    ForeignTable,
}

impl From<RawRelationKind> for RelationKind {
    fn from(raw: RawRelationKind) -> Self {
        match raw {
            RawRelationKind::Table => RelationKind::Table,
            RawRelationKind::View => RelationKind::View,
            RawRelationKind::MaterializedView => RelationKind::MaterializedView,
            RawRelationKind::ForeignTable => RelationKind::ForeignTable,
        }
    }
}

impl From<RelationKind> for RawRelationKind {
    fn from(kind: RelationKind) -> Self {
        match kind {
            RelationKind::Table => RawRelationKind::Table,
            RelationKind::View => RawRelationKind::View,
            RelationKind::MaterializedView => RawRelationKind::MaterializedView,
            RelationKind::ForeignTable => RawRelationKind::ForeignTable,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct RawStamp {
    modified_ns: u64,
    len: u64,
}

impl TryFrom<RawTab> for Tab {
    type Error = String;

    fn try_from(raw: RawTab) -> Result<Self, Self::Error> {
        let kind = match raw.kind {
            RawKind::Draft => TabKind::Draft {
                title: raw.title.ok_or("a draft tab needs `title`")?,
            },
            RawKind::Query => TabKind::Query {
                query: raw.query.ok_or("a query tab needs `query`")?,
            },
            RawKind::File => TabKind::File {
                path: raw.path.ok_or("a file tab needs `path`")?,
                unsaved: raw.unsaved,
                seen: raw.file.map(|stamp| FileStamp {
                    modified: UNIX_EPOCH + Duration::from_nanos(stamp.modified_ns),
                    len: stamp.len,
                }),
            },
            RawKind::Table => TabKind::Table {
                namespace: raw.namespace.ok_or("a table tab needs `namespace`")?,
                relation: raw.relation.ok_or("a table tab needs `relation`")?,
                relation_kind: raw
                    .relation_kind
                    .map_or(RelationKind::Table, RelationKind::from),
                page: raw.page.unwrap_or_default(),
                part: raw.part.unwrap_or_default(),
                filter: raw.filter.unwrap_or_default(),
                order: raw.order.unwrap_or_default(),
            },
        };
        Ok(Self {
            id: raw.id,
            kind,
            connection: raw.connection,
            cursor: raw.cursor,
            extra: raw.extra,
        })
    }
}

impl From<Tab> for RawTab {
    fn from(tab: Tab) -> Self {
        let mut raw = RawTab {
            id: tab.id,
            kind: RawKind::Draft,
            title: None,
            query: None,
            path: None,
            connection: tab.connection,
            cursor: tab.cursor,
            unsaved: false,
            file: None,
            namespace: None,
            relation: None,
            relation_kind: None,
            page: None,
            part: None,
            filter: None,
            order: None,
            extra: tab.extra,
        };
        match tab.kind {
            TabKind::Draft { title } => raw.title = Some(title),
            TabKind::Query { query } => {
                raw.kind = RawKind::Query;
                raw.query = Some(query);
            }
            TabKind::File {
                path,
                unsaved,
                seen,
            } => {
                raw.kind = RawKind::File;
                raw.path = Some(path);
                raw.unsaved = unsaved;
                raw.file = seen.map(|stamp| RawStamp {
                    modified_ns: stamp
                        .modified
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |since| {
                            u64::try_from(since.as_nanos()).unwrap_or(u64::MAX)
                        }),
                    len: stamp.len,
                });
            }
            TabKind::Table {
                namespace,
                relation,
                relation_kind,
                page,
                part,
                filter,
                order,
            } => {
                raw.kind = RawKind::Table;
                raw.namespace = Some(namespace);
                raw.relation = Some(relation);
                raw.relation_kind = Some(relation_kind.into());
                raw.page = Some(page);
                raw.part = Some(part);
                raw.filter = Some(filter).filter(|text| !text.is_empty());
                raw.order = Some(order).filter(|text| !text.is_empty());
            }
        }
        raw
    }
}

/// One app's hold on the workspace folder. While it lives, `workspace.lock` is locked, so a
/// second app gets [`StoreError::WorkspaceInUse`] instead of writing over this one's tabs.
#[derive(Debug)]
pub struct Workspace {
    dir: PathBuf,
    _lock: File,
}

impl Workspace {
    /// `<data_dir>/workspace` (see [`data_dir`]).
    pub fn open_default() -> Result<(Self, WorkspaceIndex), StoreError> {
        Self::open(data_dir()?.join("workspace"))
    }

    /// Locks the folder and reads `workspace.json`; no file yet is an empty workspace. A
    /// broken `workspace.json` is an error and every file stays as it is.
    pub fn open(dir: impl Into<PathBuf>) -> Result<(Self, WorkspaceIndex), StoreError> {
        let dir = dir.into();
        create_dir(&dir.join(TABS_DIR))?;
        let lock = hold_lock(&dir, LOCK_NAME)?;
        let index = read_json(&dir.join(INDEX_NAME), WORKSPACE_VERSION)?.unwrap_or_default();
        Ok((Self { dir, _lock: lock }, index))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn save_index(&self, index: &WorkspaceIndex) -> Result<(), StoreError> {
        let mut text = serde_json::to_string_pretty(index).expect("the index is plain JSON");
        text.push('\n');
        write_file(&self.dir.join(INDEX_NAME), &text)
    }

    pub fn save_tab(&self, id: TabId, text: &str) -> Result<(), StoreError> {
        write_file(&self.tab_path(id), text)
    }

    /// `None` when the tab has no file.
    pub fn read_tab(&self, id: TabId) -> Result<Option<String>, StoreError> {
        let path = self.tab_path(id);
        match fs::read_to_string(&path) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(StoreError::Io { path, source }),
        }
    }

    /// No file is not an error.
    pub fn remove_tab(&self, id: TabId) -> Result<(), StoreError> {
        let path = self.tab_path(id);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(StoreError::Io { path, source }),
        }
    }

    pub fn tab_path(&self, id: TabId) -> PathBuf {
        self.dir.join(TABS_DIR).join(format!("{id}.sql"))
    }
}
