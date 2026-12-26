use std::collections::{BTreeMap, HashMap, VecDeque};
use std::mem::size_of;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};

use qd_core::{
    Column, DocumentBatch, DocumentBytes, DocumentChange, DocumentColumn, DocumentIndex,
    DocumentNodes, DocumentStep, DocumentValue, EditedText, IdFilter, JsonForm, NewDocument,
    NoDocumentEdit, NoIds, OtherValue, Row, Value,
};
use qd_driver::DocumentDriver;

use crate::run::MemoryCap;

/// The rows of one run that are loaded so far. The actor appends; the UI reads any range
/// without waiting for the actor, which may be busy with the server.
///
/// Rows of a statement are kept as cells. Documents are kept as the server sent them, in less than
/// half the memory, and their cells are read out when asked for.
pub struct ResultBuffer {
    columns: OnceLock<Vec<Column>>,
    held: Held,
    /// Shown until the first rows of this buffer take its place. Both count, but what it holds is
    /// about to go and does not stop this one at a cap.
    replaces: Weak<ResultBuffer>,
}

enum Held {
    Rows(Kept<Arc<[Row]>>),
    Documents(Documents),
}

/// One way to look at documents: the cells of some columns. Views with other columns share what is
/// kept.
struct Documents {
    kept: Arc<Kept<Arc<DocumentBatch>>>,
    driver: Arc<dyn DocumentDriver>,
    columns: OnceLock<Vec<DocumentColumn>>,
    recent: Mutex<Recent>,
    /// The id given to a document made here and not saved.
    made: Option<DocumentValue>,
}

/// What the buffers of one result have loaded, counted against the caps until it is dropped.
struct Kept<C> {
    chunks: RwLock<Chunks<C>>,
    budget: Arc<Budget>,
    /// Counts the times that rows already there were replaced.
    replaced: AtomicU64,
}

struct Chunks<C> {
    list: Vec<C>,
    /// Running row count at the end of each chunk.
    ends: Vec<usize>,
    bytes: usize,
}

impl<C> Default for Chunks<C> {
    fn default() -> Self {
        Self {
            list: Vec::new(),
            ends: Vec::new(),
            bytes: 0,
        }
    }
}

impl<C: Clone> Kept<C> {
    fn new(budget: Arc<Budget>) -> Self {
        Self {
            chunks: RwLock::default(),
            budget,
            replaced: AtomicU64::new(0),
        }
    }

    fn len(&self) -> usize {
        self.chunks
            .read()
            .unwrap()
            .ends
            .last()
            .copied()
            .unwrap_or(0)
    }

    fn push(&self, chunk: C, rows: usize, bytes: usize, leaving: Leaving) -> Option<MemoryCap> {
        let mut chunks = self.chunks.write().unwrap();
        let end = chunks.ends.last().copied().unwrap_or(0) + rows;
        chunks.list.push(chunk);
        chunks.ends.push(end);
        chunks.bytes += bytes;
        self.budget.charge(bytes, leaving)
    }

    /// The chunks that hold `range`, clipped to what is loaded, each with its part of it.
    fn parts(&self, range: Range<usize>) -> Vec<(C, Range<usize>)> {
        let chunks = self.chunks.read().unwrap();
        let end = range.end.min(chunks.ends.last().copied().unwrap_or(0));
        let mut parts = Vec::new();
        let mut at = range.start;
        let mut index = chunks.ends.partition_point(|&chunk_end| chunk_end <= at);
        while at < end {
            let chunk_start = index.checked_sub(1).map_or(0, |i| chunks.ends[i]);
            let chunk_end = chunks.ends[index];
            let stop = end.min(chunk_end);
            parts.push((
                chunks.list[index].clone(),
                at - chunk_start..stop - chunk_start,
            ));
            at = stop;
            index += 1;
        }
        parts
    }
}

impl Kept<Arc<DocumentBatch>> {
    fn replace(&self, new: &BTreeMap<usize, DocumentBytes>) {
        let mut chunks = self.chunks.write().unwrap();
        let Chunks { list, ends, bytes } = &mut *chunks;
        let mut start = 0;
        for (batch, &mut end) in list.iter_mut().zip(ends) {
            let here: Vec<(usize, &[u8])> = new
                .range(start..end)
                .map(|(row, document)| (row - start, document.0.as_slice()))
                .collect();
            start = end;
            if here.is_empty() {
                continue;
            }
            let changed = Arc::new(batch.with(&here));
            let (before, after) = (batch.heap_bytes(), changed.heap_bytes());
            *bytes = *bytes - before + after;
            // The save is done: a cap has nothing to stop here.
            let _ = self.budget.charge(after, Leaving::default());
            self.budget.release(before);
            *batch = changed;
        }
        // Before the lock goes: who reads this number finds rows at least as new.
        self.replaced.fetch_add(1, Ordering::SeqCst);
    }
}

impl<C> Drop for Kept<C> {
    fn drop(&mut self) {
        let bytes = self.chunks.get_mut().map_or(0, |chunks| chunks.bytes);
        self.budget.release(bytes);
    }
}

impl ResultBuffer {
    pub(crate) fn new(budget: Arc<Budget>) -> Self {
        Self {
            columns: OnceLock::new(),
            held: Held::Rows(Kept::new(budget)),
            replaces: Weak::new(),
        }
    }

    pub(crate) fn of_documents(budget: Arc<Budget>, driver: Arc<dyn DocumentDriver>) -> Self {
        Self {
            columns: OnceLock::new(),
            held: Held::Documents(Documents {
                kept: Arc::new(Kept::new(budget)),
                driver,
                columns: OnceLock::new(),
                recent: Mutex::default(),
                made: None,
            }),
            replaces: Weak::new(),
        }
    }

    pub(crate) fn instead_of(self, shown: Option<&Arc<Self>>) -> Self {
        Self {
            replaces: shown.map_or_else(Weak::new, Arc::downgrade),
            ..self
        }
    }

    fn budget(&self) -> &Arc<Budget> {
        match &self.held {
            Held::Rows(kept) => &kept.budget,
            Held::Documents(documents) => &documents.kept.budget,
        }
    }

    fn leaving(&self) -> Leaving {
        let Some(shown) = self.replaces.upgrade() else {
            return Leaving::default();
        };
        let bytes = shown.estimated_bytes();
        // One read on a connection closed since counts toward the engine's cap alone.
        let here = Arc::ptr_eq(shown.budget(), self.budget());
        Leaving {
            session: if here { bytes } else { 0 },
            engine: bytes,
        }
    }

    /// Rows that come from elsewhere than a run, such as a table's metadata shown in a grid.
    /// They count against no session or engine cap.
    pub fn filled(columns: Vec<Column>, rows: Vec<Row>) -> Self {
        let buffer = Self::new(Arc::new(Budget::engine(usize::MAX)));
        buffer.set_columns(columns);
        if !rows.is_empty() {
            buffer.push(rows);
        }
        buffer
    }

    /// Empty until the server has described the result.
    pub fn columns(&self) -> &[Column] {
        self.columns.get().map_or(&[], Vec::as_slice)
    }

    pub fn len(&self) -> usize {
        match &self.held {
            Held::Rows(kept) => kept.len(),
            Held::Documents(documents) => documents.kept.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// What these rows count against the memory caps of the session and of the engine. Documents
    /// count once, however many buffers show them.
    pub fn estimated_bytes(&self) -> usize {
        match &self.held {
            Held::Rows(kept) => kept.chunks.read().unwrap().bytes,
            Held::Documents(documents) => documents.kept.chunks.read().unwrap().bytes,
        }
    }

    /// The loaded rows in `range`, clipped to what is loaded. Shares the chunks and copies no row,
    /// except for documents: their cells are read here, so a caller goes through many of them some
    /// thousands at a time.
    pub fn rows(&self, range: Range<usize>) -> RowsView {
        let parts = match &self.held {
            Held::Rows(kept) => kept
                .parts(range)
                .into_iter()
                .map(|(rows, range)| Part {
                    rows,
                    range,
                    missing: None,
                })
                .collect(),
            Held::Documents(documents) => documents.rows(range),
        };
        RowsView {
            len: parts.iter().map(|part| part.range.len()).sum(),
            parts,
        }
    }

    pub(crate) fn set_columns(&self, columns: Vec<Column>) {
        let _ = self.columns.set(columns);
    }

    /// The cap these rows reached, if any; they are kept either way.
    pub(crate) fn push(&self, rows: Vec<Row>) -> Option<MemoryCap> {
        let Held::Rows(kept) = &self.held else {
            unreachable!("rows for a buffer of documents");
        };
        let (count, bytes) = (rows.len(), rows.iter().map(row_bytes).sum());
        kept.push(rows.into(), count, bytes, self.leaving())
    }
}

/// For the buffers of a document database; those of statements have none of it.
impl ResultBuffer {
    /// What the columns are of, in the order of [`columns`](Self::columns).
    pub fn document_columns(&self) -> &[DocumentColumn] {
        let columns = self.documents().and_then(|it| it.columns.get());
        columns.map_or(&[], Vec::as_slice)
    }

    /// The same documents with other columns, without asking the server. What a run loads later is
    /// in both.
    pub fn with_columns(&self, columns: Vec<DocumentColumn>) -> Option<Self> {
        let documents = self.documents()?;
        let view = Self {
            columns: OnceLock::new(),
            held: Held::Documents(Documents {
                kept: Arc::clone(&documents.kept),
                driver: Arc::clone(&documents.driver),
                columns: OnceLock::new(),
                recent: Mutex::default(),
                made: documents.made.clone(),
            }),
            replaces: Weak::new(),
        };
        view.set_document_columns(columns);
        Some(view)
    }

    /// A column for the key at `path`, also one inside an object, from every document loaded.
    pub fn column_at(&self, path: &[String], indexes: &[DocumentIndex]) -> Option<DocumentColumn> {
        let documents = self.documents()?;
        let loaded = documents.kept.chunks.read().unwrap().list.clone();
        Some(documents.driver.column(&loaded, path, indexes))
    }

    /// The keys a filter of these documents can name: see [`DocumentDriver::keys`].
    pub fn document_keys(&self, indexes: &[DocumentIndex]) -> Vec<DocumentColumn> {
        self.documents().map_or_else(Vec::new, |documents| {
            let loaded = documents.kept.chunks.read().unwrap().list.clone();
            documents.driver.keys(&loaded, indexes)
        })
    }

    pub fn document(&self, row: usize) -> Option<DocumentBytes> {
        self.with_document(row, |_, document| DocumentBytes(document.to_vec()))
    }

    /// The document of `row` as a file has it.
    pub fn json(&self, row: usize, form: JsonForm) -> Option<String> {
        self.with_document(row, |driver, document| {
            let mut out = String::new();
            driver.extended_json(document, form, &mut out);
            out
        })
    }

    /// What the object or array at `at` in the document of `row` holds: see
    /// [`DocumentDriver::nodes`].
    pub fn nodes(&self, row: usize, at: &[usize], range: Range<usize>) -> Option<DocumentNodes> {
        self.with_document(row, |driver, document| driver.nodes(document, at, range))
    }

    /// The whole value of the key or item at `at` in the document of `row`.
    pub fn node(&self, row: usize, at: &[usize]) -> Option<Value> {
        self.with_document(row, |driver, document| driver.node(document, at))?
    }

    /// The cells of `row` as a user types them in a filter; `None` for a missing key.
    pub fn typed_row(&self, row: usize) -> Option<Vec<Option<String>>> {
        self.with_document(row, |driver, document| {
            driver.typed_row(document, self.document_columns())
        })
    }

    /// The whole document of `row` in the same notation.
    pub fn typed_document(&self, row: usize) -> Option<String> {
        // The keys without a column of their own, when no key has one.
        let every_key = DocumentColumn {
            path: None,
            type_name: String::new(),
            indexed: false,
        };
        self.with_document(row, |driver, document| {
            driver.typed_row(document, &[every_key]).pop()
        })??
    }

    /// The same value as [`node`](Self::node), in the same notation.
    pub fn typed_node(&self, row: usize, at: &[usize]) -> Option<String> {
        self.with_document(row, |driver, document| driver.typed_node(document, at))?
    }

    /// See [`DocumentDriver::id_filter`].
    pub fn id_filter(&self, row: usize, path: &[String]) -> Option<Result<IdFilter, NoIds>> {
        self.with_document(row, |driver, document| driver.id_filter(document, path))
    }

    /// See [`DocumentDriver::steps`].
    pub fn steps(&self, row: usize, at: &[usize]) -> Option<Vec<DocumentStep>> {
        self.with_document(row, |driver, document| driver.steps(document, at))?
    }

    /// See [`DocumentDriver::may_edit`].
    pub fn may_edit(&self, row: usize, at: &[DocumentStep]) -> Option<Result<(), NoDocumentEdit>> {
        let new = self.documents()?.made.is_some();
        self.with_document(row, |driver, document| driver.may_edit(document, at, new))
    }

    /// See [`DocumentDriver::edited_text`].
    pub fn edited_text(&self, row: usize, at: &[DocumentStep]) -> Option<EditedText> {
        self.with_document(row, |driver, document| driver.edited_text(document, at))?
    }

    /// See [`DocumentDriver::usual_kind`], of the documents loaded.
    pub fn usual_kind(&self, path: &[String]) -> Option<&'static str> {
        let documents = self.documents()?;
        let loaded = documents.kept.chunks.read().unwrap().list.clone();
        documents.driver.usual_kind(&loaded, path)
    }

    /// The document of `row` as `changes` leave it, alone in a buffer with the same columns. It
    /// counts against no cap: a user edits few documents.
    pub fn edited(
        &self,
        row: usize,
        changes: &[DocumentChange],
    ) -> Option<Result<Self, NoDocumentEdit>> {
        let made = self.documents()?.made.clone();
        let edited =
            self.with_document(row, |driver, document| driver.edited(document, changes))?;
        edited
            .map(|document| self.with_only(document, made))
            .transpose()
    }

    /// `document` alone in a buffer with the same columns, as [`edited`](Self::edited) has it.
    pub fn alone(&self, document: DocumentBytes) -> Option<Self> {
        self.with_only(document, None)
    }

    fn with_only(
        &self,
        DocumentBytes(document): DocumentBytes,
        made: Option<DocumentValue>,
    ) -> Option<Self> {
        let budget = Arc::new(Budget::engine(usize::MAX));
        let documents = Documents {
            kept: Arc::new(Kept::new(budget)),
            driver: Arc::clone(&self.documents()?.driver),
            columns: OnceLock::new(),
            recent: Mutex::default(),
            made,
        };
        let alone = Self {
            columns: OnceLock::new(),
            held: Held::Documents(documents),
            replaces: Weak::new(),
        };
        let whole = std::iter::once(0..document.len() as u32).collect();
        alone.push_documents(DocumentBatch::new(document, whole)?);
        alone.set_document_columns(self.document_columns().to_vec());
        Some(alone)
    }

    /// A document to add, alone in a buffer with the same columns: a copy of `from`, or an empty
    /// one. It has an id made here until another is typed.
    pub fn new_document(
        &self,
        from: Option<DocumentBytes>,
    ) -> Option<Result<Self, NoDocumentEdit>> {
        let driver = &self.documents()?.driver;
        let id = driver.new_id();
        let new = NewDocument {
            id: id.clone(),
            from,
            changes: Vec::new(),
        };
        driver
            .insert("", &new)
            .map(|made| self.with_only(made.document, Some(id)))
            .transpose()
    }

    /// The document of [`new_document`](Self::new_document) with `changes`, for the save; `None`
    /// for one the server has.
    pub fn to_insert(&self, changes: Vec<DocumentChange>) -> Option<NewDocument> {
        Some(NewDocument {
            id: self.documents()?.made.clone()?,
            from: self.document(0),
            changes,
        })
    }

    /// The value at `at` of a document to add is the id made here: nobody typed one.
    pub fn is_made_id(&self, at: &[DocumentStep]) -> bool {
        let Some(documents) = self.documents().filter(|it| it.made.is_some()) else {
            return false;
        };
        let key = documents.driver.id_key();
        matches!(at, [DocumentStep::Key(step)] if step == key)
            && self.with_document(0, |driver, document| driver.id(document))
                == Some(documents.made.clone())
    }

    /// See [`DocumentDriver::with_change`].
    pub fn with_change(
        &self,
        row: usize,
        changes: &[DocumentChange],
        change: DocumentChange,
    ) -> Option<Result<Vec<DocumentChange>, NoDocumentEdit>> {
        // Without an id the document would get the one made here all the same.
        if change.to.is_none() && self.is_made_id(&change.at) {
            return self.without_change(row, changes, &change.at);
        }
        self.with_document(row, |driver, document| {
            driver.with_change(document, changes, change)
        })
    }

    /// See [`DocumentDriver::without_change`].
    pub fn without_change(
        &self,
        row: usize,
        changes: &[DocumentChange],
        at: &[DocumentStep],
    ) -> Option<Result<Vec<DocumentChange>, NoDocumentEdit>> {
        self.with_document(row, |driver, document| {
            driver.without_change(document, changes, at)
        })
    }

    /// Puts `new` in the place of the documents loaded at these rows, in every buffer that shows
    /// them.
    pub fn replace_documents(&self, new: impl IntoIterator<Item = (usize, DocumentBytes)>) {
        if let Some(documents) = self.documents() {
            documents.kept.replace(&new.into_iter().collect());
        }
    }

    pub(crate) fn set_document_columns(&self, columns: Vec<DocumentColumn>) {
        if let Some(documents) = self.documents() {
            self.set_columns(shown_columns(&columns));
            let _ = documents.columns.set(columns);
        }
    }

    pub(crate) fn push_documents(&self, batch: DocumentBatch) -> Option<MemoryCap> {
        let Held::Documents(documents) = &self.held else {
            unreachable!("documents for a buffer of rows");
        };
        let (count, bytes) = (batch.len(), size_of::<DocumentBatch>() + batch.heap_bytes());
        let kept = &documents.kept;
        kept.push(Arc::new(batch), count, bytes, self.leaving())
    }

    fn documents(&self) -> Option<&Documents> {
        match &self.held {
            Held::Documents(documents) => Some(documents),
            Held::Rows(_) => None,
        }
    }

    pub(crate) fn document_driver(&self) -> Option<&dyn DocumentDriver> {
        self.documents().map(|documents| &*documents.driver)
    }

    pub(crate) fn with_document<T>(
        &self,
        row: usize,
        with: impl FnOnce(&dyn DocumentDriver, &[u8]) -> T,
    ) -> Option<T> {
        let documents = self.documents()?;
        let (batch, at) = documents.kept.parts(row..row + 1).pop()?;
        batch
            .get(at.start)
            .map(|document| with(&*documents.driver, document))
    }
}

pub(crate) fn shown_columns(columns: &[DocumentColumn]) -> Vec<Column> {
    let shown = |column: &DocumentColumn| Column {
        name: column.name(),
        type_name: column.type_name.clone(),
        nullable: None,
        origin: None,
    };
    columns.iter().map(shown).collect()
}

impl Documents {
    fn rows(&self, range: Range<usize>) -> Vec<Part> {
        let columns = self.columns.get().map_or(&[][..], Vec::as_slice);
        let mut parts = Vec::new();
        if range.len() > MOST_RECENT {
            for (batch, range) in self.kept.parts(range) {
                let documents = range.filter_map(|at| batch.get(at));
                parts.push(self.read(documents, columns));
            }
            return parts;
        }
        let mut row = range.start;
        let replaced = self.kept.replaced.load(Ordering::SeqCst);
        for (batch, range) in self.kept.parts(range) {
            for at in range {
                let known = self.recent.lock().unwrap().get(replaced, row);
                parts.push(known.unwrap_or_else(|| {
                    let part = self.read(batch.get(at).into_iter(), columns);
                    let mut recent = self.recent.lock().unwrap();
                    recent.keep(replaced, row, part.clone());
                    part
                }));
                row += 1;
            }
        }
        parts
    }

    fn read<'a>(
        &self,
        documents: impl Iterator<Item = &'a [u8]>,
        columns: &[DocumentColumn],
    ) -> Part {
        let mut missing = Missing::new(columns.len());
        let rows: Arc<[Row]> = documents
            .map(|document| {
                let cells = self.driver.row(document, columns);
                missing.note(&cells);
                cells
                    .into_iter()
                    .map(|cell| cell.unwrap_or(Value::Null))
                    .collect()
            })
            .collect();
        Part {
            range: 0..rows.len(),
            rows,
            missing: Some(Arc::new(missing)),
        }
    }
}

/// The most rows whose cells are remembered. A range over it is a walk through the result, which
/// would only push out the rows on screen.
const MOST_RECENT: usize = 1_000;
/// And the most memory for them, for the documents of many MB a server allows.
const RECENT_BYTES: usize = 64 << 20;

/// The cells of the rows read last: the grid asks for a row again for each of its cells and at every
/// frame.
#[derive(Default)]
struct Recent {
    /// What [`Kept::replaced`] was for them.
    replaced: u64,
    rows: HashMap<usize, Part>,
    /// Oldest first, each with its size.
    order: VecDeque<(usize, usize)>,
    bytes: usize,
}

impl Recent {
    fn get(&mut self, replaced: u64, row: usize) -> Option<Part> {
        if replaced > self.replaced {
            *self = Self {
                replaced,
                ..Self::default()
            };
        }
        self.rows.get(&row).cloned()
    }

    fn keep(&mut self, replaced: u64, row: usize, part: Part) {
        if replaced < self.replaced {
            return;
        }
        let bytes = part.rows.iter().map(row_bytes).sum();
        if self.rows.insert(row, part).is_some() {
            return;
        }
        self.order.push_back((row, bytes));
        self.bytes += bytes;
        while self.order.len() > MOST_RECENT || (self.bytes > RECENT_BYTES && self.order.len() > 1)
        {
            if let Some((row, bytes)) = self.order.pop_front() {
                self.rows.remove(&row);
                self.bytes -= bytes;
            }
        }
    }
}

/// Which cells are of a key the document does not have, one bit each.
struct Missing {
    columns: usize,
    cells: usize,
    bits: Vec<u64>,
}

impl Missing {
    fn new(columns: usize) -> Self {
        Self {
            columns,
            cells: 0,
            bits: Vec::new(),
        }
    }

    fn note(&mut self, cells: &[Option<Value>]) {
        for cell in cells {
            let (word, bit) = (self.cells / 64, self.cells % 64);
            if bit == 0 {
                self.bits.push(0);
            }
            self.bits[word] |= u64::from(cell.is_none()) << bit;
            self.cells += 1;
        }
    }

    fn has(&self, row: usize, column: usize) -> bool {
        let at = row * self.columns + column;
        column < self.columns
            && self
                .bits
                .get(at / 64)
                .is_some_and(|word| word >> (at % 64) & 1 == 1)
    }
}

#[derive(Clone)]
struct Part {
    rows: Arc<[Row]>,
    range: Range<usize>,
    missing: Option<Arc<Missing>>,
}

/// Rows borrowed from a [`ResultBuffer`]; stays valid however the buffer grows.
pub struct RowsView {
    parts: Vec<Part>,
    len: usize,
}

impl RowsView {
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, index: usize) -> Option<&Row> {
        let (part, row) = self.part(index)?;
        part.rows.get(row)
    }

    /// Whether the document of row `index` has no key for `column`. Its cell reads as `NULL`, which
    /// a key that is there may hold too.
    pub fn is_missing(&self, index: usize, column: usize) -> bool {
        self.part(index)
            .and_then(|(part, row)| Some((part.missing.as_ref()?, row)))
            .is_some_and(|(missing, row)| missing.has(row, column))
    }

    pub fn iter(&self) -> impl Iterator<Item = &Row> {
        self.chunks().flatten()
    }

    /// The rows in the slices the buffer holds them in, without copying.
    pub(crate) fn chunks(&self) -> impl Iterator<Item = &[Row]> {
        self.parts.iter().map(|part| &part.rows[part.range.clone()])
    }

    fn part(&self, index: usize) -> Option<(&Part, usize)> {
        let mut index = index;
        for part in &self.parts {
            if index < part.range.len() {
                return Some((part, part.range.start + index));
            }
            index -= part.range.len();
        }
        None
    }
}

/// A memory cap: the engine's, shared by every session, or a session's, shared by its buffers and
/// counted toward the engine's too.
pub(crate) struct Budget {
    used: AtomicUsize,
    cap: usize,
    engine: Option<Arc<Budget>>,
}

/// What a buffer holds of a session's cap and of the engine's until its rows are replaced.
#[derive(Clone, Copy, Default)]
struct Leaving {
    session: usize,
    engine: usize,
}

impl Budget {
    pub(crate) fn engine(cap: usize) -> Self {
        Self {
            used: AtomicUsize::new(0),
            cap,
            engine: None,
        }
    }

    pub(crate) fn session(cap: usize, engine: Arc<Budget>) -> Self {
        Self {
            used: AtomicUsize::new(0),
            cap,
            engine: Some(engine),
        }
    }

    pub(crate) fn used(&self) -> usize {
        self.used.load(Ordering::SeqCst)
    }

    /// Called on a session's budget. The session's cap wins when both are reached at once: it
    /// points at the result that grew.
    fn charge(&self, bytes: usize, leaving: Leaving) -> Option<MemoryCap> {
        let session = self.add(bytes, leaving.session);
        let engine = self
            .engine
            .as_ref()
            .is_some_and(|engine| engine.add(bytes, leaving.engine));
        if session {
            Some(MemoryCap::Session)
        } else if engine {
            Some(MemoryCap::App)
        } else {
            None
        }
    }

    /// Whether the cap is reached with what stays.
    fn add(&self, bytes: usize, leaving: usize) -> bool {
        let used = self.used.fetch_add(bytes, Ordering::SeqCst) + bytes;
        used.saturating_sub(leaving) >= self.cap
    }

    fn release(&self, bytes: usize) {
        self.used.fetch_sub(bytes, Ordering::SeqCst);
        if let Some(engine) = &self.engine {
            engine.used.fetch_sub(bytes, Ordering::SeqCst);
        }
    }
}

/// Matches the bytes allocated for a row held in a chunk.
pub(crate) fn row_bytes(row: &Row) -> usize {
    size_of::<Row>()
        + row.capacity() * size_of::<Value>()
        + row.iter().map(heap_bytes).sum::<usize>()
}

fn heap_bytes(value: &Value) -> usize {
    match value {
        Value::Decimal(text)
        | Value::Text(text)
        | Value::Date(text)
        | Value::Time(text)
        | Value::Timestamp(text)
        | Value::TimestampTz(text)
        | Value::Uuid(text)
        | Value::Json(text) => text.capacity(),
        Value::Bytes(bytes) => bytes.capacity(),
        Value::Array(items) => {
            items.capacity() * size_of::<Value>() + items.iter().map(heap_bytes).sum::<usize>()
        }
        Value::Other(other) => {
            size_of::<OtherValue>() + other.type_name.capacity() + other.text.capacity()
        }
        Value::Null
        | Value::Bool(_)
        | Value::Int(_)
        | Value::UInt(_)
        | Value::Float32(_)
        | Value::Float64(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int_rows(range: Range<i64>) -> Vec<Row> {
        range.map(|n| vec![Value::Int(n)]).collect()
    }

    fn numbers(view: &RowsView) -> Vec<i64> {
        view.iter()
            .map(|row| match row[0] {
                Value::Int(n) => n,
                _ => unreachable!(),
            })
            .collect()
    }

    fn unlimited() -> Arc<Budget> {
        Arc::new(Budget::session(
            usize::MAX,
            Arc::new(Budget::engine(usize::MAX)),
        ))
    }

    #[test]
    fn ranges_cross_chunks_and_clip_to_loaded() {
        let buffer = ResultBuffer::new(unlimited());
        buffer.push(int_rows(0..3));
        buffer.push(int_rows(3..5));
        buffer.push(int_rows(5..9));
        assert_eq!(buffer.len(), 9);
        assert_eq!(numbers(&buffer.rows(2..6)), [2, 3, 4, 5]);
        assert_eq!(numbers(&buffer.rows(5..100)), [5, 6, 7, 8]);
        assert_eq!(buffer.rows(3..5).get(1), Some(&vec![Value::Int(4)]));
        assert!(buffer.rows(9..20).is_empty());
    }

    #[test]
    fn a_filled_buffer_holds_its_columns_and_rows() {
        let column = Column {
            name: "n".to_owned(),
            type_name: String::new(),
            nullable: None,
            origin: None,
        };
        let buffer = ResultBuffer::filled(vec![column.clone()], int_rows(0..3));
        assert_eq!(buffer.columns(), std::slice::from_ref(&column));
        assert_eq!(numbers(&buffer.rows(0..10)), [0, 1, 2]);
        let empty = ResultBuffer::filled(vec![column], Vec::new());
        assert_eq!(empty.len(), 0);
        assert!(empty.rows(0..10).is_empty());
    }

    #[test]
    fn view_outlives_later_pushes() {
        let buffer = ResultBuffer::new(unlimited());
        buffer.push(int_rows(0..2));
        let view = buffer.rows(0..10);
        buffer.push(int_rows(2..4));
        assert_eq!(numbers(&view), [0, 1]);
    }

    #[test]
    fn estimate_counts_cells_and_their_heap() {
        let row = vec![
            Value::Int(1),
            Value::Text(String::from("abcd")),
            Value::Array(vec![Value::Text(String::from("xy"))]),
        ];
        let cells = 3 * size_of::<Value>();
        let array = size_of::<Value>() + 2;
        assert_eq!(row_bytes(&row), size_of::<Row>() + cells + 4 + array);
    }

    #[test]
    fn dropping_a_buffer_returns_its_share_to_both_caps() {
        let row = row_bytes(&vec![Value::Int(0)]);
        let engine = Arc::new(Budget::engine(usize::MAX));
        let session = Arc::new(Budget::session(usize::MAX, Arc::clone(&engine)));
        let other = Arc::new(Budget::session(usize::MAX, Arc::clone(&engine)));
        let first = ResultBuffer::new(Arc::clone(&session));
        let second = ResultBuffer::new(Arc::clone(&session));
        let third = ResultBuffer::new(Arc::clone(&other));
        first.push(int_rows(0..10));
        second.push(int_rows(0..5));
        third.push(int_rows(0..2));
        assert_eq!(session.used(), 15 * row);
        assert_eq!(engine.used(), 17 * row);
        drop(first);
        assert_eq!(session.used(), second.estimated_bytes());
        assert_eq!(engine.used(), 7 * row);
    }

    #[test]
    fn a_push_names_the_cap_it_reached() {
        let row = row_bytes(&vec![Value::Int(0)]);
        let engine = Arc::new(Budget::engine(10 * row));
        let small = ResultBuffer::new(Arc::new(Budget::session(4 * row, Arc::clone(&engine))));
        let large = ResultBuffer::new(Arc::new(Budget::session(100 * row, Arc::clone(&engine))));
        assert_eq!(small.push(int_rows(0..3)), None);
        assert_eq!(small.push(int_rows(0..1)), Some(MemoryCap::Session));
        assert_eq!(large.push(int_rows(0..5)), None);
        assert_eq!(large.push(int_rows(0..1)), Some(MemoryCap::App));
        drop(small);
        assert_eq!(large.push(int_rows(0..1)), None);
    }

    #[test]
    fn what_a_buffer_replaces_does_not_stop_it() {
        let row = row_bytes(&vec![Value::Int(0)]);
        let engine = Arc::new(Budget::engine(6 * row));
        let session = Arc::new(Budget::session(4 * row, Arc::clone(&engine)));
        let shown = Arc::new(ResultBuffer::new(Arc::clone(&session)));
        assert_eq!(shown.push(int_rows(0..4)), Some(MemoryCap::Session));

        let next = ResultBuffer::new(Arc::clone(&session)).instead_of(Some(&shown));
        assert_eq!(next.push(int_rows(0..3)), None);
        assert_eq!(session.used(), 7 * row, "both are held for now");
        // Its own rows still count, before and after the other ones go.
        assert_eq!(next.push(int_rows(0..1)), Some(MemoryCap::Session));
        drop(next);
        let next = ResultBuffer::new(Arc::clone(&session)).instead_of(Some(&shown));
        next.push(int_rows(0..2));
        drop(shown);
        assert_eq!(next.push(int_rows(0..1)), None);
        assert_eq!(next.push(int_rows(0..1)), Some(MemoryCap::Session));
        drop(next);

        // Shown by a connection that closed since, and beside another session.
        let before = Arc::new(Budget::session(4 * row, Arc::clone(&engine)));
        let shown = Arc::new(ResultBuffer::new(before));
        shown.push(int_rows(0..3));
        let next = ResultBuffer::new(Arc::clone(&session)).instead_of(Some(&shown));
        assert_eq!(
            next.push(int_rows(0..3)),
            None,
            "six in all, three of them leave"
        );
        assert_eq!(next.push(int_rows(0..1)), Some(MemoryCap::Session));
        drop(next);
        let beside = ResultBuffer::new(Arc::new(Budget::session(9 * row, Arc::clone(&engine))));
        assert_eq!(beside.push(int_rows(0..3)), Some(MemoryCap::App));
    }
}
