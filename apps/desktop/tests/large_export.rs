//! Export of 2 and 10 million rows through the app's Export…, on the five databases of
//! `docker/compose.yml`: time, peak memory, file size. The rows come from the query itself, so no
//! table grows. Then three tabs export 2 million rows of PostgreSQL at once.
//!
//! The allocator counts for the whole binary, so the tests run one at a time:
//! `cargo test -p qd-desktop --release --test large_export -- --ignored --test-threads=1 --nocapture`

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, TestAppContext};
use qd_core::ConnectionConfig;
use qd_store::{AddOptions, Prompt};

#[allow(dead_code)]
mod common;

use common::*;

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

const MB: f64 = 1_000_000.0;

/// What one wait for the end of an export allows.
const LIMIT: Duration = Duration::from_secs(30 * 60);

fn mariadb_url() -> String {
    std::env::var("QD_TEST_MARIADB_URL")
        .unwrap_or_else(|_| "mysql://qd:qd_test@127.0.0.1:53307/qd_test".to_owned())
}

fn sqlserver_url() -> String {
    std::env::var("QD_TEST_SQLSERVER_URL")
        .unwrap_or_else(|_| "sqlserver://qd:qd_test@127.0.0.1:51433/qd_test".to_owned())
}

/// `n` from 1 to `rows`: digits crossed seven times, as far as 10 million.
fn digits(n: &str, digit: impl Fn(usize) -> String, rows: u64) -> String {
    let tables: Vec<String> = (0..7).map(digit).collect();
    let sum: Vec<String> = (0..7)
        .map(|i| format!("d{i}.d * {}", 10_u64.pow(i as u32)))
        .collect();
    format!(
        "(select {} + 1 as {n} from {}) s where {n} <= {rows}",
        sum.join(" + "),
        tables.join(" cross join ")
    )
}

fn postgres_rows(rows: u64) -> String {
    format!(
        "select n, 'row ' || n as label, n * 1.5 as amount, \
         timestamptz '2026-11-25 10:00:00+00' + n * interval '1 second' as at \
         from generate_series(1, {rows}) n"
    )
}

fn mysql_rows(rows: u64) -> String {
    let digit = |i| {
        format!(
            "(select 0 d union all select 1 union all select 2 union all select 3 \
             union all select 4 union all select 5 union all select 6 union all select 7 \
             union all select 8 union all select 9) d{i}"
        )
    };
    format!(
        "select n, concat('row ', n) as label, n * 1.5 as amount, \
         timestamp '2026-11-25 10:00:00' + interval n second as at from {}",
        digits("n", digit, rows)
    )
}

fn sqlserver_rows(rows: u64) -> String {
    let digit = |i| format!("(values (0), (1), (2), (3), (4), (5), (6), (7), (8), (9)) d{i}(d)");
    format!(
        "select n, concat('row ', n) as label, n * 1.5 as amount, \
         dateadd(second, n, cast('2026-11-25 10:00:00' as datetime2)) as at from {}",
        digits("n", digit, rows)
    )
}

fn sqlite_rows(rows: u64) -> String {
    format!(
        "with recursive r(n) as (select 1 union all select n + 1 from r where n < {rows}) \
         select n, 'row ' || n as label, n * 1.5 as amount, \
         datetime('2026-11-25 10:00:00', '+' || n || ' seconds') as at from r"
    )
}

/// A connection `name` on `url` and a window with a tab of it.
async fn window_of(cx: &mut TestAppContext, name: &str, url: &str) -> AnyWindowHandle {
    let saved = store(&[]);
    let (config, password) = ConnectionConfig::from_url(url).unwrap();
    saved
        .store
        .add(
            name,
            &config,
            AddOptions::default(),
            password.as_ref(),
            Prompt::Never,
        )
        .unwrap();
    start(cx, &saved, None);
    let window = open_window(cx);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    window
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    act(cx, window, |window, cx| keys(window, &[key], cx));
}

async fn run(cx: &mut TestAppContext, window: AnyWindowHandle, sql: &str) {
    act(cx, window, |window, cx| window.click("editor-area", cx));
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, sql, cx);
        keys(window, &["cmd-enter"], cx);
    });
    run_ended(cx, window).await;
    label_starting(cx, window, "result-rows", "200 rows").await;
}

/// Export… with the format the dialog offers first, CSV, then the save panel answers `path`.
async fn export_to(cx: &mut TestAppContext, window: AnyWindowHandle, path: &Path) {
    act(cx, window, |window, cx| window.click("footer-export", cx));
    settle(cx, window, "the dialog", |window, _| {
        shows(window, "export-dialog")
    })
    .await;
    press(cx, window, "enter");
    settle(cx, window, "the dialog closed", |window, _| {
        !shows(window, "export-dialog")
    })
    .await;
    let path = path.to_owned();
    cx.simulate_new_path_selection(|_| Some(path));
}

/// What Messages says once the export ends, waiting up to [`LIMIT`].
async fn ended(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    cx.executor().allow_parking();
    let deadline = Instant::now() + LIMIT;
    loop {
        let text = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window
                    .try_find("messages-notice")
                    .and_then(|found| found.label().map(str::to_owned))
                    .unwrap_or_default()
            })
            .unwrap();
        if text.starts_with("Export") {
            return text;
        }
        assert!(Instant::now() < deadline, "the export did not end");
        std::thread::sleep(Duration::from_millis(50));
        cx.executor().timer(Duration::from_millis(50)).await;
    }
}

struct Measured {
    seconds: f64,
    peak: usize,
    bytes: u64,
}

fn reset_peak() -> usize {
    let base = LIVE.load(Ordering::SeqCst);
    PEAK.store(base, Ordering::SeqCst);
    base
}

async fn measure(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    dir: &Path,
    name: &str,
    rows: u64,
) -> Measured {
    let path = dir.join(format!("{name}-{rows}.csv"));
    let base = reset_peak();
    let started = Instant::now();
    export_to(cx, window, &path).await;
    let text = ended(cx, window).await;
    let seconds = started.elapsed().as_secs_f64();
    let peak = PEAK.load(Ordering::SeqCst).saturating_sub(base);
    assert!(text.starts_with("Exported "), "{name}: {text}");
    let bytes = std::fs::metadata(&path).unwrap().len();
    let lines = std::fs::read(&path)
        .unwrap()
        .iter()
        .filter(|&&b| b == b'\n')
        .count() as u64;
    assert_eq!(lines, rows + 1, "{name}: every row and the header");
    std::fs::remove_file(&path).unwrap();
    eprintln!(
        "{name}: {rows} rows in {seconds:.1} s, peak {:.1} MB, file {:.1} MB ({text})",
        peak as f64 / MB,
        bytes as f64 / MB,
    );
    Measured {
        seconds,
        peak,
        bytes,
    }
}

/// 2 and 10 million rows of `rows_sql` on `url`: the peak at 10 million is no higher than at 2
/// million, give or take what the window draws meanwhile.
async fn two_sizes(cx: &mut TestAppContext, name: &str, url: &str, rows_sql: fn(u64) -> String) {
    let window = window_of(cx, name, url).await;
    let dir = empty_dir();
    let mut measured = Vec::new();
    for rows in [2_000_000, 10_000_000] {
        run(cx, window, &rows_sql(rows)).await;
        measured.push(measure(cx, window, &dir, name, rows).await);
    }
    let (small, large) = (&measured[0], &measured[1]);
    assert!(large.bytes > small.bytes * 4, "{name} wrote every row");
    assert!(
        large.peak <= small.peak + (8 << 20),
        "{name}: the peak grew with the rows: {} -> {} bytes",
        small.peak,
        large.peak
    );
    eprintln!(
        "{name}: 2M {:.1} s / {:.1} MB peak; 10M {:.1} s / {:.1} MB peak",
        small.seconds,
        small.peak as f64 / MB,
        large.seconds,
        large.peak as f64 / MB
    );
}

#[gpui_kit::test]
#[ignore = "minutes on the databases of docker/compose.yml"]
async fn postgres_large_export(cx: &mut TestAppContext) {
    two_sizes(cx, "PostgreSQL", &postgres_url(), postgres_rows).await;
}

#[gpui_kit::test]
#[ignore = "minutes on the databases of docker/compose.yml"]
async fn mysql_large_export(cx: &mut TestAppContext) {
    two_sizes(cx, "MySQL", &mysql_url(), mysql_rows).await;
}

#[gpui_kit::test]
#[ignore = "minutes on the databases of docker/compose.yml"]
async fn mariadb_large_export(cx: &mut TestAppContext) {
    two_sizes(cx, "MariaDB", &mariadb_url(), mysql_rows).await;
}

#[gpui_kit::test]
#[ignore = "minutes on the databases of docker/compose.yml"]
async fn sqlserver_large_export(cx: &mut TestAppContext) {
    two_sizes(cx, "SQL Server", &sqlserver_url(), sqlserver_rows).await;
}

#[gpui_kit::test]
#[ignore = "minutes on the databases of docker/compose.yml"]
async fn sqlite_large_export(cx: &mut TestAppContext) {
    let url = format!("sqlite://{}", sqlite_file("large.sqlite").display());
    two_sizes(cx, "SQLite", &url, sqlite_rows).await;
}

/// Three tabs export 2 million rows of PostgreSQL at once, each on its own connection. The peak is
/// that of the three together.
#[gpui_kit::test]
#[ignore = "minutes on the databases of docker/compose.yml"]
async fn postgres_three_tabs_at_once(cx: &mut TestAppContext) {
    const ROWS: u64 = 2_000_000;
    let window = window_of(cx, "PostgreSQL", &postgres_url()).await;
    run(cx, window, &postgres_rows(ROWS)).await;
    for _ in 0..2 {
        press(cx, window, "cmd-t");
        run(cx, window, &postgres_rows(ROWS)).await;
    }
    let titles = cx
        .update_window(window, |_, window, _| tabs(window))
        .unwrap();
    assert_eq!(titles.len(), 3, "{titles:?}");
    let dir = empty_dir();
    let paths: Vec<PathBuf> = (0..3).map(|i| dir.join(format!("tab-{i}.csv"))).collect();
    let base = reset_peak();
    let started = Instant::now();
    for (title, path) in titles.iter().zip(&paths) {
        act(cx, window, |window, cx| show_tab(window, title, cx));
        export_to(cx, window, path).await;
        // The save panel is a sheet in the app: nothing else can be clicked before its answer
        // reaches the tab.
        settle(cx, window, "the export started", |window, _| {
            shows(window, "export-progress") || path.exists()
        })
        .await;
    }
    cx.executor().allow_parking();
    let deadline = Instant::now() + LIMIT;
    while !paths.iter().all(|path| path.exists()) {
        assert!(Instant::now() < deadline, "the exports did not end");
        std::thread::sleep(Duration::from_millis(50));
        cx.executor().timer(Duration::from_millis(50)).await;
    }
    let seconds = started.elapsed().as_secs_f64();
    let peak = PEAK.load(Ordering::SeqCst).saturating_sub(base);
    for path in &paths {
        let lines = std::fs::read(path)
            .unwrap()
            .iter()
            .filter(|&&b| b == b'\n')
            .count() as u64;
        assert_eq!(lines, ROWS + 1, "{}", path.display());
    }
    eprintln!(
        "PostgreSQL, three tabs at once: 3 × {ROWS} rows in {seconds:.1} s, peak {:.1} MB",
        peak as f64 / MB
    );
}
