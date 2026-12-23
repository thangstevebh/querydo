//! The export of many tables: several connections take the tables in turn, each to an output of its
//! own.

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_util::future::join_all;
use qd_core::{Column, ConnectionConfig, Error, Row};
use qd_sql::TableQuery;
use tokio::sync::watch;
use tokio::task::spawn_blocking;
use tokio::time::{Instant, sleep};

use crate::awake::KeepAwake;
use crate::export::{ExportError, RowSink, Written, is_refusal};
use crate::session::SessionHandle;
use crate::tunnels::Secrets;
use crate::{Engine, SessionOptions};

/// How often a cancel is sent again: one sent just before a statement starts misses it.
const CANCEL_AGAIN: Duration = Duration::from_millis(200);

/// Where the rows of each table go; `qd-export` writes them to files.
pub trait TableOutputs: Send + Sync {
    /// For the table at `index` in the list, called when its turn comes, on a blocking thread.
    /// The bytes and files it makes are counted in `written`.
    fn open(&self, index: usize, written: Arc<Written>) -> io::Result<Box<dyn TableOutput>>;
}

pub trait TableOutput: Send {
    fn sink(&mut self) -> io::Result<Box<dyn RowSink>>;
    /// Every row is written: the output takes its place. Dropped without this, it leaves nothing
    /// behind. Called on a blocking thread.
    fn finish(self: Box<Self>) -> io::Result<()>;
}

/// The connections opened next to the first, for as many tables at once.
#[derive(Debug, Clone, Copy)]
pub struct MoreConnections<'a> {
    pub config: &'a ConnectionConfig,
    /// Those that opened the first connection.
    pub secrets: &'a Secrets,
    pub options: &'a SessionOptions,
    /// With the first. Never more are opened than there are tables.
    pub total: usize,
}

/// The tables of one export, how far each is, and the way to stop it. A clone follows the same
/// export.
#[derive(Clone)]
pub struct TablesExport(Arc<Inner>);

struct Inner {
    tables: Vec<Table>,
    /// The first table no connection has taken.
    next: watch::Sender<usize>,
    ended: watch::Sender<Vec<usize>>,
    stop: watch::Sender<Option<Stop>>,
}

struct Table {
    query: TableQuery,
    written: Arc<Written>,
    rows: Arc<AtomicU64>,
    progress: Mutex<Progress>,
}

struct Progress {
    state: TableState,
    started: Option<Instant>,
    ended: Option<Instant>,
}

#[derive(Debug, Clone)]
pub enum TableState {
    Waiting,
    Writing,
    Done,
    Failed(Arc<ExportError>),
    /// The export stopped before the table was whole; it left no file.
    Stopped,
}

#[derive(Debug, Clone)]
pub struct TableStatus {
    pub state: TableState,
    pub rows: u64,
    /// On the disk: after compression.
    pub bytes: u64,
    pub files: u64,
    /// Since its turn came, up to now or to its end.
    pub elapsed: Duration,
}

#[derive(Debug, Clone)]
enum Stop {
    Cancelled,
    Failed(Arc<ExportError>),
}

#[derive(Debug, Clone)]
pub enum TablesEnd {
    /// Every table had its turn; some may have failed.
    Finished,
    Cancelled,
    /// The connection was lost or the disk refused a write, which the other tables would meet too.
    Failed(Arc<ExportError>),
}

#[derive(Debug, Clone)]
pub struct TablesSummary {
    pub end: TablesEnd,
    pub elapsed: Duration,
    /// Connections that took tables.
    pub connections: usize,
    /// Why there were fewer than asked for.
    pub refused: Option<Error>,
}

impl TablesExport {
    pub fn new(tables: Vec<TableQuery>) -> Self {
        let tables = tables
            .into_iter()
            .map(|query| Table {
                query,
                written: Arc::default(),
                rows: Arc::default(),
                progress: Mutex::new(Progress {
                    state: TableState::Waiting,
                    started: None,
                    ended: None,
                }),
            })
            .collect();
        Self(Arc::new(Inner {
            tables,
            next: watch::Sender::default(),
            ended: watch::Sender::default(),
            stop: watch::Sender::default(),
        }))
    }

    pub fn len(&self) -> usize {
        self.0.tables.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.tables.is_empty()
    }

    /// Of the table at `index` in the list, now.
    pub fn status(&self, index: usize) -> TableStatus {
        let table = &self.0.tables[index];
        let progress = lock(&table.progress);
        let until = progress.ended.unwrap_or_else(Instant::now);
        TableStatus {
            state: progress.state.clone(),
            rows: table.rows.load(Ordering::Relaxed),
            bytes: table.written.bytes(),
            files: table.written.files(),
            elapsed: progress
                .started
                .map_or(Duration::ZERO, |started| until - started),
        }
    }

    /// The tables done or failed, in the order they ended.
    pub fn ended(&self) -> watch::Receiver<Vec<usize>> {
        self.0.ended.subscribe()
    }

    /// Stops the tables being written and starts no other. Tables done keep their files.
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

    /// The next table to write, when there is one.
    fn take(&self) -> Option<usize> {
        let mut taken = None;
        self.0.next.send_if_modified(|next| {
            let some = !self.stopped() && *next < self.len();
            if some {
                taken = Some(*next);
                *next += 1;
            }
            some
        });
        taken
    }

    async fn until_stopped(&self) {
        let _ = self.0.stop.subscribe().wait_for(Option::is_some).await;
    }

    /// Another connection would have nothing to do.
    async fn until_all_taken(&self) {
        let mut next = self.0.next.subscribe();
        let _ = next.wait_for(|next| *next >= self.len()).await;
    }

    fn set(&self, index: usize, state: TableState) {
        let mut progress = lock(&self.0.tables[index].progress);
        match state {
            TableState::Writing => progress.started = Some(Instant::now()),
            _ => progress.ended = progress.started.map(|_| Instant::now()),
        }
        let ended = matches!(state, TableState::Done | TableState::Failed(_));
        progress.state = state;
        drop(progress);
        if ended {
            self.0.ended.send_modify(|ended| ended.push(index));
        }
    }

    /// Takes tables until none is left or the export stops.
    async fn work(&self, session: &SessionHandle, outputs: &Arc<dyn TableOutputs>) {
        while let Some(index) = self.take() {
            self.set(index, TableState::Writing);
            let state = match self.write(index, session, outputs).await {
                Ok(()) => TableState::Done,
                Err(ExportError::Query(Error::Cancelled)) if self.stopped() => TableState::Stopped,
                Err(error) => {
                    let error = Arc::new(error);
                    if reaches_the_others(&error) {
                        self.stop(Stop::Failed(Arc::clone(&error)));
                    }
                    TableState::Failed(error)
                }
            };
            self.set(index, state);
        }
    }

    async fn write(
        &self,
        index: usize,
        session: &SessionHandle,
        outputs: &Arc<dyn TableOutputs>,
    ) -> Result<(), ExportError> {
        let table = &self.0.tables[index];
        let written = Arc::clone(&table.written);
        let outputs = Arc::clone(outputs);
        let (output, sink) = blocking(move || {
            let mut output = outputs.open(index, written)?;
            let sink = output.sink()?;
            Ok((output, sink))
        })
        .await?;
        let sink = Box::new(Counting {
            sink,
            rows: Arc::clone(&table.rows),
        });
        let exporting = session.export_table(&table.query, sink);
        tokio::pin!(exporting);
        let mut exported = tokio::select! {
            exported = &mut exporting => Some(exported),
            () = self.until_stopped() => None,
        };
        while exported.is_none() {
            // Waited for, so it cannot reach a later statement of the session.
            let _ = session.cancel().await;
            exported = tokio::select! {
                exported = &mut exporting => Some(exported),
                () = sleep(CANCEL_AGAIN) => None,
            };
        }
        // A table whose last row came before the cancel did is whole.
        if let Some(exported) = exported {
            exported?;
        }
        Ok(blocking(move || output.finish()).await?)
    }
}

impl Engine {
    /// Exports every table of `export`, each whole or not at all: its output takes its place once
    /// the last row is written. `session` takes tables, and so do the connections of `more`, which
    /// are opened and closed here; without `more` it goes alone, as in an SQLite database in
    /// memory. `session` stays open for the caller to close.
    ///
    /// A table that fails lets the others go on; [`TablesExport::status`] has its error. A lost
    /// connection, a write the disk refuses and [`TablesExport::cancel`] stop them all.
    ///
    /// Each connection holds up to three batches of rows, as one export does.
    pub async fn export_tables(
        &self,
        export: &TablesExport,
        session: &SessionHandle,
        more: Option<MoreConnections<'_>>,
        outputs: Arc<dyn TableOutputs>,
    ) -> TablesSummary {
        let started = Instant::now();
        let _awake = KeepAwake::exporting();
        let refused = Mutex::new(None);
        let connections = AtomicU64::new(1);
        let others = more.map_or(0, |more| more.total.min(export.len()).saturating_sub(1));
        let other = async |more: MoreConnections<'_>| {
            let opened = tokio::select! {
                opened = self.open(more.config, more.secrets, more.options.clone()) => opened,
                () = export.until_all_taken() => return,
                () = export.until_stopped() => return,
            };
            match opened {
                Ok(session) => {
                    connections.fetch_add(1, Ordering::Relaxed);
                    export.work(&session, &outputs).await;
                    let _ = session.close().await;
                }
                Err(error) => {
                    lock(&refused).get_or_insert(error);
                }
            }
        };
        let others = join_all(
            more.into_iter()
                .flat_map(|more| (0..others).map(move |_| more))
                .map(other),
        );
        tokio::join!(export.work(session, &outputs), others);
        let taken = *export.0.next.borrow();
        for index in taken..export.len() {
            export.set(index, TableState::Stopped);
        }
        TablesSummary {
            end: match &*export.0.stop.borrow() {
                None => TablesEnd::Finished,
                Some(Stop::Cancelled) => TablesEnd::Cancelled,
                Some(Stop::Failed(error)) => TablesEnd::Failed(Arc::clone(error)),
            },
            elapsed: started.elapsed(),
            connections: connections.into_inner() as usize,
            refused: refused.into_inner().unwrap_or_else(|e| e.into_inner()),
        }
    }
}

/// Whether the tables not yet written would fail as this one did.
fn reaches_the_others(error: &ExportError) -> bool {
    match error {
        ExportError::Query(error) => matches!(
            error,
            Error::ConnectionLost { .. } | Error::TransactionLost { .. }
        ),
        // A folder in the way of one file is not in the way of the others.
        ExportError::Write(error) => {
            !is_refusal(error) && error.kind() != io::ErrorKind::IsADirectory
        }
    }
}

struct Counting {
    sink: Box<dyn RowSink>,
    rows: Arc<AtomicU64>,
}

impl RowSink for Counting {
    fn begin(&mut self, columns: &[Column]) -> io::Result<()> {
        self.sink.begin(columns)
    }

    fn rows(&mut self, rows: &[Row]) -> io::Result<()> {
        self.sink.rows(rows)?;
        self.rows.fetch_add(rows.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        self.sink.finish()
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    match spawn_blocking(work).await {
        Ok(result) => result,
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(error) => Err(io::Error::other(error)),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
