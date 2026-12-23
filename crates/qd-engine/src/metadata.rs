//! The metadata connection of one saved connection and its cache: an actor holds a session of its
//! own and reads the catalog through the driver's [`Introspector`], one request at a time. It also
//! has the server check statements before they run.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::convert::Infallible;
use std::future::{Future, pending};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use futures_util::FutureExt;
use qd_core::{
    Checked, Column, ColumnInfo, ColumnOrigin, ConnectionConfig, DbKind, Error, FkAction,
    Namespace, Reference, Relation, RelationColumn, RelationDetails, RelationKind,
    RelationProperties, Result, ServerInfo, TableSize, TriggerInfo, Unchecked,
};
use qd_driver::{Canceller, Driver, Introspector, Session};
use qd_sql::Dialect;
use qd_tunnel::Tunnel;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use crate::catalog::{Catalog, Load};
use crate::edit::{self, Editable, NotEditable, Source};
use crate::tunnels::{self, Secrets, Tunnels};
use crate::{language, sql_kind};

/// How long the server gets to check a statement.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(5);
/// The longest statement a check sends.
pub const CHECK_MAX_BYTES: usize = 64 * 1024;
/// How long the server gets to give the sizes of a namespace's tables.
pub const SIZES_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a read nobody waits for gets to stop before it is cancelled again: one read is
/// several statements, and a cancel can fall between two of them.
const CANCEL_AGAIN: Duration = Duration::from_secs(1);

/// What a [`Metadata`] does with its reads. The default is for a person, who sees the tree and
/// refreshes it; an AI agent needs both.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MetadataOptions {
    /// A part asked for this long after it was read is read again, and a read that failed is
    /// never kept. `None` keeps both until [`Metadata::refresh`].
    pub max_age: Option<Duration>,
    /// Cancels a read, or a check, once nobody waits for it. Without it the read goes on and
    /// fills the cache.
    pub cancel_unwanted: bool,
}

/// A node of the schema tree, for [`Metadata::refresh`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    /// The connection: its namespaces and everything under them.
    Connection,
    /// A namespace: its relations and everything under them.
    Namespace(String),
    Relation {
        namespace: String,
        relation: String,
    },
}

/// Reads metadata for the shells and keeps it. Clones share the connection and the cache;
/// dropping the last one closes the connection. The password is never kept: after the
/// connection is lost, the cache stays and [`Metadata::connect`] opens it again.
#[derive(Clone)]
pub struct Metadata {
    shared: Arc<Shared>,
}

struct Shared {
    driver: Option<Arc<dyn Driver>>,
    config: ConnectionConfig,
    timeout: Duration,
    tunnels: Arc<Tunnels>,
    options: MetadataOptions,
    state: Mutex<State>,
    changes: watch::Sender<u64>,
    connecting: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct State {
    catalog: Arc<Catalog>,
    pending: Pending,
    next_id: u64,
    /// The actor that runs now, so one that ends late leaves a newer one alone.
    actor: u64,
    commands: Option<mpsc::UnboundedSender<Command>>,
    /// From the first connect on: MySQL and MariaDB differ only here.
    server: Option<ServerInfo>,
    /// The check each origin waits for, until the actor takes it: one per origin.
    checks: HashMap<u64, (String, oneshot::Sender<Checked>)>,
    options: MetadataOptions,
    /// With [`MetadataOptions::max_age`]: when each part was last asked of the server.
    asked: HashMap<(What, String, String), Instant>,
}

type Key = (String, String);

/// The parts of the cache, each read on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum What {
    Namespaces,
    Relations,
    Sizes,
    Columns,
    Details,
    References,
    Triggers,
    Properties,
}

/// Where the actor puts the answer of a read.
struct Reply<T> {
    answer: watch::Sender<Option<Result<T>>>,
    callers: Callers,
}

/// The callers of one read, seen by the actor; `None` when it does not matter whether any is
/// left.
#[derive(Default)]
struct Callers(Option<mpsc::Receiver<Infallible>>);

impl Callers {
    async fn gone(&mut self) {
        match &mut self.0 {
            Some(callers) => drop(callers.recv().await),
            None => pending().await,
        }
    }
}

/// One caller of a read. The read has a caller as long as one of these lives.
struct Caller<T> {
    answer: watch::Receiver<Option<Result<T>>>,
    waits: Option<mpsc::Sender<Infallible>>,
}

/// A read asked for, for callers that come while it runs.
struct Waiting<T> {
    id: u64,
    answer: watch::Receiver<Option<Result<T>>>,
    callers: Option<mpsc::WeakSender<Infallible>>,
}

impl<T: Clone> Caller<T> {
    fn waiting(&self, id: u64) -> Waiting<T> {
        Waiting {
            id,
            answer: self.answer.clone(),
            callers: self.waits.as_ref().map(mpsc::Sender::downgrade),
        }
    }

    async fn wait(mut self) -> Result<T> {
        match self.answer.wait_for(Option::is_some).await {
            Ok(value) => value.clone().unwrap_or_else(|| Err(lost())),
            Err(_) => Err(lost()),
        }
    }
}

impl<T> Waiting<T> {
    /// `None` once every caller has gone: the read is being cancelled, so ask again.
    fn join(&self) -> Option<Caller<T>> {
        let waits = match &self.callers {
            Some(callers) => Some(callers.upgrade()?),
            None => None,
        };
        Some(Caller {
            answer: self.answer.clone(),
            waits,
        })
    }
}

type Columns = Option<Arc<Vec<ColumnInfo>>>;
type Details = Option<Arc<RelationDetails>>;
/// A part of one relation: `None` when the relation does not exist.
type Found<T> = Option<Arc<T>>;
type Sizes = BTreeMap<String, TableSize>;

/// Reads asked for and not answered yet, each with an id. A part forgotten meanwhile loses its
/// entry, so the late answer goes to whoever asked and stays out of the cache.
#[derive(Default)]
struct Pending {
    namespaces: Option<Waiting<Arc<Vec<Namespace>>>>,
    relations: HashMap<String, Waiting<Arc<Vec<Relation>>>>,
    sizes: HashMap<String, Waiting<Arc<Sizes>>>,
    columns: HashMap<Key, Waiting<Columns>>,
    details: HashMap<Key, Waiting<Details>>,
    references: HashMap<Key, Waiting<Found<Vec<Reference>>>>,
    triggers: HashMap<Key, Waiting<Found<Vec<TriggerInfo>>>>,
    properties: HashMap<Key, Waiting<Found<RelationProperties>>>,
}

enum Command {
    Namespaces {
        id: u64,
        reply: Reply<Arc<Vec<Namespace>>>,
    },
    Relations {
        namespace: String,
        id: u64,
        reply: Reply<Arc<Vec<Relation>>>,
    },
    Sizes {
        namespace: String,
        id: u64,
        reply: Reply<Arc<Sizes>>,
    },
    Columns {
        namespace: String,
        wanted: Vec<(String, u64, Reply<Columns>)>,
    },
    Details {
        namespace: String,
        relation: String,
        id: u64,
        reply: Reply<Option<Arc<RelationDetails>>>,
    },
    References {
        namespace: String,
        relation: String,
        id: u64,
        reply: Reply<Found<Vec<Reference>>>,
    },
    Triggers {
        namespace: String,
        relation: String,
        id: u64,
        reply: Reply<Found<Vec<TriggerInfo>>>,
    },
    Properties {
        namespace: String,
        relation: String,
        id: u64,
        reply: Reply<Found<RelationProperties>>,
    },
    Ddl {
        namespace: String,
        relation: String,
        reply: oneshot::Sender<Result<Option<String>>>,
    },
    Origins {
        columns: Vec<(u32, i16)>,
        reply: oneshot::Sender<Result<Vec<Option<RelationColumn>>>>,
    },
    QueryOrigins {
        sql: String,
        reply: oneshot::Sender<Result<Vec<Option<RelationColumn>>>>,
    },
    /// The check `origin` waits for in [`State::checks`], if it still does.
    Check {
        origin: u64,
    },
    Close(oneshot::Sender<Result<()>>),
}

impl Metadata {
    pub(crate) fn new(
        driver: Option<Arc<dyn Driver>>,
        config: ConnectionConfig,
        timeout: Duration,
        tunnels: Arc<Tunnels>,
        options: MetadataOptions,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                driver,
                config,
                timeout,
                tunnels,
                options,
                state: Mutex::new(State {
                    options,
                    ..State::default()
                }),
                changes: watch::Sender::new(0),
                connecting: tokio::sync::Mutex::new(()),
            }),
        }
    }

    fn kind(&self) -> Result<DbKind> {
        sql_kind(&self.shared.config)
    }

    /// Opens the metadata connection, unless it is open, and starts its actor on the current tokio
    /// runtime. The cache stays as it was. With `ConnectionConfig::ssh` it goes through the tunnel
    /// of the connection's sessions, or opens one.
    pub async fn connect(&self, secrets: &Secrets) -> Result<()> {
        let _one_at_a_time = self.shared.connecting.lock().await;
        if self.is_connected() {
            return Ok(());
        }
        let config = &self.shared.config;
        let kind = self.kind()?;
        let driver = self
            .shared
            .driver
            .clone()
            .ok_or_else(|| Error::Unsupported(format!("no driver for {kind:?}")))?;
        let (routed, tunnel) = self.shared.tunnels.route(config, secrets).await?;
        let session = driver
            .connect(&routed, secrets.database.as_ref())
            .await
            .map_err(|error| tunnels::explain(tunnel.as_ref(), error))?;
        let (commands, receiver) = mpsc::unbounded_channel();
        let actor = {
            let mut state = self.shared.lock();
            state.actor += 1;
            state.commands = Some(commands);
            state.server = Some(session.server().clone());
            state.actor
        };
        tokio::spawn(run(Actor {
            session,
            introspector: driver.introspector(),
            commands: receiver,
            shared: Arc::downgrade(&self.shared),
            id: actor,
            timeout: self.shared.timeout,
            cancel_unwanted: self.shared.options.cancel_unwanted,
            _tunnel: tunnel,
        }));
        self.shared.notify();
        Ok(())
    }

    pub fn is_connected(&self) -> bool {
        self.shared
            .lock()
            .commands
            .as_ref()
            .is_some_and(|commands| !commands.is_closed())
    }

    /// The server as it named itself at the last connect, kept after the connection is lost;
    /// `None` before the first.
    pub fn server(&self) -> Option<ServerInfo> {
        self.shared.lock().server.clone()
    }

    /// The cache as it is now, without waiting.
    pub fn snapshot(&self) -> Arc<Catalog> {
        Arc::clone(&self.shared.lock().catalog)
    }

    /// A number that goes up each time the cache or the connection changes.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.shared.changes.subscribe()
    }

    pub fn estimated_bytes(&self) -> usize {
        self.snapshot().estimated_bytes()
    }

    /// From the cache, or read once for every caller that asks while the read runs.
    pub async fn namespaces(&self) -> Result<Arc<Vec<Namespace>>> {
        let answer = {
            let mut state = self.shared.lock();
            match state.catalog.namespaces() {
                Load::Loaded(namespaces) if state.is_fresh(What::Namespaces, "", "") => {
                    return Ok(namespaces);
                }
                Load::Failed(error) if state.keeps_failures() => return Err(error),
                _ => {}
            }
            match state.pending.namespaces.as_ref().and_then(Waiting::join) {
                Some(answer) => answer,
                None => {
                    let (id, reply, answer) = state.ask(What::Namespaces, "", "")?;
                    state.send(Command::Namespaces { id, reply })?;
                    state.pending.namespaces = Some(answer.waiting(id));
                    state.catalog_mut().set_namespaces(Load::Loading);
                    self.shared.notify();
                    answer
                }
            }
        };
        answer.wait().await
    }

    /// Relations of `namespace`, from the cache or read once; none when it does not exist.
    pub async fn relations(&self, namespace: &str) -> Result<Arc<Vec<Relation>>> {
        let answer = {
            let mut state = self.shared.lock();
            match state.catalog.relations(namespace) {
                Load::Loaded(relations) if state.is_fresh(What::Relations, namespace, "") => {
                    return Ok(relations);
                }
                Load::Failed(error) if state.keeps_failures() => return Err(error),
                _ => {}
            }
            match state
                .pending
                .relations
                .get(namespace)
                .and_then(Waiting::join)
            {
                Some(answer) => answer,
                None => {
                    let (id, reply, answer) = state.ask(What::Relations, namespace, "")?;
                    state.send(Command::Relations {
                        namespace: namespace.to_owned(),
                        id,
                        reply,
                    })?;
                    state
                        .pending
                        .relations
                        .insert(namespace.to_owned(), answer.waiting(id));
                    state.catalog_mut().set_relations(namespace, Load::Loading);
                    self.shared.notify();
                    answer
                }
            }
        };
        answer.wait().await
    }

    /// The size of each table of `namespace` that has one, from the cache or read once for the
    /// whole namespace, within [`SIZES_TIMEOUT`]. A read that fails stays failed until
    /// [`Metadata::refresh`] of the namespace or the connection.
    pub async fn sizes(&self, namespace: &str) -> Result<Arc<Sizes>> {
        let answer = {
            let mut state = self.shared.lock();
            match state.catalog.sizes(namespace) {
                Load::Loaded(sizes) if state.is_fresh(What::Sizes, namespace, "") => {
                    return Ok(sizes);
                }
                Load::Failed(error) if state.keeps_failures() => return Err(error),
                _ => {}
            }
            match state.pending.sizes.get(namespace).and_then(Waiting::join) {
                Some(answer) => answer,
                None => {
                    let (id, reply, answer) = state.ask(What::Sizes, namespace, "")?;
                    state.send(Command::Sizes {
                        namespace: namespace.to_owned(),
                        id,
                        reply,
                    })?;
                    state
                        .pending
                        .sizes
                        .insert(namespace.to_owned(), answer.waiting(id));
                    state.catalog_mut().set_sizes(namespace, Load::Loading);
                    self.shared.notify();
                    answer
                }
            }
        };
        answer.wait().await
    }

    /// Columns of each relation found, in one read for those not in the cache. A relation that does
    /// not exist, or whose columns failed before, is left out; the snapshot shows why.
    pub async fn columns(
        &self,
        namespace: &str,
        relations: &[&str],
    ) -> Result<BTreeMap<String, Arc<Vec<ColumnInfo>>>> {
        let mut found = BTreeMap::new();
        let mut waits = Vec::new();
        {
            let mut state = self.shared.lock();
            let mut missing = Vec::new();
            let mut seen = BTreeSet::new();
            for &relation in relations {
                if !seen.insert(relation) {
                    continue;
                }
                match state.catalog.columns(namespace, relation) {
                    Load::Loaded(columns) if state.is_fresh(What::Columns, namespace, relation) => {
                        found.insert(relation.to_owned(), columns);
                        continue;
                    }
                    Load::Failed(_) if state.keeps_failures() => continue,
                    _ => {}
                }
                let key = (namespace.to_owned(), relation.to_owned());
                match state.pending.columns.get(&key).and_then(Waiting::join) {
                    Some(answer) => waits.push((relation.to_owned(), answer)),
                    None => missing.push(relation),
                }
            }
            if !missing.is_empty() {
                let mut wanted = Vec::new();
                for &relation in &missing {
                    let (id, reply, answer) = state.ask(What::Columns, namespace, relation)?;
                    wanted.push((relation.to_owned(), id, reply));
                    let key = (namespace.to_owned(), relation.to_owned());
                    state.pending.columns.insert(key, answer.waiting(id));
                    waits.push((relation.to_owned(), answer));
                    state
                        .catalog_mut()
                        .set_columns(namespace, relation, Load::Loading);
                }
                let command = Command::Columns {
                    namespace: namespace.to_owned(),
                    wanted,
                };
                if let Err(error) = state.send(command) {
                    state.forget_pending_columns(namespace, &missing);
                    return Err(error);
                }
                self.shared.notify();
            }
        }
        for (relation, answer) in waits {
            if let Some(columns) = answer.wait().await? {
                found.insert(relation, columns);
            }
        }
        Ok(found)
    }

    /// Columns, indexes and keys, from the cache or read once; `None` when the relation does
    /// not exist. The columns also fill the cache for [`Metadata::columns`].
    pub async fn details(
        &self,
        namespace: &str,
        relation: &str,
    ) -> Result<Option<Arc<RelationDetails>>> {
        let answer = {
            let mut state = self.shared.lock();
            match state.catalog.details(namespace, relation) {
                Load::Loaded(details) if state.is_fresh(What::Details, namespace, relation) => {
                    return Ok(Some(details));
                }
                Load::Failed(error) if state.keeps_failures() => return Err(error),
                _ => {}
            }
            let key = (namespace.to_owned(), relation.to_owned());
            match state.pending.details.get(&key).and_then(Waiting::join) {
                Some(answer) => answer,
                None => {
                    let (id, reply, answer) = state.ask(What::Details, namespace, relation)?;
                    state.send(Command::Details {
                        namespace: namespace.to_owned(),
                        relation: relation.to_owned(),
                        id,
                        reply,
                    })?;
                    state.pending.details.insert(key, answer.waiting(id));
                    state
                        .catalog_mut()
                        .set_details(namespace, relation, Load::Loading);
                    self.shared.notify();
                    answer
                }
            }
        };
        answer.wait().await
    }

    /// Foreign keys of other relations that point at this one, from the cache or read once;
    /// `None` when the relation does not exist.
    pub async fn references(
        &self,
        namespace: &str,
        relation: &str,
    ) -> Result<Found<Vec<Reference>>> {
        self.part(namespace, relation).await
    }

    /// The foreign keys of other relations, or of this one, that delete their rows with the rows of
    /// this relation (`ON DELETE CASCADE`), for the preview of a save that deletes rows. Only the
    /// first level: rows those delete in turn are not followed. Empty when the relation does not
    /// exist.
    pub async fn cascades(&self, namespace: &str, relation: &str) -> Result<Vec<Reference>> {
        let found = self.references(namespace, relation).await?;
        Ok(found
            .iter()
            .flat_map(|references| references.iter())
            .filter(|reference| reference.on_delete == Some(FkAction::Cascade))
            .cloned()
            .collect())
    }

    /// Triggers, from the cache or read once; `None` when the relation does not exist.
    pub async fn triggers(
        &self,
        namespace: &str,
        relation: &str,
    ) -> Result<Found<Vec<TriggerInfo>>> {
        self.part(namespace, relation).await
    }

    /// Size, row estimate, comment and the rest, from the cache or read once; `None` when the
    /// relation does not exist.
    pub async fn properties(
        &self,
        namespace: &str,
        relation: &str,
    ) -> Result<Found<RelationProperties>> {
        self.part(namespace, relation).await
    }

    async fn part<T: Part>(&self, namespace: &str, relation: &str) -> Result<Found<T>> {
        let answer = {
            let mut state = self.shared.lock();
            match T::get(&state.catalog, namespace, relation) {
                Load::Loaded(found) if state.is_fresh(T::WHAT, namespace, relation) => {
                    return Ok(Some(found));
                }
                Load::Failed(error) if state.keeps_failures() => return Err(error),
                _ => {}
            }
            let key = (namespace.to_owned(), relation.to_owned());
            let running = T::pending(&mut state.pending)
                .get(&key)
                .and_then(Waiting::join);
            match running {
                Some(answer) => answer,
                None => {
                    let (id, reply, answer) = state.ask(T::WHAT, namespace, relation)?;
                    state.send(T::command(
                        namespace.to_owned(),
                        relation.to_owned(),
                        id,
                        reply,
                    ))?;
                    T::pending(&mut state.pending).insert(key, answer.waiting(id));
                    T::set(state.catalog_mut(), namespace, relation, Load::Loading);
                    self.shared.notify();
                    answer
                }
            }
        };
        answer.wait().await
    }

    /// Read each time, never kept; `None` when the relation does not exist.
    pub async fn ddl(&self, namespace: &str, relation: &str) -> Result<Option<String>> {
        let (reply, answer) = oneshot::channel();
        self.shared.lock().send(Command::Ddl {
            namespace: namespace.to_owned(),
            relation: relation.to_owned(),
            reply,
        })?;
        answer.await.unwrap_or_else(|_| Err(lost()))
    }

    /// Whether the result of `statement`, with the columns its run reported, can be edited, and
    /// how. Reads the table's columns, and on PostgreSQL and SQL Server where the columns come
    /// from, over the metadata connection. A table not in the cache is looked for again once, after
    /// its namespace is read again.
    pub async fn editable(&self, columns: &[Column], statement: &str) -> Result<Editable> {
        let config = &self.shared.config;
        let kind = self.kind()?;
        if config.read_only {
            return Ok(Editable::No(NotEditable::ReadOnlyConnection));
        }
        let can = kind.capabilities();
        if let Some(reason) = edit::statement_reason(statement, self.dialect()?) {
            return Ok(Editable::No(reason));
        }
        let sources = if can.results_name_origins {
            self.sources(columns).await?
        } else {
            match self.traced(columns, statement).await? {
                Ok(sources) => sources,
                Err(reason) => return Ok(Editable::No(reason)),
            }
        };
        let (namespace, table, known) = match edit::one_table(&sources) {
            Ok(table) => table,
            Err(reason) => return Ok(Editable::No(reason)),
        };
        if can.origins_skip_views && !edit::names_table(statement, &namespace, &table, kind) {
            return Ok(Editable::No(NotEditable::NotNamed { table }));
        }
        let (table, relation_kind) = match known {
            Some(relation_kind) => (table, relation_kind),
            None => match self.relation_kind(&namespace, &table).await? {
                Some(found) => found,
                None => return Ok(Editable::No(NotEditable::TableNotFound { table })),
            },
        };
        if relation_kind != RelationKind::Table {
            return Ok(Editable::No(NotEditable::NotATable {
                table,
                kind: relation_kind,
            }));
        }
        let found = self.columns(&namespace, &[table.as_str()]).await?;
        let Some(table_columns) = found.get(&table) else {
            return Ok(Editable::No(NotEditable::TableNotFound { table }));
        };
        Ok(edit::target(
            namespace,
            table,
            columns,
            &sources,
            table_columns,
            kind,
        ))
    }

    /// Only the server tells MySQL from MariaDB, so only there must the connection be open.
    fn dialect(&self) -> Result<Dialect> {
        let kind = self.kind()?;
        if let Some(dialect) = Dialect::of(kind, None) {
            return Ok(dialect);
        }
        let state = self.shared.lock();
        let server = state.server.as_ref().ok_or_else(not_open)?;
        Ok(Dialect::of_server(kind, &server.product))
    }

    async fn sources(&self, columns: &[Column]) -> Result<Vec<Source>> {
        let oids: Vec<(u32, i16)> = columns
            .iter()
            .filter_map(|column| match column.origin {
                Some(ColumnOrigin::Oid { table, column }) => Some((table, column)),
                _ => None,
            })
            .collect();
        let mut named = if oids.is_empty() {
            Vec::new()
        } else {
            self.origins(oids).await?
        }
        .into_iter();
        Ok(columns
            .iter()
            .map(|column| match &column.origin {
                None => Source::Expression,
                Some(ColumnOrigin::Oid { table, .. }) => match named.next().flatten() {
                    Some(found) => Source::Table {
                        namespace: found.namespace,
                        relation: found.relation,
                        column: found.column,
                        kind: Some(found.kind),
                    },
                    None => Source::Unseen { oid: *table },
                },
                Some(ColumnOrigin::Named {
                    namespace,
                    relation,
                    column,
                }) => Source::Table {
                    namespace: namespace.clone(),
                    relation: relation.clone(),
                    column: column.clone(),
                    kind: None,
                },
            })
            .collect())
    }

    /// SQL Server reports no origin with a column: the server describes the statement again,
    /// without running it. The metadata connection does not see a temporary table of the tab, nor a
    /// table its open transaction made; the server's error says which.
    async fn traced(
        &self,
        columns: &[Column],
        statement: &str,
    ) -> Result<std::result::Result<Vec<Source>, NotEditable>> {
        let (reply, answer) = oneshot::channel();
        self.shared.lock().send(Command::QueryOrigins {
            sql: statement.to_owned(),
            reply,
        })?;
        let origins = match answer.await.unwrap_or_else(|_| Err(lost())) {
            Ok(origins) => origins,
            Err(Error::Database(error)) => {
                return Ok(Err(NotEditable::Untraced {
                    message: error.message,
                }));
            }
            Err(other) => return Err(other),
        };
        if origins.len() != columns.len() {
            return Ok(Err(NotEditable::NoTableColumn));
        }
        Ok(Ok(origins
            .into_iter()
            .map(|origin| match origin {
                Some(found) => Source::Table {
                    namespace: found.namespace,
                    relation: found.relation,
                    column: found.column,
                    kind: None,
                },
                None => Source::Expression,
            })
            .collect()))
    }

    async fn origins(&self, columns: Vec<(u32, i16)>) -> Result<Vec<Option<RelationColumn>>> {
        let (reply, answer) = oneshot::channel();
        self.shared
            .lock()
            .send(Command::Origins { columns, reply })?;
        answer.await.unwrap_or_else(|_| Err(lost()))
    }

    /// The relation's name as listed, and its kind.
    async fn relation_kind(
        &self,
        namespace: &str,
        table: &str,
    ) -> Result<Option<(String, RelationKind)>> {
        let kind = self.kind()?;
        let find = |relations: &[Relation]| {
            relations
                .iter()
                .find(|relation| relation.name == table)
                .or_else(|| {
                    relations
                        .iter()
                        .find(|relation| qd_sql::same_name(&relation.name, table, kind))
                })
                .map(|relation| (relation.name.clone(), relation.kind))
        };
        if let Ok(relations) = self.relations(namespace).await
            && let Some(found) = find(&relations)
        {
            return Ok(Some(found));
        }
        self.refresh(Node::Namespace(namespace.to_owned())).await?;
        Ok(find(&self.relations(namespace).await?))
    }

    /// Has the server read `sql` without running it. Nothing is sent for a statement that is empty,
    /// longer than [`CHECK_MAX_BYTES`] or holds a password, nor while the connection is not open: a
    /// check never opens it. `origin` is who asks, a tab or a command: a newer check of the same
    /// origin takes the place of one still queued, which gets [`Unchecked::Replaced`]. With `names`
    /// off an error about a name the server does not have counts as [`Checked::Fine`]: the tab's
    /// session sees what this connection does not ([`SessionHandle::check_names`]). The server gets
    /// [`CHECK_TIMEOUT`], then the check is cancelled. Nothing goes to the history or a log.
    ///
    /// [`SessionHandle::check_names`]: crate::SessionHandle::check_names
    pub async fn check(&self, origin: u64, sql: &str, names: bool) -> Checked {
        let Ok(kind) = self.kind() else {
            return Checked::Unchecked(Unchecked::Unsupported);
        };
        let unsent = if sql.len() > CHECK_MAX_BYTES {
            Some(Unchecked::TooLong)
        } else if !language::has_content(sql, kind) {
            Some(Unchecked::Empty)
        } else if language::contains_password(sql, kind) {
            Some(Unchecked::Password)
        } else {
            None
        };
        if let Some(reason) = unsent {
            return Checked::Unchecked(reason);
        }
        let answer = {
            let mut state = self.shared.lock();
            if state.check_open().is_err() {
                return Checked::Unchecked(Unchecked::NotConnected);
            }
            let (reply, answer) = oneshot::channel();
            match state.checks.insert(origin, (sql.to_owned(), reply)) {
                Some((_, older)) => {
                    let _ = older.send(Checked::Unchecked(Unchecked::Replaced));
                }
                None => {
                    if state.send(Command::Check { origin }).is_err() {
                        state.checks.remove(&origin);
                        return Checked::Unchecked(Unchecked::NotConnected);
                    }
                }
            }
            answer
        };
        match answer
            .await
            .unwrap_or(Checked::Unchecked(Unchecked::ConnectionLost))
        {
            Checked::Problem {
                missing_name: true, ..
            } if !names => Checked::Fine,
            checked => checked,
        }
    }

    /// Forgets the node and everything under it, then reads the node again: its namespaces,
    /// its relations, or its details. Children the tree shows open are for the shell to ask
    /// for again. Without a connection the cache stays as it is.
    pub async fn refresh(&self, node: Node) -> Result<()> {
        {
            let mut state = self.shared.lock();
            state.check_open()?;
            match &node {
                Node::Connection => state.forget_all(),
                Node::Namespace(namespace) => state.forget_namespace(namespace),
                Node::Relation {
                    namespace,
                    relation,
                } => state.forget_relation(namespace, relation),
            }
        }
        self.shared.notify();
        match node {
            Node::Connection => self.namespaces().await.map(drop),
            Node::Namespace(namespace) => self.relations(&namespace).await.map(drop),
            Node::Relation {
                namespace,
                relation,
            } => self.details(&namespace, &relation).await.map(drop),
        }
    }

    /// Forgets the whole cache, after a statement that changes the schema. Reads under way still
    /// answer whoever asked, and stay out of the cache.
    pub fn invalidate(&self) {
        self.shared.lock().forget_all();
        self.shared.notify();
    }

    /// Closes the connection after the reads already asked for; the cache stays.
    pub async fn close(&self) -> Result<()> {
        let Some(commands) = self.shared.lock().commands.take() else {
            return Ok(());
        };
        self.shared.notify();
        let (reply, answer) = oneshot::channel();
        if commands.send(Command::Close(reply)).is_err() {
            return Ok(());
        }
        answer.await.unwrap_or(Ok(()))
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn notify(&self) {
        self.changes.send_modify(|generation| *generation += 1);
    }
}

impl State {
    fn catalog_mut(&mut self) -> &mut Catalog {
        Arc::make_mut(&mut self.catalog)
    }

    fn check_open(&self) -> Result<()> {
        if self.commands.as_ref().is_none_or(|c| c.is_closed()) {
            return Err(not_open());
        }
        Ok(())
    }

    /// A new read: its id, where the actor answers, where its first caller waits. Fails at once
    /// when the connection is not open, leaving the cache as it was.
    fn ask<T>(
        &mut self,
        what: What,
        namespace: &str,
        relation: &str,
    ) -> Result<(u64, Reply<T>, Caller<T>)> {
        self.check_open()?;
        self.next_id += 1;
        if self.options.max_age.is_some() {
            let part = (what, namespace.to_owned(), relation.to_owned());
            self.asked.insert(part, Instant::now());
        }
        let (reply, answer) = watch::channel(None);
        let (waits, callers) = if self.options.cancel_unwanted {
            let (waits, callers) = mpsc::channel(1);
            (Some(waits), Some(callers))
        } else {
            (None, None)
        };
        let reply = Reply {
            answer: reply,
            callers: Callers(callers),
        };
        Ok((self.next_id, reply, Caller { answer, waits }))
    }

    /// Counted from when the part was asked for, not from the answer: what changed in between
    /// may not be in it.
    fn is_fresh(&self, what: What, namespace: &str, relation: &str) -> bool {
        self.options.max_age.is_none_or(|age| {
            self.asked
                .get(&(what, namespace.to_owned(), relation.to_owned()))
                .is_some_and(|asked| asked.elapsed() < age)
        })
    }

    fn keeps_failures(&self) -> bool {
        self.options.max_age.is_none()
    }

    fn send(&self, command: Command) -> Result<()> {
        self.commands
            .as_ref()
            .ok_or_else(not_open)?
            .send(command)
            .map_err(|_| not_open())
    }

    fn forget_all(&mut self) {
        self.catalog = Arc::default();
        self.pending = Pending::default();
        self.asked.clear();
    }

    fn forget_namespace(&mut self, namespace: &str) {
        self.catalog_mut().forget_namespace(namespace);
        let pending = &mut self.pending;
        pending.relations.remove(namespace);
        pending.sizes.remove(namespace);
        pending.columns.retain(|(ns, _), _| ns != namespace);
        pending.details.retain(|(ns, _), _| ns != namespace);
        pending.references.retain(|(ns, _), _| ns != namespace);
        pending.triggers.retain(|(ns, _), _| ns != namespace);
        pending.properties.retain(|(ns, _), _| ns != namespace);
    }

    fn forget_relation(&mut self, namespace: &str, relation: &str) {
        self.catalog_mut().forget_relation(namespace, relation);
        let key = (namespace.to_owned(), relation.to_owned());
        self.pending.columns.remove(&key);
        self.pending.details.remove(&key);
        self.pending.references.remove(&key);
        self.pending.triggers.remove(&key);
        self.pending.properties.remove(&key);
    }

    fn forget_pending_columns(&mut self, namespace: &str, relations: &[&str]) {
        for &relation in relations {
            let key = (namespace.to_owned(), relation.to_owned());
            if self.pending.columns.remove(&key).is_some() {
                self.catalog_mut()
                    .set_columns(namespace, relation, Load::NotLoaded);
            }
        }
    }

    /// Whether the read `id` still stands for its part, which then stops being pending.
    fn take<T>(entry: &mut Option<Waiting<T>>, id: u64) -> bool {
        if entry.as_ref().is_some_and(|waiting| waiting.id == id) {
            *entry = None;
            return true;
        }
        false
    }

    fn take_from<K: std::hash::Hash + Eq, T>(
        map: &mut HashMap<K, Waiting<T>>,
        key: &K,
        id: u64,
    ) -> bool {
        if map.get(key).is_some_and(|waiting| waiting.id == id) {
            map.remove(key);
            return true;
        }
        false
    }

    /// The actor stopped: reads still queued die with it, and their parts go back to not
    /// loaded.
    fn end(&mut self, actor: u64) -> bool {
        if self.actor != actor {
            return false;
        }
        self.commands = None;
        self.checks.clear();
        let pending = std::mem::take(&mut self.pending);
        let catalog = self.catalog_mut();
        if pending.namespaces.is_some() {
            catalog.set_namespaces(Load::NotLoaded);
        }
        for namespace in pending.relations.keys() {
            catalog.set_relations(namespace, Load::NotLoaded);
        }
        for namespace in pending.sizes.keys() {
            catalog.set_sizes(namespace, Load::NotLoaded);
        }
        for (namespace, relation) in pending.columns.keys() {
            catalog.set_columns(namespace, relation, Load::NotLoaded);
        }
        for (namespace, relation) in pending.details.keys() {
            catalog.set_details(namespace, relation, Load::NotLoaded);
        }
        for (namespace, relation) in pending.references.keys() {
            catalog.set_references(namespace, relation, Load::NotLoaded);
        }
        for (namespace, relation) in pending.triggers.keys() {
            catalog.set_triggers(namespace, relation, Load::NotLoaded);
        }
        for (namespace, relation) in pending.properties.keys() {
            catalog.set_properties(namespace, relation, Load::NotLoaded);
        }
        true
    }
}

/// A part of one relation that is read and kept on its own: where it sits in the cache, which
/// reads of it are pending, and the command that reads it.
trait Part: Sized + Send + Sync + 'static {
    const WHAT: What;
    fn get(catalog: &Catalog, namespace: &str, relation: &str) -> Load<Self>;
    fn set(catalog: &mut Catalog, namespace: &str, relation: &str, load: Load<Self>);
    fn pending(pending: &mut Pending) -> &mut HashMap<Key, Waiting<Found<Self>>>;
    fn command(namespace: String, relation: String, id: u64, reply: Reply<Found<Self>>) -> Command;
}

impl Part for Vec<Reference> {
    const WHAT: What = What::References;

    fn get(catalog: &Catalog, namespace: &str, relation: &str) -> Load<Self> {
        catalog.references(namespace, relation)
    }

    fn set(catalog: &mut Catalog, namespace: &str, relation: &str, load: Load<Self>) {
        catalog.set_references(namespace, relation, load);
    }

    fn pending(pending: &mut Pending) -> &mut HashMap<Key, Waiting<Found<Self>>> {
        &mut pending.references
    }

    fn command(namespace: String, relation: String, id: u64, reply: Reply<Found<Self>>) -> Command {
        Command::References {
            namespace,
            relation,
            id,
            reply,
        }
    }
}

impl Part for Vec<TriggerInfo> {
    const WHAT: What = What::Triggers;

    fn get(catalog: &Catalog, namespace: &str, relation: &str) -> Load<Self> {
        catalog.triggers(namespace, relation)
    }

    fn set(catalog: &mut Catalog, namespace: &str, relation: &str, load: Load<Self>) {
        catalog.set_triggers(namespace, relation, load);
    }

    fn pending(pending: &mut Pending) -> &mut HashMap<Key, Waiting<Found<Self>>> {
        &mut pending.triggers
    }

    fn command(namespace: String, relation: String, id: u64, reply: Reply<Found<Self>>) -> Command {
        Command::Triggers {
            namespace,
            relation,
            id,
            reply,
        }
    }
}

impl Part for RelationProperties {
    const WHAT: What = What::Properties;

    fn get(catalog: &Catalog, namespace: &str, relation: &str) -> Load<Self> {
        catalog.properties(namespace, relation)
    }

    fn set(catalog: &mut Catalog, namespace: &str, relation: &str, load: Load<Self>) {
        catalog.set_properties(namespace, relation, load);
    }

    fn pending(pending: &mut Pending) -> &mut HashMap<Key, Waiting<Found<Self>>> {
        &mut pending.properties
    }

    fn command(namespace: String, relation: String, id: u64, reply: Reply<Found<Self>>) -> Command {
        Command::Properties {
            namespace,
            relation,
            id,
            reply,
        }
    }
}

/// What a finished read leaves in the cache. A lost connection leaves nothing, nor does a read
/// cancelled because nobody waited: the part was never read, and is read when asked for again.
fn load_of<T>(result: &Result<Arc<T>>) -> Load<T> {
    match result {
        Ok(value) => Load::Loaded(Arc::clone(value)),
        Err(Error::ConnectionLost { .. } | Error::Cancelled) => Load::NotLoaded,
        Err(error) => Load::Failed(error.clone()),
    }
}

fn not_open() -> Error {
    Error::ConnectionLost {
        message: "the metadata connection is not open".to_owned(),
    }
}

fn lost() -> Error {
    Error::ConnectionLost {
        message: "the metadata connection closed".to_owned(),
    }
}

struct Actor {
    session: Box<dyn Session>,
    introspector: Arc<dyn Introspector>,
    commands: mpsc::UnboundedReceiver<Command>,
    /// Weak, so dropping the last [`Metadata`] drops the sender and ends the actor.
    shared: Weak<Shared>,
    id: u64,
    timeout: Duration,
    cancel_unwanted: bool,
    /// Open while the actor runs.
    _tunnel: Option<Tunnel>,
}

async fn run(mut actor: Actor) {
    let canceller = actor.session.canceller();
    let mut close_reply = None;
    while let Some(command) = actor.commands.recv().await {
        if let Command::Close(reply) = command {
            close_reply = Some(reply);
            break;
        }
        if actor.serve(command, &canceller).await.is_err() {
            break;
        }
    }
    if let Some(shared) = actor.shared.upgrade()
        && shared.lock().end(actor.id)
    {
        shared.notify();
    }
    let closed = actor.session.close().await;
    if let Some(reply) = close_reply {
        let _ = reply.send(closed);
    }
}

/// The connection is gone; the actor stops.
struct Lost;

impl Actor {
    async fn serve(
        &mut self,
        command: Command,
        canceller: &Arc<dyn Canceller>,
    ) -> Result<(), Lost> {
        let session = self.session.as_mut();
        let introspector = self.introspector.as_ref();
        let limit = self.timeout;
        match command {
            Command::Namespaces { id, mut reply } => {
                let result = wanted(
                    introspector.namespaces(session),
                    reply.callers.gone(),
                    canceller,
                    limit,
                )
                .await
                .map(Arc::new);
                self.write(|state| {
                    if State::take(&mut state.pending.namespaces, id) {
                        state.catalog_mut().set_namespaces(load_of(&result));
                        return true;
                    }
                    false
                });
                answer(reply, result)
            }
            Command::Relations {
                namespace,
                id,
                mut reply,
            } => {
                let result = wanted(
                    introspector.relations(session, &namespace),
                    reply.callers.gone(),
                    canceller,
                    limit,
                )
                .await
                .map(Arc::new);
                self.write(|state| {
                    if State::take_from(&mut state.pending.relations, &namespace, id) {
                        state
                            .catalog_mut()
                            .set_relations(&namespace, load_of(&result));
                        return true;
                    }
                    false
                });
                answer(reply, result)
            }
            Command::Sizes {
                namespace,
                id,
                mut reply,
            } => {
                let result = wanted(
                    introspector.table_sizes(session, &namespace),
                    reply.callers.gone(),
                    canceller,
                    limit.min(SIZES_TIMEOUT),
                )
                .await
                .map(Arc::new);
                self.write(|state| {
                    if State::take_from(&mut state.pending.sizes, &namespace, id) {
                        state.catalog_mut().set_sizes(&namespace, load_of(&result));
                        return true;
                    }
                    false
                });
                answer(reply, result)
            }
            Command::Columns {
                namespace,
                mut wanted,
            } => {
                let mut callers: Vec<Callers> = wanted
                    .iter_mut()
                    .map(|(.., reply)| std::mem::take(&mut reply.callers))
                    .collect();
                let all_gone = async {
                    for callers in &mut callers {
                        callers.gone().await;
                    }
                };
                let names: Vec<&str> = wanted.iter().map(|(r, ..)| r.as_str()).collect();
                let result: Result<BTreeMap<String, Arc<Vec<ColumnInfo>>>> = self::wanted(
                    introspector.columns(session, &namespace, &names),
                    all_gone,
                    canceller,
                    limit,
                )
                .await
                .map(|columns| {
                    columns
                        .into_iter()
                        .map(|(name, columns)| (name, Arc::new(trimmed(columns))))
                        .collect()
                });
                self.write(|state| {
                    let mut changed = false;
                    for (relation, id, _) in &wanted {
                        let key = (namespace.clone(), relation.clone());
                        if !State::take_from(&mut state.pending.columns, &key, *id) {
                            continue;
                        }
                        let load = match &result {
                            Ok(found) => found
                                .get(relation)
                                .map_or(Load::NotLoaded, |c| Load::Loaded(Arc::clone(c))),
                            Err(error) => load_of::<Vec<ColumnInfo>>(&Err(error.clone())),
                        };
                        state.catalog_mut().set_columns(&namespace, relation, load);
                        changed = true;
                    }
                    changed
                });
                let lost = matches!(result, Err(Error::ConnectionLost { .. }));
                for (relation, _, reply) in wanted {
                    let answer = match &result {
                        Ok(found) => Ok(found.get(&relation).cloned()),
                        Err(error) => Err(error.clone()),
                    };
                    reply.answer.send_replace(Some(answer));
                }
                if lost { Err(Lost) } else { Ok(()) }
            }
            Command::Details {
                namespace,
                relation,
                id,
                mut reply,
            } => {
                let result = wanted(
                    introspector.details(session, &namespace, &relation),
                    reply.callers.gone(),
                    canceller,
                    limit,
                )
                .await
                .map(|details| {
                    details.map(|mut details| {
                        details.columns.shrink_to_fit();
                        details.indexes.shrink_to_fit();
                        details.keys.shrink_to_fit();
                        Arc::new(details)
                    })
                });
                self.write(|state| {
                    let key = (namespace.clone(), relation.clone());
                    if !State::take_from(&mut state.pending.details, &key, id) {
                        return false;
                    }
                    let catalog = state.catalog_mut();
                    match &result {
                        Ok(Some(details)) => {
                            let columns = Arc::new(details.columns.clone());
                            catalog.set_columns(&namespace, &relation, Load::Loaded(columns));
                            catalog.set_details(
                                &namespace,
                                &relation,
                                Load::Loaded(Arc::clone(details)),
                            );
                        }
                        Ok(None) => catalog.forget_relation(&namespace, &relation),
                        Err(error) => catalog.set_details(
                            &namespace,
                            &relation,
                            load_of::<RelationDetails>(&Err(error.clone())),
                        ),
                    }
                    true
                });
                answer(reply, result)
            }
            Command::References {
                namespace,
                relation,
                id,
                mut reply,
            } => {
                let result = wanted(
                    introspector.references(session, &namespace, &relation),
                    reply.callers.gone(),
                    canceller,
                    limit,
                )
                .await
                .map(|found| found.map(|references| Arc::new(trimmed(references))));
                self.store(&namespace, &relation, id, &result);
                answer(reply, result)
            }
            Command::Triggers {
                namespace,
                relation,
                id,
                mut reply,
            } => {
                let result = wanted(
                    introspector.triggers(session, &namespace, &relation),
                    reply.callers.gone(),
                    canceller,
                    limit,
                )
                .await
                .map(|found| found.map(|triggers| Arc::new(trimmed(triggers))));
                self.store(&namespace, &relation, id, &result);
                answer(reply, result)
            }
            Command::Properties {
                namespace,
                relation,
                id,
                mut reply,
            } => {
                let result = wanted(
                    introspector.properties(session, &namespace, &relation),
                    reply.callers.gone(),
                    canceller,
                    limit,
                )
                .await
                .map(|found| found.map(Arc::new));
                self.store(&namespace, &relation, id, &result);
                // The tree shows the number Properties shows, even when Properties read later.
                if let Ok(Some(properties)) = &result
                    && let Some(size) = properties.size()
                {
                    self.write(|state| {
                        let stale = state
                            .catalog
                            .sizes(&namespace)
                            .loaded()
                            .is_some_and(|sizes| sizes.get(&relation) != Some(&size));
                        if stale {
                            state.catalog_mut().set_size(&namespace, &relation, size);
                        }
                        stale
                    });
                }
                answer(reply, result)
            }
            Command::Ddl {
                namespace,
                relation,
                mut reply,
            } => {
                let result = wanted(
                    introspector.ddl(session, &namespace, &relation),
                    closed(&mut reply, self.cancel_unwanted),
                    canceller,
                    limit,
                )
                .await;
                let lost = matches!(result, Err(Error::ConnectionLost { .. }));
                let _ = reply.send(result);
                if lost { Err(Lost) } else { Ok(()) }
            }
            Command::Origins { columns, reply } => {
                let result = timed(introspector.origins(session, &columns), canceller, limit).await;
                let lost = matches!(result, Err(Error::ConnectionLost { .. }));
                let _ = reply.send(result);
                if lost { Err(Lost) } else { Ok(()) }
            }
            Command::QueryOrigins { sql, reply } => {
                let result =
                    timed(introspector.query_origins(session, &sql), canceller, limit).await;
                let lost = matches!(result, Err(Error::ConnectionLost { .. }));
                let _ = reply.send(result);
                if lost { Err(Lost) } else { Ok(()) }
            }
            Command::Check { origin } => {
                let waiting = self
                    .shared
                    .upgrade()
                    .and_then(|shared| shared.lock().checks.remove(&origin));
                let Some((sql, mut reply)) = waiting else {
                    return Ok(());
                };
                let result = wanted(
                    session.check(&sql),
                    closed(&mut reply, self.cancel_unwanted),
                    canceller,
                    CHECK_TIMEOUT,
                )
                .await;
                let lost = matches!(result, Err(Error::ConnectionLost { .. }));
                let _ = reply.send(checked(result));
                if lost { Err(Lost) } else { Ok(()) }
            }
            Command::Close(_) => unreachable!("handled by run"),
        }
    }

    /// Keeps a part read by itself, unless it was forgotten meanwhile. A relation that is gone
    /// leaves the cache with all its parts.
    fn store<T: Part>(&self, namespace: &str, relation: &str, id: u64, result: &Result<Found<T>>) {
        self.write(|state| {
            let key = (namespace.to_owned(), relation.to_owned());
            if !State::take_from(T::pending(&mut state.pending), &key, id) {
                return false;
            }
            let catalog = state.catalog_mut();
            match result {
                Ok(Some(found)) => T::set(
                    catalog,
                    namespace,
                    relation,
                    Load::Loaded(Arc::clone(found)),
                ),
                Ok(None) => catalog.forget_relation(namespace, relation),
                Err(error) => T::set(
                    catalog,
                    namespace,
                    relation,
                    load_of::<T>(&Err(error.clone())),
                ),
            }
            true
        });
    }

    /// Changes the cache, unless every [`Metadata`] is gone, and tells the shells.
    fn write(&self, change: impl FnOnce(&mut State) -> bool) {
        let Some(shared) = self.shared.upgrade() else {
            return;
        };
        let changed = change(&mut shared.lock());
        if changed {
            shared.notify();
        }
    }
}

/// The cache keeps a list as long as the connection is open; a driver that built it by pushing
/// can leave it twice the room it needs (MySQL's details did).
fn trimmed<T>(mut items: Vec<T>) -> Vec<T> {
    items.shrink_to_fit();
    items
}

/// What a check that failed as a call says.
fn checked(result: Result<Checked>) -> Checked {
    match result {
        Ok(checked) => checked,
        Err(Error::Database(error)) => Checked::Problem {
            error,
            missing_name: false,
        },
        Err(Error::TimedOut { .. }) => Checked::Unchecked(Unchecked::TimedOut),
        Err(Error::ConnectionLost { .. }) => Checked::Unchecked(Unchecked::ConnectionLost),
        Err(Error::Unsupported(_)) => Checked::Unchecked(Unchecked::Unsupported),
        Err(_) => Checked::Unchecked(Unchecked::Failed),
    }
}

fn answer<T>(reply: Reply<T>, result: Result<T>) -> Result<(), Lost> {
    let lost = matches!(result, Err(Error::ConnectionLost { .. }));
    reply.answer.send_replace(Some(result));
    if lost { Err(Lost) } else { Ok(()) }
}

/// Cancels a read that outlives `limit`, waits for it to stop, and reports the time out. The
/// read is never dropped half way: the session stays in step with the server.
pub(crate) async fn timed<T>(
    read: impl Future<Output = Result<T>>,
    canceller: &Arc<dyn Canceller>,
    limit: Duration,
) -> Result<T> {
    let mut read = std::pin::pin!(read);
    tokio::select! {
        result = &mut read => result,
        () = tokio::time::sleep(limit) => {
            let _ = canceller.cancel().await;
            let _ = read.await;
            Err(Error::TimedOut { after: limit })
        }
    }
}

/// [`timed`], and cancelled the same way once `gone` ends. A read whose callers left while it
/// was queued never starts.
async fn wanted<T>(
    read: impl Future<Output = Result<T>>,
    gone: impl Future<Output = ()>,
    canceller: &Arc<dyn Canceller>,
    limit: Duration,
) -> Result<T> {
    let mut gone = std::pin::pin!(gone);
    if gone.as_mut().now_or_never().is_some() {
        return Err(Error::Cancelled);
    }
    let mut read = std::pin::pin!(timed(read, canceller, limit));
    tokio::select! {
        biased;
        result = &mut read => return result,
        () = gone => {}
    }
    loop {
        let _ = canceller.cancel().await;
        if let Ok(result) = tokio::time::timeout(CANCEL_AGAIN, &mut read).await {
            return match result {
                Err(Error::ConnectionLost { message }) => Err(Error::ConnectionLost { message }),
                _ => Err(Error::Cancelled),
            };
        }
    }
}

/// Ends when nobody waits for `reply`; never, unless `watched`.
async fn closed<T>(reply: &mut oneshot::Sender<T>, watched: bool) {
    if watched {
        reply.closed().await;
    } else {
        pending().await
    }
}
