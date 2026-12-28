//! SQLite driver: the `qd-driver` traits over `rusqlite`. Each session runs its connection on a
//! thread of its own and takes commands over a channel; a cancel comes from outside that thread.

mod error;
mod introspect;
mod kind;
mod open;
mod schema_sql;
mod worker;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use qd_core::{
    Checked, ConnectErrorKind, ConnectionConfig, DbError, DbKind, Error, Result, Row, ServerInfo,
    TransactionStatus,
};
use qd_driver::{BoxFuture, Canceller, Driver, Execution, Introspector, Outcome, Session};
use rusqlite::InterruptHandle;
use secrecy::SecretString;
use tokio::sync::oneshot;

use crate::introspect::SqliteIntrospector;
use crate::open::Settings;
use crate::worker::{Command, Started};

const CLOSE_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Default, Clone, Copy)]
pub struct SqliteDriver;

impl SqliteDriver {
    pub fn new() -> Self {
        Self
    }
}

impl Driver for SqliteDriver {
    fn kind(&self) -> DbKind {
        DbKind::Sqlite
    }

    /// `SQLITE_READONLY` and its extended codes.
    fn refused_write(&self, error: &DbError) -> bool {
        let code = error.code.as_deref().and_then(|code| code.parse().ok());
        code.is_some_and(|code: i32| code & 0xff == 8)
    }

    fn introspector(&self) -> Arc<dyn Introspector> {
        Arc::new(SqliteIntrospector)
    }

    /// SQLite has no password; `secret` is ignored, since `QD_PASSWORD` may be set for another
    /// database.
    fn connect<'a>(
        &'a self,
        config: &'a ConnectionConfig,
        _secret: Option<&'a SecretString>,
    ) -> BoxFuture<'a, Result<Box<dyn Session>>> {
        Box::pin(async move {
            let settings = Settings::from_config(config)?;
            let (commands, inbox) = mpsc::channel();
            let (ready, opened) = oneshot::channel();
            let (done, closed) = oneshot::channel();
            let in_transaction = Arc::new(AtomicBool::new(false));
            let flag = in_transaction.clone();
            let cancel_requested = Arc::new(AtomicBool::new(false));
            let requested = cancel_requested.clone();
            std::thread::Builder::new()
                .name("qd-sqlite".to_owned())
                .spawn(move || worker::run(settings, inbox, ready, done, flag, requested))
                .map_err(|error| Error::Connect {
                    kind: ConnectErrorKind::Other,
                    message: format!("cannot start the SQLite thread: {error}"),
                })?;
            let opened = opened.await.map_err(|_| Error::Connect {
                kind: ConnectErrorKind::Other,
                message: "the SQLite thread stopped while opening the file".to_owned(),
            })??;
            Ok(Box::new(SqliteSession {
                commands,
                server: ServerInfo {
                    product: "SQLite".to_owned(),
                    version: opened.version,
                    tls: None,
                },
                canceller: Arc::new(SqliteCanceller {
                    interrupt: opened.interrupt,
                    requested: cancel_requested,
                }),
                closed,
                in_transaction,
            }) as Box<dyn Session>)
        })
    }
}

struct SqliteSession {
    commands: mpsc::Sender<Command>,
    server: ServerInfo,
    canceller: Arc<SqliteCanceller>,
    /// Resolves once the thread has dropped the connection.
    closed: oneshot::Receiver<()>,
    /// Set by the thread before each answer: not `is_autocommit()`.
    in_transaction: Arc<AtomicBool>,
}

impl SqliteSession {
    fn send(&self, command: Command) -> Result<()> {
        self.commands.send(command).map_err(|_| lost())
    }
}

fn lost() -> Error {
    Error::ConnectionLost {
        message: "the SQLite session thread has stopped".to_owned(),
    }
}

impl Session for SqliteSession {
    fn server(&self) -> &ServerInfo {
        &self.server
    }

    fn kind(&self) -> DbKind {
        DbKind::Sqlite
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        self.canceller.clone()
    }

    /// SQLite keeps a transaction usable after a failed statement, so it is never `Failed`; an
    /// error that rolls back on its own (`SQLITE_FULL`, `ON CONFLICT ROLLBACK`) shows as `Idle`.
    fn transaction_status(&self) -> Option<TransactionStatus> {
        Some(if self.in_transaction.load(Ordering::Acquire) {
            TransactionStatus::Active
        } else {
            TransactionStatus::Idle
        })
    }

    fn execute<'a>(&'a mut self, sql: &'a str) -> BoxFuture<'a, Result<Box<dyn Execution + 'a>>> {
        Box::pin(async move {
            self.canceller.requested.store(false, Ordering::SeqCst);
            let (reply, answer) = oneshot::channel();
            self.send(Command::Execute {
                sql: sql.to_owned(),
                reply,
            })?;
            let (outcome, open) = match answer.await.map_err(|_| lost())?? {
                Started::Command { tag, rows_affected } => {
                    (Outcome::Command { tag, rows_affected }, false)
                }
                Started::Rows(columns) => (Outcome::Rows { columns }, true),
            };
            Ok(Box::new(SqliteExecution {
                session: self,
                outcome,
                open,
            }) as Box<dyn Execution + 'a>)
        })
    }

    fn check<'a>(&'a mut self, sql: &'a str) -> BoxFuture<'a, Result<Checked>> {
        Box::pin(async move {
            self.canceller.requested.store(false, Ordering::SeqCst);
            let (reply, answer) = oneshot::channel();
            self.send(Command::Check {
                sql: sql.to_owned(),
                reply,
            })?;
            answer.await.map_err(|_| lost())?
        })
    }

    /// Interrupts whatever still runs, as PostgreSQL ends the statement of a closed connection.
    /// An idle connection ignores the interrupt.
    fn close(self: Box<Self>) -> BoxFuture<'static, Result<()>> {
        let SqliteSession {
            commands,
            canceller,
            closed,
            ..
        } = *self;
        Box::pin(async move {
            canceller.request();
            drop(commands);
            let _ = tokio::time::timeout(CLOSE_WAIT, closed).await;
            Ok(())
        })
    }
}

struct SqliteExecution<'a> {
    session: &'a mut SqliteSession,
    outcome: Outcome,
    /// The thread still holds this result's rows.
    open: bool,
}

impl Execution for SqliteExecution<'_> {
    fn outcome(&self) -> &Outcome {
        &self.outcome
    }

    fn next_batch(&mut self, max_rows: usize) -> BoxFuture<'_, Result<Vec<Row>>> {
        Box::pin(async move {
            if !self.open {
                return Ok(Vec::new());
            }
            let (reply, answer) = oneshot::channel();
            self.session.send(Command::Batch { max_rows, reply })?;
            answer.await.map_err(|_| lost())?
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
            if !self.open {
                return Ok(());
            }
            self.open = false;
            let (reply, answer) = oneshot::channel();
            self.session
                .send(Command::CloseResult { reply: Some(reply) })?;
            answer.await.map_err(|_| lost())
        })
    }
}

impl Drop for SqliteExecution<'_> {
    fn drop(&mut self) {
        if self.open {
            let _ = self.session.send(Command::CloseResult { reply: None });
        }
    }
}

struct SqliteCanceller {
    interrupt: InterruptHandle,
    /// Set by a cancel, cleared by the next statement. SQLite forgets an interrupt when a statement
    /// takes its first step, and the thread gets there a moment after the statement was sent; the
    /// running statement looks here too.
    requested: Arc<AtomicBool>,
}

impl SqliteCanceller {
    fn request(&self) {
        self.requested.store(true, Ordering::SeqCst);
        self.interrupt.interrupt();
    }
}

impl Canceller for SqliteCanceller {
    /// SQLite stops the running step at once; with nothing running, it does nothing, so a cancel
    /// never reaches the next statement.
    fn cancel(&self) -> BoxFuture<'_, Result<()>> {
        self.request();
        Box::pin(async { Ok(()) })
    }
}
