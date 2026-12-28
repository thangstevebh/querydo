//! The session's actor: one task owning the driver session, running commands in order. An open
//! execution keeps the actor in [`Open`] until its last result set is read to the end or closed.

use std::collections::HashMap;
use std::future::poll_fn;
use std::io;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::task::Poll;

use qd_core::{Column, DbError, DbKind, Error, Result, Row, TransactionStatus, Value};
use qd_driver::{Execution, Outcome, Session};
use qd_sql::{CellValue, Class, KeyValue, ReadGuard};
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::{MutexGuard, mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until};

use crate::awake::KeepAwake;
use crate::buffer::ResultBuffer;
use crate::edit::{
    Deleting, InsertedRow, Inserting, NewKey, PlannedRow, SaveError, SavePlan, Saved, SavedRow,
    Start,
};
use crate::export::{ExportBatch, ExportError, ExportSummary, RowSink};
use crate::import::{self, ImportError, ImportSummary};
use crate::language;
use crate::run::{CloseReason, Demand, RunShared, RunState, Warning};
use crate::session::Shared;
use crate::transaction::{TransactionEnd, TransactionState};

/// The answer to a request for the next set into a sink: the set and how its export went, or
/// the sink back when there is no next set.
pub(crate) type NextExport =
    std::result::Result<(Arc<RunShared>, Result<ExportSummary, ExportError>), Box<dyn RowSink>>;

pub(crate) enum Command {
    Run {
        run: Arc<RunShared>,
        sql: String,
    },
    /// The `SELECT` of table data, read where it cannot write.
    TableData {
        run: Arc<RunShared>,
        sql: String,
    },
    Export {
        run: Arc<RunShared>,
        sql: String,
        sink: Box<dyn RowSink>,
        reply: oneshot::Sender<Result<ExportSummary, ExportError>>,
        sets: Sets,
        /// Table data written again: read as [`Command::TableData`] is.
        guarded: bool,
    },
    /// The result set after `from`, from the same execution. Never closes the open result of
    /// another statement.
    NextSet {
        from: Arc<RunShared>,
        to: Target,
    },
    Transaction(TxCommand, oneshot::Sender<Result<()>>),
    Save {
        /// For cancel only: no rows go to its buffer.
        run: Arc<RunShared>,
        plan: Box<SavePlan>,
        reply: oneshot::Sender<Result<Saved, SaveError>>,
    },
    Import {
        /// For cancel only: no rows go to its buffer.
        run: Arc<RunShared>,
        job: Box<import::Job>,
        reply: oneshot::Sender<Result<ImportSummary, ImportError>>,
    },
    /// The open transaction was idle for `SessionOptions::idle_rollback`; the actor queues it for
    /// itself.
    IdleRollback,
    Close(oneshot::Sender<Result<()>>),
}

pub(crate) enum TxCommand {
    Commit,
    Rollback,
    SetManualCommit(bool),
}

/// Where the rows of the next result set go.
pub(crate) enum Target {
    Buffer(oneshot::Sender<Option<Arc<RunShared>>>),
    Sink(Box<dyn RowSink>, oneshot::Sender<NextExport>),
}

impl Target {
    fn none(self) {
        match self {
            Self::Buffer(reply) => {
                let _ = reply.send(None);
            }
            Self::Sink(sink, reply) => {
                let _ = reply.send(Err(sink));
            }
        }
    }
}

/// Which result sets of a statement an export writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sets {
    /// The first; the others are reported with [`Warning::MoreResultSets`].
    First,
    /// One at a time: the next waits for [`Command::NextSet`].
    Each,
}

impl Command {
    fn close_reason(&self) -> CloseReason {
        match self {
            Self::Close(_) => CloseReason::ByUser,
            Self::Run { .. }
            | Self::TableData { .. }
            | Self::Export { .. }
            | Self::Transaction(..)
            | Self::Save { .. }
            | Self::Import { .. } => CloseReason::NextStatement,
            Self::IdleRollback => CloseReason::IdleTimeout,
            Self::NextSet { .. } => unreachable!("a request for a next set closes nothing"),
        }
    }

    fn fail(self, error: &Error) {
        match self {
            Self::Run { run, .. } | Self::TableData { run, .. } => {
                run.set(RunState::Failed(error.clone()), None);
            }
            Self::Export { run, reply, .. } => {
                run.set(RunState::Failed(error.clone()), None);
                let _ = reply.send(Err(error.clone().into()));
            }
            Self::NextSet { to, .. } => to.none(),
            Self::Transaction(_, reply) => {
                let _ = reply.send(Err(error.clone()));
            }
            Self::Save { run, reply, .. } => {
                run.set(RunState::Failed(error.clone()), None);
                let _ = reply.send(Err(SaveError::Query(error.clone())));
            }
            Self::Import { run, reply, .. } => {
                run.set(RunState::Failed(error.clone()), None);
                let _ = reply.send(Err(ImportError::Query(error.clone())));
            }
            Self::IdleRollback => {}
            Self::Close(reply) => {
                let _ = reply.send(Ok(()));
            }
        }
    }
}

pub(crate) fn closed() -> Error {
    Error::ConnectionLost {
        message: "the session is closed".to_owned(),
    }
}

pub(crate) enum Step {
    Next(Option<Command>),
    Lost(Error),
    /// Every handle is gone.
    Orphaned,
}

pub(crate) async fn run(
    mut session: Box<dyn Session>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    shared: Arc<Shared>,
) {
    let mut next = None;
    let (error, reply) = loop {
        let command = match next.take() {
            Some(command) => command,
            None => {
                let deadline = shared.transaction.borrow().rolls_back_at;
                let received = tokio::select! {
                    command = commands.recv() => command,
                    () = expire(deadline) => Some(Command::IdleRollback),
                };
                match received {
                    Some(command) => command,
                    None => break (closed(), None),
                }
            }
        };
        let step = match command {
            Command::Run { run, sql } => {
                user_statement(
                    &mut *session,
                    &mut commands,
                    &shared,
                    run,
                    &sql,
                    Consumer::Buffer,
                    None,
                )
                .await
            }
            Command::TableData { run, sql } => {
                let status = shared.transaction.borrow().status;
                user_statement(
                    &mut *session,
                    &mut commands,
                    &shared,
                    run,
                    &sql,
                    Consumer::Buffer,
                    qd_sql::read_guard(status, shared.kind),
                )
                .await
            }
            Command::Export {
                run,
                sql,
                sink,
                reply,
                sets,
                guarded,
            } => {
                let consumer = Consumer::Sink {
                    sink,
                    reply: ExportReply::Statement(reply),
                    sets,
                };
                let status = shared.transaction.borrow().status;
                let guard = guarded
                    .then(|| qd_sql::read_guard(status, shared.kind))
                    .flatten();
                let _awake = KeepAwake::exporting();
                user_statement(
                    &mut *session,
                    &mut commands,
                    &shared,
                    run,
                    &sql,
                    consumer,
                    guard,
                )
                .await
            }
            Command::NextSet { to, .. } => {
                to.none();
                Step::Next(None)
            }
            Command::Transaction(command, reply) => {
                let (result, step) = transaction(&mut *session, &shared, command).await;
                let _ = reply.send(result);
                step
            }
            Command::Save { run, plan, reply } => {
                let (result, step) = save(&mut *session, &shared, &run, &plan).await;
                let _ = reply.send(result);
                step
            }
            Command::Import { run, job, reply } => {
                let started = Instant::now();
                let _awake = KeepAwake::importing();
                let (result, step) = import::run(&mut *session, &shared, &run, *job).await;
                let state = match &result {
                    Err(ImportError::Query(Error::Cancelled)) => RunState::Cancelled,
                    _ => RunState::Done,
                };
                run.set(state, Some(started));
                let _ = reply.send(result);
                step
            }
            Command::IdleRollback => idle_rollback(&mut *session, &shared).await,
            Command::Close(reply) => break (closed(), Some(reply)),
        };
        match step {
            Step::Next(command) => next = command,
            Step::Lost(error) => break (lost(&shared, error), None),
            Step::Orphaned => break (closed(), None),
        }
    };
    shared.end(error.clone());
    commands.close();
    while let Ok(command) = commands.try_recv() {
        command.fail(&error);
    }
    let result = session.close().await;
    if let Some(reply) = reply {
        let _ = reply.send(result);
    }
}

/// Waits out a cancel in flight, then marks the run as waiting on the server. The next cancel waits
/// for the guard.
pub(crate) async fn begin<'a>(
    shared: &'a Shared,
    run: &RunShared,
) -> Result<(Instant, MutexGuard<'a, ()>), RunState> {
    let gate = shared.gate.lock().await;
    if run.cancel_requested() {
        return Err(RunState::Cancelled);
    }
    if run.demand.borrow().close {
        return Err(RunState::Closed(CloseReason::ByUser));
    }
    run.set_busy(true);
    Ok((Instant::now(), gate))
}

/// Starts what goes to the server, then lets a cancel through. A driver forgets the cancel of an
/// earlier statement when it starts the next one: a cancel let in before that would be lost.
pub(crate) async fn launch<T>(gate: MutexGuard<'_, ()>, call: impl Future<Output = T>) -> T {
    let mut call = pin!(call);
    let first = poll_fn(|cx| Poll::Ready(call.as_mut().poll(cx))).await;
    drop(gate);
    match first {
        Poll::Ready(done) => done,
        Poll::Pending => call.await,
    }
}

/// The engine, not the driver, decides a statement was cancelled. A connection lost with a
/// transaction open loses the transaction; a write the server refused on a read-only connection, or
/// in the read-only transaction of table data, says why.
pub(crate) fn query_error(shared: &Shared, run: &RunShared, error: Error) -> Error {
    let error = shared.through_tunnel(error);
    match error {
        Error::ConnectionLost { .. } => match open_statements(shared) {
            Some(statements) => Error::TransactionLost { statements },
            None => error,
        },
        Error::TransactionLost { .. } => error,
        _ if run.cancel_requested() || error == Error::Cancelled => Error::Cancelled,
        Error::Database(db) if shared.driver.refused_write(&db) => {
            if shared.read_only {
                Error::ReadOnlyRefused(db)
            } else if run.guarded.load(Ordering::SeqCst) {
                Error::TableDataRefused(db)
            } else {
                Error::Database(db)
            }
        }
        error => error,
    }
}

fn failed(shared: &Shared, run: &RunShared, error: Error, started: Instant) -> Step {
    let error = query_error(shared, run, error);
    if error == Error::Cancelled {
        run.set(RunState::Cancelled, Some(started));
        return Step::Next(None);
    }
    run.set(RunState::Failed(error.clone()), Some(started));
    match error {
        Error::ConnectionLost { .. } | Error::TransactionLost { .. } => Step::Lost(error),
        _ => Step::Next(None),
    }
}

fn is_lost(error: &Error) -> bool {
    matches!(
        error,
        Error::ConnectionLost { .. } | Error::TransactionLost { .. }
    )
}

/// The statements of the open transaction, if one is open.
fn open_statements(shared: &Shared) -> Option<usize> {
    let state = shared.transaction.borrow();
    state.is_open().then_some(state.statements)
}

/// Why the session ended when the connection dropped; the transaction state says it was lost.
/// Called before a held run, an export's answer, a save's answer or the command that closed an open
/// result goes out, so a handle that sees the error also sees the state, and a command sent after
/// it is refused with the same error instead of being queued to an actor that is stopping. The
/// actor calls it again when it stops, which changes nothing.
pub(crate) fn lost(shared: &Shared, error: Error) -> Error {
    let error = shared.through_tunnel(error);
    let error = match error {
        Error::ConnectionLost { .. } => open_statements(shared)
            .map_or(error, |statements| Error::TransactionLost { statements }),
        error => error,
    };
    if let Error::TransactionLost { statements } = error {
        shared.transaction.send_if_modified(|state| {
            let open = state.is_open();
            if open {
                state.end(TransactionEnd::Lost { statements });
            }
            open
        });
    }
    shared.end(error.clone());
    error
}

/// Runs a statement of the engine's own (`BEGIN`, `COMMIT`, `SET autocommit`) to its end.
pub(crate) async fn simple(session: &mut dyn Session, sql: &str) -> Result<Outcome> {
    let mut execution = session.execute(sql).await?;
    let outcome = execution.outcome().clone();
    execution.close().await?;
    Ok(outcome)
}

/// Not while a cancel request is on its way to the server.
pub(crate) async fn gated(
    session: &mut dyn Session,
    shared: &Shared,
    sql: &str,
) -> Result<Outcome> {
    let _gate = shared.gate.lock().await;
    simple(session, sql).await
}

/// A failed statement of the engine's own: the session ends when the connection is gone.
fn own_failure(shared: &Shared, error: Error) -> (Result<()>, Step) {
    match error {
        Error::ConnectionLost { .. } => {
            let error = lost(shared, error);
            (Err(error.clone()), Step::Lost(error))
        }
        error => (Err(error), Step::Next(None)),
    }
}

/// Ends the transaction state after the engine's own `COMMIT` or `ROLLBACK`.
fn ended(session: &dyn Session, shared: &Shared, end: TransactionEnd) {
    let now = session.transaction_status();
    shared.transaction.send_modify(|state| {
        state.end(end);
        if let Some(now) = now {
            state.status = now;
        }
    });
}

async fn transaction(
    session: &mut dyn Session,
    shared: &Shared,
    command: TxCommand,
) -> (Result<()>, Step) {
    let state = shared.transaction.borrow().clone();
    let statements = state.statements;
    let commit = match command {
        TxCommand::SetManualCommit(on) => {
            if state.is_open() {
                return (Err(Error::TransactionOpen { statements }), Step::Next(None));
            }
            if on != state.manual_commit
                && let Some(sql) = qd_sql::manual_commit(on, shared.kind)
                && let Err(error) = gated(session, shared, sql).await
            {
                return own_failure(shared, error);
            }
            shared.transaction.send_if_modified(|state| {
                let changed = state.manual_commit != on;
                state.manual_commit = on;
                changed
            });
            return (Ok(()), Step::Next(None));
        }
        TxCommand::Commit => true,
        TxCommand::Rollback => false,
    };
    if !state.is_open() {
        return (Ok(()), Step::Next(None));
    }
    let sql = if commit { "COMMIT" } else { "ROLLBACK" };
    match gated(session, shared, sql).await {
        Ok(outcome) => {
            let rolled_back = state.status == TransactionStatus::Failed
                || matches!(&outcome, Outcome::Command { tag: Some(tag), .. } if tag == "ROLLBACK");
            let end = match (commit, rolled_back) {
                (true, false) => TransactionEnd::Committed { statements },
                (true, true) => TransactionEnd::CommitRolledBack { statements },
                (false, _) => TransactionEnd::RolledBack { statements },
            };
            ended(session, shared, end);
            (Ok(()), Step::Next(None))
        }
        Err(error @ Error::ConnectionLost { .. }) => own_failure(shared, error),
        Err(error) => {
            // A COMMIT the server refused (a deferred constraint) rolls the transaction back.
            if session.transaction_status() == Some(TransactionStatus::Idle) {
                ended(session, shared, TransactionEnd::RolledBack { statements });
            }
            (Err(error), Step::Next(None))
        }
    }
}

async fn idle_rollback(session: &mut dyn Session, shared: &Shared) -> Step {
    let state = shared.transaction.borrow().clone();
    let Some(after) = shared.idle_rollback.filter(|_| state.is_open()) else {
        return Step::Next(None);
    };
    match gated(session, shared, "ROLLBACK").await {
        Ok(_) => {
            let statements = state.statements;
            ended(
                session,
                shared,
                TransactionEnd::IdleRollback { statements, after },
            );
            Step::Next(None)
        }
        Err(error) => own_failure(shared, error).1,
    }
}

/// Saves edited cells, new rows and deleted rows: the plan's statements in order, rolled back
/// unless every row saved as planned. The transaction state counts the statements that write.
async fn save(
    session: &mut dyn Session,
    shared: &Shared,
    run: &RunShared,
    plan: &SavePlan,
) -> (Result<Saved, SaveError>, Step) {
    let started = Instant::now();
    let before = shared.transaction.borrow().clone();
    let (result, step) = if Start::for_state(&before) != plan.start {
        (Err(SaveError::Stale), Step::Next(None))
    } else if run.cancel_requested() {
        (Err(SaveError::Query(Error::Cancelled)), Step::Next(None))
    } else {
        match save_rows(session, shared, run, plan).await {
            Ok(stored) => finish_save(session, shared, run, plan, &before, stored).await,
            Err(Stop::Save(error)) => undo_save(session, shared, plan, &before, error).await,
            Err(Stop::Refused { group, error }) => {
                refused(session, shared, run, plan, &before, group, error).await
            }
        }
    };
    let state = match &result {
        Err(SaveError::Query(Error::Cancelled)) => RunState::Cancelled,
        _ => RunState::Done,
    };
    run.set(state, Some(started));
    let result = result.map(|stored| Saved {
        rows: stored.rows,
        inserted: stored.inserted,
        deleted: stored.deleted,
        elapsed: started.elapsed(),
        committed: plan.commits(),
    });
    (result, step)
}

/// What the rows of a save stored, before its transaction ends.
struct Stored {
    rows: Vec<SavedRow>,
    inserted: Vec<InsertedRow>,
    deleted: usize,
}

/// Why the rows of a save stopped.
enum Stop {
    Save(SaveError),
    /// The `DELETE` of a group of rows refused: which row is looked for once the save is rolled
    /// back.
    Refused {
        group: usize,
        error: Box<DbError>,
    },
}

/// `BEGIN` or `SAVEPOINT` ([`SavePlan::opening`]), then the `DELETE`s, the `UPDATE`s and the
/// `INSERT`s; the first row that did not save stops it.
async fn save_rows(
    session: &mut dyn Session,
    shared: &Shared,
    run: &RunShared,
    plan: &SavePlan,
) -> std::result::Result<Stored, Stop> {
    if let Some(opening) = plan.opening() {
        gated(session, shared, opening)
            .await
            .map_err(|error| Stop::Save(SaveError::Query(query_error(shared, run, error))))?;
    }
    let deleted = match &plan.deleting {
        Some(deleting) => delete_rows(session, shared, run, plan, deleting).await?,
        None => 0,
    };
    let rows = update_rows(session, shared, run, plan)
        .await
        .map_err(Stop::Save)?;
    let inserted = match &plan.inserting {
        Some(inserting) => insert_rows(session, shared, run, plan, inserting)
            .await
            .map_err(Stop::Save)?,
        None => Vec::new(),
    };
    Ok(Stored {
        rows,
        inserted,
        deleted,
    })
}

/// Every row to delete read again and compared with the grid before the first `DELETE`, then each
/// group deleted; the server must delete each row marked and no more.
async fn delete_rows(
    session: &mut dyn Session,
    shared: &Shared,
    run: &RunShared,
    plan: &SavePlan,
    deleting: &Deleting,
) -> std::result::Result<usize, Stop> {
    let query = |error: Error| Stop::Save(SaveError::Query(query_error(shared, run, error)));
    for group in &deleting.groups {
        let (_, found) = fetched(session, shared, run, &group.read, usize::MAX)
            .await
            .map_err(query)?;
        let mut by_key: HashMap<Vec<CellValue>, Vec<Vec<CellValue>>> = HashMap::new();
        for values in &found {
            let values = deleting.cell_values(values, plan);
            by_key
                .entry(deleting.key_of(&values))
                .or_default()
                .push(values);
        }
        for row in &deleting.rows[group.rows.clone()] {
            let same = by_key
                .get(&deleting.key_of(&row.values))
                .map_or(&[][..], Vec::as_slice);
            if same.len() != 1 || same[0] != row.values {
                return Err(Stop::Save(SaveError::Changed {
                    row: row.row,
                    key: row.key.clone(),
                    table: plan.name.clone(),
                    matched: same.len() as u64,
                    deleting: true,
                }));
            }
        }
    }
    let mut deleted = 0;
    for (index, group) in deleting.groups.iter().enumerate() {
        let marked = group.rows.len();
        let affected = match fetched(session, shared, run, &group.delete, 0).await {
            Ok((affected, _)) => affected,
            Err(error) => {
                return Err(match query_error(shared, run, error) {
                    Error::Database(error) if marked == 1 => {
                        let row = &deleting.rows[group.rows.start];
                        Stop::Save(SaveError::Database {
                            row: row.row,
                            key: row.key.clone(),
                            error: Box::new(error),
                        })
                    }
                    Error::Database(error) => Stop::Refused {
                        group: index,
                        error: Box::new(error),
                    },
                    error => Stop::Save(SaveError::Query(error)),
                });
            }
        };
        // A row of the group deleted earlier in this save, by a cascade from another row, is
        // not counted; none may be left.
        let short = affected < marked as u64;
        let left = if short {
            fetched(session, shared, run, &group.read, 1)
                .await
                .map_err(query)?
                .1
                .len()
        } else {
            0
        };
        if affected > marked as u64 || left > 0 {
            return Err(Stop::Save(SaveError::DeleteCount {
                rows: marked,
                deleted: affected,
                table: plan.name.clone(),
            }));
        }
        deleted += marked;
    }
    Ok(deleted)
}

/// Each `UPDATE`, then the read back by key.
async fn update_rows(
    session: &mut dyn Session,
    shared: &Shared,
    run: &RunShared,
    plan: &SavePlan,
) -> std::result::Result<Vec<SavedRow>, SaveError> {
    let mut saved = Vec::with_capacity(plan.rows.len());
    for row in &plan.rows {
        let failed = |error: Error| match query_error(shared, run, error) {
            Error::Database(error) => SaveError::Database {
                row: row.row,
                key: row.key.clone(),
                error: Box::new(error),
            },
            error => SaveError::Query(error),
        };
        let (matched, values) = save_row(session, shared, run, row).await.map_err(failed)?;
        if matched != 1 {
            return Err(SaveError::Changed {
                row: row.row,
                key: row.key.clone(),
                table: plan.name.clone(),
                matched,
                deleting: false,
            });
        }
        saved.push(SavedRow {
            row: row.row,
            values: row.columns.iter().copied().zip(values).collect(),
        });
    }
    Ok(saved)
}

/// One `UPDATE`, then the read back: the rows it matched, and the values the server stored.
async fn save_row(
    session: &mut dyn Session,
    shared: &Shared,
    run: &RunShared,
    row: &PlannedRow,
) -> Result<(u64, Vec<Value>)> {
    // A key matches one row; two are enough to know it did not.
    let (matched, _) = fetched(session, shared, run, &row.update, 2).await?;
    if matched != 1 {
        return Ok((matched, Vec::new()));
    }
    let (_, values) = fetched(session, shared, run, &row.reread, 1).await?;
    Ok((matched, values.into_iter().next().unwrap_or_default()))
}

/// Each `INSERT`, then the read back by the key it got, with the table tab's WHERE.
async fn insert_rows(
    session: &mut dyn Session,
    shared: &Shared,
    run: &RunShared,
    plan: &SavePlan,
    inserting: &Inserting,
) -> std::result::Result<Vec<InsertedRow>, SaveError> {
    let mut out = Vec::with_capacity(inserting.rows.len());
    for (new_row, insert) in inserting.rows.iter().enumerate() {
        let failed = |error: Error| match query_error(shared, run, error) {
            Error::Database(error) => SaveError::NewRow {
                new_row,
                error: Box::new(error),
            },
            error => SaveError::Query(error),
        };
        let key = match &insert.key {
            NewKey::Batch(batch) => {
                let (_, rows) = fetched(session, shared, run, batch, 1)
                    .await
                    .map_err(failed)?;
                out.push(inserting.stored(rows.into_iter().next()));
                continue;
            }
            NewKey::Returning => {
                let (_, rows) = fetched(session, shared, run, &insert.insert, 1)
                    .await
                    .map_err(failed)?;
                rows.into_iter().next().map(|row| {
                    row.iter()
                        .enumerate()
                        .map(|(at, value)| {
                            let type_name = inserting.key_type(at);
                            Some(qd_sql::cell_value(
                                Some(value),
                                type_name,
                                plan.exact_floats,
                                plan.kind,
                            ))
                        })
                        .collect::<Vec<_>>()
                })
            }
            NewKey::Typed(values) => {
                fetched(session, shared, run, &insert.insert, 0)
                    .await
                    .map_err(failed)?;
                let mut key = values.clone();
                if key.iter().any(Option::is_none) {
                    let (_, rows) = fetched(session, shared, run, qd_sql::LAST_INSERT_ID, 1)
                        .await
                        .map_err(failed)?;
                    let id = rows
                        .into_iter()
                        .next()
                        .and_then(|row| row.into_iter().next());
                    for (at, value) in key.iter_mut().enumerate() {
                        if value.is_none() {
                            let type_name = inserting.key_type(at);
                            *value = Some(qd_sql::cell_value(
                                id.as_ref(),
                                type_name,
                                plan.exact_floats,
                                plan.kind,
                            ));
                        }
                    }
                }
                Some(key)
            }
            NewKey::Unknown => {
                fetched(session, shared, run, &insert.insert, 0)
                    .await
                    .map_err(failed)?;
                None
            }
        };
        let read = key.and_then(|key| inserting.read_statement(key, plan.kind));
        let row = match read {
            Some(sql) => fetched(session, shared, run, &sql, 1)
                .await
                .map_err(failed)?
                .1
                .into_iter()
                .next(),
            None => None,
        };
        out.push(inserting.stored(row));
    }
    Ok(out)
}

/// A statement of a save, which a cancel reaches: the rows it changed as the server counts them,
/// or the rows it returned, and at most `most` rows of its first result set that has rows. SQL
/// Server's batch of a new row says nothing before its `SELECT`.
async fn fetched(
    session: &mut dyn Session,
    shared: &Shared,
    run: &RunShared,
    sql: &str,
    most: usize,
) -> Result<(u64, Vec<Row>)> {
    let (_, gate) = begin(shared, run).await.map_err(|_| Error::Cancelled)?;
    let result = async {
        let mut execution = launch(gate, session.execute(sql)).await?;
        let mut affected = 0;
        let rows = loop {
            match execution.outcome() {
                Outcome::Command { rows_affected, .. } => {
                    affected += rows_affected.unwrap_or(0);
                    if !execution.may_have_more_results() || !execution.next_result().await? {
                        break Vec::new();
                    }
                }
                Outcome::Rows { .. } => {
                    let mut rows: Vec<Row> = Vec::new();
                    while rows.len() < most {
                        let batch = execution.next_batch((most - rows.len()).min(1_000)).await?;
                        if batch.is_empty() {
                            break;
                        }
                        rows.extend(batch);
                    }
                    affected += rows.len() as u64;
                    break rows;
                }
            }
        };
        execution.close().await?;
        Ok((affected, rows))
    }
    .await;
    run.set_busy(false);
    result
}

/// Rolls the save back, then deletes the group's rows again one half at a time to name the first
/// row the server refuses, and rolls that back too. Nothing of it stays.
async fn refused(
    session: &mut dyn Session,
    shared: &Shared,
    run: &RunShared,
    plan: &SavePlan,
    before: &TransactionState,
    group: usize,
    error: Box<DbError>,
) -> (std::result::Result<Stored, SaveError>, Step) {
    let Some(deleting) = &plan.deleting else {
        return undo_save(session, shared, plan, before, SaveError::Stale).await;
    };
    let whole = SaveError::DeleteRefused {
        rows: deleting.groups[group].rows.len(),
        table: plan.name.clone(),
        error,
    };
    let (result, step) = undo_save(session, shared, plan, before, whole).await;
    if !matches!(step, Step::Next(_)) || run.cancel_requested() {
        return (result, step);
    }
    let found = find_refused(session, shared, run, plan, deleting, group).await;
    for sql in plan.undo() {
        match gated(session, shared, sql).await {
            Ok(_) => {}
            Err(gone @ Error::ConnectionLost { .. }) => return (result, Step::Lost(gone)),
            Err(_) => break,
        }
    }
    after_undo(session, shared, plan, before);
    match found {
        Ok(Some((at, error))) => {
            let row = &deleting.rows[at];
            let error = SaveError::Database {
                row: row.row,
                key: row.key.clone(),
                error,
            };
            (Err(error), step)
        }
        Ok(None) => (result, step),
        Err(Error::Cancelled) => (Err(SaveError::Query(Error::Cancelled)), step),
        Err(gone) if is_lost(&gone) => (result, Step::Lost(lost(shared, gone))),
        Err(_) => (result, step),
    }
}

/// The rows before the group deleted again, then halves of the group until one row is left:
/// a half deleted stays deleted, a half refused is undone to the savepoint. `None` when no row
/// was refused this time.
async fn find_refused(
    session: &mut dyn Session,
    shared: &Shared,
    run: &RunShared,
    plan: &SavePlan,
    deleting: &Deleting,
    group: usize,
) -> Result<Option<(usize, Box<DbError>)>> {
    let opening = match plan.start {
        Start::Begin { .. } => qd_sql::begin(plan.kind),
        Start::Savepoint => &plan.savepoint.set,
    };
    let probe = qd_sql::savepoint("qd_probe", plan.kind);
    let sent = |error: Error| query_error(shared, run, error);
    fetched(session, shared, run, opening, 0)
        .await
        .map_err(sent)?;
    for earlier in &deleting.groups[..group] {
        fetched(session, shared, run, &earlier.delete, 0)
            .await
            .map_err(sent)?;
    }
    let rows = &deleting.groups[group].rows;
    let (mut low, mut high) = (rows.start, rows.end);
    loop {
        let middle = if high - low > 1 {
            low + (high - low) / 2
        } else {
            high
        };
        fetched(session, shared, run, &probe.set, 0)
            .await
            .map_err(sent)?;
        let keys: Vec<Vec<KeyValue>> = deleting.rows[low..middle]
            .iter()
            .map(|row| row.key_values.clone())
            .collect();
        let sql = qd_sql::delete_statement(&deleting.table, &keys, plan.kind);
        match fetched(session, shared, run, &sql, 0).await.map_err(sent) {
            Ok(_) if middle == high => return Ok(None),
            Ok(_) => low = middle,
            Err(Error::Database(error)) if middle - low == 1 => {
                return Ok(Some((low, Box::new(error))));
            }
            Err(Error::Database(_)) => {
                fetched(session, shared, run, &probe.back, 0)
                    .await
                    .map_err(sent)?;
                high = middle;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Every `UPDATE` matched its row: `COMMIT`, `RELEASE SAVEPOINT`, or nothing when the tab commits
/// by hand.
async fn finish_save(
    session: &mut dyn Session,
    shared: &Shared,
    run: &RunShared,
    plan: &SavePlan,
    before: &TransactionState,
    stored: Stored,
) -> (std::result::Result<Stored, SaveError>, Step) {
    let updates = plan.writes();
    if let Some(sql) = plan.closing()
        && let Err(error) = gated(session, shared, sql).await
    {
        let error = SaveError::Query(query_error(shared, run, error));
        return undo_save(session, shared, plan, before, error).await;
    }
    let now = session
        .transaction_status()
        .unwrap_or(TransactionStatus::Active);
    let at = Instant::now();
    match plan.start {
        Start::Begin { commit: true } => {
            ended(
                session,
                shared,
                TransactionEnd::Committed {
                    statements: updates,
                },
            );
        }
        Start::Begin { commit: false } => shared.transaction.send_modify(|state| {
            state.begun(now, at, shared.idle_rollback);
            state.statements = updates;
        }),
        Start::Savepoint => shared.transaction.send_modify(|state| {
            state.statements += updates;
            state.status = now;
            state.touch(at, shared.idle_rollback);
        }),
    }
    (Ok(stored), Step::Next(None))
}

/// Nothing of the save stays: `ROLLBACK`, or back to the savepoint, leaving the user's
/// transaction as it was. A server that rolled the whole transaction back (a MySQL deadlock)
/// ends it.
async fn undo_save(
    session: &mut dyn Session,
    shared: &Shared,
    plan: &SavePlan,
    before: &TransactionState,
    error: SaveError,
) -> (std::result::Result<Stored, SaveError>, Step) {
    // The actor ends the session; the transaction state ends before the save answers.
    if let SaveError::Query(gone) = &error
        && is_lost(gone)
    {
        let gone = lost(shared, gone.clone());
        return (Err(error), Step::Lost(gone));
    }
    for sql in plan.undo() {
        match gated(session, shared, sql).await {
            Ok(_) => {}
            Err(lost @ Error::ConnectionLost { .. }) => return (Err(error), Step::Lost(lost)),
            Err(_) => break,
        }
    }
    after_undo(session, shared, plan, before);
    (Err(error), Step::Next(None))
}

/// The transaction state after the save's own undo: the user's transaction, when one was open,
/// may have ended with it.
fn after_undo(session: &dyn Session, shared: &Shared, plan: &SavePlan, before: &TransactionState) {
    let now = session.transaction_status();
    if plan.start == Start::Savepoint && now == Some(TransactionStatus::Idle) {
        let statements = before.statements;
        ended(session, shared, TransactionEnd::RolledBack { statements });
    } else if let Some(now) = now {
        shared.transaction.send_if_modified(|state| {
            let changed = state.status != now;
            state.status = now;
            changed
        });
    }
}

/// A statement the user sent: in manual commit a transaction opens first if it needs one, and the
/// transaction state follows what the server reports after it. With `guard` it runs in the engine's
/// read-only transaction instead, which ends with its result.
async fn user_statement(
    session: &mut dyn Session,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    shared: &Shared,
    run: Arc<RunShared>,
    sql: &str,
    consumer: Consumer,
    guard: Option<&ReadGuard>,
) -> Step {
    let class = language::classify(sql, shared.kind);
    let guard = guard.filter(|_| !run.cancel_requested());
    let opened = match guard {
        Some(guard) => open_guard(session, shared, &run, guard).await,
        None => begin_for_manual(session, shared, &run, &class).await,
    };
    if let Err(error) = opened {
        let error = query_error(shared, &run, error);
        let step = failed(shared, &run, error.clone(), Instant::now());
        if let Consumer::Sink { reply, .. } = consumer {
            reply.send(&run, Err(error.into()));
        }
        return step;
    }
    let first = Arc::clone(&run);
    first.hold();
    let ran = statement(session, commands, shared, run, sql, Some(&class), consumer).await;
    let step = match guard {
        Some(guard) => close_guard(session, shared, guard, ran.step).await,
        None => ran.step,
    };
    let step = match step {
        // A run that failed with the connection is held; the transaction state ends first.
        Step::Lost(error) => Step::Lost(lost(shared, error)),
        step => {
            if ran.sent && sees_own(session, shared.kind, sql) {
                shared.sees_own.store(true, Ordering::Release);
            }
            if ran.sent
                && let Some(now) = session.transaction_status()
            {
                let failed = matches!(first.final_state(), Some(RunState::Failed(_)));
                shared.transaction.send_if_modified(|state| {
                    let before = state.clone();
                    state.after_statement(
                        &class,
                        failed,
                        ran.counted,
                        now,
                        Instant::now(),
                        shared.idle_rollback,
                    );
                    *state != before
                });
            }
            step
        }
    };
    first.release();
    if let Some(last) = ran.last {
        last.release();
    }
    if let Some(reply) = ran.reply {
        reply.send();
    }
    step
}

/// After `sql` went to the server, the session sees what a new one does not: the statement changes
/// what it sees, or changed the schema in a transaction that is still open.
fn sees_own(session: &dyn Session, kind: DbKind, sql: &str) -> bool {
    language::changes_session_view(sql, kind)
        || (language::changes_schema(sql, kind)
            && session
                .transaction_status()
                .is_some_and(|status| status != TransactionStatus::Idle))
}

struct Ran {
    step: Step,
    /// The statement went to the server.
    sent: bool,
    /// It counts in the open transaction since it went ([`TransactionState::sent`]).
    counted: bool,
    /// The run of the statement's last result set, when it had more than one.
    last: Option<Arc<RunShared>>,
    /// The answer to the export of the statement's last set, held back like the runs.
    reply: Option<Reply>,
}

/// An export's answer, sent once the transaction state follows the statement.
struct Reply {
    reply: ExportReply,
    run: Arc<RunShared>,
    result: Result<ExportSummary, ExportError>,
}

impl Reply {
    fn send(self) {
        self.reply.send(&self.run, self.result);
    }
}

/// In manual commit with no transaction open: the `BEGIN` before a statement that needs one, where
/// the server does not open it by itself.
async fn begin_for_manual(
    session: &mut dyn Session,
    shared: &Shared,
    run: &RunShared,
    class: &Class,
) -> Result<()> {
    let wanted = {
        let state = shared.transaction.borrow();
        state.manual_commit && !state.is_open()
    };
    let Some(begin) = qd_sql::begin_before(class.transaction, shared.kind)
        .filter(|_| wanted && !run.cancel_requested())
    else {
        return Ok(());
    };
    gated(session, shared, begin).await?;
    let now = session
        .transaction_status()
        .unwrap_or(TransactionStatus::Active);
    shared
        .transaction
        .send_modify(|state| state.begun(now, Instant::now(), shared.idle_rollback));
    Ok(())
}

async fn open_guard(
    session: &mut dyn Session,
    shared: &Shared,
    run: &RunShared,
    guard: &ReadGuard,
) -> Result<()> {
    for (sent, sql) in guard.open.iter().enumerate() {
        if let Err(error) = gated(session, shared, sql).await {
            if sent == 0 || is_lost(&error) {
                return Err(error);
            }
            return match close_guard(session, shared, guard, Step::Next(None)).await {
                Step::Lost(lost) => Err(lost),
                _ => Err(error),
            };
        }
    }
    run.guarded.store(true, Ordering::SeqCst);
    Ok(())
}

/// Before the command that closed the result runs. A session that stops needs no end to it.
async fn close_guard(
    session: &mut dyn Session,
    shared: &Shared,
    guard: &ReadGuard,
    step: Step,
) -> Step {
    if !matches!(step, Step::Next(_)) {
        return step;
    }
    for sql in guard.close {
        if let Err(error) = gated(session, shared, sql).await {
            return after_close(shared, Err(error), step);
        }
    }
    step
}

fn after_close(shared: &Shared, closed: Result<()>, step: Step) -> Step {
    match (closed, step) {
        (Err(error @ Error::ConnectionLost { .. }), Step::Next(next)) => {
            let error = lost(shared, error);
            if let Some(command) = next {
                command.fail(&error);
            }
            Step::Lost(error)
        }
        (_, step) => step,
    }
}

/// Where the rows of the set being read go.
enum Consumer {
    Buffer,
    Sink {
        sink: Box<dyn RowSink>,
        reply: ExportReply,
        sets: Sets,
    },
}

enum ExportReply {
    Statement(oneshot::Sender<Result<ExportSummary, ExportError>>),
    Set(oneshot::Sender<NextExport>),
}

impl ExportReply {
    fn send(self, run: &Arc<RunShared>, result: Result<ExportSummary, ExportError>) {
        match self {
            Self::Statement(reply) => {
                let _ = reply.send(result);
            }
            Self::Set(reply) => {
                let _ = reply.send(Ok((Arc::clone(run), result)));
            }
        }
    }
}

async fn statement(
    session: &mut dyn Session,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    shared: &Shared,
    run: Arc<RunShared>,
    sql: &str,
    class: Option<&Class>,
    consumer: Consumer,
) -> Ran {
    let not_sent = |step| Ran {
        step,
        sent: false,
        counted: false,
        last: None,
        reply: None,
    };
    let (started, gate) = match begin(shared, &run).await {
        Ok(begun) => begun,
        Err(state) => {
            match consumer {
                Consumer::Buffer => run.set(state, None),
                Consumer::Sink { reply, .. } => {
                    run.set(RunState::Cancelled, None);
                    reply.send(&run, Err(Error::Cancelled.into()));
                }
            }
            return not_sent(Step::Next(None));
        }
    };
    run.set(RunState::Running, Some(started));
    let mut counted = false;
    if let Some(class) = class {
        shared.transaction.send_if_modified(|state| {
            counted = state.sent(class);
            counted
        });
    }
    let executed = launch(gate, session.execute(sql)).await;
    run.set_busy(false);
    let execution = match executed {
        Ok(execution) => execution,
        Err(error) => {
            // The connection went before the server answered: the statement may never have
            // reached it, so it is not among what the server rolled back.
            if counted && is_lost(&error) {
                shared.transaction.send_modify(TransactionState::unsent);
                counted = false;
            }
            let error = query_error(shared, &run, error);
            let step = failed(shared, &run, error.clone(), started);
            let reply = match consumer {
                Consumer::Sink { reply, .. } => Some(Reply {
                    reply,
                    run,
                    result: Err(error.into()),
                }),
                Consumer::Buffer => None,
            };
            return Ran {
                step,
                sent: true,
                counted,
                last: None,
                reply,
            };
        }
    };
    let mut open = Open {
        execution,
        commands,
        shared,
        last: None,
        reply: None,
    };
    let step = open.sets(Set { run, started }, consumer).await;
    Ran {
        step,
        sent: true,
        counted,
        last: open.last.take(),
        reply: open.reply.take(),
    }
}

/// One result set of the open execution.
struct Set {
    run: Arc<RunShared>,
    started: Instant,
}

/// How a result set ended.
enum After {
    /// The execution is closed.
    Step(Step),
    /// The next set was asked for while rows of this one were left.
    Leave(Target),
    /// Read to the end; the next set waits for [`Command::NextSet`].
    Park,
}

#[derive(Clone, Copy)]
struct Want {
    /// Read until this many rows are loaded.
    target: usize,
    size: usize,
}

struct Open<'a, 's> {
    execution: Box<dyn Execution + 's>,
    commands: &'a mut mpsc::UnboundedReceiver<Command>,
    shared: &'a Shared,
    /// The run of the latest set after the first; held like the first.
    last: Option<Arc<RunShared>>,
    reply: Option<Reply>,
}

impl Open<'_, '_> {
    /// Reads the result sets one after another, each where its request said.
    async fn sets(&mut self, mut set: Set, mut consumer: Consumer) -> Step {
        loop {
            let outcome = self.execution.outcome().clone();
            set.run
                .set_outcome(outcome.clone(), self.execution.may_have_more_results());
            let after = match consumer {
                Consumer::Buffer => self.read(&set, outcome).await,
                Consumer::Sink { sink, reply, sets } => {
                    let (after, result) = self.export(&set, outcome, sink, sets).await;
                    if matches!(after, After::Step(_)) {
                        self.reply = Some(Reply {
                            reply,
                            run: Arc::clone(&set.run),
                            result,
                        });
                    } else {
                        reply.send(&set.run, result);
                    }
                    after
                }
            };
            let to = match after {
                After::Step(step) => return step,
                After::Leave(to) => match self.leave(&set).await {
                    Ok(()) => to,
                    Err(step) => {
                        to.none();
                        return step;
                    }
                },
                After::Park => match self.park(&set).await {
                    Ok(to) => to,
                    Err(step) => return step,
                },
            };
            let run = Arc::new(RunShared::new(
                ResultBuffer::new(Arc::clone(&self.shared.budget)),
                set.run.set_number + 1,
            ));
            self.shared.track(&run);
            run.hold();
            self.last = Some(Arc::clone(&run));
            consumer = match to {
                Target::Buffer(reply) => {
                    let _ = reply.send(Some(Arc::clone(&run)));
                    Consumer::Buffer
                }
                Target::Sink(sink, reply) => Consumer::Sink {
                    sink,
                    reply: ExportReply::Set(reply),
                    sets: Sets::Each,
                },
            };
            let started = Instant::now();
            run.set(RunState::Running, Some(started));
            set = Set { run, started };
        }
    }

    async fn read(&mut self, set: &Set, outcome: Outcome) -> After {
        let Outcome::Rows { columns } = outcome else {
            // Even after a cancel: the server did run it, and the tag says what changed.
            return self.finish(set).await;
        };
        set.run.buffer.set_columns(columns);
        let first = self.shared.settings.first_batch;
        let mut want = Want {
            target: first,
            size: first,
        };
        let mut demand = set.run.demand.subscribe();
        loop {
            if let Some(after) = self.fill(set, want).await {
                return after;
            }
            set.run.wait();
            match self.idle(set, &mut demand).await {
                Ok(next) => {
                    set.run.work();
                    want = next;
                }
                Err(after) => return after,
            }
        }
    }

    /// Reads batches until `want.target` rows are loaded; `Some` when the set ended.
    async fn fill(&mut self, set: &Set, mut want: Want) -> Option<After> {
        let settings = &self.shared.settings;
        let run = &set.run;
        // Only between full batches: the first batch and the check for the end always finish.
        let mut may_stop = false;
        loop {
            if may_stop {
                if run.demand.borrow().close {
                    let state = RunState::Closed(CloseReason::ByUser);
                    return Some(After::Step(self.end(set, state, None).await));
                }
                loop {
                    match self.commands.try_recv() {
                        Ok(Command::NextSet { from, to }) if Arc::ptr_eq(&from, run) => {
                            return Some(After::Leave(to));
                        }
                        Ok(Command::NextSet { to, .. }) => to.none(),
                        Ok(command) => {
                            let state = RunState::Closed(command.close_reason());
                            return Some(After::Step(self.end(set, state, Some(command)).await));
                        }
                        Err(TryRecvError::Disconnected) => {
                            return Some(After::Step(self.orphaned(set).await));
                        }
                        Err(TryRecvError::Empty) => break,
                    }
                }
            }
            run.set_busy(true);
            if run.cancel_requested() {
                run.set_busy(false);
                return Some(After::Step(self.end(set, RunState::Cancelled, None).await));
            }
            let fetched = self.execution.next_batch(want.size).await;
            run.set_busy(false);
            let batch = match fetched {
                Ok(batch) => batch,
                Err(error) => return Some(After::Step(self.fail(set, error).await)),
            };
            if run.cancel_requested() {
                return Some(After::Step(self.end(set, RunState::Cancelled, None).await));
            }
            if batch.is_empty() {
                return Some(self.finish(set).await);
            }
            // A short batch usually means the end; asking again costs no round trip then.
            let short = batch.len() < want.size;
            may_stop = !short;
            if let Some(cap) = run.buffer.push(batch) {
                let state = RunState::CapReached(cap);
                return Some(After::Step(self.end(set, state, None).await));
            }
            run.set(RunState::Reading, Some(set.started));
            let demand = *run.demand.borrow();
            if demand.all {
                want = Want {
                    target: usize::MAX,
                    size: settings.bulk_batch,
                };
            } else if demand.to > want.target {
                want = Want {
                    target: demand.to,
                    size: want.size.max(settings.fetch_batch),
                };
            }
            if !short && run.buffer.len() >= want.target {
                return None;
            }
        }
    }

    /// Holds the open set until the grid wants more rows (`Ok`), or it ends (`Err`).
    async fn idle(
        &mut self,
        set: &Set,
        demand: &mut watch::Receiver<Demand>,
    ) -> Result<Want, After> {
        let settings = &self.shared.settings;
        let limit = self.shared.idle_close;
        let mut deadline = limit.map(|limit| Instant::now() + limit);
        let mut rollback = self.touch_transaction();
        loop {
            tokio::select! {
                command = self.commands.recv() => match command {
                    Some(Command::NextSet { from, to }) if Arc::ptr_eq(&from, &set.run) => {
                        return Err(After::Leave(to));
                    }
                    Some(Command::NextSet { to, .. }) => to.none(),
                    Some(command) => {
                        let state = RunState::Closed(command.close_reason());
                        return Err(After::Step(self.end(set, state, Some(command)).await));
                    }
                    None => return Err(After::Step(self.orphaned(set).await)),
                },
                _ = demand.changed() => {
                    let wanted = *demand.borrow_and_update();
                    if wanted.close || set.run.cancel_requested() {
                        let state = RunState::Closed(CloseReason::ByUser);
                        return Err(After::Step(self.end(set, state, None).await));
                    }
                    if wanted.all {
                        return Ok(Want { target: usize::MAX, size: settings.bulk_batch });
                    }
                    if wanted.to > set.run.buffer.len() {
                        return Ok(Want { target: wanted.to, size: settings.fetch_batch });
                    }
                    deadline = limit.map(|limit| Instant::now() + limit);
                    rollback = self.touch_transaction();
                }
                () = expire(deadline) => {
                    let state = RunState::Closed(CloseReason::IdleTimeout);
                    return Err(After::Step(self.end(set, state, None).await));
                }
                () = expire(rollback) => {
                    let state = RunState::Closed(CloseReason::IdleTimeout);
                    let next = Some(Command::IdleRollback);
                    return Err(After::Step(self.end(set, state, next).await));
                }
            }
        }
    }

    /// After the last row of a set: is another one next?
    async fn finish(&mut self, set: &Set) -> After {
        if set.run.cancel_requested() || !self.execution.may_have_more_results() {
            return After::Step(self.end(set, RunState::Done, None).await);
        }
        match self.execution.next_result().await {
            Ok(true) => {
                set.run.park(set.started);
                After::Park
            }
            Ok(false) => After::Step(self.end(set, RunState::Done, None).await),
            Err(error) => After::Step(self.fail(set, error).await),
        }
    }

    /// Reads away the rows left of a set to reach the next one; MySQL has no other way.
    async fn leave(&mut self, set: &Set) -> Result<(), Step> {
        let run = &set.run;
        let left = RunState::Closed(CloseReason::NextResultSet);
        run.set_busy(true);
        if run.cancel_requested() {
            run.set_busy(false);
            let state = RunState::Closed(CloseReason::ByUser);
            return Err(self.end(set, state, None).await);
        }
        let moved = self.execution.next_result().await;
        run.set_busy(false);
        match moved {
            Ok(true) => {
                run.set(left, Some(set.started));
                Ok(())
            }
            Ok(false) => Err(self.end(set, left, None).await),
            Err(error) => Err(self.fail(set, error).await),
        }
    }

    /// Holds a set read to the end until its next set is asked for (`Ok`). A new statement,
    /// a cancel, closing the set and the idle limit close the execution (`Err`).
    async fn park(&mut self, set: &Set) -> Result<Target, Step> {
        let mut demand = set.run.demand.subscribe();
        let deadline = self.shared.idle_close.map(|limit| Instant::now() + limit);
        let rollback = self.touch_transaction();
        loop {
            tokio::select! {
                command = self.commands.recv() => match command {
                    Some(Command::NextSet { from, to }) if Arc::ptr_eq(&from, &set.run) => {
                        set.run.unpark();
                        return Ok(to);
                    }
                    Some(Command::NextSet { to, .. }) => to.none(),
                    Some(command) => {
                        return Err(self.close_parked(set, Step::Next(Some(command))).await);
                    }
                    None => return Err(self.close_parked(set, Step::Orphaned).await),
                },
                _ = demand.changed() => {
                    let wanted = *demand.borrow_and_update();
                    if wanted.close || set.run.cancel_requested() {
                        return Err(self.close_parked(set, Step::Next(None)).await);
                    }
                }
                () = expire(deadline) => {
                    return Err(self.close_parked(set, Step::Next(None)).await);
                }
                () = expire(rollback) => {
                    let next = Step::Next(Some(Command::IdleRollback));
                    return Err(self.close_parked(set, next).await);
                }
            }
        }
    }

    /// Reading the open result counts as activity of an open transaction; returns when it rolls
    /// back if nothing more happens.
    fn touch_transaction(&self) -> Option<Instant> {
        let shared = self.shared;
        let mut deadline = None;
        shared.transaction.send_if_modified(|state| {
            if !state.is_open() {
                return false;
            }
            state.touch(Instant::now(), shared.idle_rollback);
            deadline = state.rolls_back_at;
            true
        });
        deadline
    }

    async fn close_parked(&mut self, set: &Set, step: Step) -> Step {
        let closed = self.execution.close().await;
        set.run.unpark();
        after_close(self.shared, closed, step)
    }

    /// Closes the execution, then sets the final state.
    async fn end(&mut self, set: &Set, state: RunState, next: Option<Command>) -> Step {
        let closed = self.execution.close().await;
        set.run.set(state, Some(set.started));
        after_close(self.shared, closed, Step::Next(next))
    }

    async fn fail(&mut self, set: &Set, error: Error) -> Step {
        let closed = self.execution.close().await;
        after_close(
            self.shared,
            closed,
            failed(self.shared, &set.run, error, set.started),
        )
    }

    async fn orphaned(&mut self, set: &Set) -> Step {
        let state = RunState::Closed(CloseReason::ByUser);
        match self.end(set, state, None).await {
            Step::Lost(error) => Step::Lost(error),
            Step::Next(_) | Step::Orphaned => Step::Orphaned,
        }
    }

    /// Streams the set to `sink`; its rows never enter a buffer.
    async fn export(
        &mut self,
        set: &Set,
        outcome: Outcome,
        sink: Box<dyn RowSink>,
        sets: Sets,
    ) -> (After, Result<ExportSummary, ExportError>) {
        let run = &*set.run;
        let mut rows = 0u64;
        let mut warnings = Vec::new();
        let (stopped, written, parked) = match &outcome {
            // The sink is not called for a statement without rows.
            Outcome::Command { .. } => match self.next_after_export(set, sets, &mut warnings).await
            {
                Ok(parked) => (None, Ok(()), parked),
                Err(error) => (Some(error), Ok(()), false),
            },
            Outcome::Rows { columns } => {
                self.stream(set, columns, sink, sets, &mut rows, &mut warnings)
                    .await
            }
        };
        let summary = ExportSummary {
            outcome,
            rows,
            elapsed: set.started.elapsed(),
            warnings,
        };
        if parked && stopped.is_none() && written.is_ok() {
            run.park(set.started);
            return (After::Park, Ok(summary));
        }
        let closed = self.execution.close().await;
        let (step, result) = match (stopped, written) {
            (Some(error), _) => (
                failed(self.shared, run, error.clone(), set.started),
                Err(error.into()),
            ),
            (None, Err(error)) => {
                run.set(RunState::Done, Some(set.started));
                (Step::Next(None), Err(ExportError::Write(error)))
            }
            (None, Ok(())) => {
                run.set(RunState::Done, Some(set.started));
                (Step::Next(None), Ok(summary))
            }
        };
        (After::Step(after_close(self.shared, closed, step)), result)
    }

    /// Returns why the read stopped early, how the writing went, and whether the next set
    /// waits.
    async fn stream(
        &mut self,
        set: &Set,
        columns: &[Column],
        sink: Box<dyn RowSink>,
        sets: Sets,
        rows: &mut u64,
        warnings: &mut Vec<Warning>,
    ) -> (Option<Error>, io::Result<()>, bool) {
        let run = &*set.run;
        // Capacity 1: the next batch is read while the writer writes this one, and no more than
        // that is held.
        let (batches, receiver) = mpsc::channel(1);
        let columns = columns.to_vec();
        let writer = tokio::task::spawn_blocking(move || write(sink, &columns, receiver));
        let mut ended = false;
        let mut size = ExportBatch::new(self.shared.settings.bulk_batch);
        let stopped = loop {
            run.set_busy(true);
            if run.cancel_requested() {
                run.set_busy(false);
                break Some(Error::Cancelled);
            }
            let fetched = self.execution.next_batch(size.size()).await;
            run.set_busy(false);
            match fetched {
                Err(error) => break Some(query_error(self.shared, run, error)),
                Ok(_) if run.cancel_requested() => break Some(Error::Cancelled),
                Ok(batch) if batch.is_empty() => {
                    ended = true;
                    break None;
                }
                Ok(batch) => {
                    *rows += batch.len() as u64;
                    size.read(&batch);
                    if batches.send(Batch::Rows(batch)).await.is_err() {
                        break None;
                    }
                }
            }
        };
        // Not after a failed write: the driver would read the rest of the set for nothing.
        let (stopped, parked) = if ended {
            match self.next_after_export(set, sets, warnings).await {
                Ok(parked) => (None, parked),
                Err(error) => (Some(error), false),
            }
        } else {
            (stopped, false)
        };
        if stopped.is_none() {
            let _ = batches.send(Batch::End).await;
        }
        drop(batches);
        let written = match writer.await {
            Ok(written) => written,
            Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
            Err(error) => Err(io::Error::other(error)),
        };
        (stopped, written, parked)
    }

    /// After the last row of an exported set: whether the next set waits for
    /// [`Command::NextSet`]. With [`Sets::First`] it never does, and is reported instead.
    async fn next_after_export(
        &mut self,
        set: &Set,
        sets: Sets,
        warnings: &mut Vec<Warning>,
    ) -> Result<bool> {
        if set.run.cancel_requested() || !self.execution.may_have_more_results() {
            return Ok(false);
        }
        let more = self
            .execution
            .next_result()
            .await
            .map_err(|error| query_error(self.shared, &set.run, error))?;
        if more && sets == Sets::First {
            set.run.warn(Warning::MoreResultSets);
            warnings.push(Warning::MoreResultSets);
            return Ok(false);
        }
        Ok(more)
    }
}

async fn expire(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

pub(crate) enum Batch<T = Vec<Row>> {
    Rows(T),
    End,
}

pub(crate) fn write(
    mut sink: Box<dyn RowSink>,
    columns: &[Column],
    mut batches: mpsc::Receiver<Batch>,
) -> io::Result<()> {
    sink.begin(columns)?;
    while let Some(batch) = batches.blocking_recv() {
        match batch {
            Batch::Rows(rows) => sink.rows(&rows)?,
            Batch::End => return sink.finish(),
        }
    }
    Ok(())
}

/// When a run, an export or a save says the connection was lost, the transaction state already says
/// the transaction went with it. The actor's steps run here one by one, so what a caller would see
/// is checked at the point the actor publishes it; a handle on another thread could otherwise look
/// in between.
#[cfg(test)]
mod tests {
    use qd_core::ConnectionConfig;
    use qd_driver::Driver;
    use qd_driver::testing::FakeDriver;
    use tokio::sync::oneshot::error::TryRecvError as Unanswered;

    use super::*;
    use crate::buffer::Budget;
    use crate::{SessionOptions, Settings};

    /// A fake PostgreSQL session in manual commit, and the state its actor would share.
    async fn fake_session() -> (Box<dyn Session>, Shared) {
        let kind = DbKind::Postgres;
        let driver = Arc::new(FakeDriver::new(kind));
        let session = driver
            .connect(&ConnectionConfig::new(kind), None)
            .await
            .unwrap();
        let settings = Settings::default();
        let options = SessionOptions {
            idle_close: None,
            confirm: false,
            manual_commit: true,
            idle_rollback: None,
        };
        let budget = Arc::new(Budget::engine(settings.app_memory_cap));
        let shared = Shared::new(&*session, driver, false, settings, &options, budget);
        (session, shared)
    }

    fn new_run(shared: &Shared) -> Arc<RunShared> {
        Arc::new(RunShared::new(
            ResultBuffer::new(Arc::clone(&shared.budget)),
            1,
        ))
    }

    /// What a watcher of the run sees: nothing final while the actor holds it back.
    fn published(run: &RunShared) -> Option<RunState> {
        let status = run.status.borrow();
        status.state.is_final().then(|| status.state.clone())
    }

    fn ended(shared: &Shared) -> Option<TransactionEnd> {
        shared.transaction.borrow().ended.clone()
    }

    async fn run_sql(
        session: &mut dyn Session,
        shared: &Shared,
        sql: &str,
    ) -> (Arc<RunShared>, Step) {
        let (_commands, mut receiver) = mpsc::unbounded_channel();
        let run = new_run(shared);
        let step = user_statement(
            session,
            &mut receiver,
            shared,
            Arc::clone(&run),
            sql,
            Consumer::Buffer,
            None,
        )
        .await;
        (run, step)
    }

    type Answer = oneshot::Receiver<Result<ExportSummary, ExportError>>;

    fn export_to(sink: Box<dyn RowSink>) -> (Consumer, Answer) {
        let (reply, answer) = oneshot::channel();
        let consumer = Consumer::Sink {
            sink,
            reply: ExportReply::Statement(reply),
            sets: Sets::First,
        };
        (consumer, answer)
    }

    async fn export_sql(session: &mut dyn Session, shared: &Shared, sql: &str) -> (Answer, Step) {
        let (_commands, mut receiver) = mpsc::unbounded_channel();
        let (consumer, answer) = export_to(Box::new(Discard));
        let run = new_run(shared);
        let step = user_statement(session, &mut receiver, shared, run, sql, consumer, None).await;
        (answer, step)
    }

    struct Discard;

    impl RowSink for Discard {
        fn begin(&mut self, _: &[Column]) -> io::Result<()> {
            Ok(())
        }

        fn rows(&mut self, _: &[Row]) -> io::Result<()> {
            Ok(())
        }

        fn finish(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// `BEGIN`, then an `INSERT`: the statements of the open transaction.
    async fn open_transaction(session: &mut dyn Session, shared: &Shared) -> usize {
        let (run, step) = run_sql(session, shared, "insert into t values (1)").await;
        assert!(matches!(step, Step::Next(None)));
        assert_eq!(published(&run), Some(RunState::Done));
        let state = shared.transaction.borrow();
        assert!(state.is_open(), "{state:?}");
        state.statements
    }

    fn is_lost(step: &Step, statements: usize) -> bool {
        matches!(step, Step::Lost(error) if *error == Error::TransactionLost { statements })
    }

    /// One row of `t`, saved with the fake command `update`.
    fn save_plan(update: &str) -> SavePlan {
        SavePlan {
            kind: DbKind::Postgres,
            exact_floats: true,
            table: "t".to_owned(),
            name: "t".to_owned(),
            start: Start::Savepoint,
            savepoint: qd_sql::savepoint("qd_edit", DbKind::Postgres),
            rows: vec![PlannedRow {
                row: 0,
                key: "n 1".to_owned(),
                update: update.to_owned(),
                reread: "rows 1".to_owned(),
                columns: vec![0],
            }],
            deleting: None,
            inserting: None,
        }
    }

    /// A command that came while a result was open, and what it hears back.
    enum Came {
        Run(Arc<RunShared>),
        Export(Arc<RunShared>, Answer),
        Commit(oneshot::Receiver<Result<()>>),
        Save(Arc<RunShared>, oneshot::Receiver<Result<Saved, SaveError>>),
    }

    fn came(shared: &Shared, kind: usize) -> (Command, Came) {
        let run = new_run(shared);
        match kind {
            0 => {
                let sql = "rows 1".to_owned();
                let command = Command::Run {
                    run: Arc::clone(&run),
                    sql,
                };
                (command, Came::Run(run))
            }
            1 => {
                let (reply, answer) = oneshot::channel();
                let command = Command::Export {
                    run: Arc::clone(&run),
                    sql: "rows 1".to_owned(),
                    sink: Box::new(Discard),
                    reply,
                    sets: Sets::First,
                    guarded: false,
                };
                (command, Came::Export(run, answer))
            }
            2 => {
                let (reply, answer) = oneshot::channel();
                let command = Command::Transaction(TxCommand::Commit, reply);
                (command, Came::Commit(answer))
            }
            _ => {
                let (reply, answer) = oneshot::channel();
                let command = Command::Save {
                    run: Arc::clone(&run),
                    plan: Box::new(save_plan("update 1")),
                    reply,
                };
                (command, Came::Save(run, answer))
            }
        }
    }

    /// A statement that lost the connection before the server answered may never have reached
    /// it, so the transaction lost does not count it; one that was reading its rows does.
    #[tokio::test]
    async fn a_statement_that_loses_the_connection_ends_the_transaction_first() {
        for (sql, counts) in [("lose_connection", 0), ("rows 5 lose_after 3", 1)] {
            let (mut session, shared) = fake_session().await;
            let statements = open_transaction(&mut *session, &shared).await + counts;
            let (run, step) = run_sql(&mut *session, &shared, sql).await;
            let lost = Error::TransactionLost { statements };
            assert!(is_lost(&step, statements), "{sql}");
            assert_eq!(published(&run), Some(RunState::Failed(lost)), "{sql}");
            assert_eq!(
                ended(&shared),
                Some(TransactionEnd::Lost { statements }),
                "{sql}"
            );
        }
    }

    #[tokio::test]
    async fn a_result_that_loses_the_connection_on_close_ends_the_transaction_first() {
        let (mut session, shared) = fake_session().await;
        let statements = open_transaction(&mut *session, &shared).await + 1;
        let (run, step) = run_sql(&mut *session, &shared, "rows 1 lose_on_close").await;
        assert!(is_lost(&step, statements));
        // The statement ran; the transaction went when its result was closed.
        assert_eq!(published(&run), Some(RunState::Done));
        assert_eq!(ended(&shared), Some(TransactionEnd::Lost { statements }));
    }

    #[tokio::test]
    async fn an_export_that_loses_the_connection_says_the_transaction_was_lost() {
        for (sql, counts) in [
            ("lose_connection", 0),
            ("rows 5 lose_after 3", 1),
            ("rows 1 lose_on_close", 1),
        ] {
            let (mut session, shared) = fake_session().await;
            let statements = open_transaction(&mut *session, &shared).await + counts;
            let (mut answer, step) = export_sql(&mut *session, &shared, sql).await;
            assert!(is_lost(&step, statements), "{sql}");
            let answered = answer.try_recv().expect("answered");
            match sql {
                "rows 1 lose_on_close" => assert!(answered.is_ok(), "{answered:?}"),
                _ => assert!(
                    matches!(
                        &answered,
                        Err(ExportError::Query(error))
                            if *error == Error::TransactionLost { statements }
                    ),
                    "{sql}: {answered:?}"
                ),
            }
            assert_eq!(
                ended(&shared),
                Some(TransactionEnd::Lost { statements }),
                "{sql}"
            );
        }
    }

    #[tokio::test]
    async fn a_save_that_loses_the_connection_ends_the_transaction_first() {
        let (mut session, shared) = fake_session().await;
        let statements = open_transaction(&mut *session, &shared).await;
        let plan = save_plan("lose_connection");
        let (result, step) = save(&mut *session, &shared, &new_run(&shared), &plan).await;
        assert!(is_lost(&step, statements));
        assert!(
            matches!(
                &result,
                Err(SaveError::Query(error)) if *error == Error::TransactionLost { statements }
            ),
            "{result:?}"
        );
        assert_eq!(ended(&shared), Some(TransactionEnd::Lost { statements }));
    }

    /// As a run is held back until the transaction state follows its statement, so is the
    /// answer to an export: `statement` leaves it to `user_statement`.
    #[tokio::test]
    async fn an_export_is_answered_after_the_transaction_state_follows_its_statement() {
        for (sql, status) in [
            ("rows 2", TransactionStatus::Active),
            ("nope", TransactionStatus::Failed),
        ] {
            let (mut session, shared) = fake_session().await;
            open_transaction(&mut *session, &shared).await;
            let (_commands, mut receiver) = mpsc::unbounded_channel();
            let (consumer, mut answer) = export_to(Box::new(Discard));
            let run = new_run(&shared);
            let ran = statement(
                &mut *session,
                &mut receiver,
                &shared,
                run,
                sql,
                None,
                consumer,
            )
            .await;
            assert!(
                matches!(answer.try_recv(), Err(Unanswered::Empty)),
                "{sql}: answered before the transaction state"
            );
            assert!(ran.reply.is_some(), "{sql}");
            drop(ran);

            // The whole step answers, and by then the state follows the statement.
            let (mut session, shared) = fake_session().await;
            let statements = open_transaction(&mut *session, &shared).await;
            let (mut answer, step) = export_sql(&mut *session, &shared, sql).await;
            assert!(matches!(step, Step::Next(None)), "{sql}");
            assert!(answer.try_recv().is_ok(), "{sql}");
            let state = shared.transaction.borrow();
            assert_eq!(state.status, status, "{sql}");
            assert_eq!(state.statements, statements + 1, "{sql}");
        }
    }

    /// A command that comes while a result is open closes it first. When the close finds the
    /// connection gone, the command hears the transaction was lost, as the actor's later
    /// commands do.
    #[tokio::test]
    async fn a_command_that_closes_an_open_result_hears_the_transaction_was_lost() {
        // Read in part, and read to the end with the next set waiting.
        for sql in ["rows 500 lose_on_close", "results 1 1 lose_on_close"] {
            for kind in 0..4 {
                let (mut session, shared) = fake_session().await;
                let statements = open_transaction(&mut *session, &shared).await + 1;
                let (commands, mut receiver) = mpsc::unbounded_channel();
                let (command, came) = came(&shared, kind);
                commands.send(command).ok().unwrap();
                let run = new_run(&shared);
                let step = user_statement(
                    &mut *session,
                    &mut receiver,
                    &shared,
                    run,
                    sql,
                    Consumer::Buffer,
                    None,
                )
                .await;
                let lost = Error::TransactionLost { statements };
                assert!(is_lost(&step, statements), "{sql}, {kind}");
                assert_eq!(
                    ended(&shared),
                    Some(TransactionEnd::Lost { statements }),
                    "{sql}, {kind}"
                );
                let failed = Some(RunState::Failed(lost.clone()));
                match came {
                    Came::Run(run) => assert_eq!(published(&run), failed, "{sql}"),
                    Came::Export(run, mut answer) => {
                        assert_eq!(published(&run), failed, "{sql}");
                        let answered = answer.try_recv().expect("answered");
                        assert!(
                            matches!(&answered, Err(ExportError::Query(error)) if *error == lost),
                            "{sql}: {answered:?}"
                        );
                    }
                    Came::Commit(mut answer) => {
                        assert_eq!(answer.try_recv(), Ok(Err(lost)), "{sql}");
                    }
                    Came::Save(run, mut answer) => {
                        assert_eq!(published(&run), failed, "{sql}");
                        let answered = answer.try_recv().expect("answered");
                        assert!(
                            matches!(&answered, Err(SaveError::Query(error)) if *error == lost),
                            "{sql}: {answered:?}"
                        );
                    }
                }
            }
        }
    }
}
