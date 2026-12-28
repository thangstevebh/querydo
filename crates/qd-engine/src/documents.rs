//! A document database: MongoDB. One small actor per handle, like that of
//! [`PointsHandle`](crate::PointsHandle); a run's buffer keeps the documents as the server sent
//! them, and gives the grid and the export the cells of its columns.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use qd_core::{
    BulkChange, ChangeProblem, CollectionName, CollectionSizes, CollectionUse, Column,
    ConditionProblem, DocumentBatch, DocumentBytes, DocumentCollection, DocumentColumn,
    DocumentComparison, DocumentIndex, DocumentOrder, DocumentPlan, DocumentQuery, DocumentRead,
    DocumentValue, Error, FileTools, FilterKind, IndexBuilding, IndexCommand, IndexProblem,
    JsonForm, KeyOrder, LaidOut, MistakenKey, NamesAt, NewDocumentIndex, PipelineText, Result, Row,
    SeenKeys, ServerInfo, TextEdit, TextProblem, TypedKind, Value, ValueProblem,
};
use qd_driver::{Canceller, DocumentDriver, DocumentSession, Outcome};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use crate::Settings;
use crate::actor::Batch;
use crate::awake::KeepAwake;
use crate::buffer::{Budget, ResultBuffer, shown_columns};
use crate::document_edit::Saving;
use crate::export::{ExportBatch, ExportError, ExportSummary, RowSink};
use crate::reading::{self, Batches, Want, fill, wanted};
use crate::run::{CloseReason, Demand, MemoryCap, Run, RunShared, RunState};
use crate::tunnels::SshPaths;

type Reply<T> = oneshot::Sender<Result<T>>;

/// A look at the keys keeps no more of one read than this and the batch that got there.
const MOST_SEEN_BYTES: usize = 16 << 20;

/// What an export writes of each document.
#[derive(Debug, Clone, PartialEq)]
pub enum DocumentShape {
    /// The whole document as Extended JSON, in one cell.
    Whole,
    /// A cell for each of `columns`; `None` takes those the first documents have. A document
    /// without the key has `missing` in its cell.
    Columns {
        columns: Option<Vec<DocumentColumn>>,
        missing: Value,
    },
}

/// What a driver reads and writes of a filter and a pipeline as they are typed. It needs no
/// connection: see [`Engine::document_texts`](crate::Engine::document_texts).
#[derive(Clone)]
pub struct DocumentTexts(Arc<dyn DocumentDriver>);

impl DocumentTexts {
    pub(crate) fn of(driver: Arc<dyn DocumentDriver>) -> Self {
        Self(driver)
    }

    /// The filter `text` says; `None` for one that keeps every document, like an empty text.
    pub fn read_filter(
        &self,
        text: &str,
    ) -> std::result::Result<Option<DocumentBytes>, TextProblem> {
        self.0.read_filter(text)
    }

    pub fn read_pipeline(&self, text: &str) -> PipelineText {
        self.0.read_pipeline(text)
    }

    /// See [`DocumentDriver::write_condition`].
    pub fn write_condition(
        &self,
        text: &str,
        column: &DocumentColumn,
        comparison: &DocumentComparison,
    ) -> std::result::Result<String, ConditionProblem> {
        self.0.write_condition(text, column, comparison)
    }

    /// See [`DocumentDriver::read_condition`].
    pub fn read_condition(
        &self,
        text: &str,
        column: &DocumentColumn,
    ) -> Option<DocumentComparison> {
        self.0.read_condition(text, column)
    }

    /// See [`DocumentDriver::names_in_filter`].
    pub fn names_in_filter(
        &self,
        text: &str,
        cursor: usize,
        keys: &[DocumentColumn],
    ) -> Option<NamesAt> {
        self.0.names_in_filter(text, cursor, keys)
    }

    /// See [`DocumentDriver::names_in_pipeline`].
    pub fn names_in_pipeline(
        &self,
        text: &str,
        cursor: usize,
        keys: &[DocumentColumn],
    ) -> Option<NamesAt> {
        self.0.names_in_pipeline(text, cursor, keys)
    }

    /// See [`DocumentDriver::names_in_change`].
    pub fn names_in_change(
        &self,
        text: &str,
        cursor: usize,
        keys: &[DocumentColumn],
    ) -> Option<NamesAt> {
        self.0.names_in_change(text, cursor, keys)
    }

    /// See [`DocumentDriver::start_pipeline`].
    pub fn start_pipeline(
        &self,
        text: &str,
        filter: &str,
        order: &[DocumentOrder],
    ) -> Option<TextEdit> {
        self.0.start_pipeline(text, filter, order)
    }

    /// See [`DocumentDriver::lay_out`].
    pub fn lay_out(&self, text: &str, lines: bool) -> Option<LaidOut> {
        self.0.lay_out(text, lines)
    }

    /// See [`DocumentDriver::definition`].
    pub fn definition(&self, view: &DocumentCollection) -> Option<String> {
        self.0.definition(view)
    }

    /// See [`DocumentDriver::index_options`].
    pub fn index_options(&self, index: &DocumentIndex) -> String {
        self.0.index_options(index)
    }

    /// As Extended JSON, on lines of its own.
    pub fn json(&self, document: &DocumentBytes) -> String {
        let mut out = String::new();
        self.0
            .extended_json(&document.0, JsonForm::Indented, &mut out);
        out
    }

    /// See [`DocumentDriver::filter_kind`].
    pub fn filter_kind(&self, column: &DocumentColumn) -> Option<FilterKind> {
        self.0.filter_kind(column)
    }

    /// See [`DocumentDriver::mistaken_key`].
    pub fn mistaken_key(&self, text: &str, keys: &[DocumentColumn]) -> Option<MistakenKey> {
        self.0.mistaken_key(text, keys)
    }

    /// See [`DocumentDriver::kinds`].
    pub fn kinds(&self) -> &'static [TypedKind] {
        self.0.kinds()
    }

    /// See [`DocumentDriver::read_value`].
    pub fn read_value(
        &self,
        text: &str,
        kind: &str,
    ) -> std::result::Result<DocumentValue, ValueProblem> {
        self.0.read_value(text, kind)
    }

    /// See [`DocumentDriver::null_value`].
    pub fn null_value(&self) -> DocumentValue {
        self.0.null_value()
    }

    /// See [`DocumentDriver::new_id`].
    pub fn new_id(&self) -> DocumentValue {
        self.0.new_id()
    }

    /// See [`DocumentDriver::searched`].
    pub fn searched(&self, read: &DocumentRead) -> Option<DocumentQuery> {
        self.0.searched(read)
    }

    /// See [`DocumentDriver::collection_command`].
    pub fn collection_command(&self, name: &CollectionName) -> std::result::Result<String, String> {
        self.0.collection_command(name)
    }

    /// See [`DocumentDriver::collection_drop`].
    pub fn collection_drop(&self, name: &CollectionName) -> std::result::Result<String, String> {
        self.0.collection_drop(name)
    }

    /// How a key of an index can go, in the order of a list.
    pub fn index_orders(&self) -> Vec<KeyOrder> {
        self.0.index_orders()
    }

    /// See [`DocumentDriver::index_command`].
    pub fn index_command(
        &self,
        collection: &str,
        index: &NewDocumentIndex,
    ) -> std::result::Result<IndexCommand, IndexProblem> {
        self.0.index_command(collection, index)
    }

    /// See [`DocumentDriver::read_change`].
    pub fn read_change(&self, text: &str) -> std::result::Result<BulkChange, ChangeProblem> {
        self.0.read_change(text)
    }

    /// See [`DocumentDriver::notation`].
    pub fn notation(&self) -> &'static str {
        self.0.notation()
    }

    /// See [`DocumentDriver::file_tools`].
    pub fn file_tools(&self) -> FileTools {
        self.0.file_tools()
    }

    /// What the server said of the filter of a read; `None` when `error` is about something else.
    pub fn refused<'a>(&self, error: &'a Error) -> Option<&'a str> {
        match error {
            Error::Database(error) if self.0.refuses_filter(error) => Some(&error.message),
            _ => None,
        }
    }
}

enum Command {
    Databases(Reply<Vec<String>>),
    Collections(String, Reply<Vec<DocumentCollection>>),
    Indexes(CollectionName, Reply<Vec<DocumentIndex>>),
    Building(CollectionName, Reply<Vec<IndexBuilding>>),
    Uses(CollectionName, Reply<Option<CollectionUse>>),
    About(CollectionName, Reply<u64>),
    Sizes(CollectionName, Reply<CollectionSizes>),
    Count(Box<(CollectionName, DocumentRead)>, Reply<u64>),
    Check(Box<(String, DocumentRead)>, Reply<()>),
    Plan(Box<(CollectionName, DocumentQuery)>, Reply<DocumentPlan>),
    Documents(
        CollectionName,
        Vec<DocumentValue>,
        Reply<Vec<DocumentBatch>>,
    ),
    SeenKeys(Box<Look>, Reply<SeenKeys>),
    Read(Box<Asked>, Arc<RunShared>),
    Export(
        Box<Asked>,
        DocumentShape,
        Arc<RunShared>,
        Box<dyn RowSink>,
        oneshot::Sender<Result<ExportSummary, ExportError>>,
    ),
    Close(Reply<()>),
}

struct Asked {
    name: CollectionName,
    query: DocumentQuery,
    indexes: Vec<DocumentIndex>,
}

struct Look {
    name: CollectionName,
    reads: Vec<DocumentQuery>,
    within: Duration,
}

/// One connection, one request at a time. A read left open stays open while the other requests are
/// answered; the next read or an export closes it (`Closed(NextStatement)`). The engine does not
/// close it after a while: the server drops it by itself after 10 minutes, which the next batch
/// says ([`Error::ResultDropped`]). Clones share the connection.
#[derive(Clone)]
pub struct DocumentsHandle {
    inner: Arc<Inner>,
}

/// What the connections of one tab may hold together: [`Engine::tab_memory`](crate::Engine::tab_memory).
#[derive(Clone)]
pub struct TabMemory(pub(crate) Arc<Budget>);

struct Inner {
    commands: mpsc::UnboundedSender<Command>,
    canceller: Arc<dyn Canceller>,
    driver: Arc<dyn DocumentDriver>,
    server: ServerInfo,
    budget: Arc<Budget>,
    /// The read or export under way, so a cancel reaches it.
    current: Mutex<Weak<RunShared>>,
    /// A request other than a read is with the server: a cancel is for that one.
    asking: Arc<AtomicBool>,
    saving: Saving,
}

impl DocumentsHandle {
    pub(crate) fn start(
        session: Box<dyn DocumentSession>,
        driver: Arc<dyn DocumentDriver>,
        settings: Settings,
        TabMemory(budget): TabMemory,
        tunnel: Option<Arc<SshPaths>>,
        saving: Saving,
    ) -> Self {
        let (commands, receiver) = mpsc::unbounded_channel();
        let asking = Arc::new(AtomicBool::new(false));
        let inner = Arc::new(Inner {
            commands,
            canceller: session.canceller(),
            server: session.server().clone(),
            budget,
            driver: Arc::clone(&driver),
            current: Mutex::new(Weak::new()),
            asking: Arc::clone(&asking),
            saving,
        });
        let actor = Actor {
            canceller: Arc::clone(&inner.canceller),
            session,
            driver,
            settings,
            tunnel,
            asking,
            open: None,
        };
        tokio::spawn(actor.run(receiver));
        Self { inner }
    }

    pub fn server(&self) -> &ServerInfo {
        &self.inner.server
    }

    /// The oldest release querydo is tested with, when this server is older.
    pub fn untested(&self) -> Option<&'static str> {
        self.inner.driver.untested(&self.inner.server)
    }

    /// Names, sorted byte by byte: those the user may see.
    pub async fn databases(&self) -> Result<Vec<String>> {
        self.ask(Command::Databases).await
    }

    /// Sorted by name, byte by byte.
    pub async fn collections(&self, database: &str) -> Result<Vec<DocumentCollection>> {
        let database = database.to_owned();
        self.ask(|reply| Command::Collections(database, reply))
            .await
    }

    /// In the server's order, `_id_` first. None for a view.
    pub async fn indexes(&self, name: &CollectionName) -> Result<Vec<DocumentIndex>> {
        let name = name.clone();
        self.ask(|reply| Command::Indexes(name, reply)).await
    }

    /// The indexes that the server is making for this user, whoever waits for them. They are among
    /// [`indexes`](Self::indexes) too, which does not tell them from the others.
    pub async fn building(&self, name: &CollectionName) -> Result<Vec<IndexBuilding>> {
        let name = name.clone();
        self.ask(|reply| Command::Building(name, reply)).await
    }

    /// What has this name now, and what else the database has to do with it.
    pub(crate) async fn uses(&self, name: &CollectionName) -> Result<Option<CollectionUse>> {
        let name = name.clone();
        self.ask(|reply| Command::Uses(name, reply)).await
    }

    /// The number the server keeps for a whole collection: *About*.
    pub async fn about(&self, name: &CollectionName) -> Result<u64> {
        let name = name.clone();
        self.ask(|reply| Command::About(name, reply)).await
    }

    /// What the collection takes on the server's disk. Not of a view.
    pub async fn sizes(&self, name: &CollectionName) -> Result<CollectionSizes> {
        let name = name.clone();
        self.ask(|reply| Command::Sizes(name, reply)).await
    }

    /// The documents `read` gives, counted one by one.
    pub async fn count(&self, name: &CollectionName, read: DocumentRead) -> Result<u64> {
        let asked = Box::new((name.clone(), read));
        self.ask(|reply| Command::Count(asked, reply)).await
    }

    /// See [`DocumentSession::check`].
    pub async fn check(&self, database: &str, read: DocumentRead) -> Result<()> {
        let asked = Box::new((database.to_owned(), read));
        self.ask(|reply| Command::Check(asked, reply)).await
    }

    /// See [`DocumentSession::plan`].
    pub async fn plan(&self, name: &CollectionName, query: DocumentQuery) -> Result<DocumentPlan> {
        let asked = Box::new((name.clone(), query));
        self.ask(|reply| Command::Plan(asked, reply)).await
    }

    /// The keys of the documents that `reads` give, one read after the other, and never a value.
    /// Nothing enters a buffer. The server stops when they take longer than `within`
    /// ([`Error::TimedOut`]), and when nobody waits for the answer any more.
    pub async fn seen_keys(
        &self,
        name: &CollectionName,
        reads: Vec<DocumentQuery>,
        within: Duration,
    ) -> Result<SeenKeys> {
        let look = Box::new(Look {
            name: name.clone(),
            reads,
            within,
        });
        self.ask(|reply| Command::SeenKeys(look, reply)).await
    }

    /// Reads documents into the run's buffer as the grid asks, as a statement's rows are
    /// ([`Run::want_rows`], [`Run::load_all`]). The first batch gives the columns; the keys of
    /// `indexes` have one, seen or not.
    pub fn read(
        &self,
        name: &CollectionName,
        query: DocumentQuery,
        indexes: Vec<DocumentIndex>,
    ) -> Run {
        self.read_instead(name, query, indexes, None)
    }

    /// As [`read`](Self::read), for a grid that keeps what it shows until the first documents come:
    /// `shown` does not stop this read at a memory cap.
    pub fn read_instead(
        &self,
        name: &CollectionName,
        query: DocumentQuery,
        indexes: Vec<DocumentIndex>,
        shown: Option<&Arc<ResultBuffer>>,
    ) -> Run {
        let run = self.new_run(shown);
        let asked = Box::new(Asked {
            name: name.clone(),
            query,
            indexes,
        });
        let command = Command::Read(asked, Arc::clone(&run));
        if self.inner.commands.send(command).is_err() {
            run.set(RunState::Failed(closed()), None);
        }
        Run::new(run, mpsc::unbounded_channel().0.downgrade())
    }

    /// Reads from the first document again and writes every one to `sink`, on a blocking thread;
    /// nothing enters a buffer (Export).
    pub async fn export(
        &self,
        name: &CollectionName,
        query: DocumentQuery,
        indexes: Vec<DocumentIndex>,
        shape: DocumentShape,
        sink: Box<dyn RowSink>,
    ) -> Result<ExportSummary, ExportError> {
        let (reply, answer) = oneshot::channel();
        let asked = Box::new(Asked {
            name: name.clone(),
            query,
            indexes,
        });
        // Only its cancel flag is used: a cancel between two batches has no request to close.
        let command = Command::Export(asked, shape, self.new_run(None), sink, reply);
        if self.inner.commands.send(command).is_err() {
            return Err(closed().into());
        }
        answer.await.unwrap_or_else(|_| Err(closed().into()))
    }

    /// Closes the connection under the request that runs, and the server stops it when it sees
    /// that. With no request on its way it closes the open read.
    pub async fn cancel(&self) -> Result<()> {
        let current = self.inner.current.lock().unwrap().upgrade();
        if let Some(run) = current
            && run.is_live()
            && !self.inner.asking.load(Ordering::SeqCst)
        {
            run.request_cancel();
        }
        self.inner.canceller.cancel().await
    }

    pub fn texts(&self) -> DocumentTexts {
        DocumentTexts::of(Arc::clone(&self.inner.driver))
    }

    /// Closes the open read and the connection; later calls on any clone fail.
    pub async fn close(self) -> Result<()> {
        let (reply, answer) = oneshot::channel();
        if self.inner.commands.send(Command::Close(reply)).is_err() {
            return Ok(());
        }
        answer.await.unwrap_or(Ok(()))
    }

    /// Estimated bytes of the documents its reads hold, with those of the other connections of its
    /// tab.
    pub fn memory_used(&self) -> usize {
        self.inner.budget.used()
    }

    fn new_run(&self, shown: Option<&Arc<ResultBuffer>>) -> Arc<RunShared> {
        let budget = Arc::clone(&self.inner.budget);
        let buffer = ResultBuffer::of_documents(budget, Arc::clone(&self.inner.driver));
        let buffer = buffer.instead_of(shown);
        let run = Arc::new(RunShared::new(buffer, 1));
        *self.inner.current.lock().unwrap() = Arc::downgrade(&run);
        run
    }

    pub(crate) fn saving(&self) -> &Saving {
        &self.inner.saving
    }

    /// See [`DocumentSession::documents`].
    pub(crate) async fn documents(
        &self,
        name: &CollectionName,
        ids: Vec<DocumentValue>,
    ) -> Result<Vec<DocumentBatch>> {
        let name = name.clone();
        self.ask(|reply| Command::Documents(name, ids, reply)).await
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

pub(crate) fn closed() -> Error {
    crate::actor::closed()
}

struct Actor {
    session: Box<dyn DocumentSession>,
    canceller: Arc<dyn Canceller>,
    driver: Arc<dyn DocumentDriver>,
    settings: Settings,
    tunnel: Option<Arc<SshPaths>>,
    asking: Arc<AtomicBool>,
    open: Option<Open>,
}

/// A read that waits for the grid to want more.
struct Open {
    run: Arc<RunShared>,
    demand: watch::Receiver<Demand>,
    want: Want,
    started: Instant,
}

enum Event {
    Command(Option<Command>),
    /// What the grid wants of the open read; `None` to close it.
    Wanted(Option<Demand>),
}

impl Actor {
    async fn run(mut self, mut commands: mpsc::UnboundedReceiver<Command>) {
        loop {
            let event = match &mut self.open {
                Some(open) => tokio::select! {
                    command = commands.recv() => Event::Command(command),
                    wanted = wanted(&mut open.demand, &open.run) => Event::Wanted(wanted),
                },
                None => Event::Command(commands.recv().await),
            };
            match event {
                Event::Wanted(Some(more)) => {
                    if let Some(open) = self.open.take() {
                        open.run.work();
                        let want = more.with(&self.settings, open.want);
                        self.load(Open { want, ..open }, None).await;
                    }
                }
                Event::Wanted(None) => self.end(CloseReason::ByUser).await,
                Event::Command(Some(Command::Close(reply))) => {
                    self.end(CloseReason::ByUser).await;
                    let _ = reply.send(self.session.close().await);
                    return;
                }
                Event::Command(Some(command)) => self.answer(command).await,
                Event::Command(None) => {
                    self.end(CloseReason::ByUser).await;
                    let _ = self.session.close().await;
                    return;
                }
            }
        }
    }

    async fn answer(&mut self, command: Command) {
        let Self {
            session,
            asking,
            tunnel,
            ..
        } = self;
        let ask = Ask {
            asking,
            tunnel: tunnel.as_deref(),
        };
        match command {
            Command::Databases(reply) => ask.answer(reply, session.databases()).await,
            Command::Collections(database, reply) => {
                ask.answer(reply, session.collections(&database)).await;
            }
            Command::Indexes(name, reply) => ask.answer(reply, session.indexes(&name)).await,
            Command::Building(name, reply) => ask.answer(reply, session.building(&name)).await,
            Command::Uses(name, reply) => ask.answer(reply, session.uses(&name)).await,
            Command::About(name, reply) => ask.answer(reply, session.about(&name)).await,
            Command::Sizes(name, reply) => ask.answer(reply, session.sizes(&name)).await,
            Command::Count(asked, reply) => {
                let (name, read) = &*asked;
                ask.answer(reply, session.count(name, read)).await;
            }
            Command::Check(asked, reply) => {
                let (database, read) = &*asked;
                ask.answer(reply, session.check(database, read)).await;
            }
            Command::Plan(asked, reply) => {
                let (name, query) = &*asked;
                ask.answer(reply, session.plan(name, query)).await;
            }
            Command::Documents(name, ids, reply) => {
                ask.answer(reply, session.documents(&name, &ids)).await;
            }
            Command::SeenKeys(look, reply) => {
                self.end(CloseReason::NextStatement).await;
                self.look(&look, reply).await;
            }
            Command::Read(asked, run) => {
                self.end(CloseReason::NextStatement).await;
                self.read(&asked, run).await;
            }
            Command::Export(asked, shape, run, sink, reply) => {
                self.end(CloseReason::NextStatement).await;
                let _awake = KeepAwake::exporting();
                let _ = reply.send(self.export(*asked, shape, &run, sink).await);
            }
            Command::Close(reply) => {
                let _ = reply.send(Ok(()));
            }
        }
    }

    async fn look(&mut self, look: &Look, mut reply: Reply<SeenKeys>) {
        if reply.is_closed() {
            return;
        }
        self.asking.store(true, Ordering::SeqCst);
        let stopped = AtomicBool::new(false);
        let first = self.settings.first_batch;
        let mut read = Box::pin(documents(&mut *self.session, look, first, &stopped));
        let in_time = tokio::select! {
            read = &mut read => Ok(read),
            () = tokio::time::sleep(look.within) => Err(Error::TimedOut { after: look.within }),
            () = reply.closed() => Err(Error::Cancelled),
        };
        let read = match in_time {
            Ok(read) => read,
            Err(why) => {
                stopped.store(true, Ordering::SeqCst);
                let _ = self.canceller.cancel().await;
                let _ = read.await;
                Err(why)
            }
        };
        self.asking.store(false, Ordering::SeqCst);
        let answer = match read {
            Ok(documents) => Ok(self.driver.seen_keys(&documents)),
            Err(error) => Err(through_tunnel(self.tunnel.as_deref(), error)),
        };
        let _ = reply.send(answer);
    }

    async fn read(&mut self, asked: &Asked, run: Arc<RunShared>) {
        if run.cancel_requested() {
            run.set(RunState::Cancelled, None);
            return;
        }
        let started = Instant::now();
        run.set(RunState::Running, Some(started));
        run.set_busy(true);
        let first = self.settings.first_batch;
        let opened = self.session.read(&asked.name, &asked.query, first).await;
        run.set_busy(false);
        if let Err(error) = opened {
            let state = self.explained(reading::failure(&run, error));
            run.set(state, Some(started));
            return;
        }
        let open = Open {
            demand: run.demand.subscribe(),
            run,
            want: Want::first(&self.settings),
            started,
        };
        self.load(open, Some(&asked.indexes)).await;
    }

    /// Loads what the grid wants, and leaves the read open when there is more.
    async fn load(&mut self, mut open: Open, indexes: Option<&[DocumentIndex]>) {
        let mut documents = Documents {
            session: &mut *self.session,
            first: indexes.map(|indexes| First {
                driver: &*self.driver,
                indexes,
                run: &open.run,
            }),
        };
        let run = &open.run;
        let ended = fill(
            &mut documents,
            &self.settings,
            run,
            &mut open.want,
            open.started,
        );
        match ended.await {
            Some(state) => {
                let _ = self.session.end_read().await;
                let state = self.explained(state);
                run.set(state, Some(open.started));
            }
            None => {
                run.wait();
                self.open = Some(open);
            }
        }
    }

    async fn end(&mut self, reason: CloseReason) {
        if let Some(open) = self.open.take() {
            let _ = self.session.end_read().await;
            open.run.set(RunState::Closed(reason), Some(open.started));
        }
    }

    fn explained(&self, state: RunState) -> RunState {
        match state {
            RunState::Failed(error) => {
                RunState::Failed(through_tunnel(self.tunnel.as_deref(), error))
            }
            state => state,
        }
    }

    async fn export(
        &mut self,
        asked: Asked,
        shape: DocumentShape,
        run: &RunShared,
        sink: Box<dyn RowSink>,
    ) -> Result<ExportSummary, ExportError> {
        if run.cancel_requested() {
            return Err(Error::Cancelled.into());
        }
        let explained = |error| ExportError::from(through_tunnel(self.tunnel.as_deref(), error));
        let started = Instant::now();
        let Asked {
            name,
            query,
            indexes,
        } = asked;
        // As many as the grid reads first, so that both find the same columns.
        let first = self.settings.first_batch;
        let opened = self.session.read(&name, &query, first).await;
        opened.map_err(explained)?;
        let size = ExportBatch::from(first, self.settings.bulk_batch);
        let driver = Arc::clone(&self.driver);
        let write = move |batches| write(sink, &*driver, shape, &indexes, batches);
        let mut documents = Documents {
            session: &mut *self.session,
            first: None,
        };
        let written = reading::export(&mut documents, run, size, write).await;
        let _ = self.session.end_read().await;
        let (rows, columns) = written.map_err(|error| match error {
            ExportError::Query(error) => explained(error),
            error => error,
        })?;
        Ok(ExportSummary {
            outcome: Outcome::Rows { columns },
            rows,
            elapsed: started.elapsed(),
            warnings: Vec::new(),
        })
    }
}

async fn documents(
    session: &mut dyn DocumentSession,
    look: &Look,
    first: usize,
    stopped: &AtomicBool,
) -> Result<Vec<DocumentBatch>> {
    let mut all = Vec::new();
    for query in &look.reads {
        // A cancel is for one request, and may come between two.
        if stopped.load(Ordering::SeqCst) {
            return Err(Error::Cancelled);
        }
        session.read(&look.name, query, first).await?;
        let mut bytes = 0;
        let read = loop {
            match session.next_batch(first).await {
                Err(error) => break Err(error),
                Ok(batch) if batch.is_empty() => break Ok(()),
                Ok(batch) => {
                    bytes += batch.heap_bytes();
                    all.push(batch);
                }
            }
            if session.is_read_out() || bytes >= MOST_SEEN_BYTES {
                break Ok(());
            }
        };
        let _ = session.end_read().await;
        read?;
    }
    Ok(all)
}

pub(crate) fn through_tunnel(tunnel: Option<&SshPaths>, error: Error) -> Error {
    match tunnel {
        Some(tunnel) => tunnel.explain(error),
        None => error,
    }
}

/// A request that leaves the open read alone.
struct Ask<'a> {
    asking: &'a AtomicBool,
    tunnel: Option<&'a SshPaths>,
}

impl Ask<'_> {
    async fn answer<T>(self, reply: Reply<T>, work: impl Future<Output = Result<T>>) {
        self.asking.store(true, Ordering::SeqCst);
        let answer = work.await;
        self.asking.store(false, Ordering::SeqCst);
        let _ = reply.send(answer.map_err(|error| through_tunnel(self.tunnel, error)));
    }
}

struct Documents<'a> {
    session: &'a mut dyn DocumentSession,
    /// Until the first batch has given the run its columns.
    first: Option<First<'a>>,
}

struct First<'a> {
    driver: &'a dyn DocumentDriver,
    indexes: &'a [DocumentIndex],
    run: &'a RunShared,
}

impl Batches for Documents<'_> {
    type Batch = DocumentBatch;

    async fn next(&mut self, size: usize) -> Result<DocumentBatch> {
        let batch = self.session.next_batch(size).await?;
        if let Some(first) = self.first.take() {
            let columns = first.driver.columns(&batch, first.indexes);
            let shown = shown_columns(&columns);
            first.run.buffer.set_document_columns(columns);
            first
                .run
                .set_outcome(Outcome::Rows { columns: shown }, false);
        }
        Ok(batch)
    }

    fn is_over(&self) -> bool {
        self.session.is_read_out()
    }

    fn len(batch: &DocumentBatch) -> usize {
        batch.len()
    }

    fn bytes(batch: &DocumentBatch) -> usize {
        batch.heap_bytes()
    }

    fn keep(batch: DocumentBatch, buffer: &ResultBuffer) -> Option<MemoryCap> {
        buffer.push_documents(batch)
    }
}

/// How many documents become rows at once: their text is larger than they are.
const WRITTEN_AT_ONCE: usize = 1_000;

/// The columns written.
fn write(
    mut sink: Box<dyn RowSink>,
    driver: &dyn DocumentDriver,
    shape: DocumentShape,
    indexes: &[DocumentIndex],
    mut batches: mpsc::Receiver<Batch<DocumentBatch>>,
) -> io::Result<Vec<Column>> {
    let mut cells: Option<Cells> = None;
    while let Some(batch) = batches.blocking_recv() {
        let documents = match &batch {
            Batch::Rows(documents) => documents,
            Batch::End => &DocumentBatch::default(),
        };
        let cells = match &mut cells {
            Some(cells) => cells,
            None => {
                let made = Cells::new(shape.clone(), || driver.columns(documents, indexes));
                sink.begin(&made.shown)?;
                cells.insert(made)
            }
        };
        if let Batch::End = batch {
            sink.finish()?;
            break;
        }
        let mut documents = documents.iter();
        while documents.len() > 0 {
            let some = documents.by_ref().take(WRITTEN_AT_ONCE);
            let rows: Vec<Row> = some.map(|document| cells.row(driver, document)).collect();
            sink.rows(&rows)?;
        }
    }
    Ok(cells.map(|cells| cells.shown).unwrap_or_default())
}

/// A document of a file written from memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileDocument {
    /// The one loaded at this row.
    Loaded(usize),
    /// One a save added since.
    Added(DocumentBytes),
}

impl Run {
    /// As [`DocumentsHandle::export`], of the documents loaded, or of `picked` in that order.
    /// Nothing is sent to the server. A shape that names no columns has those of the run.
    pub async fn export_documents(
        &self,
        picked: Option<Arc<[FileDocument]>>,
        shape: DocumentShape,
        mut sink: Box<dyn RowSink>,
    ) -> Result<u64, ExportError> {
        let buffer = Arc::clone(self.buffer());
        let write = move || write_loaded(&buffer, picked.as_deref(), shape, &mut *sink);
        match tokio::task::spawn_blocking(write).await {
            Ok(written) => Ok(written?),
            Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
            Err(error) => Err(io::Error::other(error).into()),
        }
    }
}

fn write_loaded(
    buffer: &ResultBuffer,
    picked: Option<&[FileDocument]>,
    shape: DocumentShape,
    sink: &mut dyn RowSink,
) -> io::Result<u64> {
    let documents = picked.map_or(buffer.len(), <[FileDocument]>::len);
    let cells = Cells::new(shape, || buffer.document_columns().to_vec());
    sink.begin(&cells.shown)?;
    let written = |at: usize| {
        let row = match picked.map(|picked| &picked[at]) {
            None => at,
            Some(FileDocument::Loaded(row)) => *row,
            Some(FileDocument::Added(DocumentBytes(document))) => {
                return buffer
                    .document_driver()
                    .map(|driver| cells.row(driver, document))
                    .ok_or_else(|| io::Error::other("no documents to write"));
            }
        };
        let written = buffer.with_document(row, |driver, document| cells.row(driver, document));
        written.ok_or_else(|| io::Error::other("a document picked is no longer loaded"))
    };
    for start in (0..documents).step_by(WRITTEN_AT_ONCE) {
        let some = start..documents.min(start + WRITTEN_AT_ONCE);
        sink.rows(&some.map(written).collect::<io::Result<Vec<Row>>>()?)?;
    }
    sink.finish()?;
    Ok(documents as u64)
}

struct Cells {
    /// `None` for the whole document in one cell.
    columns: Option<Vec<DocumentColumn>>,
    missing: Value,
    shown: Vec<Column>,
}

impl Cells {
    /// `found` are the columns of the documents, for a shape that names none.
    fn new(shape: DocumentShape, found: impl FnOnce() -> Vec<DocumentColumn>) -> Self {
        match shape {
            DocumentShape::Whole => Self {
                columns: None,
                missing: Value::Null,
                shown: vec![Column {
                    name: "document".into(),
                    type_name: "object".into(),
                    nullable: None,
                    origin: None,
                }],
            },
            DocumentShape::Columns { columns, missing } => {
                let columns = columns.unwrap_or_else(found);
                Self {
                    shown: shown_columns(&columns),
                    columns: Some(columns),
                    missing,
                }
            }
        }
    }

    fn row(&self, driver: &dyn DocumentDriver, document: &[u8]) -> Row {
        let Some(columns) = &self.columns else {
            let mut out = String::new();
            driver.extended_json(document, JsonForm::Line, &mut out);
            return vec![Value::Json(out)];
        };
        let cells = driver.row(document, columns).into_iter();
        cells
            .map(|cell| cell.unwrap_or_else(|| self.missing.clone()))
            .collect()
    }
}
