//! The contract for a document database: MongoDB. A [`DocumentSession`] only reads. What writes is a
//! [`DocumentWriter`], over a connection of its own for each save. Documents stay as the server sent
//! them until a cell of one is asked for.

use std::ops::Range;
use std::sync::Arc;

use qd_core::{
    BulkChange, BulkCommand, BulkSample, BulkWork, ChangeProblem, ChangedKey, CollectionFound,
    CollectionId, CollectionName, CollectionRefusal, CollectionSizes, CollectionUse,
    ConditionProblem, ConnectionConfig, Database, DbError, DocumentBatch, DocumentBytes,
    DocumentChange, DocumentCollection, DocumentColumn, DocumentComparison, DocumentIds,
    DocumentIndex, DocumentInsert, DocumentNodes, DocumentOrder, DocumentPlan, DocumentQuery,
    DocumentRead, DocumentStep, DocumentUpdate, DocumentValue, EditedText, Error, FileTools,
    FilterKind, GroupWritten, IdFilter, IndexBuilding, IndexClash, IndexCommand, IndexDrop,
    IndexMade, IndexProblem, IndexRefusal, JsonForm, KeyOrder, LaidOut, MistakenKey, NamesAt,
    NewDocument, NewDocumentIndex, NoDocumentEdit, NoIds, PipelineText, RefusedWrites, Result,
    SeenKeys, ServerInfo, TextEdit, TextProblem, TypedKind, Value, ValueProblem, WriteRefusal,
    Written,
};
use secrecy::SecretString;

use crate::{BoxFuture, Canceller};

/// How to reach a server by the name the database's own network has for it. A driver of a database
/// that runs on several servers learns their names only once connected, so it asks for a way to
/// each: the engine gives a direct one, or one through the connection's SSH server.
pub trait Paths: Send + Sync {
    fn open<'a>(&'a self, host: &'a str, port: u16) -> OpenPath<'a>;
}

pub type OpenPath<'a> = BoxFuture<'a, Result<Box<dyn Path>>>;

/// Held for as long as the connection made over it.
pub trait Path: Send + Sync {
    /// Where to connect.
    fn address(&self) -> (&str, u16);

    /// Why the way there did not work, when it knows more than the closed socket the driver saw.
    fn refusal(&self) -> Option<Error> {
        None
    }
}

/// Every server from this computer.
pub struct Direct;

struct DirectPath(String, u16);

impl Paths for Direct {
    fn open<'a>(&'a self, host: &'a str, port: u16) -> OpenPath<'a> {
        let path = DirectPath(host.to_owned(), port);
        Box::pin(async { Ok(Box::new(path) as Box<dyn Path>) })
    }
}

impl Path for DirectPath {
    fn address(&self) -> (&str, u16) {
        (&self.0, self.1)
    }
}

pub trait DocumentDriver: Send + Sync {
    fn database(&self) -> Database;

    /// The password goes only here, never into `config`. The session keeps `secret` and `paths`: it
    /// connects again after a cancel, and when another server becomes the primary.
    fn connect<'a>(
        &'a self,
        config: &'a ConnectionConfig,
        secret: Option<&'a SecretString>,
        paths: Arc<dyn Paths>,
    ) -> BoxFuture<'a, Result<Box<dyn DocumentSession>>>;

    /// The oldest release querydo is tested with, when `server` is older than that: it is read all
    /// the same, and the shell says so.
    fn untested(&self, server: &ServerInfo) -> Option<&'static str>;

    /// The columns for documents like those of `first`: `_id`, a column per top-level key, the keys
    /// with an index always, then the rest of the keys together.
    fn columns(&self, first: &DocumentBatch, indexes: &[DocumentIndex]) -> Vec<DocumentColumn>;

    /// A column for a key inside an object, from the documents already read.
    fn column(
        &self,
        read: &[Arc<DocumentBatch>],
        path: &[String],
        indexes: &[DocumentIndex],
    ) -> DocumentColumn;

    /// The keys a filter can name, those inside objects too, each with the kind of its values: from
    /// the first documents of `read`, then those of `indexes` not met there.
    fn keys(&self, read: &[Arc<DocumentBatch>], indexes: &[DocumentIndex]) -> Vec<DocumentColumn>;

    /// The keys that the documents of `read` have and the kinds of their values, never a value:
    /// what an AI agent is told of them. A document that is there twice counts once. Names that
    /// may be values, by [`may_be_data`](qd_core::may_be_data) or because an object has too many
    /// different ones, are left out.
    fn seen_keys(&self, read: &[DocumentBatch]) -> SeenKeys;

    /// The cells of one document, in the order of `columns`. `None` is a document without the key,
    /// which is not a key that holds `null`. A key inside an array has all the values found there.
    fn row(&self, document: &[u8], columns: &[DocumentColumn]) -> Vec<Option<Value>>;

    /// The cells of [`row`](Self::row) as a user types them in a filter: `ObjectId('…')`. A value
    /// typed back is the same value, of the same kind.
    fn typed_row(&self, document: &[u8], columns: &[DocumentColumn]) -> Vec<Option<String>>;

    /// Whose notation that is, for the item that copies it: `mongosh`.
    fn notation(&self) -> &'static str;

    /// The database's own programs, which write a file as [`extended_json`](Self::extended_json)
    /// does and read it.
    fn file_tools(&self) -> FileTools;

    /// Writes the whole document as Extended JSON at the end of `out`, as the database's own export
    /// does, so that its own import reads the file.
    fn extended_json(&self, document: &[u8], form: JsonForm, out: &mut String);

    /// What the object or array at `at` holds, in `range` of its keys or items: `at` is the place
    /// in the document, then the place in what is there, and so on; empty for the document itself.
    /// Nothing when there is no object or array at `at`.
    fn nodes(&self, document: &[u8], at: &[usize], range: Range<usize>) -> DocumentNodes;

    /// The whole value of the key or item at `at`, as its cell would show it.
    fn node(&self, document: &[u8], at: &[usize]) -> Option<Value>;

    /// The same value as [`typed_row`](Self::typed_row) writes one.
    fn typed_node(&self, document: &[u8], at: &[usize]) -> Option<String>;

    /// The filter `text` says; `None` for one that keeps every document, like an empty text.
    fn read_filter(&self, text: &str) -> Result<Option<DocumentBytes>, TextProblem>;

    fn read_pipeline(&self, text: &str) -> PipelineText;

    /// The filter `text` with `comparison` of the column's key: in the place of the condition
    /// [`read_condition`](Self::read_condition) finds there, or at the end. All else in the text
    /// stays as it is, comments too.
    fn write_condition(
        &self,
        text: &str,
        column: &DocumentColumn,
        comparison: &DocumentComparison,
    ) -> Result<String, ConditionProblem>;

    /// What the filter `text` asks of the column's key; `None` when that is nothing, or more than
    /// a [`DocumentComparison`] can say.
    fn read_condition(&self, text: &str, column: &DocumentColumn) -> Option<DocumentComparison>;

    /// Which of `keys` can go at the byte `cursor` of a filter being typed, each with what its
    /// values are written in. `None` where no key goes.
    fn names_in_filter(
        &self,
        text: &str,
        cursor: usize,
        keys: &[DocumentColumn],
    ) -> Option<NamesAt>;

    /// The stages that can go at the byte `cursor` of a pipeline being typed, or which of `keys`,
    /// the keys of the collection, can. `None` where neither goes, and after a stage whose documents
    /// have other keys.
    fn names_in_pipeline(
        &self,
        text: &str,
        cursor: usize,
        keys: &[DocumentColumn],
    ) -> Option<NamesAt>;

    /// The operators and stages that can go at the byte `cursor` of a change of many documents
    /// being typed, or which of `keys` can.
    fn names_in_change(
        &self,
        text: &str,
        cursor: usize,
        keys: &[DocumentColumn],
    ) -> Option<NamesAt>;

    /// Puts stages that filter and sort before those of the pipeline `text`. `None` when `filter`
    /// cannot be read or keeps every document.
    fn start_pipeline(&self, text: &str, filter: &str, order: &[DocumentOrder])
    -> Option<TextEdit>;

    /// The filter `text` with other white space: a condition a line, or without `lines` all on one.
    /// `None` leaves it as it is: it cannot be read, or would not say the same.
    fn lay_out(&self, text: &str, lines: bool) -> Option<LaidOut>;

    /// The stages of a view, as a pipeline is typed. `None` when it is no view, or the user may not
    /// see them.
    fn definition(&self, view: &DocumentCollection) -> Option<String>;

    /// What an index sets besides its keys and that it is unique, as it is typed to make one; empty
    /// for nothing.
    fn index_options(&self, index: &DocumentIndex) -> String;

    /// What a condition on `column` compares; `None` when no filter can name its key.
    fn filter_kind(&self, column: &DocumentColumn) -> Option<FilterKind>;

    /// The first of `keys` that the filter `text` compares with text while it holds another kind.
    fn mistaken_key(&self, text: &str, keys: &[DocumentColumn]) -> Option<MistakenKey>;

    /// The filter that finds the documents whose id is the value of the key at `path`, or is one of
    /// the values of an array there.
    fn id_filter(&self, document: &[u8], path: &[String]) -> Result<IdFilter, NoIds>;

    /// The search that `read` starts with, when an index could save it from reading every
    /// document: its conditions on keys, and its sort. `None` when it has no such condition, and
    /// when another part of it may change which index helps. Nothing in it can fail on a document.
    fn searched(&self, read: &DocumentRead) -> Option<DocumentQuery>;

    /// Whether `error`, the answer to a read with a filter, is about the filter.
    fn refuses_filter(&self, error: &DbError) -> bool;

    /// The way to the value at `at`, places as [`nodes`](Self::nodes) takes them, by its keys.
    fn steps(&self, document: &[u8], at: &[usize]) -> Option<Vec<DocumentStep>>;

    /// Whether the value at `at` can be changed, or a key added there. `new`: the document is not
    /// saved yet, so its id can still be another one.
    fn may_edit(
        &self,
        document: &[u8],
        at: &[DocumentStep],
        new: bool,
    ) -> Result<(), NoDocumentEdit>;

    /// What an editor of the value at `at` starts with; `None` for a document without the key.
    fn edited_text(&self, document: &[u8], at: &[DocumentStep]) -> Option<EditedText>;

    /// The kind most values of the key at `path` have in these documents, `null` not counted: that
    /// of a value typed where there was none. `None` when no document has one.
    fn usual_kind(&self, read: &[Arc<DocumentBatch>], path: &[String]) -> Option<&'static str>;

    /// The kinds a user can choose for a value, in the order of a list. The last one stands for
    /// those left out: a value typed for it says its own kind.
    fn kinds(&self) -> &'static [TypedKind];

    /// The value `text` says for `kind`, a kind by the server's name. Every character counts for a
    /// text; the kinds without a way of their own to be typed take the notation of a filter.
    fn read_value(&self, text: &str, kind: &str) -> Result<DocumentValue, ValueProblem>;

    /// The `null` of *Set to NULL*.
    fn null_value(&self) -> DocumentValue;

    /// What finds `document` again.
    fn id(&self, document: &[u8]) -> Option<DocumentValue>;

    /// The key that holds it.
    fn id_key(&self) -> &'static str;

    /// `document` as `changes` leave it. New keys come last, as the server puts them.
    fn edited(
        &self,
        document: &[u8],
        changes: &[DocumentChange],
    ) -> Result<DocumentBytes, NoDocumentEdit>;

    /// `changes` of `document` with `change` made after them, no place named twice and nothing in
    /// it that `document` holds already: a change inside a value that is changed as a whole goes
    /// into that value, and one of a whole takes the place of those inside it.
    fn with_change(
        &self,
        document: &[u8],
        changes: &[DocumentChange],
        change: DocumentChange,
    ) -> Result<Vec<DocumentChange>, NoDocumentEdit>;

    /// `changes` of `document` with the value at `at` as it was read.
    fn without_change(
        &self,
        document: &[u8],
        changes: &[DocumentChange],
        at: &[DocumentStep],
    ) -> Result<Vec<DocumentChange>, NoDocumentEdit>;

    /// The command that saves `changes` of `document` in `collection`; `None` when they change
    /// nothing.
    fn update(
        &self,
        collection: &str,
        document: &[u8],
        changes: &[DocumentChange],
    ) -> Result<Option<DocumentUpdate>, NoDocumentEdit>;

    /// The first of `changes` whose key does not hold the same bytes in `now` as it did in `read`;
    /// for a place in an array, the first whose array does not.
    fn changed_since(
        &self,
        read: &[u8],
        now: &[u8],
        changes: &[DocumentChange],
    ) -> Option<ChangedKey>;

    /// Whether `document` is as `changes` leave it, in the keys they name.
    fn holds(&self, document: &[u8], changes: &[DocumentChange]) -> bool;

    /// An id no other document has, for a new one.
    fn new_id(&self) -> DocumentValue;

    /// The command that saves `new` in `collection`.
    fn insert(&self, collection: &str, new: &NewDocument)
    -> Result<DocumentInsert, NoDocumentEdit>;

    /// The command that deletes the document with this id from `collection`, as the user reads it.
    fn deletion(&self, collection: &str, id: &DocumentValue) -> String;

    /// The first key of the whole document that does not hold the same bytes in `now` as in `read`.
    /// `None` when only the order of the keys is another.
    fn difference(&self, read: &[u8], now: &[u8]) -> Option<ChangedKey>;

    /// The change that `text` says for many documents. What the server would refuse is refused here
    /// where the text alone tells.
    fn read_change(&self, text: &str) -> Result<BulkChange, ChangeProblem>;

    /// The command that does `work` to every document that `filter` keeps, as the user reads it.
    fn bulk_text(
        &self,
        collection: &str,
        filter: Option<&DocumentBytes>,
        work: &BulkWork,
    ) -> String;

    /// How a key of an index can go, in the order of a list.
    fn index_orders(&self) -> Vec<KeyOrder>;

    /// The command that makes `index` of `collection`. What the server would refuse whatever the
    /// documents are is refused here, and so is what it takes and never does.
    fn index_command(
        &self,
        collection: &str,
        index: &NewDocumentIndex,
    ) -> Result<IndexCommand, IndexProblem>;

    /// What of `there`, the indexes of the collection, leaves no room for `new`.
    fn index_clash(&self, new: &IndexCommand, there: &[DocumentIndex]) -> Option<IndexClash>;

    /// The command that drops `index`, and the one that makes it again. The error is a sentence.
    fn index_drop(&self, collection: &str, index: &DocumentIndex) -> Result<IndexDrop, String>;

    /// The id at `at` of those that [`DocumentWriter::ids`] found.
    fn kept_id(&self, ids: &DocumentIds, at: usize) -> Option<DocumentValue>;

    /// The command that makes a collection, as the database's shell writes it, or a sentence on why
    /// there can be none of this name.
    fn collection_command(&self, name: &CollectionName) -> Result<String, String>;

    /// The command that drops a collection or a view, or a sentence on why this one is never
    /// dropped.
    fn collection_drop(&self, name: &CollectionName) -> Result<String, String>;

    /// What can write to the database of `config`, not connected. Refused for a connection with the
    /// read-only flag. It keeps `secret` and `paths` as a session does.
    fn writer(
        &self,
        config: &ConnectionConfig,
        secret: Option<&SecretString>,
        paths: Arc<dyn Paths>,
    ) -> Result<Box<dyn DocumentWriter>>;
}

/// The only way to write: one save after another, each over a connection of its own. After
/// [`Error::ConnectionLost`] or [`Error::Cancelled`] nobody knows whether the server did what it
/// was asked last: [`settle`](Self::settle) finds out what can be found out.
pub trait DocumentWriter: Send {
    /// For the save that comes next. A cancel closes the connection; one from before this call
    /// does not count any more.
    fn canceller(&mut self) -> Arc<dyn Canceller>;

    fn connect(&mut self) -> BoxFuture<'_, Result<()>>;

    /// Known once connected.
    fn has_transactions(&self) -> bool;

    /// What follows is saved together by [`commit`](Self::commit), or not at all, and reads the
    /// documents as they are at one moment. A transaction of an earlier save that the server still
    /// has is given up: it holds its documents against this one too.
    fn begin(&mut self) -> Result<()>;

    /// Whether there is such a collection: the server makes one for the first document sent to it.
    /// Before [`begin`](Self::begin).
    fn exists<'a>(&'a mut self, name: &'a CollectionName) -> BoxFuture<'a, Result<bool>>;

    /// The documents with these ids, in no order, without those that are gone, and with `filter`
    /// only those that it keeps.
    fn documents<'a>(
        &'a mut self,
        name: &'a CollectionName,
        ids: &'a [DocumentValue],
        filter: Option<&'a DocumentBytes>,
    ) -> BoxFuture<'a, Result<Vec<DocumentBatch>>>;

    /// Never sent twice.
    fn update<'a>(
        &'a mut self,
        name: &'a CollectionName,
        update: &'a DocumentUpdate,
    ) -> BoxFuture<'a, Result<Written>>;

    /// Never sent twice.
    fn insert<'a>(
        &'a mut self,
        name: &'a CollectionName,
        document: &'a DocumentBytes,
    ) -> BoxFuture<'a, Result<Written>>;

    /// Deletes the documents with these ids one after another, up to one that the server refuses.
    /// One that is gone already counts as deleted. Never sent twice.
    fn delete<'a>(
        &'a mut self,
        name: &'a CollectionName,
        ids: &'a [DocumentValue],
    ) -> BoxFuture<'a, Result<Option<RefusedWrites>>>;

    /// Which collection has this name now; `None` for none. Before [`begin`](Self::begin).
    fn collection<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Option<CollectionId>>>;

    /// The ids of the documents that `filter` keeps, each once and at most `most` of them. `found`
    /// hears how many there are so far. Nothing is written.
    fn ids<'a>(
        &'a mut self,
        name: &'a CollectionName,
        filter: Option<&'a DocumentBytes>,
        most: usize,
        found: &'a (dyn Fn(usize) + Send + Sync),
    ) -> BoxFuture<'a, Result<DocumentIds>>;

    /// The first `count` documents of `ids`, less those that are gone, with what `change` would
    /// make of them; `None` for a delete. Nothing is written. A refusal is of the change itself,
    /// whatever the document.
    fn samples<'a>(
        &'a mut self,
        name: &'a CollectionName,
        ids: &'a DocumentIds,
        count: usize,
        change: Option<&'a BulkChange>,
    ) -> BoxFuture<'a, Result<Result<Vec<BulkSample>, WriteRefusal>>>;

    /// Does `command` to those of the documents at `range` of `ids` that its filter still keeps, in
    /// one command, which takes fewer when they would not fit. `each` sends one write a document,
    /// so that the answer says exactly how far it came; without it only a transaction leaves
    /// nothing half done. An empty range has the server look at the command and change nothing.
    /// Never sent twice.
    fn write_group<'a>(
        &'a mut self,
        command: &'a BulkCommand,
        ids: &'a DocumentIds,
        range: Range<usize>,
        each: bool,
    ) -> BoxFuture<'a, Result<GroupWritten>>;

    /// As [`DocumentSession::indexes`].
    fn indexes<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Vec<DocumentIndex>>>;

    /// As [`DocumentSession::building`].
    fn building<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Vec<IndexBuilding>>>;

    /// How many documents the server would delete by `index` as soon as it is ready. Nothing is
    /// written.
    fn expired<'a>(
        &'a mut self,
        name: &'a CollectionName,
        index: &'a IndexCommand,
    ) -> BoxFuture<'a, Result<u64>>;

    /// Resolves when the index is ready, which may take hours. The server goes on when the
    /// connection ends, and stops when the index is dropped. Never sent twice, and refused when
    /// another collection has the name now: the server would make one for a name that is free.
    fn create_index<'a>(
        &'a mut self,
        name: &'a CollectionName,
        id: CollectionId,
        index: &'a IndexCommand,
    ) -> BoxFuture<'a, Result<IndexMade>>;

    /// Drops the index of this name, ready or not. That of the ids is never dropped, and neither
    /// are all of them at once. Newer servers do not say when there is no such index.
    fn drop_index<'a>(
        &'a mut self,
        name: &'a CollectionName,
        id: CollectionId,
        index: &'a str,
    ) -> BoxFuture<'a, Result<Result<(), IndexRefusal>>>;

    /// What has this name now; `None` for nothing. Before [`begin`](Self::begin).
    fn found<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Option<CollectionFound>>>;

    /// Makes an empty collection without options. The server says nothing when there is one
    /// already. It waits a few seconds at most for another program. Never sent twice.
    fn create_collection<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Result<(), CollectionRefusal>>>;

    /// Drops a collection with its documents and indexes, or a view. With an `id` it is refused
    /// when another one has the name now; for a view only [`found`](Self::found) tells. It waits a
    /// few seconds at most for another program, which others that want to read then wait for too.
    /// Never sent twice.
    fn drop_collection<'a>(
        &'a mut self,
        name: &'a CollectionName,
        id: CollectionId,
    ) -> BoxFuture<'a, Result<Result<(), CollectionRefusal>>>;

    fn commit(&mut self) -> BoxFuture<'_, Result<Written>>;

    /// Connects again when the connection is gone, and sees to it that nothing sent before is
    /// still to be done: a transaction not yet committed is given up, a write under way is stopped.
    /// What it finds is final. An error says that nobody knows.
    fn settle(&mut self) -> BoxFuture<'_, Result<Settled>>;

    /// Gives up what is not committed and closes the connection.
    fn rest(&mut self) -> BoxFuture<'_, ()>;
}

/// What [`DocumentWriter::settle`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settled {
    /// The transaction had been committed: all of it is saved.
    Committed,
    /// The transaction was given up: nothing of it is saved.
    GivenUp,
    /// Without a transaction only the documents say what was saved.
    Read,
}

/// One connection, one command at a time, and one result open between commands: the server keeps it
/// until it is read to the end or closed, and drops it by itself after 10 minutes without reading.
/// The commands other than [`read`](Self::read) leave it open.
pub trait DocumentSession: Send {
    fn server(&self) -> &ServerInfo;

    /// Taken once and kept outside the session's actor. A cancel closes the connection, and the
    /// server stops the command when it sees that; the next command connects again.
    fn canceller(&self) -> Arc<dyn Canceller>;

    /// Names, sorted byte by byte: those the user may see.
    fn databases(&mut self) -> BoxFuture<'_, Result<Vec<String>>>;

    /// Sorted by name, byte by byte.
    fn collections<'a>(
        &'a mut self,
        database: &'a str,
    ) -> BoxFuture<'a, Result<Vec<DocumentCollection>>>;

    /// In the server's order, `_id_` first. None for a view. One that is still being made is among
    /// them, and looks like the others.
    fn indexes<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Vec<DocumentIndex>>>;

    /// What there is under this name now, the views that read it, and whether anything is beside it.
    /// `None` when there is nothing.
    fn uses<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Option<CollectionUse>>>;

    /// Those that the server is making now for this user, on whatever connection.
    fn building<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Vec<IndexBuilding>>>;

    /// Opens a result, in the place of the one open before. Resolves once its first batch has come,
    /// of at most `first` documents.
    fn read<'a>(
        &'a mut self,
        name: &'a CollectionName,
        query: &'a DocumentQuery,
        first: usize,
    ) -> BoxFuture<'a, Result<()>>;

    /// At most `max` documents of the open result, and fewer when they are large: the server ends a
    /// batch at 16 MB. An empty batch is the end.
    fn next_batch(&mut self, max: usize) -> BoxFuture<'_, Result<DocumentBatch>>;

    /// The last batch already said that the open result has no more documents.
    fn is_read_out(&self) -> bool {
        false
    }

    /// Has the server forget the rest of the open result, after errors and cancels too.
    fn end_read(&mut self) -> BoxFuture<'_, Result<()>>;

    /// The number the server keeps for a whole collection, which it calls an estimate: *About*.
    fn about<'a>(&'a mut self, name: &'a CollectionName) -> BoxFuture<'a, Result<u64>>;

    /// Not of a view, which takes nothing. A user may read a collection and not see this.
    fn sizes<'a>(&'a mut self, name: &'a CollectionName) -> BoxFuture<'a, Result<CollectionSizes>>;

    /// The documents with these ids, in no order, without those that are gone.
    fn documents<'a>(
        &'a mut self,
        name: &'a CollectionName,
        ids: &'a [DocumentValue],
    ) -> BoxFuture<'a, Result<Vec<DocumentBatch>>>;

    /// The server can save several documents together, or none of them.
    fn has_transactions(&self) -> bool;

    /// The documents `read` gives, counted one by one.
    fn count<'a>(
        &'a mut self,
        name: &'a CollectionName,
        read: &'a DocumentRead,
    ) -> BoxFuture<'a, Result<u64>>;

    /// Has the server look at `read` for mistakes. No document takes part, not even to choose a
    /// plan, so that no error can say what one holds: `read` is asked of a collection that does
    /// not exist, and so is every collection it names. A key or a collection that is not there is
    /// no mistake to the server.
    fn check<'a>(
        &'a mut self,
        database: &'a str,
        read: &'a DocumentRead,
    ) -> BoxFuture<'a, Result<()>>;

    /// How the server would run `query`, which it does not do. It may try `query` on some documents
    /// to choose between two indexes, and an error may then hold a value of one.
    fn plan<'a>(
        &'a mut self,
        name: &'a CollectionName,
        query: &'a DocumentQuery,
    ) -> BoxFuture<'a, Result<DocumentPlan>>;

    fn close(self: Box<Self>) -> BoxFuture<'static, Result<()>>;
}
