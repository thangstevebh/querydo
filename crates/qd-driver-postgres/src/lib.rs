//! PostgreSQL driver: the `qd-driver` traits over a patched `tokio-postgres` that reads text-format
//! values through a portal with no transaction block around it. Metadata comes from `pg_catalog`
//! (`introspect`). An import writes by `COPY` (`copy`).

mod config;
mod copy;
mod create;
mod decode;
mod introspect;
mod tls;

use std::collections::VecDeque;
use std::future::poll_fn;
use std::io::Cursor;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Poll, ready};
use std::time::Duration;

use futures_util::SinkExt;
use qd_core::{
    Checked, ConnectErrorKind, ConnectionConfig, DbError, DbKind, Error, Result, Row, ServerInfo,
    TransactionStatus, Value,
};
use qd_driver::{
    BoxFuture, Canceller, Driver, Execution, InsertError, InsertTarget, Introspector, Outcome,
    Session, column_named, read_rows,
};
use secrecy::SecretString;
use tokio::task::JoinHandle;
use tokio_postgres::config::Host;
use tokio_postgres::error::{ErrorPosition, Severity, SqlState};
use tokio_postgres::{AsyncMessage, CancelToken, Client, Connection, Socket, TextPortal};

use crate::copy::{COPY_CHUNK, copy_position, copy_statement, csv_row, csv_values, row_at_line};
use crate::decode::{Decoder, column, rows_affected};
use crate::introspect::PgIntrospector;
use crate::tls::{MakeRustls, RustlsStream};

/// Rows asked for as soon as a statement with columns is sent, so the statement runs on the server
/// when `execute` returns. Matches the engine's first batch for the result grid.
const FIRST_BATCH: i32 = 200;
const CLOSE_WAIT: Duration = Duration::from_secs(5);
const READ_ONLY: &str = "default_transaction_read_only";
/// SQLSTATEs of a name the server does not have: table, column, function or operator, schema, any
/// other object.
const MISSING_NAME: [&str; 5] = ["42P01", "42703", "42883", "3F000", "42704"];

#[derive(Debug, Default, Clone, Copy)]
pub struct PostgresDriver;

impl PostgresDriver {
    pub fn new() -> Self {
        Self
    }
}

impl Driver for PostgresDriver {
    fn kind(&self) -> DbKind {
        DbKind::Postgres
    }

    fn refused_write(&self, error: &DbError) -> bool {
        error.code.as_deref() == Some("25006")
    }

    /// One `COPY`.
    fn import_batch(&self) -> usize {
        10_000
    }

    fn introspector(&self) -> Arc<dyn Introspector> {
        Arc::new(PgIntrospector)
    }

    fn connect<'a>(
        &'a self,
        config: &'a ConnectionConfig,
        secret: Option<&'a SecretString>,
    ) -> BoxFuture<'a, Result<Box<dyn Session>>> {
        Box::pin(async move {
            let postgres = config::to_postgres(config, secret)?;
            let tls = MakeRustls::new(config)?;
            let (client, connection) = connect_any(&postgres, &tls).await?;
            let version = connection
                .parameter("server_version")
                .unwrap_or("unknown")
                .to_owned();
            let closed = Arc::new(OnceLock::new());
            let watch_read_only = Arc::new(AtomicBool::new(false));
            let task = tokio::spawn(drive(connection, closed.clone(), watch_read_only.clone()));
            let cancel_requested = Arc::new(AtomicBool::new(false));
            let canceller = Arc::new(PgCanceller {
                token: client.cancel_token(),
                tls: tls.clone(),
                requested: cancel_requested.clone(),
            });
            let mut session = Box::new(PgSession {
                client,
                server: ServerInfo {
                    product: "PostgreSQL".to_owned(),
                    version,
                    tls: tls.info(),
                },
                canceller,
                cancel_requested,
                lost: None,
                closed,
                task,
            });
            if config.read_only {
                if let Err(reason) = make_read_only(session.as_mut()).await {
                    let _ = session.close().await;
                    return Err(Error::Connect {
                        kind: ConnectErrorKind::Other,
                        message: format!("could not make the session read-only: {reason}"),
                    });
                }
                watch_read_only.store(true, Ordering::SeqCst);
            }
            // Every digit of `real` and `double precision`, whatever the server, database or role
            // set, as pg_dump does. A server that refuses it still reads as it did. The simple
            // protocol takes one round trip where `execute` takes three.
            let _ = session
                .client
                .batch_execute("set extra_float_digits = 3")
                .await;
            Ok(session as Box<dyn Session>)
        })
    }
}

/// Turns the server's read-only mode on and reads it back.
async fn make_read_only(session: &mut PgSession) -> std::result::Result<(), String> {
    let set = format!("set {READ_ONLY} = on");
    read_rows(session, &set)
        .await
        .map_err(|error| error.to_string())?;
    let rows = read_rows(session, &format!("show {READ_ONLY}"))
        .await
        .map_err(|error| error.to_string())?;
    match rows.as_slice() {
        [row] if row.as_slice() == [Value::Text("on".to_owned())] => Ok(()),
        _ => Err(format!("{READ_ONLY} did not read back as on")),
    }
}

/// Runs the connection. NOTICE and NOTIFY messages are dropped unlogged: they may carry data.
///
/// A `client_encoding` other than UTF8 ends the connection while the statement that set it still
/// waits for `ReadyForQuery`, so no later statement reaches a server that would decode its UTF-8
/// text wrongly. Once `watch_read_only` is set, `default_transaction_read_only` reported as
/// anything but `on` ends it the same way, so no write follows (PostgreSQL 14 and later report it).
async fn drive(
    mut connection: Connection<Socket, RustlsStream<Socket>>,
    closed: Arc<OnceLock<String>>,
    watch_read_only: Arc<AtomicBool>,
) {
    let _ = poll_fn(|cx| {
        loop {
            match ready!(connection.poll_message(cx)) {
                Some(Ok(AsyncMessage::ParameterStatus(status)))
                    if status.name() == READ_ONLY
                        && watch_read_only.load(Ordering::SeqCst)
                        && !status.value().eq_ignore_ascii_case("on") =>
                {
                    let _ = closed.set(format!(
                        "{READ_ONLY} was turned off; querydo closed the read-only session"
                    ));
                    return Poll::Ready(Ok(()));
                }
                Some(Ok(AsyncMessage::ParameterStatus(status)))
                    if status.name() == "client_encoding"
                        && !status.value().eq_ignore_ascii_case("UTF8") =>
                {
                    let _ = closed.set(format!(
                        "client_encoding was changed to {}; querydo needs UTF8, \
                         so the session was closed",
                        status.value()
                    ));
                    return Poll::Ready(Ok(()));
                }
                Some(Ok(_)) => {}
                Some(Err(error)) => return Poll::Ready(Err(error)),
                None => return Poll::Ready(Ok(())),
            }
        }
    })
    .await;
}

/// tokio-postgres tries every address of a host name but reports the last error, so a refused
/// `::1` after a TLS or password error on `127.0.0.1` hid what went wrong. Each address is tried
/// here, and the error that says most is kept.
async fn connect_any(
    postgres: &tokio_postgres::Config,
    tls: &MakeRustls,
) -> Result<(Client, Connection<Socket, RustlsStream<Socket>>)> {
    let direct = || async { postgres.connect(tls.clone()).await.map_err(connect_error) };
    let ([Host::Tcp(host)], [port]) = (postgres.get_hosts(), postgres.get_ports()) else {
        return direct().await;
    };
    if host.parse::<IpAddr>().is_ok() {
        return direct().await;
    }
    let Ok(addresses) = tokio::net::lookup_host((host.as_str(), *port)).await else {
        return direct().await;
    };
    let mut kept: Option<Error> = None;
    for address in addresses {
        let mut one = postgres.clone();
        one.hostaddr(address.ip());
        match one.connect(tls.clone()).await {
            Ok(connected) => return Ok(connected),
            Err(error) => {
                let error = connect_error(error);
                if kept.as_ref().is_none_or(|kept| says_more(&error, kept)) {
                    kept = Some(error);
                }
            }
        }
    }
    match kept {
        Some(error) => Err(error),
        None => direct().await,
    }
}

/// An answer from the server (TLS, login, a refusal) over not reaching it.
fn says_more(error: &Error, than: &Error) -> bool {
    let reached = |error: &Error| {
        !matches!(
            error,
            Error::Connect {
                kind: ConnectErrorKind::Network,
                ..
            }
        )
    };
    reached(error) && !reached(than)
}

fn connect_error(error: tokio_postgres::Error) -> Error {
    if let Some(tls) = qd_driver::tls::find_handshake_error(&error) {
        return tls;
    }
    if describe(&error).ends_with("server does not support TLS") {
        return qd_driver::tls::no_tls();
    }
    if let Some(db) = error.as_db_error() {
        let code = db.code();
        let kind = if *code == SqlState::INVALID_PASSWORD
            || *code == SqlState::INVALID_AUTHORIZATION_SPECIFICATION
        {
            ConnectErrorKind::Auth
        } else {
            ConnectErrorKind::Other
        };
        return Error::Connect {
            kind,
            message: format!("{} ({})", db.message(), code.code()),
        };
    }
    let message = describe(&error);
    // A failed client-side auth step, or the server asked for a password and none was given.
    let kind =
        if message.starts_with("authentication error") || message.ends_with("password missing") {
            ConnectErrorKind::Auth
        } else {
            ConnectErrorKind::Network
        };
    Error::Connect { kind, message }
}

/// The library's message leaves out the cause ("invalid configuration"); add it.
fn describe(error: &tokio_postgres::Error) -> String {
    match std::error::Error::source(error) {
        Some(source) => format!("{error}: {source}"),
        None => error.to_string(),
    }
}

struct PgSession {
    client: Client,
    server: ServerInfo,
    canceller: Arc<PgCanceller>,
    /// Set by the canceller, cleared by `execute`: tells a cancel from a `statement_timeout`,
    /// which report the same SQLSTATE.
    cancel_requested: Arc<AtomicBool>,
    lost: Option<String>,
    /// Why `drive` ended the connection, when it did so on purpose.
    closed: Arc<OnceLock<String>>,
    task: JoinHandle<()>,
}

impl PgSession {
    fn check_alive(&self) -> Result<()> {
        if let Some(message) = self.closed.get().or(self.lost.as_ref()) {
            return Err(Error::ConnectionLost {
                message: message.clone(),
            });
        }
        if self.client.is_closed() {
            return Err(Error::ConnectionLost {
                message: "connection closed".to_owned(),
            });
        }
        Ok(())
    }

    fn convert(&mut self, error: tokio_postgres::Error) -> Error {
        let Some(db) = error.as_db_error() else {
            let message = match self.closed.get() {
                Some(reason) => reason.clone(),
                None => describe(&error),
            };
            self.lost = Some(message.clone());
            return Error::ConnectionLost { message };
        };
        if matches!(
            db.parsed_severity(),
            Some(Severity::Fatal | Severity::Panic)
        ) {
            let message = format!("{} ({})", db.message(), db.code().code());
            self.lost = Some(message.clone());
            return Error::ConnectionLost { message };
        }
        if *db.code() == SqlState::QUERY_CANCELED && self.cancel_requested.load(Ordering::SeqCst) {
            return Error::Cancelled;
        }
        Error::Database(qd_core::DbError {
            code: Some(db.code().code().to_owned()),
            message: db.message().to_owned(),
            detail: db.detail().map(str::to_owned),
            hint: db.hint().map(str::to_owned),
            position: match db.position() {
                Some(ErrorPosition::Original(position)) => Some(*position),
                _ => None,
            },
        })
    }
}

impl Session for PgSession {
    fn server(&self) -> &ServerInfo {
        &self.server
    }

    fn kind(&self) -> DbKind {
        DbKind::Postgres
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        self.canceller.clone()
    }

    fn execute<'a>(&'a mut self, sql: &'a str) -> BoxFuture<'a, Result<Box<dyn Execution + 'a>>> {
        Box::pin(async move {
            self.check_alive()?;
            self.cancel_requested.store(false, Ordering::SeqCst);
            let statement = match self.client.prepare(sql).await {
                Ok(statement) => statement,
                Err(error) => {
                    let error = self.convert(error);
                    // `prepare` returns at the error, before the server's `ReadyForQuery`:
                    // wait for it, so `transaction_status` tells what the error did.
                    if matches!(error, Error::Database(_) | Error::Cancelled) {
                        let _ = self.client.sync().await;
                    }
                    return Err(error);
                }
            };
            if !statement.params().is_empty() {
                return Err(Error::Unsupported(
                    "statements with parameters such as $1; write the values into the statement"
                        .into(),
                ));
            }
            let portal = match self.client.open_text_portal(&statement) {
                Ok(portal) => portal,
                Err(error) => return Err(self.convert(error)),
            };
            let decoders = statement
                .columns()
                .iter()
                .map(|c| {
                    let column = column(c);
                    (Decoder::for_type(c.type_()), column.type_name)
                })
                .collect();
            let columns: Vec<_> = statement.columns().iter().map(column).collect();
            let mut execution = PgExecution {
                session: self,
                portal,
                outcome: Outcome::Rows { columns },
                decoders,
                buffer: VecDeque::new(),
            };
            if statement.columns().is_empty() {
                execution.run_command().await?;
            } else if let Err(error) = execution.portal.start(FIRST_BATCH) {
                return Err(execution.convert(error));
            }
            Ok(Box::new(execution) as Box<dyn Execution + 'a>)
        })
    }

    fn insert_rows<'a>(
        &'a mut self,
        target: &'a InsertTarget,
        rows: &'a [Vec<Option<String>>],
    ) -> BoxFuture<'a, std::result::Result<u64, InsertError>> {
        Box::pin(async move {
            if rows.is_empty() {
                return Ok(0);
            }
            self.check_alive()?;
            self.cancel_requested.store(false, Ordering::SeqCst);
            let copied = copy_in(&self.client, target, rows.len(), |data, row| {
                csv_row(data, &rows[row]);
            })
            .await;
            let error = match copied {
                Ok(inserted) => return Ok(inserted),
                Err(error) => error,
            };
            let place = error
                .as_db_error()
                .and_then(|db| db.where_())
                .map(|where_| copy_position(where_, &target.columns));
            let error = self.convert(error);
            if matches!(error, Error::Database(_) | Error::Cancelled) {
                let _ = self.client.sync().await;
            }
            let (row, column) = match place {
                Some((Some(line), column)) => match row_at_line(rows, line) {
                    Some(row) => (Some(row), column),
                    None => (None, None),
                },
                _ => (None, None),
            };
            let column = match (&error, row, column) {
                (_, _, Some(column)) => Some(column),
                (Error::Database(db), Some(row), None) => {
                    column_named(db, &target.columns, Some(&rows[row]))
                }
                _ => None,
            };
            Err(InsertError { error, row, column })
        })
    }

    fn write_rows<'a>(
        &'a mut self,
        target: &'a InsertTarget,
        _types: &'a [String],
        rows: &'a [Row],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if rows.is_empty() {
                return Ok(());
            }
            self.check_alive()?;
            self.cancel_requested.store(false, Ordering::SeqCst);
            let mut scratch = String::new();
            let copied = copy_in(&self.client, target, rows.len(), |data, row| {
                csv_values(data, &rows[row], &mut scratch);
            })
            .await;
            let Err(error) = copied else {
                return Ok(());
            };
            let error = self.convert(error);
            if matches!(error, Error::Database(_) | Error::Cancelled) {
                let _ = self.client.sync().await;
            }
            Err(error)
        })
    }

    /// Parse and Describe only: no Bind, no Execute. The statement is closed as soon as the
    /// server has read it.
    fn check<'a>(&'a mut self, sql: &'a str) -> BoxFuture<'a, Result<Checked>> {
        Box::pin(async move {
            self.check_alive()?;
            self.cancel_requested.store(false, Ordering::SeqCst);
            let error = match self.client.prepare(sql).await {
                Ok(statement) => {
                    drop(statement);
                    return Ok(Checked::Fine);
                }
                Err(error) => self.convert(error),
            };
            if matches!(error, Error::Database(_) | Error::Cancelled) {
                let _ = self.client.sync().await;
            }
            match error {
                Error::Database(error) => Ok(Checked::Problem {
                    missing_name: MISSING_NAME.contains(&error.code.as_deref().unwrap_or("")),
                    error,
                }),
                other => Err(other),
            }
        })
    }

    fn transaction_status(&self) -> Option<TransactionStatus> {
        match self.client.transaction_status() {
            b'I' => Some(TransactionStatus::Idle),
            b'T' => Some(TransactionStatus::Active),
            b'E' => Some(TransactionStatus::Failed),
            _ => None,
        }
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, Result<()>> {
        let PgSession {
            client, mut task, ..
        } = *self;
        Box::pin(async move {
            // Dropping the last client handle makes the connection send Terminate and stop.
            drop(client);
            if tokio::time::timeout(CLOSE_WAIT, &mut task).await.is_err() {
                task.abort();
            }
            Ok(())
        })
    }
}

/// One `COPY` of `rows` rows, each added to the data by `write`.
async fn copy_in(
    client: &Client,
    target: &InsertTarget,
    rows: usize,
    mut write: impl FnMut(&mut Vec<u8>, usize),
) -> std::result::Result<u64, tokio_postgres::Error> {
    let sink = client
        .copy_in::<_, Cursor<Vec<u8>>>(&copy_statement(target))
        .await?;
    let mut sink = std::pin::pin!(sink);
    let mut data = Vec::new();
    for row in 0..rows {
        write(&mut data, row);
        if data.len() >= COPY_CHUNK {
            sink.feed(Cursor::new(std::mem::take(&mut data))).await?;
        }
    }
    if !data.is_empty() {
        sink.feed(Cursor::new(data)).await?;
    }
    sink.as_mut().finish().await
}

struct PgExecution<'a> {
    session: &'a mut PgSession,
    portal: TextPortal,
    outcome: Outcome,
    /// Per column: how to decode it, and its type name for values kept as text.
    decoders: Vec<(Decoder, String)>,
    buffer: VecDeque<tokio_postgres::Row>,
}

impl PgExecution<'_> {
    async fn run_command(&mut self) -> Result<()> {
        if let Err(error) = self.portal.fetch(0).await {
            return Err(self.convert(error));
        }
        let tag = self.portal.command_tag().map(str::to_owned);
        self.outcome = Outcome::Command {
            rows_affected: tag.as_deref().and_then(rows_affected),
            tag,
        };
        Ok(())
    }

    fn convert(&mut self, error: tokio_postgres::Error) -> Error {
        if self.portal.copy_refused() {
            return Error::Unsupported(
                "COPY ... FROM STDIN and COPY ... TO STDOUT; use COPY with a server file".into(),
            );
        }
        self.session.convert(error)
    }

    fn decode(&self, row: &tokio_postgres::Row) -> Row {
        self.decoders
            .iter()
            .enumerate()
            .map(|(idx, (decoder, type_name))| decoder.decode(row.raw(idx), type_name))
            .collect()
    }
}

impl Execution for PgExecution<'_> {
    fn outcome(&self) -> &Outcome {
        &self.outcome
    }

    fn next_batch(&mut self, max_rows: usize) -> BoxFuture<'_, Result<Vec<Row>>> {
        Box::pin(async move {
            let max_rows = max_rows.max(1);
            if self.buffer.is_empty() && !self.portal.is_finished() {
                let ask = i32::try_from(max_rows).unwrap_or(i32::MAX);
                match self.portal.fetch(ask).await {
                    Ok(rows) => self.buffer.extend(rows),
                    Err(error) => return Err(self.convert(error)),
                }
            }
            let take = max_rows.min(self.buffer.len());
            let rows: Vec<_> = self.buffer.drain(..take).collect();
            Ok(rows.iter().map(|row| self.decode(row)).collect())
        })
    }

    fn next_result(&mut self) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async { Ok(false) })
    }

    fn may_have_more_results(&self) -> bool {
        false
    }

    fn close(&mut self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            self.buffer.clear();
            match self.portal.close().await {
                Ok(()) => Ok(()),
                Err(error) => Err(self.convert(error)),
            }
        })
    }
}

struct PgCanceller {
    token: CancelToken,
    /// The session's own TLS: the cancel request goes over a new connection, like the session's.
    tls: MakeRustls,
    requested: Arc<AtomicBool>,
}

impl Canceller for PgCanceller {
    fn cancel(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            self.requested.store(true, Ordering::SeqCst);
            self.token
                .cancel_query(self.tls.clone())
                .await
                .map_err(|error| Error::Connect {
                    kind: ConnectErrorKind::Network,
                    message: describe(&error),
                })
        })
    }
}
