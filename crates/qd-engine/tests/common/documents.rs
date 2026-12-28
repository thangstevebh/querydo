//! A document database made here, for what the engine does between its requests.

use std::collections::{BTreeMap, VecDeque};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qd_core::{
    BulkChange, BulkCommand, BulkSample, BulkWork, ChangeProblem, ChangedKey, CollectionFound,
    CollectionId, CollectionKind, CollectionName, CollectionRefusal, CollectionSizes,
    CollectionUse, ConditionProblem, ConnectionConfig, Database, DbError, DocumentBatch,
    DocumentBytes, DocumentChange, DocumentCollection, DocumentColumn, DocumentComparison,
    DocumentIds, DocumentIndex, DocumentInsert, DocumentNodes, DocumentOrder, DocumentPlan,
    DocumentQuery, DocumentRead, DocumentStep, DocumentUpdate, DocumentValue, EditedText, Error,
    FileTools, FilterKind, GroupRefusal, GroupWritten, IdBatch, IdFilter, IndexBuilding,
    IndexClash, IndexCommand, IndexDrop, IndexMade, IndexPart, IndexProblem, IndexRefusal,
    JsonForm, KeyOrder, LaidOut, MistakenKey, NamesAt, NewDocument, NewDocumentIndex,
    NoDocumentEdit, NoIds, PipelineText, RefusedWrites, Result, SeenKey, SeenKeys, ServerInfo,
    TextEdit, TextProblem, TypedKind, Value, ValueProblem, ViewsOn, WriteRefusal, Written,
};
use qd_driver::{
    BoxFuture, Canceller, DocumentDriver, DocumentSession, DocumentWriter, Paths, Settled,
};
use qd_engine::{DocumentsHandle, Engine, Run, RunStatus, Secrets, Settings};
use secrecy::{ExposeSecret, SecretString};
use tokio::sync::Notify;

/// A document is the text of its number. It has the key `n`, `even` when it is even, and `third`
/// when it can be divided by three: `null` for one that is even too. After the number and a space
/// may come its `word`, the one key that can be edited; the number is its id. A new document takes
/// the word of the one it is a duplicate of, and a typed id by a change of the key `_id`.
pub struct Fake(pub Arc<Server>);

#[derive(Default)]
pub struct Server {
    pub documents: Mutex<usize>,
    /// What the session was asked, by name.
    pub heard: Mutex<Vec<String>>,
    /// Requests by name that wait for a cancel, once each.
    pub hangs: Mutex<VecDeque<&'static str>>,
    /// The batch, counted from 1, that fails with this error.
    pub fails: Mutex<Option<(usize, Error)>>,
    cancelled: Notify,
    pub arrived: Notify,
    pub cells_read: AtomicUsize,
    pub kept: Kept,
}

impl Server {
    pub fn of(documents: usize) -> Arc<Self> {
        let server = Self::default();
        *server.documents.lock().unwrap() = documents;
        Arc::new(server)
    }

    pub fn heard(&self) -> Vec<String> {
        std::mem::take(&mut *self.heard.lock().unwrap())
    }

    async fn asked(&self, name: &'static str) -> Result<()> {
        self.heard.lock().unwrap().push(name.to_owned());
        let hangs = {
            let mut hangs = self.hangs.lock().unwrap();
            let next = hangs.front() == Some(&name);
            next.then(|| hangs.pop_front()).is_some()
        };
        if hangs {
            self.arrived.notify_one();
            self.cancelled.notified().await;
            return Err(Error::Cancelled);
        }
        Ok(())
    }
}

struct Session {
    server: Arc<Server>,
    info: ServerInfo,
    next: usize,
    end: usize,
    batches: usize,
}

struct Cancel(Arc<Server>);

impl Canceller for Cancel {
    fn cancel(&self) -> BoxFuture<'_, Result<()>> {
        self.0.cancelled.notify_waiters();
        Box::pin(async { Ok(()) })
    }
}

fn number(document: &[u8]) -> i64 {
    let document = std::str::from_utf8(document).unwrap();
    let (number, _) = document.split_once(' ').unwrap_or((document, ""));
    number.parse().unwrap()
}

fn word(document: &[u8]) -> Option<&str> {
    let document = std::str::from_utf8(document).unwrap();
    document.split_once(' ').map(|(_, word)| word)
}

fn is_id(at: &[DocumentStep]) -> bool {
    matches!(at, [DocumentStep::Key(key)] if key == "_id")
}

fn changed(document: &[u8], changes: &[DocumentChange]) -> String {
    let typed = |change: &DocumentChange| {
        let text = change.to.as_ref();
        text.map(|text| String::from_utf8(text.0.0.clone()).unwrap())
    };
    let (ids, words): (Vec<_>, Vec<_>) = changes.iter().partition(|it| is_id(&it.at));
    let id = ids.last().and_then(|it| typed(it));
    let id = id.unwrap_or_else(|| number(document).to_string());
    let new = words.last().map(|it| typed(it));
    match new.unwrap_or_else(|| word(document).map(str::to_owned)) {
        Some(word) => format!("{id} {word}"),
        None => id,
    }
}

pub fn column(name: &str) -> DocumentColumn {
    DocumentColumn {
        path: Some(name.split('.').map(str::to_owned).collect()),
        type_name: "int".into(),
        indexed: false,
    }
}

fn cell(document: &[u8], column: &DocumentColumn) -> Option<Value> {
    let n = number(document);
    match column.name().as_str() {
        "n" | "other keys" => Some(Value::Int(n)),
        "even" => (n % 2 == 0).then_some(Value::Bool(true)),
        "third" => (n % 3 == 0).then_some(match n % 2 {
            0 => Value::Null,
            _ => Value::Int(n / 3),
        }),
        "word" => word(document).map(|word| Value::Text(word.into())),
        "wide" => Some(Value::Text("x".repeat(40 << 20))),
        _ => None,
    }
}

impl DocumentDriver for Fake {
    fn database(&self) -> Database {
        Database::MongoDb
    }

    fn connect<'a>(
        &'a self,
        _: &'a ConnectionConfig,
        _: Option<&'a SecretString>,
        _: Arc<dyn Paths>,
    ) -> BoxFuture<'a, Result<Box<dyn DocumentSession>>> {
        let session = Session {
            server: Arc::clone(&self.0),
            info: ServerInfo {
                product: "Fake".into(),
                version: "1.0".into(),
                tls: None,
            },
            next: 0,
            end: 0,
            batches: 0,
        };
        Box::pin(async { Ok(Box::new(session) as Box<dyn DocumentSession>) })
    }

    fn untested(&self, _: &ServerInfo) -> Option<&'static str> {
        Some("2.0")
    }

    fn columns(&self, first: &DocumentBatch, indexes: &[DocumentIndex]) -> Vec<DocumentColumn> {
        let mut columns = vec![column("n")];
        if !first.is_empty() {
            columns.extend([column("even"), column("third")]);
        }
        columns.extend(indexes.iter().map(|index| column(&index.name)));
        columns
    }

    fn column(
        &self,
        read: &[Arc<DocumentBatch>],
        path: &[String],
        _: &[DocumentIndex],
    ) -> DocumentColumn {
        let documents: usize = read.iter().map(|batch| batch.len()).sum();
        DocumentColumn {
            path: Some(path.to_vec()),
            type_name: format!("of {documents}"),
            indexed: false,
        }
    }

    fn row(&self, document: &[u8], columns: &[DocumentColumn]) -> Vec<Option<Value>> {
        self.0.cells_read.fetch_add(1, Ordering::SeqCst);
        columns
            .iter()
            .map(|column| cell(document, column))
            .collect()
    }

    fn typed_row(&self, document: &[u8], columns: &[DocumentColumn]) -> Vec<Option<String>> {
        let row = self.row(document, columns).into_iter();
        row.map(|cell| cell.map(|cell| format!("typed {cell:?}")))
            .collect()
    }

    fn extended_json(&self, document: &[u8], form: JsonForm, out: &mut String) {
        let space = if form == JsonForm::Indented { " " } else { "" };
        out.push_str(&format!("{{\"n\":{space}{}}}", number(document)));
    }

    fn nodes(&self, document: &[u8], at: &[usize], range: Range<usize>) -> DocumentNodes {
        DocumentNodes {
            nodes: Vec::new(),
            total: number(document) as usize * 1_000 + at.len() * 100 + range.len(),
        }
    }

    fn node(&self, document: &[u8], at: &[usize]) -> Option<Value> {
        (!at.is_empty()).then(|| Value::Int(number(document) * 100 + at.len() as i64))
    }

    fn typed_node(&self, document: &[u8], at: &[usize]) -> Option<String> {
        self.node(document, at)
            .map(|value| format!("typed {value:?}"))
    }

    fn id_filter(&self, document: &[u8], path: &[String]) -> Result<IdFilter, NoIds> {
        match cell(document, &column(&path.join("."))) {
            None => Err(NoIds::Missing),
            Some(Value::Null) => Err(NoIds::Null),
            Some(value) => Ok(IdFilter {
                text: format!("id {value:?}"),
                said: String::new(),
                many: false,
            }),
        }
    }

    fn notation(&self) -> &'static str {
        "fakesh"
    }

    fn file_tools(&self) -> FileTools {
        FileTools {
            writes: "fakeexport",
            reads: "fakeimport",
        }
    }

    fn read_filter(&self, text: &str) -> Result<Option<DocumentBytes>, TextProblem> {
        Ok((!text.is_empty()).then(|| DocumentBytes(text.into())))
    }

    fn read_pipeline(&self, _: &str) -> PipelineText {
        unimplemented!()
    }

    fn write_condition(
        &self,
        text: &str,
        column: &DocumentColumn,
        _: &DocumentComparison,
    ) -> Result<String, ConditionProblem> {
        Ok(format!("{text}+{}", column.name()))
    }

    fn read_condition(&self, _: &str, _: &DocumentColumn) -> Option<DocumentComparison> {
        None
    }

    fn keys(&self, read: &[Arc<DocumentBatch>], _: &[DocumentIndex]) -> Vec<DocumentColumn> {
        let documents: usize = read.iter().map(|batch| batch.len()).sum();
        vec![column(&format!("of {documents}"))]
    }

    fn seen_keys(&self, read: &[DocumentBatch]) -> SeenKeys {
        let numbers = read.iter().flat_map(|batch| batch.iter()).map(number);
        let key = |n: i64| SeenKey {
            name: Some(n.to_string()),
            ..SeenKey::default()
        };
        SeenKeys {
            documents: read.len(),
            keys: numbers.map(key).collect(),
        }
    }

    fn names_in_filter(
        &self,
        text: &str,
        cursor: usize,
        keys: &[DocumentColumn],
    ) -> Option<NamesAt> {
        (!keys.is_empty()).then(|| NamesAt {
            typed: text.to_owned(),
            replace: 0..cursor,
            names: Vec::new(),
        })
    }

    fn names_in_pipeline(
        &self,
        text: &str,
        cursor: usize,
        keys: &[DocumentColumn],
    ) -> Option<NamesAt> {
        let mut names = self.names_in_filter(text, cursor, keys)?;
        names.replace = cursor..cursor;
        Some(names)
    }

    fn names_in_change(
        &self,
        text: &str,
        cursor: usize,
        keys: &[DocumentColumn],
    ) -> Option<NamesAt> {
        self.names_in_filter(text, cursor, keys)
    }

    fn start_pipeline(
        &self,
        text: &str,
        filter: &str,
        order: &[DocumentOrder],
    ) -> Option<TextEdit> {
        Some(TextEdit {
            replace: 0..text.len(),
            text: filter.to_owned(),
            cursor: order.len(),
        })
    }

    fn lay_out(&self, text: &str, lines: bool) -> Option<LaidOut> {
        lines.then(|| LaidOut {
            text: format!("{text}\n"),
            object: 0..text.len(),
        })
    }

    fn definition(&self, _: &DocumentCollection) -> Option<String> {
        None
    }

    fn index_options(&self, _: &DocumentIndex) -> String {
        String::new()
    }

    fn filter_kind(&self, _: &DocumentColumn) -> Option<FilterKind> {
        None
    }

    fn mistaken_key(&self, _: &str, _: &[DocumentColumn]) -> Option<MistakenKey> {
        None
    }

    fn searched(&self, _: &DocumentRead) -> Option<DocumentQuery> {
        None
    }

    fn refuses_filter(&self, error: &DbError) -> bool {
        error.code.as_deref() == Some("filter")
    }

    fn steps(&self, _: &[u8], at: &[usize]) -> Option<Vec<DocumentStep>> {
        (at == [1]).then(|| vec![DocumentStep::Key("word".into())])
    }

    fn may_edit(&self, _: &[u8], at: &[DocumentStep], new: bool) -> Result<(), NoDocumentEdit> {
        match at {
            [DocumentStep::Key(key)] if key == "word" => Ok(()),
            _ if new && is_id(at) => Ok(()),
            _ => Err(NoDocumentEdit::Id),
        }
    }

    fn edited_text(&self, document: &[u8], _: &[DocumentStep]) -> Option<EditedText> {
        word(document).map(|word| EditedText {
            kind: "string",
            text: word.into(),
        })
    }

    fn usual_kind(&self, read: &[Arc<DocumentBatch>], _: &[String]) -> Option<&'static str> {
        let mut documents = read.iter().flat_map(|batch| batch.iter());
        documents.find_map(word).map(|_| "string")
    }

    fn kinds(&self) -> &'static [TypedKind] {
        &[TypedKind {
            name: "string",
            note: "a word",
        }]
    }

    fn read_value(&self, text: &str, _: &str) -> Result<DocumentValue, ValueProblem> {
        match text {
            "" => Err(ValueProblem::Value("Type a word.".into())),
            _ => Ok(DocumentValue(DocumentBytes(text.into()))),
        }
    }

    fn null_value(&self) -> DocumentValue {
        DocumentValue(DocumentBytes(b"null".to_vec()))
    }

    fn id(&self, document: &[u8]) -> Option<DocumentValue> {
        let id = number(document).to_string().into_bytes();
        Some(DocumentValue(DocumentBytes(id)))
    }

    fn id_key(&self) -> &'static str {
        "_id"
    }

    fn edited(
        &self,
        document: &[u8],
        changes: &[DocumentChange],
    ) -> Result<DocumentBytes, NoDocumentEdit> {
        for change in changes {
            self.may_edit(document, &change.at, true)?;
        }
        Ok(DocumentBytes(changed(document, changes).into_bytes()))
    }

    fn with_change(
        &self,
        document: &[u8],
        _: &[DocumentChange],
        change: DocumentChange,
    ) -> Result<Vec<DocumentChange>, NoDocumentEdit> {
        let changes = vec![change];
        let new = self.edited(document, &changes)?;
        Ok(if new.0 == document { vec![] } else { changes })
    }

    fn without_change(
        &self,
        _: &[u8],
        _: &[DocumentChange],
        _: &[DocumentStep],
    ) -> Result<Vec<DocumentChange>, NoDocumentEdit> {
        Ok(Vec::new())
    }

    fn update(
        &self,
        collection: &str,
        document: &[u8],
        changes: &[DocumentChange],
    ) -> Result<Option<DocumentUpdate>, NoDocumentEdit> {
        for change in changes {
            self.may_edit(document, &change.at, false)?;
        }
        let new = changed(document, changes);
        Ok((new.as_bytes() != document).then(|| DocumentUpdate {
            filter: DocumentBytes(document.to_vec()),
            text: format!("{collection}: {new}"),
            update: DocumentBytes(new.into_bytes()),
        }))
    }

    fn changed_since(
        &self,
        read: &[u8],
        now: &[u8],
        changes: &[DocumentChange],
    ) -> Option<ChangedKey> {
        assert!(!changes.is_empty());
        (word(read) != word(now)).then(|| ChangedKey {
            name: "word".into(),
            now: word(now).map(str::to_owned),
        })
    }

    fn holds(&self, document: &[u8], changes: &[DocumentChange]) -> bool {
        changed(document, changes).as_bytes() == document
    }

    fn new_id(&self) -> DocumentValue {
        DocumentValue(DocumentBytes(b"1000".to_vec()))
    }

    fn insert(
        &self,
        collection: &str,
        new: &NewDocument,
    ) -> Result<DocumentInsert, NoDocumentEdit> {
        let typed = new.changes.iter().find(|it| is_id(&it.at));
        let id = typed.and_then(|it| it.to.clone()).unwrap_or(new.id.clone());
        let rest = new.changes.iter().filter(|it| !is_id(&it.at));
        let rest: Vec<_> = rest.cloned().collect();
        let mut document = String::from_utf8(id.0.0.clone()).unwrap();
        if let Some(word) = new.from.as_ref().and_then(|from| word(&from.0)) {
            document = format!("{document} {word}");
        }
        for change in &rest {
            self.may_edit(document.as_bytes(), &change.at, true)?;
        }
        let document = changed(document.as_bytes(), &rest);
        Ok(DocumentInsert {
            id,
            text: format!("{collection} + {document}"),
            document: DocumentBytes(document.into_bytes()),
        })
    }

    fn deletion(&self, collection: &str, id: &DocumentValue) -> String {
        format!("{collection} - {}", number(&id.0.0))
    }

    /// A change is the new word.
    fn read_change(&self, text: &str) -> Result<BulkChange, ChangeProblem> {
        Ok(BulkChange {
            update: DocumentBytes(text.into()),
            stages: false,
        })
    }

    fn bulk_text(
        &self,
        collection: &str,
        filter: Option<&DocumentBytes>,
        work: &BulkWork,
    ) -> String {
        let text = |of: &DocumentBytes| String::from_utf8(of.0.clone()).unwrap();
        let filter = filter.map_or("all".into(), text);
        match work {
            BulkWork::Update(change) => {
                format!("{collection}: {filter} = {}", text(&change.update))
            }
            BulkWork::Delete => format!("{collection}: - {filter}"),
        }
    }

    fn index_orders(&self) -> Vec<KeyOrder> {
        vec![KeyOrder::Ascending, KeyOrder::Descending]
    }

    /// The definition is the name.
    fn index_command(
        &self,
        collection: &str,
        index: &NewDocumentIndex,
    ) -> Result<IndexCommand, IndexProblem> {
        if index.name.is_empty() {
            return Err(IndexProblem {
                part: IndexPart::Name,
                said: "Name this index.".into(),
            });
        }
        Ok(IndexCommand {
            name: index.name.clone(),
            definition: DocumentBytes(index.name.clone().into()),
            text: format!("{collection} + index {}", index.name),
            expires: index.expires_after_seconds.is_some(),
        })
    }

    fn collection_command(&self, name: &CollectionName) -> Result<String, String> {
        match name.collection.as_str() {
            "" => Err("Name this collection.".into()),
            _ => Ok(format!("+ {name}")),
        }
    }

    fn collection_drop(&self, name: &CollectionName) -> Result<String, String> {
        match name.database.as_str() {
            "admin" => Err("Nothing is dropped in admin.".into()),
            _ => Ok(format!("- {name}")),
        }
    }

    fn index_clash(&self, new: &IndexCommand, there: &[DocumentIndex]) -> Option<IndexClash> {
        let same = there.iter().find(|it| it.name == new.name)?;
        Some(IndexClash::SameKeys(same.name.clone()))
    }

    fn index_drop(&self, collection: &str, index: &DocumentIndex) -> Result<IndexDrop, String> {
        if index.name == "_id_" {
            return Err("The _id_ index can't be dropped.".into());
        }
        Ok(IndexDrop {
            name: index.name.clone(),
            text: format!("{collection} - index {}", index.name),
            again: format!("{collection} + index {}", index.name),
        })
    }

    fn kept_id(&self, ids: &DocumentIds, at: usize) -> Option<DocumentValue> {
        Some(DocumentValue(DocumentBytes(ids.get(at)?.to_vec())))
    }

    fn difference(&self, read: &[u8], now: &[u8]) -> Option<ChangedKey> {
        self.changed_since(
            read,
            now,
            &[DocumentChange {
                at: Vec::new(),
                to: None,
            }],
        )
    }

    fn writer(
        &self,
        config: &ConnectionConfig,
        secret: Option<&SecretString>,
        _: Arc<dyn Paths>,
    ) -> Result<Box<dyn DocumentWriter>> {
        assert!(!config.read_only, "the engine asks first");
        assert_eq!(secret.map(ExposeSecret::expose_secret), Some("secret"));
        self.0.kept.writers.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Writer {
            server: Arc::clone(&self.0),
            together: None,
            committed: false,
        }))
    }
}

impl DocumentSession for Session {
    fn server(&self) -> &ServerInfo {
        &self.info
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        Arc::new(Cancel(Arc::clone(&self.server)))
    }

    fn databases(&mut self) -> BoxFuture<'_, Result<Vec<String>>> {
        Box::pin(async {
            self.server.asked("databases").await?;
            Ok(vec!["shop".into()])
        })
    }

    fn collections<'a>(&'a mut self, _: &'a str) -> BoxFuture<'a, Result<Vec<DocumentCollection>>> {
        Box::pin(async {
            self.server.asked("collections").await?;
            Ok(Vec::new())
        })
    }

    fn indexes<'a>(
        &'a mut self,
        _: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Vec<DocumentIndex>>> {
        Box::pin(async {
            self.server.asked("indexes").await?;
            Ok(vec![index("later")])
        })
    }

    fn building<'a>(
        &'a mut self,
        _: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Vec<IndexBuilding>>> {
        Box::pin(async {
            self.server.asked("building").await?;
            let making = self.server.kept.indexes.making.lock().unwrap();
            Ok(making.iter().cloned().collect())
        })
    }

    fn read<'a>(
        &'a mut self,
        _: &'a CollectionName,
        query: &'a DocumentQuery,
        first: usize,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.server.asked("read").await?;
            let documents = *self.server.documents.lock().unwrap();
            assert_eq!(first, Settings::default().first_batch);
            self.next = 0;
            self.batches = 0;
            self.end = query
                .limit
                .map_or(documents, |limit| documents.min(limit as usize));
            Ok(())
        })
    }

    fn next_batch(&mut self, max: usize) -> BoxFuture<'_, Result<DocumentBatch>> {
        Box::pin(async move {
            self.server.asked("next").await?;
            self.batches += 1;
            if let Some((batch, error)) = &*self.server.fails.lock().unwrap()
                && *batch == self.batches
            {
                return Err(error.clone());
            }
            let to = self.end.min(self.next + max);
            let (mut bytes, mut at) = (Vec::new(), Vec::new());
            for n in self.next..to {
                let start = bytes.len() as u32;
                bytes.extend_from_slice(n.to_string().as_bytes());
                at.push(start..bytes.len() as u32);
            }
            self.next = to;
            Ok(DocumentBatch::new(bytes, at).unwrap())
        })
    }

    fn is_read_out(&self) -> bool {
        self.next == self.end
    }

    fn end_read(&mut self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async {
            self.server.asked("end").await?;
            self.end = 0;
            Ok(())
        })
    }

    fn about<'a>(&'a mut self, _: &'a CollectionName) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async {
            self.server.asked("about").await?;
            Ok(*self.server.documents.lock().unwrap() as u64)
        })
    }

    fn uses<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Option<CollectionUse>>> {
        Box::pin(async {
            self.server.asked("uses").await?;
            let kept = &self.server.kept;
            Ok(kept.found(name).map(|found| CollectionUse {
                found,
                views: kept.collections.views.lock().unwrap().clone(),
                last: kept.collections.others.lock().unwrap().is_empty(),
                on_nothing: false,
            }))
        })
    }

    fn sizes<'a>(&'a mut self, _: &'a CollectionName) -> BoxFuture<'a, Result<CollectionSizes>> {
        Box::pin(async {
            self.server.asked("sizes").await?;
            if self
                .server
                .kept
                .collections
                .hides_sizes
                .load(Ordering::SeqCst)
            {
                return Err(Error::Database(DbError {
                    code: None,
                    message: "not authorized".into(),
                    detail: None,
                    hint: None,
                    position: None,
                }));
            }
            Ok(CollectionSizes {
                data: 4_096,
                ..CollectionSizes::default()
            })
        })
    }

    fn documents<'a>(
        &'a mut self,
        _: &'a CollectionName,
        ids: &'a [DocumentValue],
    ) -> BoxFuture<'a, Result<Vec<DocumentBatch>>> {
        Box::pin(async {
            self.server.asked("documents").await?;
            Ok(self.server.kept.with(ids, None))
        })
    }

    fn has_transactions(&self) -> bool {
        !self.server.kept.alone.load(Ordering::SeqCst)
    }

    fn count<'a>(
        &'a mut self,
        _: &'a CollectionName,
        _: &'a DocumentRead,
    ) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async {
            self.server.asked("count").await?;
            Ok(7)
        })
    }

    fn check<'a>(&'a mut self, _: &'a str, _: &'a DocumentRead) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.server.asked("check"))
    }

    fn plan<'a>(
        &'a mut self,
        _: &'a CollectionName,
        _: &'a DocumentQuery,
    ) -> BoxFuture<'a, Result<DocumentPlan>> {
        Box::pin(async {
            self.server.asked("plan").await?;
            Ok(DocumentPlan::default())
        })
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, Result<()>> {
        Box::pin(async move { self.server.asked("close").await })
    }
}

/// The documents that can be saved, and what goes wrong with a save.
#[derive(Default)]
pub struct Kept {
    pub documents: Mutex<BTreeMap<i64, String>>,
    /// A server without transactions.
    pub alone: AtomicBool,
    /// Someone dropped the collection.
    pub dropped: AtomicBool,
    /// The next times the writer is asked for one of these, by name and in this order.
    pub trouble: Mutex<VecDeque<(&'static str, Trouble)>>,
    /// How many there were: one knows what the save before left on the server.
    pub writers: AtomicUsize,
    /// Another one means another collection of the same name.
    pub collection: AtomicU8,
    /// A document that the server refuses to change, and why.
    pub refuses: Mutex<Option<(i64, WriteRefusal)>>,
    /// The first document is found twice.
    pub twin: AtomicBool,
    /// How long a group takes.
    pub slow: Mutex<Duration>,
    pub indexes: Indexes,
    pub collections: Collections,
}

/// Those of the database, of which `orders` is one unless it is dropped.
#[derive(Default)]
pub struct Collections {
    /// `orders` is this kind of thing; a collection when there is nothing here.
    pub kind: Mutex<Option<CollectionKind>>,
    pub others: Mutex<Vec<String>>,
    pub views: Mutex<Option<ViewsOn>>,
    pub refuses: Mutex<Option<CollectionRefusal>>,
    /// What is refused was done all the same.
    pub late: AtomicBool,
    /// This user may not see how large `orders` is.
    pub hides_sizes: AtomicBool,
}

#[derive(Default)]
pub struct Indexes {
    /// With the one being made.
    pub all: Mutex<Vec<DocumentIndex>>,
    pub making: Mutex<Option<IndexBuilding>>,
    /// How long that takes; for ever when it is zero.
    pub takes: Mutex<Duration>,
    pub refuses: Mutex<Option<IndexRefusal>>,
    /// How many documents a new one would delete.
    pub expired: AtomicUsize,
}

impl Kept {
    /// What has this name.
    pub fn found(&self, name: &CollectionName) -> Option<CollectionFound> {
        let number = self.collection.load(Ordering::SeqCst);
        let kind = self.collections.kind.lock().unwrap().clone();
        let orders = name.collection == "orders" && !self.dropped.load(Ordering::SeqCst);
        let others = self.collections.others.lock().unwrap();
        if !orders && !others.contains(&name.collection) {
            return None;
        }
        let kind = kind
            .filter(|_| orders)
            .unwrap_or(CollectionKind::Collection);
        let is_view = matches!(kind, CollectionKind::View { .. });
        Some(CollectionFound {
            collection: DocumentCollection {
                name: name.collection.clone(),
                kind,
                capped: false,
                raw: DocumentBytes(vec![number]),
            },
            id: CollectionId((!is_view).then_some([number; 16])),
        })
    }
}

impl Indexes {
    pub fn of(names: &[&str]) -> Self {
        let indexes = Self::default();
        *indexes.all.lock().unwrap() = names.iter().map(|name| index(name)).collect();
        indexes
    }

    pub fn names(&self) -> Vec<String> {
        let all = self.all.lock().unwrap();
        all.iter().map(|it| it.name.clone()).collect()
    }

    /// The server is so far.
    pub fn at(&self, percent: u8) {
        if let Some(making) = &mut *self.making.lock().unwrap() {
            making.percent = Some(percent);
        }
    }

    /// The server is through with the one it makes.
    pub fn ready(&self) {
        *self.making.lock().unwrap() = None;
    }

    /// Whoever asks for it.
    pub fn remove(&self, name: &str) -> bool {
        let mut making = self.making.lock().unwrap();
        *making = making.take().filter(|it| it.name != name);
        let mut all = self.all.lock().unwrap();
        let before = all.len();
        all.retain(|it| it.name != name);
        all.len() < before
    }
}

pub enum Trouble {
    /// Not this time.
    None,
    Refused(WriteRefusal),
    /// The first so many of a group are deleted, then this. `whole`: the server does not say how
    /// many.
    RefusedAfter {
        done: usize,
        whole: bool,
        refusal: WriteRefusal,
    },
    /// No answer comes; `done` says whether the server did it.
    Lost {
        done: bool,
    },
    /// As `Lost`, at a cancel.
    Hangs {
        done: bool,
    },
    /// Another program was faster: this document holds this now, or is gone.
    Before(i64, Option<&'static str>),
}

impl Kept {
    pub fn fill(&self, documents: &[(i64, &str)]) {
        *self.documents.lock().unwrap() = documents
            .iter()
            .map(|(id, word)| (*id, format!("{id} {word}")))
            .collect();
    }

    pub fn put_paid(&self, count: i64) {
        self.put((0..count).map(|id| Write::Put(format!("{id} paid"))));
    }

    /// Another program writes this document.
    pub fn write(&self, id: i64, word: &str) {
        self.put([Write::Put(format!("{id} {word}"))]);
    }

    pub fn remove(&self, id: i64) {
        self.put([Write::Delete(id)]);
    }

    pub fn has(&self) -> Vec<String> {
        self.documents.lock().unwrap().values().cloned().collect()
    }

    pub fn expect(&self, trouble: impl IntoIterator<Item = (&'static str, Trouble)>) {
        self.trouble.lock().unwrap().extend(trouble);
    }

    fn with(&self, ids: &[DocumentValue], filter: Option<&DocumentBytes>) -> Vec<DocumentBatch> {
        let documents = self.documents.lock().unwrap();
        let (mut bytes, mut at) = (Vec::new(), Vec::new());
        for id in ids {
            let found = documents.get(&number(&id.0.0));
            if let Some(document) = found.filter(|it| fits(it, filter)) {
                let start = bytes.len() as u32;
                bytes.extend_from_slice(document.as_bytes());
                at.push(start..bytes.len() as u32);
            }
        }
        vec![DocumentBatch::new(bytes, at).unwrap()]
    }

    fn put(&self, writes: impl IntoIterator<Item = Write>) {
        let mut documents = self.documents.lock().unwrap();
        for write in writes {
            match write {
                Write::Put(document) => documents.insert(number(document.as_bytes()), document),
                Write::Delete(id) => documents.remove(&id),
            };
        }
    }
}

/// A filter is the word a document has.
fn fits(document: &str, filter: Option<&DocumentBytes>) -> bool {
    let word = word(document.as_bytes()).map(str::as_bytes);
    filter.is_none_or(|filter| word == Some(&filter.0))
}

struct Writer {
    server: Arc<Server>,
    /// What the open transaction would save.
    together: Option<Vec<Write>>,
    /// The transaction whose commit got no answer had been through.
    committed: bool,
}

enum Write {
    Put(String),
    Delete(i64),
}

fn lost() -> Error {
    Error::ConnectionLost {
        message: "the cable is out".into(),
    }
}

impl Writer {
    /// What the server does, and whether it answers: a refusal instead, or an error.
    async fn asked(
        &self,
        name: &'static str,
        said: String,
    ) -> (bool, Result<Option<WriteRefusal>>) {
        self.server.heard.lock().unwrap().push(said);
        let trouble = {
            let mut trouble = self.server.kept.trouble.lock().unwrap();
            let next = trouble.front().is_some_and(|(at, _)| *at == name);
            next.then(|| trouble.pop_front()).flatten()
        };
        match trouble.map(|(_, trouble)| trouble) {
            None | Some(Trouble::None) => (true, Ok(None)),
            Some(Trouble::Refused(refusal) | Trouble::RefusedAfter { refusal, .. }) => {
                (false, Ok(Some(refusal)))
            }
            Some(Trouble::Lost { done }) => (done, Err(lost())),
            Some(Trouble::Hangs { done }) => {
                self.server.arrived.notify_one();
                self.server.cancelled.notified().await;
                (done, Err(Error::Cancelled))
            }
            Some(Trouble::Before(id, word)) => {
                let mut documents = self.server.kept.documents.lock().unwrap();
                match word {
                    Some(word) => documents.insert(id, format!("{id} {word}")),
                    None => documents.remove(&id),
                };
                (true, Ok(None))
            }
        }
    }
}

impl Writer {
    fn write(&mut self, write: Write) {
        match &mut self.together {
            Some(together) => together.push(write),
            None => self.server.kept.put([write]),
        }
    }
}

impl DocumentWriter for Writer {
    fn canceller(&mut self) -> Arc<dyn Canceller> {
        Arc::new(Cancel(Arc::clone(&self.server)))
    }

    fn connect(&mut self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { self.asked("connect", "w connect".into()).await.1.map(drop) })
    }

    fn has_transactions(&self) -> bool {
        !self.server.kept.alone.load(Ordering::SeqCst)
    }

    fn begin(&mut self) -> Result<()> {
        self.server.heard.lock().unwrap().push("w begin".into());
        self.together = Some(Vec::new());
        Ok(())
    }

    fn documents<'a>(
        &'a mut self,
        _: &'a CollectionName,
        ids: &'a [DocumentValue],
        filter: Option<&'a DocumentBytes>,
    ) -> BoxFuture<'a, Result<Vec<DocumentBatch>>> {
        Box::pin(async move {
            let (name, said) = match filter {
                Some(_) => ("filter", format!("w filter {}", ids.len())),
                None => ("find", format!("w find {}", ids.len())),
            };
            self.asked(name, said).await.1?;
            Ok(self.server.kept.with(ids, filter))
        })
    }

    fn exists<'a>(&'a mut self, _: &'a CollectionName) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async {
            self.asked("exists", "w exists".into()).await.1?;
            assert!(self.together.is_none(), "asked before the transaction");
            Ok(!self.server.kept.dropped.load(Ordering::SeqCst))
        })
    }

    fn update<'a>(
        &'a mut self,
        _: &'a CollectionName,
        update: &'a DocumentUpdate,
    ) -> BoxFuture<'a, Result<Written>> {
        Box::pin(async {
            let new = String::from_utf8(update.update.0.clone()).unwrap();
            let (done, answer) = self.asked("update", format!("w update {new}")).await;
            let as_read = {
                let documents = self.server.kept.documents.lock().unwrap();
                let now = documents.get(&number(new.as_bytes()));
                now.is_some_and(|now| now.as_bytes() == update.filter.0)
            };
            if done && as_read {
                self.write(Write::Put(new));
            }
            Ok(match answer? {
                Some(refusal) => Written::Refused(refusal),
                None if as_read => Written::Saved,
                None => Written::NotFound,
            })
        })
    }

    fn insert<'a>(
        &'a mut self,
        _: &'a CollectionName,
        document: &'a DocumentBytes,
    ) -> BoxFuture<'a, Result<Written>> {
        Box::pin(async {
            let new = String::from_utf8(document.0.clone()).unwrap();
            let (done, answer) = self.asked("insert", format!("w insert {new}")).await;
            if done {
                self.write(Write::Put(new));
            }
            Ok(answer?.map_or(Written::Saved, Written::Refused))
        })
    }

    fn delete<'a>(
        &'a mut self,
        _: &'a CollectionName,
        ids: &'a [DocumentValue],
    ) -> BoxFuture<'a, Result<Option<RefusedWrites>>> {
        Box::pin(async {
            let after = match self.server.kept.trouble.lock().unwrap().front() {
                Some(("delete", Trouble::RefusedAfter { done, whole, .. })) => {
                    Some((*done, *whole))
                }
                _ => None,
            };
            let said = format!("w delete {}", ids.len());
            let (done, answer) = self.asked("delete", said).await;
            let (count, from) = match after {
                Some((done, whole)) => (done, (!whole).then_some(done)),
                None if done => (ids.len(), None),
                None => (0, None),
            };
            for id in &ids[..count] {
                self.write(Write::Delete(number(&id.0.0)));
            }
            Ok(answer?.map(|refusal| RefusedWrites { from, refusal }))
        })
    }

    fn collection<'a>(
        &'a mut self,
        _: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Option<CollectionId>>> {
        Box::pin(async {
            self.asked("collection", "w collection".into()).await.1?;
            let kept = &self.server.kept;
            let id = CollectionId(Some([kept.collection.load(Ordering::SeqCst); 16]));
            Ok((!kept.dropped.load(Ordering::SeqCst)).then_some(id))
        })
    }

    fn ids<'a>(
        &'a mut self,
        _: &'a CollectionName,
        filter: Option<&'a DocumentBytes>,
        most: usize,
        found: &'a (dyn Fn(usize) + Send + Sync),
    ) -> BoxFuture<'a, Result<DocumentIds>> {
        Box::pin(async move {
            self.asked("ids", "w ids".into()).await.1?;
            let mut ids = IdBatch::default();
            let kept = &self.server.kept;
            let documents = kept.documents.lock().unwrap();
            let fits = |it: &&String| fits(it, filter);
            let first = documents.values().filter(fits);
            let first = first.take(kept.twin.load(Ordering::SeqCst).into());
            for document in first.chain(documents.values().filter(fits)).take(most) {
                ids.push(&[number(document.as_bytes()).to_string().as_bytes()]);
            }
            let mut all = DocumentIds::default();
            all.append(ids);
            found(all.len());
            Ok(all)
        })
    }

    fn samples<'a>(
        &'a mut self,
        _: &'a CollectionName,
        ids: &'a DocumentIds,
        count: usize,
        change: Option<&'a BulkChange>,
    ) -> BoxFuture<'a, Result<Result<Vec<BulkSample>, WriteRefusal>>> {
        Box::pin(async move {
            let said = format!("w samples {count}");
            if let Some(refusal) = self.asked("samples", said).await.1? {
                return Ok(Err(refusal));
            }
            let refuses = self.server.kept.refuses.lock().unwrap().clone();
            let sample = |id: &[u8]| {
                let id = DocumentValue(DocumentBytes(id.to_vec()));
                let found = self.server.kept.with(std::slice::from_ref(&id), None);
                let refusal = refuses.as_ref().filter(|_| change.is_some());
                let refusal = refusal.filter(|(it, _)| *it == number(&id.0.0));
                Some(BulkSample {
                    document: DocumentBytes(found[0].get(0)?.to_vec()),
                    id,
                    keys: Vec::new(),
                    more: 0,
                    refused: refusal.map(|(_, refusal)| refusal.said.clone()),
                })
            };
            Ok(Ok(ids.iter(0..count).filter_map(sample).collect()))
        })
    }

    fn write_group<'a>(
        &'a mut self,
        command: &'a BulkCommand,
        ids: &'a DocumentIds,
        range: Range<usize>,
        each: bool,
    ) -> BoxFuture<'a, Result<GroupWritten>> {
        Box::pin(async move {
            let kept = &self.server.kept;
            let how = if each { " each" } else { "" };
            let said = format!("w group {}..{}{how}", range.start, range.end);
            let (done, answer) = self.asked("group", said).await;
            let slow = *kept.slow.lock().unwrap();
            if !range.is_empty() && !slow.is_zero() {
                tokio::time::sleep(slow).await;
            }
            let mut group = GroupWritten {
                sent: range.len(),
                ..GroupWritten::default()
            };
            if command.id != CollectionId(Some([kept.collection.load(Ordering::SeqCst); 16])) {
                group.refused = Some(GroupRefusal::Replaced);
                return Ok(group);
            }
            let refuses = kept.refuses.lock().unwrap().clone();
            let mut writes = Vec::new();
            for (at, id) in ids.iter(range).enumerate() {
                let id = number(id);
                let now = kept.documents.lock().unwrap().get(&id).cloned();
                let Some(now) = now.filter(|it| fits(it, command.filter.as_ref())) else {
                    continue;
                };
                if let Some((_, refusal)) = refuses.as_ref().filter(|(it, _)| *it == id) {
                    let refusal = refusal.clone();
                    let at = each.then_some(at);
                    group.refused = Some(GroupRefusal::Document { at, refusal });
                    // What the answer of a whole group says is not true.
                    if !each {
                        (group.matched, group.changed) = (0, 0);
                    }
                    break;
                }
                group.matched += 1;
                let write = match &command.work {
                    BulkWork::Update(change) => {
                        let word = std::str::from_utf8(&change.update.0).unwrap();
                        Write::Put(format!("{id} {word}"))
                    }
                    BulkWork::Delete => Write::Delete(id),
                };
                let same = matches!(&write, Write::Put(new) if *new == now);
                group.changed += u64::from(!same);
                writes.push(write);
            }
            if done {
                for write in writes {
                    self.write(write);
                }
            }
            if let Some(refusal) = answer? {
                group.refused = Some(GroupRefusal::Command(refusal));
                (group.matched, group.changed) = (0, 0);
            }
            Ok(group)
        })
    }

    fn indexes<'a>(
        &'a mut self,
        _: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Vec<DocumentIndex>>> {
        Box::pin(async {
            self.asked("indexes", "w indexes".into()).await.1?;
            Ok(self.server.kept.indexes.all.lock().unwrap().clone())
        })
    }

    fn building<'a>(
        &'a mut self,
        _: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Vec<IndexBuilding>>> {
        Box::pin(async {
            self.asked("building", "w building".into()).await.1?;
            let making = self.server.kept.indexes.making.lock().unwrap();
            Ok(making.iter().cloned().collect())
        })
    }

    fn expired<'a>(
        &'a mut self,
        _: &'a CollectionName,
        _: &'a IndexCommand,
    ) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async {
            self.asked("expired", "w expired".into()).await.1?;
            Ok(self.server.kept.indexes.expired.load(Ordering::SeqCst) as u64)
        })
    }

    fn create_index<'a>(
        &'a mut self,
        _: &'a CollectionName,
        id: CollectionId,
        command: &'a IndexCommand,
    ) -> BoxFuture<'a, Result<IndexMade>> {
        Box::pin(async move {
            let name = &command.name;
            let kept = &self.server.kept;
            let indexes = &kept.indexes;
            let refusal = indexes.refuses.lock().unwrap().clone();
            let said = format!("w create {name}");
            let begins = refusal.is_none() && !indexes.names().contains(name);
            if begins {
                indexes.all.lock().unwrap().push(index(name));
                *indexes.making.lock().unwrap() = Some(IndexBuilding {
                    name: name.clone(),
                    percent: None,
                    running: Duration::ZERO,
                });
            }
            let (done, answer) = self.asked("create", said).await;
            if !done {
                indexes.remove(name);
            }
            answer?;
            if id != CollectionId(Some([kept.collection.load(Ordering::SeqCst); 16])) {
                return Ok(IndexMade::Refused(IndexRefusal::Replaced));
            }
            if let Some(refusal) = refusal {
                return Ok(IndexMade::Refused(refusal));
            }
            if !begins {
                return Ok(IndexMade::Made);
            }
            let takes = *indexes.takes.lock().unwrap();
            let since = tokio::time::Instant::now();
            while indexes.making.lock().unwrap().is_some() {
                tokio::time::sleep(Duration::from_millis(5)).await;
                if !takes.is_zero() && since.elapsed() >= takes {
                    indexes.ready();
                }
            }
            Ok(match indexes.names().contains(name) {
                true => IndexMade::Made,
                false => IndexMade::Refused(IndexRefusal::Stopped),
            })
        })
    }

    fn drop_index<'a>(
        &'a mut self,
        _: &'a CollectionName,
        id: CollectionId,
        index: &'a str,
    ) -> BoxFuture<'a, Result<Result<(), IndexRefusal>>> {
        Box::pin(async move {
            let (done, answer) = self.asked("drop", format!("w drop {index}")).await;
            let kept = &self.server.kept;
            if id != CollectionId(Some([kept.collection.load(Ordering::SeqCst); 16])) {
                return Ok(Err(IndexRefusal::Replaced));
            }
            if let Some(refusal) = kept.indexes.refuses.lock().unwrap().clone() {
                return Ok(Err(refusal));
            }
            let was_there = done && kept.indexes.remove(index);
            answer?;
            Ok(was_there.then_some(()).ok_or(IndexRefusal::NotThere))
        })
    }

    fn commit(&mut self) -> BoxFuture<'_, Result<Written>> {
        Box::pin(async {
            let (done, answer) = self.asked("commit", "w commit".into()).await;
            if done && let Some(together) = self.together.take() {
                self.server.kept.put(together);
            }
            self.committed = done;
            Ok(match answer? {
                Some(refusal) => Written::Refused(refusal),
                None => Written::Saved,
            })
        })
    }

    fn found<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Option<CollectionFound>>> {
        Box::pin(async move {
            self.asked("found", "w found".into()).await.1?;
            Ok(self.server.kept.found(name))
        })
    }

    fn create_collection<'a>(
        &'a mut self,
        name: &'a CollectionName,
    ) -> BoxFuture<'a, Result<Result<(), CollectionRefusal>>> {
        Box::pin(async move {
            let (done, answer) = self.asked("create", format!("w create {name}")).await;
            let collections = &self.server.kept.collections;
            let refusal = collections.refuses.lock().unwrap().clone();
            if done && (refusal.is_none() || collections.late.load(Ordering::SeqCst)) {
                let mut others = collections.others.lock().unwrap();
                others.push(name.collection.clone());
            }
            answer?;
            Ok(refusal.map_or(Ok(()), Err))
        })
    }

    fn drop_collection<'a>(
        &'a mut self,
        name: &'a CollectionName,
        id: CollectionId,
    ) -> BoxFuture<'a, Result<Result<(), CollectionRefusal>>> {
        Box::pin(async move {
            let (done, answer) = self.asked("drop", format!("w drop {name}")).await;
            let kept = &self.server.kept;
            assert_eq!(kept.found(name).map(|found| found.id), Some(id));
            let refusal = kept.collections.refuses.lock().unwrap().clone();
            if done && (refusal.is_none() || kept.collections.late.load(Ordering::SeqCst)) {
                kept.dropped.store(true, Ordering::SeqCst);
            }
            answer?;
            Ok(refusal.map_or(Ok(()), Err))
        })
    }

    fn settle(&mut self) -> BoxFuture<'_, Result<Settled>> {
        Box::pin(async {
            self.asked("settle", "w settle".into()).await.1?;
            Ok(if self.server.kept.alone.load(Ordering::SeqCst) {
                Settled::Read
            } else if self.committed {
                Settled::Committed
            } else {
                Settled::GivenUp
            })
        })
    }

    fn rest(&mut self) -> BoxFuture<'_, ()> {
        self.server.heard.lock().unwrap().push("w rest".into());
        self.together = None;
        Box::pin(async {})
    }
}

pub fn index(name: &str) -> DocumentIndex {
    DocumentIndex {
        name: name.into(),
        keys: Vec::new(),
        unique: false,
        sparse: false,
        hidden: false,
        partial: false,
        expires_after_seconds: None,
        raw: DocumentBytes(Vec::new()),
    }
}

pub fn config() -> ConnectionConfig {
    ConnectionConfig::from_url("mongodb://localhost").unwrap().0
}

pub fn secrets() -> Secrets {
    Secrets::database(Some("secret".into()))
}

pub async fn open_with(server: &Arc<Server>, settings: Settings) -> (Engine, DocumentsHandle) {
    let engine = Engine::new(Vec::new(), settings)
        .with_document_drivers(vec![Box::new(Fake(Arc::clone(server)))]);
    let handle = engine.open_documents(&config(), &secrets()).await.unwrap();
    (engine, handle)
}

pub async fn open(server: &Arc<Server>) -> DocumentsHandle {
    open_with(server, Settings::default()).await.1
}

pub fn orders() -> CollectionName {
    CollectionName::new("shop", "orders")
}

pub fn read(handle: &DocumentsHandle) -> Run {
    handle.read(&orders(), DocumentQuery::default(), Vec::new())
}

pub async fn until(run: &Run, what: impl Fn(&RunStatus) -> bool) -> RunStatus {
    let mut status = run.status();
    let found = status.wait_for(|status| what(status));
    let found = tokio::time::timeout(Duration::from_secs(10), found).await;
    found.expect("the run got there in time").unwrap().clone()
}

pub async fn loaded(run: &Run, rows: usize) -> RunStatus {
    until(run, |status| {
        status.loaded >= rows || status.state.is_final()
    })
    .await
}
