//! SQL Server driver: the `qd-driver` traits over a patched `tiberius`. The `Client` lives in a
//! task of its own: statements reach it over a channel and results come back in chunks over a
//! bounded one, so a large result is read as the session asks for it. A cancel reaches the task
//! while it reads, and the task sends an Attention on the same connection. Metadata comes from the
//! `sys` catalog views (`introspect`).

mod check;
mod config;
mod create;
mod decode;
mod error;
mod introspect;

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_util::{FutureExt, StreamExt};
use qd_core::{
    Checked, ConnectErrorKind, ConnectionConfig, DbError, DbKind, Error, Result, Row, ServerInfo,
    TlsMode, TransactionStatus,
};
use qd_driver::{BoxFuture, Canceller, Driver, Execution, Introspector, Outcome, Session};
use secrecy::SecretString;
use tiberius::{BatchItem, BatchStream, Client, ColumnData};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use crate::config::Settings;
use crate::decode::Decoder;
use crate::error::{FATAL_CLASS, connect_error};
use crate::introspect::SqlServerIntrospector;

type TdsClient = Client<Compat<TcpStream>>;

const CLOSE_WAIT: Duration = Duration::from_secs(5);
/// Rows the task decodes before it hands them over, unless the server pauses first.
const CHUNK: usize = 256;
/// Chunks waiting for the session; the task reads no further from the server until it takes
/// them.
const QUEUE: usize = 8;

/// `CurCmd` of the `DONE` token: the statement that ended (MS-TDS leaves the codes to the
/// server; these are SQL Server's).
mod command {
    pub const SELECT: u16 = 193;
    pub const SELECT_INTO: u16 = 194;
    pub const INSERT: u16 = 195;
    pub const DELETE: u16 = 196;
    pub const UPDATE: u16 = 197;
    pub const MERGE: u16 = 279;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SqlServerDriver;

impl SqlServerDriver {
    pub fn new() -> Self {
        Self
    }
}

impl Driver for SqlServerDriver {
    fn kind(&self) -> DbKind {
        DbKind::SqlServer
    }

    /// A database set `READ_ONLY`: no session is.
    fn refused_write(&self, error: &DbError) -> bool {
        error.code.as_deref() == Some("3906")
    }

    fn introspector(&self) -> Arc<dyn Introspector> {
        Arc::new(SqlServerIntrospector)
    }

    /// The read-only flag needs nothing here: SQL Server has no read-only mode for a session, and
    /// the engine sends only statements `qd-sql` reads as reads.
    fn connect<'a>(
        &'a self,
        config: &'a ConnectionConfig,
        secret: Option<&'a SecretString>,
    ) -> BoxFuture<'a, Result<Box<dyn Session>>> {
        Box::pin(async move {
            let settings = config::settings(config, secret)?;
            let mut client = open(&settings).await?;
            let server = server_info(&mut client, settings.tls).await?;
            let transaction = status(client.in_transaction());
            let shared = Arc::new(Shared::default());
            let (commands, command_receiver) = mpsc::channel(1);
            let (cancels, cancel_receiver) = mpsc::unbounded_channel();
            tokio::spawn(
                Worker {
                    client,
                    cancelled_up_to: 0,
                }
                .run(command_receiver, cancel_receiver),
            );
            Ok(Box::new(SqlServerSession {
                server,
                commands,
                canceller: Arc::new(SqlServerCanceller {
                    shared: shared.clone(),
                    cancels: cancels.clone(),
                }),
                cancels,
                shared,
                events: None,
                open_run: None,
                lost: None,
                transaction,
            }) as Box<dyn Session>)
        })
    }
}

async fn open(settings: &Settings) -> Result<TdsClient> {
    let timeout = settings.connect_timeout;
    let connect = async {
        let tcp = TcpStream::connect((settings.host.as_str(), settings.port))
            .await
            .map_err(|error| Error::Connect {
                kind: ConnectErrorKind::Network,
                message: error.to_string(),
            })?;
        let _ = tcp.set_nodelay(true);
        Client::connect(settings.config.clone(), tcp.compat_write())
            .await
            .map_err(|error| connect_error(error, &settings.failure))
    };
    match tokio::time::timeout(timeout, connect).await {
        Ok(result) => result,
        Err(_) => Err(Error::Connect {
            kind: ConnectErrorKind::Network,
            message: format!("no answer from the server within {} s", timeout.as_secs()),
        }),
    }
}

/// The version as `SERVERPROPERTY('ProductVersion')` gives it (`16.0.4135.4`), and the TLS of
/// the connection: `None` when it covered only the login.
async fn server_info(client: &mut TdsClient, mode: TlsMode) -> Result<ServerInfo> {
    let failed = |error: tiberius::error::Error| Error::Connect {
        kind: ConnectErrorKind::Other,
        message: error.to_string(),
    };
    let mut version = None;
    {
        let mut stream = client
            .batch("select cast(serverproperty('ProductVersion') as nvarchar(128))")
            .await
            .map_err(failed)?;
        while let Some(item) = stream.next().await {
            match item.map_err(failed)? {
                BatchItem::Row(row) => {
                    if let Some(ColumnData::String(Some(text))) = row.into_iter().next() {
                        version = Some(text.into_owned());
                    }
                }
                BatchItem::Error(error) => {
                    return Err(Error::Connect {
                        kind: ConnectErrorKind::Other,
                        message: error::server_text(&error),
                    });
                }
                _ => {}
            }
        }
    }
    let tls = client.tls_session().map(|session| {
        qd_driver::tls::info_of(session.protocol_version, session.cipher_suite, mode)
    });
    Ok(ServerInfo {
        product: "SQL Server".to_owned(),
        version: version.unwrap_or_default(),
        tls,
    })
}

fn status(in_transaction: bool) -> TransactionStatus {
    if in_transaction {
        TransactionStatus::Active
    } else {
        TransactionStatus::Idle
    }
}

/// What the session and its canceller share.
#[derive(Default)]
struct Shared {
    /// The last statement the session sent; a cancel names it.
    run: AtomicU64,
}

enum Command {
    Run {
        id: u64,
        sql: String,
        events: mpsc::Sender<Event>,
    },
    Close {
        done: oneshot::Sender<()>,
    },
}

/// Stops statement `id`, or the next one if the task has not started it yet; `done` answers once
/// the server has stopped it.
struct Cancel {
    id: u64,
    done: oneshot::Sender<()>,
}

/// What the task sends for a statement, in the server's order.
#[derive(Debug)]
enum Event {
    Columns(Vec<qd_core::Column>),
    Rows(Vec<Row>),
    Command {
        tag: Option<String>,
        rows: u64,
    },
    Error(Error),
    /// A cancel stopped the statement.
    Cancelled,
    /// The last event of a statement.
    End(End),
}

#[derive(Debug)]
struct End {
    transaction: TransactionStatus,
    /// The connection went with the statement.
    lost: Option<String>,
}

/// How reading a statement's answer stopped.
enum Stop {
    Done,
    Cancel(Option<oneshot::Sender<()>>),
    Failed(String),
}

struct Worker {
    client: TdsClient,
    /// The last statement a cancel named.
    cancelled_up_to: u64,
}

impl Worker {
    async fn run(
        mut self,
        mut commands: mpsc::Receiver<Command>,
        mut cancels: mpsc::UnboundedReceiver<Cancel>,
    ) {
        loop {
            let command = tokio::select! {
                command = commands.recv() => command,
                Some(cancel) = cancels.recv() => {
                    self.note(cancel);
                    continue;
                }
            };
            match command {
                Some(Command::Run { id, sql, events }) => {
                    if !self.statement(id, &sql, &events, &mut cancels).await {
                        return;
                    }
                }
                Some(Command::Close { done }) => {
                    let _ = tokio::time::timeout(CLOSE_WAIT, self.client.close()).await;
                    let _ = done.send(());
                    return;
                }
                None => {
                    let _ = tokio::time::timeout(CLOSE_WAIT, self.client.close()).await;
                    return;
                }
            }
        }
    }

    /// A cancel for no statement running: it may name one not started yet.
    fn note(&mut self, cancel: Cancel) {
        self.cancelled_up_to = self.cancelled_up_to.max(cancel.id);
        let _ = cancel.done.send(());
    }

    /// Runs one statement and sends its events. False when the connection is gone.
    async fn statement(
        &mut self,
        id: u64,
        sql: &str,
        events: &mpsc::Sender<Event>,
        cancels: &mut mpsc::UnboundedReceiver<Cancel>,
    ) -> bool {
        if self.cancelled_up_to >= id {
            let _ = events.send(Event::Cancelled).await;
            let _ = events.send(self.end(None)).await;
            return true;
        }
        let mut fatal = None;
        let stop = match self.client.batch(sql).await {
            Ok(stream) => read(id, stream, events, cancels, &mut fatal).await,
            Err(error) => Stop::Failed(error.to_string()),
        };
        let lost = match stop {
            Stop::Done => fatal,
            Stop::Cancel(done) => {
                self.cancelled_up_to = self.cancelled_up_to.max(id);
                let stopped = self.client.cancel_query().await;
                if let Some(done) = done {
                    let _ = done.send(());
                }
                match stopped {
                    Ok(()) => {
                        let _ = events.send(Event::Cancelled).await;
                        fatal
                    }
                    Err(error) => Some(error.to_string()),
                }
            }
            Stop::Failed(message) => Some(message),
        };
        let gone = lost.is_some();
        let _ = events.send(self.end(lost)).await;
        !gone
    }

    fn end(&self, lost: Option<String>) -> Event {
        Event::End(End {
            transaction: status(self.client.in_transaction()),
            lost,
        })
    }
}

/// Reads the answer to the end or until a cancel, and sends it on. A cancel can come at any
/// point, also part-way through a row: the patched `tiberius` reads that row again from its
/// start when it looks for the server's acknowledgement.
async fn read(
    id: u64,
    mut stream: BatchStream<'_>,
    events: &mpsc::Sender<Event>,
    cancels: &mut mpsc::UnboundedReceiver<Cancel>,
    fatal: &mut Option<String>,
) -> Stop {
    let mut decoders: Vec<Decoder> = Vec::new();
    let mut chunk: Vec<Row> = Vec::new();
    let mut in_rows = false;
    loop {
        let item = match stream.next().now_or_never() {
            Some(item) => item,
            None => {
                // The server is not ready: what is read so far goes first.
                if !chunk.is_empty()
                    && let Err(stop) =
                        send(id, Event::Rows(std::mem::take(&mut chunk)), events, cancels).await
                {
                    return stop;
                }
                tokio::select! {
                    biased;
                    Some(cancel) = cancels.recv() => {
                        if cancel.id >= id {
                            return Stop::Cancel(Some(cancel.done));
                        }
                        let _ = cancel.done.send(());
                        continue;
                    }
                    () = events.closed() => return Stop::Cancel(None),
                    item = stream.next() => item,
                }
            }
        };
        let event = match item {
            None => {
                if !chunk.is_empty()
                    && let Err(stop) = send(id, Event::Rows(chunk), events, cancels).await
                {
                    return stop;
                }
                return Stop::Done;
            }
            Some(Err(error)) => return Stop::Failed(error.to_string()),
            Some(Ok(BatchItem::Row(row))) => {
                chunk.push(decode::row(&decoders, row));
                if chunk.len() < CHUNK {
                    continue;
                }
                Event::Rows(std::mem::take(&mut chunk))
            }
            Some(Ok(BatchItem::Columns(meta))) => {
                let (columns, found) = meta.columns.iter().map(decode::column).unzip();
                decoders = found;
                in_rows = true;
                Event::Columns(columns)
            }
            Some(Ok(BatchItem::Done(done))) => {
                if in_rows {
                    in_rows = false;
                    if chunk.is_empty() {
                        continue;
                    }
                    Event::Rows(std::mem::take(&mut chunk))
                } else {
                    // Counts inside a procedure or a trigger come before the statement's own, which
                    // is the one the user asked for (an edit checks it).
                    match done.rows {
                        Some(rows)
                            if !done.in_procedure
                                && !done.error
                                && done.command != command::SELECT =>
                        {
                            Event::Command {
                                tag: tag(done.command, rows),
                                rows,
                            }
                        }
                        _ => continue,
                    }
                }
            }
            Some(Ok(BatchItem::Error(error))) => {
                if error.class() >= FATAL_CLASS && fatal.is_none() {
                    *fatal = Some(error::server_text(&error));
                }
                if !chunk.is_empty()
                    && let Err(stop) =
                        send(id, Event::Rows(std::mem::take(&mut chunk)), events, cancels).await
                {
                    return stop;
                }
                Event::Error(error::database(&error))
            }
        };
        if let Err(stop) = send(id, event, events, cancels).await {
            return stop;
        }
    }
}

/// Waits for room in the queue, or for a cancel.
async fn send(
    id: u64,
    event: Event,
    events: &mpsc::Sender<Event>,
    cancels: &mut mpsc::UnboundedReceiver<Cancel>,
) -> std::result::Result<(), Stop> {
    loop {
        tokio::select! {
            biased;
            Some(cancel) = cancels.recv() => {
                if cancel.id >= id {
                    return Err(Stop::Cancel(Some(cancel.done)));
                }
                let _ = cancel.done.send(());
            }
            permit = events.reserve() => {
                return match permit {
                    Ok(permit) => {
                        permit.send(event);
                        Ok(())
                    }
                    // The session stopped reading: stop the statement.
                    Err(_) => Err(Stop::Cancel(None)),
                };
            }
        }
    }
}

/// `INSERT 3`, as PostgreSQL tags it; the server sends a code and a count.
fn tag(code: u16, rows: u64) -> Option<String> {
    let verb = match code {
        command::INSERT => "INSERT",
        command::DELETE => "DELETE",
        command::UPDATE => "UPDATE",
        command::MERGE => "MERGE",
        command::SELECT_INTO => "SELECT",
        _ => return None,
    };
    Some(format!("{verb} {rows}"))
}

/// A lone `SELECT` returns one result set. T-SQL runs statements one after the other without a
/// `;` between them, and a procedure or a block may return any number.
fn returns_one_set(sql: &str) -> bool {
    qd_sql::statement_count(sql, DbKind::SqlServer) == 1
        && qd_sql::classify(sql, DbKind::SqlServer).verb == "SELECT"
}

struct SqlServerSession {
    server: ServerInfo,
    commands: mpsc::Sender<Command>,
    cancels: mpsc::UnboundedSender<Cancel>,
    shared: Arc<Shared>,
    canceller: Arc<SqlServerCanceller>,
    /// Of the last statement.
    events: Option<mpsc::Receiver<Event>>,
    /// The statement whose `End` has not been read: its `Execution` was dropped before it was
    /// read or closed, and the next call stops it and reads it away.
    open_run: Option<u64>,
    lost: Option<String>,
    /// After the last statement.
    transaction: TransactionStatus,
}

impl SqlServerSession {
    fn check_alive(&self) -> Result<()> {
        match &self.lost {
            Some(message) => Err(Error::ConnectionLost {
                message: message.clone(),
            }),
            None => Ok(()),
        }
    }

    fn lose(&mut self, message: String) -> Error {
        self.lost = Some(message.clone());
        self.open_run = None;
        self.events = None;
        Error::ConnectionLost { message }
    }

    async fn recv(&mut self) -> Result<Event> {
        let received = match self.events.as_mut() {
            Some(events) => events.recv().await,
            None => None,
        };
        match received {
            Some(Event::End(end)) => {
                self.finish(end)?;
                Ok(Event::End(End {
                    transaction: self.transaction,
                    lost: None,
                }))
            }
            Some(event) => Ok(event),
            None => Err(self.lose("connection closed".to_owned())),
        }
    }

    /// The next event if the task has sent it already.
    fn try_recv(&mut self) -> Option<Event> {
        self.events.as_mut()?.try_recv().ok()
    }

    fn finish(&mut self, end: End) -> Result<()> {
        self.transaction = end.transaction;
        self.open_run = None;
        self.events = None;
        match end.lost {
            Some(message) => Err(self.lose(message)),
            None => Ok(()),
        }
    }

    /// Reads every event left of the statement, its errors too.
    async fn drain(&mut self) -> Result<()> {
        while self.open_run.is_some() {
            self.recv().await?;
        }
        Ok(())
    }

    /// Stops the statement, then reads what is left of it.
    async fn discard(&mut self) -> Result<()> {
        if let Some(id) = self.open_run {
            let (done, _) = oneshot::channel();
            let _ = self.cancels.send(Cancel { id, done });
        }
        self.drain().await
    }
}

impl Session for SqlServerSession {
    fn server(&self) -> &ServerInfo {
        &self.server
    }

    fn kind(&self) -> DbKind {
        DbKind::SqlServer
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        self.canceller.clone()
    }

    fn transaction_status(&self) -> Option<TransactionStatus> {
        Some(self.transaction)
    }

    fn execute<'a>(&'a mut self, sql: &'a str) -> BoxFuture<'a, Result<Box<dyn Execution + 'a>>> {
        Box::pin(async move {
            self.check_alive()?;
            self.discard().await?;
            let id = self.shared.run.fetch_add(1, Ordering::SeqCst) + 1;
            let (events, receiver) = mpsc::channel(QUEUE);
            let command = Command::Run {
                id,
                sql: sql.to_owned(),
                events,
            };
            if self.commands.send(command).await.is_err() {
                return Err(self.lose("connection closed".to_owned()));
            }
            self.events = Some(receiver);
            self.open_run = Some(id);
            let mut execution = SqlServerExecution {
                session: self,
                outcome: Outcome::Command {
                    tag: None,
                    rows_affected: None,
                },
                state: State::Finished,
                rows: VecDeque::new(),
                next: None,
                pending_error: None,
                one_set: returns_one_set(sql),
            };
            execution.start().await?;
            Ok(Box::new(execution) as Box<dyn Execution + 'a>)
        })
    }

    /// Describes the statement's first result: the server compiles the batch, runs nothing.
    fn check<'a>(&'a mut self, sql: &'a str) -> BoxFuture<'a, Result<Checked>> {
        Box::pin(check::check(self, sql))
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, Result<()>> {
        let mut session = *self;
        Box::pin(async move {
            if session.lost.is_none() {
                let _ = tokio::time::timeout(CLOSE_WAIT, session.discard()).await;
            }
            let (done, closed) = oneshot::channel();
            if session.commands.send(Command::Close { done }).await.is_ok() {
                let _ = tokio::time::timeout(CLOSE_WAIT, closed).await;
            }
            Ok(())
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Rows of the current result set may follow.
    Reading,
    /// The current result set is read; `next` holds what follows when it is known.
    SetEnded,
    /// The statement is over.
    Finished,
}

struct SqlServerExecution<'a> {
    session: &'a mut SqlServerSession,
    outcome: Outcome,
    state: State,
    /// Rows received beyond the last batch.
    rows: VecDeque<Row>,
    /// The event after the current result set, once read.
    next: Option<Event>,
    /// An error that came after rows already returned; the next call returns it.
    pending_error: Option<Error>,
    one_set: bool,
}

impl SqlServerExecution<'_> {
    /// Reads up to the first result.
    async fn start(&mut self) -> Result<()> {
        let event = self.session.recv().await?;
        match self.begin(event).await? {
            true => Ok(()),
            false => {
                self.outcome = Outcome::Command {
                    tag: None,
                    rows_affected: None,
                };
                Ok(())
            }
        }
    }

    /// Makes `event` the current result; false when the statement has no more.
    async fn begin(&mut self, event: Event) -> Result<bool> {
        self.rows.clear();
        match event {
            Event::Columns(columns) => {
                self.outcome = Outcome::Rows { columns };
                self.state = State::Reading;
                Ok(true)
            }
            Event::Command { tag, rows } => {
                self.outcome = Outcome::Command {
                    tag,
                    rows_affected: Some(rows),
                };
                self.state = State::SetEnded;
                self.peek();
                Ok(true)
            }
            Event::Rows(_) => Err(self.session.lose("rows before their columns".to_owned())),
            Event::Error(error) => Err(self.fail(error).await),
            Event::Cancelled => Err(self.fail(Error::Cancelled).await),
            Event::End(_) => {
                self.state = State::Finished;
                Ok(false)
            }
        }
    }

    /// After a result: what follows, if the task has sent it already.
    fn peek(&mut self) {
        if let Some(event) = self.session.try_recv() {
            if let Event::End(end) = event {
                self.state = State::Finished;
                if let Err(error) = self.session.finish(end) {
                    self.pending_error = Some(error);
                }
            } else {
                self.next = Some(event);
            }
        }
    }

    /// The statement failed: reads the rest of it, which SQL Server goes on running, and returns
    /// the error unless the connection went meanwhile.
    async fn fail(&mut self, error: Error) -> Error {
        self.state = State::Finished;
        self.next = None;
        self.rows.clear();
        match self.session.drain().await {
            Ok(()) => error,
            Err(lost) => lost,
        }
    }

    async fn next_event(&mut self) -> Result<Event> {
        match self.next.take() {
            Some(event) => Ok(event),
            None => self.session.recv().await,
        }
    }
}

impl Execution for SqlServerExecution<'_> {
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
            let mut batch = Vec::with_capacity(max_rows.min(1_024));
            let mut failure = None;
            loop {
                let take = (max_rows - batch.len()).min(self.rows.len());
                batch.extend(self.rows.drain(..take));
                if batch.len() >= max_rows {
                    break;
                }
                match self.next_event().await {
                    Ok(Event::Rows(rows)) => self.rows.extend(rows),
                    Ok(Event::Error(error)) => {
                        failure = Some(self.fail(error).await);
                        break;
                    }
                    Ok(Event::Cancelled) => {
                        failure = Some(self.fail(Error::Cancelled).await);
                        break;
                    }
                    Ok(Event::End(_)) => {
                        self.state = State::Finished;
                        break;
                    }
                    Ok(event) => {
                        self.next = Some(event);
                        self.state = State::SetEnded;
                        break;
                    }
                    Err(error) => {
                        self.state = State::Finished;
                        failure = Some(error);
                        break;
                    }
                }
            }
            if self.state == State::SetEnded && self.next.is_none() {
                self.peek();
            }
            match failure {
                Some(error) if batch.is_empty() => Err(error),
                Some(error) => {
                    self.pending_error = Some(error);
                    Ok(batch)
                }
                None => Ok(batch),
            }
        })
    }

    fn next_result(&mut self) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move {
            if let Some(error) = self.pending_error.take() {
                return Err(error);
            }
            self.rows.clear();
            while self.state == State::Reading {
                match self.session.recv().await? {
                    Event::Rows(_) => {}
                    Event::End(_) => self.state = State::Finished,
                    event => {
                        self.next = Some(event);
                        self.state = State::SetEnded;
                    }
                }
            }
            if self.state == State::Finished {
                return Ok(false);
            }
            let event = self.next_event().await?;
            self.begin(event).await
        })
    }

    fn may_have_more_results(&self) -> bool {
        match self.state {
            State::Reading => !self.one_set,
            State::SetEnded => true,
            State::Finished => false,
        }
    }

    fn close(&mut self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            self.pending_error = None;
            self.rows.clear();
            let rows_follow = match self.state {
                State::Finished => return Ok(()),
                State::Reading => true,
                State::SetEnded => matches!(self.next, Some(Event::Columns(_))),
            };
            self.state = State::Finished;
            self.next = None;
            if rows_follow {
                self.session.discard().await
            } else {
                self.session.drain().await
            }
        })
    }
}

struct SqlServerCanceller {
    shared: Arc<Shared>,
    cancels: mpsc::UnboundedSender<Cancel>,
}

impl Canceller for SqlServerCanceller {
    fn cancel(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let id = self.shared.run.load(Ordering::SeqCst);
            let (done, stopped) = oneshot::channel();
            if self.cancels.send(Cancel { id, done }).is_ok() {
                let _ = stopped.await;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_name_the_statement() {
        assert_eq!(tag(command::UPDATE, 3).as_deref(), Some("UPDATE 3"));
        assert_eq!(tag(command::SELECT_INTO, 2).as_deref(), Some("SELECT 2"));
        assert_eq!(tag(command::MERGE, 0).as_deref(), Some("MERGE 0"));
        assert_eq!(tag(224, 1), None);
    }

    #[test]
    fn one_set_only_from_a_lone_select() {
        assert!(returns_one_set("select 1"));
        assert!(returns_one_set("with c as (select 1 a) select a from c"));
        assert!(returns_one_set("select a from t union select b from u"));
        assert!(!returns_one_set("select 1 select 2"));
        assert!(!returns_one_set("exec dbo.p"));
        assert!(!returns_one_set("dbo.p"));
        assert!(!returns_one_set("if 1 = 1 select 1"));
        assert!(!returns_one_set("update t set a = 1"));
    }

    #[test]
    fn a_read_only_database_refuses_the_write() {
        let refused = |code: &str| {
            SqlServerDriver::new().refused_write(&DbError {
                code: Some(code.to_owned()),
                message: String::new(),
                detail: None,
                hint: None,
                position: None,
            })
        };
        assert!(refused("3906"));
        assert!(!refused("229"), "no permission");
        assert!(!refused("39060"));
    }
}
