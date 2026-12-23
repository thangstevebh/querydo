//! Importing 100,000 and 1,000,000 rows of 5 columns: peak memory does not grow with the row count,
//! and the time is printed against the targets. The counting allocator counts for the whole binary,
//! so each database has a binary of its own with one test.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use qd_engine::{ImportProgress, Settings};
use tokio::sync::watch;

use crate::common::{Database, Db, count, exec};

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

fn table(db: &Db) -> String {
    let name = db.table("bulk_rows");
    match db.server {
        Database::Postgres => format!(
            "create table {name} (n int, label varchar(40), amount numeric(12, 2), \
             at timestamptz, note varchar(60))"
        ),
        Database::MySql | Database::MariaDb => format!(
            "create table {name} (n int, label varchar(40), amount numeric(12, 2), \
             at datetime, note varchar(60))"
        ),
        Database::Sqlite => {
            format!("create table {name} (n integer, label text, amount real, at text, note text)")
        }
        Database::SqlServer => format!(
            "create table {name} (n int, label nvarchar(40), amount numeric(12, 2), \
             at datetime2, note nvarchar(60))"
        ),
    }
}

/// `rows` rows: an int, text, a number with two decimals, a timestamp, and text with a comma and
/// quotes, as in a common export.
fn write_file(rows: u32) -> PathBuf {
    let path =
        std::env::temp_dir().join(format!("qd-import-bulk-{rows}-{}.csv", std::process::id()));
    let mut out = BufWriter::new(std::fs::File::create(&path).unwrap());
    writeln!(out, "n,label,amount,at,note").unwrap();
    for n in 1..=rows {
        writeln!(
            out,
            "{n},row {n},{}.{:02},2026-11-25 {:02}:{:02}:{:02},\"a, \"\"b\"\" {n}\"",
            n % 100_000,
            n % 100,
            (n / 3600) % 24,
            (n / 60) % 60,
            n % 60
        )
        .unwrap();
    }
    out.flush().unwrap();
    path
}

struct Measured {
    peak: usize,
    seconds: f64,
}

async fn import(db: &Db, path: &Path, rows: u32) -> Measured {
    let session = db.open(false, false).await;
    exec(&session, &format!("delete from {}", db.table("bulk_rows"))).await;
    let (progress, _) = watch::channel(ImportProgress::default());
    let base = LIVE.load(Ordering::SeqCst);
    PEAK.store(base, Ordering::SeqCst);
    let started = Instant::now();
    let summary = db
        .import_file(&session, "bulk_rows", path, None, progress)
        .await
        .unwrap_or_else(|error| panic!("{:?}: {error}", db.server));
    let seconds = started.elapsed().as_secs_f64();
    let peak = PEAK.load(Ordering::SeqCst) - base;
    assert_eq!(summary.rows_sent, u64::from(rows));
    assert_eq!(
        count(&session, &db.table("bulk_rows")).await,
        u64::from(rows)
    );
    session.close().await.unwrap();
    Measured { peak, seconds }
}

/// Imports 100,000 and 1,000,000 rows; `target` is the time 1,000,000 rows may take in a release
/// build, checked only there.
pub async fn assert_flat(server: Database, target: Duration) {
    let db = Db::new(server, "import-bulk", Settings::default()).await;
    let admin = db.open(true, false).await;
    exec(&admin, &table(&db)).await;
    admin.close().await.unwrap();
    let small_file = write_file(100_000);
    let large_file = write_file(1_000_000);
    let small = import(&db, &small_file, 100_000).await;
    let large = import(&db, &large_file, 1_000_000).await;
    let _ = std::fs::remove_file(&small_file);
    let _ = std::fs::remove_file(&large_file);
    eprintln!(
        "{server:?}: 100,000 rows peak {:.1} MB, {:.2} s; 1,000,000 rows peak {:.1} MB, {:.2} s \
         ({} build)",
        small.peak as f64 / MB,
        small.seconds,
        large.peak as f64 / MB,
        large.seconds,
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
    );
    assert!(
        large.peak < small.peak + (4 << 20),
        "{server:?} peak grew with the row count: {} -> {} bytes",
        small.peak,
        large.peak
    );
    assert!(
        large.peak < 48 << 20,
        "{server:?} peak {} bytes",
        large.peak
    );
    if !cfg!(debug_assertions) {
        assert!(
            large.seconds < target.as_secs_f64(),
            "{server:?}: 1,000,000 rows took {:.2} s, over {:?}",
            large.seconds,
            target
        );
    }
}
