//! A document database made here, for what the engine does between its requests.

use std::collections::{BTreeMap, VecDeque};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qd_core::{
    ChangedKey, CollectionName, CollectionSizes, ConditionProblem, ConnectionConfig, Database,
    DbError, DocumentBatch, DocumentBytes, DocumentChange, DocumentCollection, DocumentColumn,
    DocumentComparison, DocumentIndex, DocumentInsert, DocumentNodes, DocumentOrder, DocumentPlan,
    DocumentQuery, DocumentRead, DocumentStep, DocumentUpdate, DocumentValue, EditedText, Error,
    FileTools, FilterKind, IdFilter, JsonForm, LaidOut, MistakenKey, NamesAt, NewDocument,
    NoDocumentEdit, NoIds, PipelineText, RefusedWrites, Result, SeenKey, SeenKeys, ServerInfo,
    TextEdit, TextProblem, TypedKind, Value, ValueProblem, WriteRefusal, Written,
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

    fn sizes<'a>(&'a mut self, _: &'a CollectionName) -> BoxFuture<'a, Result<CollectionSizes>> {
        Box::pin(async {
            self.server.asked("sizes").await?;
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
    /// The transaction whose commit got no answer had been through.
    committed: AtomicBool,
}

pub enum Trouble {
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

    pub fn has(&self) -> Vec<String> {
        self.documents.lock().unwrap().values().cloned().collect()
    }

    pub fn expect(&self, trouble: impl IntoIterator<Item = (&'static str, Trouble)>) {
        self.trouble.lock().unwrap().extend(trouble);
    }

    /// A filter is the word a document has.
    fn with(&self, ids: &[DocumentValue], filter: Option<&DocumentBytes>) -> Vec<DocumentBatch> {
        let documents = self.documents.lock().unwrap();
        let (mut bytes, mut at) = (Vec::new(), Vec::new());
        for id in ids {
            let fits = |it: &&String| {
                filter
                    .is_none_or(|filter| word(it.as_bytes()).map(str::as_bytes) == Some(&filter.0))
            };
            if let Some(document) = documents.get(&number(&id.0.0)).filter(fits) {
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

struct Writer {
    server: Arc<Server>,
    /// What the open transaction would save.
    together: Option<Vec<Write>>,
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
            None => (true, Ok(None)),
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

    fn commit(&mut self) -> BoxFuture<'_, Result<Written>> {
        Box::pin(async {
            let (done, answer) = self.asked("commit", "w commit".into()).await;
            if done && let Some(together) = self.together.take() {
                self.server.kept.put(together);
            }
            self.server.kept.committed.store(done, Ordering::SeqCst);
            Ok(match answer? {
                Some(refusal) => Written::Refused(refusal),
                None => Written::Saved,
            })
        })
    }

    fn settle(&mut self) -> BoxFuture<'_, Result<Settled>> {
        Box::pin(async {
            self.asked("settle", "w settle".into()).await.1?;
            Ok(if self.server.kept.alone.load(Ordering::SeqCst) {
                Settled::Read
            } else if self.server.kept.committed.load(Ordering::SeqCst) {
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
