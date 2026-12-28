use std::collections::HashSet;
use std::sync::Arc;

use bson::{RawBsonRef, RawDocument, rawdoc};
use qd_core::{
    CollectionKind, CollectionName, CollectionSizes, CollectionUse, DocumentBatch,
    DocumentCollection, DocumentIndex, DocumentPlan, DocumentQuery, DocumentRead, DocumentValue,
    Error, IndexBuilding, Result, ServerInfo,
};
use qd_driver::{BoxFuture, Canceller, DocumentSession};
use tokio::sync::watch;

use crate::check::{NOWHERE, elsewhere};
use crate::command::{Aggregate, Command, Explained, Find};
use crate::link::{Link, V6_0};
use crate::raw::with_ids;
use crate::read::{Left, Open};
use crate::stages::{Pipeline, document};
use crate::wire::{Refusal, number, unreadable};
use crate::{catalog, index};

/// Names of collections and indexes come this many at a time.
const NAMES: i64 = 1_000;
/// Where the exact count is in the answer.
const COUNTED: &str = "n";

pub(crate) struct MongoDbSession {
    pub link: Link,
    server: ServerInfo,
    cancel: Arc<Cancel>,
    pub open: Option<Open>,
    /// Results the server still holds, and nobody reads any more.
    pub left: Vec<Left>,
    /// Those the server has named as views, to a question about collections or about indexes.
    views: HashSet<CollectionName>,
}

pub(crate) struct Cancel(pub watch::Sender<u64>);

impl Canceller for Cancel {
    fn cancel(&self) -> BoxFuture<'_, Result<()>> {
        self.0.send_modify(|count| *count = count.wrapping_add(1));
        Box::pin(async { Ok(()) })
    }
}

impl MongoDbSession {
    pub async fn connect(mut link: Link, cancel: Cancel) -> Result<Self> {
        link.connect().await?;
        let server = ServerInfo {
            product: "MongoDB".into(),
            version: link.version.clone(),
            tls: link.tls.clone(),
        };
        Ok(Self {
            link,
            server,
            cancel: Arc::new(cancel),
            open: None,
            left: Vec::new(),
            views: HashSet::new(),
        })
    }

    /// Before every command of the user: closing a connection leaves its results on the server.
    async fn begin(&mut self) -> Result<()> {
        self.link.begin();
        self.forget().await
    }

    /// Has the server drop the results left. Only a cancel is an error: a server that is gone or
    /// refuses says so again to the command that comes next.
    pub async fn forget(&mut self) -> Result<()> {
        while let Some(left) = self.left.pop() {
            let kill = Command::KillCursors {
                name: &left.name,
                cursor: left.cursor,
            };
            if let Err(Error::Cancelled) = self.link.send(&kill).await {
                return Err(Error::Cancelled);
            }
        }
        Ok(())
    }

    /// All documents of a list, which the server gives in batches as it does a result.
    /// The collections of `database`, and whether they are only the names this user may see.
    async fn listed(&mut self, database: &str) -> Result<(Vec<DocumentBatch>, bool)> {
        let mut names_only = false;
        loop {
            let command = Command::ListCollections {
                database,
                names_only,
            };
            match self.list(&command).await? {
                Ok(answers) => return Ok((answers, names_only)),
                // A user with rights to some collections may still ask for those.
                Err(refusal) if refusal.code == Refusal::UNAUTHORIZED && !names_only => {
                    names_only = true;
                }
                Err(refusal) => return Err(refusal.into_error()),
            }
        }
    }

    async fn list(
        &mut self,
        command: &Command<'_>,
    ) -> Result<std::result::Result<Vec<DocumentBatch>, Refusal>> {
        let reply = match self.link.send(command).await? {
            Ok(reply) => reply,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let name = reply
            .body()
            .get_document("cursor")
            .and_then(|cursor| cursor.get_str("ns"))
            .ok()
            .and_then(|name| name.split_once('.'))
            .map(|(database, name)| CollectionName::new(database, name));
        let (batch, mut cursor) = reply.into_batch("firstBatch")?;
        let mut all = vec![batch];
        while cursor != 0 {
            let name = name
                .as_ref()
                .ok_or_else(|| unreadable("a list that goes on without a name"))?;
            let more = Command::GetMore {
                name,
                cursor,
                batch: NAMES,
                may_go_on: false,
            };
            let (batch, next) = self.link.ask(&more).await?.into_batch("nextBatch")?;
            all.push(batch);
            cursor = next;
        }
        Ok(Ok(all))
    }

    /// Whether to tell the server that a large sort may use its disk: from 6.0 on it does anyway.
    fn disk(&self) -> bool {
        self.link.wire < V6_0
    }

    async fn count_all(&mut self, name: &CollectionName, read: &DocumentRead) -> Result<u64> {
        let pipeline = match read {
            DocumentRead::Find { filter, .. } => {
                let filter = filter.as_ref().map(document).transpose()?;
                let filter = filter.unwrap_or(rawdoc_empty());
                if outside_match(filter, 0) {
                    return self.count_with(name, Some(filter)).await;
                }
                Pipeline::empty().then(&rawdoc! { "$match": filter.to_owned() })?
            }
            DocumentRead::Pipeline(stages) => Pipeline::checked(stages)?,
        };
        let aggregate = Aggregate {
            name,
            view: self.views.contains(name),
            pipeline: pipeline.then(&rawdoc! { "$count": COUNTED })?,
            batch: 1,
            disk: self.disk(),
        };
        let reply = self.link.ask(&Command::Aggregate(&aggregate)).await?;
        let (batch, _) = reply.into_batch("firstBatch")?;
        // No document at all is what counting nothing gives.
        let Some(counted) = batch.get(0) else {
            return Ok(0);
        };
        let counted = RawDocument::from_bytes(counted).ok();
        counted
            .and_then(|counted| whole(counted, COUNTED))
            .ok_or_else(|| unreadable("a count without a number"))
    }

    async fn count_with(
        &mut self,
        name: &CollectionName,
        filter: Option<&RawDocument>,
    ) -> Result<u64> {
        let count = Command::Count {
            name,
            view: self.views.contains(name),
            filter,
        };
        let reply = self.link.ask(&count).await?;
        whole(reply.body(), "n").ok_or_else(|| unreadable("a count without a number"))
    }
}

fn rawdoc_empty() -> &'static RawDocument {
    RawDocument::from_bytes(b"\x05\0\0\0\0").expect("an empty document")
}

fn whole(document: &RawDocument, key: &str) -> Option<u64> {
    number(document, key)?.try_into().ok()
}

/// Whether `find` takes this filter and the stage `$match` does not.
fn outside_match(filter: &RawDocument, level: usize) -> bool {
    level < 100
        && filter.iter().flatten().any(|(key, value)| {
            matches!(key.as_str(), "$where" | "$near" | "$nearSphere")
                || match value {
                    RawBsonRef::Document(inner) => outside_match(inner, level + 1),
                    RawBsonRef::Array(items) => items.into_iter().flatten().any(|item| {
                        matches!(item, RawBsonRef::Document(inner) if outside_match(inner, level + 1))
                    }),
                    _ => false,
                }
        })
}

impl DocumentSession for MongoDbSession {
    fn server(&self) -> &ServerInfo {
        &self.server
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        self.cancel.clone()
    }

    fn databases(&mut self) -> BoxFuture<'_, Result<Vec<String>>> {
        Box::pin(async move {
            self.begin().await?;
            let reply = self.link.ask(&Command::ListDatabases).await?;
            let strange = |_| unreadable("a list of databases without names");
            let mut names = Vec::new();
            for entry in reply.body().get_array("databases").map_err(strange)? {
                let entry = entry.map_err(|_| unreadable("a list that breaks off"))?;
                let name = entry.as_document().and_then(|it| it.get_str("name").ok());
                names.push(
                    name.ok_or_else(|| unreadable("a database without a name"))?
                        .to_owned(),
                );
            }
            names.sort();
            Ok(names)
        })
    }

    fn collections<'a>(
        &'a mut self,
        database: &'a str,
    ) -> BoxFuture<'a, Result<Vec<DocumentCollection>>> {
        Box::pin(async move {
            self.begin().await?;
            let (answers, _) = self.listed(database).await?;
            let mut all = Vec::new();
            for answer in &answers {
                all.extend(catalog::collections(answer)?);
            }
            all.sort_by(|a, b| a.name.cmp(&b.name));
            self.views.retain(|view| view.database != database);
            let views = all
                .iter()
                .filter(|it| matches!(it.kind, CollectionKind::View { .. }));
            self.views
                .extend(views.map(|view| CollectionName::new(database, &*view.name)));
            Ok(all)
        })
    }

    fn uses<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Option<CollectionUse>>> {
        Box::pin(async move {
            self.begin().await?;
            let (answers, names_only) = self.listed(&name.database).await?;
            catalog::used(&answers, names_only, &name.collection)
        })
    }

    fn indexes<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Vec<DocumentIndex>>> {
        Box::pin(async move {
            self.begin().await?;
            let answers = match self.list(&Command::ListIndexes(name)).await? {
                Ok(answers) => answers,
                Err(refusal) if refusal.code == Refusal::NOT_ON_A_VIEW => {
                    self.views.insert(name.clone());
                    return Ok(Vec::new());
                }
                Err(refusal) if refusal.code == Refusal::NAMESPACE_NOT_FOUND => {
                    return Ok(Vec::new());
                }
                Err(refusal) => return Err(refusal.into_error()),
            };
            let mut all = Vec::new();
            for answer in &answers {
                all.extend(catalog::indexes(answer)?);
            }
            Ok(all)
        })
    }

    fn building<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Vec<IndexBuilding>>> {
        Box::pin(async move {
            self.begin().await?;
            let reply = self.link.ask(&Command::Building(name)).await?;
            let (running, _) = reply.into_batch("firstBatch")?;
            index::building(&running)
        })
    }

    fn read<'a>(
        &'a mut self,
        name: &'a CollectionName,
        query: &'a DocumentQuery,
        first: usize,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            // Checked before the server hears anything.
            let view = self.views.contains(name);
            let prepared = Prepared::new(name, view, query, first, self.disk())?;
            self.leave();
            self.begin().await?;
            if query.limit == Some(0) {
                return Ok(());
            }
            let command = match &prepared {
                Prepared::Find(find) => Command::Find(find),
                Prepared::Aggregate(aggregate) => Command::Aggregate(aggregate),
            };
            let reply = self.link.ask(&command).await?;
            self.open = Some(Open::new(name, &command, reply, query.limit)?);
            Ok(())
        })
    }

    fn next_batch(&mut self, max: usize) -> BoxFuture<'_, Result<DocumentBatch>> {
        Box::pin(self.next(max))
    }

    fn is_read_out(&self) -> bool {
        self.open.as_ref().is_none_or(Open::is_out)
    }

    fn end_read(&mut self) -> BoxFuture<'_, Result<()>> {
        Box::pin(self.end())
    }

    fn about<'a>(&'a mut self, name: &'a CollectionName) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async move {
            self.begin().await?;
            self.count_with(name, None).await
        })
    }

    fn sizes<'a>(&'a mut self, name: &'a CollectionName) -> BoxFuture<'a, Result<CollectionSizes>> {
        Box::pin(async move {
            self.begin().await?;
            // The server's whole answer has some twenty kilobytes of the storage engine's own.
            let asked = Pipeline::empty()
                .then(&rawdoc! { "$collStats": { "storageStats": {} } })?
                .then(&rawdoc! { "$project": { "storageStats": {
                    "count": 1, "size": 1, "storageSize": 1, "totalIndexSize": 1, "indexSizes": 1,
                } } })?;
            let aggregate = Aggregate {
                name,
                view: false,
                pipeline: asked,
                batch: NAMES,
                disk: self.disk(),
            };
            let answers = self.list(&Command::Aggregate(&aggregate)).await?;
            catalog::sizes(&answers.map_err(Refusal::into_error)?)
        })
    }

    fn documents<'a>(
        &'a mut self,
        name: &'a CollectionName,
        ids: &'a [DocumentValue],
    ) -> BoxFuture<'a, Result<Vec<DocumentBatch>>> {
        Box::pin(async move {
            self.begin().await?;
            let filter = with_ids(ids, None);
            let filter = RawDocument::from_bytes(&filter)
                .map_err(|_| Error::Unsupported("an id that cannot be read".into()))?;
            let find = Find {
                name,
                view: self.views.contains(name),
                filter: Some(filter),
                order: &[],
                limit: None,
                batch: ids.len().max(1) as i64,
                disk: false,
            };
            let found = self.list(&Command::Find(&find)).await?;
            found.map_err(Refusal::into_error)
        })
    }

    fn has_transactions(&self) -> bool {
        self.link.transactions
    }

    fn count<'a>(
        &'a mut self,
        name: &'a CollectionName,
        read: &'a DocumentRead,
    ) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async move {
            self.begin().await?;
            self.count_all(name, read).await
        })
    }

    fn check<'a>(
        &'a mut self,
        database: &'a str,
        read: &'a DocumentRead,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let name = CollectionName::new(database, NOWHERE);
            let query = DocumentQuery {
                read: elsewhere(read)?,
                limit: None,
            };
            let prepared = Prepared::new(&name, false, &query, 1, self.disk())?;
            self.begin().await?;
            let command = Command::Explain(prepared.explained());
            match self.link.send(&command).await? {
                Ok(_) => Ok(()),
                // It asks for an index, or for the collection itself.
                Err(refusal)
                    if refusal.mentions(NOWHERE) && refusal.code != Refusal::UNAUTHORIZED =>
                {
                    Err(Error::Unsupported(
                        "the server checks this only against the collection itself, which might \
                         show what is in a document"
                            .into(),
                    ))
                }
                Err(refusal) => Err(refusal.into_error()),
            }
        })
    }

    fn plan<'a>(
        &'a mut self,
        name: &'a CollectionName,
        query: &'a DocumentQuery,
    ) -> BoxFuture<'a, Result<DocumentPlan>> {
        Box::pin(async move {
            let view = self.views.contains(name);
            let prepared = Prepared::new(name, view, query, 1, self.disk())?;
            self.begin().await?;
            let reply = self
                .link
                .ask(&Command::Explain(prepared.explained()))
                .await?;
            Ok(catalog::plan(reply.body()))
        })
    }

    fn close(mut self: Box<Self>) -> BoxFuture<'static, Result<()>> {
        Box::pin(async move {
            // Not worth a new connection: the server drops the result by itself in 10 minutes.
            let _ = self.end().await;
            Ok(())
        })
    }
}

/// A query checked and ready to be sent, or to be explained.
enum Prepared<'a> {
    Find(Find<'a>),
    Aggregate(Aggregate<'a>),
}

impl<'a> Prepared<'a> {
    fn explained(&'a self) -> Explained<'a> {
        match self {
            Self::Find(find) => Explained::Find(find),
            Self::Aggregate(aggregate) => Explained::Aggregate(aggregate),
        }
    }

    fn new(
        name: &'a CollectionName,
        view: bool,
        query: &'a DocumentQuery,
        first: usize,
        disk: bool,
    ) -> Result<Self> {
        let limit = query.limit.map(|limit| limit.min(i64::MAX as u64) as i64);
        let batch = (first.clamp(1, i32::MAX as usize) as i64).min(limit.unwrap_or(i64::MAX));
        Ok(match &query.read {
            DocumentRead::Find { filter, order } => Self::Find(Find {
                name,
                view,
                filter: filter.as_ref().map(document).transpose()?,
                order,
                limit,
                batch,
                disk,
            }),
            DocumentRead::Pipeline(stages) => Self::Aggregate(Aggregate {
                name,
                view,
                pipeline: Pipeline::checked(stages)?,
                batch,
                disk,
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_that_match_does_not_take_are_known() {
        for (filter, outside) in [
            (rawdoc! {}, false),
            (rawdoc! { "a": { "$gt": 1 } }, false),
            (rawdoc! { "where": "$where" }, false),
            (rawdoc! { "$where": "this.a" }, true),
            (
                rawdoc! { "$and": [{ "a": 1 }, { "$or": [{ "$where": "x" }] }] },
                true,
            ),
            (rawdoc! { "at": { "$near": [1, 2] } }, true),
            (rawdoc! { "at": { "$nearSphere": [1, 2] } }, true),
            (
                rawdoc! { "at": { "$geoWithin": { "$center": [[1, 2], 3] } } },
                false,
            ),
        ] {
            assert_eq!(outside_match(&filter, 0), outside, "{filter:?}");
        }
    }
}
