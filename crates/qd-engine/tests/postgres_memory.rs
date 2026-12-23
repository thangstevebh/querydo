//! Memory against PostgreSQL 18, measured by a counting allocator; a file of its own because
//! the allocator counts for the whole test binary.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};

use qd_core::{Column, Row};
use qd_engine::{RowSink, RunState, SessionHandle};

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

fn rows_sql(rows: u32) -> String {
    format!(
        "select n, 'row ' || n as label, n * 1.5 as amount, \
         timestamptz '2026-11-25 10:00:00+00' + n * interval '1 second' as at \
         from generate_series(1, {rows}) n"
    )
}

struct Discard;

impl RowSink for Discard {
    fn begin(&mut self, _columns: &[Column]) -> io::Result<()> {
        Ok(())
    }

    fn rows(&mut self, _rows: &[Row]) -> io::Result<()> {
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        Ok(())
    }
}

async fn export_peak(session: &SessionHandle, rows: u32) -> usize {
    let base = LIVE.load(Ordering::SeqCst);
    PEAK.store(base, Ordering::SeqCst);
    let summary = session
        .export(&rows_sql(rows), Box::new(Discard))
        .await
        .unwrap();
    assert_eq!(summary.rows, u64::from(rows));
    PEAK.load(Ordering::SeqCst) - base
}

#[tokio::test]
async fn memory_matches_the_estimate_and_export_stays_flat() {
    let session = common::open(None).await;

    let base = LIVE.load(Ordering::SeqCst);
    let mut run = session.run(&rows_sql(200_000)).await.unwrap();
    run.load_all();
    assert_eq!(run.finished().await.state, RunState::Done);
    let allocated = LIVE.load(Ordering::SeqCst) - base;
    let estimate = run.buffer().estimated_bytes();
    eprintln!(
        "200,000 rows x 4 columns: estimate {:.1} MB, allocated {:.1} MB",
        estimate as f64 / MB,
        allocated as f64 / MB
    );
    assert!(
        estimate.abs_diff(allocated) * 20 < allocated,
        "estimate {estimate} is more than 5% off the {allocated} bytes allocated"
    );
    assert_eq!(session.memory_used(), estimate);
    drop(run);
    assert_eq!(session.memory_used(), 0);

    let small = export_peak(&session, 100_000).await;
    let large = export_peak(&session, 1_000_000).await;
    eprintln!(
        "export peak: 100,000 rows {:.1} MB, 1,000,000 rows {:.1} MB",
        small as f64 / MB,
        large as f64 / MB
    );
    assert!(
        large < small + (4 << 20),
        "peak grew with the row count: {small} -> {large} bytes"
    );
    assert!(large < 32 << 20, "peak {large} bytes");
}
