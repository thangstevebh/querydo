//! Sessions, results and cancel for the shells: one actor task per session, results read in batches
//! into a shared [`ResultBuffer`], partly read results closed after the session's idle limit, every
//! result set of a statement, memory caps per session and for the engine. Metadata for the schema
//! tree and completion goes over a connection of its own per saved connection, with a cache. Each
//! statement is checked before it is sent, and a session may run in manual commit. Table data is
//! read in a read-only transaction. An import sends rows from a [`RowSource`] in one transaction. A
//! copy of tables goes from one connection to another of the same kind.

mod actor;
mod awake;
mod buffer;
mod bulk_end;
mod catalog;
mod check;
mod copy;
mod document_bulk;
mod document_collection;
mod document_edit;
mod document_index;
mod documents;
mod edit;
mod export;
mod follow;
mod import;
mod language;
mod metadata;
mod points;
mod reading;
mod run;
mod safety;
mod script;
mod session;
mod tables;
mod transaction;
mod tunnels;
mod visualize;

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use qd_core::{ConnectionConfig, Database, DbKind, Error, Result};
use qd_driver::{Direct, DocumentDriver, Driver, Paths, PointDriver, Session};

use buffer::Budget;
pub use buffer::{ResultBuffer, RowsView};
pub use bulk_end::{BulkCount, BulkDone, BulkEnd, BulkStop, BulkStopped, Doubt, RefusedId, Verb};
pub use catalog::{Catalog, Load};
pub use check::{ScriptCheck, unchecked_text};
pub use copy::{
    CopyCheck, CopyEnd, CopyError, CopyFailure, CopySide, CopyStage, CopyState, CopyStatus,
    CopySummary, CopyWay, MissingKey, MissingPart, PartKind, Side, TableCheck, TablesCopy,
    TargetState,
};
pub use document_bulk::{
    Bulk, BulkError, BulkLook, BulkPlan, BulkProgress, BulkRun, BulkWay, MOST_CHANGED,
    MOST_READ_AGAIN, TOGETHER,
};
pub use document_collection::{
    AskedCollection, CollectionDropError, CollectionDropPlan, CollectionDropped, CollectionError,
    CollectionMade, CollectionPlan,
};
use document_edit::Saving;
pub use document_edit::{
    DeletedDocument, DocumentEdits, DocumentProblem, DocumentRow, DocumentSaveError,
    DocumentSavePlan, DocumentsReadOnly, DocumentsSaved, EditedDocument, SavedDocument,
};
pub use document_index::{
    AfterLoss, AskedDrop, AskedIndex, DropError, DropPlan, IndexDone, IndexDropped, IndexEnd,
    IndexError, IndexPlan, IndexProgress, IndexReady, IndexRun, IndexStop, IndexStopped,
};
pub use documents::{DocumentShape, DocumentTexts, DocumentsHandle, FileDocument, TabMemory};
pub use edit::{
    ColumnEdit, DeletedRow, EditTarget, Editable, EditedRow, Edits, InsertColumn, InsertedRow,
    KeyColumn, KeyType, MOST_DELETED, NewRow, NotEditable, ReadOnlyColumn, SaveError, SavePlan,
    Saved, SavedRow,
};
pub use export::{ExportError, ExportSummary, RowSink, Written};
pub use follow::{KeyMatch, match_filter};
pub use import::{
    ImportError, ImportProgress, ImportSummary, RowError, RowSource, SourceBatch, SourceError,
    VALUE_CHARS,
};
pub use metadata::{
    CHECK_MAX_BYTES, CHECK_TIMEOUT, Metadata, MetadataOptions, Node, SIZES_TIMEOUT,
};
pub use points::PointsHandle;
/// What a statement returned; re-exported so shells need not depend on `qd-driver`.
pub use qd_driver::{InsertTarget, KeyTarget, Loses, Outcome};
use qd_tunnel::Tunnel;
pub use qd_tunnel::{KnownHosts, NameSettings, TunnelOptions};
pub use run::{CloseReason, MemoryCap, Run, RunState, RunStatus, Warning};
pub use safety::{Blocked, Check, Confirm, Dangerous};
pub use script::{OnError, Script};
pub use session::SessionHandle;
pub use tables::{
    MoreConnections, TableOutput, TableOutputs, TableState, TableStatus, TablesEnd, TablesExport,
    TablesSummary,
};
pub use transaction::{TransactionEnd, TransactionState};
pub use tunnels::Secrets;
use tunnels::Tunnels;
pub use visualize::{
    Edge, GraphLines, GraphShape, MapRun, MapStage, NEIGHBOURS, PointGraph, SimilarPoint,
    graph_lines, graph_lines_shown, place_graph,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Rows read before a result grid first shows.
    pub first_batch: usize,
    /// Rows read each time the grid scrolls past what is loaded.
    pub fetch_batch: usize,
    /// Rows per read for "Load all" and export.
    pub bulk_batch: usize,
    /// Bytes per session, by [`ResultBuffer::estimated_bytes`]; actual RSS runs about 20% higher.
    pub memory_cap: usize,
    /// Bytes for every session of the engine together, counted the same way.
    pub app_memory_cap: usize,
    /// For sessions opened with [`Engine::session_options`].
    pub idle_close: Option<Duration>,
    /// How long one metadata read may take before it is cancelled and reported as
    /// [`Error::TimedOut`] at its node.
    pub metadata_timeout: Duration,
    /// Rows per batch of an import, each in a savepoint. `None`: 10,000 rows, one `COPY`, on
    /// PostgreSQL, and 1,000 rows, one `INSERT`, elsewhere.
    pub import_batch: Option<usize>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            first_batch: 200,
            fetch_batch: 1_000,
            bulk_batch: 10_000,
            memory_cap: 256 << 20,
            app_memory_cap: 1 << 30,
            idle_close: Some(Duration::from_secs(120)),
            metadata_timeout: Duration::from_secs(30),
            import_batch: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionOptions {
    /// How long a partly read result stays open without scrolling: the limit of the connection's
    /// environment. `None` keeps it open until the next statement.
    pub idle_close: Option<Duration>,
    /// Ask before dangerous statements: [`SessionHandle::run`] refuses them, and
    /// [`SessionHandle::run_confirmed`] runs them once the user says yes.
    pub confirm: bool,
    /// The engine opens a transaction before the first statement that needs one; it stays open
    /// until [`SessionHandle::commit`] or [`SessionHandle::rollback`].
    pub manual_commit: bool,
    /// How long a transaction may stay open with nothing running before the engine rolls it back.
    /// `None` never does.
    pub idle_rollback: Option<Duration>,
}

pub struct Engine {
    drivers: Vec<Arc<dyn Driver>>,
    /// For the databases read through requests instead of statements.
    point_drivers: Vec<Arc<dyn PointDriver>>,
    document_drivers: Vec<Arc<dyn DocumentDriver>>,
    settings: Settings,
    budget: Arc<Budget>,
    tunnels: Arc<Tunnels>,
}

impl Engine {
    /// Host keys are checked against `~/.ssh/known_hosts` only, until
    /// [`with_known_hosts`](Self::with_known_hosts) adds querydo's own file.
    pub fn new(drivers: Vec<Box<dyn Driver>>, settings: Settings) -> Self {
        let user = std::env::home_dir().map(|home| home.join(".ssh").join("known_hosts"));
        Self {
            drivers: drivers.into_iter().map(Arc::from).collect(),
            point_drivers: Vec::new(),
            document_drivers: Vec::new(),
            budget: Arc::new(Budget::engine(settings.app_memory_cap)),
            settings,
            tunnels: Arc::new(Tunnels::new(
                KnownHosts::with_files(user, None),
                TunnelOptions::default(),
            )),
        }
    }

    /// Adds drivers of databases read through requests of their own.
    pub fn with_point_drivers(mut self, drivers: Vec<Box<dyn PointDriver>>) -> Self {
        self.point_drivers
            .extend(drivers.into_iter().map(Arc::<dyn PointDriver>::from));
        self
    }

    /// Adds drivers of document databases.
    pub fn with_document_drivers(mut self, drivers: Vec<Box<dyn DocumentDriver>>) -> Self {
        self.document_drivers
            .extend(drivers.into_iter().map(Arc::<dyn DocumentDriver>::from));
        self
    }

    /// The known_hosts files SSH tunnels check: the shells pass
    /// `KnownHosts::new(store.known_hosts_path())`. Call before the first session.
    pub fn with_known_hosts(self, known_hosts: KnownHosts) -> Self {
        self.with_tunnels(known_hosts, TunnelOptions::default())
    }

    /// As [`with_known_hosts`](Self::with_known_hosts), with timeouts and keepalives of the
    /// caller's choosing: tests, and an agent socket other than `SSH_AUTH_SOCK`.
    pub fn with_tunnels(mut self, known_hosts: KnownHosts, options: TunnelOptions) -> Self {
        self.tunnels = Arc::new(Tunnels::new(known_hosts, options));
        self
    }

    /// SSH sessions open now: one per way to the servers, whatever the number of databases
    /// behind it with a live session or metadata connection.
    pub fn open_ssh_sessions(&self) -> usize {
        self.tunnels.count()
    }

    /// The names of `~/.ssh/config` the SSH tab lists, from the file the tunnels read; `None` when
    /// there is none. Reads files, runs nothing.
    pub fn ssh_config_names(&self) -> Option<Vec<String>> {
        qd_tunnel::config_names(self.tunnels.options())
    }

    /// What OpenSSH makes of `name`, for the SSH tab to show: one `ssh -G`, as a connect runs.
    pub async fn ssh_name_settings(&self, name: &str) -> Result<NameSettings> {
        qd_tunnel::name_settings(name, self.tunnels.options()).await
    }

    /// The drivers built in by cargo features: `postgres`, `sqlite`, `mysql`, `sqlserver`,
    /// `qdrant` and `mongodb` (all on by default).
    pub fn with_default_drivers(settings: Settings) -> Self {
        let points = qdrant_driver().into_iter().collect();
        let documents = mongodb_driver().into_iter().collect();
        Self::new(
            [
                postgres_driver(),
                sqlite_driver(),
                mysql_driver(),
                sqlserver_driver(),
            ]
            .into_iter()
            .flatten()
            .collect(),
            settings,
        )
        .with_point_drivers(points)
        .with_document_drivers(documents)
    }

    /// False when this build has no driver for `kind`, so a shell can say so before
    /// connecting.
    pub fn has_driver(&self, kind: impl Into<Database>) -> bool {
        let database = kind.into();
        match database.sql() {
            Some(kind) => self.driver(kind).is_some(),
            None => {
                self.point_driver(database).is_some() || self.document_driver(database).is_some()
            }
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Estimated bytes held by every live result of every session, against
    /// [`Settings::app_memory_cap`].
    pub fn memory_used(&self) -> usize {
        self.budget.used()
    }

    /// The idle limit of [`Settings`], and no other check: no confirmation, auto-commit, no idle
    /// rollback. The shells build the options of a saved connection from its environment
    /// (`qd_store::Safety`).
    pub fn session_options(&self) -> SessionOptions {
        SessionOptions {
            idle_close: self.settings.idle_close,
            confirm: false,
            manual_commit: false,
            idle_rollback: None,
        }
    }

    /// The metadata of one saved connection, not connected yet: no I/O. The shell keeps one
    /// per saved connection and calls [`Metadata::connect`] when the tree or completion first
    /// needs it.
    pub fn metadata(&self, config: &ConnectionConfig) -> Metadata {
        self.metadata_with(config, MetadataOptions::default())
    }

    /// As [`metadata`](Self::metadata), for a shell nobody sits at.
    pub fn metadata_with(&self, config: &ConnectionConfig, options: MetadataOptions) -> Metadata {
        Metadata::new(
            sql_kind(config)
                .ok()
                .and_then(|kind| self.driver(kind))
                .cloned(),
            config.clone(),
            self.settings.metadata_timeout,
            Arc::clone(&self.tunnels),
            options,
        )
    }

    fn driver(&self, kind: DbKind) -> Option<&Arc<dyn Driver>> {
        self.drivers.iter().find(|driver| driver.kind() == kind)
    }

    fn point_driver(&self, database: Database) -> Option<&Arc<dyn PointDriver>> {
        self.point_drivers
            .iter()
            .find(|driver| driver.database() == database)
    }

    fn document_driver(&self, database: Database) -> Option<&Arc<dyn DocumentDriver>> {
        self.document_drivers
            .iter()
            .find(|driver| driver.database() == database)
    }

    /// Reads what a user types for `database` before there is a connection to it; `None` when this
    /// build has no driver that reads its documents.
    pub fn document_texts(&self, database: Database) -> Option<DocumentTexts> {
        self.document_driver(database)
            .map(|driver| DocumentTexts::of(Arc::clone(driver)))
    }

    fn check_point_driver(&self, config: &ConnectionConfig) -> Result<&Arc<dyn PointDriver>> {
        self.point_driver(config.kind)
            .ok_or_else(|| self.unread(config.kind, "points"))
    }

    fn check_document_driver(&self, config: &ConnectionConfig) -> Result<&Arc<dyn DocumentDriver>> {
        self.document_driver(config.kind)
            .ok_or_else(|| self.unread(config.kind, "documents"))
    }

    fn unread(&self, database: Database, asked: &str) -> Error {
        let name = database.name();
        let read = if database.sql().is_some() {
            "with SQL"
        } else if self.point_driver(database).is_some() {
            "as points"
        } else if self.document_driver(database).is_some() {
            "as documents"
        } else {
            return Error::Unsupported(format!("no driver for {name}"));
        };
        Error::Unsupported(format!("{name} is read {read}, not as {asked}"))
    }

    fn check_driver(&self, kind: DbKind) -> Result<&Arc<dyn Driver>> {
        self.driver(kind)
            .ok_or_else(|| Error::Unsupported(format!("no driver for {kind:?}")))
    }

    /// Connects and starts the session's actor on the current tokio runtime. With
    /// `ConnectionConfig::read_only`, the session sends only statements that read. With
    /// `ConnectionConfig::ssh`, the driver connects through a tunnel the session holds until its
    /// actor stops.
    pub async fn open(
        &self,
        config: &ConnectionConfig,
        secrets: &Secrets,
        options: SessionOptions,
    ) -> Result<SessionHandle> {
        self.check_driver(sql_kind(config)?)?;
        let route = self.tunnels.route(config, secrets).await?;
        self.open_through(route, secrets, options).await
    }

    /// As [`open`](Self::open), on an SSH session of its own, so that a test of a connection proves
    /// its SSH login even while another connection is logged in there.
    pub async fn open_alone(
        &self,
        config: &ConnectionConfig,
        secrets: &Secrets,
        options: SessionOptions,
    ) -> Result<SessionHandle> {
        self.check_driver(sql_kind(config)?)?;
        let route = self.tunnels.route_alone(config, secrets).await?;
        self.open_through(route, secrets, options).await
    }

    async fn open_through(
        &self,
        (config, tunnel): (Cow<'_, ConnectionConfig>, Option<Tunnel>),
        secrets: &Secrets,
        options: SessionOptions,
    ) -> Result<SessionHandle> {
        let kind = sql_kind(&config)?;
        let driver = self.check_driver(kind)?;
        let mut session = driver
            .connect(&config, secrets.database.as_ref())
            .await
            .map_err(|error| tunnels::explain(tunnel.as_ref(), error))?;
        if options.manual_commit
            && let Err(error) = manual_commit(&mut *session, kind).await
        {
            let _ = session.close().await;
            return Err(error);
        }
        Ok(SessionHandle::start(
            session,
            Arc::clone(driver),
            &config,
            self.settings.clone(),
            options,
            Arc::clone(&self.budget),
            tunnel,
        ))
    }
}

impl Engine {
    /// Connects to a database read through requests of its own and starts its actor on the current
    /// tokio runtime, through the connection's SSH tunnel as [`open`](Self::open) does. Always
    /// read-only: the driver has no request that writes.
    pub async fn open_points(
        &self,
        config: &ConnectionConfig,
        secrets: &Secrets,
    ) -> Result<PointsHandle> {
        self.check_point_driver(config)?;
        let route = self.tunnels.route(config, secrets).await?;
        self.open_points_through(route, secrets).await
    }

    /// As [`open_points`](Self::open_points), on an SSH session of its own.
    pub async fn open_points_alone(
        &self,
        config: &ConnectionConfig,
        secrets: &Secrets,
    ) -> Result<PointsHandle> {
        self.check_point_driver(config)?;
        let route = self.tunnels.route_alone(config, secrets).await?;
        self.open_points_through(route, secrets).await
    }

    async fn open_points_through(
        &self,
        (config, tunnel): (Cow<'_, ConnectionConfig>, Option<Tunnel>),
        secrets: &Secrets,
    ) -> Result<PointsHandle> {
        let driver = self.check_point_driver(&config)?;
        let session = driver
            .connect(&config, secrets.database.as_ref())
            .await
            .map_err(|error| tunnels::explain(tunnel.as_ref(), error))?;
        Ok(PointsHandle::start(
            session,
            Arc::clone(driver),
            self.settings.clone(),
            Arc::clone(&self.budget),
            tunnel,
        ))
    }
}

impl Engine {
    /// Connects to a document database and starts its actor on the current tokio runtime, through
    /// the connection's SSH server when it has one: each server of a replica set over a tunnel of
    /// its own, on one SSH session. It only reads; a [`save`](DocumentsHandle::save) opens a
    /// connection of its own, which the read-only flag of `config` refuses.
    pub async fn open_documents(
        &self,
        config: &ConnectionConfig,
        secrets: &Secrets,
    ) -> Result<DocumentsHandle> {
        self.open_documents_in(config, secrets, self.tab_memory())
            .await
    }

    /// As [`open_documents`](Self::open_documents), for a tab with more than one connection: what
    /// they load counts toward the one memory cap of the tab.
    pub async fn open_documents_in(
        &self,
        config: &ConnectionConfig,
        secrets: &Secrets,
        memory: TabMemory,
    ) -> Result<DocumentsHandle> {
        self.open_documents_on(config, secrets, true, memory).await
    }

    /// The memory cap of a tab, nothing loaded yet.
    pub fn tab_memory(&self) -> TabMemory {
        let cap = self.settings.memory_cap;
        TabMemory(Arc::new(Budget::session(cap, Arc::clone(&self.budget))))
    }

    /// As [`open_documents`](Self::open_documents), on an SSH session of its own.
    pub async fn open_documents_alone(
        &self,
        config: &ConnectionConfig,
        secrets: &Secrets,
    ) -> Result<DocumentsHandle> {
        self.open_documents_on(config, secrets, false, self.tab_memory())
            .await
    }

    async fn open_documents_on(
        &self,
        config: &ConnectionConfig,
        secrets: &Secrets,
        shared: bool,
        memory: TabMemory,
    ) -> Result<DocumentsHandle> {
        let driver = self.check_document_driver(config)?;
        let tunnel = self.tunnels.paths(config, secrets, shared).await?;
        let paths: Arc<dyn Paths> = match &tunnel {
            Some(tunnel) => tunnel.clone(),
            None => Arc::new(Direct),
        };
        let session = driver
            .connect(config, secrets.database.as_ref(), Arc::clone(&paths))
            .await?;
        let saving = Saving::new(
            Arc::clone(driver),
            config.clone(),
            secrets.database.clone(),
            paths,
            tunnel.clone(),
            session.has_transactions(),
        );
        Ok(DocumentsHandle::start(
            session,
            Arc::clone(driver),
            self.settings.clone(),
            memory,
            tunnel,
            saving,
        ))
    }
}

/// The SQL database of `config`, where a part of the engine that sends statements starts: past
/// here the engine knows only [`DbKind`].
pub(crate) fn sql_kind(config: &ConnectionConfig) -> Result<DbKind> {
    config
        .kind
        .sql()
        .ok_or_else(|| Error::Unsupported(format!("{} takes no SQL", config.kind.name())))
}

/// MySQL and MariaDB open a transaction at the first statement once `autocommit` is off, SQL
/// Server at the first one that reads or writes a table once `IMPLICIT_TRANSACTIONS` is on; the
/// engine sends `BEGIN` for the others. Without a transaction status the engine could not tell
/// when one is open.
async fn manual_commit(session: &mut dyn Session, kind: DbKind) -> Result<()> {
    if session.transaction_status().is_none() {
        return Err(Error::Unsupported(
            "manual commit on a driver that reports no transaction status".into(),
        ));
    }
    if let Some(sql) = qd_sql::manual_commit(true, kind) {
        actor::simple(session, sql).await?;
    }
    Ok(())
}

#[cfg(feature = "qdrant")]
fn qdrant_driver() -> Option<Box<dyn PointDriver>> {
    Some(Box::new(qd_driver_qdrant::QdrantDriver))
}

#[cfg(not(feature = "qdrant"))]
fn qdrant_driver() -> Option<Box<dyn PointDriver>> {
    None
}

#[cfg(feature = "mongodb")]
fn mongodb_driver() -> Option<Box<dyn DocumentDriver>> {
    Some(Box::new(qd_driver_mongodb::MongoDbDriver::default()))
}

#[cfg(not(feature = "mongodb"))]
fn mongodb_driver() -> Option<Box<dyn DocumentDriver>> {
    None
}

#[cfg(feature = "postgres")]
fn postgres_driver() -> Option<Box<dyn Driver>> {
    Some(Box::new(qd_driver_postgres::PostgresDriver::new()))
}

#[cfg(not(feature = "postgres"))]
fn postgres_driver() -> Option<Box<dyn Driver>> {
    None
}

#[cfg(feature = "sqlite")]
fn sqlite_driver() -> Option<Box<dyn Driver>> {
    Some(Box::new(qd_driver_sqlite::SqliteDriver::new()))
}

#[cfg(not(feature = "sqlite"))]
fn sqlite_driver() -> Option<Box<dyn Driver>> {
    None
}

#[cfg(feature = "mysql")]
fn mysql_driver() -> Option<Box<dyn Driver>> {
    Some(Box::new(qd_driver_mysql::MySqlDriver::new()))
}

#[cfg(not(feature = "mysql"))]
fn mysql_driver() -> Option<Box<dyn Driver>> {
    None
}

#[cfg(feature = "sqlserver")]
fn sqlserver_driver() -> Option<Box<dyn Driver>> {
    Some(Box::new(qd_driver_sqlserver::SqlServerDriver::new()))
}

#[cfg(not(feature = "sqlserver"))]
fn sqlserver_driver() -> Option<Box<dyn Driver>> {
    None
}
