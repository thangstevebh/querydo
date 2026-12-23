//! The queries the desktop app keeps for the user: `queries.json` and one `.sql` file per query, in
//! their own folder.

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::StoreError;
use crate::private::{create_dir, hold_lock, read_json, write_file};
use crate::store::ConnectionId;
use crate::workspace::{Tab, TabKind, Workspace, WorkspaceIndex, data_dir};

pub const QUERIES_VERSION: i64 = 1;
pub const MAX_QUERY_NAME_CHARS: usize = 128;

const INDEX_NAME: &str = "queries.json";
const LOCK_NAME: &str = "queries.lock";

/// Fixed for the life of a query; names its `.sql` file, so renaming moves nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct QueryId(Uuid);

impl QueryId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for QueryId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for QueryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.hyphenated().fmt(f)
    }
}

impl FromStr for QueryId {
    type Err = uuid::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(text).map(Self)
    }
}

/// A query as `queries.json` lists it. Keys this version does not know are kept when it is
/// saved again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RawQuery", into = "RawQuery")]
pub struct SavedQuery {
    pub id: QueryId,
    /// Need not be unique: a query is known by its id.
    pub name: String,
    /// The `id` of a saved connection. It may name a connection deleted since; the app shows such a
    /// query under No Connection.
    pub connection: Option<ConnectionId>,
    pub created: SystemTime,
    /// When its text last changed. Renaming or moving it to another connection does not count.
    pub modified: SystemTime,
    /// Its text is empty or only white space: the tab of a query not written yet. Not kept in
    /// `queries.json`; read from the file when the store opens.
    pub blank: bool,
    extra: Map<String, Value>,
}

/// Milliseconds since 1970 rather than a date: no date library, and enough to sort by.
#[derive(Serialize, Deserialize)]
struct RawQuery {
    id: QueryId,
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connection: Option<ConnectionId>,
    #[serde(default)]
    created_ms: u64,
    #[serde(default)]
    modified_ms: u64,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl TryFrom<RawQuery> for SavedQuery {
    type Error = String;

    fn try_from(raw: RawQuery) -> Result<Self, Self::Error> {
        Ok(Self {
            id: raw.id,
            name: raw.name,
            connection: raw.connection,
            created: UNIX_EPOCH + Duration::from_millis(raw.created_ms),
            modified: UNIX_EPOCH + Duration::from_millis(raw.modified_ms),
            blank: false,
            extra: raw.extra,
        })
    }
}

impl From<SavedQuery> for RawQuery {
    fn from(query: SavedQuery) -> Self {
        Self {
            id: query.id,
            name: query.name,
            connection: query.connection,
            created_ms: millis(query.created),
            modified_ms: millis(query.modified),
            extra: query.extra,
        }
    }
}

fn millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

/// To the millisecond, so a time reads back as it was written.
fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(millis(SystemTime::now()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Index {
    version: i64,
    #[serde(default)]
    queries: Vec<SavedQuery>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl Default for Index {
    fn default() -> Self {
        Self {
            version: QUERIES_VERSION,
            queries: Vec::new(),
            extra: Map::new(),
        }
    }
}

impl Index {
    fn find(&self, id: QueryId) -> Result<usize, StoreError> {
        self.queries
            .iter()
            .position(|query| query.id == id)
            .ok_or(StoreError::QueryNotFound(id))
    }
}

/// The rules for the name of a query.
pub fn check_query_name(name: &str) -> Result<(), StoreError> {
    let problem = if name.is_empty() {
        Some("must not be empty")
    } else if name.trim() != name {
        Some("must not start or end with a space")
    } else if name.chars().count() > MAX_QUERY_NAME_CHARS {
        Some("must be at most 128 characters long")
    } else if name.chars().any(char::is_control) {
        Some("must not hold control characters")
    } else {
        None
    };
    problem.map_or(Ok(()), |problem| Err(StoreError::InvalidQueryName(problem)))
}

/// One app's hold on the query folder, like [`Workspace`]: while it lives, `queries.lock` is
/// locked. Every change writes the `.sql` file, then `queries.json`, each through a temporary
/// file. `Send + Sync`: calls from several threads take turns.
#[derive(Debug)]
pub struct QueryStore {
    dir: PathBuf,
    index: Mutex<Index>,
    _lock: File,
}

impl QueryStore {
    /// `<data_dir>/queries` (see [`data_dir`]).
    pub fn open_default() -> Result<Self, StoreError> {
        Self::open(data_dir()?.join("queries"))
    }

    /// Locks the folder and reads `queries.json`; no file yet is an empty store. A broken
    /// `queries.json` is an error and every file stays as it is.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let dir = dir.into();
        create_dir(&dir)?;
        let lock = hold_lock(&dir, LOCK_NAME)?;
        let mut index: Index =
            read_json(&dir.join(INDEX_NAME), QUERIES_VERSION)?.unwrap_or_default();
        // Two entries with one id share one file: the first one stands for both.
        let mut seen = HashSet::new();
        index.queries.retain(|query| seen.insert(query.id));
        for query in &mut index.queries {
            query.blank = blank_file(&text_path(&dir, query.id));
        }
        Ok(Self {
            dir,
            index: Mutex::new(index),
            _lock: lock,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn text_path(&self, id: QueryId) -> PathBuf {
        text_path(&self.dir, id)
    }

    /// The query changed last first.
    pub fn list(&self) -> Vec<SavedQuery> {
        let mut queries = self.index().queries.clone();
        queries.sort_by(|a, b| {
            b.modified
                .cmp(&a.modified)
                .then(b.created.cmp(&a.created))
                .then(a.id.cmp(&b.id))
        });
        queries
    }

    pub fn get(&self, id: QueryId) -> Option<SavedQuery> {
        let index = self.index();
        index.queries.iter().find(|query| query.id == id).cloned()
    }

    /// The queries with text on `connection`: what deleting it moves to No Connection.
    pub fn count_for(&self, connection: ConnectionId) -> usize {
        self.index()
            .queries
            .iter()
            .filter(|query| query.connection == Some(connection) && !query.blank)
            .count()
    }

    /// The caller picks the `id`, so a new tab knows its query before the files are written
    /// off the app's main thread. An `id` already in the store is refused and nothing changes.
    pub fn create(
        &self,
        id: QueryId,
        name: &str,
        connection: Option<ConnectionId>,
        text: &str,
    ) -> Result<SavedQuery, StoreError> {
        check_query_name(name)?;
        let time = now();
        let query = SavedQuery {
            id,
            name: name.to_owned(),
            connection,
            created: time,
            modified: time,
            blank: is_blank(text),
            extra: Map::new(),
        };
        let mut index = self.index();
        if index.find(id).is_ok() {
            return Err(StoreError::QueryExists(id));
        }
        let path = self.text_path(query.id);
        write_file(&path, text)?;
        let mut next = index.clone();
        next.queries.push(query.clone());
        if let Err(error) = self.save_index(&next) {
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        *index = next;
        Ok(query)
    }

    /// An empty string when the query has no file.
    pub fn read_text(&self, id: QueryId) -> Result<String, StoreError> {
        let index = self.index();
        index.find(id)?;
        let path = self.text_path(id);
        match fs::read_to_string(&path) {
            Ok(text) => Ok(text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            Err(source) => Err(StoreError::Io { path, source }),
        }
    }

    /// Writes nothing, and keeps `modified`, when the text is the same.
    pub fn save_text(&self, id: QueryId, text: &str) -> Result<SavedQuery, StoreError> {
        let mut index = self.index();
        let at = index.find(id)?;
        let path = self.text_path(id);
        if fs::read(&path).is_ok_and(|old| old == text.as_bytes()) {
            return Ok(index.queries[at].clone());
        }
        write_file(&path, text)?;
        let mut next = index.clone();
        let query = &mut next.queries[at];
        query.modified = now();
        query.blank = is_blank(text);
        let query = query.clone();
        self.save_index(&next)?;
        *index = next;
        Ok(query)
    }

    pub fn rename(&self, id: QueryId, name: &str) -> Result<SavedQuery, StoreError> {
        check_query_name(name)?;
        self.change(id, |query| query.name = name.to_owned())
    }

    /// Changing the connection of a query's tab moves the query to the other connection.
    pub fn set_connection(
        &self,
        id: QueryId,
        connection: Option<ConnectionId>,
    ) -> Result<SavedQuery, StoreError> {
        self.change(id, |query| query.connection = connection)
    }

    /// Removes the text first, so a crash before `queries.json` is written leaves a blank
    /// query rather than the text. `false` when there is no such query.
    pub fn delete(&self, id: QueryId) -> Result<bool, StoreError> {
        let mut index = self.index();
        let Ok(at) = index.find(id) else {
            return Ok(false);
        };
        let path = self.text_path(id);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(StoreError::Io { path, source }),
        }
        let mut next = index.clone();
        next.queries.remove(at);
        if let Err(error) = self.save_index(&next) {
            index.queries[at].blank = true;
            return Err(error);
        }
        *index = next;
        Ok(true)
    }

    /// Turns every draft tab of `index` into a query of this store with the tab's id, title,
    /// connection and text, then saves `index` and removes the drafts' text files. Returns how many
    /// drafts it moved.
    ///
    /// Safe to run again after a crash: a query written before it keeps its id, so it is
    /// written over, not added twice. On an error `index` is as it was and no draft file is
    /// removed.
    pub fn move_drafts(
        &self,
        workspace: &Workspace,
        index: &mut WorkspaceIndex,
    ) -> Result<usize, StoreError> {
        let mut queries = self.index();
        let mut next = queries.clone();
        let mut tabs = index.tabs.clone();
        let mut moved = 0;
        for tab in &mut tabs {
            let TabKind::Draft { title } = &tab.kind else {
                continue;
            };
            let id = QueryId(tab.id.uuid());
            let (text, time) = draft_text(workspace, tab)?;
            write_file(&self.text_path(id), &text)?;
            let query = SavedQuery {
                id,
                name: title.clone(),
                connection: tab.connection,
                created: time,
                modified: time,
                blank: std::str::from_utf8(&text).is_ok_and(is_blank),
                extra: Map::new(),
            };
            match next.queries.iter_mut().find(|old| old.id == id) {
                Some(old) => *old = query,
                None => next.queries.push(query),
            }
            tab.kind = TabKind::Query { query: id };
            moved += 1;
        }
        if moved > 0 {
            self.save_index(&next)?;
            *queries = next;
            let mut saved = index.clone();
            saved.tabs = tabs;
            workspace.save_index(&saved)?;
            *index = saved;
        }
        for tab in &index.tabs {
            if matches!(tab.kind, TabKind::Query { .. }) {
                // Left by a run that stopped after saving the index; tried again next time.
                let _ = workspace.remove_tab(tab.id);
            }
        }
        Ok(moved)
    }

    fn change(
        &self,
        id: QueryId,
        edit: impl FnOnce(&mut SavedQuery),
    ) -> Result<SavedQuery, StoreError> {
        let mut index = self.index();
        let at = index.find(id)?;
        let mut next = index.clone();
        edit(&mut next.queries[at]);
        let query = next.queries[at].clone();
        if query != index.queries[at] {
            self.save_index(&next)?;
            *index = next;
        }
        Ok(query)
    }

    fn index(&self) -> MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn save_index(&self, index: &Index) -> Result<(), StoreError> {
        let mut text = serde_json::to_string_pretty(index).expect("the index is plain JSON");
        text.push('\n');
        write_file(&self.dir.join(INDEX_NAME), text)
    }
}

fn text_path(dir: &Path, id: QueryId) -> PathBuf {
    dir.join(format!("{id}.sql"))
}

fn is_blank(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

/// A file that cannot be read is not blank: its text may still be there.
fn blank_file(path: &Path) -> bool {
    match fs::read(path) {
        Ok(bytes) => std::str::from_utf8(&bytes).is_ok_and(is_blank),
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

/// The bytes of a draft as they are, even when not UTF-8, so nothing is lost; and when they
/// last changed, as the query's times.
fn draft_text(workspace: &Workspace, tab: &Tab) -> Result<(Vec<u8>, SystemTime), StoreError> {
    let path = workspace.tab_path(tab.id);
    let read = File::open(&path).and_then(|mut file| {
        let modified = file.metadata()?.modified()?;
        let mut bytes = Vec::new();
        io::Read::read_to_end(&mut file, &mut bytes)?;
        Ok((bytes, modified))
    });
    match read {
        Ok((bytes, modified)) => Ok((bytes, UNIX_EPOCH + Duration::from_millis(millis(modified)))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok((Vec::new(), now())),
        Err(source) => Err(StoreError::Io { path, source }),
    }
}
