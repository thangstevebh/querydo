//! The desktop app's query history in `history.sqlite`. The CLI keeps none.

use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use qd_core::{CollectionName, Database, DocumentOrder, PointId, PointOrder, Similar};
use rusqlite::types::Type;
use rusqlite::{Connection, Row, TransactionBehavior, params};
use serde_json::{Map, Value, json};

use crate::file::{database_named, kind_name};
use crate::private::create_dir;
use crate::{ConnectionId, StoreError, data_dir};

/// The format of `history.sqlite`, kept in `pragma user_version`.
pub const HISTORY_VERSION: i64 = 2;
/// Newest entries kept.
pub const HISTORY_KEEP: u64 = 100_000;
/// Entries a search returns at most unless `HistoryQuery::limit` says otherwise.
pub const HISTORY_PAGE: usize = 200;
/// Longer statements are recorded without their text.
pub const MAX_SAVED_SQL_BYTES: usize = 256 * 1024;
const MAX_ERROR_CHARS: usize = 500;
const PRUNE_EVERY: i64 = 1_000;
const FILE_NAME: &str = "history.sqlite";

const SCHEMA: &str = "
create table entries (
  id integer primary key,
  connection_id text not null,
  connection_name text not null,
  db_kind text not null,
  started_at integer not null,
  duration_ms integer not null,
  status text not null,
  row_count integer,
  error text,
  sql text,
  omitted text,
  sql_bytes integer not null,
  script_run integer,
  kind text not null default 'statement'
);
create index entries_time on entries (started_at);
create index entries_connection_time on entries (connection_id, started_at);
";

/// Version 1 to 2: entries before it are statements.
const ADD_KIND: &str = "alter table entries add column kind text not null default 'statement';";

const KNOWN_KINDS: &str = "'statement', 'import', 'copy', 'points', 'documents', 'documents_write'";

const COLUMNS: &str = "id, connection_id, connection_name, db_kind, started_at, duration_ms, \
     status, row_count, error, sql, omitted, sql_bytes, script_run, kind";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EntryId(i64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Error,
    Cancelled,
}

/// What an entry records.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EntryKind {
    #[default]
    Statement,
    /// A whole CSV import; its text is one comment line, as `-- Import a.csv into t · 3 rows`.
    Import,
    /// A whole Copy Tables, at the target connection; its text is one comment line, as
    /// `-- Copy 2 tables from a (public) into public: t, u · 10 rows`.
    Copy,
    /// A read of points with a filter, or a search for similar points; its text is
    /// [`PointsRead::text`].
    Points,
    /// A read of documents with a condition, an order or a pipeline; its text is
    /// [`DocumentsRead::text`].
    Documents,
    /// One command that changed documents, or a whole run of one that changes many of them; its text
    /// is [`DocumentsWrite::text`].
    DocumentsWrite,
}

/// Why an entry has no text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Omitted {
    /// It may hold a password. The error line is dropped too.
    Password,
    /// Longer than `MAX_SAVED_SQL_BYTES`.
    TooLong,
}

/// A read of points the history keeps: what the collection tab needs to fill its conditions again.
#[derive(Debug, Clone, PartialEq)]
pub struct PointsRead {
    pub collection: String,
    /// As the JSON tab showed it, kept as it was typed.
    pub filter: Option<String>,
    pub order: Option<PointOrder>,
    pub similar: Option<Similar>,
    /// A Run of Visualize, not a list of points.
    pub visualize: bool,
}

impl PointsRead {
    /// The entry's text: one line of JSON with the collection, the sort and the search, then
    /// the filter as it was typed, so that a search of the history finds its words.
    pub fn text(&self) -> String {
        let mut head = Map::new();
        head.insert("collection".into(), self.collection.clone().into());
        if let Some(order) = &self.order {
            head.insert(
                "sort".into(),
                json!({ "key": order.key, "descending": order.descending }),
            );
        }
        if let Some(similar) = &self.similar {
            let to = match &similar.to {
                PointId::Number(number) => Value::from(*number),
                PointId::Uuid(uuid) => Value::from(uuid.clone()),
            };
            head.insert(
                "similar".into(),
                json!({
                    "to": to,
                    "vector": similar.vector,
                    "limit": similar.limit,
                    "exact": similar.exact,
                }),
            );
        }
        if self.visualize {
            head.insert("visualize".into(), true.into());
        }
        let mut text = Value::Object(head).to_string();
        if let Some(filter) = &self.filter {
            text.push('\n');
            text.push_str(filter);
        }
        text
    }

    /// `None` when `text` is not one; names a later querydo adds to the first line are left
    /// out.
    pub fn parse(text: &str) -> Option<Self> {
        let (head, filter) = match text.split_once('\n') {
            Some((head, filter)) => (head, Some(filter.to_owned())),
            None => (text, None),
        };
        let head: Map<String, Value> = serde_json::from_str(head).ok()?;
        let collection = head.get("collection")?.as_str()?.to_owned();
        let order = match head.get("sort") {
            None => None,
            Some(sort) => Some(PointOrder {
                key: sort.get("key")?.as_str()?.to_owned(),
                descending: sort.get("descending")?.as_bool()?,
            }),
        };
        let similar = match head.get("similar") {
            None => None,
            Some(similar) => Some(Similar {
                to: match similar.get("to")? {
                    Value::Number(number) => PointId::Number(number.as_u64()?),
                    Value::String(uuid) => PointId::parse(uuid)?,
                    _ => return None,
                },
                vector: match similar.get("vector")? {
                    Value::Null => None,
                    vector => Some(vector.as_str()?.to_owned()),
                },
                limit: usize::try_from(similar.get("limit")?.as_u64()?).ok()?,
                exact: similar.get("exact")?.as_bool()?,
            }),
        };
        let visualize = match head.get("visualize") {
            None => false,
            Some(visualize) => visualize.as_bool()?,
        };
        Some(Self {
            collection,
            filter,
            order,
            similar,
            visualize,
        })
    }
}

/// A read of documents the history keeps: what the collection tab needs to ask it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentsRead {
    pub name: CollectionName,
    pub asked: DocumentsAsked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentsAsked {
    Filter {
        /// Kept as it was typed.
        filter: Option<String>,
        order: Vec<DocumentOrder>,
    },
    Pipeline {
        /// Kept as it was typed, the stages after `up_to` too.
        stages: String,
        /// Only this many of the stages were run; `None` for all.
        up_to: Option<usize>,
    },
}

impl DocumentsRead {
    /// Nothing but a look at the collection, which the history does not keep.
    pub fn is_plain(&self) -> bool {
        match &self.asked {
            DocumentsAsked::Filter { filter, order } => filter.is_none() && order.is_empty(),
            DocumentsAsked::Pipeline { .. } => false,
        }
    }

    /// The entry's text: one line of JSON with the database, the collection and the order, then the
    /// condition or the pipeline as it was typed, so that a search of the history finds its words.
    pub fn text(&self) -> String {
        let mut head = Map::new();
        head.insert("database".into(), self.name.database.clone().into());
        head.insert("collection".into(), self.name.collection.clone().into());
        let typed = match &self.asked {
            DocumentsAsked::Filter { filter, order } => {
                if !order.is_empty() {
                    let order = order
                        .iter()
                        .map(|by| json!({ "key": by.path, "descending": by.descending }));
                    head.insert("sort".into(), order.collect());
                }
                filter.as_ref()
            }
            DocumentsAsked::Pipeline { stages, up_to } => {
                head.insert("pipeline".into(), true.into());
                if let Some(up_to) = up_to {
                    head.insert("up_to".into(), (*up_to).into());
                }
                Some(stages)
            }
        };
        let mut text = Value::Object(head).to_string();
        if let Some(typed) = typed {
            text.push('\n');
            text.push_str(typed);
        }
        text
    }

    /// `None` when `text` is not one; names a later querydo adds to the first line are left
    /// out.
    pub fn parse(text: &str) -> Option<Self> {
        let (head, typed) = match text.split_once('\n') {
            Some((head, typed)) => (head, Some(typed.to_owned())),
            None => (text, None),
        };
        let head: Map<String, Value> = serde_json::from_str(head).ok()?;
        let name = |key: &str| head.get(key)?.as_str();
        let name = CollectionName::new(name("database")?, name("collection")?);
        let asked = match head.get("pipeline") {
            Some(pipeline) if pipeline.as_bool()? => DocumentsAsked::Pipeline {
                stages: typed?,
                up_to: match head.get("up_to") {
                    None => None,
                    Some(up_to) => Some(usize::try_from(up_to.as_u64()?).ok()?),
                },
            },
            _ => DocumentsAsked::Filter {
                filter: typed,
                order: match head.get("sort") {
                    None => Vec::new(),
                    Some(sort) => sort
                        .as_array()?
                        .iter()
                        .map(order_of)
                        .collect::<Option<_>>()?,
                },
            },
        };
        Some(Self { name, asked })
    }
}

/// A command that changed documents, as it was shown before it was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentsWrite {
    pub name: CollectionName,
    pub command: String,
    /// A run over every document that a filter keeps.
    pub bulk: Option<BulkWrite>,
    /// It made or dropped an index, and changed no document itself.
    pub index: Option<IndexWrite>,
    /// It made or dropped the collection itself, or the view.
    pub whole: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexWrite {
    /// The server was still building it when the app stopped hearing of it.
    pub goes_on: bool,
}

/// What a run over many documents was to do; how far it came is the row count of its entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BulkWrite {
    /// It deleted them; else it updated them.
    pub deletes: bool,
    /// The documents the user agreed to.
    pub of: u64,
}

impl DocumentsWrite {
    /// The entry's text: one line of JSON with the database and the collection, then the command.
    pub fn text(&self) -> String {
        let mut head = json!({
            "database": self.name.database,
            "collection": self.name.collection,
        });
        if let Some(bulk) = self.bulk {
            let work = if bulk.deletes { "delete" } else { "update" };
            head["bulk"] = json!({ "work": work, "of": bulk.of });
        }
        if let Some(index) = self.index {
            head["index"] = json!({ "goes_on": index.goes_on });
        }
        if self.whole {
            head["whole"] = json!(true);
        }
        format!("{head}\n{}", self.command)
    }

    /// `None` when `text` is not one; names a later querydo adds to the first line are left
    /// out.
    pub fn parse(text: &str) -> Option<Self> {
        let (head, command) = text.split_once('\n')?;
        let head: Map<String, Value> = serde_json::from_str(head).ok()?;
        let name = |key: &str| head.get(key)?.as_str();
        let bulk = head.get("bulk").and_then(|bulk| {
            let deletes = match bulk.get("work")?.as_str()? {
                "delete" => true,
                "update" => false,
                _ => return None,
            };
            let of = bulk.get("of")?.as_u64()?;
            Some(BulkWrite { deletes, of })
        });
        let index = head.get("index").and_then(|index| {
            let goes_on = index.get("goes_on")?.as_bool()?;
            Some(IndexWrite { goes_on })
        });
        let whole = head.get("whole").and_then(Value::as_bool);
        Some(Self {
            name: CollectionName::new(name("database")?, name("collection")?),
            command: command.to_owned(),
            bulk,
            index,
            whole: whole.unwrap_or_default(),
        })
    }
}

fn order_of(sort: &Value) -> Option<DocumentOrder> {
    let path = sort.get("key")?.as_array()?.iter();
    let path: Vec<String> = path
        .map(|name| name.as_str().map(str::to_owned))
        .collect::<Option<_>>()?;
    (!path.is_empty()).then_some(DocumentOrder {
        path,
        descending: sort.get("descending")?.as_bool()?,
    })
}

/// A statement that reached its end: done, failed or cancelled.
#[derive(Debug, Clone)]
pub struct NewEntry {
    pub connection_id: ConnectionId,
    /// The name at the time, shown once the connection is deleted.
    pub connection_name: String,
    pub db_kind: Database,
    pub started_at: SystemTime,
    pub duration: Duration,
    pub status: Status,
    /// Rows read, or rows changed; `None` when the server does not say.
    pub row_count: Option<u64>,
    /// The error code and message; only the first line is kept, at most 500 characters.
    pub error: Option<String>,
    pub sql: String,
    /// The same value for the statements of one Run Script.
    pub script_run: Option<i64>,
    pub kind: EntryKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: EntryId,
    pub connection_id: ConnectionId,
    pub connection_name: String,
    pub db_kind: Database,
    /// To the millisecond.
    pub started_at: SystemTime,
    pub duration: Duration,
    pub status: Status,
    pub row_count: Option<u64>,
    pub error: Option<String>,
    pub sql: Option<String>,
    pub omitted: Option<Omitted>,
    pub sql_bytes: u64,
    pub script_run: Option<i64>,
    pub kind: EntryKind,
}

impl Entry {
    /// Where the next page of the same search starts.
    pub fn cursor(&self) -> Cursor {
        Cursor {
            started_at: millis(self.started_at),
            id: self.id.0,
        }
    }
}

/// Newest first: entries after this one in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    started_at: i64,
    id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryQuery {
    /// Entries whose text contains it, ignoring the case of ASCII letters. Empty: every entry,
    /// those without text included.
    pub text: String,
    pub connection: Option<ConnectionId>,
    /// Entries started at or after it.
    pub since: Option<SystemTime>,
    /// Entries of these kinds; empty for every kind.
    pub kinds: Vec<EntryKind>,
    /// `Entry::cursor` of the last entry already shown.
    pub after: Option<Cursor>,
    pub limit: usize,
}

impl Default for HistoryQuery {
    fn default() -> Self {
        Self {
            text: String::new(),
            connection: None,
            since: None,
            kinds: Vec::new(),
            after: None,
            limit: HISTORY_PAGE,
        }
    }
}

/// A connection that has entries, deleted or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryConnection {
    pub id: ConnectionId,
    /// The name in its latest entry.
    pub name: String,
    pub db_kind: Database,
    pub entries: u64,
}

/// One SQLite connection behind a mutex, so any blocking thread may call it.
pub struct HistoryStore {
    path: PathBuf,
    connection: Mutex<Connection>,
    keep: u64,
}

impl HistoryStore {
    /// `history.sqlite` in `data_dir()`.
    pub fn open_default() -> Result<Self, StoreError> {
        Self::open(data_dir()?.join(FILE_NAME))
    }

    /// Creates the file (`0600`, in a `0700` folder) when missing. A file from a newer
    /// querydo, or one that is not a history, is an error and is left as it is.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        Self::open_keeping(path.into(), HISTORY_KEEP)
    }

    fn open_keeping(path: PathBuf, keep: u64) -> Result<Self, StoreError> {
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            create_dir(dir)?;
        }
        // SQLite gives the -wal and -shm files the mode of the database file.
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .map_err(|source| StoreError::Io {
                path: path.clone(),
                source,
            })?;
        let fail = |source: rusqlite::Error| history_error(&path, source);
        let mut connection = Connection::open(&path).map_err(fail)?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(fail)?;
        // Read before anything is written: switching to WAL rewrites the header.
        let (found, tables): (i64, i64) = connection
            .query_row(
                "select (select user_version from pragma_user_version), \
                 (select count(*) from sqlite_schema)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(fail)?;
        if found > HISTORY_VERSION {
            return Err(StoreError::NewerHistory { path, found });
        }
        if found == 0 && tables > 0 {
            return Err(StoreError::History {
                path,
                message: "not a querydo history".to_owned(),
            });
        }
        let mode: String = connection
            .query_row("pragma journal_mode = wal", [], |row| row.get(0))
            .map_err(fail)?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(StoreError::History {
                path,
                message: format!("the journal mode stays {mode}"),
            });
        }
        connection
            .execute_batch("pragma synchronous = normal; pragma secure_delete = on;")
            .map_err(fail)?;
        if found < HISTORY_VERSION {
            prepare_schema(&mut connection).map_err(fail)?;
        }
        Ok(Self {
            path,
            connection: Mutex::new(connection),
            keep,
        })
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn fail(&self) -> impl Fn(rusqlite::Error) -> StoreError + '_ {
        |source| history_error(&self.path, source)
    }

    /// A statement or a command that changed documents is not kept when it names a password, and no
    /// text longer than `MAX_SAVED_SQL_BYTES` is.
    pub fn record(&self, entry: NewEntry) -> Result<EntryId, StoreError> {
        let password = match entry.db_kind.sql() {
            Some(kind) => qd_sql::contains_password(&entry.sql, kind),
            None => entry.kind == EntryKind::DocumentsWrite && qd_sql::names_password(&entry.sql),
        };
        let sql_bytes = entry.sql.len() as u64;
        let (sql, omitted) = if password {
            (None, Some(Omitted::Password))
        } else if entry.sql.len() > MAX_SAVED_SQL_BYTES {
            (None, Some(Omitted::TooLong))
        } else {
            (Some(entry.sql), None)
        };
        let error = entry
            .error
            .filter(|_| !password)
            .map(|error| first_line(&error));
        let connection = self.lock();
        connection
            .prepare_cached(
                "insert into entries (connection_id, connection_name, db_kind, started_at, \
                 duration_ms, status, row_count, error, sql, omitted, sql_bytes, script_run, \
                 kind) values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            )
            .and_then(|mut insert| {
                insert.execute(params![
                    entry.connection_id.to_string(),
                    entry.connection_name,
                    kind_name(entry.db_kind),
                    millis(entry.started_at),
                    clamp(entry.duration.as_millis()),
                    status_name(entry.status),
                    entry.row_count.map(clamp),
                    error,
                    sql,
                    omitted.map(omitted_name),
                    clamp(sql_bytes),
                    entry.script_run,
                    entry_kind_name(entry.kind),
                ])
            })
            .map_err(self.fail())?;
        let id = connection.last_insert_rowid();
        if id % PRUNE_EVERY == 0 {
            connection
                .execute(
                    "delete from entries where id in (select id from entries \
                     order by started_at desc, id desc limit -1 offset ?1)",
                    [clamp(self.keep)],
                )
                .map_err(self.fail())?;
        }
        Ok(EntryId(id))
    }

    /// Newest first: by start time, then by the order they were recorded.
    pub fn search(&self, query: &HistoryQuery) -> Result<Vec<Entry>, StoreError> {
        // A later querydo may record kinds or databases this one does not know: their entries are
        // left out here, so that one of them neither fails the list nor shortens a page.
        let mut sql = format!(
            "select {COLUMNS} from entries where kind in ({KNOWN_KINDS}) and db_kind in ({})",
            known_databases()
        );
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if !query.text.is_empty() {
            sql.push_str(" and sql like ? escape '\\'");
            values.push(format!("%{}%", escape_like(&query.text)).into());
        }
        if let Some(connection) = query.connection {
            sql.push_str(" and connection_id = ?");
            values.push(connection.to_string().into());
        }
        if let Some(since) = query.since {
            sql.push_str(" and started_at >= ?");
            values.push(millis(since).into());
        }
        if !query.kinds.is_empty() {
            let places = vec!["?"; query.kinds.len()].join(", ");
            sql.push_str(&format!(" and kind in ({places})"));
            let kinds = query.kinds.iter();
            values.extend(kinds.map(|kind| entry_kind_name(*kind).to_owned().into()));
        }
        if let Some(after) = query.after {
            sql.push_str(" and (started_at < ? or (started_at = ? and id < ?))");
            values.push(after.started_at.into());
            values.push(after.started_at.into());
            values.push(after.id.into());
        }
        sql.push_str(" order by started_at desc, id desc limit ?");
        values.push(clamp(query.limit).into());
        let connection = self.lock();
        let mut statement = connection.prepare_cached(&sql).map_err(self.fail())?;
        statement
            .query_map(rusqlite::params_from_iter(values), read_entry)
            .and_then(Iterator::collect)
            .map_err(self.fail())
    }

    /// Entries of one connection, or of all.
    pub fn count(&self, connection: Option<ConnectionId>) -> Result<u64, StoreError> {
        let count: i64 = self
            .lock()
            .query_row(
                "select count(*) from entries where ?1 is null or connection_id = ?1",
                [connection.map(|id| id.to_string())],
                |row| row.get(0),
            )
            .map_err(self.fail())?;
        Ok(count as u64)
    }

    /// The most recently used first.
    pub fn connections(&self) -> Result<Vec<HistoryConnection>, StoreError> {
        // SQLite takes the bare columns from the row that has the max(); entries left out of
        // search() are left out here too.
        let sql = format!(
            "select connection_id, connection_name, db_kind, max(started_at), count(*) \
             from entries where kind in ({KNOWN_KINDS}) and db_kind in ({}) \
             group by connection_id order by max(started_at) desc",
            known_databases()
        );
        let connection = self.lock();
        let mut statement = connection.prepare_cached(&sql).map_err(self.fail())?;
        statement
            .query_map([], |row| {
                Ok(HistoryConnection {
                    id: parse(row, 0, "connection_id", |text| text.parse().ok())?,
                    name: row.get(1)?,
                    db_kind: parse(row, 2, "db_kind", database_named)?,
                    entries: row.get::<_, i64>(4)? as u64,
                })
            })
            .and_then(Iterator::collect)
            .map_err(self.fail())
    }

    /// Whether there was such an entry. Its text does not stay on disk.
    pub fn delete(&self, id: EntryId) -> Result<bool, StoreError> {
        let connection = self.lock();
        let deleted = connection
            .execute("delete from entries where id = ?1", [id.0])
            .and_then(|deleted| truncate_wal(&connection).map(|()| deleted))
            .map_err(self.fail())?;
        Ok(deleted > 0)
    }

    /// The entries of one connection, or all of them; returns how many went.
    pub fn clear(&self, connection: Option<ConnectionId>) -> Result<u64, StoreError> {
        let guard = self.lock();
        let deleted = guard
            .execute(
                "delete from entries where ?1 is null or connection_id = ?1",
                [connection.map(|id| id.to_string())],
            )
            .and_then(|deleted| truncate_wal(&guard).map(|()| deleted))
            .map_err(self.fail())?;
        Ok(deleted as u64)
    }
}

fn prepare_schema(connection: &mut Connection) -> rusqlite::Result<()> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Another querydo may have made or upgraded it since the first look.
    let version: i64 = transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match version {
        0 => transaction.execute_batch(SCHEMA)?,
        1 => transaction.execute_batch(ADD_KIND)?,
        _ => return Ok(()),
    }
    transaction.pragma_update(None, "user_version", HISTORY_VERSION)?;
    transaction.commit()
}

/// The WAL keeps old frames, with the text as it was before the delete, until a checkpoint.
fn truncate_wal(connection: &Connection) -> rusqlite::Result<()> {
    connection.query_row("pragma wal_checkpoint(truncate)", [], |_| Ok(()))
}

/// SQLite messages name tables and columns, never the values bound to a statement.
fn history_error(path: &Path, source: rusqlite::Error) -> StoreError {
    StoreError::History {
        path: path.to_owned(),
        message: source.to_string(),
    }
}

fn read_entry(row: &Row<'_>) -> rusqlite::Result<Entry> {
    let omitted: Option<String> = row.get(10)?;
    Ok(Entry {
        id: EntryId(row.get(0)?),
        connection_id: parse(row, 1, "connection_id", |text| text.parse().ok())?,
        connection_name: row.get(2)?,
        db_kind: parse(row, 3, "db_kind", database_named)?,
        started_at: UNIX_EPOCH + Duration::from_millis(row.get::<_, i64>(4)?.max(0) as u64),
        duration: Duration::from_millis(row.get::<_, i64>(5)?.max(0) as u64),
        status: parse(row, 6, "status", parse_status)?,
        row_count: row.get::<_, Option<i64>>(7)?.map(|n| n.max(0) as u64),
        error: row.get(8)?,
        sql: row.get(9)?,
        omitted: match omitted {
            None => None,
            Some(_) => Some(parse(row, 10, "omitted", parse_omitted)?),
        },
        sql_bytes: row.get::<_, i64>(11)?.max(0) as u64,
        script_run: row.get(12)?,
        kind: parse(row, 13, "kind", parse_entry_kind)?,
    })
}

fn parse<T>(
    row: &Row<'_>,
    index: usize,
    column: &str,
    parse: impl FnOnce(&str) -> Option<T>,
) -> rusqlite::Result<T> {
    let text: String = row.get(index)?;
    parse(&text).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            Type::Text,
            format!("`{column}` holds a value this querydo does not know").into(),
        )
    })
}

fn millis(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| clamp(since.as_millis()))
}

fn clamp<N: TryInto<i64>>(n: N) -> i64 {
    n.try_into().unwrap_or(i64::MAX)
}

fn first_line(error: &str) -> String {
    error
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(MAX_ERROR_CHARS)
        .collect()
}

fn escape_like(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '%' | '_' | '\\') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

fn known_databases() -> String {
    Database::ALL
        .into_iter()
        .map(|database| format!("'{}'", kind_name(database)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn entry_kind_name(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::Statement => "statement",
        EntryKind::Import => "import",
        EntryKind::Copy => "copy",
        EntryKind::Points => "points",
        EntryKind::Documents => "documents",
        EntryKind::DocumentsWrite => "documents_write",
    }
}

fn parse_entry_kind(text: &str) -> Option<EntryKind> {
    match text {
        "statement" => Some(EntryKind::Statement),
        "import" => Some(EntryKind::Import),
        "copy" => Some(EntryKind::Copy),
        "points" => Some(EntryKind::Points),
        "documents" => Some(EntryKind::Documents),
        "documents_write" => Some(EntryKind::DocumentsWrite),
        _ => None,
    }
}

fn status_name(status: Status) -> &'static str {
    match status {
        Status::Ok => "ok",
        Status::Error => "error",
        Status::Cancelled => "cancelled",
    }
}

fn parse_status(text: &str) -> Option<Status> {
    match text {
        "ok" => Some(Status::Ok),
        "error" => Some(Status::Error),
        "cancelled" => Some(Status::Cancelled),
        _ => None,
    }
}

fn omitted_name(omitted: Omitted) -> &'static str {
    match omitted {
        Omitted::Password => "password",
        Omitted::TooLong => "too_long",
    }
}

fn parse_omitted(text: &str) -> Option<Omitted> {
    match text {
        "password" => Some(Omitted::Password),
        "too_long" => Some(Omitted::TooLong),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(second: u64) -> NewEntry {
        NewEntry {
            connection_id: ConnectionId::new(),
            connection_name: "c".to_owned(),
            db_kind: qd_core::DbKind::Postgres.into(),
            started_at: UNIX_EPOCH + Duration::from_secs(second),
            duration: Duration::ZERO,
            status: Status::Ok,
            row_count: None,
            error: None,
            sql: format!("select {second}"),
            script_run: None,
            kind: EntryKind::Statement,
        }
    }

    #[test]
    fn keeps_the_newest_entries() {
        let dir = std::env::temp_dir().join(format!("qd-history-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = HistoryStore::open_keeping(dir.join(FILE_NAME), 10).unwrap();
        // Recorded first, started before every later entry: the start time decides, not the id.
        store.record(entry(999)).unwrap();
        for second in 1000..1998 {
            store.record(entry(second)).unwrap();
        }
        assert_eq!(store.count(None).unwrap(), 999);
        assert_eq!(store.record(entry(5000)).unwrap(), EntryId(1000));
        let left: Vec<u64> = store
            .search(&HistoryQuery::default())
            .unwrap()
            .iter()
            .map(|entry| {
                entry
                    .started_at
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
            })
            .collect();
        let mut expected = vec![5000];
        expected.extend((1989..1998).rev());
        assert_eq!(left, expected);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn escapes_like() {
        assert_eq!(escape_like(r"50%_a\b"), r"50\%\_a\\b");
    }

    #[test]
    fn keeps_the_first_line_of_an_error() {
        assert_eq!(
            first_line("42703: no column\nLINE 1: select x"),
            "42703: no column"
        );
        assert_eq!(first_line(&"é".repeat(600)), "é".repeat(500));
        assert_eq!(first_line(""), "");
    }
}
