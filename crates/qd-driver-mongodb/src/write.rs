//! What saves documents: the one part of this driver that can write, over a connection of its own.
//! The list of what it sends is closed, as that of [`Command`](crate::command::Command) is, and
//! nothing outside this file can make one of them.

use std::sync::Arc;
use std::time::Duration;

use bson::raw::CString;
use bson::spec::BinarySubtype;
use bson::{Binary, RawArrayBuf, RawDocument, RawDocumentBuf, rawdoc};
use qd_core::{
    CollectionName, DocumentBatch, DocumentBytes, DocumentUpdate, DocumentValue, Error,
    RefusedWrites, Result, WriteRefusal, Written,
};
use qd_driver::{BoxFuture, Canceller, DocumentWriter, Settled};
use ring::rand::{SecureRandom, SystemRandom};

use crate::link::{Link, Message, other};
use crate::raw::{only, with_ids};
use crate::refusal;
use crate::session::Cancel;
use crate::wire::{Refusal, Reply, number};

/// How long the last words to the server may take, which the user waits for and learns nothing of.
const GOODBYE: Duration = Duration::from_secs(3);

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
    Commit,
    Abort,
    EndSession(Session),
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
    /// That of a transaction that is over.
    ended: Option<Session>,
}

impl MongoDbWriter {
    pub fn new(link: Link, cancel: Cancel) -> Self {
        Self {
            link,
            cancel: Arc::new(cancel),
            transaction: None,
            ended: None,
        }
    }

    fn over(&mut self) {
        if let Some(transaction) = self.transaction.take() {
            self.ended = Some(transaction.session);
        }
    }

    async fn send(&mut self, write: Write<'_>) -> Result<std::result::Result<Reply, Refusal>> {
        let transaction = self.transaction;
        if let Some(transaction) = &mut self.transaction {
            transaction.begun = true;
        }
        self.link.send(&Sent { write, transaction }).await
    }

    /// How many documents it found.
    async fn write(&mut self, write: Write<'_>) -> Result<std::result::Result<i64, RefusedWrites>> {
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
        let mut key = "firstBatch";
        let mut reply = self.send(find).await?;
        let mut all = Vec::new();
        loop {
            let (documents, cursor) = reply.map_err(Refusal::into_error)?.into_batch(key)?;
            all.push(documents);
            if cursor == 0 {
                return Ok(all);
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
}

/// A refusal that leaves open whether the write was done is as good as no answer.
fn refused(refusal: Refusal) -> Result<WriteRefusal> {
    if refusal.not_primary() || refusal.has_label("UnknownTransactionCommitResult") {
        return Err(Error::ConnectionLost {
            message: refusal.into_error().to_string(),
        });
    }
    Ok(refusal::of_command(&refusal))
}

impl DocumentWriter for MongoDbWriter {
    fn canceller(&mut self) -> Arc<dyn Canceller> {
        self.link.begin();
        self.cancel.clone()
    }

    fn connect(&mut self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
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
        let (session, number) = match self.transaction {
            Some(left) => (left.session, left.number + 1),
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
                    && let Some(session) = self.ended.take()
                {
                    let _ = self.send(Write::EndSession(session)).await;
                }
            };
            let _ = tokio::time::timeout(GOODBYE, goodbye).await;
            self.link.close();
        })
    }
}
