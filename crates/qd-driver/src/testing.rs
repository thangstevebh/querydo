//! An in-memory driver for testing the engine without a database.
//!
//! It takes one command per statement instead of SQL (case and a trailing `;` ignored):
//!
//! | Command | Result |
//! |---|---|
//! | `rows N` | `N` rows of one `int8` column `n`: 1, 2, … `N` |
//! | `rows N fail_after K` | rows 1 to `K`, then a database error (`22012`) |
//! | `rows N lose_after K` | rows 1 to `K`, then `Error::ConnectionLost` |
//! | `rows N lose_on_close` | like `rows`, then `Error::ConnectionLost` from [`Execution::close`] |
//! | `rows N delay MS` | like `rows`, each batch arriving after `MS` milliseconds; a cancel during the wait takes effect at the next batch |
//! | `results A B …` | one result set per number, each like `rows`; [`Execution::may_have_more_results`] stays true until [`Execution::next_result`] says there is no more, as for a MySQL `CALL` |
//! | `results A B … delay MS` | like `results`, each batch arriving after `MS` milliseconds |
//! | `results A … error` | the result sets, then a database error (`22012`) from `next_result` when moving past the last one, as when a procedure fails after a `SELECT` |
//! | `results A … lose_on_close` | like `results`, then `Error::ConnectionLost` from [`Execution::close`] |
//! | `sleep MS` | one row after `MS` milliseconds, unless cancelled first |
//! | `update N` | `Outcome::Command` with `rows_affected` `N` |
//! | `other` | one row whose value is `Value::Other` |
//! | `lose_connection` | `Error::ConnectionLost`; the session stays lost |
//! | `meta …` | what the fake introspector runs: like `sleep`, for [`FakeServer::set_meta_delay`] (none by default) |
//! | `begin`, `start transaction`, either with `read only`; `begin immediate` | opens a transaction |
//! | `set transaction read only` | nothing, unless [`FakeServer::answer`] has an answer |
//! | `commit` | ends it; `ROLLBACK` as the tag when it had failed, as PostgreSQL answers |
//! | `rollback` | ends it |
//! | `set autocommit = 0`, `set autocommit = 1` | as MySQL: off, every statement opens a transaction; on, commits the open one |
//! | `set implicit_transactions on`, `set implicit_transactions off` | as SQL Server: on, every statement opens a transaction; off, leaves the open one open |
//! | `begin transaction`, `save transaction …`, `rollback transaction …` | as SQL Server: like `begin`, `savepoint …`, `rollback to …` |
//! | `savepoint …`, `rollback to …`, `release …` | `rollback to` reopens a failed transaction; outside a transaction it is an error, as the savepoint is gone |
//! | `select 1` | one row of `1` |
//! | `count writes` | one row: how many writes the server ran, for read-only tests |
//! | `vacuum` | a `25001` error inside a transaction, as PostgreSQL |
//! | `select nextval` | one row; a `25006` error on a read-only session, as a function that writes |
//! | `insert …`, `delete …`, `create …`, `alter …`, `drop …`, `truncate …` | `Outcome::Command` tagged with the first word; a `25006` error on a read-only session. On a MySQL session the last four commit the open transaction first |
//! | anything else | a syntax error (`42601`) from `execute` |
//!
//! [`FakeServer::answer`] adds commands: a statement that starts with a given text gets a given
//! answer, as a real `UPDATE … RETURNING` would. It is checked after the transaction and the
//! read-only flag, and before the table above. A `1213` error it answers on a MySQL session
//! rolls the transaction back, as a deadlock does.
//!
//! [`Session::insert_rows`] sends the default multi-row `INSERT`s, each answered as `insert …`
//! above. An `insert` that holds a text given to [`FakeServer::refuse_text`] as a literal gets a
//! `22P02` error quoting it; on a SQL Server session a `245` error, which ends the transaction
//! as a conversion error does there. [`FakeServer::copy_inserts`] makes it answer like PostgreSQL's
//! `COPY` instead: one statement per call, `insert copy of N rows`, whose error names the row.
//! [`FakeServer::set_insert_delay`] makes each call wait first; a cancel ends the wait.
//!
//! `update N` is refused on a read-only session too. A failed statement inside a transaction
//! fails the transaction on a PostgreSQL session: every statement but `commit` and `rollback`
//! then gets a `25P02` error. MySQL and SQLite sessions keep the transaction open.
//!
//! `connect` fails when `options["fake.connect"]` is `auth` or `network`. The session reports
//! `options["fake.product"]` as its product, `Fake` without it.
//! [`FakeServer::set_most_sessions`] makes it fail past a number of sessions, and
//! [`FakeServer::set_connect_delay`] makes it take time.
//! [`FakeServer::set_cancel_delay`] makes a cancel request take time after it stops the statement.
//! [`FakeServer::set_cancel_error`] makes a cancel end the statement with a database error.
//!
//! [`Session::check`] runs nothing and changes nothing. A statement [`FakeServer::answer`] gives
//! an error gets [`Checked::Problem`], whose `missing_name` is set for PostgreSQL's codes of a
//! missing name (`42P01`, `42703`, `42883`, `3F000`, `42704`); on a MySQL session `1295` and
//! `1461` give [`Unchecked::NotPreparable`]. A slow answer and `sleep MS` wait as they would
//! run, and a cancel ends the wait with `Error::Cancelled`. `lose_connection` and a lost session
//! give `Error::ConnectionLost`. Other statements of the table above are [`Checked::Fine`], the
//! rest a syntax error (`42601`).
//!
//! The introspector runs one `meta` statement per call through the session it is given, then
//! answers from [`FakeServer::set_catalog`]. Its `create_table` answers with
//! [`FakeRelation::script`], or `create table <into>.<name>` and the relation's columns.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qd_core::{
    Checked, Column, ColumnInfo, ConnectErrorKind, ConnectionConfig, DbError, DbKind, Error,
    Namespace, OtherValue, Reference, Relation, RelationColumn, RelationDetails, RelationKind,
    RelationProperties, Result, Row, ServerInfo, TableSize, TransactionStatus, TriggerInfo,
    Unchecked, Value,
};
use secrecy::SecretString;
use tokio::sync::watch;

use crate::{
    BoxFuture, Canceller, Driver, Execution, InsertError, InsertTarget, Introspector, Outcome,
    Session, TableFacts, TableScript, column_named, insert_values, read_rows,
};

pub struct FakeDriver {
    kind: DbKind,
    server: Arc<FakeServer>,
}

impl FakeDriver {
    /// Answers to `kind`, so the engine picks it as it would pick a real driver.
    pub fn new(kind: DbKind) -> Self {
        Self {
            kind,
            server: Arc::default(),
        }
    }

    pub fn server(&self) -> Arc<FakeServer> {
        Arc::clone(&self.server)
    }
}

/// What the fake server saw, for tests to check.
#[derive(Default)]
pub struct FakeServer {
    executed: Mutex<Vec<String>>,
    journal: Mutex<Vec<String>>,
    running: AtomicUsize,
    open_sessions: AtomicUsize,
    open_results: AtomicUsize,
    batches: AtomicUsize,
    cancel_delay: Mutex<Duration>,
    cancel_error: Mutex<Option<DbError>>,
    catalog: Mutex<FakeCatalog>,
    meta_delay: Mutex<Duration>,
    /// Bumped by [`FakeServer::lose_connections`]; a session connected before the bump is lost.
    connections_lost: AtomicU64,
    writes: AtomicU64,
    answers: Mutex<Vec<(String, FakeAnswer)>>,
    origins: Mutex<BTreeMap<(u32, i16), RelationColumn>>,
    query_origins: Mutex<Option<Vec<Option<RelationColumn>>>>,
    refused: Mutex<Vec<String>>,
    copies: std::sync::atomic::AtomicBool,
    insert_delay: Mutex<Duration>,
    most_sessions: Mutex<Option<usize>>,
    connect_delay: Mutex<Duration>,
    checks: Mutex<Vec<String>>,
}

/// What a statement given to [`FakeServer::answer`] gets.
#[derive(Debug, Clone, PartialEq)]
pub enum FakeAnswer {
    /// `Outcome::Rows` with these columns, then these rows.
    Rows {
        columns: Vec<Column>,
        rows: Vec<Row>,
    },
    /// `Outcome::Command` with this `rows_affected`.
    Affected(u64),
    /// This error from `execute`; it fails a PostgreSQL transaction.
    Error(DbError),
    /// `Error::ConnectionLost`; the session stays lost.
    Lost,
    /// Like `sleep MS`: one row of `1` after this long, unless cancelled first.
    Slow(Duration),
}

impl FakeServer {
    /// Every statement given to `execute`, in order.
    pub fn executed(&self) -> Vec<String> {
        self.executed.lock().unwrap().clone()
    }

    /// Every statement given to `check`, in order.
    pub fn checked(&self) -> Vec<String> {
        self.checks.lock().unwrap().clone()
    }

    /// What the introspector asked the server, in order: `namespaces`, `relations <ns>`,
    /// `columns <ns> <relation>, …`, `details <ns>.<relation>`, `ddl <ns>.<relation>`, `origins`,
    /// `query_origins`.
    pub fn meta_reads(&self) -> Vec<String> {
        self.executed()
            .into_iter()
            .filter_map(|sql| sql.strip_prefix("meta ").map(str::to_owned))
            .collect()
    }

    /// `sleep` commands running now.
    pub fn running(&self) -> usize {
        self.running.load(Ordering::SeqCst)
    }

    /// Sessions connected and not yet closed or dropped.
    pub fn open_sessions(&self) -> usize {
        self.open_sessions.load(Ordering::SeqCst)
    }

    /// In order: `execute <statement>`, `close` (an execution closed or dropped), `cancel` (the
    /// statement stopped), `cancel done` (the cancel request returned).
    pub fn journal(&self) -> Vec<String> {
        self.journal.lock().unwrap().clone()
    }

    /// Executions not yet closed or dropped, like open portals on a real server.
    pub fn open_results(&self) -> usize {
        self.open_results.load(Ordering::SeqCst)
    }

    /// Batches of rows handed out, empty ones not counted.
    pub fn batches(&self) -> usize {
        self.batches.load(Ordering::SeqCst)
    }

    /// How long a cancel request takes to return after it stops the statement.
    pub fn set_cancel_delay(&self, delay: Duration) {
        *self.cancel_delay.lock().unwrap() = delay;
    }

    /// A cancel ends the statement with this database error instead of `Error::Cancelled`, as
    /// PostgreSQL's does when the request reaches a statement that started after it was sent: the
    /// driver cannot tell that error from others.
    pub fn set_cancel_error(&self, error: DbError) {
        *self.cancel_error.lock().unwrap() = Some(error);
    }

    fn cancelled(&self) -> Error {
        match &*self.cancel_error.lock().unwrap() {
            Some(error) => Error::Database(error.clone()),
            None => Error::Cancelled,
        }
    }

    /// What the introspector reads from now on.
    pub fn set_catalog(&self, catalog: FakeCatalog) {
        *self.catalog.lock().unwrap() = catalog;
    }

    /// How long each introspector call waits on the server; a cancel stops the wait.
    pub fn set_meta_delay(&self, delay: Duration) {
        *self.meta_delay.lock().unwrap() = delay;
    }

    /// Every session open now fails its next statement with `Error::ConnectionLost`, and stays
    /// lost. Sessions connected later work.
    pub fn lose_connections(&self) {
        self.connections_lost.fetch_add(1, Ordering::SeqCst);
    }

    /// A statement that starts with `prefix` (case, runs of spaces and a trailing `;` ignored)
    /// gets `answer` from now on. A later prefix that matches wins.
    pub fn answer(&self, prefix: &str, answer: FakeAnswer) {
        self.answers
            .lock()
            .unwrap()
            .push((normalized(prefix), answer));
    }

    /// What the introspector's `origins` names each `(table, column)` pair with; a pair not
    /// here is `None`.
    pub fn set_origins(&self, origins: BTreeMap<(u32, i16), RelationColumn>) {
        *self.origins.lock().unwrap() = origins;
    }

    /// What the introspector's `query_origins` answers for any statement; without it, that the
    /// driver cannot tell.
    pub fn set_query_origins(&self, origins: Vec<Option<RelationColumn>>) {
        *self.query_origins.lock().unwrap() = Some(origins);
    }

    /// An `insert` holding `text` as a literal fails, as a value of the wrong type does.
    pub fn refuse_text(&self, text: &str) {
        self.refused.lock().unwrap().push(text.to_owned());
    }

    /// `insert_rows` answers like PostgreSQL's `COPY`: its error names the row and column.
    pub fn copy_inserts(&self) {
        self.copies.store(true, Ordering::SeqCst);
    }

    pub fn set_insert_delay(&self, delay: Duration) {
        *self.insert_delay.lock().unwrap() = delay;
    }

    /// `connect` fails while this many sessions are open.
    pub fn set_most_sessions(&self, most: usize) {
        *self.most_sessions.lock().unwrap() = Some(most);
    }

    pub fn set_connect_delay(&self, delay: Duration) {
        *self.connect_delay.lock().unwrap() = delay;
    }

    /// The refused text a statement holds as a literal.
    fn refused_in(&self, sql: &str) -> Option<String> {
        self.refused
            .lock()
            .unwrap()
            .iter()
            .find(|text| sql.contains(&format!("'{text}'")))
            .cloned()
    }

    fn answer_for(&self, command: &str) -> Option<FakeAnswer> {
        self.answers
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(prefix, _)| command.starts_with(prefix.as_str()))
            .map(|(_, answer)| answer.clone())
    }

    fn note(&self, event: String) {
        self.journal.lock().unwrap().push(event);
    }
}

fn normalized(sql: &str) -> String {
    let command = sql.trim().trim_end_matches(';').to_ascii_lowercase();
    command.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What the fake introspector answers with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FakeCatalog {
    pub namespaces: Vec<FakeNamespace>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeNamespace {
    pub namespace: Namespace,
    /// Listed in this order.
    pub relations: Vec<FakeRelation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeRelation {
    pub relation: Relation,
    pub details: RelationDetails,
    pub ddl: String,
    pub references: Vec<Reference>,
    pub triggers: Vec<TriggerInfo>,
    pub properties: RelationProperties,
    /// Columns, details, DDL and the rest fail with a permission error (`42501`).
    pub denied: bool,
    /// What `create_table` answers; `None` makes one of `create table <into>.<name>`.
    pub script: Option<TableScript>,
    /// What `table_facts` says of it.
    pub facts: TableFacts,
}

impl FakeRelation {
    /// A relation with these columns, indexes and keys, and nothing else.
    pub fn new(relation: Relation, details: RelationDetails) -> Self {
        Self {
            ddl: format!("CREATE TABLE {} (…);", relation.name),
            relation,
            details,
            references: Vec::new(),
            triggers: Vec::new(),
            properties: RelationProperties::default(),
            denied: false,
            script: None,
            facts: TableFacts::default(),
        }
    }
}

impl FakeCatalog {
    fn namespace(&self, name: &str) -> Option<&FakeNamespace> {
        self.namespaces
            .iter()
            .find(|namespace| namespace.namespace.name == name)
    }

    fn relation(&self, namespace: &str, name: &str) -> Result<Option<&FakeRelation>> {
        let relation = self.namespace(namespace).and_then(|namespace| {
            namespace
                .relations
                .iter()
                .find(|relation| relation.relation.name == name)
        });
        match relation {
            Some(relation) if relation.denied => Err(permission_denied(name)),
            relation => Ok(relation),
        }
    }
}

impl Driver for FakeDriver {
    fn kind(&self) -> DbKind {
        self.kind
    }

    /// The codes of the real servers.
    fn refused_write(&self, error: &DbError) -> bool {
        let code = error.code.as_deref().unwrap_or("");
        match self.kind {
            DbKind::Postgres => code == "25006",
            DbKind::MySql => code == "1792",
            DbKind::Sqlite => code.parse::<i32>().is_ok_and(|code| code & 0xff == 8),
            DbKind::SqlServer => code == "3906",
        }
    }

    /// As many as the real drivers.
    fn import_batch(&self) -> usize {
        match self.kind {
            DbKind::Postgres => 10_000,
            _ => qd_sql::INSERT_ROWS,
        }
    }

    fn introspector(&self) -> Arc<dyn Introspector> {
        Arc::new(FakeIntrospector {
            server: Arc::clone(&self.server),
        })
    }

    fn connect<'a>(
        &'a self,
        config: &'a ConnectionConfig,
        _secret: Option<&'a SecretString>,
    ) -> BoxFuture<'a, Result<Box<dyn Session>>> {
        Box::pin(async move {
            let fail = |kind, message: &str| {
                Err(Error::Connect {
                    kind,
                    message: message.to_owned(),
                })
            };
            let kind = config
                .kind
                .sql()
                .ok_or_else(|| Error::Unsupported("the fake server takes SQL only".into()))?;
            match config.options.get("fake.connect").map(String::as_str) {
                Some("auth") => return fail(ConnectErrorKind::Auth, "password rejected"),
                Some("network") => return fail(ConnectErrorKind::Network, "connection refused"),
                _ => {}
            }
            let delay = *self.server.connect_delay.lock().unwrap();
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let most = *self.server.most_sessions.lock().unwrap();
            if most.is_some_and(|most| self.server.open_sessions() >= most) {
                return fail(ConnectErrorKind::Other, "sorry, too many clients already");
            }
            self.server.open_sessions.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeSession {
                server: Arc::clone(&self.server),
                info: ServerInfo {
                    product: config
                        .options
                        .get("fake.product")
                        .cloned()
                        .unwrap_or_else(|| "Fake".to_owned()),
                    version: env!("CARGO_PKG_VERSION").to_owned(),
                    tls: None,
                },
                canceller: Arc::new(FakeCanceller {
                    generation: watch::Sender::new(0),
                    server: Arc::clone(&self.server),
                }),
                lost: false,
                connected_at: self.server.connections_lost.load(Ordering::SeqCst),
                kind,
                read_only: config.read_only,
                tx: Arc::new(Mutex::new(FakeTx {
                    status: TransactionStatus::Idle,
                    autocommit: true,
                })),
            }) as Box<dyn Session>)
        })
    }
}

struct FakeSession {
    server: Arc<FakeServer>,
    info: ServerInfo,
    canceller: Arc<FakeCanceller>,
    lost: bool,
    connected_at: u64,
    kind: DbKind,
    read_only: bool,
    tx: Arc<Mutex<FakeTx>>,
}

/// The session's transaction, shared with its executions, which fail it when rows fail.
struct FakeTx {
    status: TransactionStatus,
    /// MySQL `autocommit`, or SQL Server's `IMPLICIT_TRANSACTIONS` off; only `set autocommit`
    /// and `set implicit_transactions` change it.
    autocommit: bool,
}

/// What a statement does to the fake transaction before it runs.
enum Control {
    /// Answered without running: the outcome tag.
    Answer(&'static str),
    /// Answered without running: one row with this number.
    Count(u64),
    Statement {
        /// MySQL DDL: commits the open transaction first.
        commits: bool,
    },
}

impl FakeSession {
    /// Applies `command` to the transaction; `Err` is the error the server answers.
    fn control(&mut self, command: &str) -> Result<Control> {
        let mut tx = self.tx.lock().unwrap();
        let ends = matches!(command, "commit" | "rollback")
            || command.starts_with("rollback to ")
            || command.starts_with("rollback transaction ");
        if tx.status == TransactionStatus::Failed && !ends {
            return Err(database(
                "25P02",
                "current transaction is aborted, commands ignored until end of transaction block",
            ));
        }
        let first = command.split_whitespace().next().unwrap_or("");
        let control = match command {
            "begin"
            | "start transaction"
            | "begin transaction"
            | "begin read only"
            | "begin immediate"
            | "start transaction read only" => {
                tx.status = TransactionStatus::Active;
                Control::Answer("BEGIN")
            }
            "commit" => {
                let failed = tx.status == TransactionStatus::Failed;
                tx.status = TransactionStatus::Idle;
                Control::Answer(if failed { "ROLLBACK" } else { "COMMIT" })
            }
            "rollback" => {
                tx.status = TransactionStatus::Idle;
                Control::Answer("ROLLBACK")
            }
            _ if command.starts_with("rollback to ")
                || command.starts_with("rollback transaction ") =>
            {
                if tx.status == TransactionStatus::Idle {
                    return Err(no_savepoint(self.kind));
                }
                if tx.status == TransactionStatus::Failed {
                    tx.status = TransactionStatus::Active;
                }
                Control::Answer("ROLLBACK")
            }
            _ if command.starts_with("savepoint ") || command.starts_with("save transaction ") => {
                Control::Answer("SAVEPOINT")
            }
            _ if command.starts_with("release ") => Control::Answer("RELEASE"),
            "count writes" => {
                drop(tx);
                return Ok(Control::Count(self.server.writes.load(Ordering::SeqCst)));
            }
            "set autocommit = 0" => {
                tx.autocommit = false;
                Control::Answer("SET")
            }
            "set autocommit = 1" => {
                tx.autocommit = true;
                tx.status = TransactionStatus::Idle;
                Control::Answer("SET")
            }
            "set implicit_transactions on" => {
                tx.autocommit = false;
                Control::Answer("SET")
            }
            "set implicit_transactions off" => {
                tx.autocommit = true;
                Control::Answer("SET")
            }
            "set transaction read only" if self.server.answer_for(command).is_none() => {
                Control::Answer("SET")
            }
            "vacuum" if tx.status != TransactionStatus::Idle => {
                drop(tx);
                return Err(self.fail(database(
                    "25001",
                    "VACUUM cannot run inside a transaction block",
                )));
            }
            "vacuum" => Control::Answer("VACUUM"),
            _ if self.read_only && is_write(command) => {
                let what = if command == "select nextval" {
                    "nextval()".to_owned()
                } else {
                    first.to_ascii_uppercase()
                };
                drop(tx);
                return Err(self.fail(database(
                    "25006",
                    &format!("cannot execute {what} in a read-only transaction"),
                )));
            }
            _ => Control::Statement {
                commits: self.kind == DbKind::MySql
                    && matches!(first, "create" | "alter" | "drop" | "truncate"),
            },
        };
        Ok(control)
    }

    /// After a statement starts: a MySQL session with autocommit off, or a SQL Server one with
    /// implicit transactions on, is in a transaction.
    fn started(&self, commits: bool) {
        let mut tx = self.tx.lock().unwrap();
        if commits {
            tx.status = TransactionStatus::Idle;
        } else if matches!(self.kind, DbKind::MySql | DbKind::SqlServer) && !tx.autocommit {
            tx.status = TransactionStatus::Active;
        }
    }

    fn fail(&self, error: Error) -> Error {
        fail_transaction(&self.tx, self.kind, &error);
        error
    }
}

/// A statement that failed inside a PostgreSQL transaction fails the transaction. A MySQL
/// deadlock (`1213`) and a SQL Server conversion error (`245`) roll the transaction back.
fn fail_transaction(tx: &Mutex<FakeTx>, kind: DbKind, error: &Error) {
    let mut tx = tx.lock().unwrap();
    let code = match error {
        Error::Database(db) => db.code.as_deref(),
        _ => None,
    };
    if matches!(
        (kind, code),
        (DbKind::MySql, Some("1213")) | (DbKind::SqlServer, Some("245"))
    ) {
        tx.status = TransactionStatus::Idle;
    }
    if kind == DbKind::Postgres
        && tx.status == TransactionStatus::Active
        && matches!(error, Error::Database(_) | Error::Cancelled)
    {
        tx.status = TransactionStatus::Failed;
    }
}

fn is_write(command: &str) -> bool {
    let first = command.split_whitespace().next().unwrap_or("");
    command == "select nextval"
        || matches!(
            first,
            "update" | "insert" | "delete" | "create" | "alter" | "drop" | "truncate"
        )
}

impl Drop for FakeSession {
    fn drop(&mut self) {
        self.server.open_sessions.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Session for FakeSession {
    fn server(&self) -> &ServerInfo {
        &self.info
    }

    fn kind(&self) -> DbKind {
        self.kind
    }

    fn insert_rows<'a>(
        &'a mut self,
        target: &'a InsertTarget,
        rows: &'a [Vec<Option<String>>],
    ) -> BoxFuture<'a, std::result::Result<u64, InsertError>> {
        Box::pin(async move {
            let delay = *self.server.insert_delay.lock().unwrap();
            if !delay.is_zero() {
                let mut cancel = self.canceller.generation.subscribe();
                tokio::select! {
                    () = tokio::time::sleep(delay) => {}
                    _ = cancel.changed() => return Err(self.fail(self.server.cancelled()).into()),
                }
            }
            if !self.server.copies.load(Ordering::SeqCst) {
                return insert_values(self, self.kind, target, rows).await;
            }
            if rows.is_empty() {
                return Ok(0);
            }
            let copy = format!("insert copy of {} rows", rows.len());
            let mut execution = self.execute(&copy).await?;
            execution.close().await?;
            drop(execution);
            let refused = self.server.refused.lock().unwrap().clone();
            let bad = rows.iter().enumerate().find_map(|(index, row)| {
                let text = row.iter().flatten().find(|cell| refused.contains(cell))?;
                Some((index, text.clone()))
            });
            match bad {
                None => Ok(rows.len() as u64),
                Some((index, text)) => {
                    let error = self.fail(Error::Database(invalid_integer(self.kind, &text)));
                    let column = match &error {
                        Error::Database(db) => {
                            column_named(db, &target.columns, Some(&rows[index]))
                        }
                        _ => None,
                    };
                    Err(InsertError {
                        error,
                        row: Some(index),
                        column,
                    })
                }
            }
        })
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        Arc::clone(&self.canceller) as Arc<dyn Canceller>
    }

    fn transaction_status(&self) -> Option<TransactionStatus> {
        Some(self.tx.lock().unwrap().status)
    }

    fn execute<'a>(&'a mut self, sql: &'a str) -> BoxFuture<'a, Result<Box<dyn Execution + 'a>>> {
        Box::pin(async move {
            self.server.executed.lock().unwrap().push(sql.to_owned());
            self.server.note(format!("execute {sql}"));
            if self.server.connections_lost.load(Ordering::SeqCst) != self.connected_at {
                self.lost = true;
            }
            if self.lost {
                return Err(connection_lost());
            }
            let mut statement = None;
            let mut sets = if is_meta(sql) {
                VecDeque::from([Set::Sleep(*self.server.meta_delay.lock().unwrap())])
            } else {
                let command = normalized(sql);
                match self.control(&command)? {
                    Control::Answer(tag) => VecDeque::from([Set::Tag(tag.to_owned())]),
                    Control::Count(n) => VecDeque::from([Set::Rows {
                        next: n,
                        last: n,
                        fail_after: None,
                        lose: false,
                        delay: None,
                    }]),
                    Control::Statement { commits } => {
                        statement = Some(commits);
                        let refused = command
                            .starts_with("insert ")
                            .then(|| self.server.refused_in(sql))
                            .flatten();
                        let answer = match refused {
                            Some(text) => {
                                Some(FakeAnswer::Error(invalid_integer(self.kind, &text)))
                            }
                            None => self.server.answer_for(&command),
                        };
                        let sets = match answer {
                            Some(FakeAnswer::Rows { columns, rows }) => {
                                Ok(VecDeque::from([Set::Fixed(columns, rows.into())]))
                            }
                            Some(FakeAnswer::Affected(n)) => Ok(VecDeque::from([Set::Command(n)])),
                            Some(FakeAnswer::Error(error)) => Err(Error::Database(error)),
                            Some(FakeAnswer::Lost) => Ok(VecDeque::from([Set::Lost])),
                            Some(FakeAnswer::Slow(delay)) => {
                                Ok(VecDeque::from([Set::Sleep(delay)]))
                            }
                            None => parse(&command),
                        };
                        let sets = sets.map_err(|error| self.fail(error))?;
                        if is_write(&command) {
                            self.server.writes.fetch_add(1, Ordering::SeqCst);
                        }
                        sets
                    }
                }
            };
            if sets.front().is_some_and(|set| matches!(set, Set::Lost)) {
                self.lost = true;
                return Err(connection_lost());
            }
            if let Some(commits) = statement {
                self.started(commits);
            }
            let multi = sql.trim_start().to_ascii_lowercase().starts_with("results");
            let current = sets.pop_front().unwrap_or(Set::Done);
            self.server.open_results.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeExecution {
                outcome: current.outcome(),
                current,
                rest: sets,
                multi,
                cancel: self.canceller.generation.subscribe(),
                server: Arc::clone(&self.server),
                open: true,
                tx: Arc::clone(&self.tx),
                kind: self.kind,
                lose_on_close: normalized(sql).ends_with(" lose_on_close"),
            }) as Box<dyn Execution + 'a>)
        })
    }

    fn check<'a>(&'a mut self, sql: &'a str) -> BoxFuture<'a, Result<Checked>> {
        Box::pin(async move {
            self.server.checks.lock().unwrap().push(sql.to_owned());
            self.server.note(format!("check {sql}"));
            if self.server.connections_lost.load(Ordering::SeqCst) != self.connected_at {
                self.lost = true;
            }
            if self.lost {
                return Err(connection_lost());
            }
            let command = normalized(sql);
            let wait = match self.server.answer_for(&command) {
                Some(FakeAnswer::Error(error)) => return Ok(self.problem(error)),
                Some(FakeAnswer::Lost) => {
                    self.lost = true;
                    return Err(connection_lost());
                }
                Some(FakeAnswer::Slow(delay)) => Some(delay),
                Some(FakeAnswer::Rows { .. } | FakeAnswer::Affected(_)) => None,
                None => match parse(&command) {
                    Ok(sets) => match sets.front() {
                        Some(Set::Lost) => {
                            self.lost = true;
                            return Err(connection_lost());
                        }
                        Some(Set::Sleep(delay)) => Some(*delay),
                        _ => None,
                    },
                    Err(_) if is_control(&command) => None,
                    Err(Error::Database(error)) => return Ok(self.problem(error)),
                    Err(error) => return Err(error),
                },
            };
            if let Some(delay) = wait {
                let mut cancel = self.canceller.generation.subscribe();
                tokio::select! {
                    () = tokio::time::sleep(delay) => {}
                    _ = cancel.changed() => return Err(Error::Cancelled),
                }
            }
            Ok(Checked::Fine)
        })
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, Result<()>> {
        Box::pin(async move {
            drop(self);
            Ok(())
        })
    }
}

impl FakeSession {
    fn problem(&self, error: DbError) -> Checked {
        let code = error.code.as_deref().unwrap_or("");
        if self.kind == DbKind::MySql && matches!(code, "1295" | "1461") {
            return Checked::Unchecked(Unchecked::NotPreparable);
        }
        let missing_name = matches!(code, "42P01" | "42703" | "42883" | "3F000" | "42704");
        Checked::Problem {
            error,
            missing_name,
        }
    }
}

/// Statements the fake session's transaction takes, which [`parse`] does not know.
fn is_control(command: &str) -> bool {
    const WORDS: [&str; 9] = [
        "begin",
        "start",
        "commit",
        "rollback",
        "savepoint",
        "save",
        "release",
        "set",
        "vacuum",
    ];
    let first = command.split_whitespace().next().unwrap_or("");
    WORDS.contains(&first) || command == "count writes"
}

struct FakeCanceller {
    /// Bumped by every cancel; a running statement watches for a change.
    generation: watch::Sender<u64>,
    server: Arc<FakeServer>,
}

impl Canceller for FakeCanceller {
    fn cancel(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            self.server.note("cancel".to_owned());
            self.generation.send_modify(|generation| *generation += 1);
            let delay = *self.server.cancel_delay.lock().unwrap();
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            self.server.note("cancel done".to_owned());
            Ok(())
        })
    }
}

enum Set {
    Rows {
        next: u64,
        last: u64,
        fail_after: Option<u64>,
        /// What comes after `fail_after`: the connection drops instead of a database error.
        lose: bool,
        delay: Option<Duration>,
    },
    Sleep(Duration),
    Other,
    /// Rows given by [`FakeServer::answer`].
    Fixed(Vec<Column>, VecDeque<Row>),
    Command(u64),
    Lost,
    /// Fails `next_result` when it is next.
    Error,
    /// A command with this tag and no row count.
    Tag(String),
    Done,
}

impl Set {
    fn outcome(&self) -> Outcome {
        let column = |name: &str, type_name: &str| Column {
            name: name.to_owned(),
            type_name: type_name.to_owned(),
            nullable: Some(false),
            origin: None,
        };
        match self {
            Set::Rows { .. } => Outcome::Rows {
                columns: vec![column("n", "int8")],
            },
            Set::Sleep(_) => Outcome::Rows {
                columns: vec![column("slept", "int8")],
            },
            Set::Other => Outcome::Rows {
                columns: vec![column("other", "fake_type")],
            },
            Set::Fixed(columns, _) => Outcome::Rows {
                columns: columns.clone(),
            },
            Set::Command(n) => Outcome::Command {
                tag: Some(format!("UPDATE {n}")),
                rows_affected: Some(*n),
            },
            Set::Tag(tag) => Outcome::Command {
                tag: Some(tag.clone()),
                rows_affected: None,
            },
            Set::Lost | Set::Error | Set::Done => Outcome::Command {
                tag: None,
                rows_affected: None,
            },
        }
    }
}

struct FakeExecution {
    outcome: Outcome,
    current: Set,
    rest: VecDeque<Set>,
    multi: bool,
    cancel: watch::Receiver<u64>,
    server: Arc<FakeServer>,
    open: bool,
    tx: Arc<Mutex<FakeTx>>,
    kind: DbKind,
    lose_on_close: bool,
}

impl FakeExecution {
    fn fail(&mut self, error: Error) -> Error {
        self.finish();
        fail_transaction(&self.tx, self.kind, &error);
        error
    }

    fn finish(&mut self) {
        self.current = Set::Done;
        self.rest.clear();
    }

    fn release(&mut self) {
        if std::mem::take(&mut self.open) {
            self.server.open_results.fetch_sub(1, Ordering::SeqCst);
            self.server.note("close".to_owned());
        }
    }
}

impl Drop for FakeExecution {
    fn drop(&mut self) {
        self.release();
    }
}

impl Execution for FakeExecution {
    fn outcome(&self) -> &Outcome {
        &self.outcome
    }

    fn next_batch(&mut self, max_rows: usize) -> BoxFuture<'_, Result<Vec<Row>>> {
        Box::pin(async move {
            if self.cancel.has_changed().unwrap_or(false) {
                return Err(self.fail(self.server.cancelled()));
            }
            match &mut self.current {
                Set::Rows {
                    next,
                    last,
                    fail_after,
                    lose,
                    delay,
                } => {
                    if let Some(delay) = *delay {
                        tokio::time::sleep(delay).await;
                    }
                    let stop = (*last).min(fail_after.unwrap_or(u64::MAX));
                    if *next > stop {
                        if *next <= *last {
                            if *lose {
                                return Err(connection_lost());
                            }
                            return Err(self.fail(division_by_zero()));
                        }
                        return Ok(Vec::new());
                    }
                    let end = stop.min(*next + max_rows.max(1) as u64 - 1);
                    let batch = (*next..=end).map(|n| vec![Value::Int(n as i64)]).collect();
                    *next = end + 1;
                    self.server.batches.fetch_add(1, Ordering::SeqCst);
                    Ok(batch)
                }
                Set::Sleep(duration) => {
                    let duration = *duration;
                    let _running = Running::start(&self.server);
                    tokio::select! {
                        () = tokio::time::sleep(duration) => {
                            self.current = Set::Done;
                            Ok(vec![vec![Value::Int(1)]])
                        }
                        _ = self.cancel.changed() => Err(self.fail(self.server.cancelled())),
                    }
                }
                Set::Other => {
                    self.current = Set::Done;
                    Ok(vec![vec![Value::Other(Box::new(OtherValue {
                        type_name: "fake_type".to_owned(),
                        text: "(1,2)".to_owned(),
                    }))]])
                }
                Set::Fixed(_, rows) => {
                    let take = rows.len().min(max_rows.max(1));
                    if take > 0 {
                        self.server.batches.fetch_add(1, Ordering::SeqCst);
                    }
                    Ok(rows.drain(..take).collect())
                }
                Set::Command(_) | Set::Tag(_) | Set::Lost | Set::Error | Set::Done => {
                    Ok(Vec::new())
                }
            }
        })
    }

    fn next_result(&mut self) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move {
            let Some(next) = self.rest.pop_front() else {
                self.current = Set::Done;
                return Ok(false);
            };
            if matches!(next, Set::Error) {
                return Err(self.fail(division_by_zero()));
            }
            self.outcome = next.outcome();
            self.current = next;
            Ok(true)
        })
    }

    fn may_have_more_results(&self) -> bool {
        self.multi && !(matches!(self.current, Set::Done) && self.rest.is_empty())
    }

    fn close(&mut self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            self.finish();
            self.release();
            if self.lose_on_close {
                return Err(connection_lost());
            }
            Ok(())
        })
    }
}

/// Counts a `sleep` as running until it ends, even if its future is dropped.
struct Running(Arc<FakeServer>);

impl Running {
    fn start(server: &Arc<FakeServer>) -> Self {
        server.running.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(server))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, Ordering::SeqCst);
    }
}

fn division_by_zero() -> Error {
    database("22012", "division by zero")
}

fn database(code: &str, message: &str) -> Error {
    Error::Database(DbError {
        code: Some(code.to_owned()),
        message: message.to_owned(),
        detail: None,
        hint: None,
        position: None,
    })
}

fn invalid_integer(kind: DbKind, text: &str) -> DbError {
    let (code, message) = match kind {
        DbKind::SqlServer => (
            "245",
            format!(
                "Conversion failed when converting the nvarchar value '{text}' to data type int."
            ),
        ),
        _ => (
            "22P02",
            format!("invalid input syntax for type integer: \"{text}\""),
        ),
    };
    DbError {
        code: Some(code.to_owned()),
        message,
        detail: None,
        hint: None,
        position: None,
    }
}

/// `rollback to` a savepoint outside a transaction, as each server words it.
fn no_savepoint(kind: DbKind) -> Error {
    match kind {
        DbKind::SqlServer => database(
            "3903",
            "The ROLLBACK TRANSACTION request has no corresponding BEGIN TRANSACTION.",
        ),
        DbKind::MySql => database("1305", "SAVEPOINT qd_import does not exist"),
        DbKind::Sqlite => database("1", "no such savepoint: qd_import"),
        DbKind::Postgres => database(
            "25P01",
            "ROLLBACK TO SAVEPOINT can only be used in transaction blocks",
        ),
    }
}

fn permission_denied(relation: &str) -> Error {
    Error::Database(DbError {
        code: Some("42501".to_owned()),
        message: format!("permission denied for table {relation}"),
        detail: None,
        hint: None,
        position: None,
    })
}

fn connection_lost() -> Error {
    Error::ConnectionLost {
        message: "the fake server closed the connection".to_owned(),
    }
}

fn is_meta(sql: &str) -> bool {
    let sql = sql.trim_start();
    sql.get(..5)
        .is_some_and(|word| word.eq_ignore_ascii_case("meta "))
}

fn parse(sql: &str) -> Result<VecDeque<Set>> {
    let command = sql.trim().trim_end_matches(';').to_ascii_lowercase();
    let words: Vec<&str> = command.split_whitespace().collect();
    let number = |word: &str| word.parse::<u64>().ok();
    let rows = |n| Set::Rows {
        next: 1,
        last: n,
        fail_after: None,
        lose: false,
        delay: None,
    };
    let sets = match words.as_slice() {
        ["rows", n] => number(n).map(|n| vec![rows(n)]),
        ["rows", n, end @ ("fail_after" | "lose_after"), k] => {
            number(n).zip(number(k)).map(|(n, k)| {
                vec![Set::Rows {
                    next: 1,
                    last: n,
                    fail_after: Some(k),
                    lose: *end == "lose_after",
                    delay: None,
                }]
            })
        }
        ["rows", n, "lose_on_close"] => number(n).map(|n| vec![rows(n)]),
        ["rows", n, "delay", ms] => number(n).zip(number(ms)).map(|(n, ms)| {
            vec![Set::Rows {
                next: 1,
                last: n,
                fail_after: None,
                lose: false,
                delay: Some(Duration::from_millis(ms)),
            }]
        }),
        ["results", counts @ .., "delay", ms] if !counts.is_empty() => number(ms).and_then(|ms| {
            counts
                .iter()
                .map(|n| {
                    number(n).map(|n| Set::Rows {
                        next: 1,
                        last: n,
                        fail_after: None,
                        lose: false,
                        delay: Some(Duration::from_millis(ms)),
                    })
                })
                .collect()
        }),
        ["results", counts @ .., "error"] if !counts.is_empty() => counts
            .iter()
            .map(|n| number(n).map(rows))
            .chain([Some(Set::Error)])
            .collect(),
        ["results", counts @ .., "lose_on_close"] if !counts.is_empty() => {
            counts.iter().map(|n| number(n).map(rows)).collect()
        }
        ["results", counts @ ..] if !counts.is_empty() => {
            counts.iter().map(|n| number(n).map(rows)).collect()
        }
        ["sleep", ms] => number(ms).map(|ms| vec![Set::Sleep(Duration::from_millis(ms))]),
        ["update", n] => number(n).map(|n| vec![Set::Command(n)]),
        ["other"] => Some(vec![Set::Other]),
        ["lose_connection"] => Some(vec![Set::Lost]),
        ["select", "nextval"] | ["select", "1"] => Some(vec![rows(1)]),
        [first, ..] if is_write(first) => Some(vec![Set::Tag(first.to_ascii_uppercase())]),
        _ => None,
    };
    sets.map(VecDeque::from).ok_or_else(|| {
        Error::Database(DbError {
            code: Some("42601".to_owned()),
            message: format!(
                "syntax error at or near \"{}\"",
                words.first().copied().unwrap_or("")
            ),
            detail: None,
            hint: None,
            position: Some(1),
        })
    })
}

/// Runs one `meta` statement through the session it is given, so delays, cancels and lost
/// connections apply as on a real server, then answers from the server's catalog.
struct FakeIntrospector {
    server: Arc<FakeServer>,
}

impl FakeIntrospector {
    async fn read(&self, session: &mut dyn Session, request: String) -> Result<FakeCatalog> {
        read_rows(session, &format!("meta {request}")).await?;
        Ok(self.server.catalog.lock().unwrap().clone())
    }
}

impl Introspector for FakeIntrospector {
    fn namespaces<'a>(
        &'a self,
        session: &'a mut dyn Session,
    ) -> BoxFuture<'a, Result<Vec<Namespace>>> {
        Box::pin(async move {
            let catalog = self.read(session, "namespaces".to_owned()).await?;
            Ok(catalog
                .namespaces
                .into_iter()
                .map(|namespace| namespace.namespace)
                .collect())
        })
    }

    fn relations<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Relation>>> {
        Box::pin(async move {
            let catalog = self.read(session, format!("relations {namespace}")).await?;
            Ok(catalog
                .namespace(namespace)
                .map(|namespace| {
                    namespace
                        .relations
                        .iter()
                        .map(|relation| relation.relation.clone())
                        .collect()
                })
                .unwrap_or_default())
        })
    }

    fn columns<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relations: &'a [&'a str],
    ) -> BoxFuture<'a, Result<BTreeMap<String, Vec<ColumnInfo>>>> {
        Box::pin(async move {
            let request = format!("columns {namespace} {}", relations.join(", "));
            let catalog = self.read(session, request).await?;
            let mut columns = BTreeMap::new();
            for name in relations {
                if let Some(relation) = catalog.relation(namespace, name)? {
                    columns.insert((*name).to_owned(), relation.details.columns.clone());
                }
            }
            Ok(columns)
        })
    }

    fn details<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<RelationDetails>>> {
        Box::pin(async move {
            let catalog = self
                .read(session, format!("details {namespace}.{relation}"))
                .await?;
            Ok(catalog
                .relation(namespace, relation)?
                .map(|relation| relation.details.clone()))
        })
    }

    fn query_origins<'a>(
        &'a self,
        session: &'a mut dyn Session,
        _sql: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Option<RelationColumn>>>> {
        Box::pin(async move {
            let origins = self.server.query_origins.lock().unwrap().clone();
            let Some(origins) = origins else {
                return Err(Error::Unsupported("reading column origins".into()));
            };
            read_rows(session, "meta query_origins").await?;
            Ok(origins)
        })
    }

    fn origins<'a>(
        &'a self,
        session: &'a mut dyn Session,
        columns: &'a [(u32, i16)],
    ) -> BoxFuture<'a, Result<Vec<Option<RelationColumn>>>> {
        Box::pin(async move {
            read_rows(session, "meta origins").await?;
            let origins = self.server.origins.lock().unwrap();
            Ok(columns
                .iter()
                .map(|pair| origins.get(pair).cloned())
                .collect())
        })
    }

    fn ddl<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            let catalog = self
                .read(session, format!("ddl {namespace}.{relation}"))
                .await?;
            Ok(catalog
                .relation(namespace, relation)?
                .map(|relation| relation.ddl.clone()))
        })
    }

    fn references<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<Reference>>>> {
        Box::pin(async move {
            let catalog = self
                .read(session, format!("references {namespace}.{relation}"))
                .await?;
            Ok(catalog
                .relation(namespace, relation)?
                .map(|relation| relation.references.clone()))
        })
    }

    fn create_table<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
        into: &'a str,
    ) -> BoxFuture<'a, Result<Option<TableScript>>> {
        Box::pin(async move {
            let request = format!("create_table {namespace}.{relation} {into}");
            let catalog = self.read(session, request).await?;
            let Some(found) = catalog.relation(namespace, relation)? else {
                return Ok(None);
            };
            if found.relation.kind != RelationKind::Table {
                return Ok(None);
            }
            Ok(Some(found.script.clone().unwrap_or_else(|| TableScript {
                columns: found.details.columns.clone(),
                table: vec![format!("create table {into}.{relation}")],
                ..TableScript::default()
            })))
        })
    }

    fn table_facts<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
    ) -> BoxFuture<'a, Result<BTreeMap<String, TableFacts>>> {
        Box::pin(async move {
            let catalog = self
                .read(session, format!("table_facts {namespace}"))
                .await?;
            Ok(catalog
                .namespace(namespace)
                .into_iter()
                .flat_map(|namespace| &namespace.relations)
                .filter(|relation| relation.facts != TableFacts::default())
                .map(|relation| (relation.relation.name.clone(), relation.facts.clone()))
                .collect())
        })
    }

    /// Sizes from the properties of each relation; a denied relation is left out, as a server
    /// leaves out a table the user cannot see.
    fn table_sizes<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
    ) -> BoxFuture<'a, Result<BTreeMap<String, TableSize>>> {
        Box::pin(async move {
            let catalog = self.read(session, format!("sizes {namespace}")).await?;
            Ok(catalog
                .namespace(namespace)
                .into_iter()
                .flat_map(|namespace| &namespace.relations)
                .filter(|relation| !relation.denied)
                .filter_map(|relation| {
                    let size = relation.properties.size()?;
                    Some((relation.relation.name.clone(), size))
                })
                .collect())
        })
    }

    fn triggers<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<TriggerInfo>>>> {
        Box::pin(async move {
            let catalog = self
                .read(session, format!("triggers {namespace}.{relation}"))
                .await?;
            Ok(catalog
                .relation(namespace, relation)?
                .map(|relation| relation.triggers.clone()))
        })
    }

    fn properties<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<RelationProperties>>> {
        Box::pin(async move {
            let catalog = self
                .read(session, format!("properties {namespace}.{relation}"))
                .await?;
            Ok(catalog
                .relation(namespace, relation)?
                .map(|relation| relation.properties.clone()))
        })
    }
}
