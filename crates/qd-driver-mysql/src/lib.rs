//! MySQL and MariaDB driver: the `qd-driver` traits over a patched `mysql_async`, on the text
//! protocol, and the binary one for statements that read rows, which carries `FLOAT` in full.
//! `KILL QUERY` goes over a second connection, opened together with the session's own. Metadata
//! comes from `information_schema` (`introspect`).

mod cache;
mod charset;
mod config;
mod create;
mod decode;
mod error;
mod grants;
mod introspect;
mod read_only;
mod statement;
mod track;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use mysql_async::consts::StatusFlags;
use mysql_async::prelude::Queryable;
use mysql_async::{BinaryProtocol, Conn, DriverError, QueryResult, Statement, TextProtocol};
use qd_core::{
    Checked, ConnectErrorKind, ConnectionConfig, DbError, DbKind, Error, Result, Row, ServerInfo,
    TlsInfo, TlsMode, TransactionStatus, Unchecked,
};
use qd_driver::{BoxFuture, Canceller, Driver, Execution, Introspector, Outcome, Session};
use secrecy::SecretString;
use tokio::sync::Mutex;

use crate::config::Settings;
use crate::decode::Decoder;
use crate::error::{QUERY_INTERRUPTED, connect_error};
use crate::introspect::MySqlIntrospector;

const CLOSE_WAIT: Duration = Duration::from_secs(5);
/// Server errors after which the connection is gone: shutdown (1053), killed (MariaDB 1927),
/// idle too long (MySQL 4031).
const CONNECTION_GONE: [u16; 3] = [1053, 1927, 4031];
const UNKNOWN_SYSTEM_VARIABLE: u16 = 1193;
/// The server cannot prepare the statement (1295), or holds as many prepared statements as it
/// allows (1461): the statement goes over the text protocol.
const NOT_PREPARED: [u16; 2] = [1295, 1461];
const CANNOT_PREPARE: u16 = 1295;
/// Errors of a name the server does not have: table, column, function or procedure, database.
const MISSING_NAME: [u16; 4] = [1146, 1054, 1305, 1049];

#[derive(Debug, Default, Clone, Copy)]
pub struct MySqlDriver;

impl MySqlDriver {
    pub fn new() -> Self {
        Self
    }
}

impl Driver for MySqlDriver {
    fn kind(&self) -> DbKind {
        DbKind::MySql
    }

    fn refused_write(&self, error: &DbError) -> bool {
        error.code.as_deref() == Some("1792")
    }

    fn introspector(&self) -> Arc<dyn Introspector> {
        Arc::new(MySqlIntrospector)
    }

    fn connect<'a>(
        &'a self,
        config: &'a ConnectionConfig,
        secret: Option<&'a SecretString>,
    ) -> BoxFuture<'a, Result<Box<dyn Session>>> {
        Box::pin(async move {
            let settings = config::settings(config, secret)?;
            // Without the extra connection the session still works; `cancel` opens it again.
            let (main, aux) = tokio::join!(open(&settings), open(&settings));
            let mut conn = main?;
            let Prepared {
                server,
                read_only,
                watched,
            } = prepare(&mut conn, config.read_only, settings.tls).await?;
            let transaction = status_of(&conn);
            let shared = Arc::new(Shared {
                id: conn.id(),
                settings,
                aux: Mutex::new(aux.ok()),
                cancel_requested: AtomicBool::new(false),
                closed: AtomicBool::new(false),
            });
            Ok(Box::new(MySqlSession {
                conn: Some(conn),
                server,
                canceller: Arc::new(MySqlCanceller(shared.clone())),
                shared,
                lost: None,
                abandoned: false,
                binary: false,
                statements: cache::Statements::default(),
                read_only,
                watched,
                read_tracking: false,
                transaction,
            }) as Box<dyn Session>)
        })
    }
}

/// With [`TlsMode::Prefer`], a server without TLS gets a second try without it: `mysql_async`
/// has no such mode.
async fn open(settings: &Settings) -> Result<Conn> {
    let timeout = settings.connect_timeout;
    let connect = async {
        match (Conn::new(settings.opts.clone()).await, &settings.plain) {
            (
                Err(mysql_async::Error::Driver(DriverError::NoClientSslFlagFromServer)),
                Some(plain),
            ) => Conn::new(plain.clone()).await,
            (result, _) => result,
        }
    };
    match tokio::time::timeout(timeout, connect).await {
        Ok(result) => result.map_err(connect_error),
        Err(_) => Err(Error::Connect {
            kind: ConnectErrorKind::Network,
            message: format!("no answer from the server within {} s", timeout.as_secs()),
        }),
    }
}

/// Reads the version, and makes sure the session uses `utf8mb4` and the server reports when that
/// changes. With `read_only`, turns the server's read-only mode on and has the server report when
/// it changes too; returns the name of its variable.
async fn prepare(conn: &mut Conn, read_only: bool, tls: TlsMode) -> Result<Prepared> {
    let failed = |error: mysql_async::Error| Error::Connect {
        kind: ConnectErrorKind::Other,
        message: error.to_string(),
    };
    let row: Option<mysql_async::Row> = conn
        .query_first(
            "select version(), @@character_set_client, @@character_set_connection, \
             @@character_set_results, @@session_track_system_variables",
        )
        .await
        .map_err(failed)?;
    let values: Vec<String> = row
        .map(|row| row.unwrap().into_iter().map(plain_text).collect())
        .unwrap_or_default();
    let Ok([version, client, connection, results, tracked]) = <[String; 5]>::try_from(values)
    else {
        return Err(Error::Connect {
            kind: ConnectErrorKind::Other,
            message: "unexpected answer to the session settings query".into(),
        });
    };
    if [client, connection, results]
        .iter()
        .any(|charset| !charset.eq_ignore_ascii_case(charset::UTF8MB4))
    {
        conn.query_drop("set names utf8mb4").await.map_err(failed)?;
    }
    let not_read_only = |reason: String| Error::Connect {
        kind: ConnectErrorKind::Other,
        message: format!("could not make the session read-only: {reason}"),
    };
    let variable = if read_only {
        Some(make_read_only(conn).await.map_err(not_read_only)?)
    } else {
        None
    };
    let mut watched = charset::VARIABLES.to_vec();
    if let Some(variable) = variable {
        watched.extend([variable, read_only::TRANSACTION_INFO]);
    }
    if tracked.trim() != "*" {
        let mut names: Vec<&str> = tracked
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect();
        let known = names.len();
        for &variable in &watched {
            if !names.iter().any(|name| name.eq_ignore_ascii_case(variable)) {
                names.push(variable);
            }
        }
        // Names come from the server; anything but a plain name would need quoting.
        let plain = |name: &&str| name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if names.len() > known && names.iter().all(plain) {
            let sql = format!(
                "set session session_track_system_variables = '{}'",
                names.join(",")
            );
            conn.query_drop(sql).await.map_err(failed)?;
        } else if names.len() > known && variable.is_some() {
            return Err(not_read_only(
                "session_track_system_variables holds names querydo cannot extend".into(),
            ));
        }
    }
    if variable.is_some() {
        let sql = format!(
            "set session {} = {}",
            read_only::TRANSACTION_INFO,
            read_only::CHARACTERISTICS
        );
        conn.query_drop(sql)
            .await
            .map_err(|error| not_read_only(error.to_string()))?;
    }
    let tls = match tls {
        TlsMode::Disable => None,
        mode => tls_info(conn, mode).await.map_err(failed)?,
    };
    conn.take_session_changes();
    let product = if version.contains("MariaDB") {
        "MariaDB"
    } else {
        "MySQL"
    };
    Ok(Prepared {
        server: ServerInfo {
            product: product.to_owned(),
            version,
            tls,
        },
        read_only: variable,
        watched,
    })
}

/// The TLS of the connection as the server reports it, its cipher in OpenSSL's words; `None`
/// when it went without, as [`TlsMode::Prefer`] does with a server that has none.
async fn tls_info(conn: &mut Conn, mode: TlsMode) -> mysql_async::Result<Option<TlsInfo>> {
    let rows: Vec<(String, String)> = conn
        .query("show session status where variable_name in ('Ssl_version', 'Ssl_cipher')")
        .await?;
    let value = |name: &str| {
        rows.iter()
            .find(|(variable, _)| variable.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
            .unwrap_or_default()
    };
    let version = value("Ssl_version");
    if version.is_empty() {
        return Ok(None);
    }
    Ok(Some(TlsInfo {
        version: version.replace("TLSv", "TLS "),
        cipher: value("Ssl_cipher").to_owned(),
        verified: mode.checks_certificate(),
    }))
}

struct Prepared {
    server: ServerInfo,
    read_only: Option<&'static str>,
    /// What `session_track_system_variables` must keep listing.
    watched: Vec<&'static str>,
}

/// Turns read-only mode on and reads it back; MariaDB 10.11 answers `1193` for the newer
/// variable name.
async fn make_read_only(conn: &mut Conn) -> std::result::Result<&'static str, String> {
    conn.query_drop("set session transaction read only")
        .await
        .map_err(|error| error.to_string())?;
    let mut variable = read_only::VARIABLE;
    let value = match read_variable(conn, variable).await {
        Err(mysql_async::Error::Server(error)) if error.code == UNKNOWN_SYSTEM_VARIABLE => {
            variable = read_only::OLD_VARIABLE;
            read_variable(conn, variable).await
        }
        other => other,
    }
    .map_err(|error| error.to_string())?;
    if value != "1" {
        return Err(format!("{variable} reads {value:?} after turning it on"));
    }
    Ok(variable)
}

async fn read_variable(conn: &mut Conn, variable: &str) -> mysql_async::Result<String> {
    let value: Option<mysql_async::Value> = conn
        .query_first(format!("select @@session.{variable}"))
        .await?;
    Ok(value.map(plain_text).unwrap_or_default())
}

fn status_of(conn: &Conn) -> TransactionStatus {
    if conn.status().contains(StatusFlags::SERVER_STATUS_IN_TRANS) {
        TransactionStatus::Active
    } else {
        TransactionStatus::Idle
    }
}

fn plain_text(value: mysql_async::Value) -> String {
    match value {
        mysql_async::Value::Bytes(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        mysql_async::Value::NULL => String::new(),
        other => other.as_sql(true),
    }
}

/// What the session and its canceller share.
struct Shared {
    /// The session connection's id, for `KILL QUERY`.
    id: u32,
    /// Holds the password, inside `mysql_async`; used only to open the extra connection again,
    /// with the TLS of the session's.
    settings: Settings,
    /// Only ever sends `KILL QUERY`.
    aux: Mutex<Option<Conn>>,
    /// Set by the canceller, cleared by `execute`: tells a cancel from another session's
    /// `KILL QUERY`, which report the same error.
    cancel_requested: AtomicBool,
    closed: AtomicBool,
}

impl Shared {
    /// Stops the statement running on the session's connection. A server that closed the idle
    /// extra connection (`wait_timeout`) gets a new one, once.
    async fn kill(&self) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let sql = format!("KILL QUERY {}", self.id);
        let mut aux = self.aux.lock().await;
        let mut retried = false;
        loop {
            let conn = match aux.take().filter(|conn| !conn.is_disconnected()) {
                Some(conn) => aux.insert(conn),
                None => aux.insert(open(&self.settings).await?),
            };
            match conn.query_drop(sql.as_str()).await {
                Ok(()) => return Ok(()),
                Err(mysql_async::Error::Server(error)) => return Err(error::database(error, &sql)),
                Err(error) if retried => {
                    return Err(Error::Connect {
                        kind: ConnectErrorKind::Network,
                        message: error.to_string(),
                    });
                }
                Err(_) => {
                    aux.take();
                    retried = true;
                }
            }
        }
    }
}

struct MySqlSession {
    /// `None` once the connection is gone.
    conn: Option<Conn>,
    server: ServerInfo,
    shared: Arc<Shared>,
    canceller: Arc<MySqlCanceller>,
    lost: Option<String>,
    /// An `Execution` was dropped before its result was read or closed; `Drop` cannot wait, so the
    /// next call stops and reads it.
    abandoned: bool,
    /// The result on the connection came over the binary protocol, and is read with it.
    binary: bool,
    statements: cache::Statements<Statement>,
    /// The read-only variable, once read-only mode is on.
    read_only: Option<&'static str>,
    watched: Vec<&'static str>,
    /// The last statement may have changed what the server reports, which it does not report; the
    /// list is read again once the statement ends.
    read_tracking: bool,
    /// After the last statement; kept when the connection is lost.
    transaction: TransactionStatus,
}

impl MySqlSession {
    fn conn(&mut self) -> Result<&mut Conn> {
        if let Some(message) = &self.lost {
            return Err(Error::ConnectionLost {
                message: message.clone(),
            });
        }
        if self.conn.as_ref().is_none_or(Conn::is_disconnected) {
            return Err(self.lose("connection closed".to_owned()));
        }
        self.conn.as_mut().ok_or_else(|| Error::ConnectionLost {
            message: "connection closed".to_owned(),
        })
    }

    /// `COM_STMT_CLOSE` has no reply, so this costs no round trip.
    async fn close_statement(&mut self, statement: Statement) -> Result<()> {
        let closed = self.conn()?.close(statement).await;
        closed.map_err(|error| self.lose(error.to_string()))
    }

    async fn forget_statements(&mut self) -> Result<()> {
        for statement in self.statements.take_all() {
            self.close_statement(statement).await?;
        }
        Ok(())
    }

    /// Dropping the connection makes `mysql_async` close it in the background.
    fn lose(&mut self, message: String) -> Error {
        self.lost = Some(message.clone());
        self.conn = None;
        Error::ConnectionLost { message }
    }

    fn convert(&mut self, error: mysql_async::Error, sql: &str) -> Error {
        match error {
            mysql_async::Error::Server(error)
                if error.code == QUERY_INTERRUPTED
                    && self.shared.cancel_requested.load(Ordering::SeqCst) =>
            {
                Error::Cancelled
            }
            mysql_async::Error::Server(error) if CONNECTION_GONE.contains(&error.code) => {
                self.lose(format!("{} ({})", error.message, error.code))
            }
            mysql_async::Error::Server(error) => error::database(error, sql),
            other => self.lose(other.to_string()),
        }
    }

    /// After a statement: keeps the transaction status, and closes the session when the statement
    /// left `utf8mb4` or turned read-only mode off. Closing ends an open transaction, as the
    /// PostgreSQL driver does.
    async fn check_session(&mut self) -> Result<()> {
        let Some(conn) = self.conn.as_mut() else {
            return Ok(());
        };
        self.transaction = status_of(conn);
        let changes = conn.take_session_changes();
        let mut reason = self
            .read_only
            .and_then(|_| read_only::turned_off(&changes))
            .or_else(|| charset::left_utf8mb4(&changes));
        if reason.is_none() && std::mem::take(&mut self.read_tracking) {
            let tracked = read_variable(conn, track::TRACKED).await;
            let tracked =
                tracked.map_err(|error| self.convert(error, "select @@session.<tracked>"))?;
            reason = track::stopped_reporting(&tracked, &self.watched);
        }
        match reason {
            Some(reason) => Err(self.shut(reason).await),
            None => Ok(()),
        }
    }

    async fn shut(&mut self, reason: String) -> Error {
        if let Some(conn) = self.conn.take() {
            let _ = tokio::time::timeout(CLOSE_WAIT, conn.disconnect()).await;
        }
        self.lost = Some(reason.clone());
        Error::ConnectionLost { message: reason }
    }

    /// After the server refused a statement: the error packet cleared the transaction flags, though
    /// the transaction stays open. The error is returned unless the session closed meanwhile.
    async fn after_error(&mut self, error: Error) -> Error {
        if !matches!(error, Error::Database(_) | Error::Cancelled) {
            return error;
        }
        match self.ask_again().await {
            Ok(()) => error,
            Err(closed) => closed,
        }
    }

    /// Reads the flags again with `DO 0` when a transaction was open. A read-only session reads
    /// its mode back instead, which reads the flags too: a procedure that turns the mode off
    /// and then fails is never reported by MariaDB, and by MySQL only in the OK packet of the
    /// next statement, after that statement has run.
    async fn ask_again(&mut self) -> Result<()> {
        if let Some(variable) = self.read_only {
            let read = read_variable(self.conn()?, variable).await;
            match read {
                Ok(value) if value == "1" => {}
                Ok(_) => {
                    let reason = read_only::closed(&format!("{variable} was turned off"));
                    return Err(self.shut(reason).await);
                }
                Err(error) => return Err(self.convert(error, "select @@session.<read-only>")),
            }
        } else if self.transaction == TransactionStatus::Active {
            let done = self.conn()?.query_drop("do 0").await;
            done.map_err(|error| self.convert(error, "do 0"))?;
        } else {
            return self.check_session().await;
        }
        self.check_session().await
    }

    /// Stops what is left of the statement, then reads it to the end. Without the `KILL` the
    /// server would send every remaining row first.
    async fn discard(&mut self) -> Result<()> {
        let _ = self.shared.kill().await;
        self.drain().await
    }

    /// Reads every row and result set left, ignoring server errors such as the 1317 that
    /// `KILL QUERY` causes; after one, reads the transaction status again.
    async fn drain(&mut self) -> Result<()> {
        let mut refused = false;
        let binary = self.binary;
        loop {
            let step = {
                let conn = self.conn()?;
                match next_row(conn, binary).await {
                    Ok(Some(_)) => Ok(false),
                    Ok(None) if result_columns(conn).is_some() => Ok(false),
                    // Nothing left, or an error stored for a later result set.
                    Ok(None) => next_row(conn, binary).await.map(|row| row.is_none()),
                    Err(error) => Err(error),
                }
            };
            match step {
                Ok(true) if refused => return self.ask_again().await,
                Ok(true) => return self.check_session().await,
                Ok(false) => {}
                Err(mysql_async::Error::Server(_)) => refused = true,
                Err(other) => return Err(self.lose(other.to_string())),
            }
        }
    }
}

impl Session for MySqlSession {
    fn server(&self) -> &ServerInfo {
        &self.server
    }

    fn kind(&self) -> DbKind {
        DbKind::MySql
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        self.canceller.clone()
    }

    fn transaction_status(&self) -> Option<TransactionStatus> {
        Some(self.transaction)
    }

    fn execute<'a>(&'a mut self, sql: &'a str) -> BoxFuture<'a, Result<Box<dyn Execution + 'a>>> {
        Box::pin(async move {
            self.conn()?;
            if std::mem::take(&mut self.abandoned) {
                self.discard().await?;
            }
            self.check_session().await?;
            self.read_tracking = track::may_change_tracking(sql);
            self.shared.cancel_requested.store(false, Ordering::SeqCst);
            let mut execution = MySqlExecution {
                session: self,
                sql,
                outcome: Outcome::Command {
                    tag: None,
                    rows_affected: None,
                },
                decoders: Vec::new(),
                state: State::Finished,
                pending_error: None,
                may_return_sets: statement::may_return_sets(sql),
            };
            if statement::is_empty(sql) {
                return Ok(Box::new(execution) as Box<dyn Execution + 'a>);
            }
            execution.start().await?;
            Ok(Box::new(execution) as Box<dyn Execution + 'a>)
        })
    }

    /// `COM_STMT_PREPARE`, then `COM_STMT_CLOSE` at once; never kept with the prepared statements
    /// of runs. A statement with `:name` is not sent: `mysql_async` would prepare it with `?` in
    /// place of the names, which is not what a run sends.
    fn check<'a>(&'a mut self, sql: &'a str) -> BoxFuture<'a, Result<Checked>> {
        Box::pin(async move {
            self.conn()?;
            if std::mem::take(&mut self.abandoned) {
                self.discard().await?;
            }
            if statement::has_named_params(sql) {
                return Ok(Checked::Unchecked(Unchecked::Unsupported));
            }
            self.shared.cancel_requested.store(false, Ordering::SeqCst);
            let prepared = self.conn()?.prep(sql).await;
            let error = match prepared {
                Ok(statement) => {
                    self.close_statement(statement).await?;
                    return Ok(Checked::Fine);
                }
                Err(mysql_async::Error::Server(error)) if error.code == CANNOT_PREPARE => {
                    return Ok(Checked::Unchecked(Unchecked::NotPreparable));
                }
                Err(mysql_async::Error::Server(error)) if NOT_PREPARED.contains(&error.code) => {
                    return Ok(Checked::Unchecked(Unchecked::Failed));
                }
                Err(error) => self.convert(error, sql),
            };
            match error {
                Error::Database(error) => Ok(Checked::Problem {
                    missing_name: error
                        .code
                        .as_deref()
                        .and_then(|code| code.parse().ok())
                        .is_some_and(|code| MISSING_NAME.contains(&code)),
                    error,
                }),
                other => Err(other),
            }
        })
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, Result<()>> {
        let mut session = *self;
        Box::pin(async move {
            if session.abandoned && session.lost.is_none() {
                let _ = session.discard().await;
            }
            session.shared.closed.store(true, Ordering::SeqCst);
            let aux = session.shared.aux.lock().await.take();
            if let Some(aux) = aux {
                let _ = tokio::time::timeout(CLOSE_WAIT, aux.disconnect()).await;
            }
            if let Some(conn) = session.conn.take() {
                let _ = tokio::time::timeout(CLOSE_WAIT, conn.disconnect()).await;
            }
            Ok(())
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Rows of the current result set may follow.
    Reading,
    /// The current result set is read; another one, or the statement's final OK, may follow.
    SetEnded,
    /// Nothing is left on the connection.
    Finished,
}

struct MySqlExecution<'a> {
    session: &'a mut MySqlSession,
    sql: &'a str,
    outcome: Outcome,
    decoders: Vec<Decoder>,
    state: State,
    /// An error that came after rows already returned; the next call returns it.
    pending_error: Option<Error>,
    /// `CALL` and `EXECUTE`: the only statements that return several result sets while the client
    /// asks for one statement at a time (no `CLIENT_MULTI_STATEMENTS`).
    may_return_sets: bool,
}

impl MySqlExecution<'_> {
    async fn start(&mut self) -> Result<()> {
        let statement = self.prepare().await?;
        self.session.binary = statement.is_some();
        let conn = self.session.conn()?;
        let started = match statement {
            Some(statement) => match conn.exec_iter(statement, ()).await {
                Ok(result) => Ok((result.columns(), result.affected_rows())),
                Err(error) => Err(error),
            },
            None => match conn.query_iter(self.sql).await {
                Ok(result) => Ok((result.columns(), result.affected_rows())),
                Err(error) => Err(error),
            },
        };
        let (columns, affected) = match started {
            Ok(started) => started,
            Err(error) => {
                let error = self.session.convert(error, self.sql);
                // A statement the server no longer runs (one it failed to prepare again) is
                // prepared anew next time.
                if let Some(statement) = self.session.statements.remove(self.sql)
                    && !matches!(error, Error::ConnectionLost { .. })
                {
                    self.session.close_statement(statement).await?;
                }
                return Err(self.session.after_error(error).await);
            }
        };
        match columns {
            Some(columns) if !columns.is_empty() => {
                self.start_set(&columns);
                Ok(())
            }
            _ => {
                self.outcome = match statement::tag_verb(self.sql) {
                    Some(verb) => Outcome::Command {
                        tag: Some(format!("{verb} {affected}")),
                        rows_affected: Some(affected),
                    },
                    None => Outcome::Command {
                        tag: None,
                        rows_affected: None,
                    },
                };
                self.state = State::SetEnded;
                if !self.more_sets().await? {
                    self.state = State::Finished;
                    self.session.check_session().await?;
                }
                Ok(())
            }
        }
    }

    /// The statement, prepared, when it goes over the binary protocol: kept from an earlier run, or
    /// prepared now. Preparing does not run it, so a statement the server cannot prepare still runs
    /// once, over the text one. Before a statement over the text protocol, the session forgets
    /// every statement it kept (`cache`).
    async fn prepare(&mut self) -> Result<Option<Statement>> {
        let session = &mut *self.session;
        if !session.shared.settings.exact_floats
            || !statement::reads_binary(self.sql, session.server.product == "MariaDB")
            || statement::has_named_params(self.sql)
        {
            session.forget_statements().await?;
            return Ok(None);
        }
        if let Some(statement) = session.statements.get(self.sql) {
            return Ok(Some(statement));
        }
        let prepared = session.conn()?.prep(self.sql).await;
        match prepared {
            Ok(statement) if statement.num_params() == 0 => {
                if let Some(out) = session.statements.put(self.sql, statement.clone()) {
                    session.close_statement(out).await?;
                }
                Ok(Some(statement))
            }
            // Over the text protocol the server refuses `?` itself, as it always has.
            Ok(statement) => {
                session.close_statement(statement).await?;
                session.forget_statements().await?;
                Ok(None)
            }
            Err(mysql_async::Error::Server(error)) if NOT_PREPARED.contains(&error.code) => {
                session.forget_statements().await?;
                Ok(None)
            }
            Err(error) => {
                let error = session.convert(error, self.sql);
                Err(session.after_error(error).await)
            }
        }
    }

    fn start_set(&mut self, columns: &[mysql_async::Column]) {
        let (columns, decoders) = columns.iter().map(decode::column).unzip();
        self.outcome = Outcome::Rows { columns };
        self.decoders = decoders;
        self.state = State::Reading;
    }

    /// After a result set ends: reads the OK packets that follow it, and tells whether a set
    /// with rows comes next (`CALL`). An error the server sent for a later set is returned.
    async fn more_sets(&mut self) -> Result<bool> {
        let binary = self.session.binary;
        loop {
            let step = {
                let conn = self.session.conn()?;
                match result_columns(conn) {
                    Some(columns) if !columns.is_empty() => return Ok(true),
                    Some(_) => next_row(conn, binary).await.map(|_| false),
                    None => next_row(conn, binary).await.map(|row| row.is_none()),
                }
            };
            match step {
                Ok(true) => return Ok(false),
                Ok(false) => {}
                Err(error) => {
                    self.state = State::Finished;
                    let error = self.session.convert(error, self.sql);
                    return Err(self.session.after_error(error).await);
                }
            }
        }
    }
}

impl Execution for MySqlExecution<'_> {
    fn outcome(&self) -> &Outcome {
        &self.outcome
    }

    fn next_batch(&mut self, max_rows: usize) -> BoxFuture<'_, Result<Vec<Row>>> {
        Box::pin(async move {
            if let Some(error) = self.pending_error.take() {
                return Err(error);
            }
            if self.state != State::Reading {
                return Ok(Vec::new());
            }
            let max_rows = max_rows.max(1);
            let mut rows = Vec::with_capacity(max_rows.min(1_024));
            let binary = self.session.binary;
            let failure = {
                let conn = self.session.conn()?;
                loop {
                    if rows.len() >= max_rows {
                        break None;
                    }
                    match next_row(conn, binary).await {
                        Ok(Some(row)) => rows.push(decode_row(&self.decoders, row)),
                        Ok(None) => {
                            self.state = State::SetEnded;
                            break None;
                        }
                        Err(error) => {
                            self.state = State::Finished;
                            break Some(error);
                        }
                    }
                }
            };
            let error = match failure {
                Some(error) => {
                    let error = self.session.convert(error, self.sql);
                    Some(self.session.after_error(error).await)
                }
                None if self.state == State::SetEnded => match self.more_sets().await {
                    Ok(true) => None,
                    Ok(false) => {
                        self.state = State::Finished;
                        self.session.check_session().await.err()
                    }
                    Err(error) => Some(error),
                },
                None => None,
            };
            match error {
                Some(error) if rows.is_empty() => Err(error),
                Some(error) => {
                    self.pending_error = Some(error);
                    Ok(rows)
                }
                None => Ok(rows),
            }
        })
    }

    fn next_result(&mut self) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move {
            if let Some(error) = self.pending_error.take() {
                return Err(error);
            }
            let binary = self.session.binary;
            while self.state == State::Reading {
                let next = next_row(self.session.conn()?, binary).await;
                match next {
                    Ok(Some(_)) => {}
                    Ok(None) => self.state = State::SetEnded,
                    Err(error) => {
                        self.state = State::Finished;
                        let error = self.session.convert(error, self.sql);
                        return Err(self.session.after_error(error).await);
                    }
                }
            }
            if self.state == State::Finished {
                return Ok(false);
            }
            if self.more_sets().await? {
                let columns = result_columns(self.session.conn()?).unwrap_or_default();
                self.start_set(&columns);
                return Ok(true);
            }
            self.state = State::Finished;
            self.session.check_session().await?;
            Ok(false)
        })
    }

    fn may_have_more_results(&self) -> bool {
        match self.state {
            State::Reading => self.may_return_sets,
            // `more_sets` has run: a set with rows comes next.
            State::SetEnded => true,
            State::Finished => false,
        }
    }

    fn close(&mut self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            self.pending_error = None;
            let rows_left = match self.state {
                State::Finished => return Ok(()),
                State::Reading => true,
                State::SetEnded => {
                    result_columns(self.session.conn()?).is_some_and(|columns| !columns.is_empty())
                }
            };
            self.state = State::Finished;
            if rows_left {
                self.session.discard().await
            } else {
                self.session.drain().await
            }
        })
    }
}

impl Drop for MySqlExecution<'_> {
    fn drop(&mut self) {
        if self.state != State::Finished {
            self.session.abandoned = true;
        }
    }
}

/// The next row of the result on the connection, read with the protocol it came over.
async fn next_row(conn: &mut Conn, binary: bool) -> mysql_async::Result<Option<mysql_async::Row>> {
    if binary {
        QueryResult::<BinaryProtocol>::new(conn).next().await
    } else {
        QueryResult::<TextProtocol>::new(conn).next().await
    }
}

/// The columns of the result set on the connection, whichever protocol it came over.
fn result_columns(conn: &mut Conn) -> Option<Arc<[mysql_async::Column]>> {
    QueryResult::<TextProtocol>::new(conn).columns()
}

fn decode_row(decoders: &[Decoder], row: mysql_async::Row) -> Row {
    row.unwrap()
        .into_iter()
        .zip(decoders)
        .map(|(value, decoder)| decoder.decode(value))
        .collect()
}

struct MySqlCanceller(Arc<Shared>);

impl Canceller for MySqlCanceller {
    fn cancel(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            self.0.cancel_requested.store(true, Ordering::SeqCst);
            self.0.kill().await
        })
    }
}
