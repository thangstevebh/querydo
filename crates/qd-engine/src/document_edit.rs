//! Saving documents edited in a grid. The commands are made first, for the user to read, and a save
//! sends those and no others, over a connection of its own: the grid's goes on with its read.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use qd_core::{
    ChangedKey, CollectionKind, CollectionName, ConnectionConfig, DocumentBytes, DocumentChange,
    DocumentCollection, DocumentInsert, DocumentRead, DocumentUpdate, DocumentValue, Error,
    NewDocument, NoDocumentEdit, RefusedWrites, Result, WriteRefusal, Written,
};
use qd_driver::{Canceller, DocumentDriver, DocumentWriter, Paths, Settled};
use secrecy::SecretString;
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::document_bulk::Left;
use crate::documents::{DocumentsHandle, closed, through_tunnel};
use crate::edit::{MOST_DELETED, counted};
use crate::tunnels::SshPaths;

/// How many documents one request reads again, or deletes: more would let the time of a
/// transaction run out on a slow line.
const AT_ONCE: usize = 100;
/// The most rows a message lists.
const ROWS_LISTED: usize = 5;

/// What was edited in the grid of one collection.
#[derive(Debug, Clone)]
pub struct DocumentEdits {
    pub name: CollectionName,
    pub collection: DocumentCollection,
    /// What the messages call the server: the name of its connection.
    pub server: String,
    /// What the grid shows the documents of: a new one may not be among them.
    pub filter: Option<DocumentBytes>,
    pub documents: Vec<EditedDocument>,
    /// One that is edited too is only deleted.
    pub deleted: Vec<DeletedDocument>,
    pub inserted: Vec<NewDocument>,
}

#[derive(Debug, Clone)]
pub struct EditedDocument {
    /// From 0, in the result.
    pub row: usize,
    /// As it was read.
    pub document: DocumentBytes,
    pub changes: Vec<DocumentChange>,
}

#[derive(Debug, Clone)]
pub struct DeletedDocument {
    /// From 0, in the result.
    pub row: usize,
    /// As it was read.
    pub document: DocumentBytes,
}

/// What a command of a save is about. Each number is from 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DocumentRow {
    /// Of the result, to be deleted.
    Deleted(usize),
    /// Of the result.
    Changed(usize),
    /// Of the new documents.
    New(usize),
}

/// As in the middle of a sentence, where it counts from 1.
impl fmt::Display for DocumentRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Deleted(row) | Self::Changed(row) => write!(f, "row {}", row + 1),
            Self::New(row) => write!(f, "new row {}", row + 1),
        }
    }
}

/// Why nothing in a grid of documents can be edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentsReadOnly {
    Connection,
    View(String),
    TimeSeries(String),
    Pipeline,
}

impl DocumentsReadOnly {
    pub(crate) fn reason(&self) -> String {
        match self {
            Self::Connection => "this connection is read-only in querydo".into(),
            Self::View(name) => format!("{name} is a view"),
            Self::TimeSeries(name) => format!("{name} is a time series collection"),
            Self::Pipeline => "result of a pipeline".into(),
        }
    }
}

impl fmt::Display for DocumentsReadOnly {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connection => f.write_str("Read-only connection"),
            _ => write!(f, "Read-only: {}", self.reason()),
        }
    }
}

/// The commands of one save, in the order they are sent.
#[derive(Debug)]
pub struct DocumentSavePlan {
    name: CollectionName,
    server: String,
    filter: Option<DocumentBytes>,
    capped: bool,
    together: bool,
    /// Deleted ones first, new ones last: a new one may take the place of one that goes.
    documents: Vec<Planned>,
}

struct Planned {
    row: DocumentRow,
    id: DocumentValue,
    work: Change,
}

enum Change {
    Delete {
        read: DocumentBytes,
        text: String,
    },
    Update {
        read: DocumentBytes,
        changes: Vec<DocumentChange>,
        update: DocumentUpdate,
    },
    Insert {
        new: DocumentInsert,
        /// The user typed its id, which another document may have.
        id_typed: bool,
    },
}

/// Without the texts, which hold the user's data.
impl fmt::Debug for Planned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Planned({:?})", self.row)
    }
}

impl DocumentSavePlan {
    /// Each with the document it is about.
    pub fn commands(&self) -> impl ExactSizeIterator<Item = (DocumentRow, &str)> {
        self.documents.iter().map(|document| {
            let text = match &document.work {
                Change::Delete { text, .. } => text,
                Change::Update { update, .. } => &update.text,
                Change::Insert { new, .. } => &new.text,
            };
            (document.row, text.as_str())
        })
    }

    /// All of it is saved, or nothing. Otherwise the commands go one after another up to the first
    /// the server refuses, and those before that one stay saved.
    pub fn together(&self) -> bool {
        self.together
    }

    pub fn collection(&self) -> &CollectionName {
        &self.name
    }

    fn rows(&self, from: usize) -> Vec<DocumentRow> {
        self.documents[from..].iter().map(|it| it.row).collect()
    }

    /// Those that were read before.
    fn old(&self) -> &[Planned] {
        let is_old = |it: &Planned| !matches!(it.work, Change::Insert { .. });
        &self.documents[..self.documents.partition_point(is_old)]
    }

    /// Those that go with the one at `from`: deletes are sent together.
    fn group(&self, from: usize) -> Range<usize> {
        let next = self.documents[from..].iter().take(AT_ONCE);
        let deletes = next.take_while(|it| matches!(it.work, Change::Delete { .. }));
        from..from + deletes.count().max(1)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentsSaved {
    pub documents: Vec<SavedDocument>,
    pub elapsed: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedDocument {
    pub row: DocumentRow,
    /// As the server has it after the save. `None` for a deleted one, and when it could not be
    /// read again or was gone by then.
    pub document: Option<DocumentBytes>,
    /// A new one that [`DocumentEdits::filter`] does not keep.
    pub outside_filter: bool,
}

/// Why one document was not saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentProblem {
    /// Another program changed a key that was edited here, or any key of one to be deleted. `None`
    /// when no key tells: it looks the same again, or only the order of its keys is another.
    Changed(Option<ChangedKey>),
    Deleted,
    Refused(WriteRefusal),
}

impl DocumentProblem {
    /// A sentence about `row`.
    fn told(&self, row: DocumentRow) -> String {
        let start = capital(row.to_string());
        match self {
            Self::Changed(Some(key)) => format!("{start} changed since it was read: {key}."),
            Self::Changed(None) => format!("{start} changed since it was read."),
            Self::Deleted => format!("{start} was deleted by someone else."),
            Self::Refused(refusal) if refusal.busy => {
                format!("Another program is changing {row} right now. Save again in a moment.")
            }
            Self::Refused(refusal) => format!("{start}: {}.", refusal.said),
        }
    }
}

/// Why a save did not end as asked. What it saved all the same is in [`saved`](Self::saved).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum DocumentSaveError {
    #[error("Can't save: {}.", .0.reason())]
    ReadOnly(DocumentsReadOnly),
    #[error("Can't save {row}. {why}")]
    NotEditable {
        row: DocumentRow,
        why: NoDocumentEdit,
    },
    #[error(
        "Can't save: rows {} and {} are the same document. Edit only one of them.",
        first + 1,
        second + 1
    )]
    SameDocument { first: usize, second: usize },
    /// More than [`MOST_DELETED`].
    #[error("Can't save: {} to delete. One save deletes up to 10,000.", counted(*.0 as u64, "document"))]
    TooManyDeletes(usize),
    /// The server is not the one the commands were made for: it has transactions now, or has none.
    #[error("Nothing was saved: the server changed since the preview. Review the commands again.")]
    Stale,
    #[error("Nothing was saved. The collection {0} no longer exists. Your edits are kept.")]
    NoCollection(CollectionName),
    #[error("Nothing was saved. {} Your edits are kept.", problem.told(*row))]
    Document {
        row: DocumentRow,
        problem: DocumentProblem,
    },
    /// Every command was taken, and then the whole was not.
    #[error("Nothing was saved. {} Your edits are kept.", all_refused("commit", .0))]
    NotCommitted(WriteRefusal),
    /// The documents to delete, together, and the server does not say for which of them.
    #[error("Nothing was saved. {} Your edits are kept.", all_refused("delete the documents", .0))]
    NotDeleted(WriteRefusal),
    /// Not saved together: the commands before that of `row` were.
    #[error(
        "Saved {} of {} {}s, then stopped. {} {} not saved and {} your edits.",
        saved.len(),
        saved.len() + not_saved.len(),
        thing(saved, &[not_saved]),
        problem.told(*row),
        rows_are(not_saved),
        keep(not_saved)
    )]
    Stopped {
        saved: Vec<SavedDocument>,
        row: DocumentRow,
        problem: DocumentProblem,
        /// `row` and those after it.
        not_saved: Vec<DocumentRow>,
    },
    /// No answer came to a command, and the server told afterwards what became of it.
    #[error("{} {}", ended_early(*cancelled), found(saved, not_saved))]
    Interrupted {
        cancelled: bool,
        saved: Vec<SavedDocument>,
        not_saved: Vec<DocumentRow>,
    },
    /// As [`Interrupted`](Self::Interrupted), and the server does not answer:
    /// [`DocumentsHandle::check_save`] asks it once more.
    #[error("{}", not_known(*cancelled, server, saved, unknown, not_saved))]
    Unknown {
        cancelled: bool,
        server: String,
        saved: Vec<SavedDocument>,
        unknown: Vec<DocumentRow>,
        not_saved: Vec<DocumentRow>,
    },
    /// The server could not be reached, or was lost before anything could be saved.
    #[error("{}", nothing_saved(.0))]
    Query(Error),
    #[error("Another save is still under way.")]
    Busy,
}

impl DocumentSaveError {
    pub fn saved(&self) -> &[SavedDocument] {
        match self {
            Self::Stopped { saved, .. }
            | Self::Interrupted { saved, .. }
            | Self::Unknown { saved, .. } => saved,
            _ => &[],
        }
    }
}

fn nothing_saved(error: &Error) -> String {
    let why = match error {
        Error::Cancelled => "the save was cancelled".into(),
        error => error.to_string(),
    };
    format!(
        "Nothing was saved: {}. Your edits are kept.",
        why.trim_end_matches('.')
    )
}

fn all_refused(what: &str, refusal: &WriteRefusal) -> String {
    match refusal.busy {
        true => "Another program is changing one of these documents right now. Save again in a \
                 moment."
            .into(),
        false => format!("The server refused to {what}: {}.", refusal.said),
    }
}

fn capital(text: String) -> String {
    let (first, rest) = text.split_at(1);
    first.to_uppercase() + rest
}

/// `row 3`, `rows 3 and 6 and new row 1`, `rows 3, 6, 7, 9, 12 and 40 more`.
fn rows_text(rows: &[DocumentRow]) -> String {
    let (mut loaded, mut new) = (Vec::new(), Vec::new());
    for row in rows {
        match row {
            DocumentRow::Deleted(row) | DocumentRow::Changed(row) => loaded.push(row + 1),
            DocumentRow::New(row) => new.push(row + 1),
        }
    }
    // They come in the order of the commands: deletes before the rest.
    loaded.sort_unstable();
    let kinds = [("row", loaded), ("new row", new)].into_iter();
    let kinds = kinds.filter(|(_, rows)| !rows.is_empty());
    let kinds: Vec<String> = kinds.map(|(name, rows)| listed(name, &rows)).collect();
    kinds.join(" and ")
}

fn listed(name: &str, rows: &[usize]) -> String {
    let joined = |rows: &[usize]| {
        let rows: Vec<String> = rows.iter().map(usize::to_string).collect();
        rows.join(", ")
    };
    match rows {
        [row] => format!("{name} {row}"),
        [before @ .., last] if rows.len() <= ROWS_LISTED + 1 => {
            format!("{name}s {} and {last}", joined(before))
        }
        _ => {
            let more = rows.len() - ROWS_LISTED;
            format!("{name}s {} and {more} more", joined(&rows[..ROWS_LISTED]))
        }
    }
}

fn rows_are(rows: &[DocumentRow]) -> String {
    let are = if rows.len() == 1 { "is" } else { "are" };
    capital(format!("{} {are}", rows_text(rows)))
}

fn ended_early(cancelled: bool) -> &'static str {
    match cancelled {
        true => "The save was cancelled.",
        false => "The connection was lost while saving.",
    }
}

/// What the messages count: a document that is gone is not a saved document.
fn thing(saved: &[SavedDocument], others: &[&[DocumentRow]]) -> &'static str {
    let saved = saved.iter().map(|it| &it.row);
    let mut all = saved.chain(others.iter().copied().flatten());
    match all.any(|row| matches!(row, DocumentRow::Deleted(_))) {
        true => "change",
        false => "document",
    }
}

fn the(count: usize, thing: &str) -> String {
    match count {
        1 => format!("the {thing}"),
        _ => format!("the {count} {thing}s"),
    }
}

fn found(saved: &[SavedDocument], not_saved: &[DocumentRow]) -> String {
    let thing = thing(saved, &[not_saved]);
    let of = saved.len() + not_saved.len();
    let things = the(of, thing);
    let saved = saved.len();
    if saved == 0 {
        let none = if of == 1 { "it" } else { "none of them" };
        let was = if of == 1 { "was not" } else { "was" };
        return format!(
            "querydo asked the server about {things} again: {none} {was} saved. Your edits \
             are kept."
        );
    }
    if saved == of {
        let all = match of {
            1 => "it was saved".into(),
            _ => format!("all {of} were saved"),
        };
        let asked = match thing {
            "document" => format!("read {things}"),
            _ => format!("asked the server about {things}"),
        };
        return format!("querydo {asked} again: {all}.");
    }
    format!(
        "querydo asked the server about {things} again: {saved} of {of} saved. {} not saved \
         and {} your edits.",
        rows_are(not_saved),
        keep(not_saved)
    )
}

fn keep(rows: &[DocumentRow]) -> &'static str {
    if rows.len() == 1 { "keeps" } else { "keep" }
}

fn not_known(
    cancelled: bool,
    server: &str,
    saved: &[SavedDocument],
    unknown: &[DocumentRow],
    not_saved: &[DocumentRow],
) -> String {
    let ended = ended_early(cancelled).trim_end_matches('.');
    let thing = thing(saved, &[unknown, not_saved]);
    let of = saved.len() + unknown.len() + not_saved.len();
    let start = format!("{ended}, and {server} does not answer.");
    if of == unknown.len() {
        let was = if of == 1 { "was" } else { "were" };
        let things = the(of, thing);
        return format!(
            "{start} It is not known whether {things} {was} saved. Your edits are kept."
        );
    }
    let mut told = start;
    if !saved.is_empty() {
        told.push_str(&format!(" {} of {of} {thing}s saved.", saved.len()));
    }
    let rows = rows_text(unknown);
    let was = if unknown.len() == 1 { "was" } else { "were" };
    told.push_str(&format!(" It is not known whether {rows} {was} saved."));
    if !not_saved.is_empty() {
        told.push_str(&format!(" {} not saved.", rows_are(not_saved)));
    }
    told.push_str(" Your edits are kept.");
    told
}

/// What a handle keeps for its saves.
pub(crate) struct Saving {
    driver: Arc<dyn DocumentDriver>,
    config: ConnectionConfig,
    secret: Option<SecretString>,
    paths: Arc<dyn Paths>,
    tunnel: Option<Arc<SshPaths>>,
    transactions: bool,
    state: Mutex<State>,
}

#[derive(Default)]
pub(crate) struct State {
    /// Of the save under way, or of the change of many documents.
    pub canceller: Option<Arc<dyn Canceller>>,
    /// Between two saves. It knows a transaction that the server was never told to give up.
    pub writer: Option<Box<dyn DocumentWriter>>,
    /// The last save, when nobody knows how it ended.
    unsettled: Option<Unsettled>,
    /// Of the last change of many documents. A save in between leaves it alone: it may mend the
    /// document that the change stopped at.
    pub left: Left,
}

/// A writer, and what cancels its next write.
pub(crate) type Taken = (Box<dyn DocumentWriter>, Arc<dyn Canceller>);

impl Saving {
    pub(crate) fn new(
        driver: Arc<dyn DocumentDriver>,
        config: ConnectionConfig,
        secret: Option<SecretString>,
        paths: Arc<dyn Paths>,
        tunnel: Option<Arc<SshPaths>>,
        transactions: bool,
    ) -> Self {
        Self {
            driver,
            config,
            secret,
            paths,
            tunnel,
            transactions,
            state: Mutex::default(),
        }
    }

    /// Another one than that of the saves.
    pub(crate) fn writer(&self) -> Result<Box<dyn DocumentWriter>> {
        let paths = Arc::clone(&self.paths);
        self.driver
            .writer(&self.config, self.secret.as_ref(), paths)
    }

    fn explained(&self, error: Error) -> DocumentSaveError {
        DocumentSaveError::Query(self.through_tunnel(error))
    }

    pub(crate) fn through_tunnel(&self, error: Error) -> Error {
        through_tunnel(self.tunnel.as_deref(), error)
    }

    pub(crate) fn driver(&self) -> &Arc<dyn DocumentDriver> {
        &self.driver
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// The writer of `state` for something else than a save, and what cancels it from now on.
    /// `None` while another write is under way.
    pub(crate) fn take_writer(&self, state: &mut State) -> Result<Option<Taken>> {
        if state.canceller.is_some() {
            return Ok(None);
        }
        let mut writer = match state.writer.take() {
            Some(writer) => writer,
            None => self.writer()?,
        };
        let canceller = writer.canceller();
        state.canceller = Some(Arc::clone(&canceller));
        state.unsettled = None;
        Ok(Some((writer, canceller)))
    }
}

type Saved = Result<DocumentsSaved, DocumentSaveError>;

impl DocumentsHandle {
    /// Whether the documents `read` gives can be edited, as far as their collection goes.
    pub fn editable(
        &self,
        collection: &DocumentCollection,
        read: &DocumentRead,
    ) -> Result<(), DocumentsReadOnly> {
        self.may_save(collection)?;
        match read {
            DocumentRead::Find { .. } => Ok(()),
            DocumentRead::Pipeline(_) => Err(DocumentsReadOnly::Pipeline),
        }
    }

    pub(crate) fn may_write(&self) -> Result<(), DocumentsReadOnly> {
        match self.saving().config.read_only {
            true => Err(DocumentsReadOnly::Connection),
            false => Ok(()),
        }
    }

    pub(crate) fn may_save(
        &self,
        collection: &DocumentCollection,
    ) -> Result<(), DocumentsReadOnly> {
        self.may_write()?;
        let name = collection.name.clone();
        match collection.kind {
            CollectionKind::Collection => Ok(()),
            CollectionKind::View { .. } => Err(DocumentsReadOnly::View(name)),
            CollectionKind::TimeSeries => Err(DocumentsReadOnly::TimeSeries(name)),
        }
    }

    /// The commands that save `edits`, for the user to read; nothing is sent. A document whose
    /// changes change nothing has none.
    pub fn prepare_save(
        &self,
        edits: DocumentEdits,
    ) -> Result<DocumentSavePlan, DocumentSaveError> {
        self.may_save(&edits.collection)
            .map_err(DocumentSaveError::ReadOnly)?;
        let Saving {
            driver,
            transactions,
            ..
        } = self.saving();
        let collection = &edits.name.collection;
        if edits.deleted.len() > MOST_DELETED {
            return Err(DocumentSaveError::TooManyDeletes(edits.deleted.len()));
        }
        let of = |row: DocumentRow, read: &DocumentBytes| {
            let why = NoDocumentEdit::NoId;
            let id = driver.id(&read.0);
            id.ok_or(DocumentSaveError::NotEditable { row, why })
        };
        let mut documents: Vec<Planned> = Vec::new();
        let mut seen: HashMap<DocumentValue, usize> = HashMap::new();
        let mut gone: HashSet<usize> = HashSet::new();
        for DeletedDocument { row, document } in edits.deleted {
            gone.insert(row);
            let id = of(DocumentRow::Deleted(row), &document)?;
            seen.insert(id.clone(), row);
            documents.push(Planned {
                row: DocumentRow::Deleted(row),
                work: Change::Delete {
                    text: driver.deletion(collection, &id),
                    read: document,
                },
                id,
            });
        }
        for edited in edits.documents {
            if gone.contains(&edited.row) {
                continue;
            }
            let row = DocumentRow::Changed(edited.row);
            let update = driver
                .update(collection, &edited.document.0, &edited.changes)
                .map_err(|why| DocumentSaveError::NotEditable { row, why })?;
            let Some(update) = update else {
                continue;
            };
            let id = of(row, &edited.document)?;
            if let Some(first) = seen.insert(id.clone(), edited.row) {
                let second = edited.row;
                return Err(DocumentSaveError::SameDocument { first, second });
            }
            documents.push(Planned {
                row,
                id,
                work: Change::Update {
                    read: edited.document,
                    changes: edited.changes,
                    update,
                },
            });
        }
        for (at, new) in edits.inserted.into_iter().enumerate() {
            let row = DocumentRow::New(at);
            let insert = driver.insert(collection, &new);
            let insert = insert.map_err(|why| DocumentSaveError::NotEditable { row, why })?;
            documents.push(Planned {
                row,
                id: insert.id.clone(),
                work: Change::Insert {
                    id_typed: insert.id != new.id,
                    new: insert,
                },
            });
        }
        let capped = edits.collection.capped;
        Ok(DocumentSavePlan {
            name: edits.name,
            server: edits.server,
            filter: edits.filter,
            capped,
            together: *transactions && !capped,
            documents,
        })
    }

    /// Reads the documents of `plan` again, compares them with what was edited, and sends its
    /// commands. It starts at once, and goes on when nobody waits for its end.
    pub fn save(
        &self,
        plan: Arc<DocumentSavePlan>,
    ) -> impl Future<Output = Saved> + Send + 'static + use<> {
        self.start_save(Work::Save(plan))
    }

    /// Asks the server once more what became of the save that ended in
    /// [`DocumentSaveError::Unknown`]. Nothing of it is sent again.
    pub fn check_save(&self) -> impl Future<Output = Saved> + Send + 'static + use<> {
        self.start_save(Work::Check)
    }

    fn start_save(&self, work: Work) -> impl Future<Output = Saved> + Send + 'static + use<> {
        let started = self.started(work);
        async move {
            let answer = started?.await;
            answer.unwrap_or_else(|_| Err(DocumentSaveError::Query(closed())))
        }
    }

    fn started(&self, work: Work) -> Result<oneshot::Receiver<Saved>, DocumentSaveError> {
        let mut state = self.saving().state();
        if state.canceller.is_some() {
            return Err(DocumentSaveError::Busy);
        }
        let last = state.unsettled.take();
        let work = match (work, last) {
            (Work::Save(plan), _) => Ok(plan),
            (Work::Check, Some(last)) => Err(last),
            (Work::Check, None) => {
                let error = Error::Unsupported("no save to ask about".into());
                return Err(DocumentSaveError::Query(error));
            }
        };
        let mut writer = match state.writer.take() {
            Some(writer) => writer,
            None => self.saving().writer().map_err(DocumentSaveError::Query)?,
        };
        // Taken here, so that a cancel right after this call is not lost.
        state.canceller = Some(writer.canceller());
        let (reply, answer) = oneshot::channel();
        let handle = self.clone();
        tokio::spawn(async move {
            let saving = handle.saving();
            let End { saved, unsettled } = match work {
                Ok(plan) => save(saving, &mut *writer, plan).await,
                Err(last) => last.settle(saving, &mut *writer).await,
            };
            let mut state = saving.state();
            state.canceller = None;
            state.writer = Some(writer);
            state.unsettled = unsettled;
            drop(state);
            let _ = reply.send(saved);
        });
        Ok(answer)
    }

    /// Stops the save under way. What it says then is what the server has: the save may have been
    /// through.
    pub async fn cancel_save(&self) -> Result<()> {
        let canceller = self.saving().state().canceller.clone();
        match canceller {
            Some(canceller) => canceller.cancel().await,
            None => Ok(()),
        }
    }

    /// `document` as the server has it now; `None` when it is gone.
    pub async fn read_again(
        &self,
        name: &CollectionName,
        document: &DocumentBytes,
    ) -> Result<Option<DocumentBytes>> {
        let driver = &self.saving().driver;
        let id = driver
            .id(&document.0)
            .ok_or_else(|| Error::Unsupported("a document without an _id".into()))?;
        let found = self.documents(name, vec![id.clone()]).await?;
        let mut found = found.iter().flat_map(|batch| batch.iter());
        let found = found.find(|found| driver.id(found).as_ref() == Some(&id));
        Ok(found.map(|found| DocumentBytes(found.to_vec())))
    }
}

enum Work {
    Save(Arc<DocumentSavePlan>),
    Check,
}

struct End {
    saved: Saved,
    unsettled: Option<Unsettled>,
}

impl End {
    fn known(saved: Saved) -> Self {
        Self {
            saved,
            unsettled: None,
        }
    }
}

/// What stopped the commands of a save.
enum Stop {
    /// Nothing is saved.
    Nothing(DocumentSaveError),
    /// The commands before this one stay saved.
    At(usize, DocumentProblem),
    /// No answer to these commands, or to the commit of all of them.
    Lost {
        in_doubt: Range<usize>,
        cancelled: bool,
    },
}

async fn save(
    saving: &Saving,
    writer: &mut dyn DocumentWriter,
    plan: Arc<DocumentSavePlan>,
) -> End {
    let started = Instant::now();
    if plan.documents.is_empty() {
        return End::known(Ok(DocumentsSaved {
            documents: Vec::new(),
            elapsed: started.elapsed(),
        }));
    }
    let all = plan.documents.len();
    let stop = commands(saving, writer, &plan).await;
    let error = match stop {
        Ok(()) => {
            let elapsed = started.elapsed();
            let documents = stored(&*saving.driver, writer, &plan, all).await;
            writer.rest().await;
            return End::known(Ok(DocumentsSaved { documents, elapsed }));
        }
        Err(Stop::Nothing(error)) => error,
        Err(Stop::At(0, problem)) => DocumentSaveError::Document {
            row: plan.documents[0].row,
            problem,
        },
        Err(Stop::At(at, problem)) => DocumentSaveError::Stopped {
            saved: stored(&*saving.driver, writer, &plan, at).await,
            row: plan.documents[at].row,
            problem,
            not_saved: plan.rows(at),
        },
        Err(Stop::Lost {
            in_doubt,
            cancelled,
        }) => {
            let unsettled = Unsettled {
                plan,
                in_doubt,
                cancelled,
            };
            return unsettled.settle(saving, writer).await;
        }
    };
    writer.rest().await;
    End::known(Err(error))
}

async fn commands(
    saving: &Saving,
    writer: &mut dyn DocumentWriter,
    plan: &DocumentSavePlan,
) -> Result<(), Stop> {
    let driver = &*saving.driver;
    let nothing = |error| Stop::Nothing(saving.explained(error));
    let refused = |document: &Planned, problem| {
        let row = document.row;
        Stop::Nothing(DocumentSaveError::Document { row, problem })
    };
    let lost = |in_doubt, error: &Error| Stop::Lost {
        in_doubt,
        cancelled: *error == Error::Cancelled,
    };
    writer.connect().await.map_err(nothing)?;
    if plan.together != (writer.has_transactions() && !plan.capped) {
        return Err(Stop::Nothing(DocumentSaveError::Stale));
    }
    if !writer.exists(&plan.name).await.map_err(nothing)? {
        let gone = DocumentSaveError::NoCollection(plan.name.clone());
        return Err(Stop::Nothing(gone));
    }
    if plan.together {
        writer.begin().map_err(nothing)?;
    }
    for documents in plan.old().chunks(AT_ONCE) {
        let found = look(driver, writer, plan, documents).await;
        if let Some((at, problem)) = found.map_err(nothing)? {
            return Err(refused(&documents[at], problem));
        }
    }
    let mut at = 0;
    while at < plan.documents.len() {
        let group = plan.group(at);
        match send(driver, writer, plan, &plan.documents[group.clone()]).await {
            Ok(None) => at = group.end,
            Ok(Some(NotSaved::From(place, problem))) => {
                at += place;
                return Err(match plan.together {
                    true => refused(&plan.documents[at], problem),
                    false => Stop::At(at, problem),
                });
            }
            Ok(Some(NotSaved::Together(refusal))) => {
                return Err(Stop::Nothing(DocumentSaveError::NotDeleted(refusal)));
            }
            // Never committed, so never saved.
            Err(error) if plan.together => return Err(nothing(error)),
            Err(error) => return Err(lost(group, &error)),
        }
    }
    if !plan.together {
        return Ok(());
    }
    match writer.commit().await {
        Ok(Written::Refused(refusal)) => {
            Err(Stop::Nothing(DocumentSaveError::NotCommitted(refusal)))
        }
        Ok(_) => Ok(()),
        Err(error) => Err(lost(0..plan.documents.len(), &error)),
    }
}

/// What was not saved of a group.
enum NotSaved {
    /// The document at this place, and those after it.
    From(usize, DocumentProblem),
    /// None of it, in a transaction, and the server does not say for which document.
    Together(WriteRefusal),
}

/// `group` is one of [`DocumentSavePlan::group`].
async fn send(
    driver: &dyn DocumentDriver,
    writer: &mut dyn DocumentWriter,
    plan: &DocumentSavePlan,
    group: &[Planned],
) -> Result<Option<NotSaved>> {
    let written = match &group[0].work {
        Change::Delete { .. } => return delete(driver, writer, plan, group).await,
        Change::Update { update, .. } => writer.update(&plan.name, update).await?,
        Change::Insert { new, .. } => writer.insert(&plan.name, &new.document).await?,
    };
    let problem = match written {
        Written::Saved => return Ok(None),
        Written::Refused(refusal) => DocumentProblem::Refused(refusal),
        Written::NotFound => {
            let found = look(driver, writer, plan, group).await;
            let found = found.ok().flatten().map(|(_, problem)| problem);
            found.unwrap_or(DocumentProblem::Changed(None))
        }
    };
    Ok(Some(NotSaved::From(0, problem)))
}

async fn delete(
    driver: &dyn DocumentDriver,
    writer: &mut dyn DocumentWriter,
    plan: &DocumentSavePlan,
    mut group: &[Planned],
) -> Result<Option<NotSaved>> {
    let mut changed = None;
    // The command does not say what the document was. A transaction keeps it as it was looked at;
    // without one, the look at the first of many may be a while ago.
    if !plan.together && plan.old().len() > AT_ONCE {
        changed = look(driver, writer, plan, group).await?;
        if let Some((at, _)) = &changed {
            group = &group[..*at];
        }
    }
    let changed = changed.map(|(at, problem)| NotSaved::From(at, problem));
    if group.is_empty() {
        return Ok(changed);
    }
    let Some(refused) = writer.delete(&plan.name, &ids(group)).await? else {
        return Ok(changed);
    };
    let RefusedWrites { from, refusal } = refused;
    if plan.together {
        let only = (group.len() == 1).then_some(0);
        return Ok(Some(
            match from.filter(|from| *from < group.len()).or(only) {
                Some(place) => NotSaved::From(place, DocumentProblem::Refused(refusal)),
                None => NotSaved::Together(refusal),
            },
        ));
    }
    // One that refuses the whole command may have done a part of it.
    let now = read(driver, writer, plan, group, None).await?;
    let left = group.iter().position(|it| now.contains_key(&it.id));
    Ok(match left {
        Some(place) => Some(NotSaved::From(place, DocumentProblem::Refused(refusal))),
        None => changed,
    })
}

fn ids<'a>(documents: impl IntoIterator<Item = &'a Planned>) -> Vec<DocumentValue> {
    documents.into_iter().map(|it| it.id.clone()).collect()
}

async fn read<'a>(
    driver: &dyn DocumentDriver,
    writer: &mut dyn DocumentWriter,
    plan: &DocumentSavePlan,
    documents: impl IntoIterator<Item = &'a Planned>,
    filter: Option<&DocumentBytes>,
) -> Result<HashMap<DocumentValue, DocumentBytes>> {
    let ids = ids(documents);
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let found = writer.documents(&plan.name, &ids, filter).await?;
    let found = found.iter().flat_map(|batch| batch.iter());
    Ok(found
        .filter_map(|found| Some((driver.id(found)?, DocumentBytes(found.to_vec()))))
        .collect())
}

/// Reads `documents` again: the first that is not as it was.
async fn look(
    driver: &dyn DocumentDriver,
    writer: &mut dyn DocumentWriter,
    plan: &DocumentSavePlan,
    documents: &[Planned],
) -> Result<Option<(usize, DocumentProblem)>> {
    let now = read(driver, writer, plan, documents, None).await?;
    // To the server `5` is `5.0`: a delete would take one that nobody here has seen.
    let mut found = now.keys();
    let other = found.any(|id| documents.iter().all(|it| it.id != *id));
    let mut documents = documents.iter().enumerate();
    Ok(documents.find_map(|(at, it)| {
        let now = now.get(&it.id);
        let taken = || (other && now.is_none()).then_some(DocumentProblem::Deleted);
        Some((at, compare(driver, it, now).or_else(taken)?))
    }))
}

fn compare(
    driver: &dyn DocumentDriver,
    document: &Planned,
    now: Option<&DocumentBytes>,
) -> Option<DocumentProblem> {
    match (&document.work, now) {
        // One to be deleted that is gone is as the user wants it.
        (Change::Insert { .. }, _) | (Change::Delete { .. }, None) => None,
        (Change::Update { .. }, None) => Some(DocumentProblem::Deleted),
        (Change::Update { read, changes, .. }, Some(now)) => {
            let changed = driver.changed_since(&read.0, &now.0, changes);
            changed.map(|key| DocumentProblem::Changed(Some(key)))
        }
        (Change::Delete { read, .. }, Some(now)) => {
            (read != now).then(|| DocumentProblem::Changed(driver.difference(&read.0, &now.0)))
        }
    }
}

/// The first `count` documents of `plan` as the server has them. They are saved, whatever happens
/// here.
async fn stored(
    driver: &dyn DocumentDriver,
    writer: &mut dyn DocumentWriter,
    plan: &DocumentSavePlan,
    count: usize,
) -> Vec<SavedDocument> {
    let is_new = |it: &&Planned| matches!(it.work, Change::Insert { .. });
    let is_there = |it: &&Planned| !matches!(it.work, Change::Delete { .. });
    let mut all = Vec::with_capacity(count);
    for documents in plan.documents[..count].chunks(AT_ONCE) {
        let there = documents.iter().filter(is_there);
        let now = read(driver, writer, plan, there, None).await;
        let mut now = now.unwrap_or_default();
        let kept = match &plan.filter {
            Some(filter) => {
                let new = documents.iter().filter(is_new);
                read(driver, writer, plan, new, Some(filter)).await.ok()
            }
            None => None,
        };
        all.extend(documents.iter().map(|it| {
            // A new one may have the id of one that was deleted.
            let document = is_there(&it).then(|| now.remove(&it.id)).flatten();
            let kept = kept.as_ref().is_none_or(|kept| kept.contains_key(&it.id));
            SavedDocument {
                row: it.row,
                outside_filter: is_new(&it) && document.is_some() && !kept,
                document,
            }
        }));
    }
    all
}

/// Whether the command of `document` was done, by what the server has now.
fn is_done(driver: &dyn DocumentDriver, document: &Planned, now: Option<&DocumentBytes>) -> bool {
    match &document.work {
        Change::Delete { .. } => now.is_none(),
        Change::Update { changes, .. } => now.is_some_and(|now| driver.holds(&now.0, changes)),
        // Nobody else has an id made here.
        Change::Insert { new, id_typed } => {
            now.is_some_and(|now| !id_typed || *now == new.document)
        }
    }
}

/// A save with commands that got no answer.
struct Unsettled {
    plan: Arc<DocumentSavePlan>,
    /// Those before these are saved, those after them were not sent.
    in_doubt: Range<usize>,
    cancelled: bool,
}

impl Unsettled {
    async fn settle(self, saving: &Saving, writer: &mut dyn DocumentWriter) -> End {
        let driver = &*saving.driver;
        let Some(count) = self.count(driver, writer).await else {
            let rows = self.plan.rows(0);
            let not_read = |&row: &DocumentRow| SavedDocument {
                row,
                document: None,
                outside_filter: false,
            };
            let Range { start, end } = self.in_doubt;
            let error = DocumentSaveError::Unknown {
                cancelled: self.cancelled,
                server: self.plan.server.clone(),
                saved: rows[..start].iter().map(not_read).collect(),
                unknown: rows[start..end].to_vec(),
                not_saved: rows[end..].to_vec(),
            };
            return End {
                saved: Err(error),
                unsettled: Some(self),
            };
        };
        let saved = stored(driver, writer, &self.plan, count).await;
        writer.rest().await;
        End::known(Err(DocumentSaveError::Interrupted {
            cancelled: self.cancelled,
            saved,
            not_saved: self.plan.rows(count),
        }))
    }

    /// How many documents are saved, from the first on.
    async fn count(
        &self,
        driver: &dyn DocumentDriver,
        writer: &mut dyn DocumentWriter,
    ) -> Option<usize> {
        match writer.settle().await.ok()? {
            Settled::Committed => Some(self.plan.documents.len()),
            Settled::GivenUp => Some(0),
            Settled::Read => {
                let group = &self.plan.documents[self.in_doubt.clone()];
                let now = read(driver, writer, &self.plan, group, None).await.ok()?;
                let left = |it: &Planned| !is_done(driver, it, now.get(&it.id));
                let done = group.iter().position(left).unwrap_or(group.len());
                Some(self.in_doubt.start + done)
            }
        }
    }
}
