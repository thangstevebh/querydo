//! Making and dropping an index of a collection, each over a connection of its own, so that the
//! grid goes on reading and saving meanwhile. The server makes an index with nobody there: a run
//! only follows it, and says that the server goes on where it does.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use qd_core::{
    CollectionId, CollectionName, DocumentCollection, DocumentIndex, Error, IndexBuilding,
    IndexClash, IndexCommand, IndexDrop, IndexMade, IndexProblem, IndexRefusal, NewDocumentIndex,
    Result,
};
use qd_driver::DocumentWriter;
use tokio::sync::{oneshot, watch};
use tokio::time::{Instant, sleep, timeout};

use crate::document_edit::{DocumentsReadOnly, Saving};
use crate::documents::{DocumentsHandle, closed};
use crate::edit::counted;

/// Between two looks at how far the server is.
const LOOK_EVERY: Duration = Duration::from_millis(500);
/// Between two times that an index being made is dropped: the first may come before the server has
/// begun.
const DROP_AGAIN: Duration = Duration::from_millis(100);
/// An answer that has not come this long after the server was through is lost.
const ANSWER_WITHIN: Duration = Duration::from_secs(5);
/// How long the server is asked what became of an index after the connection was lost.
const ASK_FOR: Duration = Duration::from_secs(15);

/// An index that the user asks for.
#[derive(Debug, Clone)]
pub struct AskedIndex {
    pub name: CollectionName,
    pub collection: DocumentCollection,
    /// What the messages call the server: the name of its connection.
    pub server: String,
    pub index: NewDocumentIndex,
}

/// An index to be made, for the user to read before it. Nothing is written until it runs, and it
/// runs once.
#[derive(Debug)]
pub struct IndexPlan {
    name: CollectionName,
    collection: DocumentCollection,
    id: CollectionId,
    server: String,
    command: IndexCommand,
    expired: u64,
    started: AtomicBool,
}

impl IndexPlan {
    pub fn collection(&self) -> &CollectionName {
        &self.name
    }

    /// The name of the index.
    pub fn index(&self) -> &str {
        &self.command.name
    }

    /// As it is typed in the database's shell.
    pub fn command(&self) -> &str {
        &self.command.text
    }

    /// How many documents the server deletes as soon as the index is ready, as they were counted
    /// for this plan. `None` for an index that deletes none, ever.
    pub fn expired(&self) -> Option<u64> {
        self.command.expires.then_some(self.expired)
    }

    /// The name that the user must type before the run: that of the collection, when documents
    /// will be deleted.
    pub fn name_to_type(&self) -> Option<&str> {
        (self.expired > 0).then_some(self.name.collection.as_str())
    }
}

/// Why there is no plan of an index, or no run of it. Nothing was written.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum IndexError {
    #[error("Can't create an index: {}.", .0.reason())]
    ReadOnly(DocumentsReadOnly),
    #[error("{0}")]
    Problem(IndexProblem),
    #[error("The collection {0} no longer exists.")]
    NoCollection(CollectionName),
    #[error("The index was not created: {}", in_the_way(.0))]
    Clash(IndexClash),
    #[error("The index was not created: type {0} to go on.")]
    NameNotTyped(String),
    #[error("This plan has run already. Review the index again.")]
    AlreadyRun,
    #[error("{0}")]
    Query(Error),
}

fn in_the_way(clash: &IndexClash) -> String {
    match clash {
        IndexClash::SameKeys(name) => {
            format!(
                "{name} is already an index on the same keys. Drop it first, or change the keys."
            )
        }
        IndexClash::SameName(name) => {
            format!("another index has the name {name}. Give this one another name.")
        }
        IndexClash::OnlyOne { name, kind } => format!(
            "{name} is an index of the kind {kind}, and a collection can have only one of these."
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexProgress {
    /// Never less than before. `None` where the server does not say.
    pub percent: Option<u8>,
    /// The user asked to stop it.
    pub stopping: bool,
}

/// The making of an index. The server goes on with it when nobody waits for its end.
#[derive(Clone)]
pub struct IndexRun {
    started: Instant,
    progress: watch::Receiver<IndexProgress>,
    stop: Arc<watch::Sender<bool>>,
    end: watch::Receiver<Option<IndexEnd>>,
}

impl IndexRun {
    pub fn progress(&self) -> watch::Receiver<IndexProgress> {
        self.progress.clone()
    }

    /// How long it has been going on.
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Has the server drop the index that it is making. It may be ready before that; the end says
    /// what the server has.
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }

    pub async fn end(&self) -> Result<IndexEnd> {
        let mut end = self.end.clone();
        let end = end.wait_for(Option::is_some).await.map_err(|_| closed())?;
        end.clone().ok_or_else(closed)
    }
}

pub type IndexEnd = Result<IndexDone, Box<IndexStopped>>;

/// The server has the index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexDone {
    pub index: String,
    pub how: IndexReady,
    pub elapsed: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexReady {
    Made,
    /// The user asked to stop it, and it was ready by then.
    BeforeTheStop,
    /// The connection was lost, and the server had made it when it was asked again.
    AfterALoss,
}

impl IndexDone {
    /// `Created status_1 in 4.2 s.`; `time` is `elapsed` as the shell writes a time.
    pub fn told(&self, time: &str) -> String {
        let index = &self.index;
        match self.how {
            IndexReady::Made => format!("Created {index} in {time}."),
            IndexReady::BeforeTheStop => {
                format!("Created {index} in {time}: it was ready before it could be stopped.")
            }
            IndexReady::AfterALoss => {
                format!("The connection was lost. The server has created {index} by now.")
            }
        }
    }
}

/// Why the server may not have the index.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{}", self.told())]
pub struct IndexStopped {
    pub name: CollectionName,
    pub index: String,
    pub server: String,
    pub why: IndexStop,
}

#[derive(Debug, Clone, PartialEq)]
pub enum IndexStop {
    /// The user asked for it.
    Stopped,
    /// Someone else dropped it before it was ready.
    Dropped,
    Clash(IndexClash),
    /// So many documents got old enough to be deleted after the review, which found none.
    Expired(u64),
    Refused(IndexRefusal),
    /// No answer came.
    Lost(AfterLoss),
    /// Nothing was sent.
    Query(Error),
}

/// What the server said of an index once the connection to it was lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterLoss {
    GoesOn,
    NotThere,
    /// It does not answer.
    NotKnown,
}

impl IndexStopped {
    /// The filter that finds the documents with the same values.
    pub fn duplicates(&self) -> Option<&str> {
        match &self.why {
            IndexStop::Refused(IndexRefusal::Duplicate { filter, .. }) => Some(filter),
            _ => None,
        }
    }

    fn told(&self) -> String {
        let Self {
            name,
            index,
            server,
            why,
        } = self;
        let why = match why {
            IndexStop::Stopped => {
                return format!("Building {index} was stopped. No index was created.");
            }
            IndexStop::Dropped => {
                return format!(
                    "Someone else dropped {index} while it was being built. No index was created."
                );
            }
            IndexStop::Lost(after) => {
                return match after {
                    AfterLoss::GoesOn => {
                        format!("The connection was lost. The server goes on building {index}.")
                    }
                    AfterLoss::NotThere => format!(
                        "The connection was lost. The server has no index {index} and is not \
                         building it."
                    ),
                    AfterLoss::NotKnown => format!(
                        "The connection was lost, and {server} does not answer. It is not known \
                         whether {index} was created."
                    ),
                };
            }
            IndexStop::Clash(clash) => in_the_way(clash),
            IndexStop::Expired(count) => format!(
                "{} would be deleted by it now, and none when you reviewed it. Review the index \
                 again.",
                counted(*count, "document")
            ),
            IndexStop::Refused(IndexRefusal::Duplicate { values, .. }) => {
                format!("it is unique, but at least two documents have {values}.")
            }
            IndexStop::Refused(refusal) => refused(refusal, name, "create"),
            IndexStop::Query(error) => ended(error),
        };
        format!("The index was not created: {why}")
    }
}

/// `verb`: what the user may not do.
fn refused(refusal: &IndexRefusal, name: &CollectionName, verb: &str) -> String {
    match refusal {
        IndexRefusal::Replaced => {
            format!("{name} was dropped or replaced after you reviewed the index.")
        }
        IndexRefusal::NotAllowed => {
            format!("this user may not {verb} indexes of {name} on this server.")
        }
        IndexRefusal::Stopped => "someone else dropped it.".into(),
        IndexRefusal::NotThere => "there is no index of this name any more.".into(),
        IndexRefusal::Duplicate { values, .. } => format!("two documents have {values}."),
        IndexRefusal::Other(said) => format!("{said}."),
    }
}

pub(crate) fn ended(error: &Error) -> String {
    format!("{}.", error.to_string().trim_end_matches('.'))
}

/// An index that the user wants to drop.
#[derive(Debug, Clone)]
pub struct AskedDrop {
    pub name: CollectionName,
    pub collection: DocumentCollection,
    /// What the messages call the server: the name of its connection.
    pub server: String,
    /// As it was read.
    pub index: DocumentIndex,
    /// The shell counts the connection as one to production.
    pub production: bool,
}

/// An index to be dropped, for the user to read before it.
#[derive(Debug)]
pub struct DropPlan {
    asked: AskedDrop,
    drop: IndexDrop,
    started: AtomicBool,
}

impl DropPlan {
    pub fn collection(&self) -> &CollectionName {
        &self.asked.name
    }

    pub fn index(&self) -> &DocumentIndex {
        &self.asked.index
    }

    /// As it is typed in the database's shell.
    pub fn command(&self) -> &str {
        &self.drop.text
    }

    /// The command that makes the same index again.
    pub fn again(&self) -> &str {
        &self.drop.again
    }

    /// What the history keeps: the command, and how the index can come back.
    pub fn for_history(&self) -> String {
        format!("{} // was: {}", self.drop.text, self.drop.again)
    }

    /// The name that the user must type before the run: that of the index, on production.
    pub fn name_to_type(&self) -> Option<&str> {
        self.asked.production.then_some(self.drop.name.as_str())
    }
}

/// An index that is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexDropped {
    pub index: String,
    /// Those that the collection has now; `None` when they could not be read.
    pub left: Option<Vec<DocumentIndex>>,
}

/// Why an index was not dropped, or not for certain.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum DropError {
    #[error("Can't drop an index: {}.", .0.reason())]
    ReadOnly(DocumentsReadOnly),
    /// The database never drops this one. A sentence.
    #[error("{0}")]
    Never(String),
    #[error("The index was not dropped: type {0} to go on.")]
    NameNotTyped(String),
    #[error("This plan has run already. Review the index again.")]
    AlreadyRun,
    #[error("The collection {0} no longer exists.")]
    NoCollection(CollectionName),
    #[error("{0} is gone already. Nothing was dropped.")]
    Gone(String),
    /// Another one has its name by now.
    #[error(
        "{0} is not as you reviewed it: someone changed it, or made another one with this name. \
         Nothing was dropped."
    )]
    Changed(String),
    /// Asked to stop one that is ready, or was never begun.
    #[error("The server is not building {0} any more.")]
    NotBuilding(String),
    #[error("The index was not dropped: {}", refused(.refusal, .name, "drop"))]
    Refused {
        name: CollectionName,
        refusal: IndexRefusal,
    },
    #[error("The connection was lost. {0} was not dropped.")]
    Lost(String),
    #[error(
        "The connection was lost, and {server} does not answer. It is not known whether {index} \
         was dropped."
    )]
    NotKnown { index: String, server: String },
    #[error("The index was not dropped: {}", ended(.0))]
    Query(Error),
}

impl DocumentsHandle {
    /// Looks for what is in the way of an index, and counts the documents that the server would
    /// delete by it. It writes nothing, and ends when nobody waits for the plan any more.
    pub fn prepare_index(
        &self,
        asked: AskedIndex,
    ) -> impl Future<Output = Result<Arc<IndexPlan>, IndexError>> + Send + 'static + use<> {
        let plan = while_awaited(prepare(self.clone(), asked));
        async move {
            let plan = plan.await;
            plan.unwrap_or_else(|_| Err(IndexError::Query(closed())))
                .map(Arc::new)
        }
    }

    /// Has the server make the index of `plan`, once. `typed` is what the user typed for
    /// [`IndexPlan::name_to_type`]; without the right name nothing is sent.
    pub fn create_index(
        &self,
        plan: &Arc<IndexPlan>,
        typed: Option<&str>,
    ) -> Result<IndexRun, IndexError> {
        self.may_save(&plan.collection)
            .map_err(IndexError::ReadOnly)?;
        if let Some(name) = plan.name_to_type()
            && typed != Some(name)
        {
            return Err(IndexError::NameNotTyped(name.to_owned()));
        }
        let writer = || self.saving().writer().map_err(IndexError::Query);
        let (maker, follower) = (writer()?, writer()?);
        if plan.started.swap(true, Ordering::SeqCst) {
            return Err(IndexError::AlreadyRun);
        }
        let (progress, heard) = watch::channel(IndexProgress {
            percent: None,
            stopping: false,
        });
        let (stop, stopped) = watch::channel(false);
        let (ended, end) = watch::channel(None);
        let started = Instant::now();
        let making = Making {
            plan: Arc::clone(plan),
            started,
            maker,
            follower: Follower {
                plan: Arc::clone(plan),
                writer: follower,
                connected: false,
                stop: stopped,
                progress,
                dropped: false,
            },
        };
        let handle = self.clone();
        tokio::spawn(async move {
            let end = making.run(handle.saving()).await;
            ended.send_replace(Some(end));
        });
        Ok(IndexRun {
            started,
            progress: heard,
            stop: Arc::new(stop),
            end,
        })
    }

    /// Stops an index that [`building`](Self::building) found, and no run follows any more.
    pub fn stop_index(
        &self,
        name: &CollectionName,
        collection: &DocumentCollection,
        server: &str,
        index: &str,
    ) -> impl Future<Output = Result<(), DropError>> + Send + 'static + use<> {
        let readable = self.may_save(collection).map_err(DropError::ReadOnly);
        let (handle, name) = (self.clone(), name.clone());
        let (server, index) = (server.to_owned(), index.to_owned());
        async move {
            readable?;
            let stopped =
                to_the_end(
                    async move { stop_found(handle.saving(), &name, &server, &index).await },
                );
            stopped.await.unwrap_or(Err(DropError::Query(closed())))
        }
    }

    /// The command that drops an index, and the one that makes it again. Nothing is sent.
    pub fn prepare_drop(&self, asked: AskedDrop) -> Result<Arc<DropPlan>, DropError> {
        self.may_save(&asked.collection)
            .map_err(DropError::ReadOnly)?;
        let driver = self.saving().driver();
        let drop = driver.index_drop(&asked.name.collection, &asked.index);
        Ok(Arc::new(DropPlan {
            drop: drop.map_err(DropError::Never)?,
            asked,
            started: AtomicBool::new(false),
        }))
    }

    /// Drops the index of `plan`, once, and reads what is left. `typed` is what the user typed for
    /// [`DropPlan::name_to_type`]; without the right name nothing is sent.
    pub fn drop_index(
        &self,
        plan: &Arc<DropPlan>,
        typed: Option<&str>,
    ) -> impl Future<Output = Result<IndexDropped, DropError>> + Send + 'static + use<> {
        let may = self.may_drop(plan, typed);
        let (handle, plan) = (self.clone(), Arc::clone(plan));
        async move {
            may?;
            let dropped = to_the_end(async move { drop_reviewed(handle.saving(), &plan).await });
            dropped.await.unwrap_or(Err(DropError::Query(closed())))
        }
    }

    fn may_drop(&self, plan: &DropPlan, typed: Option<&str>) -> Result<(), DropError> {
        self.may_save(&plan.asked.collection)
            .map_err(DropError::ReadOnly)?;
        if let Some(name) = plan.name_to_type()
            && typed != Some(name)
        {
            return Err(DropError::NameNotTyped(name.to_owned()));
        }
        match plan.started.swap(true, Ordering::SeqCst) {
            true => Err(DropError::AlreadyRun),
            false => Ok(()),
        }
    }
}

/// Runs `work` until it is done or nobody waits for it any more.
pub(crate) fn while_awaited<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> oneshot::Receiver<T> {
    let (mut reply, answer) = oneshot::channel();
    tokio::spawn(async move {
        let done = tokio::select! {
            done = work => Some(done),
            () = reply.closed() => None,
        };
        if let Some(done) = done {
            let _ = reply.send(done);
        }
    });
    answer
}

/// Runs `work` until it is done, whoever waits for it.
pub(crate) fn to_the_end<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> oneshot::Receiver<T> {
    let (reply, answer) = oneshot::channel();
    tokio::spawn(async move {
        let _ = reply.send(work.await);
    });
    answer
}

async fn prepare(handle: DocumentsHandle, asked: AskedIndex) -> Result<IndexPlan, IndexError> {
    let AskedIndex {
        name,
        collection,
        server,
        index,
    } = asked;
    handle.may_save(&collection).map_err(IndexError::ReadOnly)?;
    let saving = handle.saving();
    let query = |error| IndexError::Query(saving.through_tunnel(error));
    let command = saving.driver().index_command(&name.collection, &index);
    let command = command.map_err(IndexError::Problem)?;
    let mut writer = saving.writer().map_err(IndexError::Query)?;
    writer.connect().await.map_err(query)?;
    let id = match room(saving, &mut *writer, &name, &command).await {
        Ok(id) => id,
        Err(NoRoom::NoCollection) => return Err(IndexError::NoCollection(name)),
        Err(NoRoom::Clash(clash)) => return Err(IndexError::Clash(clash)),
        Err(NoRoom::Query(error)) => return Err(query(error)),
    };
    let expired = match command.expires {
        true => writer.expired(&name, &command).await.map_err(query)?,
        false => 0,
    };
    writer.rest().await;
    Ok(IndexPlan {
        name,
        collection,
        id,
        server,
        command,
        expired,
        started: AtomicBool::new(false),
    })
}

enum NoRoom {
    NoCollection,
    Clash(IndexClash),
    Query(Error),
}

/// Which collection has the name, when nothing in it is in the way of the index.
async fn room(
    saving: &Saving,
    writer: &mut dyn DocumentWriter,
    name: &CollectionName,
    command: &IndexCommand,
) -> Result<CollectionId, NoRoom> {
    let id = writer.collection(name).await.map_err(NoRoom::Query)?;
    let id = id.ok_or(NoRoom::NoCollection)?;
    let there = writer.indexes(name).await.map_err(NoRoom::Query)?;
    match saving.driver().index_clash(command, &there) {
        Some(clash) => Err(NoRoom::Clash(clash)),
        None => Ok(id),
    }
}

/// Resolves when `flag` is true, and never when it can't be any more.
async fn is_set(flag: &watch::Receiver<bool>) {
    if flag.clone().wait_for(|flag| *flag).await.is_err() {
        std::future::pending::<()>().await;
    }
}

struct Making {
    plan: Arc<IndexPlan>,
    started: Instant,
    /// Waits for the answer.
    maker: Box<dyn DocumentWriter>,
    follower: Follower,
}

impl Making {
    async fn run(mut self, saving: &Saving) -> IndexEnd {
        let end = self.make(saving).await;
        self.maker.rest().await;
        self.follower.writer.rest().await;
        let plan = &self.plan;
        let index = plan.command.name.clone();
        match end {
            Ok(how) => Ok(IndexDone {
                index,
                how,
                elapsed: self.started.elapsed(),
            }),
            Err(why) => Err(Box::new(IndexStopped {
                name: plan.name.clone(),
                index,
                server: plan.server.clone(),
                why,
            })),
        }
    }

    async fn make(&mut self, saving: &Saving) -> Result<IndexReady, IndexStop> {
        let plan = Arc::clone(&self.plan);
        let stop = self.follower.stop.clone();
        let query = |error| IndexStop::Query(saving.through_tunnel(error));
        let looked = async {
            self.maker.connect().await.map_err(NoRoom::Query)?;
            let id = room(saving, &mut *self.maker, &plan.name, &plan.command).await?;
            // The user agreed to nothing deleted, and time has passed since.
            let expired = match plan.command.expires && plan.expired == 0 {
                true => {
                    let expired = self.maker.expired(&plan.name, &plan.command).await;
                    expired.map_err(NoRoom::Query)?
                }
                false => 0,
            };
            Ok((id, expired))
        };
        let looked = tokio::select! {
            biased;
            () = is_set(&stop) => return Err(IndexStop::Stopped),
            looked = looked => looked,
        };
        let replaced = IndexStop::Refused(IndexRefusal::Replaced);
        match (looked, plan.id) {
            (Err(NoRoom::NoCollection), _) => return Err(replaced),
            (Err(NoRoom::Clash(clash)), _) => return Err(IndexStop::Clash(clash)),
            (Err(NoRoom::Query(error)), _) => return Err(query(error)),
            (Ok((CollectionId(Some(now)), _)), CollectionId(Some(then))) if now != then => {
                return Err(replaced);
            }
            (Ok((_, expired)), _) if expired > 0 => return Err(IndexStop::Expired(expired)),
            (Ok(_), _) => {}
        }

        let (over, ended) = watch::channel(false);
        let made = {
            let mut create = self.maker.create_index(&plan.name, plan.id, &plan.command);
            let follow = self.follower.follow(ended);
            tokio::pin!(follow);
            let mut made = None;
            loop {
                tokio::select! {
                    biased;
                    answer = &mut create, if made.is_none() => {
                        made = Some(answer);
                        over.send_replace(true);
                    }
                    () = &mut follow => break made,
                }
            }
        };
        let dropped = self.follower.dropped;
        match made {
            Some(Ok(IndexMade::Refused(IndexRefusal::Stopped))) => Err(match dropped {
                true => IndexStop::Stopped,
                false => IndexStop::Dropped,
            }),
            Some(Ok(IndexMade::Refused(refusal))) => Err(IndexStop::Refused(refusal)),
            Some(Ok(IndexMade::Made)) if !dropped => self.still_there().await,
            // Only the list tells which of the two came first.
            Some(Ok(_)) | Some(Err(Error::ConnectionLost { .. })) | None => {
                self.follower.ask().await
            }
            Some(Err(error)) => Err(query(error)),
        }
    }

    /// Made, unless the index is not there: a server can say that it made one when the collection
    /// was dropped at that moment.
    async fn still_there(&mut self) -> Result<IndexReady, IndexStop> {
        let plan = &self.plan;
        let looked = timeout(ASK_FOR, async {
            let id = self.maker.collection(&plan.name).await?;
            Ok::<_, Error>((id, self.maker.indexes(&plan.name).await))
        });
        let Ok(Ok((id, there))) = looked.await else {
            return Ok(IndexReady::Made);
        };
        let replaced = match (id, plan.id) {
            (Some(CollectionId(Some(now))), CollectionId(Some(then))) => now != then,
            (id, _) => id.is_none(),
        };
        let is_plan = |it: &DocumentIndex| it.name == plan.command.name;
        match there {
            _ if replaced => Err(IndexStop::Refused(IndexRefusal::Replaced)),
            Ok(there) if !there.iter().any(is_plan) => Err(IndexStop::Dropped),
            _ => Ok(IndexReady::Made),
        }
    }
}

/// Asks the server how far it is, and has it stop, while the maker waits.
struct Follower {
    plan: Arc<IndexPlan>,
    writer: Box<dyn DocumentWriter>,
    connected: bool,
    stop: watch::Receiver<bool>,
    progress: watch::Sender<IndexProgress>,
    /// The server was told to drop the index, and may have done it.
    dropped: bool,
}

/// What the server has of an index.
enum Has {
    Building,
    Ready,
    Nothing,
}

impl Follower {
    /// Until the maker has its answer, or has none though the server is through.
    async fn follow(&mut self, ended: watch::Receiver<bool>) {
        let mut seen: Option<Instant> = None;
        let mut pause = LOOK_EVERY;
        loop {
            let stopping = self.progress.borrow().stopping;
            tokio::select! {
                biased;
                () = is_set(&ended) => return,
                () = is_set(&self.stop), if !stopping => {
                    self.progress.send_modify(|progress| progress.stopping = true);
                }
                () = sleep(pause) => {}
            }
            let stopping = self.progress.borrow().stopping;
            tokio::select! {
                biased;
                () = is_set(&ended) => return,
                () = self.connect() => {}
            }
            if stopping && self.connected {
                // To its end: nothing may be dropped any more when the answer is read.
                self.drop_it().await;
                seen.get_or_insert_with(Instant::now);
            }
            let building = tokio::select! {
                biased;
                () = is_set(&ended) => return,
                building = self.look() => building,
            };
            match building {
                Some(Some(building)) => {
                    seen = Some(Instant::now());
                    self.progress.send_if_modified(|progress| {
                        let more = building.percent > progress.percent;
                        if more {
                            progress.percent = building.percent;
                        }
                        more
                    });
                }
                Some(None) if seen.is_some_and(|seen| seen.elapsed() > ANSWER_WITHIN) => return,
                _ => {}
            }
            pause = match stopping && self.connected {
                true => DROP_AGAIN,
                false => LOOK_EVERY,
            };
        }
    }

    async fn connect(&mut self) {
        if !self.connected {
            self.connected = self.writer.connect().await.is_ok();
        }
    }

    /// `None` when the server does not say.
    async fn look(&mut self) -> Option<Option<IndexBuilding>> {
        if !self.connected {
            return None;
        }
        match self.writer.building(&self.plan.name).await {
            Ok(all) => Some(all.into_iter().find(|it| it.name == self.plan.command.name)),
            Err(error) => {
                self.connected = matches!(error, Error::Database(_));
                None
            }
        }
    }

    async fn drop_it(&mut self) {
        self.dropped = true;
        let plan = &self.plan;
        let index = plan.command.name.as_str();
        let dropped = self.writer.drop_index(&plan.name, plan.id, index);
        self.connected = matches!(timeout(ASK_FOR, dropped).await, Ok(Ok(_)));
    }

    /// What became of the index. One that is to be stopped is dropped until it is gone.
    async fn ask(&mut self) -> Result<IndexReady, IndexStop> {
        let asked = timeout(ASK_FOR, async {
            loop {
                self.connect().await;
                let stopping = *self.stop.borrow();
                let has = self.has().await;
                match has {
                    Some(Has::Building) if stopping => self.drop_it().await,
                    Some(has) => return has,
                    None => {}
                }
                sleep(DROP_AGAIN).await;
            }
        });
        match (asked.await, self.dropped) {
            (Ok(Has::Ready), true) => Ok(IndexReady::BeforeTheStop),
            (Ok(Has::Ready), false) => Ok(IndexReady::AfterALoss),
            (Ok(Has::Nothing), true) => Err(IndexStop::Stopped),
            (Ok(Has::Nothing), false) => Err(IndexStop::Lost(AfterLoss::NotThere)),
            (Ok(Has::Building), _) => Err(IndexStop::Lost(AfterLoss::GoesOn)),
            (Err(_), _) => Err(IndexStop::Lost(AfterLoss::NotKnown)),
        }
    }

    async fn has(&mut self) -> Option<Has> {
        if !self.connected {
            return None;
        }
        // Asked first: one that gets ready between the two is ready.
        let building = self.look().await;
        if matches!(building, Some(Some(_))) {
            return Some(Has::Building);
        }
        match self.writer.indexes(&self.plan.name).await {
            Ok(there) => {
                let is_there = there.iter().any(|it| it.name == self.plan.command.name);
                Some(match (is_there, building) {
                    (false, _) => Has::Nothing,
                    (true, Some(_)) => Has::Ready,
                    // The list has those that are not ready too.
                    (true, None) => Has::Building,
                })
            }
            // The collection is gone.
            Err(Error::Database(_)) => Some(Has::Nothing),
            Err(_) => {
                self.connected = false;
                None
            }
        }
    }
}

async fn stop_found(
    saving: &Saving,
    name: &CollectionName,
    server: &str,
    index: &str,
) -> Result<(), DropError> {
    let query = |error| DropError::Query(saving.through_tunnel(error));
    let mut writer = saving.writer().map_err(DropError::Query)?;
    writer.connect().await.map_err(query)?;
    let id = writer.collection(name).await.map_err(query)?;
    let id = id.ok_or_else(|| DropError::NoCollection(name.clone()))?;
    let sent = |error| match error {
        Error::ConnectionLost { .. } => DropError::NotKnown {
            index: index.to_owned(),
            server: server.to_owned(),
        },
        error => query(error),
    };
    let building = async |writer: &mut dyn DocumentWriter| {
        let building = writer.building(name).await?;
        Ok(building.iter().any(|it| it.name == index))
    };
    if !building(&mut *writer).await.map_err(query)? {
        writer.rest().await;
        return Err(DropError::NotBuilding(index.to_owned()));
    }
    loop {
        match writer.drop_index(name, id, index).await.map_err(sent)? {
            // The server may not have begun with it yet.
            Ok(()) | Err(IndexRefusal::NotThere) => {}
            Err(refusal) => {
                let name = name.clone();
                return Err(DropError::Refused { name, refusal });
            }
        }
        if !building(&mut *writer).await.map_err(sent)? {
            break;
        }
        sleep(DROP_AGAIN).await;
    }
    writer.rest().await;
    Ok(())
}

async fn drop_reviewed(saving: &Saving, plan: &DropPlan) -> Result<IndexDropped, DropError> {
    let query = |error| DropError::Query(saving.through_tunnel(error));
    let (name, index) = (&plan.asked.name, &plan.drop.name);
    let mut writer = saving.writer().map_err(DropError::Query)?;
    writer.connect().await.map_err(query)?;
    let id = writer.collection(name).await.map_err(query)?;
    let id = id.ok_or_else(|| DropError::NoCollection(name.clone()))?;
    let there = writer.indexes(name).await.map_err(query)?;
    let now = there.iter().find(|it| it.name == *index);
    let gone = || DropError::Gone(index.clone());
    if now.ok_or_else(gone)?.raw != plan.asked.index.raw {
        return Err(DropError::Changed(index.clone()));
    }
    let left = match writer.drop_index(name, id, index).await {
        Ok(Ok(())) => writer.indexes(name).await.ok(),
        Ok(Err(IndexRefusal::NotThere)) => return Err(gone()),
        Ok(Err(refusal)) => {
            let name = name.clone();
            return Err(DropError::Refused { name, refusal });
        }
        Err(Error::ConnectionLost { .. }) => {
            let left = async {
                writer.settle().await?;
                writer.indexes(name).await
            };
            let not_known = |_| DropError::NotKnown {
                index: index.clone(),
                server: plan.asked.server.clone(),
            };
            let left = left.await.map_err(not_known)?;
            if left.iter().any(|it| it.name == *index) {
                return Err(DropError::Lost(index.clone()));
            }
            Some(left)
        }
        Err(error) => return Err(query(error)),
    };
    writer.rest().await;
    Ok(IndexDropped {
        index: index.clone(),
        left,
    })
}
