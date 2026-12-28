//! One change of every document that a filter keeps. The documents are found first and their ids
//! kept, the user reads how many they are and the command, and a run then writes those and no
//! others: up to [`TOGETHER`] of them together, more in groups, so that a run that stops half way
//! still knows how far it came.

use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use qd_core::{
    BulkCommand, BulkSample, BulkWork, CollectionId, CollectionName, DocumentBytes,
    DocumentCollection, DocumentIds, Error, GroupRefusal, GroupWritten, Result, WriteRefusal,
    Written, value_text,
};
use qd_driver::{Canceller, DocumentDriver, DocumentWriter, Settled};
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;

use crate::awake::KeepAwake;
use crate::bulk_end::{
    BulkCount, BulkDone, BulkEnd, BulkStop, BulkStopped, Doubt, RefusedId, Verb,
};
use crate::document_edit::{DocumentsReadOnly, Saving, State, Taken};
use crate::documents::{DocumentsHandle, closed};
use crate::edit::counted;

/// The most documents that are changed all together or not at all, where the server has
/// transactions: more may be too many for its memory.
pub const TOGETHER: usize = 10_000;
/// The most documents of one run, whose ids are all in memory.
pub const MOST_CHANGED: usize = 5_000_000;
/// The most documents of a grid that are read again after a run.
pub const MOST_READ_AGAIN: usize = 10_000;
const SAMPLES: usize = 5;
/// A group starts with this many documents, and has more while they are done fast.
const SMALL_GROUP: usize = 1_000;
const LARGE_GROUP: usize = 5_000;
const FAST: Duration = Duration::from_millis(250);
const SLOW: Duration = Duration::from_secs(1);
/// How long a group is sent again while another program holds one of its documents.
pub(crate) const PATIENCE: Duration = Duration::from_secs(5);
const TRY_AGAIN: Duration = Duration::from_millis(100);
/// A cancel lets the group under way come to its end for this long.
const LAST_GROUP: Duration = Duration::from_secs(1);
/// How many ids one request reads documents for.
const READ_AT_ONCE: usize = 1_000;
/// The most characters of an id in a message.
const ID_CHARS: usize = 60;

/// What the user asks for.
#[derive(Debug, Clone)]
pub struct Bulk {
    pub name: CollectionName,
    pub collection: DocumentCollection,
    /// What the messages call the server: the name of its connection.
    pub server: String,
    /// The one that ran in the tab, so that the user has seen what it finds. `None` for every
    /// document.
    pub filter: Option<DocumentBytes>,
    pub work: BulkWork,
    /// The shell counts the connection as one to production.
    pub production: bool,
}

impl Bulk {
    fn verb(&self) -> Verb {
        match self.work {
            BulkWork::Update(_) => Verb::Update,
            BulkWork::Delete => Verb::Delete,
        }
    }
}

/// How a run writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkWay {
    /// All of the documents, or none of them.
    Together,
    /// Several groups, each of them whole or not at all.
    Groups,
    /// One document after another: the server has no transactions, or not for this collection.
    Each,
}

/// What a run would do, for the user to read before it. Nothing is written until it runs, and it
/// runs once.
pub struct BulkPlan {
    command: BulkCommand,
    collection: DocumentCollection,
    server: String,
    text: String,
    production: bool,
    way: BulkWay,
    ids: DocumentIds,
    samples: Vec<BulkSample>,
    started: AtomicBool,
}

/// Without the command, which holds the user's data.
impl fmt::Debug for BulkPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BulkPlan({}, {:?})", self.command.name, self.ids)
    }
}

impl BulkPlan {
    /// How many documents match.
    pub fn count(&self) -> usize {
        self.ids.len()
    }

    pub fn collection(&self) -> &CollectionName {
        &self.command.name
    }

    pub fn verb(&self) -> Verb {
        match self.command.work {
            BulkWork::Update(_) => Verb::Update,
            BulkWork::Delete => Verb::Delete,
        }
    }

    /// As it is typed in the database's shell. What is sent says the same of the documents found,
    /// by their ids.
    pub fn command(&self) -> &str {
        &self.text
    }

    /// Transactions can't write to it, whatever the server has.
    pub fn is_capped(&self) -> bool {
        self.collection.capped
    }

    pub fn way(&self) -> BulkWay {
        self.way
    }

    /// The first documents.
    pub fn samples(&self) -> &[BulkSample] {
        &self.samples
    }

    /// `1 of these 2 documents would be refused: $inc needs a number.`
    pub fn refused_samples(&self) -> Option<String> {
        let mut refusals = self.samples.iter().filter_map(BulkSample::refusal);
        let first = refusals.next()?;
        let count = 1 + refusals.count();
        Some(match self.samples.len() {
            1 => format!("This document would be refused: {first}."),
            all => format!("{count} of these {all} documents would be refused: {first}."),
        })
    }

    /// The name that the user must type before the run: that of the collection, on production and
    /// when no filter keeps a document out.
    pub fn name_to_type(&self) -> Option<&str> {
        let typed = self.production || self.command.filter.is_none();
        typed.then_some(self.command.name.collection.as_str())
    }

    /// What the ids take in memory, until the plan and its run are gone.
    pub fn memory(&self) -> usize {
        self.ids.heap_bytes()
    }
}

/// Why there is no plan, or no run of it. Nothing was written.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BulkError {
    #[error("Can't {}: {}.", .0.name(), .1.reason())]
    ReadOnly(Verb, DocumentsReadOnly),
    #[error("The collection {0} no longer exists.")]
    NoCollection(CollectionName),
    #[error("{}, so there is nothing to {}.", none_match(*filtered), verb.name())]
    NoneMatch { verb: Verb, filtered: bool },
    /// More than [`MOST_CHANGED`].
    #[error(
        "More than {} match. Add a condition to the filter and {} them in parts.",
        counted(MOST_CHANGED as u64, "document"),
        .0.name()
    )]
    TooMany(Verb),
    /// The server takes no such change, whatever the document.
    #[error("The server refused this change: {}.", .0.said)]
    Refused(WriteRefusal),
    #[error("Nothing was {}: type {name} to go on.", verb.done())]
    NameNotTyped { verb: Verb, name: String },
    #[error("This plan has run already. Review the {} again.", .0.name())]
    AlreadyRun(Verb),
    /// No run stopped with documents left, or it is gone.
    #[error("There is nothing to go on with.")]
    NothingLeft,
    #[error("Another write is still under way.")]
    Busy,
    #[error("{0}")]
    Query(Error),
}

fn none_match(filtered: bool) -> &'static str {
    match filtered {
        true => "No documents match this filter",
        false => "The collection is empty",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BulkProgress {
    pub done: u64,
    pub of: u64,
    /// The user cancelled, and the group under way comes to its end.
    pub stopping: bool,
}

/// A run under way. It goes on when nobody waits for its end.
#[derive(Clone)]
pub struct BulkRun {
    progress: watch::Receiver<BulkProgress>,
    stop: Arc<watch::Sender<bool>>,
    end: watch::Receiver<Option<BulkEnd>>,
}

impl BulkRun {
    pub fn progress(&self) -> watch::Receiver<BulkProgress> {
        self.progress.clone()
    }

    /// Stops after the group under way, or in the middle of it when that takes more than a second.
    /// What the end says then is what the server has.
    pub fn cancel(&self) {
        self.stop.send_replace(true);
    }

    pub async fn end(&self) -> Result<BulkEnd> {
        let mut end = self.end.clone();
        let end = end.wait_for(Option::is_some).await.map_err(|_| closed())?;
        end.clone().ok_or_else(closed)
    }
}

/// The documents being found, for a plan. Dropping it stops that.
pub struct BulkLook {
    found: watch::Receiver<u64>,
    plan: oneshot::Receiver<Result<BulkPlan, BulkError>>,
}

impl BulkLook {
    /// How many documents match so far.
    pub fn found(&self) -> watch::Receiver<u64> {
        self.found.clone()
    }

    pub async fn plan(self) -> Result<Arc<BulkPlan>, BulkError> {
        let plan = self.plan.await;
        plan.unwrap_or_else(|_| Err(BulkError::Query(closed())))
            .map(Arc::new)
    }
}

/// What the last run left, until the next one, or until [`DocumentsHandle::forget_bulk`].
#[derive(Default)]
pub(crate) enum Left {
    #[default]
    Nothing,
    /// The documents from here on.
    Rest(Course),
    /// Nobody knows how the last group ended.
    Doubt(Box<Unsettled>),
}

/// How far a plan has come.
pub(crate) struct Course {
    plan: Arc<BulkPlan>,
    count: BulkCount,
    elapsed: Duration,
}

impl Course {
    /// Where the next group begins.
    fn at(&self) -> usize {
        self.count.through() as usize
    }

    fn stopped(&self, why: BulkStop, doubt: Doubt) -> BulkStopped {
        BulkStopped {
            verb: self.plan.verb(),
            server: self.plan.server.clone(),
            count: self.count,
            why,
            doubt,
            can_continue: false,
            elapsed: self.elapsed,
        }
    }

    fn done(&self) -> BulkDone {
        BulkDone {
            verb: self.plan.verb(),
            count: self.count,
            elapsed: self.elapsed,
        }
    }
}

pub(crate) struct Unsettled {
    course: Course,
    group: Group,
    cancelled: bool,
    /// It knows the transaction in question, or the connection.
    writer: Box<dyn DocumentWriter>,
}

/// A group that got no answer, or not to its commit.
struct Group {
    len: usize,
    /// What the answers said before the commit; `None` when it never came to one, or there is none.
    committing: Option<BulkCount>,
}

/// Why the groups of a run ended before the last.
enum Halt {
    Stop(Box<BulkStop>),
    /// No answer.
    Lost {
        group: Group,
        cancelled: bool,
    },
}

impl Halt {
    fn stop(why: BulkStop) -> Self {
        Self::Stop(Box::new(why))
    }

    fn lost(group: Group, error: &Error) -> Self {
        let cancelled = *error == Error::Cancelled;
        Self::Lost { group, cancelled }
    }
}

impl DocumentsHandle {
    /// Finds the documents of `bulk`, for the user to read what would be done to them. It reads
    /// over a connection of its own, and writes nothing.
    pub fn prepare_bulk(&self, bulk: Bulk) -> Result<BulkLook, BulkError> {
        let verb = bulk.verb();
        self.may_save(&bulk.collection)
            .map_err(|why| BulkError::ReadOnly(verb, why))?;
        let (mut writer, _) = self.take_writer(&mut self.saving().state())?;
        let (found, heard) = watch::channel(0);
        let (mut reply, plan) = oneshot::channel();
        let handle = self.clone();
        tokio::spawn(async move {
            let saving = handle.saving();
            let made = tokio::select! {
                made = prepare(saving, &mut *writer, bulk, &found) => Some(made),
                () = reply.closed() => None,
            };
            writer.rest().await;
            let mut state = saving.state();
            state.canceller = None;
            state.writer = Some(writer);
            drop(state);
            if let Some(made) = made {
                let _ = reply.send(made);
            }
        });
        Ok(BulkLook { found: heard, plan })
    }

    /// Writes what `plan` says, once. `typed` is what the user typed for
    /// [`BulkPlan::name_to_type`]; without the right name nothing is sent.
    pub fn run_bulk(
        &self,
        plan: &Arc<BulkPlan>,
        typed: Option<&str>,
    ) -> Result<BulkRun, BulkError> {
        let verb = plan.verb();
        self.may_save(&plan.collection)
            .map_err(|why| BulkError::ReadOnly(verb, why))?;
        if let Some(name) = plan.name_to_type()
            && typed != Some(name)
        {
            let name = name.to_owned();
            return Err(BulkError::NameNotTyped { verb, name });
        }
        if plan.started.load(Ordering::SeqCst) {
            return Err(BulkError::AlreadyRun(verb));
        }
        let mut state = self.saving().state();
        let (writer, canceller) = self.take_writer(&mut state)?;
        state.left = Left::Nothing;
        drop(state);
        plan.started.store(true, Ordering::SeqCst);
        let course = Course {
            plan: Arc::clone(plan),
            count: BulkCount {
                of: plan.count() as u64,
                ..BulkCount::default()
            },
            elapsed: Duration::ZERO,
        };
        Ok(self.start_run(course, writer, canceller))
    }

    /// Goes on with the documents that the last run left, that which the server refused first. The
    /// user agreed to them with that run.
    pub fn continue_bulk(&self) -> Result<BulkRun, BulkError> {
        let mut state = self.saving().state();
        let course = match std::mem::take(&mut state.left) {
            Left::Rest(course) => course,
            other => {
                state.left = other;
                return Err(BulkError::NothingLeft);
            }
        };
        let (writer, canceller) = match self.take_writer(&mut state) {
            Ok(taken) => taken,
            Err(error) => {
                state.left = Left::Rest(course);
                return Err(error);
            }
        };
        drop(state);
        Ok(self.start_run(course, writer, canceller))
    }

    /// Asks the server once more what became of the last group of a run that ended in
    /// [`Doubt::NotKnown`]. Nothing is sent again.
    pub fn check_bulk(
        &self,
    ) -> impl Future<Output = Result<BulkEnd, BulkError>> + Send + 'static + use<> {
        let started = self.start_check();
        async move {
            let answer = started?.await;
            answer.map_err(|_| BulkError::Query(closed()))
        }
    }

    fn start_check(&self) -> Result<oneshot::Receiver<BulkEnd>, BulkError> {
        let mut state = self.saving().state();
        if state.canceller.is_some() {
            return Err(BulkError::Busy);
        }
        let mut unsettled = match std::mem::take(&mut state.left) {
            Left::Doubt(unsettled) => unsettled,
            other => {
                state.left = other;
                return Err(BulkError::NothingLeft);
            }
        };
        state.canceller = Some(unsettled.writer.canceller());
        drop(state);
        let (reply, answer) = oneshot::channel();
        let handle = self.clone();
        tokio::spawn(async move {
            let ended = unsettled.settle().await;
            let _ = reply.send(handle.saving().ended(ended));
        });
        Ok(answer)
    }

    /// Lets go of what the last run left: its ids take memory.
    pub fn forget_bulk(&self) {
        self.saving().state().left = Left::Nothing;
    }

    /// The first [`MOST_READ_AGAIN`] of `documents` as the server has them now, `None` for one
    /// that is gone.
    pub async fn read_all_again(
        &self,
        name: &CollectionName,
        documents: &[DocumentBytes],
    ) -> Result<Vec<Option<DocumentBytes>>> {
        let driver = self.saving().driver();
        let some = &documents[..documents.len().min(MOST_READ_AGAIN)];
        let mut now = Vec::with_capacity(some.len());
        for some in some.chunks(READ_AT_ONCE) {
            let ids: Vec<_> = some.iter().map(|it| driver.id(&it.0)).collect();
            let asked = ids.iter().flatten().cloned().collect();
            let found = self.documents(name, asked).await?;
            let found = found.iter().flat_map(|batch| batch.iter());
            let mut found: HashMap<_, _> = found
                .filter_map(|it| Some((driver.id(it)?, DocumentBytes(it.to_vec()))))
                .collect();
            now.extend(ids.iter().map(|id| found.remove(id.as_ref()?)));
        }
        Ok(now)
    }

    fn take_writer(&self, state: &mut State) -> Result<Taken, BulkError> {
        let taken = self.saving().take_writer(state);
        taken.map_err(BulkError::Query)?.ok_or(BulkError::Busy)
    }

    fn start_run(
        &self,
        course: Course,
        writer: Box<dyn DocumentWriter>,
        canceller: Arc<dyn Canceller>,
    ) -> BulkRun {
        let (progress, heard) = watch::channel(BulkProgress {
            done: course.count.through(),
            of: course.count.of,
            stopping: false,
        });
        let (stop, stopped) = watch::channel(false);
        let (ended, end) = watch::channel(None);
        let handle = self.clone();
        let driver = Arc::clone(self.saving().driver());
        let run = Run {
            driver,
            course,
            writer,
            stop: stopped,
            progress,
            size: SMALL_GROUP,
            waiting: None,
        };
        tokio::spawn(async move {
            let _awake = KeepAwake::changing();
            let saving = handle.saving();
            let end = run.run(saving, canceller).await;
            ended.send_replace(Some(saving.ended(end)));
        });
        BulkRun {
            progress: heard,
            stop: Arc::new(stop),
            end,
        }
    }
}

async fn prepare(
    saving: &Saving,
    writer: &mut dyn DocumentWriter,
    bulk: Bulk,
    found: &watch::Sender<u64>,
) -> Result<BulkPlan, BulkError> {
    let query = |error| BulkError::Query(saving.through_tunnel(error));
    let driver = saving.driver();
    let verb = bulk.verb();
    let Bulk {
        name,
        collection,
        server,
        filter,
        work,
        production,
    } = bulk;
    writer.connect().await.map_err(query)?;
    let id = writer.collection(&name).await.map_err(query)?;
    let Some(id) = id else {
        return Err(BulkError::NoCollection(name));
    };
    let heard = |count: usize| {
        found.send_replace(count as u64);
    };
    // One more tells that there are too many.
    let most = MOST_CHANGED + 1;
    let ids = writer.ids(&name, filter.as_ref(), most, &heard).await;
    let ids = ids.map_err(query)?;
    if ids.len() > MOST_CHANGED {
        return Err(BulkError::TooMany(verb));
    }
    let ids = tokio::task::spawn_blocking(move || ids.without_twins()).await;
    let ids = ids.map_err(|_| BulkError::Query(closed()))?;
    if ids.is_empty() {
        let filtered = filter.is_some();
        return Err(BulkError::NoneMatch { verb, filtered });
    }
    let change = match &work {
        BulkWork::Update(change) => Some(change),
        BulkWork::Delete => None,
    };
    let samples = writer.samples(&name, &ids, SAMPLES, change).await;
    let samples = samples.map_err(query)?.map_err(BulkError::Refused)?;
    let way = way(&*writer, &collection, ids.len());
    Ok(BulkPlan {
        text: driver.bulk_text(&name.collection, filter.as_ref(), &work),
        command: BulkCommand {
            name,
            id,
            filter,
            work,
        },
        collection,
        server,
        production,
        way,
        ids,
        samples,
        started: AtomicBool::new(false),
    })
}

fn way(writer: &dyn DocumentWriter, collection: &DocumentCollection, count: usize) -> BulkWay {
    if !writer.has_transactions() || collection.capped {
        return BulkWay::Each;
    }
    match count <= TOGETHER {
        true => BulkWay::Together,
        false => BulkWay::Groups,
    }
}

struct Run {
    driver: Arc<dyn DocumentDriver>,
    course: Course,
    writer: Box<dyn DocumentWriter>,
    stop: watch::Receiver<bool>,
    progress: watch::Sender<BulkProgress>,
    /// Of the next group.
    size: usize,
    /// Since when another program has been in the way.
    waiting: Option<Instant>,
}

/// How a run ended, what it left, and the writer when it is free again.
type Ended = (BulkEnd, Left, Option<Box<dyn DocumentWriter>>);

impl Saving {
    /// Makes room for the next write.
    fn ended(&self, (end, left, writer): Ended) -> BulkEnd {
        let mut state = self.state();
        state.canceller = None;
        state.left = left;
        state.writer = writer;
        end
    }
}

impl Run {
    async fn run(mut self, saving: &Saving, canceller: Arc<dyn Canceller>) -> Ended {
        let started = Instant::now();
        let hard = cancel_in_the_end(self.stop.clone(), self.progress.clone(), canceller);
        let halt = tokio::select! {
            biased;
            halt = self.groups() => halt,
            never = hard => match never {},
        };
        self.course.elapsed += started.elapsed();
        let halt = match halt {
            Ok(()) => {
                self.writer.rest().await;
                return (Ok(self.course.done()), Left::Nothing, Some(self.writer));
            }
            Err(halt) => halt,
        };
        let why = match halt {
            Halt::Stop(why) => *why,
            Halt::Lost { group, cancelled } => {
                let unsettled = Unsettled {
                    course: self.course,
                    group,
                    cancelled,
                    writer: self.writer,
                };
                return unsettled.settle().await;
            }
        };
        self.writer.rest().await;
        let why = match why {
            BulkStop::Query(Error::Cancelled) => BulkStop::Cancelled,
            BulkStop::Query(error) => BulkStop::Query(saving.through_tunnel(error)),
            why => why,
        };
        let (stopped, left) = stopped(self.course, why);
        (Err(Box::new(stopped)), left, Some(self.writer))
    }

    async fn groups(&mut self) -> Result<(), Halt> {
        let query = |error| Halt::stop(BulkStop::Query(error));
        let plan = Arc::clone(&self.course.plan);
        let command = &plan.command;
        let replaced = || Halt::stop(BulkStop::Replaced(command.name.clone()));
        self.writer.connect().await.map_err(query)?;
        if way(&*self.writer, &plan.collection, plan.count()) != plan.way {
            return Err(Halt::stop(BulkStop::ServerChanged));
        }
        let now = self.writer.collection(&command.name).await;
        match (now.map_err(query)?, command.id) {
            (None, _) => return Err(replaced()),
            (Some(CollectionId(Some(now))), CollectionId(Some(then))) if now != then => {
                return Err(replaced());
            }
            _ => {}
        }
        // No document at all: what is refused here is refused for each of them.
        let looked = self.writer.write_group(command, &plan.ids, 0..0, false);
        if let Some(refused) = looked.await.map_err(query)?.refused {
            let why = match refused {
                GroupRefusal::Document { refusal, .. } | GroupRefusal::Command(refusal) => {
                    BulkStop::Command(refusal)
                }
                refused => self.why(refused, 0..0).await,
            };
            return Err(Halt::stop(why));
        }
        while self.course.at() < plan.count() {
            if *self.stop.borrow() {
                return Err(Halt::stop(BulkStop::Cancelled));
            }
            let at = self.course.at();
            let range = match plan.way {
                BulkWay::Together => 0..plan.count(),
                BulkWay::Groups => at..plan.count().min(at + self.size),
                BulkWay::Each => at..plan.count().min(at + SMALL_GROUP),
            };
            let started = Instant::now();
            match plan.way {
                BulkWay::Each => self.each(range).await?,
                BulkWay::Together | BulkWay::Groups => self.whole(range).await?,
            }
            self.size = match started.elapsed() {
                fast if fast < FAST => LARGE_GROUP.min(self.size * 2),
                slow if slow > SLOW => SMALL_GROUP.max(self.size / 2),
                _ => self.size,
            };
            let done = self.course.count.through();
            self.progress.send_modify(|progress| progress.done = done);
        }
        Ok(())
    }

    /// Without a transaction: the answer tells what was done, up to a document that is refused.
    async fn each(&mut self, range: Range<usize>) -> Result<(), Halt> {
        let plan = Arc::clone(&self.course.plan);
        let written = self
            .writer
            .write_group(&plan.command, &plan.ids, range.clone(), true)
            .await
            .map_err(|error| {
                let group = Group {
                    len: range.len(),
                    committing: None,
                };
                Halt::lost(group, &error)
            })?;
        let GroupWritten {
            sent,
            matched,
            changed,
            refused,
        } = written;
        let through = match &refused {
            None => sent,
            Some(GroupRefusal::Document { at: Some(at), .. }) => *at,
            Some(_) => matched as usize,
        };
        self.course.count.add(through, matched, changed);
        match refused {
            None => {
                self.waiting = None;
                Ok(())
            }
            Some(refused) if is_busy(&refused) => self.wait().await,
            Some(refused) => Err(Halt::stop(self.why(refused, range).await)),
        }
    }

    /// Until the documents that another program holds are asked for again.
    async fn wait(&mut self) -> Result<(), Halt> {
        let since = *self.waiting.get_or_insert_with(Instant::now);
        if since.elapsed() >= PATIENCE {
            return Err(Halt::stop(BulkStop::Busy));
        }
        tokio::select! {
            () = tokio::time::sleep(TRY_AGAIN) => {}
            _ = self.stop.wait_for(|stop| *stop) => {}
        }
        match *self.stop.borrow() {
            true => Err(Halt::stop(BulkStop::Cancelled)),
            false => Ok(()),
        }
    }

    /// In a transaction, which is sent again as long as another program is in its way.
    async fn whole(&mut self, range: Range<usize>) -> Result<(), Halt> {
        loop {
            let refused = match self.together(range.clone()).await? {
                Ok(count) => {
                    self.course.count.include(count);
                    self.waiting = None;
                    return Ok(());
                }
                Err(refused) => refused,
            };
            if !is_busy(&refused) {
                return Err(Halt::stop(self.why(refused, range).await));
            }
            self.wait().await?;
        }
    }

    async fn together(
        &mut self,
        range: Range<usize>,
    ) -> Result<Result<BulkCount, GroupRefusal>, Halt> {
        let plan = Arc::clone(&self.course.plan);
        let len = range.len();
        let lost = |committing| move |error| Halt::lost(Group { len, committing }, &error);
        self.writer.begin().map_err(lost(None))?;
        let mut count = BulkCount::default();
        let mut at = range.start;
        while at < range.end {
            let written = self
                .writer
                .write_group(&plan.command, &plan.ids, at..range.end, false)
                .await
                .map_err(lost(None))?;
            if let Some(refused) = written.refused {
                return Ok(Err(refused));
            }
            count.add(written.sent, written.matched, written.changed);
            at += written.sent.max(1);
        }
        match self.writer.commit().await.map_err(lost(Some(count)))? {
            Written::Refused(refusal) => Ok(Err(GroupRefusal::Command(refusal))),
            _ => Ok(Ok(count)),
        }
    }

    async fn why(&mut self, refused: GroupRefusal, range: Range<usize>) -> BulkStop {
        let plan = Arc::clone(&self.course.plan);
        let name = || plan.command.name.clone();
        match refused {
            GroupRefusal::Replaced => BulkStop::Replaced(name()),
            GroupRefusal::NotAllowed => BulkStop::NotAllowed(name()),
            GroupRefusal::Command(refusal) => BulkStop::Command(refusal),
            GroupRefusal::Document {
                at: Some(at),
                refusal,
            } => BulkStop::Document(self.refused_id(range.start + at), refusal),
            GroupRefusal::Document { at: None, refusal } => match self.culprit(range).await {
                Some((at, refusal)) => BulkStop::Document(self.refused_id(at), refusal),
                None => BulkStop::Document(None, refusal),
            },
        }
    }

    /// The document that had a whole group refused: the group again, a write for each document,
    /// in a transaction that is given up whatever comes of it.
    async fn culprit(&mut self, range: Range<usize>) -> Option<(usize, WriteRefusal)> {
        let plan = Arc::clone(&self.course.plan);
        self.writer.begin().ok()?;
        let mut at = range.start;
        while at < range.end {
            let some = at..range.end.min(at + SMALL_GROUP);
            let written = self
                .writer
                .write_group(&plan.command, &plan.ids, some, true)
                .await
                .ok()?;
            match written.refused {
                None => at += written.sent.max(1),
                Some(GroupRefusal::Document {
                    at: Some(place),
                    refusal,
                }) if !refusal.busy => {
                    return Some((at + place, refusal));
                }
                Some(_) => return None,
            }
        }
        None
    }

    fn refused_id(&self, at: usize) -> Option<RefusedId> {
        let id = self.driver.kept_id(&self.course.plan.ids, at)?;
        // A value alone is a document with one key.
        let value = self.driver.node(&id.0.0, &[0])?;
        let mut scratch = String::new();
        let shown = value_text(&value, &mut scratch);
        let shown = match shown.char_indices().nth(ID_CHARS) {
            Some((end, _)) => format!("{}…", &shown[..end]),
            None => shown.to_owned(),
        };
        let typed = self.driver.typed_node(&id.0.0, &[0])?;
        let filter = format!("{{{}: {typed}}}", self.driver.id_key());
        Some(RefusedId { id, shown, filter })
    }
}

fn is_busy(refused: &GroupRefusal) -> bool {
    match refused {
        GroupRefusal::Document { refusal, .. } | GroupRefusal::Command(refusal) => refusal.busy,
        GroupRefusal::Replaced | GroupRefusal::NotAllowed => false,
    }
}

/// The end of a run that knows how far it came, and what is left to go on with.
fn stopped(course: Course, why: BulkStop) -> (BulkStopped, Left) {
    let may_go_on = !matches!(
        why,
        BulkStop::Replaced(_) | BulkStop::NotAllowed(_) | BulkStop::ServerChanged
    );
    let mut stopped = course.stopped(why, Doubt::None);
    stopped.can_continue = may_go_on && course.at() > 0;
    let left = match stopped.can_continue {
        true => Left::Rest(course),
        false => Left::Nothing,
    };
    (stopped, left)
}

impl Unsettled {
    async fn settle(mut self) -> Ended {
        let started = Instant::now();
        let settled = self.writer.settle().await;
        self.course.elapsed += started.elapsed();
        let Self {
            mut course,
            group,
            cancelled,
            mut writer,
        } = self;
        let why = |asked| match cancelled {
            true => BulkStop::Cancelled,
            false => BulkStop::Lost { asked },
        };
        let each = course.plan.way == BulkWay::Each;
        match settled {
            Ok(Settled::Read) => {
                writer.rest().await;
                let doubt = Doubt::UpTo(group.len as u64);
                (
                    Err(Box::new(course.stopped(why(false), doubt))),
                    Left::Nothing,
                    Some(writer),
                )
            }
            Ok(settled) => {
                writer.rest().await;
                if let (Settled::Committed, Some(count)) = (settled, group.committing) {
                    course.count.include(count);
                }
                if course.count.through() == course.count.of {
                    return (Ok(course.done()), Left::Nothing, Some(writer));
                }
                let (stopped, left) = stopped(course, why(true));
                (Err(Box::new(stopped)), left, Some(writer))
            }
            // It never came to a commit, so nothing of the group is there.
            Err(_) if !each && group.committing.is_none() => {
                writer.rest().await;
                let (stopped, left) = stopped(course, why(false));
                (Err(Box::new(stopped)), left, Some(writer))
            }
            Err(_) => {
                let doubt = Doubt::NotKnown(group.len as u64);
                let stopped = course.stopped(why(false), doubt);
                let unsettled = Self {
                    course,
                    group,
                    cancelled,
                    writer,
                };
                (
                    Err(Box::new(stopped)),
                    Left::Doubt(Box::new(unsettled)),
                    None,
                )
            }
        }
    }
}

/// Closes the connection when a run that was cancelled does not stop by itself.
async fn cancel_in_the_end(
    mut stop: watch::Receiver<bool>,
    progress: watch::Sender<BulkProgress>,
    canceller: Arc<dyn Canceller>,
) -> std::convert::Infallible {
    if stop.wait_for(|stop| *stop).await.is_ok() {
        progress.send_modify(|progress| progress.stopping = true);
        tokio::time::sleep(LAST_GROUP).await;
        let _ = canceller.cancel().await;
    }
    std::future::pending().await
}
