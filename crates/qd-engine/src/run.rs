use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qd_core::{Error, Result};
use qd_driver::Outcome;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use crate::actor::{Command, Target};
use crate::buffer::ResultBuffer;
use crate::export::{ExportError, ExportSummary, RowSink};

/// Something the user should know about a finished statement. Each shell words it its own way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Warning {
    /// The statement returned more than one result set; only the first was written. Only
    /// [`SessionHandle::export`](crate::SessionHandle::export) reports it: the other paths go on to
    /// the next set.
    MoreResultSets,
    /// [`Run::export_loaded`] of a result not read to the end: only the loaded rows were written.
    NotReadToEnd,
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MoreResultSets => {
                "the statement returned more than one result set; only the first was written"
            }
            Self::NotReadToEnd => {
                "the result was not read to the end; only the loaded rows were written"
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum RunState {
    /// Waiting for the statement before it, or for a cancel request to finish.
    Queued,
    /// Sent; no rows yet.
    Running,
    /// Rows loaded, the result still open, more rows may follow.
    Reading,
    /// A cancel request went to the server; waiting for it to stop.
    Cancelling,
    /// Read to the end, or a statement without rows (see [`RunStatus::outcome`]).
    Done,
    /// Rows that arrived after the cancel were dropped.
    Cancelled,
    Failed(Error),
    /// Stopped reading at a memory cap; the result is closed.
    CapReached(MemoryCap),
    /// Closed with rows left unread; the loaded rows stay readable.
    Closed(CloseReason),
}

impl RunState {
    pub fn is_final(&self) -> bool {
        !matches!(
            self,
            Self::Queued | Self::Running | Self::Reading | Self::Cancelling
        )
    }
}

/// Which cap stopped a read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryCap {
    /// [`Settings::memory_cap`](crate::Settings::memory_cap): the results of this session.
    Session,
    /// [`Settings::app_memory_cap`](crate::Settings::app_memory_cap): the results of every
    /// session of the engine.
    App,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    /// No scrolling for the session's idle limit.
    IdleTimeout,
    /// The session got another statement.
    NextStatement,
    /// [`Run::next_set`] moved on from this result set.
    NextResultSet,
    /// [`Run::close`], a cancel while no read was waiting, or the session closing.
    ByUser,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunStatus {
    pub state: RunState,
    /// Columns, or the tag and count of a statement without rows.
    pub outcome: Option<Outcome>,
    /// Rows in the buffer.
    pub loaded: usize,
    /// Since the statement was sent, or for a later result set since [`Run::next_set`] asked for
    /// it, less the time the open set waited for the grid to want more rows; frozen once final.
    pub elapsed: Duration,
    pub warnings: Vec<Warning>,
    /// Another result set of the statement may follow (MySQL `CALL`): [`Run::next_set`] gives
    /// it. Known once [`RunStatus::outcome`] is; false for PostgreSQL and SQLite. While a set
    /// read to the end waits for [`Run::next_set`], the state is already [`RunState::Done`].
    pub more_sets: bool,
}

/// One result set of a statement on a session: the first, or a later one from
/// [`Run::next_set`]. Clones share the run.
#[derive(Clone)]
pub struct Run {
    shared: Arc<RunShared>,
    status: watch::Receiver<RunStatus>,
    /// Weak, so a result kept on screen does not keep its session open.
    commands: mpsc::WeakUnboundedSender<Command>,
}

impl Run {
    pub(crate) fn new(
        shared: Arc<RunShared>,
        commands: mpsc::WeakUnboundedSender<Command>,
    ) -> Self {
        let status = shared.status.subscribe();
        Self {
            shared,
            status,
            commands,
        }
    }

    /// 1 for the first result set of the statement, 2 for the next, and so on.
    pub fn set_number(&self) -> usize {
        self.shared.set_number
    }

    pub fn buffer(&self) -> &Arc<ResultBuffer> {
        &self.shared.buffer
    }

    pub fn status(&self) -> watch::Receiver<RunStatus> {
        self.shared.status.subscribe()
    }

    /// The engine reads it in a read-only transaction of its own, as
    /// [`SessionHandle::table_data`](crate::SessionHandle::table_data) does where the server has
    /// one, until the state is final. Known once the state is past [`RunState::Queued`].
    pub fn is_guarded(&self) -> bool {
        self.shared.guarded.load(Ordering::SeqCst)
    }

    /// The grid shows rows up to `to`: read more if they are not loaded. Calls made while a
    /// read is under way only raise its target. Every call restarts the idle limit.
    pub fn want_rows(&self, to: usize) {
        self.shared
            .demand
            .send_modify(|demand| demand.to = demand.to.max(to));
    }

    /// Reads to the end, or to the memory cap.
    pub fn load_all(&self) {
        self.shared.demand.send_modify(|demand| demand.all = true);
    }

    /// Closes the result, keeping the loaded rows. A statement still running finishes first;
    /// one still queued is never sent.
    pub async fn close(&self) -> Result<()> {
        self.shared.demand.send_modify(|demand| demand.close = true);
        let mut status = self.shared.status.subscribe();
        let _ = status.wait_for(|status| status.state.is_final()).await;
        Ok(())
    }

    /// Waits for the final status.
    pub async fn finished(&mut self) -> RunStatus {
        let _ = self.status.wait_for(|status| status.state.is_final()).await;
        self.status.borrow().clone()
    }

    /// The next result set of the same statement, or `None` when there is none. Rows left in this
    /// set are read away first; it becomes [`Closed(NextResultSet)`](CloseReason::NextResultSet)
    /// and keeps the rows loaded. Without [`RunStatus::more_sets`] it returns `None` at once and
    /// leaves this set alone. Waits for the statement to start when it has not yet.
    pub async fn next_set(&self) -> Option<Run> {
        if !self.may_have_next_set().await {
            return None;
        }
        let (reply, answer) = oneshot::channel();
        self.send_next(Target::Buffer(reply)).ok()?;
        let next = answer.await.ok()??;
        Some(Run::new(next, self.commands.clone()))
    }

    /// Like [`Run::next_set`], with the rows going to `sink` as in
    /// [`SessionHandle::export`](crate::SessionHandle::export). `Err` gives the sink back
    /// when there is no next set.
    pub(crate) async fn next_export(
        &self,
        sink: Box<dyn RowSink>,
    ) -> Result<(Run, Result<ExportSummary, ExportError>), Box<dyn RowSink>> {
        if !self.may_have_next_set().await {
            return Err(sink);
        }
        let (reply, answer) = oneshot::channel();
        if let Err(target) = self.send_next(Target::Sink(sink, reply)) {
            return match target {
                Target::Sink(sink, _) => Err(sink),
                Target::Buffer(_) => unreachable!("sent a sink"),
            };
        }
        match answer.await {
            Ok(Ok((next, result))) => Ok((Run::new(next, self.commands.clone()), result)),
            Ok(Err(sink)) => Err(sink),
            Err(_) => unreachable!("the actor answers every request for a next set"),
        }
    }

    /// Writes the rows loaded in this result set to `sink`, on a blocking thread; nothing is sent
    /// to the server. A result not read to the end, still reading or closed early, writes the rows
    /// it has and reports [`Warning::NotReadToEnd`]. Waits for the statement's columns when they
    /// have not arrived.
    pub async fn export_loaded(
        &self,
        mut sink: Box<dyn RowSink>,
    ) -> Result<ExportSummary, ExportError> {
        let started = Instant::now();
        let mut status = self.shared.status.subscribe();
        let status = status
            .wait_for(|status| status.outcome.is_some() || status.state.is_final())
            .await
            .map(|status| status.clone())
            .unwrap_or_else(|_| self.shared.status.borrow().clone());
        let outcome = match (status.outcome, status.state.clone()) {
            (Some(outcome), _) => outcome,
            (None, RunState::Failed(error)) => return Err(error.into()),
            (None, _) => return Err(Error::Cancelled.into()),
        };
        let mut warnings = Vec::new();
        let Outcome::Rows { columns } = &outcome else {
            return Ok(ExportSummary {
                outcome,
                rows: 0,
                elapsed: started.elapsed(),
                warnings,
            });
        };
        if status.state != RunState::Done {
            warnings.push(Warning::NotReadToEnd);
        }
        let buffer = Arc::clone(&self.shared.buffer);
        let columns = columns.clone();
        let written = tokio::task::spawn_blocking(move || -> std::io::Result<u64> {
            let loaded = buffer.len();
            sink.begin(&columns)?;
            // The cells of documents are read here, and all of them at once could take gigabytes.
            for start in (0..loaded).step_by(WRITTEN_AT_ONCE) {
                let rows = buffer.rows(start..loaded.min(start + WRITTEN_AT_ONCE));
                for chunk in rows.chunks() {
                    sink.rows(chunk)?;
                }
            }
            sink.finish()?;
            Ok(loaded as u64)
        })
        .await;
        let rows = match written {
            Ok(written) => written?,
            Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
            Err(error) => return Err(std::io::Error::other(error).into()),
        };
        Ok(ExportSummary {
            outcome,
            rows,
            elapsed: started.elapsed(),
            warnings,
        })
    }

    pub(crate) fn cancel_requested(&self) -> bool {
        self.shared.cancel_requested()
    }

    async fn may_have_next_set(&self) -> bool {
        let mut status = self.shared.status.subscribe();
        status
            .wait_for(|status| status.outcome.is_some() || status.state.is_final())
            .await
            .is_ok_and(|status| status.more_sets)
    }

    /// `Err` gives the target back when the session is gone.
    fn send_next(&self, to: Target) -> std::result::Result<(), Target> {
        let Some(commands) = self.commands.upgrade() else {
            return Err(to);
        };
        let from = Arc::clone(&self.shared);
        commands
            .send(Command::NextSet { from, to })
            .map_err(|error| match error.0 {
                Command::NextSet { to, .. } => to,
                _ => unreachable!("sent a NextSet"),
            })
    }
}

const WRITTEN_AT_ONCE: usize = 10_000;

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Demand {
    pub(crate) to: usize,
    pub(crate) all: bool,
    pub(crate) close: bool,
}

pub(crate) struct RunShared {
    pub(crate) set_number: usize,
    pub(crate) buffer: Arc<ResultBuffer>,
    pub(crate) status: watch::Sender<RunStatus>,
    /// Also poked by a cancel, to wake an actor waiting on an open result.
    pub(crate) demand: watch::Sender<Demand>,
    /// Set by a cancel; the actor reads it after every call to the driver.
    pub(crate) cancel: AtomicBool,
    /// True while the actor waits on the driver, so a cancel knows to call the server.
    pub(crate) busy: AtomicBool,
    /// Read in the engine's read-only transaction.
    pub(crate) guarded: AtomicBool,
    hold: Mutex<Hold>,
    waited: Mutex<Waited>,
}

/// Time the open set waited for the grid to want more rows, left out of `elapsed`.
#[derive(Default)]
struct Waited {
    total: Duration,
    since: Option<Instant>,
}

impl Waited {
    fn until(&self, now: Instant) -> Duration {
        self.total
            + self
                .since
                .map_or(Duration::ZERO, |since| now.saturating_duration_since(since))
    }
}

/// The final state that ends a statement waits until the actor has read the transaction
/// status after it, so no one sees the statement end before the transaction state follows.
enum Hold {
    Off,
    On,
    Waiting { state: RunState, elapsed: Duration },
}

impl RunShared {
    pub(crate) fn new(buffer: ResultBuffer, set_number: usize) -> Self {
        Self {
            set_number,
            buffer: Arc::new(buffer),
            status: watch::Sender::new(RunStatus {
                state: RunState::Queued,
                outcome: None,
                loaded: 0,
                elapsed: Duration::ZERO,
                warnings: Vec::new(),
                more_sets: false,
            }),
            demand: watch::Sender::new(Demand::default()),
            cancel: AtomicBool::new(false),
            busy: AtomicBool::new(false),
            guarded: AtomicBool::new(false),
            hold: Mutex::new(Hold::Off),
            waited: Mutex::new(Waited::default()),
        }
    }

    /// The open set waits for the grid; the time until [`RunShared::work`] is not counted.
    pub(crate) fn wait(&self) {
        let mut waited = self.waited.lock().unwrap();
        waited.since.get_or_insert_with(Instant::now);
    }

    pub(crate) fn work(&self) {
        let mut waited = self.waited.lock().unwrap();
        if let Some(since) = waited.since.take() {
            waited.total += since.elapsed();
        }
    }

    pub(crate) fn hold(&self) {
        *self.hold.lock().unwrap() = Hold::On;
    }

    /// Publishes the final state held back, if any.
    pub(crate) fn release(&self) {
        let held = std::mem::replace(&mut *self.hold.lock().unwrap(), Hold::Off);
        if let Hold::Waiting { state, elapsed } = held {
            self.publish(state, Some(elapsed), false);
        }
    }

    /// The final state, held back or not.
    pub(crate) fn final_state(&self) -> Option<RunState> {
        if let Hold::Waiting { state, .. } = &*self.hold.lock().unwrap() {
            return Some(state.clone());
        }
        let status = self.status.borrow();
        status.state.is_final().then(|| status.state.clone())
    }

    /// Not final, or read to the end with the next set waiting: a cancel still has work.
    pub(crate) fn is_live(&self) -> bool {
        let status = self.status.borrow();
        !status.state.is_final() || status.more_sets
    }

    pub(crate) fn cancel_requested(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    pub(crate) fn set_busy(&self, busy: bool) {
        self.busy.store(busy, Ordering::SeqCst);
    }

    /// Ignored once the state is final. A final state here means the execution closed, so no
    /// set follows.
    pub(crate) fn set(&self, state: RunState, started: Option<Instant>) {
        self.update(state, started, false);
    }

    /// Read to the end, with the next set waiting for [`Run::next_set`].
    pub(crate) fn park(&self, started: Instant) {
        self.update(RunState::Done, Some(started), true);
    }

    /// One change, so no reader sees `Done` before `more_sets`.
    fn update(&self, state: RunState, started: Option<Instant>, parked: bool) {
        let now = Instant::now();
        let waited = self.waited.lock().unwrap().until(now);
        let elapsed = started.map(|started| {
            now.saturating_duration_since(started)
                .saturating_sub(waited)
        });
        let ends_statement =
            state.is_final() && !parked && state != RunState::Closed(CloseReason::NextResultSet);
        if ends_statement && !self.status.borrow().state.is_final() {
            let mut hold = self.hold.lock().unwrap();
            match &*hold {
                Hold::Off => {}
                Hold::On => {
                    let elapsed = elapsed.unwrap_or(self.status.borrow().elapsed);
                    *hold = Hold::Waiting { state, elapsed };
                    return;
                }
                Hold::Waiting { .. } => return,
            }
        }
        self.publish(state, elapsed, parked);
    }

    fn publish(&self, state: RunState, elapsed: Option<Duration>, parked: bool) {
        let loaded = self.buffer.len();
        self.status.send_if_modified(|status| {
            if status.state.is_final() {
                return false;
            }
            if state.is_final() {
                status.more_sets = parked;
            }
            status.state = state;
            status.loaded = loaded;
            if let Some(elapsed) = elapsed {
                status.elapsed = elapsed;
            }
            true
        });
    }

    /// The next set was handed out, or the execution closed.
    pub(crate) fn unpark(&self) {
        self.status
            .send_if_modified(|status| std::mem::replace(&mut status.more_sets, false));
    }

    pub(crate) fn warn(&self, warning: Warning) {
        self.status
            .send_modify(|status| status.warnings.push(warning));
    }

    pub(crate) fn set_outcome(&self, outcome: Outcome, more_sets: bool) {
        self.status.send_modify(|status| {
            status.outcome = Some(outcome);
            status.more_sets = more_sets;
        });
    }

    /// Marks a cancel request; true when the actor is waiting on the driver.
    pub(crate) fn request_cancel(&self) -> bool {
        self.cancel.store(true, Ordering::SeqCst);
        let busy = self.busy.load(Ordering::SeqCst);
        if busy {
            self.status.send_if_modified(|status| {
                let change = !status.state.is_final();
                if change {
                    status.state = RunState::Cancelling;
                }
                change
            });
        }
        self.demand.send_modify(|_| {});
        busy
    }
}
