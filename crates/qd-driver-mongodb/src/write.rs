//! What saves documents: the one part of this driver that can write, over a connection of its own.
//! The list of what it sends is closed, as that of [`Command`](crate::command::Command) is, and
//! nothing outside this file can make one of them.

use std::ops::Range;
use std::result::Result as StdResult;
use std::sync::Arc;
use std::time::Duration;

use bson::raw::CString;
use bson::spec::BinarySubtype;
use bson::{Binary, DateTime, RawArrayBuf, RawBsonRef, RawDocument, RawDocumentBuf, rawdoc};
use qd_core::{
    BulkChange, BulkCommand, BulkSample, BulkWork, CollectionFound, CollectionId, CollectionName,
    CollectionRefusal, DocumentBatch, DocumentBytes, DocumentIds, DocumentIndex, DocumentUpdate,
    DocumentValue, Error, GroupRefusal, GroupWritten, IdBatch, IndexBuilding, IndexCommand,
    IndexMade, IndexRefusal, RefusedWrites, Result, WriteRefusal, Written,
};
use qd_driver::{BoxFuture, Canceller, DocumentWriter, Settled};
use ring::rand::{SecureRandom, SystemRandom};

use crate::command::Command;
use crate::edit::ID;
use crate::index::OneIndex;
use crate::link::{Link, Message, other};
use crate::raw::{Raw, Slice, both, one_of, only, with_ids};
use crate::session::Cancel;
use crate::stages::Pipeline;
use crate::wire::{Refusal, Reply, number, unreadable};
use crate::{catalog, collection, index, refusal, sample};

/// How long the last words to the server may take, which the user waits for and learns nothing of.
const GOODBYE: Duration = Duration::from_secs(3);
/// How many ids one answer has: enough for the way there and back to count for little, and few
/// enough for the number that the user sees to move.
const IDS_AT_ONCE: i64 = 50_000;
/// A command and its documents may be 16 MB together. A single document may be as large, and then
/// it goes alone.
const MOST_BYTES: usize = 12 * 1024 * 1024;
/// The wire version of 7.0. Whether older servers take the id of a collection is not known here.
const V7_0: i64 = 21;

enum Write<'a> {
    Find {
        name: &'a CollectionName,
        filter: Vec<u8>,
        batch: i64,
    },
    GetMore {
        name: &'a CollectionName,
        cursor: i64,
        batch: i64,
    },
    Update {
        name: &'a CollectionName,
        update: &'a DocumentUpdate,
    },
    Insert {
        name: &'a CollectionName,
        document: &'a DocumentBytes,
    },
    Delete {
        name: &'a CollectionName,
        ids: &'a [DocumentValue],
    },
    /// The collections with this name.
    Named(&'a CollectionName),
    /// The same with what the server says of them, which not every user may ask.
    Described(&'a CollectionName),
    /// The `_id` of each document, and nothing else of it.
    Ids {
        name: &'a CollectionName,
        filter: Option<&'a DocumentBytes>,
        most: i64,
    },
    /// Reads: a [`Pipeline`] has no stage that writes.
    Compute {
        name: &'a CollectionName,
        pipeline: Pipeline,
    },
    Group {
        command: &'a BulkCommand,
        /// An array of statements, each of them an update or a delete as `command` is.
        statements: Vec<u8>,
        with_id: bool,
    },
    CreateIndex {
        name: &'a CollectionName,
        id: CollectionId,
        definition: &'a DocumentBytes,
    },
    DropIndex {
        name: &'a CollectionName,
        id: CollectionId,
        index: OneIndex<'a>,
    },
    CreateCollection(&'a CollectionName),
    DropCollection {
        name: &'a CollectionName,
        id: CollectionId,
    },
    Commit,
    Abort,
    EndSession(Session),
}

/// How long a collection may be waited for, in milliseconds. Whoever wants to read one that is
/// about to be dropped waits as well.
const WAITS: i64 = 5_000;

/// Has the server refuse the command when another collection has the name by now, or none.
fn only_of(command: &mut RawDocumentBuf, id: CollectionId) {
    if let Some(id) = id.0 {
        let id = Binary {
            subtype: BinarySubtype::Uuid,
            bytes: id.to_vec(),
        };
        command.append(bson::cstr!("collectionUUID"), id);
    }
}

/// The number a transaction goes by.
#[derive(Clone, Copy)]
struct Session([u8; 16]);

impl Session {
    fn new() -> Result<Self> {
        let mut id = [0; 16];
        SystemRandom::new()
            .fill(&mut id)
            .map_err(|_| Error::Unsupported("this computer gave no random bytes".into()))?;
        // The marks of a random UUID.
        id[6] = id[6] & 0x0f | 0x40;
        id[8] = id[8] & 0x3f | 0x80;
        Ok(Self(id))
    }

    fn document(self) -> RawDocumentBuf {
        rawdoc! { "id": Binary { subtype: BinarySubtype::Uuid, bytes: self.0.to_vec() } }
    }
}

/// Several writes that the server saves together.
#[derive(Clone, Copy)]
struct Transaction {
    session: Session,
    /// Counts the transactions of the session.
    number: i64,
    /// The server may have heard of it.
    begun: bool,
}

struct Sent<'a> {
    write: Write<'a>,
    transaction: Option<Transaction>,
}

impl Message for Sent<'_> {
    fn document(&self, _: bool) -> Result<RawDocumentBuf> {
        let read = |bytes| {
            RawDocument::from_bytes(bytes)
                .map_err(|_| Error::Unsupported("a document that cannot be read".into()))
        };
        let (mut document, database) = match &self.write {
            Write::Find {
                name,
                filter,
                batch,
            } => (
                rawdoc! {
                    "find": name.collection.as_str(),
                    "filter": read(filter)?.to_owned(),
                    "batchSize": *batch,
                },
                name.database.as_str(),
            ),
            Write::GetMore {
                name,
                cursor,
                batch,
            } => (
                rawdoc! {
                    "getMore": *cursor,
                    "collection": name.collection.as_str(),
                    "batchSize": *batch,
                },
                name.database.as_str(),
            ),
            Write::Update { name, update } => (
                rawdoc! {
                    "update": name.collection.as_str(),
                    "updates": [{
                        "q": read(&update.filter.0)?.to_owned(),
                        "u": read(&update.update.0)?.to_owned(),
                        "multi": false,
                        "upsert": false,
                    }],
                },
                name.database.as_str(),
            ),
            Write::Insert { name, document } => (
                rawdoc! {
                    "insert": name.collection.as_str(),
                    "documents": [read(&document.0)?.to_owned()],
                },
                name.database.as_str(),
            ),
            Write::Delete { name, ids } => {
                let mut deletes = RawArrayBuf::new();
                for id in ids.iter() {
                    let id = only(id)
                        .and_then(|id| id.value().ok())
                        .ok_or_else(|| Error::Unsupported("an id that cannot be read".into()))?;
                    deletes.push(rawdoc! { "q": { "_id": id }, "limit": 1 });
                }
                let delete = rawdoc! {
                    "delete": name.collection.as_str(), "deletes": deletes, "ordered": true,
                };
                (delete, name.database.as_str())
            }
            // As much as a user may ask who may do nothing but write to this collection.
            Write::Named(name) => (
                rawdoc! {
                    "listCollections": 1,
                    "filter": { "name": name.collection.as_str() },
                    "nameOnly": true,
                    "authorizedCollections": true,
                },
                name.database.as_str(),
            ),
            Write::Described(name) => (
                rawdoc! {
                    "listCollections": 1, "filter": { "name": name.collection.as_str() },
                },
                name.database.as_str(),
            ),
            Write::Ids { name, filter, most } => {
                let filter = match filter {
                    Some(filter) => read(&filter.0)?.to_owned(),
                    None => RawDocumentBuf::new(),
                };
                let find = rawdoc! {
                    "find": name.collection.as_str(),
                    "filter": filter,
                    "projection": { "_id": 1 },
                    "limit": *most,
                    "batchSize": IDS_AT_ONCE.min(*most),
                };
                (find, name.database.as_str())
            }
            Write::Compute { name, pipeline } => (
                rawdoc! {
                    "aggregate": name.collection.as_str(),
                    "pipeline": pipeline.array().clone(),
                    "cursor": {},
                },
                name.database.as_str(),
            ),
            Write::Group {
                command,
                statements,
                with_id,
            } => {
                let (verb, all) = match command.work {
                    BulkWork::Update(_) => ("update", "updates"),
                    BulkWork::Delete => ("delete", "deletes"),
                };
                let mut group = Raw::default();
                group.put_text(verb, &command.name.collection);
                group.put_array(all, statements);
                group.put_bool("ordered", true);
                let mut group = RawDocumentBuf::from_bytes(group.finish())
                    .map_err(|_| Error::Unsupported("a group that cannot be read".into()))?;
                if *with_id {
                    only_of(&mut group, command.id);
                }
                (group, command.name.database.as_str())
            }
            Write::CreateIndex {
                name,
                id,
                definition,
            } => {
                let mut create = rawdoc! {
                    "createIndexes": name.collection.as_str(),
                    "indexes": [read(&definition.0)?.to_owned()],
                };
                only_of(&mut create, *id);
                (create, name.database.as_str())
            }
            Write::DropIndex { name, id, index } => {
                let mut drop = rawdoc! {
                    "dropIndexes": name.collection.as_str(), "index": index.name(),
                };
                only_of(&mut drop, *id);
                (drop, name.database.as_str())
            }
            Write::CreateCollection(name) => (
                rawdoc! { "create": name.collection.as_str(), "maxTimeMS": WAITS },
                name.database.as_str(),
            ),
            Write::DropCollection { name, id } => {
                let mut drop = rawdoc! { "drop": name.collection.as_str(), "maxTimeMS": WAITS };
                only_of(&mut drop, *id);
                (drop, name.database.as_str())
            }
            Write::Commit => (rawdoc! { "commitTransaction": 1 }, "admin"),
            Write::Abort => (rawdoc! { "abortTransaction": 1 }, "admin"),
            Write::EndSession(session) => {
                (rawdoc! { "endSessions": [session.document()] }, "admin")
            }
        };
        if let Some(transaction) = self.transaction {
            document.append(bson::cstr!("lsid"), transaction.session.document());
            document.append(bson::cstr!("txnNumber"), transaction.number);
            document.append(bson::cstr!("autocommit"), false);
            if !transaction.begun {
                document.append(bson::cstr!("startTransaction"), true);
            }
        }
        let database = CString::try_from(database)
            .map_err(|_| Error::Unsupported("a database with a zero byte in its name".into()))?;
        document.append(bson::cstr!("$db"), database.as_str());
        Ok(document)
    }

    /// Nothing is sent again when no answer came: it may have been done.
    fn repeats(&self) -> bool {
        false
    }

    /// [`DocumentWriter::settle`] stops it, and waits for the end.
    fn may_go_on(&self) -> bool {
        false
    }
}

pub(crate) struct MongoDbWriter {
    link: Link,
    cancel: Arc<Cancel>,
    /// Until the server has said that it is over.
    transaction: Option<Transaction>,
    /// The one before, which no write is part of any more. Its session is used again.
    before: Option<Before>,
}

#[derive(Clone, Copy)]
struct Before {
    session: Session,
    number: i64,
    /// The server may still have it.
    open: bool,
}

impl MongoDbWriter {
    pub fn new(link: Link, cancel: Cancel) -> Self {
        Self {
            link,
            cancel: Arc::new(cancel),
            transaction: None,
            before: None,
        }
    }

    fn over(&mut self) {
        self.leave(false);
    }

    fn leave(&mut self, open: bool) {
        if let Some(transaction) = self.transaction.take() {
            self.before = Some(Before {
                session: transaction.session,
                number: transaction.number,
                open: open && transaction.begun,
            });
        }
    }

    async fn send(&mut self, write: Write<'_>) -> Result<StdResult<Reply, Refusal>> {
        let transaction = self.transaction;
        if let Some(transaction) = &mut self.transaction {
            transaction.begun = true;
        }
        self.link.send(&Sent { write, transaction }).await
    }

    fn takes_ids(&self) -> bool {
        self.link.wire >= V7_0
    }

    /// The server's own time, which it deletes documents by.
    async fn now(&mut self) -> Result<DateTime> {
        let reply = self.link.ask(&Command::Time).await?;
        let now = reply.body().get_datetime("localTime");
        now.map_err(|_| unreadable("a greeting without the time"))
    }

    /// How many documents it found.
    async fn write(&mut self, write: Write<'_>) -> Result<StdResult<i64, RefusedWrites>> {
        let reply = match self.send(write).await? {
            Ok(reply) => reply,
            Err(refusal) => {
                let from = None;
                return refused(refusal).map(|refusal| Err(RefusedWrites { from, refusal }));
            }
        };
        let errors = reply.body().get_array("writeErrors").ok();
        if let Some(Ok(error)) = errors.and_then(|errors| errors.into_iter().next())
            && let Some(error) = error.as_document()
        {
            return Ok(Err(RefusedWrites {
                from: number(error, "index").and_then(|at| at.try_into().ok()),
                refusal: refusal::of(error),
            }));
        }
        Ok(Ok(number(reply.body(), "n").unwrap_or(1)))
    }

    async fn find(
        &mut self,
        name: &CollectionName,
        ids: &[DocumentValue],
        filter: Option<&DocumentBytes>,
    ) -> Result<Vec<DocumentBatch>> {
        let batch = ids.len().max(1) as i64;
        let find = Write::Find {
            name,
            filter: with_ids(ids, filter),
            batch,
        };
        let mut all = Vec::new();
        let each = |documents| {
            all.push(documents);
            Ok(())
        };
        let read = self.read(name, find, batch, each).await?;
        read.map_err(Refusal::into_error)?;
        Ok(all)
    }

    /// Gives each batch of the answer to `first`, and of what comes after it, to `each`.
    async fn read(
        &mut self,
        name: &CollectionName,
        first: Write<'_>,
        batch: i64,
        mut each: impl FnMut(DocumentBatch) -> Result<()>,
    ) -> Result<StdResult<(), Refusal>> {
        let mut key = "firstBatch";
        let mut reply = self.send(first).await?;
        loop {
            let (documents, cursor) = match reply {
                Ok(reply) => reply.into_batch(key)?,
                Err(refusal) => return Ok(Err(refusal)),
            };
            each(documents)?;
            if cursor == 0 {
                return Ok(Ok(()));
            }
            key = "nextBatch";
            let more = Write::GetMore {
                name,
                cursor,
                batch,
            };
            reply = self.send(more).await?;
        }
    }

    async fn all_ids(
        &mut self,
        name: &CollectionName,
        filter: Option<&DocumentBytes>,
        most: usize,
        found: &(dyn Fn(usize) + Send + Sync),
    ) -> Result<DocumentIds> {
        let mut all = DocumentIds::default();
        let each = |documents: DocumentBatch| {
            let mut ids = IdBatch::default();
            for document in documents.iter() {
                let element = RawDocument::from_bytes(document).ok();
                let element = element.and_then(|it| it.iter_elements().next()?.ok());
                let id = element.filter(|it| it.key().as_str() == ID);
                let id = id.ok_or_else(|| unreadable("a document has no _id"))?;
                Slice::of(document, &id).keep_in(&mut ids);
            }
            all.append(ids);
            found(all.len());
            Ok(())
        };
        let ids = Write::Ids {
            name,
            filter,
            most: i64::try_from(most).unwrap_or(i64::MAX),
        };
        let read = self.read(name, ids, IDS_AT_ONCE, each).await?;
        read.map_err(Refusal::into_error)?;
        Ok(all)
    }

    /// The documents that `stages` make of those of the collection.
    async fn compute(
        &mut self,
        name: &CollectionName,
        stages: &[DocumentBytes],
    ) -> Result<StdResult<Vec<DocumentBatch>, WriteRefusal>> {
        let pipeline = Pipeline::checked(stages)?;
        let mut all = Vec::new();
        let each = |documents| {
            all.push(documents);
            Ok(())
        };
        let compute = Write::Compute { name, pipeline };
        let read = self.read(name, compute, IDS_AT_ONCE, each).await?;
        Ok(match read {
            Ok(()) => Ok(all),
            Err(refusal) => Err(refusal::of_command(&refusal)),
        })
    }

    async fn sampled(
        &mut self,
        name: &CollectionName,
        ids: &DocumentIds,
        count: usize,
        change: Option<&BulkChange>,
    ) -> Result<StdResult<Vec<BulkSample>, WriteRefusal>> {
        let ids: Vec<Slice<'_>> = (0..count).filter_map(|at| Slice::kept(ids, at)).collect();
        let first = Write::Find {
            name,
            filter: one_of(ids.iter().copied()),
            batch: count.max(1) as i64,
        };
        let mut found: Vec<Vec<u8>> = Vec::new();
        let each = |documents: DocumentBatch| {
            found.extend(documents.iter().map(<[u8]>::to_vec));
            Ok(())
        };
        let read = self.read(name, first, IDS_AT_ONCE, each).await?;
        read.map_err(Refusal::into_error)?;
        let id_of = |document: &[u8]| crate::edit::id(document);
        found.sort_by_cached_key(|document| {
            let id = id_of(document);
            ids.iter().position(|it| Some(it.into_value()) == id)
        });
        let Some(change) = change else {
            return Ok(Ok(found
                .iter()
                .filter_map(|it| sample::plain(it))
                .collect()));
        };
        let operators = RawDocument::from_bytes(&change.update.0)
            .map_err(|_| Error::Unsupported("a change that cannot be read".into()))?;
        if change.stages {
            return self.sampled_stages(name, &found, operators).await;
        }
        let mut asked = sample::Asked::default();
        let mut samples: Vec<BulkSample> = Vec::new();
        for document in &found {
            samples.extend(sample::of_operators(
                document,
                samples.len(),
                operators,
                &mut asked,
            ));
        }
        if let Some((stages, answers)) = asked.stages()
            // What cannot be computed is not shown.
            && let Ok(made) = self.compute(name, &stages).await?
            && let Some(made) = made.first().and_then(|made| made.get(0))
        {
            answers.put_into(&mut samples, made);
        }
        Ok(Ok(samples))
    }

    async fn sampled_stages(
        &mut self,
        name: &CollectionName,
        found: &[Vec<u8>],
        stages: &RawDocument,
    ) -> Result<StdResult<Vec<BulkSample>, WriteRefusal>> {
        let stages = stages.iter_elements().map_while(StdResult::ok);
        let stages: Vec<DocumentBytes> = stages
            .filter_map(|it| Some(it.value().ok()?.as_document()?.as_bytes().to_vec()))
            .map(DocumentBytes)
            .collect();
        let of = |filter: Vec<u8>| {
            let mut matched = Raw::default();
            matched.put_document("$match", &filter);
            let first = DocumentBytes(matched.finish());
            let all: Vec<DocumentBytes> = std::iter::once(first)
                .chain(stages.iter().cloned())
                .collect();
            all
        };
        // No document at all: what is refused here is the change.
        if let Err(refusal) = self.compute(name, &of(one_of(std::iter::empty()))).await? {
            return Ok(Err(refusal));
        }
        let mut samples = Vec::new();
        for document in found {
            let id = crate::edit::id(document);
            let filter = one_of(id.iter().filter_map(Slice::only));
            samples.extend(match self.compute(name, &of(filter)).await? {
                // One that is gone by now is not among them.
                Ok(made) => {
                    let made = made.iter().find_map(|made| made.get(0));
                    made.and_then(|made| sample::of_stages(document, made))
                }
                Err(refusal) => sample::plain(document).map(|sample| BulkSample {
                    refused: Some(refusal.said),
                    ..sample
                }),
            });
        }
        Ok(Ok(samples))
    }

    async fn group(
        &mut self,
        command: &BulkCommand,
        ids: &DocumentIds,
        range: Range<usize>,
        each: bool,
    ) -> Result<GroupWritten> {
        let (statements, sent) = statements(command, ids, range, each);
        let mut group = GroupWritten {
            sent,
            ..GroupWritten::default()
        };
        let write = Write::Group {
            command,
            statements,
            with_id: self.takes_ids(),
        };
        let reply = match self.send(write).await? {
            Ok(reply) => reply,
            Err(refusal) => {
                group.refused = Some(match refusal.code {
                    Refusal::UNAUTHORIZED => GroupRefusal::NotAllowed,
                    Refusal::OTHER_COLLECTION | Refusal::NAMESPACE_NOT_FOUND => {
                        GroupRefusal::Replaced
                    }
                    _ => GroupRefusal::Command(refused(refusal)?),
                });
                return Ok(group);
            }
        };
        let count = |key: &str| number(reply.body(), key).and_then(|it| u64::try_from(it).ok());
        group.matched = count("n").unwrap_or(0);
        group.changed = match command.work {
            BulkWork::Update(_) => count("nModified").unwrap_or(0),
            BulkWork::Delete => group.matched,
        };
        let errors = reply.body().get_array("writeErrors").ok();
        let error = errors.and_then(|errors| errors.into_iter().next()?.ok()?.as_document());
        group.refused = error.map(|error| match number(error, "code") {
            Some(Refusal::OTHER_COLLECTION) => GroupRefusal::Replaced,
            Some(Refusal::UNAUTHORIZED) => GroupRefusal::NotAllowed,
            _ => {
                let at = number(error, "index").and_then(|at| at.try_into().ok());
                GroupRefusal::Document {
                    at: at.filter(|_| each),
                    refusal: refusal::of(error),
                }
            }
        });
        Ok(group)
    }
}

/// The array of statements for as many of the ids as fit, and how many those are.
fn statements(
    command: &BulkCommand,
    ids: &DocumentIds,
    range: Range<usize>,
    each: bool,
) -> (Vec<u8>, usize) {
    let filter = command.filter.as_ref();
    // The same for every one of them.
    let mut rest = Raw::default();
    match &command.work {
        BulkWork::Update(change) => {
            match change.stages {
                true => rest.put_array("u", &change.update.0),
                false => rest.put_document("u", &change.update.0),
            }
            rest.put_bool("multi", !each);
            rest.put_bool("upsert", false);
        }
        BulkWork::Delete => rest.put_all(rawdoc! { "limit": i32::from(each) }.as_bytes()),
    }
    // The server might take the index of the filter, and go through all of it for each group.
    if filter.is_none_or(|filter| !names_its_index(filter)) {
        rest.put_document("hint", rawdoc! { "_id": 1 }.as_bytes());
    }
    let rest = rest.finish();
    let statement = |which: Vec<u8>| {
        let mut statement = Raw::default();
        statement.put_document("q", &both(which, filter));
        statement.put_all(&rest);
        statement.finish()
    };
    let mut all = Raw::default();
    let mut sent = 0;
    if each && !range.is_empty() {
        for id in range.map_while(|at| Slice::kept(ids, at)) {
            let mut only = Raw::default();
            only.put(ID, id);
            let statement = statement(only.finish());
            if sent > 0 && all.len() + statement.len() > MOST_BYTES {
                break;
            }
            all.put_document(&sent.to_string(), &statement);
            sent += 1;
        }
    } else {
        let mut bytes = rest.len() + filter.map_or(0, |filter| filter.0.len());
        let some = range.map_while(|at| Slice::kept(ids, at)).take_while(|id| {
            // The key of an item, its kind and a zero.
            bytes += id.bytes.len() + 8;
            let fits = sent == 0 || bytes <= MOST_BYTES;
            sent += usize::from(fits);
            fits
        });
        let which = one_of(some);
        all.put_document("0", &statement(which));
    }
    (all.finish(), sent)
}

/// Whether `filter` has a condition that only an index of its own answers.
fn names_its_index(filter: &DocumentBytes) -> bool {
    fn within(value: RawBsonRef<'_>) -> bool {
        match value {
            RawBsonRef::Document(object) => object.iter_elements().flatten().any(|element| {
                matches!(element.key().as_str(), "$text" | "$near" | "$nearSphere")
                    || element.value().is_ok_and(within)
            }),
            RawBsonRef::Array(items) => items.into_iter().flatten().any(within),
            _ => false,
        }
    }
    RawDocument::from_bytes(&filter.0).is_ok_and(|filter| within(RawBsonRef::Document(filter)))
}

/// A refusal that leaves open whether the write was done is as good as no answer.
fn refused(refusal: Refusal) -> Result<WriteRefusal> {
    if refusal.not_primary() || refusal.has_label("UnknownTransactionCommitResult") {
        return Err(lost(refusal));
    }
    Ok(refusal::of_command(&refusal))
}

/// Of a command on a whole collection.
fn done(answer: StdResult<Reply, Refusal>) -> Result<StdResult<(), CollectionRefusal>> {
    match answer {
        Ok(_) => Ok(Ok(())),
        Err(refusal) if refusal.not_primary() => Err(lost(refusal)),
        Err(refusal) => Ok(Err(collection::refused(&refusal))),
    }
}

fn lost(refusal: Refusal) -> Error {
    Error::ConnectionLost {
        message: refusal.into_error().to_string(),
    }
}

impl DocumentWriter for MongoDbWriter {
    fn canceller(&mut self) -> Arc<dyn Canceller> {
        self.link.begin();
        self.cancel.clone()
    }

    fn connect(&mut self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            // What comes now is no part of one that could not be ended.
            self.leave(true);
            self.link.connect_or_cancel().await?;
            if self.link.secondary {
                return Err(other(
                    "this server is not the primary of its replica set, and only the primary \
                     saves; connect to the whole set instead",
                ));
            }
            Ok(())
        })
    }

    fn has_transactions(&self) -> bool {
        self.link.transactions
    }

    fn begin(&mut self) -> Result<()> {
        // The next number of the same session has the server give up the one before.
        self.leave(true);
        let (session, number) = match self.before.take() {
            Some(before) => (before.session, before.number + 1),
            None => (Session::new()?, 1),
        };
        self.transaction = Some(Transaction {
            session,
            number,
            begun: false,
        });
        Ok(())
    }

    fn exists<'a>(&'a mut self, name: &'a CollectionName) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            // No part of a transaction that an earlier save may have left.
            let named = Sent {
                write: Write::Named(name),
                transaction: None,
            };
            let reply = self.link.send(&named).await?;
            let (found, _) = reply
                .map_err(Refusal::into_error)?
                .into_batch("firstBatch")?;
            Ok(!found.is_empty())
        })
    }

    fn documents<'a>(
        &'a mut self,
        name: &'a CollectionName,
        ids: &'a [DocumentValue],
        filter: Option<&'a DocumentBytes>,
    ) -> BoxFuture<'a, Result<Vec<DocumentBatch>>> {
        Box::pin(self.find(name, ids, filter))
    }

    fn update<'a>(
        &'a mut self,
        name: &'a CollectionName,
        update: &'a DocumentUpdate,
    ) -> BoxFuture<'a, Result<Written>> {
        Box::pin(async move {
            Ok(match self.write(Write::Update { name, update }).await? {
                Ok(0) => Written::NotFound,
                Ok(_) => Written::Saved,
                Err(refused) => Written::Refused(refused.refusal),
            })
        })
    }

    fn insert<'a>(
        &'a mut self,
        name: &'a CollectionName,
        document: &'a DocumentBytes,
    ) -> BoxFuture<'a, Result<Written>> {
        Box::pin(async move {
            let written = self.write(Write::Insert { name, document }).await?;
            Ok(match written {
                Ok(_) => Written::Saved,
                Err(refused) => Written::Refused(refused.refusal),
            })
        })
    }

    fn delete<'a>(
        &'a mut self,
        name: &'a CollectionName,
        ids: &'a [DocumentValue],
    ) -> BoxFuture<'a, Result<Option<RefusedWrites>>> {
        Box::pin(async move { Ok(self.write(Write::Delete { name, ids }).await?.err()) })
    }

    fn collection<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Option<CollectionId>>> {
        Box::pin(async move { Ok(self.found(name).await?.map(|found| found.id)) })
    }

    fn found<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Option<CollectionFound>>> {
        Box::pin(async move {
            // No part of a transaction that an earlier save may have left.
            let look = |write| Sent {
                write,
                transaction: None,
            };
            let described = self.link.send(&look(Write::Described(name))).await?;
            let reply = match described {
                Err(refusal) if refusal.code == Refusal::UNAUTHORIZED => {
                    self.link.send(&look(Write::Named(name))).await?
                }
                described => described,
            };
            let reply = reply.map_err(Refusal::into_error)?;
            let (found, _) = reply.into_batch("firstBatch")?;
            catalog::found(&found, &name.collection)
        })
    }

    fn create_collection<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<StdResult<(), CollectionRefusal>>> {
        Box::pin(async move {
            collection::create(name).map_err(Error::Unsupported)?;
            let answer = self.send(Write::CreateCollection(name)).await?;
            done(answer)
        })
    }

    fn drop_collection<'a>(
        &'a mut self,
        name: &'a CollectionName,
        id: CollectionId,
    ) -> BoxFuture<'a, Result<StdResult<(), CollectionRefusal>>> {
        Box::pin(async move {
            collection::drop(name).map_err(Error::Unsupported)?;
            let id = CollectionId(id.0.filter(|_| self.takes_ids()));
            let answer = self.send(Write::DropCollection { name, id }).await?;
            done(answer)
        })
    }

    fn ids<'a>(
        &'a mut self,
        name: &'a CollectionName,
        filter: Option<&'a DocumentBytes>,
        most: usize,
        found: &'a (dyn Fn(usize) + Send + Sync),
    ) -> BoxFuture<'a, Result<DocumentIds>> {
        Box::pin(self.all_ids(name, filter, most, found))
    }

    fn samples<'a>(
        &'a mut self,
        name: &'a CollectionName,
        ids: &'a DocumentIds,
        count: usize,
        change: Option<&'a BulkChange>,
    ) -> BoxFuture<'a, Result<Result<Vec<BulkSample>, WriteRefusal>>> {
        Box::pin(self.sampled(name, ids, count, change))
    }

    fn write_group<'a>(
        &'a mut self,
        command: &'a BulkCommand,
        ids: &'a DocumentIds,
        range: Range<usize>,
        each: bool,
    ) -> BoxFuture<'a, Result<GroupWritten>> {
        Box::pin(self.group(command, ids, range, each))
    }

    fn indexes<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Vec<DocumentIndex>>> {
        Box::pin(async move {
            // A collection has 64 at most, which come together.
            let reply = self.link.ask(&Command::ListIndexes(name)).await?;
            let (found, _) = reply.into_batch("firstBatch")?;
            catalog::indexes(&found)
        })
    }

    fn building<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Vec<IndexBuilding>>> {
        Box::pin(async move {
            let reply = self.link.ask(&Command::Building(name)).await?;
            let (running, _) = reply.into_batch("firstBatch")?;
            index::building(&running)
        })
    }

    fn expired<'a>(
        &'a mut self,
        name: &'a CollectionName,
        index: &'a IndexCommand,
    ) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async move {
            let now = self.now().await?;
            let Some(filter) = index::expired(&index.definition, now) else {
                return Ok(0);
            };
            let count = Command::Count {
                name,
                view: false,
                filter: Some(&filter),
            };
            let reply = self.link.ask(&count).await?;
            let count = number(reply.body(), "n").and_then(|count| count.try_into().ok());
            count.ok_or_else(|| unreadable("a count without a number"))
        })
    }

    fn create_index<'a>(
        &'a mut self,
        name: &'a CollectionName,
        id: CollectionId,
        index: &'a IndexCommand,
    ) -> BoxFuture<'a, Result<IndexMade>> {
        Box::pin(async move {
            let id = CollectionId(id.0.filter(|_| self.takes_ids()));
            let definition = &index.definition;
            let create = Write::CreateIndex {
                name,
                id,
                definition,
            };
            match self.send(create).await? {
                // The note that all indexes already exist is not read: the server only compares
                // how many there are, and writes it too when another one was dropped meanwhile.
                Ok(_) => Ok(IndexMade::Made),
                // Another server goes on with it as the primary.
                Err(refusal) if refusal.not_primary() => Err(lost(refusal)),
                Err(refusal) => Ok(IndexMade::Refused(index::refused(&refusal))),
            }
        })
    }

    fn drop_index<'a>(
        &'a mut self,
        name: &'a CollectionName,
        id: CollectionId,
        index: &'a str,
    ) -> BoxFuture<'a, Result<Result<(), IndexRefusal>>> {
        Box::pin(async move {
            let id = CollectionId(id.0.filter(|_| self.takes_ids()));
            let index = OneIndex::named(index).map_err(Error::Unsupported)?;
            match self.send(Write::DropIndex { name, id, index }).await? {
                Ok(_) => Ok(Ok(())),
                Err(refusal) if refusal.not_primary() => Err(lost(refusal)),
                Err(refusal) => Ok(Err(index::refused(&refusal))),
            }
        })
    }

    fn commit(&mut self) -> BoxFuture<'_, Result<Written>> {
        Box::pin(async move {
            match self.send(Write::Commit).await? {
                Ok(_) => {
                    self.over();
                    Ok(Written::Saved)
                }
                Err(refusal) => refused(refusal).map(Written::Refused),
            }
        })
    }

    fn settle(&mut self) -> BoxFuture<'_, Result<Settled>> {
        Box::pin(async move {
            self.link.begin();
            let Some(transaction) = self.transaction else {
                self.link.stopped().await?;
                return Ok(Settled::Read);
            };
            if !transaction.begun {
                self.transaction = None;
                return Ok(Settled::GivenUp);
            }
            let settled = match self.send(Write::Abort).await? {
                Ok(_) => Settled::GivenUp,
                Err(refusal) if refusal.code == Refusal::TRANSACTION_COMMITTED => {
                    Settled::Committed
                }
                Err(refusal) if refusal.code == Refusal::NO_SUCH_TRANSACTION => Settled::GivenUp,
                Err(refusal) => return Err(refusal.into_error()),
            };
            self.over();
            Ok(settled)
        })
    }

    fn rest(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.link.begin();
            let goodbye = async {
                // Left open it holds its documents for a minute, against everyone.
                if let Some(before) = self.before.take_if(|before| before.open) {
                    self.transaction = Some(Transaction {
                        session: before.session,
                        number: before.number,
                        begun: true,
                    });
                }
                match self.transaction {
                    Some(left) if left.begun => {
                        if self.send(Write::Abort).await.is_ok() {
                            self.over();
                        }
                    }
                    _ => self.over(),
                }
                // The server would forget the session by itself, in half an hour.
                if self.link.is_open()
                    && let Some(before) = self.before.take()
                {
                    let _ = self.send(Write::EndSession(before.session)).await;
                }
            };
            let _ = tokio::time::timeout(GOODBYE, goodbye).await;
            self.link.close();
        })
    }
}
