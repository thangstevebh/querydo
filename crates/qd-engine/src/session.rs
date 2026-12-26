use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use qd_core::{ConnectionConfig, DbKind, Error, Result, ServerInfo, TransactionStatus};
use qd_driver::{Canceller, Driver, InsertTarget, Session};
use qd_sql::{Dialect, TableQuery};
use qd_tunnel::{Tunnel, TunnelWatch};
use tokio::sync::{mpsc, oneshot, watch};

use crate::actor::{self, Command, Sets, TxCommand};
use crate::buffer::{Budget, ResultBuffer};
use crate::edit::{self, Edits, SaveError, SavePlan, Saved, Start};
use crate::export::{ExportError, ExportSummary, RowSink};
use crate::import::{ImportError, ImportProgress, ImportSummary, Job, RowSource};
use crate::run::{Run, RunShared};
use crate::safety::{self, Check, Confirm};
use crate::script::{OnError, Script};
use crate::transaction::TransactionState;
use crate::{SessionOptions, Settings};

/// Sends work to the session's actor. Clones share the actor; dropping the last one closes
/// the session.
#[derive(Clone)]
pub struct SessionHandle {
    inner: Arc<Inner>,
}

struct Inner {
    commands: mpsc::UnboundedSender<Command>,
    server: ServerInfo,
    kind: DbKind,
    shared: Arc<Shared>,
}

/// State the handles and the actor both touch.
pub(crate) struct Shared {
    pub(crate) settings: Settings,
    pub(crate) driver: Arc<dyn Driver>,
    pub(crate) kind: DbKind,
    /// `ConnectionConfig::read_only`: only statements that read are sent.
    pub(crate) read_only: bool,
    /// `ConnectionConfig::exact_floats`: a MySQL `FLOAT` reads with every digit, so a save compares
    /// it by value.
    pub(crate) exact_floats: bool,
    pub(crate) confirm: bool,
    pub(crate) idle_close: Option<Duration>,
    pub(crate) idle_rollback: Option<Duration>,
    pub(crate) transaction: watch::Sender<TransactionState>,
    pub(crate) budget: Arc<Budget>,
    canceller: Arc<dyn Canceller>,
    /// Held by a cancel while it calls the server; the actor takes it before sending a statement,
    /// so no statement goes out while a cancel is in flight.
    pub(crate) gate: tokio::sync::Mutex<()>,
    /// Runs and exports submitted and not yet final, and sets read to the end whose next set
    /// waits. Weak, so a dropped result frees its memory at once.
    active: Mutex<Vec<Weak<RunShared>>>,
    /// Why the actor stopped; every later call gets this error.
    ended: Mutex<Option<Error>>,
    /// The SSH tunnel the session goes through, watched without being kept open.
    pub(crate) tunnel: Option<TunnelWatch>,
    /// The session ran a statement after which it sees what the metadata connection does not: set
    /// by the actor, never cleared.
    pub(crate) sees_own: AtomicBool,
}

impl Shared {
    pub(crate) fn new(
        session: &dyn Session,
        driver: Arc<dyn Driver>,
        read_only: bool,
        settings: Settings,
        options: &SessionOptions,
        engine_budget: Arc<Budget>,
    ) -> Self {
        let status = session
            .transaction_status()
            .unwrap_or(TransactionStatus::Idle);
        Self {
            budget: Arc::new(Budget::session(settings.memory_cap, engine_budget)),
            settings,
            kind: driver.kind(),
            driver,
            read_only,
            exact_floats: true,
            confirm: options.confirm,
            idle_close: options.idle_close,
            idle_rollback: options.idle_rollback,
            transaction: watch::Sender::new(TransactionState::new(options.manual_commit, status)),
            canceller: session.canceller(),
            gate: tokio::sync::Mutex::new(()),
            active: Mutex::default(),
            ended: Mutex::default(),
            tunnel: None,
            sees_own: AtomicBool::new(false),
        }
    }

    /// A connection lost with its SSH tunnel says so.
    pub(crate) fn through_tunnel(&self, error: Error) -> Error {
        match (&error, &self.tunnel) {
            (Error::ConnectionLost { .. }, Some(tunnel)) => match tunnel.lost_message() {
                Some(message) => Error::ConnectionLost { message },
                None => error,
            },
            _ => error,
        }
    }

    pub(crate) fn end(&self, error: Error) {
        self.ended.lock().unwrap().get_or_insert(error);
    }

    /// So a cancel reaches it.
    pub(crate) fn track(&self, run: &Arc<RunShared>) {
        self.live_runs();
        self.active.lock().unwrap().push(Arc::downgrade(run));
    }

    fn live_runs(&self) -> Vec<Arc<RunShared>> {
        let mut active = self.active.lock().unwrap();
        let live: Vec<_> = active
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|run| run.is_live())
            .collect();
        *active = live.iter().map(Arc::downgrade).collect();
        live
    }

    pub(crate) fn ended(&self) -> Error {
        self.ended
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(actor::closed)
    }
}

impl SessionHandle {
    pub(crate) fn start(
        session: Box<dyn Session>,
        driver: Arc<dyn Driver>,
        config: &ConnectionConfig,
        settings: Settings,
        options: SessionOptions,
        engine_budget: Arc<Budget>,
        tunnel: Option<Tunnel>,
    ) -> Self {
        let kind = driver.kind();
        let mut shared = Shared::new(
            &*session,
            driver,
            config.read_only,
            settings,
            &options,
            engine_budget,
        );
        shared.exact_floats = config.exact_floats();
        shared.tunnel = tunnel.as_ref().map(Tunnel::watch);
        let shared = Arc::new(shared);
        let server = session.server().clone();
        let (commands, receiver) = mpsc::unbounded_channel();
        let actor = actor::run(session, receiver, Arc::clone(&shared));
        tokio::spawn(async move {
            actor.await;
            drop(tunnel);
        });
        Self {
            inner: Arc::new(Inner {
                commands,
                server,
                kind,
                shared,
            }),
        }
    }

    pub fn server(&self) -> &ServerInfo {
        &self.inner.server
    }

    pub fn kind(&self) -> DbKind {
        self.inner.kind
    }

    /// Whether a `FLOAT` reads with every digit it holds: `false` for a MySQL or MariaDB connection
    /// with `exact_floats` off, whose server writes it in 6 digits.
    pub fn exact_floats(&self) -> bool {
        self.inner.shared.exact_floats
    }

    /// Some of `columns` is a `FLOAT` that reads in 6 digits on this session: the shells warn
    /// before writing it out. A type name of the result or of the table's metadata, as
    /// `float(7,4)`.
    pub fn short_floats<'a>(&self, type_names: impl IntoIterator<Item = &'a str>) -> bool {
        !self.exact_floats()
            && type_names
                .into_iter()
                .any(|name| qd_sql::is_float_type(name, self.inner.kind))
    }

    /// Estimated bytes held by every live result of this session, against
    /// [`Settings::memory_cap`]. [`Engine::memory_used`](crate::Engine::memory_used) adds up
    /// every session.
    pub fn memory_used(&self) -> usize {
        self.inner.shared.budget.used()
    }

    /// Whether a check of this session's statements reports names the server does not have: the
    /// `names` of [`Metadata::check`](crate::Metadata::check). False from the first statement after
    /// which the session sees what the metadata connection does not, to the end of the session:
    /// `USE`, `SET search_path`, a temporary table and the others of
    /// [`qd_sql::changes_session_view`], or one that changes the schema inside a transaction still
    /// open after it.
    pub fn check_names(&self) -> bool {
        !self.inner.shared.sees_own.load(Ordering::Acquire)
    }

    /// What a run of `text` would meet before anything is sent: a statement a read-only connection
    /// does not send, or dangerous statements to confirm. A script is checked whole. No I/O.
    pub fn check(&self, text: &str) -> Check {
        self.check_as(text, false)
    }

    /// A confirmed text skips only the question: a [`Confirm`] made on another session must
    /// not carry a write past this session's read-only flag.
    pub(crate) fn check_as(&self, text: &str, confirmed: bool) -> Check {
        let shared = &self.inner.shared;
        let confirm = shared.confirm && !confirmed;
        safety::check(text, self.inner.kind, shared.read_only, confirm)
    }

    /// Queues one statement and returns at once; the result open before it is closed first.
    /// Database errors arrive in [`Run::status`]. The run is the statement's first result set;
    /// [`Run::next_set`] gives the others. A statement [`SessionHandle::check`] does not pass is
    /// refused with [`Error::ReadOnly`] or [`Error::NeedsConfirm`], and nothing is sent.
    pub async fn run(&self, sql: &str) -> Result<Run> {
        if let Some((_, error)) = safety::repeated_batch(sql, self.inner.kind) {
            return Err(error);
        }
        if let Some(error) = self.check(sql).error() {
            return Err(error);
        }
        self.run_checked(sql).await
    }

    /// Runs the text `confirm` was made for, once the user said yes. The read-only flag still
    /// applies.
    pub async fn run_confirmed(&self, confirm: Confirm) -> Result<Run> {
        let text = confirm.into_text();
        if let Some((_, error)) = safety::repeated_batch(&text, self.inner.kind) {
            return Err(error);
        }
        if let Some(error) = self.check_as(&text, true).error() {
            return Err(error);
        }
        self.run_checked(&text).await
    }

    pub(crate) async fn run_checked(&self, sql: &str) -> Result<Run> {
        let run = self.new_run();
        self.submit(
            &run,
            Command::Run {
                run: Arc::clone(&run),
                sql: sql.to_owned(),
            },
        )?;
        Ok(Run::new(run, self.inner.commands.downgrade()))
    }

    /// Reads a table with the user's WHERE and ORDER BY text, like a statement of
    /// [`SessionHandle::run`]: queued behind the others, cancelled and closed the same way. Text
    /// that does more than narrow or sort is refused with [`Error::Filter`] and nothing is sent.
    /// Where the server has read-only transactions it is read in one, so a function in the text
    /// cannot write ([`Error::TableDataRefused`]); [`Run::is_guarded`] tells. That transaction ends
    /// before the run's state is final, and the user's goes on as it was.
    pub async fn table_data(&self, query: &TableQuery) -> Result<Run> {
        self.table_data_instead(query, None).await
    }

    /// As [`table_data`](Self::table_data), for a grid that keeps what it shows until the first
    /// rows come: `shown` does not stop this read at a memory cap.
    pub async fn table_data_instead(
        &self,
        query: &TableQuery,
        shown: Option<&Arc<ResultBuffer>>,
    ) -> Result<Run> {
        let select = qd_sql::table_select(query, self.inner.kind).map_err(Error::Filter)?;
        if let Some(error) = self.check(&select.sql).error() {
            return Err(error);
        }
        let run = self.new_run_instead(shown);
        self.submit(
            &run,
            Command::TableData {
                run: Arc::clone(&run),
                sql: select.sql,
            },
        )?;
        Ok(Run::new(run, self.inner.commands.downgrade()))
    }

    /// Splits `text` with `qd-sql` in this session's dialect; nothing runs until [`Script::next`].
    /// The script is checked whole first: when [`SessionHandle::check`] does not pass, the first
    /// call gets the error and no statement runs.
    pub fn script(&self, text: &str, on_error: OnError) -> Script {
        Script::new(self.clone(), text, on_error, false)
    }

    /// The script `confirm` was made for, once the user said yes: its dangerous statements
    /// run without asking again. The read-only flag still applies.
    pub fn script_confirmed(&self, confirm: Confirm, on_error: OnError) -> Script {
        Script::new(self.clone(), &confirm.into_text(), on_error, true)
    }

    /// Commits the open transaction; nothing to do when none is open. A failed PostgreSQL
    /// transaction is rolled back instead ([`TransactionEnd::CommitRolledBack`]). An open
    /// result is closed first, as for a new statement.
    ///
    /// [`TransactionEnd::CommitRolledBack`]: crate::TransactionEnd::CommitRolledBack
    pub async fn commit(&self) -> Result<()> {
        self.transaction_command(TxCommand::Commit).await
    }

    /// Rolls the open transaction back; nothing to do when none is open.
    pub async fn rollback(&self) -> Result<()> {
        self.transaction_command(TxCommand::Rollback).await
    }

    /// Switches between auto-commit and manual commit. Refused with
    /// [`Error::TransactionOpen`] while a transaction is open: commit or roll back first.
    pub async fn set_manual_commit(&self, on: bool) -> Result<()> {
        self.transaction_command(TxCommand::SetManualCommit(on))
            .await
    }

    /// The transaction after every statement, `COMMIT` and `ROLLBACK`.
    pub fn transaction(&self) -> watch::Receiver<TransactionState> {
        self.inner.shared.transaction.subscribe()
    }

    async fn transaction_command(&self, command: TxCommand) -> Result<()> {
        let shared = &self.inner.shared;
        if let Some(error) = shared.ended.lock().unwrap().clone() {
            return Err(error);
        }
        let (reply, answer) = oneshot::channel();
        self.inner
            .commands
            .send(Command::Transaction(command, reply))
            .map_err(|_| shared.ended())?;
        answer.await.unwrap_or_else(|_| Err(shared.ended()))
    }

    /// The statements that save `edits`, for the transaction as it is now: no transaction open,
    /// `BEGIN` and `COMMIT`, or no `COMMIT` when the tab commits by hand; one open,
    /// `SAVEPOINT qd_edit` and `RELEASE SAVEPOINT qd_edit`. Two rows with the same key, and more
    /// than [`MOST_DELETED`](crate::MOST_DELETED) rows to delete, are refused here; on a read-only
    /// connection, any write. No I/O.
    pub fn prepare_save(&self, edits: &Edits) -> Result<SavePlan, SaveError> {
        let shared = &self.inner.shared;
        if let Some(error) = shared.ended.lock().unwrap().clone() {
            return Err(SaveError::Query(error));
        }
        let start = Start::for_state(&shared.transaction.borrow());
        let dialect = Dialect::of_server(self.inner.kind, &self.inner.server.product);
        let plan = edit::plan(edits, dialect, shared.exact_floats, start)?;
        self.check_plan(&plan)?;
        Ok(plan)
    }

    /// Runs `plan` as [`SessionHandle::prepare_save`] built it; the result open before it is closed
    /// first. The rows to delete are read again and must not have changed; each `DELETE` must
    /// delete its rows and each `UPDATE` match one row, or the save is rolled back and nothing is
    /// kept. Refused with [`SaveError::Stale`] when a transaction opened or ended since the plan
    /// was built. [`SessionHandle::cancel`] reaches it.
    pub async fn save(&self, plan: SavePlan) -> Result<Saved, SaveError> {
        self.check_plan(&plan)?;
        if plan.writes() == 0 {
            return Ok(Saved {
                rows: Vec::new(),
                inserted: Vec::new(),
                deleted: 0,
                elapsed: Duration::ZERO,
                committed: false,
            });
        }
        let run = self.new_run();
        let (reply, answer) = oneshot::channel();
        let command = Command::Save {
            run: Arc::clone(&run),
            plan: Box::new(plan),
            reply,
        };
        self.submit(&run, command).map_err(SaveError::Query)?;
        answer
            .await
            .unwrap_or_else(|_| Err(SaveError::Query(self.inner.shared.ended())))
    }

    /// A plan made on another session must not carry a write past this one's read-only flag.
    fn check_plan(&self, plan: &SavePlan) -> Result<(), SaveError> {
        let Some(sql) = plan.first_write() else {
            return Ok(());
        };
        match self.check_as(sql, true).error() {
            Some(error) => Err(SaveError::Query(error)),
            None => Ok(()),
        }
    }

    /// Streams every row of `sql` to `sink` in batches of up to [`Settings::bulk_batch`] rows,
    /// sized by the rows read, without keeping them. Only the first result set is written, and
    /// [`Warning::MoreResultSets`](crate::Warning::MoreResultSets) reports the others;
    /// [`Script::next_export`] writes each.
    pub async fn export(
        &self,
        sql: &str,
        sink: Box<dyn RowSink>,
    ) -> Result<ExportSummary, ExportError> {
        if let Some(error) = self.check(sql).error() {
            return Err(error.into());
        }
        self.export_sets(sql, sink, Sets::First, false).await.1
    }

    /// Streams every row of a table with the user's WHERE and ORDER BY text to `sink`, as
    /// [`SessionHandle::export`] does. The text is checked and read as
    /// [`SessionHandle::table_data`] reads it: written again to a file, table data still cannot
    /// write.
    pub async fn export_table(
        &self,
        query: &TableQuery,
        sink: Box<dyn RowSink>,
    ) -> Result<ExportSummary, ExportError> {
        let select = qd_sql::table_select(query, self.inner.kind).map_err(Error::Filter)?;
        if let Some(error) = self.check(&select.sql).error() {
            return Err(error.into());
        }
        self.export_sets(&select.sql, sink, Sets::First, true)
            .await
            .1
    }

    /// The run is `None` when the statement was never queued.
    pub(crate) async fn export_sets(
        &self,
        sql: &str,
        sink: Box<dyn RowSink>,
        sets: Sets,
        guarded: bool,
    ) -> (Option<Run>, Result<ExportSummary, ExportError>) {
        let run = self.new_run();
        let (reply, answer) = oneshot::channel();
        let command = Command::Export {
            run: Arc::clone(&run),
            sql: sql.to_owned(),
            sink,
            reply,
            sets,
            guarded,
        };
        if let Err(error) = self.submit(&run, command) {
            return (None, Err(error.into()));
        }
        let result = answer
            .await
            .unwrap_or_else(|_| Err(self.inner.shared.ended().into()));
        (Some(Run::new(run, self.inner.commands.downgrade())), result)
    }

    /// Imports every row of `source` into `target`: one transaction, committed after the last row;
    /// the first row the server refuses, or the first the source cannot read, rolls it all back.
    /// The shells open a session of its own for it, not a tab's. `progress` follows the rows sent.
    /// [`SessionHandle::cancel`] reaches it and rolls back. A connection with the read-only flag
    /// sends nothing.
    pub async fn import(
        &self,
        target: InsertTarget,
        source: Box<dyn RowSource>,
        progress: watch::Sender<ImportProgress>,
    ) -> Result<ImportSummary, ImportError> {
        if self.inner.shared.read_only {
            return Err(ImportError::ReadOnly);
        }
        let run = self.new_run();
        let (reply, answer) = oneshot::channel();
        let command = Command::Import {
            run: Arc::clone(&run),
            job: Box::new(Job {
                target,
                source,
                progress,
            }),
            reply,
        };
        self.submit(&run, command)?;
        answer
            .await
            .unwrap_or_else(|_| Err(self.inner.shared.ended().into()))
    }

    /// Cancels every statement of this session not yet final: one waiting on the server gets
    /// a cancel request, one queued is never sent, an open result with no read waiting is
    /// closed, and so is a statement whose next result set waits for [`Run::next_set`]. Does
    /// not queue behind the running statement.
    pub async fn cancel(&self) -> Result<()> {
        let shared = &self.inner.shared;
        let _gate = shared.gate.lock().await;
        let runs = shared.live_runs();
        let mut call_server = false;
        for run in &runs {
            call_server |= run.request_cancel();
        }
        if call_server {
            shared.canceller.cancel().await?;
        }
        Ok(())
    }

    /// Closes the open result and the connection; later calls on any clone fail.
    pub async fn close(self) -> Result<()> {
        let (reply, answer) = oneshot::channel();
        if self.inner.commands.send(Command::Close(reply)).is_err() {
            return Ok(());
        }
        answer.await.unwrap_or(Ok(()))
    }

    fn new_run(&self) -> Arc<RunShared> {
        self.new_run_instead(None)
    }

    fn new_run_instead(&self, shown: Option<&Arc<ResultBuffer>>) -> Arc<RunShared> {
        let buffer = ResultBuffer::new(Arc::clone(&self.inner.shared.budget)).instead_of(shown);
        Arc::new(RunShared::new(buffer, 1))
    }

    fn submit(&self, run: &Arc<RunShared>, command: Command) -> Result<()> {
        let shared = &self.inner.shared;
        if let Some(error) = shared.ended.lock().unwrap().clone() {
            return Err(error);
        }
        shared.track(run);
        self.inner
            .commands
            .send(command)
            .map_err(|_| shared.ended())
    }
}
