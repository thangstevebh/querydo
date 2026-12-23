//! A database read through requests of its own instead of statements: Qdrant. One small actor per
//! handle, without transactions, safety checks or result sets after the first; reads fill the same
//! [`Run`] and [`ResultBuffer`](crate::ResultBuffer) as a statement, so the grid and export take
//! them as they are.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use qd_core::{
    CollectionInfo, Error, FormFilter, MapQuery, NotForm, Point, PointFilter, PointId, PointMap,
    PointQuery, Result, ServerInfo, Similar, TextMatch, Value,
};
use qd_driver::{Canceller, Execution, Outcome, PointDriver, PointSession};
use qd_tunnel::Tunnel;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use crate::Settings;
use crate::actor::{Batch, write};
use crate::awake::KeepAwake;
use crate::buffer::{Budget, ResultBuffer};
use crate::export::{ExportBatch, ExportError, ExportSummary, RowSink};
use crate::run::{CloseReason, Demand, Run, RunShared, RunState};
use crate::visualize::{self, GraphShape, MapReply, MapRun, PointGraph, SimilarPoint};

type Reply<T> = oneshot::Sender<Result<T>>;

enum Command {
    Collections(Reply<Vec<String>>),
    Collection(String, Reply<CollectionInfo>),
    Count(String, Option<PointFilter>, Reply<u64>),
    LeftOut(Box<(CollectionInfo, PointQuery)>, Reply<u64>),
    Point(String, PointId, bool, Reply<Option<Point>>),
    Read(Box<(CollectionInfo, PointQuery)>, Arc<RunShared>),
    Export(
        Box<(CollectionInfo, PointQuery)>,
        Arc<RunShared>,
        Box<dyn RowSink>,
        oneshot::Sender<Result<ExportSummary, ExportError>>,
    ),
    Map(Box<(CollectionInfo, MapQuery)>, MapReply),
    Similar(Box<(CollectionInfo, PointQuery)>, Reply<Vec<SimilarPoint>>),
    Close(Reply<()>),
}

impl Command {
    fn close_reason(&self) -> CloseReason {
        match self {
            Self::Close(_) => CloseReason::ByUser,
            _ => CloseReason::NextStatement,
        }
    }
}

/// One connection, one request at a time, like a session: a request closes the read before it
/// (`Closed(NextStatement)`), so a shell opens one handle per tab and one for its tree. A read left
/// open is not closed after a while: the server keeps nothing between pages. Clones share the
/// connection.
#[derive(Clone)]
pub struct PointsHandle {
    inner: Arc<Inner>,
}

struct Inner {
    commands: mpsc::UnboundedSender<Command>,
    canceller: Arc<dyn Canceller>,
    driver: Arc<dyn PointDriver>,
    server: ServerInfo,
    budget: Arc<Budget>,
    /// The read or export under way, so a cancel reaches it.
    current: Mutex<Weak<RunShared>>,
    /// The stop of the map or graph asked last, so a cancel reaches its placing too.
    placing: Mutex<Weak<AtomicBool>>,
}

impl PointsHandle {
    pub(crate) fn start(
        session: Box<dyn PointSession>,
        driver: Arc<dyn PointDriver>,
        settings: Settings,
        engine_budget: Arc<Budget>,
        tunnel: Option<Tunnel>,
    ) -> Self {
        let (commands, receiver) = mpsc::unbounded_channel();
        let inner = Arc::new(Inner {
            commands,
            canceller: session.canceller(),
            server: session.server().clone(),
            budget: Arc::new(Budget::session(settings.memory_cap, engine_budget)),
            driver,
            current: Mutex::new(Weak::new()),
            placing: Mutex::new(Weak::new()),
        });
        tokio::spawn(actor(session, receiver, settings, tunnel));
        Self { inner }
    }

    pub fn server(&self) -> &ServerInfo {
        &self.inner.server
    }

    /// Names, sorted byte by byte.
    pub async fn collections(&self) -> Result<Vec<String>> {
        self.ask(Command::Collections).await
    }

    pub async fn collection(&self, name: &str) -> Result<CollectionInfo> {
        let name = name.to_owned();
        self.ask(|reply| Command::Collection(name, reply)).await
    }

    /// Exactly, with the filter.
    pub async fn count(&self, collection: &str, filter: Option<PointFilter>) -> Result<u64> {
        let collection = collection.to_owned();
        self.ask(|reply| Command::Count(collection, filter, reply))
            .await
    }

    /// Points the filter keeps that sorting by the query's key leaves out.
    pub async fn left_out(&self, info: CollectionInfo, query: PointQuery) -> Result<u64> {
        self.ask(|reply| Command::LeftOut(Box::new((info, query)), reply))
            .await
    }

    /// With its payload, and its vectors when `with_vectors`.
    pub async fn point(
        &self,
        collection: &str,
        id: PointId,
        with_vectors: bool,
    ) -> Result<Option<Point>> {
        let collection = collection.to_owned();
        self.ask(|reply| Command::Point(collection, id, with_vectors, reply))
            .await
    }

    /// Reads points into the run's buffer as the grid asks, as a statement's rows are
    /// ([`Run::want_rows`], [`Run::load_all`]).
    pub fn read(&self, info: CollectionInfo, query: PointQuery) -> Run {
        let run = self.new_run();
        let command = Command::Read(Box::new((info, query)), Arc::clone(&run));
        if self.inner.commands.send(command).is_err() {
            run.set(RunState::Failed(closed()), None);
        }
        Run::new(run, mpsc::unbounded_channel().0.downgrade())
    }

    /// Reads from the first point again and writes every row to `sink`, on a blocking thread;
    /// nothing enters a buffer (Export).
    pub async fn export(
        &self,
        info: CollectionInfo,
        query: PointQuery,
        sink: Box<dyn RowSink>,
    ) -> Result<ExportSummary, ExportError> {
        let (reply, answer) = oneshot::channel();
        // Only its cancel flag is used: a cancel between two pages has no request to close.
        let run = self.new_run();
        let command = Command::Export(Box::new((info, query)), run, sink, reply);
        if self.inner.commands.send(command).is_err() {
            return Err(closed().into());
        }
        answer.await.unwrap_or_else(|_| Err(closed().into()))
    }

    /// A sample of `query.points` with its nearest points, placed by UMAP on a blocking thread.
    /// Fewer points are asked when the collection's limit a request is lower.
    pub fn map(&self, info: CollectionInfo, query: MapQuery) -> MapRun<PointMap> {
        let (run, work) = visualize::map_run();
        self.send_map(info, query, MapReply::Map(work));
        run
    }

    /// The same sample placed by force along the lines `shape` keeps. Links each and Tree change
    /// later with [`visualize::graph_lines`] and [`visualize::place_graph`], without the server.
    pub fn graph(
        &self,
        info: CollectionInfo,
        query: MapQuery,
        shape: GraphShape,
    ) -> MapRun<PointGraph> {
        let (run, work) = visualize::map_run();
        self.send_map(info, query, MapReply::Graph(shape, work));
        run
    }

    /// The points nearest to `to.to` among those that pass `filter`, best first, with their
    /// payloads as the server wrote them, for Add 10 similar of a graph: a read of similar points,
    /// then one of payloads by id. The point itself is not among them.
    pub async fn similar(
        &self,
        info: CollectionInfo,
        to: Similar,
        filter: Option<PointFilter>,
    ) -> Result<Vec<SimilarPoint>> {
        let query = PointQuery {
            filter,
            limit: Some(to.limit as u64),
            similar: Some(to),
            ..PointQuery::default()
        };
        self.ask(|reply| Command::Similar(Box::new((info, query)), reply))
            .await
    }

    fn send_map(&self, info: CollectionInfo, query: MapQuery, reply: MapReply) {
        *self.inner.placing.lock().unwrap() = Arc::downgrade(reply.stop());
        if let Err(refused) = self
            .inner
            .commands
            .send(Command::Map(Box::new((info, query)), reply))
            && let Command::Map(_, reply) = refused.0
        {
            match reply {
                MapReply::Map(work) => work.send(Err(closed())),
                MapReply::Graph(_, work) => work.send(Err(closed())),
            }
        }
    }

    /// Closes the connection under the request that runs, the only cancel Qdrant has; the server
    /// may go on with it a while. An open read with nothing on its way closes; a map or graph stops
    /// placing after the round under way.
    pub async fn cancel(&self) -> Result<()> {
        let current = self.inner.current.lock().unwrap().upgrade();
        if let Some(run) = current
            && run.is_live()
        {
            run.request_cancel();
        }
        if let Some(stop) = self.inner.placing.lock().unwrap().upgrade() {
            stop.store(true, Ordering::Relaxed);
        }
        self.inner.canceller.cancel().await
    }

    /// What `contains` finds on `key` of `info`.
    pub fn text_match(&self, info: &CollectionInfo, key: &str) -> TextMatch {
        self.inner.driver.text_match(&self.inner.server, info, key)
    }

    /// The form in the server's words, for the JSON tab.
    pub fn filter_json(&self, form: &FormFilter) -> String {
        self.inner.driver.filter_json(form)
    }

    /// The JSON tab's text as the form, when the form can show it.
    pub fn filter_form(
        &self,
        info: &CollectionInfo,
        json: &str,
    ) -> std::result::Result<FormFilter, NotForm> {
        self.inner.driver.filter_form(info, json)
    }

    /// Closes the open read and the connection; later calls on any clone fail.
    pub async fn close(self) -> Result<()> {
        let (reply, answer) = oneshot::channel();
        if self.inner.commands.send(Command::Close(reply)).is_err() {
            return Ok(());
        }
        answer.await.unwrap_or(Ok(()))
    }

    /// Estimated bytes of the rows its reads hold.
    pub fn memory_used(&self) -> usize {
        self.inner.budget.used()
    }

    fn new_run(&self) -> Arc<RunShared> {
        let buffer = ResultBuffer::new(Arc::clone(&self.inner.budget));
        let run = Arc::new(RunShared::new(buffer, 1));
        *self.inner.current.lock().unwrap() = Arc::downgrade(&run);
        run
    }

    async fn ask<T>(&self, command: impl FnOnce(Reply<T>) -> Command) -> Result<T> {
        let (reply, answer) = oneshot::channel();
        self.inner
            .commands
            .send(command(reply))
            .map_err(|_| closed())?;
        answer.await.unwrap_or_else(|_| Err(closed()))
    }
}

fn closed() -> Error {
    crate::actor::closed()
}

async fn actor(
    mut session: Box<dyn PointSession>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    settings: Settings,
    tunnel: Option<Tunnel>,
) {
    let mut next = None;
    loop {
        let command = match next.take() {
            Some(command) => command,
            None => match commands.recv().await {
                Some(command) => command,
                None => break,
            },
        };
        match command {
            Command::Collections(reply) => {
                let _ = reply.send(session.collections().await);
            }
            Command::Collection(name, reply) => {
                let _ = reply.send(session.collection(&name).await);
            }
            Command::Count(collection, filter, reply) => {
                let _ = reply.send(session.count(&collection, filter.as_ref()).await);
            }
            Command::LeftOut(asked, reply) => {
                let (info, query) = &*asked;
                let _ = reply.send(session.left_out(info, query).await);
            }
            Command::Point(collection, id, with_vectors, reply) => {
                let _ = reply.send(session.point(&collection, &id, with_vectors).await);
            }
            Command::Read(asked, run) => {
                let (info, query) = &*asked;
                next = read(&mut *session, &mut commands, &settings, info, query, &run).await;
            }
            Command::Export(asked, run, sink, reply) => {
                let (info, query) = &*asked;
                let _awake = KeepAwake::exporting();
                let _ = reply.send(export(&mut *session, &settings, info, query, &run, sink).await);
            }
            Command::Map(asked, reply) => {
                let (info, query) = &*asked;
                visualize::run(&mut *session, info, query, reply).await;
            }
            Command::Similar(asked, reply) => {
                let (info, query) = &*asked;
                let _ = reply.send(similar(&mut *session, info, query).await);
            }
            Command::Close(reply) => {
                let _ = reply.send(session.close().await);
                drop(tunnel);
                return;
            }
        }
    }
    let _ = session.close().await;
    drop(tunnel);
}

async fn similar(
    session: &mut dyn PointSession,
    info: &CollectionInfo,
    query: &PointQuery,
) -> Result<Vec<SimilarPoint>> {
    let limit = query.similar.as_ref().map_or(0, |to| to.limit);
    let mut found: Vec<(PointId, f32)> = Vec::new();
    {
        let mut execution = session.read(info, query).await?;
        let (id_at, score_at) = match execution.outcome() {
            Outcome::Rows { columns } => {
                let at = |name: &str| columns.iter().position(|column| column.name == name);
                (at("id"), at("score"))
            }
            Outcome::Command { .. } => (None, None),
        };
        let (Some(id_at), Some(score_at)) = (id_at, score_at) else {
            execution.close().await?;
            return Ok(Vec::new());
        };
        while found.len() < limit {
            let rows = execution.next_batch(limit.max(1)).await?;
            if rows.is_empty() {
                break;
            }
            found.extend(
                rows.iter().filter_map(|row| {
                    Some((point_id(row.get(id_at)?)?, score(row.get(score_at)?)?))
                }),
            );
        }
        execution.close().await?;
    }
    found.truncate(limit);
    if found.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<PointId> = found.iter().map(|(id, _)| id.clone()).collect();
    let page = info
        .max_limit
        .map_or(ids.len(), |most| most.clamp(1, ids.len()));
    let payloads = session.payloads(&info.name, &ids, page).await?;
    Ok(found
        .into_iter()
        .zip(payloads)
        .map(|((id, score), payload)| SimilarPoint { id, score, payload })
        .collect())
}

fn point_id(value: &Value) -> Option<PointId> {
    match value {
        Value::UInt(id) => Some(PointId::Number(*id)),
        Value::Int(id) => u64::try_from(*id).ok().map(PointId::Number),
        Value::Uuid(uuid) | Value::Text(uuid) => PointId::parse(uuid),
        _ => None,
    }
}

fn score(value: &Value) -> Option<f32> {
    match value {
        Value::Float64(score) => Some(*score as f32),
        Value::Float32(score) => Some(*score),
        Value::Int(score) => Some(*score as f32),
        Value::UInt(score) => Some(*score as f32),
        Value::Decimal(text) => text.parse().ok(),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct Want {
    target: usize,
    size: usize,
}

/// Fills the run as the grid asks; returns the command that ended it, if one did.
async fn read(
    session: &mut dyn PointSession,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    settings: &Settings,
    info: &CollectionInfo,
    query: &PointQuery,
    run: &Arc<RunShared>,
) -> Option<Command> {
    if run.cancel_requested() {
        run.set(RunState::Cancelled, None);
        return None;
    }
    let started = Instant::now();
    run.set(RunState::Running, Some(started));
    run.set_busy(true);
    let opened = session.read(info, query).await;
    run.set_busy(false);
    let mut execution = match opened {
        Ok(execution) => execution,
        Err(error) => {
            run.set(failure(run, error), Some(started));
            return None;
        }
    };
    let outcome = execution.outcome().clone();
    run.set_outcome(outcome.clone(), false);
    if let Outcome::Rows { columns } = outcome {
        run.buffer.set_columns(columns);
    }
    let first = settings.first_batch;
    let mut want = Want {
        target: first,
        size: first,
    };
    let mut demand = run.demand.subscribe();
    loop {
        if let Some(state) = fill(&mut *execution, settings, run, &mut want, started).await {
            let _ = execution.close().await;
            run.set(state, Some(started));
            return None;
        }
        run.wait();
        let wanted = tokio::select! {
            command = commands.recv() => {
                let _ = execution.close().await;
                let reason = command.as_ref().map_or(CloseReason::ByUser, Command::close_reason);
                run.set(RunState::Closed(reason), Some(started));
                return command;
            }
            wanted = wanted(&mut demand, run) => wanted,
        };
        run.work();
        match wanted {
            Some(next) => want = next.with(settings, want),
            None => {
                let _ = execution.close().await;
                run.set(RunState::Closed(CloseReason::ByUser), Some(started));
                return None;
            }
        }
    }
}

impl Demand {
    fn with(self, settings: &Settings, want: Want) -> Want {
        if self.all {
            Want {
                target: usize::MAX,
                size: settings.bulk_batch,
            }
        } else {
            Want {
                target: want.target.max(self.to),
                size: want.size.max(settings.fetch_batch),
            }
        }
    }
}

/// The next demand past what is loaded; `None` to close.
async fn wanted(demand: &mut watch::Receiver<Demand>, run: &RunShared) -> Option<Demand> {
    loop {
        if demand.changed().await.is_err() {
            return None;
        }
        let wanted = *demand.borrow_and_update();
        if wanted.close || run.cancel_requested() {
            return None;
        }
        if wanted.all || wanted.to > run.buffer.len() {
            return Some(wanted);
        }
    }
}

/// Reads batches until `want.target` rows are loaded; `Some` with the final state when the
/// read ended.
async fn fill(
    execution: &mut (dyn Execution + '_),
    settings: &Settings,
    run: &RunShared,
    want: &mut Want,
    started: Instant,
) -> Option<RunState> {
    loop {
        if run.cancel_requested() {
            return Some(RunState::Cancelled);
        }
        run.set_busy(true);
        let fetched = execution.next_batch(want.size).await;
        run.set_busy(false);
        let batch = match fetched {
            Ok(batch) => batch,
            Err(error) => return Some(failure(run, error)),
        };
        if run.cancel_requested() {
            return Some(RunState::Cancelled);
        }
        if batch.is_empty() {
            return Some(RunState::Done);
        }
        if let Some(cap) = run.buffer.push(batch) {
            return Some(RunState::CapReached(cap));
        }
        run.set(RunState::Reading, Some(started));
        *want = run.demand.borrow().with(settings, *want);
        if run.buffer.len() >= want.target {
            return None;
        }
    }
}

fn failure(run: &RunShared, error: Error) -> RunState {
    if run.cancel_requested() || error == Error::Cancelled {
        RunState::Cancelled
    } else {
        RunState::Failed(error)
    }
}

async fn export(
    session: &mut dyn PointSession,
    settings: &Settings,
    info: &CollectionInfo,
    query: &PointQuery,
    run: &RunShared,
    sink: Box<dyn RowSink>,
) -> Result<ExportSummary, ExportError> {
    if run.cancel_requested() {
        return Err(Error::Cancelled.into());
    }
    let started = Instant::now();
    let mut execution = session.read(info, query).await?;
    let outcome = execution.outcome().clone();
    let Outcome::Rows { columns } = &outcome else {
        return Ok(ExportSummary {
            outcome,
            rows: 0,
            elapsed: started.elapsed(),
            warnings: Vec::new(),
        });
    };
    // Capacity 1: the next page is read while the writer writes this one.
    let (batches, receiver) = mpsc::channel(1);
    let writer = {
        let columns = columns.clone();
        tokio::task::spawn_blocking(move || write(sink, &columns, receiver))
    };
    let mut rows = 0u64;
    let mut size = ExportBatch::new(settings.bulk_batch);
    let stopped = loop {
        if run.cancel_requested() {
            break Some(Error::Cancelled);
        }
        match execution.next_batch(size.size()).await {
            Err(error) => break Some(error),
            Ok(batch) if batch.is_empty() => break None,
            Ok(batch) => {
                rows += batch.len() as u64;
                size.read(&batch);
                if batches.send(Batch::Rows(batch)).await.is_err() {
                    break None;
                }
            }
        }
    };
    if stopped.is_none() {
        let _ = batches.send(Batch::End).await;
    }
    drop(batches);
    let _ = execution.close().await;
    drop(execution);
    let written = match writer.await {
        Ok(written) => written,
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(error) => Err(io::Error::other(error)),
    };
    if let Some(error) = stopped {
        return Err(error.into());
    }
    written?;
    Ok(ExportSummary {
        outcome,
        rows,
        elapsed: started.elapsed(),
        warnings: Vec::new(),
    })
}
