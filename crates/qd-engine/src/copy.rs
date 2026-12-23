//! A copy of tables from one connection to another of the same kind of database.
//! [`Engine::check_copy`] says what each table of the source schema would become in the target;
//! [`Engine::copy_tables`] copies those chosen, up to four at once, each in a transaction of its
//! own, and adds the foreign keys of new tables last.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_util::future::join_all;
use qd_core::{
    AutoKind, ColumnInfo, ConnectionConfig, DbKind, Error, NamespaceKind, ReachedBy, RelationKind,
    Result, Row, ServerInfo, Value,
};
use qd_driver::{
    AfterRows, AfterRowsKind, BoxFuture, Canceller, Introspector, KeyScript, KeyTarget, Loses,
    Session, TableFacts, read_rows,
};
use qd_sql::{
    InsertTarget, advance_sequences, copy_select, copy_settings, identity_writes, quote_identifier,
    rows_in,
};
use qd_tunnel::Tunnel;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep};

use crate::awake::KeepAwake;
use crate::export::ExportBatch;
use crate::metadata::timed;
use crate::tunnels::{self, Secrets};
use crate::{Engine, sql_kind};

/// Pairs of connections that copy tables at the same time.
const MOST_PAIRS: usize = 4;
/// Tables one statement of the check asks about: SQLite takes at most 500 in a compound select.
const ROWS_IN_GROUP: usize = 100;
/// How often a cancel is sent again: one sent just before a statement starts misses it.
const CANCEL_AGAIN: Duration = Duration::from_millis(200);

/// One end of a copy.
#[derive(Debug, Clone, Copy)]
pub struct CopySide<'a> {
    pub config: &'a ConnectionConfig,
    pub secrets: &'a Secrets,
    /// The schema the tables come from or go to. The copy never makes one.
    pub namespace: &'a str,
}

#[derive(Debug, Clone, Copy)]
pub struct CopyWay<'a> {
    pub from: CopySide<'a>,
    pub to: CopySide<'a>,
    /// Why the shell's rules never copy into `to`, which `qd_store` says: the engine knows no
    /// environments.
    pub refused: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    From,
    To,
}

/// Why a check found nothing to copy.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CopyError {
    #[error("{0}")]
    Refused(String),
    #[error("the connection to copy into is read-only")]
    ReadOnly,
    #[error("the tables would be copied onto themselves: choose another schema to copy into")]
    SameSchema,
    #[error("tables are copied only between connections of the same kind of database")]
    OtherKind,
    /// The name is the server's own spelling.
    #[error("there is no schema {name}")]
    NoNamespace { side: Side, name: String },
    #[error("{error}")]
    Connect { side: Side, error: Error },
    #[error("{error}")]
    Read { side: Side, error: Error },
}

impl CopyError {
    /// The connection it is about, when it is about one.
    pub fn side(&self) -> Option<Side> {
        match self {
            Self::NoNamespace { side, .. }
            | Self::Connect { side, .. }
            | Self::Read { side, .. } => Some(*side),
            Self::Refused(_) | Self::ReadOnly => Some(Side::To),
            Self::SameSchema | Self::OtherKind => None,
        }
    }
}

/// What every table of the source schema would become in the target, and what a copy needs to
/// start: [`CopyCheck::plan`].
#[derive(Debug, Clone)]
pub struct CopyCheck {
    from: Place,
    to: Place,
    /// As the servers reported themselves to the check.
    pub source: ServerInfo,
    pub target: ServerInfo,
    /// Every table of the source schema, by name.
    pub tables: Vec<TableCheck>,
    /// Where each is in `tables`: a dialog asks for every one of them at each draw.
    at: HashMap<String, usize>,
    /// Tables of the target a foreign key may point at: those of its schema, and of the other
    /// schemas the source's keys point to.
    present: BTreeSet<(String, String)>,
    kind: DbKind,
}

#[derive(Debug, Clone)]
struct Place {
    config: ConnectionConfig,
    secrets: Secrets,
    namespace: String,
}

impl Place {
    fn new(side: CopySide<'_>) -> Self {
        Self {
            config: side.config.clone(),
            secrets: side.secrets.clone(),
            namespace: side.namespace.to_owned(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TableCheck {
    pub name: String,
    pub state: TargetState,
    /// What the table made in the target leaves out.
    pub loses: Option<Loses>,
    /// Of the source table, each pointing where it would in the target.
    pub foreign_keys: Vec<KeyTarget>,
    columns: Vec<ColumnInfo>,
    target_columns: Vec<ColumnInfo>,
    /// Tables of the target schema that the target table's own foreign keys point at.
    points_at: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetState {
    /// Not in the target: made there, then filled.
    New,
    /// In the target without rows: filled through the columns both have.
    Empty {
        /// Of the source, whose values stay behind.
        left_behind: Vec<String>,
        /// Of the target, which take their default.
        defaulted: Vec<String>,
    },
    NoColumnInCommon,
    HasRows,
    /// Another kind of relation has the name, as a view.
    Taken(RelationKind),
    /// Not in the target, and the source cannot be made again: the end of
    /// `cannot be created: …`.
    CannotCreate(String),
    /// The check could not read it in the target: the server's words.
    Unreadable(String),
}

impl TargetState {
    pub fn copies(&self) -> bool {
        matches!(self, Self::New | Self::Empty { .. })
    }
}

/// A foreign key a new table will not have: the table it points at is neither in the target
/// nor copied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingKey {
    pub table: String,
    pub key: String,
    pub namespace: String,
    pub relation: String,
}

impl CopyCheck {
    pub fn table(&self, name: &str) -> Option<&TableCheck> {
        Some(&self.tables[*self.at.get(name)?])
    }

    /// The tables of `chosen` that copy, in the order of the check.
    fn chosen<'a>(&'a self, chosen: &'a [&str]) -> impl Iterator<Item = &'a TableCheck> + 'a {
        let chosen: HashSet<&str> = chosen.iter().copied().collect();
        self.tables
            .iter()
            .filter(move |table| table.state.copies() && chosen.contains(table.name.as_str()))
    }

    /// Of the new tables among `chosen`.
    pub fn missing_keys(&self, chosen: &[&str]) -> Vec<MissingKey> {
        let copied: BTreeSet<&str> = self.chosen(chosen).map(|t| t.name.as_str()).collect();
        let mut missing = Vec::new();
        for table in self.chosen(chosen) {
            if table.state != TargetState::New {
                continue;
            }
            for key in &table.foreign_keys {
                let in_copy =
                    key.namespace == self.to.namespace && copied.contains(key.relation.as_str());
                let there = self
                    .present
                    .contains(&(key.namespace.clone(), key.relation.clone()));
                if !in_copy && !there {
                    missing.push(MissingKey {
                        table: table.name.clone(),
                        key: key.name.clone(),
                        namespace: key.namespace.clone(),
                        relation: key.relation.clone(),
                    });
                }
            }
        }
        missing
    }

    /// When the two servers are not the same product and release:
    /// `MySQL 8.4 to MariaDB 11.8: some types or collations may not exist there. …`
    pub fn servers_note(&self) -> Option<String> {
        let kind = self.kind;
        let (source, target) = (&self.source, &self.target);
        let (from, to) = (kind.release(&source.version), kind.release(&target.version));
        (source.product != target.product || from != to).then(|| {
            format!(
                "{} {from} to {} {to}: some types or collations may not exist there. A table \
                 the server refuses fails alone.",
                source.product, target.product
            )
        })
    }

    /// A copy of the tables of `chosen` that copy, in the order of the check. Each existing
    /// table waits for the copied tables its keys in the target point at.
    pub fn plan(&self, chosen: &[&str]) -> TablesCopy {
        let picked: Vec<&TableCheck> = self.chosen(chosen).collect();
        let kind = self.kind;
        let tables = picked
            .iter()
            .map(|table| {
                let plan = match &table.state {
                    TargetState::Empty { .. } => Plan::Empty {
                        columns: written(&table.columns, &table.target_columns, kind)
                            .into_iter()
                            .map(|(from, to)| {
                                (
                                    table.columns[from].clone(),
                                    table.target_columns[to].clone(),
                                )
                            })
                            .collect(),
                    },
                    _ => Plan::New,
                };
                let after = table
                    .points_at
                    .iter()
                    .filter(|name| **name != table.name)
                    .filter_map(|name| picked.iter().position(|other| other.name == *name))
                    .collect();
                Table {
                    name: table.name.clone(),
                    plan,
                    after,
                    rows: AtomicU64::new(0),
                    progress: Mutex::new(Progress::default()),
                }
            })
            .collect::<Vec<_>>();
        let count = tables.len();
        TablesCopy(Arc::new(Inner {
            from: self.from.clone(),
            to: self.to.clone(),
            kind,
            tables,
            present: self.present.clone(),
            turns: Mutex::new(vec![Turn::Waiting; count]),
            turned: watch::Sender::new(0),
            ended: watch::Sender::default(),
            stop: watch::Sender::default(),
            stage: watch::Sender::new(CopyStage::Tables),
            shared: tokio::sync::Mutex::new(()),
        }))
    }
}

/// For each source column, the target column of the same name, or the one name that differs only in
/// case (as `qd_import::name_choices`): `(source, target)` indexes.
fn matched(source: &[ColumnInfo], target: &[ColumnInfo]) -> Vec<(usize, usize)> {
    let mut taken = Vec::new();
    let mut pairs = Vec::new();
    for (from, column) in source.iter().enumerate() {
        let exact = target.iter().position(|other| other.name == column.name);
        let found = exact.or_else(|| {
            let mut same = target
                .iter()
                .enumerate()
                .filter(|(_, other)| other.name.eq_ignore_ascii_case(&column.name));
            let first = same.next();
            first.filter(|_| same.next().is_none()).map(|(to, _)| to)
        });
        if let Some(to) = found.filter(|to| !taken.contains(to)) {
            taken.push(to);
            pairs.push((from, to));
        }
    }
    pairs
}

/// The pairs whose target column takes a value: never one the target computes.
fn written(source: &[ColumnInfo], target: &[ColumnInfo], kind: DbKind) -> Vec<(usize, usize)> {
    matched(source, target)
        .into_iter()
        .filter(|&(_, to)| !target[to].is_computed(kind))
        .collect()
}

fn empty_state(source: &[ColumnInfo], target: &[ColumnInfo], kind: DbKind) -> TargetState {
    let pairs = matched(source, target);
    let writes = written(source, target, kind);
    if writes.is_empty() {
        return TargetState::NoColumnInCommon;
    }
    let left_behind = source
        .iter()
        .enumerate()
        .filter(
            |&(from, column)| match pairs.iter().find(|(f, _)| *f == from) {
                None => true,
                Some(&(_, to)) => target[to].is_computed(kind) && !column.is_computed(kind),
            },
        )
        .map(|(_, column)| column.name.clone())
        .collect();
    let defaulted = target
        .iter()
        .enumerate()
        .filter(|&(to, column)| !column.is_computed(kind) && !pairs.iter().any(|&(_, t)| t == to))
        .map(|(_, column)| column.name.clone())
        .collect();
    TargetState::Empty {
        left_behind,
        defaulted,
    }
}

fn refuse(way: &CopyWay<'_>, kind: DbKind) -> std::result::Result<(), CopyError> {
    let (from, to) = (way.from.config, way.to.config);
    if from.kind != to.kind {
        return Err(CopyError::OtherKind);
    }
    if let Some(reason) = way.refused {
        return Err(CopyError::Refused(reason.to_owned()));
    }
    if to.read_only {
        return Err(CopyError::ReadOnly);
    }
    if same_place(way.from, way.to, kind) {
        return Err(CopyError::SameSchema);
    }
    Ok(())
}

/// Two configs that reach the same schema of the same database, whatever their names.
fn same_place(a: CopySide<'_>, b: CopySide<'_>, kind: DbKind) -> bool {
    let (x, y) = (a.config, b.config);
    let reach = x.kind.reach();
    let port = |config: &ConnectionConfig| config.port.or(reach.default_port);
    a.namespace == b.namespace
        && x.kind == y.kind
        && x.ssh == y.ssh
        && x.host == y.host
        && port(x) == port(y)
        && match (reach.reached_by, kind.capabilities().namespace) {
            (ReachedBy::File, _) => x.path == y.path,
            // The namespace is the database.
            (ReachedBy::Server, NamespaceKind::Database) => true,
            (ReachedBy::Server, NamespaceKind::Schema) => x.database == y.database,
        }
}

/// A connection of a copy: a driver session used by one task, without an actor.
struct Link {
    session: Box<dyn Session>,
    canceller: Arc<dyn Canceller>,
    tunnel: Option<Tunnel>,
}

impl Link {
    async fn run(&mut self, sql: &str) -> Result<Vec<Row>> {
        let rows = read_rows(self.session.as_mut(), sql).await;
        rows.map_err(|error| through(self.tunnel.as_ref(), error))
    }

    async fn close(self) {
        let _ = self.session.close().await;
    }
}

/// A connection lost with its SSH tunnel says so.
fn through(tunnel: Option<&Tunnel>, error: Error) -> Error {
    match (&error, tunnel) {
        (Error::ConnectionLost { .. }, Some(tunnel)) => match tunnel.watch().lost_message() {
            Some(message) => Error::ConnectionLost { message },
            None => error,
        },
        _ => error,
    }
}

/// Cancelled and waited for after `limit`, as a metadata read is.
async fn timed_read<'a, T>(
    link: &'a mut Link,
    limit: Duration,
    read: impl FnOnce(&'a mut dyn Session) -> BoxFuture<'a, Result<T>>,
) -> Result<T> {
    let Link {
        session,
        canceller,
        tunnel,
    } = link;
    let result = timed(read(&mut **session), canceller, limit).await;
    result.map_err(|error| through(tunnel.as_ref(), error))
}

fn is_lost(error: &Error) -> bool {
    matches!(
        error,
        Error::ConnectionLost { .. } | Error::TransactionLost { .. }
    )
}

fn number(value: &Value) -> Option<i64> {
    match value {
        Value::Int(n) => Some(*n),
        Value::UInt(n) => i64::try_from(*n).ok(),
        Value::Bool(yes) => Some(i64::from(*yes)),
        Value::Decimal(text) | Value::Text(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// Whether each of `tables` has a row, a group of them in one statement. A group the server
/// refuses is asked again table by table, so one table nobody may read does not hide the rest.
async fn has_rows(
    link: &mut Link,
    namespace: &str,
    tables: &[&str],
    kind: DbKind,
    limit: Duration,
) -> Result<BTreeMap<String, std::result::Result<bool, String>>> {
    let mut found = BTreeMap::new();
    let mut ask = Vec::from_iter(tables.chunks(ROWS_IN_GROUP));
    while let Some(group) = ask.pop() {
        let sql = rows_in(namespace, group, kind);
        match timed_read(link, limit, |session| Box::pin(read_rows(session, &sql))).await {
            Ok(rows) => {
                for row in rows {
                    if let [index, flag] = &row[..]
                        && let Some(name) = number(index).and_then(|i| group.get(i as usize))
                    {
                        found.insert((*name).to_owned(), Ok(number(flag) == Some(1)));
                    }
                }
            }
            Err(error) if is_lost(&error) => return Err(error),
            Err(error) if group.len() == 1 || matches!(error, Error::TimedOut { .. }) => {
                for name in group {
                    found.insert((*name).to_owned(), Err(error.to_string()));
                }
            }
            Err(_) => ask.extend(group.chunks(1)),
        }
    }
    Ok(found)
}

impl Engine {
    /// A session of the driver for `config`, through its SSH tunnel when it has one.
    async fn link(&self, config: &ConnectionConfig, secrets: &Secrets) -> Result<Link> {
        let driver = self.check_driver(sql_kind(config)?)?;
        let (routed, tunnel) = self.tunnels.route(config, secrets).await?;
        let session = driver
            .connect(&routed, secrets.database.as_ref())
            .await
            .map_err(|error| tunnels::explain(tunnel.as_ref(), error))?;
        Ok(Link {
            canceller: session.canceller(),
            session,
            tunnel,
        })
    }

    async fn links(
        &self,
        from: (&ConnectionConfig, &Secrets),
        to: (&ConnectionConfig, &Secrets),
    ) -> std::result::Result<(Link, Link), (Side, Error)> {
        let (from, to) = tokio::join!(self.link(from.0, from.1), self.link(to.0, to.1));
        match (from, to) {
            (Ok(from), Ok(to)) => Ok((from, to)),
            (Err(error), to) => {
                if let Ok(to) = to {
                    to.close().await;
                }
                Err((Side::From, error))
            }
            (Ok(from), Err(error)) => {
                from.close().await;
                Err((Side::To, error))
            }
        }
    }

    /// Opens a connection to each side, reads both catalogs, and closes them. Each read is
    /// cancelled after the metadata timeout of [`Settings`](crate::Settings). Refused before
    /// connecting: two kinds of database, a target the shell refuses or that is read-only, and the
    /// schema the tables come from.
    pub async fn check_copy(&self, way: CopyWay<'_>) -> std::result::Result<CopyCheck, CopyError> {
        let kind = sql_kind(way.from.config).map_err(|error| CopyError::Connect {
            side: Side::From,
            error,
        })?;
        refuse(&way, kind)?;
        let introspector = match self.driver(kind) {
            Some(driver) => driver.introspector(),
            None => {
                let error = Error::Unsupported(format!("no driver for {kind:?}"));
                return Err(CopyError::Connect {
                    side: Side::From,
                    error,
                });
            }
        };
        let (mut from, mut to) = self
            .links(
                (way.from.config, way.from.secrets),
                (way.to.config, way.to.secrets),
            )
            .await
            .map_err(|(side, error)| CopyError::Connect { side, error })?;
        let checked = self
            .read_check(&way, kind, introspector.as_ref(), &mut from, &mut to)
            .await;
        tokio::join!(from.close(), to.close());
        checked
    }

    async fn read_check(
        &self,
        way: &CopyWay<'_>,
        kind: DbKind,
        introspector: &dyn Introspector,
        from: &mut Link,
        to: &mut Link,
    ) -> std::result::Result<CopyCheck, CopyError> {
        let limit = self.settings.metadata_timeout;
        let (here, there) = (way.from.namespace, way.to.namespace);
        let source = from.session.server().clone();
        let target = to.session.server().clone();
        let read = |side| move |error| CopyError::Read { side, error };

        let namespaces = timed_read(from, limit, |s| introspector.namespaces(s))
            .await
            .map_err(read(Side::From))?;
        if !namespaces.iter().any(|namespace| namespace.name == here) {
            return Err(CopyError::NoNamespace {
                side: Side::From,
                name: here.to_owned(),
            });
        }
        let relations = timed_read(from, limit, |s| introspector.relations(s, here))
            .await
            .map_err(read(Side::From))?;
        let names: Vec<&str> = relations
            .iter()
            .filter(|relation| relation.kind == RelationKind::Table)
            .map(|relation| relation.name.as_str())
            .collect();
        let mut columns = if names.is_empty() {
            BTreeMap::new()
        } else {
            timed_read(from, limit, |s| introspector.columns(s, here, &names))
                .await
                .map_err(read(Side::From))?
        };
        let facts = if names.is_empty() {
            BTreeMap::new()
        } else {
            timed_read(from, limit, |s| introspector.table_facts(s, here))
                .await
                .map_err(read(Side::From))?
        };

        let namespaces = timed_read(to, limit, |s| introspector.namespaces(s))
            .await
            .map_err(read(Side::To))?;
        if !namespaces.iter().any(|namespace| namespace.name == there) {
            return Err(CopyError::NoNamespace {
                side: Side::To,
                name: there.to_owned(),
            });
        }
        let kinds: BTreeMap<String, RelationKind> =
            timed_read(to, limit, |s| introspector.relations(s, there))
                .await
                .map_err(read(Side::To))?
                .into_iter()
                .map(|relation| (relation.name, relation.kind))
                .collect();
        let existing: Vec<&str> = names
            .iter()
            .copied()
            .filter(|name| kinds.get(*name) == Some(&RelationKind::Table))
            .collect();
        let (mut target_columns, rows, target_facts) = if existing.is_empty() {
            Default::default()
        } else {
            let columns = timed_read(to, limit, |s| introspector.columns(s, there, &existing))
                .await
                .map_err(read(Side::To))?;
            let rows = has_rows(to, there, &existing, kind, limit)
                .await
                .map_err(read(Side::To))?;
            // Only the order of the tables depends on it.
            let facts = match timed_read(to, limit, |s| introspector.table_facts(s, there)).await {
                Ok(facts) => facts,
                Err(error) if is_lost(&error) => return Err(read(Side::To)(error)),
                Err(_) => BTreeMap::new(),
            };
            (columns, rows, facts)
        };

        let mut present: BTreeSet<(String, String)> = kinds
            .iter()
            .filter(|(_, kind)| **kind == RelationKind::Table)
            .map(|(name, _)| (there.to_owned(), name.clone()))
            .collect();
        let elsewhere: BTreeSet<&str> = facts
            .values()
            .flat_map(|facts: &TableFacts| &facts.foreign_keys)
            .map(|key| key.namespace.as_str())
            .filter(|namespace| *namespace != here)
            .collect();
        for namespace in elsewhere {
            match timed_read(to, limit, |s| introspector.relations(s, namespace)).await {
                Ok(relations) => present.extend(
                    relations
                        .into_iter()
                        .filter(|relation| relation.kind == RelationKind::Table)
                        .map(|relation| (namespace.to_owned(), relation.name)),
                ),
                Err(error) if is_lost(&error) => return Err(read(Side::To)(error)),
                Err(_) => {}
            }
        }

        let tables: Vec<TableCheck> = names
            .iter()
            .map(|&name| {
                let facts = facts.get(name).cloned().unwrap_or_default();
                let columns = columns.remove(name).unwrap_or_default();
                let foreign_keys = facts
                    .foreign_keys
                    .into_iter()
                    .map(|key| KeyTarget {
                        namespace: if key.namespace == here {
                            there.to_owned()
                        } else {
                            key.namespace
                        },
                        ..key
                    })
                    .collect();
                let mut table = TableCheck {
                    name: name.to_owned(),
                    state: TargetState::New,
                    loses: facts.loses,
                    foreign_keys,
                    columns,
                    target_columns: Vec::new(),
                    points_at: Vec::new(),
                };
                match kinds.get(name) {
                    None => {
                        if let Some(reason) = facts.refused {
                            table.state = TargetState::CannotCreate(reason);
                        }
                    }
                    Some(RelationKind::Table) => {
                        table.target_columns = target_columns.remove(name).unwrap_or_default();
                        table.state = match rows.get(name) {
                            Some(Err(reason)) => TargetState::Unreadable(reason.clone()),
                            Some(Ok(true)) => TargetState::HasRows,
                            Some(Ok(false)) => {
                                empty_state(&table.columns, &table.target_columns, kind)
                            }
                            None => TargetState::Unreadable(
                                "the server did not say whether it has rows".to_owned(),
                            ),
                        };
                        table.points_at = target_facts
                            .get(name)
                            .into_iter()
                            .flat_map(|facts| &facts.foreign_keys)
                            .filter(|key| key.namespace == there)
                            .map(|key| key.relation.clone())
                            .collect();
                    }
                    Some(other) => table.state = TargetState::Taken(*other),
                }
                table
            })
            .collect();
        let at = tables
            .iter()
            .enumerate()
            .map(|(ix, table)| (table.name.clone(), ix))
            .collect();
        Ok(CopyCheck {
            from: Place::new(way.from),
            to: Place::new(way.to),
            source,
            target,
            tables,
            at,
            present,
            kind,
        })
    }

    /// Copies the tables of `copy`: as many pairs of connections as [`MOST_PAIRS`], never more than
    /// tables, and one into SQLite, which takes one writer at a time. A pair the server refuses
    /// leaves the others to it. Each table is read at its own moment and written in a transaction
    /// of its own: a new table on PostgreSQL, SQLite and SQL Server is made in it too, so nothing
    /// of it stays when it fails; on MySQL and MariaDB the table is made first and dropped when it
    /// fails. When every table had its turn, the foreign keys of the new ones are added on one
    /// connection.
    ///
    /// A table that fails lets the others go on. A lost connection and
    /// [`TablesCopy::cancel`] stop them all; tables done stay.
    pub async fn copy_tables(&self, copy: &TablesCopy) -> CopySummary {
        let started = Instant::now();
        let _awake = KeepAwake::copying();
        let inner = &copy.0;
        let summary = |pairs, refused| CopySummary {
            end: match &*inner.stop.borrow() {
                None => CopyEnd::Finished,
                Some(Stop::Cancelled) => CopyEnd::Cancelled,
                Some(Stop::Failed { side, error }) => CopyEnd::Failed {
                    side: *side,
                    error: error.clone(),
                },
            },
            elapsed: started.elapsed(),
            pairs,
            refused,
        };
        let introspector = match self.driver(inner.kind) {
            Some(driver) => driver.introspector(),
            None => {
                let error = Error::Unsupported(format!("no driver for {:?}", inner.kind));
                copy.stop(Stop::Failed {
                    side: Side::From,
                    error,
                });
                copy.stop_waiting();
                return summary(0, None);
            }
        };
        let batch = self.settings.bulk_batch;
        let mut first = match self.pair(inner).await {
            Ok(pair) => pair,
            Err((side, error)) => {
                copy.stop(Stop::Failed { side, error });
                copy.stop_waiting();
                return summary(0, None);
            }
        };
        let pairs = AtomicUsize::new(1);
        let refused = Mutex::new(None);
        let most = if inner.kind.capabilities().parallel_writes {
            MOST_PAIRS
        } else {
            1
        };
        let other = async || {
            let opened = tokio::select! {
                opened = self.pair(inner) => opened,
                () = copy.until_all_taken() => return,
                () = copy.until_stopped() => return,
            };
            match opened {
                Ok(mut pair) => {
                    pairs.fetch_add(1, Ordering::Relaxed);
                    copy.work(&mut pair, introspector.as_ref(), batch).await;
                    pair.close().await;
                }
                Err((_, error)) => {
                    lock(&refused).get_or_insert(error);
                }
            }
        };
        let others = join_all((1..most.min(copy.len())).map(|_| other()));
        tokio::join!(copy.work(&mut first, introspector.as_ref(), batch), others);
        copy.stop_waiting();
        copy.add_foreign_keys(&mut first.to).await;
        first.close().await;
        summary(
            pairs.into_inner(),
            refused.into_inner().unwrap_or_else(|e| e.into_inner()),
        )
    }

    /// Two connections with the settings of [`copy_settings`].
    async fn pair(&self, copy: &Inner) -> std::result::Result<Pair, (Side, Error)> {
        let (mut from, mut to) = self
            .links(
                (&copy.from.config, &copy.from.secrets),
                (&copy.to.config, &copy.to.secrets),
            )
            .await?;
        for sql in copy_settings(copy.kind) {
            from.run(sql).await.map_err(|error| (Side::From, error))?;
            to.run(sql).await.map_err(|error| (Side::To, error))?;
        }
        Ok(Pair { from, to })
    }
}

struct Pair {
    from: Link,
    to: Link,
}

impl Pair {
    async fn close(self) {
        tokio::join!(self.from.close(), self.to.close());
    }
}

/// The tables of one copy, how far each is, and the way to stop it. A clone follows the same
/// copy.
#[derive(Clone)]
pub struct TablesCopy(Arc<Inner>);

struct Inner {
    from: Place,
    to: Place,
    kind: DbKind,
    tables: Vec<Table>,
    present: BTreeSet<(String, String)>,
    turns: Mutex<Vec<Turn>>,
    /// Bumped when a table is taken or ends.
    turned: watch::Sender<u64>,
    ended: watch::Sender<Vec<usize>>,
    stop: watch::Sender<Option<Stop>>,
    stage: watch::Sender<CopyStage>,
    /// Types and sequences shared by tables, made and moved one table at a time.
    shared: tokio::sync::Mutex<()>,
}

struct Table {
    name: String,
    plan: Plan,
    /// Tables of the copy it waits for: an existing table whose keys point at them.
    after: Vec<usize>,
    rows: AtomicU64,
    progress: Mutex<Progress>,
}

enum Plan {
    /// Made from the driver's script, read when its turn comes.
    New,
    /// Source and target column of each value written.
    Empty {
        columns: Vec<(ColumnInfo, ColumnInfo)>,
    },
}

#[derive(Default)]
struct Progress {
    state: CopyState,
    started: Option<Instant>,
    ended: Option<Instant>,
    missing: Vec<MissingPart>,
    /// Of a new table, added once every table had its turn.
    keys: Vec<KeyScript>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turn {
    Waiting,
    Taken,
    Ended,
}

#[derive(Debug, Clone, Default)]
pub enum CopyState {
    #[default]
    Waiting,
    /// Making the new table.
    Creating,
    Copying,
    /// Adding the indexes and checks of a new table, after its rows.
    Indexing,
    Done,
    Failed(Arc<CopyFailure>),
    /// The copy stopped before the table was whole; nothing of it stays.
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyStage {
    Tables,
    /// Every table had its turn; the foreign keys of the new ones are being added.
    ForeignKeys,
}

#[derive(Debug, Clone)]
pub struct CopyStatus {
    pub state: CopyState,
    /// Written so far; of a table that failed, none stay.
    pub rows: u64,
    /// Since its turn came, up to now or to its end.
    pub elapsed: Duration,
    /// What a done table does not have.
    pub missing: Vec<MissingPart>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingPart {
    pub kind: PartKind,
    pub name: String,
    /// The server's words, or why it was not tried.
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartKind {
    Index,
    Check,
    ForeignKey,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CopyFailure {
    #[error(transparent)]
    Query(#[from] Error),
    /// Rows came between the check and the copy.
    #[error("it has rows now, so nothing was copied into it")]
    HasRows,
    #[error("it is no longer in the source")]
    Gone,
}

#[derive(Debug, Clone)]
enum Stop {
    Cancelled,
    Failed { side: Side, error: Error },
}

#[derive(Debug, Clone)]
pub enum CopyEnd {
    /// Every table had its turn; some may have failed.
    Finished,
    Cancelled,
    /// A connection was lost, or could not be opened at the start.
    Failed {
        side: Side,
        error: Error,
    },
}

#[derive(Debug, Clone)]
pub struct CopySummary {
    pub end: CopyEnd,
    pub elapsed: Duration,
    /// Pairs of connections that took tables.
    pub pairs: usize,
    /// Why there were fewer than asked for.
    pub refused: Option<Error>,
}

/// What a table's turn did that a failure must undo.
#[derive(Default)]
struct Made {
    /// MySQL and MariaDB: the table, made outside the transaction.
    created: bool,
    began: bool,
}

type Step<T> = std::result::Result<T, (Side, CopyFailure)>;

enum Batch {
    Rows(Vec<Row>),
    /// The read ended and closed without an error.
    End,
}

impl TablesCopy {
    pub fn len(&self) -> usize {
        self.0.tables.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.tables.is_empty()
    }

    pub fn name(&self, index: usize) -> &str {
        &self.0.tables[index].name
    }

    /// Whether the table at `index` is made by the copy.
    pub fn is_new(&self, index: usize) -> bool {
        matches!(self.0.tables[index].plan, Plan::New)
    }

    pub fn status(&self, index: usize) -> CopyStatus {
        let table = &self.0.tables[index];
        let progress = lock(&table.progress);
        let until = progress.ended.unwrap_or_else(Instant::now);
        CopyStatus {
            state: progress.state.clone(),
            rows: table.rows.load(Ordering::Relaxed),
            elapsed: progress
                .started
                .map_or(Duration::ZERO, |started| until - started),
            missing: progress.missing.clone(),
        }
    }

    /// The tables done or failed, in the order they ended.
    pub fn ended(&self) -> watch::Receiver<Vec<usize>> {
        self.0.ended.subscribe()
    }

    pub fn stage(&self) -> watch::Receiver<CopyStage> {
        self.0.stage.subscribe()
    }

    /// Stops the tables being copied, which leave nothing, and starts no other. Tables done stay;
    /// foreign keys not added yet are not added.
    pub fn cancel(&self) {
        self.stop(Stop::Cancelled);
    }

    /// The first reason holds: what the others then say comes of it.
    fn stop(&self, reason: Stop) {
        self.0.stop.send_if_modified(|stop| {
            let first = stop.is_none();
            if first {
                *stop = Some(reason);
            }
            first
        });
    }

    fn stopped(&self) -> bool {
        self.0.stop.borrow().is_some()
    }

    async fn until_stopped(&self) {
        let _ = self.0.stop.subscribe().wait_for(Option::is_some).await;
    }

    /// Another pair would have nothing to do.
    async fn until_all_taken(&self) {
        let mut turned = self.0.turned.subscribe();
        loop {
            if !lock(&self.0.turns).contains(&Turn::Waiting) {
                return;
            }
            if turned.changed().await.is_err() {
                return;
            }
        }
    }

    /// The next table whose turn may come: the first waiting one whose tables to wait for have
    /// ended. When every waiting table waits for another, and none runs, the keys go in a circle:
    /// the first waiting one goes anyway, and the server may refuse its rows.
    async fn take(&self) -> Option<usize> {
        loop {
            let mut turned = self.0.turned.subscribe();
            match self.try_take() {
                Ok(next) => return next,
                Err(()) => tokio::select! {
                    _ = turned.changed() => {}
                    () = self.until_stopped() => return None,
                },
            }
        }
    }

    /// `Err` when the next table must wait for one that runs.
    fn try_take(&self) -> std::result::Result<Option<usize>, ()> {
        if self.stopped() {
            return Ok(None);
        }
        let mut turns = lock(&self.0.turns);
        let waiting: Vec<usize> = (0..turns.len())
            .filter(|&index| turns[index] == Turn::Waiting)
            .collect();
        let Some(&first) = waiting.first() else {
            return Ok(None);
        };
        let free = waiting.iter().copied().find(|&index| {
            self.0.tables[index]
                .after
                .iter()
                .all(|&other| turns[other] == Turn::Ended)
        });
        let running = turns.contains(&Turn::Taken);
        let index = match free {
            Some(index) => index,
            None if !running => first,
            None => return Err(()),
        };
        turns[index] = Turn::Taken;
        drop(turns);
        self.0.turned.send_modify(|turned| *turned += 1);
        Ok(Some(index))
    }

    fn set(&self, index: usize, state: CopyState) {
        let mut progress = lock(&self.0.tables[index].progress);
        let ends = matches!(
            state,
            CopyState::Done | CopyState::Failed(_) | CopyState::Stopped
        );
        if progress.started.is_none() && !ends && !matches!(state, CopyState::Waiting) {
            progress.started = Some(Instant::now());
        }
        if ends {
            progress.ended = progress.started.map(|_| Instant::now());
        }
        let listed = matches!(state, CopyState::Done | CopyState::Failed(_));
        progress.state = state;
        drop(progress);
        if ends {
            lock(&self.0.turns)[index] = Turn::Ended;
            self.0.turned.send_modify(|turned| *turned += 1);
        }
        if listed {
            self.0.ended.send_modify(|ended| ended.push(index));
        }
    }

    fn note(&self, index: usize, part: MissingPart) {
        lock(&self.0.tables[index].progress).missing.push(part);
    }

    /// The tables no pair took never start.
    fn stop_waiting(&self) {
        let waiting: Vec<usize> = {
            let turns = lock(&self.0.turns);
            (0..turns.len())
                .filter(|&index| turns[index] == Turn::Waiting)
                .collect()
        };
        for index in waiting {
            self.set(index, CopyState::Stopped);
        }
    }

    /// Takes tables until none is left or the copy stops.
    async fn work(&self, pair: &mut Pair, introspector: &dyn Introspector, batch: usize) {
        while let Some(index) = self.take().await {
            let state = self.turn(index, pair, introspector, batch).await;
            self.set(index, state);
        }
    }

    async fn turn(
        &self,
        index: usize,
        pair: &mut Pair,
        introspector: &dyn Introspector,
        batch: usize,
    ) -> CopyState {
        let mut made = Made::default();
        let cancellers = [
            Arc::clone(&pair.from.canceller),
            Arc::clone(&pair.to.canceller),
        ];
        let (filled, cancelled) = {
            let filling = self.fill(index, pair, introspector, batch, &mut made);
            self.cancelling(filling, &cancellers).await
        };
        let Err((side, failure)) = filled else {
            return CopyState::Done;
        };
        self.undo(index, &mut pair.to, &made).await;
        if let CopyFailure::Query(error) = &failure {
            if is_lost(error) {
                self.stop(Stop::Failed {
                    side,
                    error: error.clone(),
                });
            } else if cancelled {
                // A cancel request can reach a statement that started after it was sent: the driver
                // then sees a database error it cannot tell from others.
                return CopyState::Stopped;
            }
        }
        CopyState::Failed(Arc::new(failure))
    }

    /// Runs `work` to its end, cancelling the statements of `cancellers` again and again once
    /// the copy stops, and says whether it cancelled them. The work is never dropped half way:
    /// each session stays in step with its server.
    async fn cancelling<T>(
        &self,
        work: impl Future<Output = T>,
        cancellers: &[Arc<dyn Canceller>],
    ) -> (T, bool) {
        tokio::pin!(work);
        let mut done = tokio::select! {
            done = &mut work => Some(done),
            () = self.until_stopped() => None,
        };
        let mut cancelled = false;
        loop {
            if let Some(done) = done {
                return (done, cancelled);
            }
            for canceller in cancellers {
                let _ = canceller.cancel().await;
            }
            cancelled = true;
            done = tokio::select! {
                done = &mut work => Some(done),
                () = sleep(CANCEL_AGAIN) => None,
            };
        }
    }

    /// Everything of a table's turn but the undoing.
    async fn fill(
        &self,
        index: usize,
        pair: &mut Pair,
        introspector: &dyn Introspector,
        batch: usize,
        made: &mut Made,
    ) -> Step<()> {
        let inner = &*self.0;
        let kind = inner.kind;
        let table = &inner.tables[index];
        let into = &inner.to.namespace;
        let from_side = |error| (Side::From, CopyFailure::Query(error));
        let to_side = |error| (Side::To, CopyFailure::Query(error));
        let (pairs, after_rows): (Vec<(ColumnInfo, ColumnInfo)>, Vec<AfterRows>) =
            match &table.plan {
                Plan::New => {
                    self.set(index, CopyState::Creating);
                    let from = &mut pair.from;
                    let script = introspector
                        .create_table(
                            from.session.as_mut(),
                            &inner.from.namespace,
                            &table.name,
                            into,
                        )
                        .await
                        .map_err(|error| from_side(through(from.tunnel.as_ref(), error)))?
                        .ok_or((Side::From, CopyFailure::Gone))?;
                    let to = &mut pair.to;
                    for sql in &script.settings {
                        to.run(sql).await.map_err(to_side)?;
                    }
                    {
                        let _one = inner.shared.lock().await;
                        for object in &script.shared {
                            if to.run(&object.exists).await.map_err(to_side)?.is_empty() {
                                to.run(&object.create).await.map_err(to_side)?;
                            }
                        }
                    }
                    if kind.capabilities().transactional_ddl {
                        begin(to, kind, made).await.map_err(to_side)?;
                        for sql in &script.table {
                            to.run(sql).await.map_err(to_side)?;
                        }
                    } else {
                        for sql in &script.table {
                            to.run(sql).await.map_err(to_side)?;
                            made.created = true;
                        }
                        begin(to, kind, made).await.map_err(to_side)?;
                    }
                    {
                        let mut progress = lock(&table.progress);
                        progress.keys = script.foreign_keys;
                        progress.missing.extend(script.missing.into_iter().map(
                            |(name, reason)| MissingPart {
                                kind: PartKind::Index,
                                name,
                                reason,
                            },
                        ));
                    }
                    let columns = script
                        .columns
                        .into_iter()
                        .filter(|column| !column.is_computed(kind))
                        .map(|column| (column.clone(), column))
                        .collect();
                    (columns, script.after_rows)
                }
                Plan::Empty { columns } => {
                    self.set(index, CopyState::Copying);
                    let to = &mut pair.to;
                    begin(to, kind, made).await.map_err(to_side)?;
                    let rows = to
                        .run(&rows_in(into, &[&table.name], kind))
                        .await
                        .map_err(to_side)?;
                    let has_rows = rows
                        .first()
                        .and_then(|row| row.get(1))
                        .and_then(number)
                        .is_none_or(|flag| flag != 0);
                    if has_rows {
                        return Err((Side::To, CopyFailure::HasRows));
                    }
                    (columns.clone(), Vec::new())
                }
            };

        self.set(index, CopyState::Copying);
        let target = InsertTarget {
            schema: Some(into.clone()),
            table: table.name.clone(),
            columns: pairs.iter().map(|(_, to)| to.name.clone()).collect(),
        };
        let identity = pairs
            .iter()
            .any(|(_, to)| matches!(to.auto, Some(AutoKind::Identity { .. })))
            .then(|| identity_writes(&target, kind))
            .flatten();
        if let Some([on, _]) = &identity {
            pair.to.run(on).await.map_err(to_side)?;
        }
        let reads: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(from, _)| (from.name.as_str(), from.type_name.as_str()))
            .collect();
        let select = copy_select(&inner.from.namespace, &table.name, &reads, kind);
        let types: Vec<String> = pairs
            .iter()
            .map(|(from, _)| from.type_name.clone())
            .collect();
        self.pipe(index, pair, &select, &target, &types, batch)
            .await?;
        let to = &mut pair.to;
        if let Some([_, off]) = &identity {
            to.run(off).await.map_err(to_side)?;
        }
        if !after_rows.is_empty() {
            self.set(index, CopyState::Indexing);
            for late in after_rows {
                if let Some(reason) = late_part(to, kind, &late.sql).await.map_err(to_side)? {
                    self.note(
                        index,
                        MissingPart {
                            kind: match late.kind {
                                AfterRowsKind::Index => PartKind::Index,
                                AfterRowsKind::Check => PartKind::Check,
                            },
                            name: late.name,
                            reason,
                        },
                    );
                }
            }
        }
        let counted: Vec<(&str, &str)> = pairs
            .iter()
            .filter(|(_, to)| to.auto.is_some())
            .map(|(_, to)| (to.name.as_str(), to.type_name.as_str()))
            .collect();
        let advances = advance_sequences(&target, &counted, kind);
        if !advances.is_empty() {
            let _one = inner.shared.lock().await;
            for sql in &advances {
                to.run(sql).await.map_err(to_side)?;
            }
        }
        to.run("COMMIT").await.map_err(to_side)?;
        made.began = false;
        Ok(())
    }

    /// Reads the rows of `select` at the source while the target writes the batch before, with
    /// one batch between them: memory does not grow with the table.
    async fn pipe(
        &self,
        index: usize,
        pair: &mut Pair,
        select: &str,
        target: &InsertTarget,
        types: &[String],
        batch: usize,
    ) -> Step<()> {
        let (sender, receiver) = mpsc::channel(1);
        let rows = &self.0.tables[index].rows;
        let Pair { from, to } = pair;
        let reading = read_into(from.session.as_mut(), select, batch, sender);
        let writing = write_from(
            to.session.as_mut(),
            target,
            types,
            receiver,
            rows,
            &from.canceller,
        );
        let (read, written) = tokio::join!(reading, writing);
        match (written, read) {
            (Err(error), _) => Err((
                Side::To,
                CopyFailure::Query(through(to.tunnel.as_ref(), error)),
            )),
            (Ok(true), _) => Ok(()),
            (Ok(false), Err(error)) => Err((
                Side::From,
                CopyFailure::Query(through(from.tunnel.as_ref(), error)),
            )),
            (Ok(false), Ok(())) => Err((Side::From, CopyFailure::Query(Error::Cancelled))),
        }
    }

    /// After a failure: the transaction rolls back, and a MySQL table made by the copy goes.
    async fn undo(&self, index: usize, to: &mut Link, made: &Made) {
        let inner = &*self.0;
        if made.began {
            again_if_cancelled(to, "ROLLBACK").await;
        }
        if made.created {
            let sql = format!(
                "DROP TABLE {}.{}",
                quote_identifier(&inner.to.namespace, inner.kind),
                quote_identifier(&inner.tables[index].name, inner.kind)
            );
            again_if_cancelled(to, &sql).await;
        }
    }

    /// The foreign keys of the new tables done, on `to`, once every table had its turn. A key
    /// that cannot be added leaves its table done.
    async fn add_foreign_keys(&self, to: &mut Link) {
        let inner = &*self.0;
        let keys: Vec<(usize, KeyScript)> = (0..self.len())
            .filter(|&index| matches!(self.status(index).state, CopyState::Done))
            .flat_map(|index| {
                let keys = std::mem::take(&mut lock(&inner.tables[index].progress).keys);
                keys.into_iter().map(move |key| (index, key))
            })
            .collect();
        if keys.is_empty() {
            return;
        }
        inner.stage.send_replace(CopyStage::ForeignKeys);
        let cancellers = [Arc::clone(&to.canceller)];
        for (index, key) in keys {
            let reason = if self.stopped() {
                Some("the copy stopped before it was added".to_owned())
            } else if let Some(reason) = self.not_there(&key) {
                Some(reason)
            } else {
                let adding = async {
                    for sql in &key.sql {
                        to.run(sql).await?;
                    }
                    Ok::<_, Error>(())
                };
                match self.cancelling(adding, &cancellers).await.0 {
                    Ok(()) => None,
                    Err(error) => {
                        if is_lost(&error) {
                            self.stop(Stop::Failed {
                                side: Side::To,
                                error: error.clone(),
                            });
                        }
                        Some(error.to_string())
                    }
                }
            };
            if let Some(reason) = reason {
                self.note(
                    index,
                    MissingPart {
                        kind: PartKind::ForeignKey,
                        name: key.name,
                        reason,
                    },
                );
            }
        }
    }

    /// Why the table a key points at is not in the target, when the copy knows.
    fn not_there(&self, key: &KeyScript) -> Option<String> {
        let inner = &*self.0;
        if key.namespace == inner.to.namespace
            && let Some(index) = inner.tables.iter().position(|t| t.name == key.relation)
        {
            let made = matches!(inner.tables[index].plan, Plan::New);
            let done = matches!(self.status(index).state, CopyState::Done);
            return (made && !done).then(|| format!("{} was not copied", key.relation));
        }
        let place = (key.namespace.clone(), key.relation.clone());
        (!inner.present.contains(&place)).then(|| format!("{} is not there", key.relation))
    }
}

async fn begin(link: &mut Link, kind: DbKind, made: &mut Made) -> Result<()> {
    link.run(qd_sql::begin_to_write(kind)).await?;
    made.began = true;
    Ok(())
}

/// Runs one statement of `after_rows` in a savepoint: `Some` with the server's words when it fails
/// and the table goes on without it. `Err` when the savepoint cannot be gone back to, as when SQL
/// Server ended the transaction.
async fn late_part(link: &mut Link, kind: DbKind, sql: &str) -> Result<Option<String>> {
    let savepoint = qd_sql::savepoint("qd_copy", kind);
    link.run(&savepoint.set).await?;
    match link.run(sql).await {
        Ok(_) => {
            if let Some(release) = &savepoint.release {
                link.run(release).await?;
            }
            Ok(None)
        }
        Err(error) if is_lost(&error) || matches!(error, Error::Cancelled) => Err(error),
        Err(error) => {
            for sql in savepoint.undo() {
                link.run(sql).await?;
            }
            Ok(Some(error.to_string()))
        }
    }
}

/// A cancel sent just before the work ended can reach the next statement.
async fn again_if_cancelled(link: &mut Link, sql: &str) {
    if let Err(Error::Cancelled) = link.run(sql).await {
        let _ = link.run(sql).await;
    }
}

/// Sends the rows of `sql` batch by batch, and [`Batch::End`] once the read closed whole. Stops
/// when the writer is gone.
async fn read_into(
    session: &mut dyn Session,
    sql: &str,
    max: usize,
    sender: mpsc::Sender<Batch>,
) -> Result<()> {
    let mut execution = session.execute(sql).await?;
    let mut size = ExportBatch::new(max);
    let read = loop {
        match execution.next_batch(size.size()).await {
            Ok(rows) if rows.is_empty() => break Ok(true),
            Ok(rows) => {
                size.read(&rows);
                if sender.send(Batch::Rows(rows)).await.is_err() {
                    break Ok(false);
                }
            }
            Err(error) => break Err(error),
        }
    };
    let closed = execution.close().await;
    let whole = read?;
    closed?;
    if whole {
        let _ = sender.send(Batch::End).await;
    }
    Ok(())
}

/// Writes what [`read_into`] sends: `true` once it ended whole. When a write fails, the read is
/// cancelled before the receiver goes, so the source does not send the rest of the table first.
async fn write_from(
    session: &mut dyn Session,
    target: &InsertTarget,
    types: &[String],
    mut receiver: mpsc::Receiver<Batch>,
    rows: &AtomicU64,
    source: &Arc<dyn Canceller>,
) -> Result<bool> {
    loop {
        match receiver.recv().await {
            Some(Batch::Rows(batch)) => {
                if let Err(error) = session.write_rows(target, types, &batch).await {
                    let _ = source.cancel().await;
                    return Err(error);
                }
                rows.fetch_add(batch.len() as u64, Ordering::Relaxed);
            }
            Some(Batch::End) => return Ok(true),
            None => return Ok(false),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(name: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.to_owned(),
            type_name: "integer".to_owned(),
            ..ColumnInfo::default()
        }
    }

    fn generated(name: &str) -> ColumnInfo {
        ColumnInfo {
            generated: Some(qd_core::Generated {
                expression: Some("1".to_owned()),
                stored: true,
            }),
            ..column(name)
        }
    }

    #[test]
    fn columns_match_by_name_then_by_the_one_name_that_differs_in_case() {
        let source = [column("id"), column("Note"), column("total"), column("x")];
        let target = [
            column("note"),
            column("id"),
            column("TOTAL"),
            column("Total"),
        ];
        assert_eq!(matched(&source, &target), [(0, 1), (1, 0)]);
    }

    #[test]
    fn an_empty_table_says_what_stays_behind_and_what_takes_its_default() {
        let kind = DbKind::Postgres;
        let source = [
            column("id"),
            column("note"),
            generated("total"),
            column("sum"),
        ];
        let target = [
            column("id"),
            column("currency"),
            generated("sum"),
            generated("total"),
        ];
        assert_eq!(
            empty_state(&source, &target, kind),
            TargetState::Empty {
                left_behind: vec!["note".to_owned(), "sum".to_owned()],
                defaulted: vec!["currency".to_owned()],
            }
        );
        let target = [generated("id"), column("other")];
        assert_eq!(
            empty_state(&source, &target, kind),
            TargetState::NoColumnInCommon
        );
    }

    #[test]
    fn a_sql_server_rowversion_is_never_written() {
        let source = [column("id"), column("stamp")];
        let stamp = ColumnInfo {
            type_name: "timestamp".to_owned(),
            ..column("stamp")
        };
        let target = [column("id"), stamp];
        assert_eq!(written(&source, &target, DbKind::SqlServer), [(0, 0)]);
        assert_eq!(written(&source, &target, DbKind::Postgres).len(), 2);
    }

    #[test]
    fn two_configs_are_one_place_when_they_reach_the_same_schema() {
        let config = |text: &str| ConnectionConfig::from_url(text).unwrap().0;
        let secrets = Secrets::default();
        let side = |config, namespace| CopySide {
            config,
            secrets: &secrets,
            namespace,
        };
        let a = config("postgres://a@db:5432/shop");
        let b = config("postgres://b@db/shop");
        let other = config("postgres://a@db/other");
        assert!(same_place(
            side(&a, "public"),
            side(&b, "public"),
            DbKind::Postgres
        ));
        assert!(!same_place(
            side(&a, "public"),
            side(&b, "app"),
            DbKind::Postgres
        ));
        assert!(!same_place(
            side(&a, "public"),
            side(&other, "public"),
            DbKind::Postgres
        ));
        let mysql = config("mysql://a@db/shop");
        let mysql_other = config("mysql://a@db/other");
        assert!(same_place(
            side(&mysql, "shop"),
            side(&mysql_other, "shop"),
            DbKind::MySql
        ));
    }

    #[test]
    fn numbers_come_in_the_types_drivers_give() {
        assert_eq!(number(&Value::Int(1)), Some(1));
        assert_eq!(number(&Value::UInt(0)), Some(0));
        assert_eq!(number(&Value::Decimal("1".to_owned())), Some(1));
        assert_eq!(number(&Value::Text(" 0".to_owned())), Some(0));
        assert_eq!(number(&Value::Null), None);
    }
}
