use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use qd_core::{Column, Error, Row};
use qd_driver::Outcome;

use crate::Warning;
use crate::buffer::row_bytes;

/// Receives exported rows batch by batch, on a blocking thread. `qd-export` writes CSV and JSON
/// with it. A result the sink cannot take, as a name twice in an `INSERT`, is an `InvalidInput`
/// error with a message of its own ([`ExportError::is_refusal`]); any other error is the system's
/// about the write.
pub trait RowSink: Send {
    fn begin(&mut self, columns: &[Column]) -> io::Result<()>;
    fn rows(&mut self, rows: &[Row]) -> io::Result<()>;
    /// Not called when the export stops early.
    fn finish(&mut self) -> io::Result<()>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExportSummary {
    /// A statement without rows still runs; the sink is not called for it.
    pub outcome: Outcome,
    pub rows: u64,
    pub elapsed: Duration,
    pub warnings: Vec<Warning>,
}

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error(transparent)]
    Query(#[from] Error),
    #[error("cannot write the export: {0}")]
    Write(#[from] io::Error),
}

impl ExportError {
    /// The sink's own error about the result, not the system's about the write.
    pub fn is_refusal(&self) -> bool {
        matches!(self, Self::Write(error) if is_refusal(error))
    }
}

pub(crate) fn is_refusal(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::InvalidInput && error.get_ref().is_some()
}

/// What an export has put on the disk so far, for a shell to show while it runs.
#[derive(Debug, Default)]
pub struct Written {
    bytes: AtomicU64,
    files: AtomicU64,
}

impl Written {
    /// On the disk: after compression.
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }

    pub fn files(&self) -> u64 {
        self.files.load(Ordering::Relaxed)
    }

    pub fn add_bytes(&self, bytes: u64) {
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn add_file(&self) {
        self.files.fetch_add(1, Ordering::Relaxed);
    }
}

/// How many rows the next batch of an export asks for: a few first, then as many as fill
/// [`ExportBatch::TARGET`] by the size of the rows just read, as the memory cap counts them,
/// growing at most tenfold a batch, up to `bulk_batch`. Up to three batches are held at once, so a
/// table of wide rows stays in tens of MB where a fixed 10,000 rows could take gigabytes.
pub(crate) struct ExportBatch {
    next: usize,
    max: usize,
}

impl ExportBatch {
    const FIRST: usize = 10;
    const TARGET: usize = 8 << 20;
    const GROWTH: usize = 10;

    pub fn new(max: usize) -> Self {
        Self::from(Self::FIRST, max)
    }

    pub fn from(first: usize, max: usize) -> Self {
        let max = max.max(1);
        Self {
            next: first.clamp(1, max),
            max,
        }
    }

    pub fn size(&self) -> usize {
        self.next
    }

    pub fn read(&mut self, rows: &[Row]) {
        self.took(rows.len(), rows.iter().map(row_bytes).sum());
    }

    pub fn took(&mut self, rows: usize, bytes: usize) {
        if rows == 0 {
            return;
        }
        let average = (bytes / rows).max(1);
        let grown = self.next.saturating_mul(Self::GROWTH);
        self.next = (Self::TARGET / average).min(grown).clamp(1, self.max);
    }
}

#[cfg(test)]
mod tests {
    use qd_core::Value;

    use super::*;

    fn rows(count: usize, text: usize) -> Vec<Row> {
        (0..count)
            .map(|n| vec![Value::Int(n as i64), Value::Text("x".repeat(text))])
            .collect()
    }

    fn sizes(batch: &mut ExportBatch, text: usize, batches: usize) -> Vec<usize> {
        (0..batches)
            .map(|_| {
                let size = batch.size();
                batch.read(&rows(size, text));
                size
            })
            .collect()
    }

    #[test]
    fn narrow_rows_reach_the_bulk_batch_in_four_batches() {
        let mut batch = ExportBatch::new(10_000);
        assert_eq!(sizes(&mut batch, 20, 5), [10, 100, 1_000, 10_000, 10_000]);
    }

    #[test]
    fn wide_rows_fill_the_target_and_no_more() {
        let mut batch = ExportBatch::new(10_000);
        let sizes = sizes(&mut batch, 64 << 10, 4);
        assert_eq!(sizes[0], 10);
        for size in &sizes[1..] {
            let bytes: usize = rows(*size, 64 << 10).iter().map(row_bytes).sum();
            assert!(
                bytes <= ExportBatch::TARGET,
                "{size} rows hold {bytes} bytes"
            );
            assert!(*size >= 100, "{size}");
        }
    }

    #[test]
    fn a_row_larger_than_the_target_comes_alone() {
        let mut batch = ExportBatch::new(10_000);
        assert_eq!(sizes(&mut batch, 20 << 20, 3), [10, 1, 1]);
    }

    #[test]
    fn wide_rows_after_narrow_ones_shrink_the_next_batch() {
        let mut batch = ExportBatch::new(10_000);
        sizes(&mut batch, 20, 4);
        assert_eq!(batch.size(), 10_000);
        batch.read(&rows(10, 1 << 20));
        assert!(batch.size() <= 8, "{}", batch.size());
    }

    #[test]
    fn a_small_bulk_batch_caps_every_batch() {
        let mut batch = ExportBatch::new(3);
        assert_eq!(sizes(&mut batch, 20, 3), [3, 3, 3]);
        let mut batch = ExportBatch::new(0);
        assert_eq!(sizes(&mut batch, 20, 2), [1, 1]);
    }
}
