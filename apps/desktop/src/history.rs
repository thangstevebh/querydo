//! The query history of the app. Each statement run in a tab is recorded once its last result set
//! reaches its end: read to the end, failed, cancelled, closed or capped. A result left open for
//! more rows is recorded when it closes: the next statement, the idle limit, closing the tab or
//! quitting. A read of points or documents is recorded at its first answer: nothing closes one
//! left open.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui_kit::{App, Global};
use qd_core::{CollectionName, Database, Error, MapProblem};
use qd_engine::{
    AfterLoss, BulkEnd, BulkStop, CollectionDropError, CollectionError, Doubt, DropError, IndexEnd,
    IndexRun, IndexStop, Outcome, Run, RunState,
};
use qd_store::{
    ConnectionId, DocumentsRead, DocumentsWrite, EntryKind, HistoryStore, IndexWrite, NewEntry,
    PointsRead, SavedConnection, Status, StoreError,
};
use rust_i18n::t;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::bridge::EngineBridge;
use crate::result;

pub struct History {
    store: Result<Arc<HistoryStore>, String>,
    pending: Arc<Mutex<Vec<JoinHandle<()>>>>,
    /// Why the last write failed; `None` again after a write that worked.
    failure: Arc<watch::Sender<Option<String>>>,
    /// The app is about to quit.
    quits: Arc<watch::Sender<bool>>,
}

impl Global for History {}

impl History {
    /// `path` `None` is `<data dir>/history.sqlite` (`QD_DATA_DIR`).
    pub fn open(path: Option<PathBuf>) -> Self {
        let opened = match path {
            Some(path) => HistoryStore::open(path),
            None => HistoryStore::open_default(),
        };
        let store = opened.map(Arc::new).map_err(|error| {
            tracing::error!("cannot open the history: {error}");
            reason(&error)
        });
        Self {
            store,
            pending: Arc::default(),
            failure: Arc::new(watch::Sender::new(None)),
            quits: Arc::new(watch::Sender::new(false)),
        }
    }

    /// The store, or why it did not open.
    pub fn store(&self) -> Result<Arc<HistoryStore>, String> {
        self.store.clone()
    }

    pub fn failures(&self) -> watch::Receiver<Option<String>> {
        self.failure.subscribe()
    }

    /// On quit, after the sessions closed: entries still being written get until `deadline`.
    pub fn finish(&self, runtime: &Handle, deadline: Instant) {
        self.quits.send_replace(true);
        let pending = std::mem::take(&mut *self.lock());
        if pending.is_empty() {
            return;
        }
        let within = deadline.saturating_duration_since(Instant::now());
        runtime.block_on(async move {
            let _ = tokio::time::timeout(within, async move {
                for entry in pending {
                    let _ = entry.await;
                }
            })
            .await;
        });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<JoinHandle<()>>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The status bar line for a history that is not saved.
pub fn not_saved(reason: &str) -> String {
    t!("history.not_saved", reason = reason).into()
}

/// Short enough for the status bar; never a statement (`StoreError` quotes none).
fn reason(error: &StoreError) -> String {
    let message = match error {
        StoreError::History { message, .. } => message.clone(),
        other => other.to_string(),
    };
    if message.contains("disk is full") {
        t!("history.disk_full").into()
    } else {
        message
    }
}

/// The connection a statement ran on, as it was named then.
#[derive(Clone)]
pub struct Target {
    pub connection: ConnectionId,
    pub name: String,
    pub kind: Database,
}

impl Target {
    pub fn of(saved: &SavedConnection) -> Self {
        Self {
            connection: saved.id,
            name: saved.name.clone(),
            kind: saved.config.kind,
        }
    }
}

/// What a tab needs to record its statements; `None` without a history.
#[derive(Clone)]
pub struct Recorder {
    store: Arc<HistoryStore>,
    runtime: Handle,
    pending: Arc<Mutex<Vec<JoinHandle<()>>>>,
    failure: Arc<watch::Sender<Option<String>>>,
    quits: watch::Receiver<bool>,
    target: Target,
}

impl Recorder {
    pub fn new(target: Target, cx: &App) -> Option<Self> {
        let history = cx.try_global::<History>()?;
        Some(Self {
            store: history.store.clone().ok()?,
            runtime: cx.try_global::<EngineBridge>()?.runtime(),
            pending: history.pending.clone(),
            failure: history.failure.clone(),
            quits: history.quits.subscribe(),
            target,
        })
    }

    /// Follows the statement from its first result set, on the engine's runtime. The other sets
    /// go through [`Follow::next_set`]; dropping the `Follow` says no more will come.
    pub fn follow(&self, sql: &str, script_run: Option<i64>, first: Run) -> Follow {
        let (more, sets) = mpsc::unbounded_channel();
        let started_at = SystemTime::now();
        let store = self.store.clone();
        let failure = self.failure.clone();
        let target = self.target.clone();
        let sql = sql.to_owned();
        let task = self.runtime.spawn(async move {
            let ended = ended(first, sets).await;
            let entry = NewEntry {
                connection_id: target.connection,
                connection_name: target.name,
                db_kind: target.kind,
                started_at,
                duration: ended.duration,
                status: ended.status,
                row_count: ended.row_count,
                error: ended.error,
                sql,
                script_run,
                kind: EntryKind::Statement,
            };
            write(store, &failure, entry).await;
        });
        self.keep(task);
        Follow { more }
    }

    /// The `UPDATE` statements of a save of edited cells: one entry each, with one `script_run`.
    /// The engine times the whole save, so each entry has its share of the time.
    pub fn saved(&self, statements: &[String], elapsed: Duration) {
        let statements = statements.iter().map(|it| (it.clone(), 1));
        self.each(EntryKind::Statement, statements.collect(), elapsed);
    }

    /// Each text with how many rows it is about.
    fn each(&self, kind: EntryKind, statements: Vec<(String, u64)>, elapsed: Duration) {
        if statements.is_empty() {
            return;
        }
        let script_run = Some(script_run());
        let started_at = SystemTime::now()
            .checked_sub(elapsed)
            .unwrap_or_else(SystemTime::now);
        let share = elapsed / statements.len() as u32;
        let store = self.store.clone();
        let failure = self.failure.clone();
        let target = self.target.clone();
        let task = self.runtime.spawn(async move {
            for (ix, (sql, rows)) in statements.into_iter().enumerate() {
                let entry = NewEntry {
                    connection_id: target.connection,
                    connection_name: target.name.clone(),
                    db_kind: target.kind,
                    started_at: started_at + share * ix as u32,
                    duration: share,
                    status: Status::Ok,
                    row_count: Some(rows),
                    error: None,
                    sql,
                    script_run,
                    kind,
                };
                write(store.clone(), &failure, entry).await;
            }
        });
        self.keep(task);
    }

    /// The commands of a save of documents, each with how many it is about: one entry each, with
    /// one `script_run`. The engine times the whole save, so each entry has its share of the time.
    pub fn documents_saved(
        &self,
        name: &CollectionName,
        commands: Vec<(String, u64)>,
        elapsed: Duration,
    ) {
        let texts = commands.into_iter().map(|(command, documents)| {
            let write = DocumentsWrite {
                name: name.clone(),
                command,
                bulk: None,
                index: None,
                whole: false,
            };
            (write.text(), documents)
        });
        self.each(EntryKind::DocumentsWrite, texts.collect(), elapsed);
    }

    /// One entry for a run over many documents, however it ended: `write` says what it was to do.
    /// It is waited for on the engine's runtime, as the tab may close before.
    pub fn documents_changed(
        &self,
        write: DocumentsWrite,
        started_at: SystemTime,
        end: impl Future<Output = Option<BulkEnd>> + Send + 'static,
    ) {
        let store = self.store.clone();
        let failure = self.failure.clone();
        let target = self.target.clone();
        let task = self.runtime.spawn(async move {
            let Some(end) = end.await else {
                return;
            };
            let (status, row_count, error, duration) = bulk_outcome(&end);
            let entry = NewEntry {
                connection_id: target.connection,
                connection_name: target.name,
                db_kind: target.kind,
                started_at,
                duration,
                status,
                row_count,
                error,
                sql: write.text(),
                script_run: None,
                kind: EntryKind::DocumentsWrite,
            };
            self::write(store, &failure, entry).await;
        });
        self.keep(task);
    }

    /// One entry for the making of an index. The server goes on without the app, so an app that
    /// quits does not wait for the end: the entry says that the server was left at it.
    pub fn index_made(
        &self,
        name: CollectionName,
        command: String,
        started_at: SystemTime,
        run: IndexRun,
    ) {
        let mut quits = self.quits.clone();
        let end = async move {
            let left = async {
                let quits = quits.wait_for(|quits| *quits).await.is_ok();
                // The user is told what the server has once a stop has ended.
                if !quits || run.progress().borrow().stopping {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                biased;
                end = run.end() => made_outcome(&end.ok()?, run.elapsed()),
                () = left => Some(CommandOutcome {
                    status: Status::Ok,
                    error: None,
                    duration: run.elapsed(),
                    goes_on: true,
                }),
            }
        };
        self.command_ran(name, command, About::Index, started_at, end);
    }

    /// One entry for the drop of an index, however it ended.
    pub fn index_dropped(
        &self,
        name: CollectionName,
        command: String,
        started_at: SystemTime,
        end: impl Future<Output = Option<Result<(), DropError>>> + Send + 'static,
    ) {
        let since = Instant::now();
        let end = async move { dropped_outcome(end.await?, since.elapsed()) };
        self.command_ran(name, command, About::Index, started_at, end);
    }

    /// One entry for the making of a collection, however it ended.
    pub fn collection_made(
        &self,
        name: CollectionName,
        command: String,
        end: impl Future<Output = Option<Result<(), CollectionError>>> + Send + 'static,
    ) {
        let since = Instant::now();
        let end = async move {
            let told = end.await?.map_err(|error| {
                use CollectionError::{Lost, NotKnown, Refused};
                let sent = matches!(error, Refused { .. } | Lost(_) | NotKnown { .. });
                sent.then(|| error.to_string())
            });
            command_outcome(told, since.elapsed())
        };
        self.command_ran(name, command, About::Whole, SystemTime::now(), end);
    }

    /// The same for the drop of a collection or a view.
    pub fn collection_dropped(
        &self,
        name: CollectionName,
        command: String,
        end: impl Future<Output = Option<Result<(), CollectionDropError>>> + Send + 'static,
    ) {
        let since = Instant::now();
        let end = async move {
            let told = end.await?.map_err(|error| {
                use CollectionDropError::{Lost, NotKnown, Refused};
                let sent = matches!(error, Refused { .. } | Lost(_) | NotKnown { .. });
                sent.then(|| error.to_string())
            });
            command_outcome(told, since.elapsed())
        };
        self.command_ran(name, command, About::Whole, SystemTime::now(), end);
    }

    /// `end` is `None` when the server saw nothing of the command.
    fn command_ran(
        &self,
        name: CollectionName,
        command: String,
        about: About,
        started_at: SystemTime,
        end: impl Future<Output = Option<CommandOutcome>> + Send + 'static,
    ) {
        let store = self.store.clone();
        let failure = self.failure.clone();
        let target = self.target.clone();
        let task = self.runtime.spawn(async move {
            let Some(end) = end.await else {
                return;
            };
            let goes_on = end.goes_on;
            let text = DocumentsWrite {
                name,
                command,
                bulk: None,
                index: (about == About::Index).then_some(IndexWrite { goes_on }),
                whole: about == About::Whole,
            }
            .text();
            let entry = NewEntry {
                connection_id: target.connection,
                connection_name: target.name,
                db_kind: target.kind,
                started_at,
                duration: end.duration,
                status: end.status,
                row_count: None,
                error: end.error,
                sql: text,
                script_run: None,
                kind: EntryKind::DocumentsWrite,
            };
            self::write(store, &failure, entry).await;
        });
        self.keep(task);
    }

    /// One entry for a whole CSV import: `text` is one comment line, `rows` the rows the table
    /// took.
    pub fn imported(
        &self,
        text: String,
        started_at: SystemTime,
        duration: Duration,
        status: Status,
        rows: Option<u64>,
        error: Option<String>,
    ) {
        self.whole(
            EntryKind::Import,
            text,
            started_at,
            duration,
            status,
            rows,
            error,
        );
    }

    /// One entry for a whole Copy Tables, at the target connection: `text` is one comment line,
    /// `rows` the rows of the tables copied.
    pub fn copied(
        &self,
        text: String,
        started_at: SystemTime,
        duration: Duration,
        status: Status,
        rows: Option<u64>,
        error: Option<String>,
    ) {
        self.whole(
            EntryKind::Copy,
            text,
            started_at,
            duration,
            status,
            rows,
            error,
        );
    }

    /// A read of points about to be sent; its entry is written when it answers.
    pub fn points(self, read: &PointsRead) -> ReadAsked {
        self.asked(EntryKind::Points, read.text())
    }

    /// As [`Self::points`], of documents.
    pub fn documents(self, read: &DocumentsRead) -> ReadAsked {
        self.asked(EntryKind::Documents, read.text())
    }

    fn asked(self, kind: EntryKind, text: String) -> ReadAsked {
        ReadAsked {
            kind,
            text: Some(text),
            recorder: self,
            started_at: SystemTime::now(),
            since: Instant::now(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn whole(
        &self,
        kind: EntryKind,
        text: String,
        started_at: SystemTime,
        duration: Duration,
        status: Status,
        rows: Option<u64>,
        error: Option<String>,
    ) {
        let store = self.store.clone();
        let failure = self.failure.clone();
        let entry = NewEntry {
            connection_id: self.target.connection,
            connection_name: self.target.name.clone(),
            db_kind: self.target.kind,
            started_at,
            duration,
            status,
            row_count: rows,
            error,
            sql: text,
            script_run: None,
            kind,
        };
        let task = self
            .runtime
            .spawn(async move { write(store, &failure, entry).await });
        self.keep(task);
    }

    fn keep(&self, task: JoinHandle<()>) {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        pending.retain(|entry| !entry.is_finished());
        pending.push(task);
    }
}

/// Dropped without its answer, the read was given up: its tab closed, or another took its place.
pub struct ReadAsked {
    recorder: Recorder,
    kind: EntryKind,
    /// Taken once written.
    text: Option<String>,
    started_at: SystemTime,
    since: Instant,
}

impl ReadAsked {
    /// `took` is the time the tab shows, when it has one of its own.
    pub fn answered(mut self, came: Result<usize, &Error>, took: Option<Duration>) {
        let (status, rows, error) = match came {
            Ok(came) => (Status::Ok, Some(came as u64), None),
            Err(Error::Cancelled) => (Status::Cancelled, None, None),
            Err(error) if was_not_sent(error) => {
                self.text = None;
                return;
            }
            Err(error) => (Status::Error, None, Some(result::error_text(error))),
        };
        self.write(status, rows, error, took);
    }

    fn write(
        &mut self,
        status: Status,
        rows: Option<u64>,
        error: Option<String>,
        took: Option<Duration>,
    ) {
        let Some(text) = self.text.take() else {
            return;
        };
        let duration = took.unwrap_or_else(|| self.since.elapsed());
        self.recorder.whole(
            self.kind,
            text,
            self.started_at,
            duration,
            status,
            rows,
            error,
        );
    }
}

impl Drop for ReadAsked {
    fn drop(&mut self) {
        self.write(Status::Cancelled, None, None, None);
    }
}

/// The driver or the engine refused the read itself: the server saw nothing of it.
fn was_not_sent(error: &Error) -> bool {
    matches!(
        error,
        Error::FilterJson(_)
            | Error::ServerTooOld { .. }
            | Error::Map(MapProblem::NoVectors | MapProblem::LimitTooLow { .. })
    )
}

/// How far a run came, for its entry. Without a count when that is not certain: the message says
/// what is known.
fn bulk_outcome(end: &BulkEnd) -> (Status, Option<u64>, Option<String>, Duration) {
    match end {
        Ok(done) => (Status::Ok, Some(done.count.changed), None, done.elapsed),
        Err(stopped) => {
            let status = match stopped.why {
                BulkStop::Cancelled => Status::Cancelled,
                _ => Status::Error,
            };
            let known = stopped.doubt == Doubt::None;
            let told = status == Status::Error || !known;
            (
                status,
                known.then_some(stopped.count.changed),
                told.then(|| stopped.to_string()),
                stopped.elapsed,
            )
        }
    }
}

/// What a command that changes no document is about.
#[derive(Clone, Copy, PartialEq)]
enum About {
    Index,
    /// The collection itself, or the view.
    Whole,
}

struct CommandOutcome {
    status: Status,
    error: Option<String>,
    duration: Duration,
    /// The server was still building the index when it was last heard of.
    goes_on: bool,
}

fn made_outcome(end: &IndexEnd, duration: Duration) -> Option<CommandOutcome> {
    let (status, error, goes_on) = match end {
        Ok(_) => (Status::Ok, None, false),
        Err(stopped) => match stopped.why {
            // The command was never sent.
            IndexStop::Clash(_) | IndexStop::Expired(_) | IndexStop::Query(_) => return None,
            IndexStop::Stopped => (Status::Cancelled, None, false),
            IndexStop::Dropped | IndexStop::Refused(_) | IndexStop::Lost(_) => {
                let goes_on = stopped.why == IndexStop::Lost(AfterLoss::GoesOn);
                (Status::Error, Some(stopped.to_string()), goes_on)
            }
        },
    };
    Some(CommandOutcome {
        status,
        error,
        duration,
        goes_on,
    })
}

fn dropped_outcome(end: Result<(), DropError>, duration: Duration) -> Option<CommandOutcome> {
    let told = end.map_err(|error| {
        use DropError::{Lost, NotKnown, Refused};
        let sent = matches!(error, Refused { .. } | Lost(_) | NotKnown { .. });
        sent.then(|| error.to_string())
    });
    command_outcome(told, duration)
}

/// `told` has the message of a command that failed, and none when it was never sent.
fn command_outcome(told: Result<(), Option<String>>, duration: Duration) -> Option<CommandOutcome> {
    let (status, error) = match told {
        Ok(()) => (Status::Ok, None),
        Err(error) => (Status::Error, Some(error?)),
    };
    Some(CommandOutcome {
        status,
        error,
        duration,
        goes_on: false,
    })
}

async fn write(store: Arc<HistoryStore>, failure: &watch::Sender<Option<String>>, entry: NewEntry) {
    let written = tokio::task::spawn_blocking(move || store.record(entry)).await;
    match written {
        Ok(Ok(_)) => {
            failure.send_if_modified(|failure| failure.take().is_some());
        }
        Ok(Err(error)) => {
            tracing::error!("cannot record a statement in the history: {error}");
            let why = reason(&error);
            failure.send_if_modified(|failure| {
                let first = failure.is_none();
                if first {
                    *failure = Some(why);
                }
                first
            });
        }
        Err(error) => tracing::error!("recording a statement stopped: {error}"),
    }
}

/// The same value for the statements of one Run Script, or one Continue.
pub fn script_run() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_micros() as i64)
}

pub struct Follow {
    more: mpsc::UnboundedSender<Run>,
}

impl Follow {
    /// A later result set of the statement (MySQL `CALL`).
    pub fn next_set(&self, run: Run) {
        let _ = self.more.send(run);
    }
}

struct Ended {
    duration: Duration,
    status: Status,
    row_count: Option<u64>,
    error: Option<String>,
}

/// Until the last set ends. The time of a set is until its first rows or its end, so time spent
/// waiting for the grid to scroll does not count.
async fn ended(first: Run, mut sets: mpsc::UnboundedReceiver<Run>) -> Ended {
    let mut ended = Ended {
        duration: Duration::ZERO,
        status: Status::Ok,
        row_count: None,
        error: None,
    };
    let mut run = first;
    loop {
        let mut status = run.status();
        let mut answered = None;
        let last = loop {
            let now = status.borrow_and_update().clone();
            if answered.is_none() && (now.state == RunState::Reading || now.state.is_final()) {
                answered = Some(now.elapsed);
            }
            if now.state.is_final() {
                break now;
            }
            if status.changed().await.is_err() {
                break status.borrow().clone();
            }
        };
        ended.duration += answered.unwrap_or(last.elapsed);
        let rows = match &last.outcome {
            Some(Outcome::Rows { .. }) => Some(last.loaded as u64),
            Some(Outcome::Command { rows_affected, .. }) => *rows_affected,
            None => None,
        };
        if let Some(rows) = rows {
            *ended.row_count.get_or_insert(0) += rows;
        }
        match &last.state {
            RunState::Failed(error) => {
                ended.status = Status::Error;
                ended.error = Some(result::error_text(error));
                return ended;
            }
            RunState::Cancelled => {
                ended.status = Status::Cancelled;
                return ended;
            }
            _ => {}
        }
        match sets.recv().await {
            Some(next) => run = next,
            None => return ended,
        }
    }
}
