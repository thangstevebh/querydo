//! Size of the metadata cache for the 1,053 relations and 20,659 columns of
//! `qd_driver::conformance::scale`, counted by an allocator against
//! [`Catalog::estimated_bytes`](qd_engine::Catalog::estimated_bytes); a file of its own because
//! the allocator counts for the whole test binary. Builds the schema where it is missing.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use common::meta::{Server, Target, exec};
use qd_driver::conformance::scale;
use qd_engine::{Engine, Metadata, Secrets, Settings};

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards every call to `System` unchanged and only counts bytes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            LIVE.fetch_add(layout.size(), Ordering::SeqCst);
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
            LIVE.fetch_add(new_size, Ordering::SeqCst);
        }
        new
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const MB: f64 = 1_048_576.0;

/// What the cache holds, estimated and counted: the bytes freed when its last snapshot goes.
/// Leaves the cache empty. Exact on a current-thread runtime: no other task runs in between.
fn cache_bytes(metadata: &Metadata) -> (usize, usize) {
    let snapshot = metadata.snapshot();
    let estimate = snapshot.estimated_bytes();
    metadata.invalidate();
    let held = LIVE.load(Ordering::SeqCst);
    drop(snapshot);
    (estimate, held - LIVE.load(Ordering::SeqCst))
}

async fn load_columns(metadata: &Metadata, ns: &str) -> Vec<String> {
    let names: Vec<String> = metadata
        .relations(ns)
        .await
        .unwrap()
        .iter()
        .map(|r| r.name.clone())
        .collect();
    assert_eq!(names.len(), scale::RELATIONS);
    let wanted: Vec<&str> = names.iter().map(String::as_str).collect();
    let columns = metadata.columns(ns, &wanted).await.unwrap();
    assert_eq!(
        columns.values().map(|c| c.len()).sum::<usize>(),
        scale::COLUMNS
    );
    names
}

fn report(server: Server, what: &str, seconds: f64, (estimate, counted): (usize, usize)) {
    eprintln!(
        "{server:?} {what}: read in {seconds:.2} s; estimate {:.2} MB, counted {:.2} MB",
        estimate as f64 / MB,
        counted as f64 / MB
    );
    assert!(
        estimate.abs_diff(counted) * 20 < counted,
        "estimate {estimate} is more than 5% off the {counted} bytes counted"
    );
}

async fn measure(server: Server) {
    let target = Target::new(server, "memory");
    let ns = scale::NAMESPACE;
    let (config, secret) = target.config(false);
    let metadata = Engine::with_default_drivers(Settings::default()).metadata(&config);
    metadata.connect(&Secrets::database(secret)).await.unwrap();

    if metadata.relations(ns).await.unwrap().len() != scale::RELATIONS {
        let started = Instant::now();
        let admin = target.admin().await;
        for sql in target
            .reset(ns)
            .into_iter()
            .chain(scale::statements(target.kind(), ns))
        {
            exec(&admin, &sql).await;
        }
        admin.close().await.unwrap();
        eprintln!(
            "{server:?}: built {ns} in {:.1} s",
            started.elapsed().as_secs_f64()
        );
        metadata.invalidate();
    }

    let started = Instant::now();
    load_columns(&metadata, ns).await;
    let seconds = started.elapsed().as_secs_f64();
    report(
        server,
        "relations + columns",
        seconds,
        cache_bytes(&metadata),
    );

    let started = Instant::now();
    let names = load_columns(&metadata, ns).await;
    for name in &names {
        metadata.details(ns, name).await.unwrap().expect("details");
    }
    let seconds = started.elapsed().as_secs_f64();
    report(server, "+ details", seconds, cache_bytes(&metadata));

    metadata.close().await.unwrap();
}

#[tokio::test]
#[ignore = "builds 1,053 tables where missing and reads them all; run with --ignored"]
async fn cache_size_with_a_thousand_tables() {
    for server in [Server::Postgres, Server::MySql, Server::MariaDb] {
        measure(server).await;
    }
}
