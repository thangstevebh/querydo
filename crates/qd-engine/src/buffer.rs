use std::mem::size_of;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use qd_core::{Column, OtherValue, Row, Value};

use crate::run::MemoryCap;

/// The rows of one run that are loaded so far. The actor appends; the UI reads any range
/// without waiting for the actor, which may be busy with the server.
pub struct ResultBuffer {
    columns: OnceLock<Vec<Column>>,
    chunks: RwLock<Chunks>,
    budget: Arc<Budget>,
}

#[derive(Default)]
struct Chunks {
    list: Vec<Arc<[Row]>>,
    /// Running row count at the end of each chunk.
    ends: Vec<usize>,
    bytes: usize,
}

impl ResultBuffer {
    pub(crate) fn new(budget: Arc<Budget>) -> Self {
        Self {
            columns: OnceLock::new(),
            chunks: RwLock::default(),
            budget,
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
        self.chunks
            .read()
            .unwrap()
            .ends
            .last()
            .copied()
            .unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// What these rows count against the memory caps of the session and of the engine.
    pub fn estimated_bytes(&self) -> usize {
        self.chunks.read().unwrap().bytes
    }

    /// The loaded rows in `range`, clipped to what is loaded. Shares the chunks, copies no row.
    pub fn rows(&self, range: Range<usize>) -> RowsView {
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
                Arc::clone(&chunks.list[index]),
                at - chunk_start..stop - chunk_start,
            ));
            at = stop;
            index += 1;
        }
        RowsView {
            parts,
            len: end.saturating_sub(range.start),
        }
    }

    pub(crate) fn set_columns(&self, columns: Vec<Column>) {
        let _ = self.columns.set(columns);
    }

    /// The cap these rows reached, if any; they are kept either way.
    pub(crate) fn push(&self, rows: Vec<Row>) -> Option<MemoryCap> {
        let bytes: usize = rows.iter().map(row_bytes).sum();
        let mut chunks = self.chunks.write().unwrap();
        let end = chunks.ends.last().copied().unwrap_or(0) + rows.len();
        chunks.list.push(rows.into());
        chunks.ends.push(end);
        chunks.bytes += bytes;
        self.budget.charge(bytes)
    }
}

impl Drop for ResultBuffer {
    fn drop(&mut self) {
        let bytes = self.chunks.get_mut().map_or(0, |chunks| chunks.bytes);
        self.budget.release(bytes);
    }
}

/// Rows borrowed from a [`ResultBuffer`]; stays valid however the buffer grows.
pub struct RowsView {
    parts: Vec<(Arc<[Row]>, Range<usize>)>,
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
        let mut index = index;
        for (chunk, range) in &self.parts {
            if index < range.len() {
                return chunk.get(range.start + index);
            }
            index -= range.len();
        }
        None
    }

    pub fn iter(&self) -> impl Iterator<Item = &Row> {
        self.chunks().flatten()
    }

    /// The rows in the slices the buffer holds them in, without copying.
    pub(crate) fn chunks(&self) -> impl Iterator<Item = &[Row]> {
        self.parts
            .iter()
            .map(|(chunk, range)| &chunk[range.clone()])
    }
}

/// A memory cap: the engine's, shared by every session, or a session's, shared by its buffers and
/// counted toward the engine's too.
pub(crate) struct Budget {
    used: AtomicUsize,
    cap: usize,
    engine: Option<Arc<Budget>>,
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
    fn charge(&self, bytes: usize) -> Option<MemoryCap> {
        let session = self.used.fetch_add(bytes, Ordering::SeqCst) + bytes >= self.cap;
        let engine = self.engine.as_ref().is_some_and(|engine| {
            engine.used.fetch_add(bytes, Ordering::SeqCst) + bytes >= engine.cap
        });
        if session {
            Some(MemoryCap::Session)
        } else if engine {
            Some(MemoryCap::App)
        } else {
            None
        }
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
}
