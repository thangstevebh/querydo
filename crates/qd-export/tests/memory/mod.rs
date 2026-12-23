//! Exporting into CSV, JSON and `INSERT`s: peak memory does not grow with the row count. The
//! counting allocator counts for the whole binary, so each database has a binary of its own with
//! one test.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use qd_engine::{RowSink, SessionHandle};
use qd_export::{CsvOptions, CsvSink, InsertOptions, InsertSink, JsonLayout, JsonSink};

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards every call to `System` unchanged and only counts bytes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            grow(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::SeqCst);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new = unsafe { System.realloc(ptr, layout, new_size) };
        if !new.is_null() {
            LIVE.fetch_sub(layout.size(), Ordering::SeqCst);
            grow(new_size);
        }
        new
    }
}

fn grow(bytes: usize) {
    let live = LIVE.fetch_add(bytes, Ordering::SeqCst) + bytes;
    PEAK.fetch_max(live, Ordering::SeqCst);
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const MB: f64 = 1_048_576.0;

/// Counts what would be written, as a file or a pipe would receive it, and keeps none of it.
#[derive(Clone, Default)]
struct Counted(Arc<AtomicU64>);

impl Write for Counted {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.fetch_add(buf.len() as u64, Ordering::Relaxed);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
enum Format {
    Csv,
    Json,
    Insert,
}

struct Measured {
    peak: usize,
    bytes: u64,
    seconds: f64,
}

async fn export(session: &SessionHandle, sql: &str, rows: u32, format: Format) -> Measured {
    let counted = Counted::default();
    let sink: Box<dyn RowSink> = match format {
        Format::Csv => Box::new(CsvSink::new(counted.clone(), CsvOptions::default()).unwrap()),
        Format::Json => Box::new(JsonSink::new(counted.clone(), JsonLayout::Array)),
        Format::Insert => {
            let options = InsertOptions::new(session.kind(), None, "t".to_owned());
            Box::new(InsertSink::new(counted.clone(), options))
        }
    };
    let base = LIVE.load(Ordering::SeqCst);
    PEAK.store(base, Ordering::SeqCst);
    let started = Instant::now();
    let summary = session.export(sql, sink).await.unwrap();
    let seconds = started.elapsed().as_secs_f64();
    assert_eq!(summary.rows, u64::from(rows));
    Measured {
        peak: PEAK.load(Ordering::SeqCst) - base,
        bytes: counted.0.load(Ordering::Relaxed),
        seconds,
    }
}

/// Exports 100,000 and 1,000,000 rows of `rows_sql` in each format; `name` labels the output.
pub async fn assert_flat(name: &str, session: &SessionHandle, rows_sql: fn(u32) -> String) {
    for format in [Format::Csv, Format::Json, Format::Insert] {
        let small = export(session, &rows_sql(100_000), 100_000, format).await;
        let large = export(session, &rows_sql(1_000_000), 1_000_000, format).await;
        eprintln!(
            "{name} {format:?}: 100,000 rows peak {:.1} MB, {:.1} MB written, {:.2} s; \
             1,000,000 rows peak {:.1} MB, {:.1} MB written, {:.2} s",
            small.peak as f64 / MB,
            small.bytes as f64 / MB,
            small.seconds,
            large.peak as f64 / MB,
            large.bytes as f64 / MB,
            large.seconds,
        );
        assert!(
            large.bytes > small.bytes * 9,
            "{name} {format:?} wrote every row"
        );
        assert!(
            large.peak < small.peak + (4 << 20),
            "{name} {format:?} peak grew with the row count: {} -> {} bytes",
            small.peak,
            large.peak
        );
        assert!(
            large.peak < 32 << 20,
            "{name} {format:?} peak {} bytes",
            large.peak
        );
    }
}

/// Exports `rows` of `sql`, each with a text of 64 KB, to CSV: batches are sized by the rows, so
/// the peak stays in tens of MB where 10,000 rows a batch would hold 640 MB.
pub async fn assert_wide(name: &str, session: &SessionHandle, sql: &str, rows: u32) {
    let wide = export(session, sql, rows, Format::Csv).await;
    eprintln!(
        "{name} CSV, {rows} rows of 64 KB: peak {:.1} MB, {:.1} MB written, {:.2} s",
        wide.peak as f64 / MB,
        wide.bytes as f64 / MB,
        wide.seconds,
    );
    assert!(
        wide.bytes > u64::from(rows) * 65_536,
        "{name} wrote every row"
    );
    assert!(
        wide.peak < 64 << 20,
        "{name} wide rows peak {} bytes",
        wide.peak
    );
}
