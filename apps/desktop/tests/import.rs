//! Import CSV…: the item of the table menu and when it is off, what the preview guesses, the column
//! map and what stops Import, the import itself, a refused row, Cancel, and the one history entry.
//! SQLite files in the temp directory; the tests named `postgres_` need the database of
//! `docker/compose.yml`.
//!
//! The open panel is the test platform's: each import answers it with a path.

use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, AppContext as _, ElementId, TestAppContext, Window};
use qd_core::{ConnectionConfig, Value};
use qd_desktop::history::History;
use qd_desktop::tree::{Line, Row};
use qd_engine::{Engine, RunState, Secrets, Settings};
use qd_store::{AddOptions, Entry, EntryKind, HistoryQuery, Prompt, Status};

#[allow(dead_code)]
mod common;

use common::*;

const SHOP: &str = "create table orders (
       id integer primary key,
       customer_id integer,
       status text not null,
       amount numeric(12,2),
       created_at text,
       updated_at text default 'later');
     insert into orders (id, status) values (1, 'old');
     create table photos (id integer primary key, photo blob);
     create view paid_orders as select id from orders where status = 'paid';";

/// A SQLite file with [`SHOP`].
fn shop() -> String {
    let url = format!("sqlite://{}", sqlite_file("shop.db").display());
    build(&url, SHOP);
    url
}

fn csv(name: &str, bytes: &[u8]) -> PathBuf {
    let path = empty_dir().join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

/// The rows of `sql`, read outside the app, as text.
fn rows_of(url: &str, sql: &str) -> Vec<Vec<String>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let engine = Engine::with_default_drivers(Settings::default());
        let (config, password) = ConnectionConfig::from_url(url).unwrap();
        let session = engine
            .open(
                &config,
                &Secrets::database(password),
                engine.session_options(),
            )
            .await
            .unwrap();
        let mut run = session.run(sql).await.unwrap();
        run.load_all();
        let status = run.finished().await;
        assert_eq!(status.state, RunState::Done, "{sql}: {status:?}");
        let buffer = run.buffer();
        let width = buffer.columns().len();
        let rows = buffer
            .rows(0..buffer.len())
            .iter()
            .map(|row| (0..width).map(|ix| text(&row[ix])).collect())
            .collect();
        let _ = session.close().await;
        rows
    })
}

fn text(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_owned(),
        Value::Int(n) => n.to_string(),
        Value::UInt(n) => n.to_string(),
        Value::Float64(n) => n.to_string(),
        Value::Float32(n) => n.to_string(),
        Value::Decimal(text) | Value::Text(text) => text.clone(),
        other => format!("{other:?}"),
    }
}

/// A window on `saved`, with a history of its own.
async fn window_on(cx: &mut TestAppContext, saved: &Saved) -> AnyWindowHandle {
    start(cx, saved, None);
    let history = empty_dir().join("history.sqlite");
    cx.update(|cx| cx.set_global(History::open(Some(history))));
    let window = open_window(cx);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    window
}

fn rows(window: &Window, cx: &App) -> Vec<Row> {
    main_window(window, cx)
        .read(cx)
        .sidebar()
        .read(cx)
        .rows()
        .to_vec()
}

/// The index of the `nth` node row named `name`, from the top.
fn find_node(window: &Window, cx: &App, name: &str, nth: usize) -> Option<usize> {
    rows(window, cx)
        .iter()
        .enumerate()
        .filter(|(_, row)| matches!(&row.line, Line::Node { name: shown, .. } if &**shown == name))
        .nth(nth)
        .map(|(ix, _)| ix)
}

fn node(window: &Window, cx: &App, name: &str, nth: usize) -> ElementId {
    let ix = find_node(window, cx, name, nth).unwrap_or_else(|| panic!("no row {name:?}"));
    let rows = rows(window, cx);
    if rows[ix].depth == 0 {
        let connection = rows[..ix]
            .iter()
            .filter(|row| row.depth == 0 && row.is_node())
            .count();
        return row(connection);
    }
    ("tree-row", ix).into()
}

async fn tree_has(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str, nth: usize) {
    settle(cx, window, name, |window, cx| {
        find_node(window, cx, name, nth).is_some()
    })
    .await;
}

fn open_node(window: &mut Window, name: &str, nth: usize, cx: &mut App) {
    let ix = find_node(window, cx, name, nth).unwrap_or_else(|| panic!("no row {name:?}"));
    window.click(("tree-toggle", ix), cx);
    window.render_frame(cx);
}

/// Opens `connection` down to `table`, through `namespace` when it is not the default one.
async fn show_table(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    connection: &str,
    namespace: Option<&str>,
    table: &str,
) {
    act(cx, window, |window, cx| {
        open_node(window, connection, 0, cx)
    });
    if let Some(namespace) = namespace {
        tree_has(cx, window, namespace, 0).await;
        act(cx, window, |window, cx| open_node(window, namespace, 0, cx));
    }
    tree_has(cx, window, table, 0).await;
}

/// The menu of the `nth` node named `name`.
fn menu_of(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str, nth: usize) {
    act(cx, window, |window, cx| {
        let node = node(window, cx, name, nth);
        window.right_click(node, cx);
        window.render_frame(cx);
    });
}

/// Import CSV… on the `nth` table named `table`; the open panel answers `file`. Waits for the
/// file and the columns of the table to be read.
async fn open_import(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    table: &str,
    nth: usize,
    file: &Path,
) {
    menu_of(cx, window, table, nth);
    act(cx, window, |window, cx| window.click("menu-import-csv", cx));
    cx.run_until_parked();
    assert!(cx.did_prompt_for_paths(), "the open panel opens");
    let file = file.to_owned();
    cx.simulate_path_prompt_response(|_| Some(vec![file]));
    settle(cx, window, "the import dialog", |window, _| {
        shows(window, "import-dialog")
    })
    .await;
    settle(cx, window, "the file and the columns", |window, _| {
        let file = window
            .try_find("import-file-hint")
            .and_then(|hint| hint.label().map(str::to_owned))
            .unwrap_or_default();
        !file.starts_with("Reading") && window.try_find(("map", 0usize)).is_some()
            || file == "Not UTF-8"
            || file.ends_with("has no rows.")
    })
    .await;
}

fn labels(window: &Window, id: &'static str) -> Vec<String> {
    (0usize..)
        .map_while(|ix| window.try_find((id, ix)))
        .map(|found| found.label().unwrap_or_default().to_owned())
        .collect()
}

/// The lines of the file the preview shows.
fn preview_lines(window: &Window) -> Vec<String> {
    labels(window, "preview-row")
}

fn disabled(window: &Window, id: &'static str) -> bool {
    window.find(id).disabled() == Some(true)
}

fn import_entries(cx: &mut TestAppContext) -> Vec<Entry> {
    let store = cx.update(|cx| cx.global::<History>().store().unwrap());
    store
        .search(&HistoryQuery {
            kinds: vec![EntryKind::Import],
            ..HistoryQuery::default()
        })
        .unwrap()
}

/// The history is written on the engine's threads once the import ends.
async fn recorded(cx: &mut TestAppContext, count: usize) -> Vec<Entry> {
    cx.executor().allow_parking();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let found = import_entries(cx);
        if found.len() == count {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {count} import entries, there are {}",
            found.len()
        );
        std::thread::sleep(Duration::from_millis(5));
        cx.executor().timer(Duration::from_millis(10)).await;
    }
}

#[gpui_kit::test]
async fn sqlite_the_item_is_on_tables_and_off_when_read_only(cx: &mut TestAppContext) {
    let url = shop();
    let saved = store(&[]);
    let (config, _) = ConnectionConfig::from_url(&url).unwrap();
    saved
        .store
        .add("shop", &config, AddOptions::default(), None, Prompt::Never)
        .unwrap();
    let read_only = AddOptions {
        read_only: true,
        ..AddOptions::default()
    };
    saved
        .store
        .add("shop-ro", &config, read_only, None, Prompt::Never)
        .unwrap();
    let window = window_on(cx, &saved).await;
    show_table(cx, window, "shop", None, "orders").await;

    // After Copy Name, before Refresh.
    menu_of(cx, window, "orders", 0);
    act(cx, window, |window, cx| {
        let item = window.find("menu-import-csv");
        assert_eq!(item.label(), Some("Import CSV…"));
        assert_ne!(item.disabled(), Some(true));
        let y = |id: &'static str| window.find(id).bounds().origin.y;
        assert!(y("menu-copy-name") < y("menu-import-csv"));
        assert!(y("menu-import-csv") < y("menu-refresh"));
        keys(window, &["escape"], cx);
    });

    // A view takes no rows from a file.
    act(cx, window, |window, cx| open_node(window, "Views", 0, cx));
    tree_has(cx, window, "paid_orders", 0).await;
    menu_of(cx, window, "paid_orders", 0);
    act(cx, window, |window, cx| {
        assert!(shows(window, "menu-select-rows"));
        assert!(window.try_find("menu-import-csv").is_none());
        keys(window, &["escape"], cx);
    });

    // The read-only connection keeps the item where it is, off.
    act(cx, window, |window, cx| open_node(window, "shop-ro", 0, cx));
    tree_has(cx, window, "orders", 1).await;
    menu_of(cx, window, "orders", 1);
    act(cx, window, |window, cx| {
        assert_eq!(window.find("menu-import-csv").disabled(), Some(true));
        let y = |id: &'static str| window.find(id).bounds().origin.y;
        assert!(y("menu-copy-name") < y("menu-import-csv"));
        window.click("menu-import-csv", cx);
    });
    cx.run_until_parked();
    assert!(
        !cx.did_prompt_for_paths(),
        "no open panel on a read-only connection"
    );
}

#[gpui_kit::test]
async fn sqlite_the_preview_guesses_and_the_import_is_one_entry(cx: &mut TestAppContext) {
    let url = shop();
    let saved = store(&[("shop", &url)]);
    let window = window_on(cx, &saved).await;
    show_table(cx, window, "shop", None, "orders").await;
    let file = csv(
        "orders-2026-12.csv",
        b"id;status;amount;note\n2;paid;64.50;gift wrap\n3;pending;;\n4;paid;12.00;\"a; b\"\n",
    );
    open_import(cx, window, "orders", 0, &file).await;

    act(cx, window, |window, _| {
        assert_eq!(label(window, "import-title"), "Import into orders");
        let subtitle = label(window, "import-subtitle");
        assert!(subtitle.starts_with("shop · main.orders"), "{subtitle}");
        assert!(label(window, "import-file").ends_with("orders-2026-12.csv"));
        assert_eq!(label(window, "import-file-hint"), "1 KB · UTF-8");
        assert_eq!(window.find("delimiter-semicolon").selected(), Some(true));
        assert_eq!(window.find("delimiter-comma").selected(), Some(false));
        assert_eq!(label(window, "import-detected"), "Detected from the file.");
        assert_eq!(window.find("import-header").checked(), Some(true));
        assert_eq!(
            labels(window, "file-column"),
            ["id", "status", "amount", "note"]
        );
        assert_eq!(labels(window, "map"), ["id", "status", "amount", "Skip"]);
        // Lines of the file, the header being line 1.
        assert_eq!(preview_lines(window), ["2", "3", "4"]);
        assert_eq!(label(window, ("cell", 4usize + 2)), "NULL");
        assert_eq!(label(window, ("cell", 2usize * 4 + 3)), "a; b");
        assert_eq!(
            label(window, "import-columns-note"),
            "note is not a column of orders, so it is skipped. customer_id, created_at, \
             updated_at are not in the file and get their defaults."
        );
        assert!(!disabled(window, "import-confirm"));

        // The targets of the dialog. Delimiter is a segmented control, as Type of the connection
        // dialog does.
        let header = f32::from(window.find("import-header").bounds().size.height);
        assert!(header >= 24., "Column names is {header} high");
        let map = window.find(("map", 0usize)).bounds().size;
        assert!(f32::from(map.height) >= 24., "the column choice is {map:?}");
        for id in ["import-choose", "import-dismiss", "import-confirm"] {
            assert_eq!(f32::from(window.find(id).bounds().size.height), 28., "{id}");
        }
    });

    act(cx, window, |window, cx| window.click("import-confirm", cx));
    let done = label_starting(cx, window, "import-done", "Imported 3 rows into orders in ").await;
    assert!(done.ends_with('.'), "{done}");
    act(cx, window, |window, _| {
        assert_eq!(label(window, "import-skipped"), "1 column skipped: note.");
    });
    assert_eq!(
        rows_of(
            &url,
            "select id, customer_id, status, amount, updated_at from orders order by id"
        ),
        [
            ["1", "NULL", "old", "NULL", "later"],
            ["2", "NULL", "paid", "64.5", "later"],
            ["3", "NULL", "pending", "NULL", "later"],
            ["4", "NULL", "paid", "12", "later"],
        ]
    );

    // One entry for the whole file, never the INSERT statements.
    let entries = recorded(cx, 1).await;
    assert_eq!(
        entries[0].sql.as_deref(),
        Some("-- Import orders-2026-12.csv into main.orders · 3 rows")
    );
    assert_eq!(entries[0].status, Status::Ok);
    assert_eq!(entries[0].row_count, Some(3));
    assert_eq!(entries[0].connection_name, "shop");
    let store = cx.update(|cx| cx.global::<History>().store().unwrap());
    assert_eq!(store.search(&HistoryQuery::default()).unwrap().len(), 1);

    // Select Rows opens a tab that selects from the table.
    act(cx, window, |window, cx| {
        window.click("import-select-rows", cx)
    });
    settle(cx, window, "the dialog to close", |window, _| {
        !shows(window, "import-dialog")
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(editor_text(window, cx), "select * from orders;");
    });
}

#[gpui_kit::test]
async fn sqlite_without_a_header_the_columns_go_by_position(cx: &mut TestAppContext) {
    let url = shop();
    let saved = store(&[("shop", &url)]);
    let window = window_on(cx, &saved).await;
    show_table(cx, window, "shop", None, "orders").await;
    let file = csv(
        "no-header.csv",
        b"2,4417,paid,64.50\n3,982,pending,129.50\n",
    );
    open_import(cx, window, "orders", 0, &file).await;
    act(cx, window, |window, _| {
        assert_eq!(window.find("delimiter-comma").selected(), Some(true));
        assert_eq!(window.find("import-header").checked(), Some(false));
        assert_eq!(
            labels(window, "file-column"),
            ["Column 1", "Column 2", "Column 3", "Column 4"]
        );
        assert_eq!(
            labels(window, "map"),
            ["id", "customer_id", "status", "amount"]
        );
        assert_eq!(preview_lines(window), ["1", "2"]);
    });

    // The first row as names: none is a column of orders, so nothing goes anywhere.
    act(cx, window, |window, cx| window.click("import-header", cx));
    let blocked = label_starting(cx, window, "import-blocked", "No column").await;
    assert_eq!(
        blocked,
        "No column of the file goes to a column of orders: choose one above."
    );
    settle(cx, window, "the preview from line 2", |window, _| {
        preview_lines(window) == ["2"]
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(window.find("import-header").checked(), Some(true));
        assert_eq!(
            labels(window, "file-column"),
            ["2", "4417", "paid", "64.50"]
        );
        assert_eq!(labels(window, "map"), ["Skip", "Skip", "Skip", "Skip"]);
        assert!(disabled(window, "import-confirm"));
    });

    // Back to no header: by position again, and Import imports both rows.
    act(cx, window, |window, cx| window.click("import-header", cx));
    settle(cx, window, "the choices by position", |window, _| {
        labels(window, "map") == ["id", "customer_id", "status", "amount"]
    })
    .await;
    act(cx, window, |window, cx| window.click("import-confirm", cx));
    label_starting(cx, window, "import-done", "Imported 2 rows into orders").await;
    assert_eq!(
        rows_of(
            &url,
            "select id, customer_id, status from orders order by id"
        ),
        [
            ["1", "NULL", "old"],
            ["2", "4417", "paid"],
            ["3", "982", "pending"],
        ]
    );
}

#[gpui_kit::test]
async fn sqlite_a_refused_row_stops_at_its_line_and_changes_nothing(cx: &mut TestAppContext) {
    let url = shop();
    let saved = store(&[("shop", &url)]);
    let window = window_on(cx, &saved).await;
    show_table(cx, window, "shop", None, "orders").await;
    let file = csv("bad.csv", b"id,status\n2,paid\n3,paid\n4,\n5,paid\n");
    open_import(cx, window, "orders", 0, &file).await;
    act(cx, window, |window, cx| window.click("import-confirm", cx));
    let failed = label_starting(cx, window, "import-failed", "Import stopped").await;
    assert_eq!(
        failed,
        "Import stopped at line 4. Nothing was imported: orders is unchanged."
    );
    let server = act_read(cx, window, |window| {
        assert_eq!(labels(window, "import-error")[..3], ["4", "status", "NULL"]);
        label(window, ("import-error", 3usize))
    });
    assert!(
        server.contains("NOT NULL constraint failed: orders.status"),
        "{server}"
    );
    assert_eq!(rows_of(&url, "select count(*) from orders"), [["1"]]);

    act(cx, window, |window, cx| {
        window.click("import-copy-error", cx)
    });
    assert_eq!(
        clipboard(cx),
        format!(
            "Import stopped at line 4. Nothing was imported: orders is unchanged.\nLine: 4\n\
             Column: status\nValue: NULL\nServer: {server}"
        )
    );

    let entries = recorded(cx, 1).await;
    assert_eq!(
        entries[0].sql.as_deref(),
        Some("-- Import bad.csv into main.orders")
    );
    assert_eq!(entries[0].status, Status::Error);
    let error = entries[0].error.clone().unwrap_or_default();
    assert!(error.starts_with("line 4, column status"), "{error}");

    // Back keeps what was chosen, so the file can be fixed and imported again.
    std::fs::write(&file, b"id,status\n2,paid\n3,paid\n4,paid\n5,paid\n").unwrap();
    act(cx, window, |window, cx| window.click("import-back", cx));
    settle(cx, window, "the preview again", |window, _| {
        preview_lines(window) == ["2", "3", "4", "5"]
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(window.find("delimiter-comma").selected(), Some(true));
        assert_eq!(window.find("import-header").checked(), Some(true));
        window.click("import-confirm", cx);
    });
    label_starting(cx, window, "import-done", "Imported 4 rows into orders").await;
    assert_eq!(rows_of(&url, "select count(*) from orders"), [["5"]]);
    recorded(cx, 2).await;
}

/// Reads the window once, after a frame.
fn act_read<T>(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    f: impl FnOnce(&Window) -> T,
) -> T {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        f(window)
    })
    .unwrap()
}

#[gpui_kit::test]
async fn sqlite_a_row_of_the_wrong_width_is_never_sent(cx: &mut TestAppContext) {
    let url = shop();
    let saved = store(&[("shop", &url)]);
    let window = window_on(cx, &saved).await;
    show_table(cx, window, "shop", None, "orders").await;
    let file = csv("cells.csv", b"id,status\n2,paid\n3,paid,late\n");
    open_import(cx, window, "orders", 0, &file).await;
    act(cx, window, |window, cx| window.click("import-confirm", cx));
    label_starting(cx, window, "import-failed", "Import stopped at line 3.").await;
    act(cx, window, |window, _| {
        let errors = labels(window, "import-error");
        assert_eq!(errors[0], "3");
        assert_eq!(errors[1], "3 cells, expected 2");
        assert_eq!(errors[errors.len() - 1], "not sent");
    });
    assert_eq!(rows_of(&url, "select count(*) from orders"), [["1"]]);
}

#[gpui_kit::test]
async fn sqlite_what_stops_import_before_it_runs(cx: &mut TestAppContext) {
    let url = shop();
    let saved = store(&[("shop", &url)]);
    let window = window_on(cx, &saved).await;
    show_table(cx, window, "shop", None, "orders").await;

    // A binary column: querydo does not read bytes from text.
    let photos = csv("photos.csv", b"id,photo\n1,abc\n");
    open_import(cx, window, "photos", 0, &photos).await;
    let blocked = label_starting(cx, window, "import-blocked", "photo").await;
    assert_eq!(
        blocked,
        "photo is a binary column (BLOB); querydo does not import into it. Choose Skip for it."
    );
    act(cx, window, |window, cx| {
        assert!(disabled(window, "import-confirm"));
        window.click(("map", 1usize), cx);
    });
    act(cx, window, |window, cx| window.click("map-skip", cx));
    act(cx, window, |window, _| {
        assert!(window.try_find("import-blocked").is_none());
        assert!(!disabled(window, "import-confirm"));
        assert_eq!(label(window, "import-columns-note"), "photo is skipped.");
    });
    act(cx, window, |window, cx| window.click("import-dismiss", cx));
    settle(cx, window, "the dialog to close", |window, _| {
        !shows(window, "import-dialog")
    })
    .await;

    // Two columns of the file into one column of the table.
    let orders = csv("twice.csv", b"id,status,note\n2,paid,x\n");
    open_import(cx, window, "orders", 0, &orders).await;
    act(cx, window, |window, cx| window.click(("map", 2usize), cx));
    act(cx, window, |window, cx| {
        assert!(shows(window, "import-column-menu"));
        // id, customer_id, status…: the columns in the table's order.
        window.click(("map-column", 2usize), cx);
    });
    let blocked = label_starting(cx, window, "import-blocked", "Two").await;
    assert_eq!(
        blocked,
        "Two columns of the file go to status: choose Skip for one of them."
    );
    act(cx, window, |window, cx| {
        assert!(disabled(window, "import-confirm"));
        // Enter does not import either.
        keys(window, &["enter"], cx);
    });
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert!(shows(window, "import-blocked"));
        window.click("import-dismiss", cx);
    });

    // A file that is not UTF-8, and one with nothing in it.
    let latin1 = csv("latin1.csv", b"id,status\n2,caf\xe9\n");
    open_import(cx, window, "orders", 0, &latin1).await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "import-file-hint"), "Not UTF-8");
        assert!(shows(window, "iconv-command"));
        assert!(disabled(window, "import-confirm"));
        window.click("import-dismiss", cx);
    });
    let empty = csv("empty.csv", b"");
    open_import(cx, window, "orders", 0, &empty).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "import-file-hint"), "empty.csv has no rows.");
        assert!(disabled(window, "import-confirm"));
    });
    assert_eq!(rows_of(&url, "select count(*) from orders"), [["1"]]);
    pause(cx).await;
    assert!(
        import_entries(cx).is_empty(),
        "nothing ran, nothing recorded"
    );
}

/// In the smallest window the buttons stay in sight in the preview and after a refused row, and
/// what is between them and the title scrolls.
#[gpui_kit::test]
async fn sqlite_it_fits_the_smallest_window(cx: &mut TestAppContext) {
    let url = shop();
    let saved = store(&[("shop", &url)]);
    let window = window_on(cx, &saved).await;
    show_table(cx, window, "shop", None, "orders").await;
    let lines: String = (2..40).map(|id| format!("{id},paid,x\n")).collect();
    let file = csv(
        "bad.csv",
        format!("id,status,other\n{lines}40,,x\n").as_bytes(),
    );
    open_import(cx, window, "orders", 0, &file).await;
    act(cx, window, |window, _| {
        assert!(shows(window, "import-columns-note"));
        assert!(!disabled(window, "import-confirm"));
    });
    at_each_size(cx, window, |window, cx| {
        fits(
            window,
            "import-dialog",
            &[
                "import-title",
                "import-subtitle",
                "import-dismiss",
                "import-confirm",
            ],
        );
        scrolls(
            window,
            "import-fields",
            "import-file",
            "import-columns-note",
            cx,
        );
    });

    act(cx, window, |window, cx| window.click("import-confirm", cx));
    label_starting(cx, window, "import-failed", "Import stopped").await;
    at_each_size(cx, window, |window, cx| {
        fits(
            window,
            "import-dialog",
            &["import-copy-error", "import-back", "import-close"],
        );
        scrolls(
            window,
            "import-fields",
            "import-failed",
            ("import-error", 3usize),
            cx,
        );
    });
}

#[gpui_kit::test]
async fn sqlite_null_text_and_quoted_cells(cx: &mut TestAppContext) {
    let url = shop();
    let saved = store(&[("shop", &url)]);
    let window = window_on(cx, &saved).await;
    show_table(cx, window, "shop", None, "orders").await;
    let file = csv(
        "nulls.csv",
        b"id|status|amount|created_at\n2|paid|\\N|\"\"\n3|\"two\nlines\"|5|\\N\n",
    );
    open_import(cx, window, "orders", 0, &file).await;
    act(cx, window, |window, cx| {
        assert_eq!(window.find("delimiter-pipe").selected(), Some(true));
        assert_eq!(label(window, ("cell", 2usize)), "\\N");
        // "" is an empty string, not NULL.
        assert_eq!(label(window, ("cell", 3usize)), "");
        fill(window, "import-null", "\\N", cx);
    });
    settle(cx, window, "\\N read as NULL", |window, _| {
        label(window, ("cell", 2usize)) == "NULL"
    })
    .await;
    act(cx, window, |window, cx| {
        // The second record starts on line 3 and ends on line 4.
        assert_eq!(preview_lines(window), ["2", "3"]);
        assert_eq!(label(window, ("cell", 4usize + 3)), "NULL");
        window.click("import-confirm", cx);
    });
    label_starting(cx, window, "import-done", "Imported 2 rows").await;
    assert_eq!(
        rows_of(
            &url,
            "select id, status, amount, coalesce(created_at, 'null') from orders where id > 1 \
             order by id"
        ),
        [["2", "paid", "NULL", ""], ["3", "two\nlines", "5", "null"]]
    );
}

/// Made for these tests and nothing else.
const CANCEL: &str = "qd_desktop_import_cancel";
const COPY: &str = "qd_desktop_import_copy";

fn pg_orders(namespace: &str) {
    build(
        &postgres_url(),
        &format!(
            "drop schema if exists {namespace} cascade;
             create schema {namespace};
             create table {namespace}.orders (id int primary key, status text not null);
             insert into {namespace}.orders values (1, 'old');"
        ),
    );
}

/// `table` locked by a statement of another session until [`Lock::release`]: an import into it
/// waits.
struct Lock {
    thread: JoinHandle<()>,
}

fn lock(table: &str) -> Lock {
    let sql = format!(
        "do $$ begin lock table {table} in access exclusive mode; perform pg_sleep(60); end $$"
    );
    let thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let engine = Engine::with_default_drivers(Settings::default());
            let (config, password) = ConnectionConfig::from_url(&postgres_url()).unwrap();
            let session = engine
                .open(
                    &config,
                    &Secrets::database(password),
                    engine.session_options(),
                )
                .await
                .unwrap();
            let mut run = session.run(&sql).await.unwrap();
            run.load_all();
            let _ = run.finished().await;
            let _ = session.close().await;
        });
    });
    let held = format!(
        "select count(*) from pg_locks where relation = '{table}'::regclass \
         and mode = 'AccessExclusiveLock' and granted"
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while rows_of(&postgres_url(), &held) != [["1"]] {
        assert!(
            Instant::now() < deadline,
            "the lock on {table} was not taken"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    Lock { thread }
}

/// Until a statement of another session waits for `table`: the import is on the server.
async fn waits_for(cx: &mut TestAppContext, table: &str) {
    cx.executor().allow_parking();
    let waiting = format!(
        "select count(*) from pg_locks where relation = '{table}'::regclass and not granted"
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while rows_of(&postgres_url(), &waiting) == [["0"]] {
        assert!(Instant::now() < deadline, "nothing waited for {table}");
        std::thread::sleep(Duration::from_millis(5));
        cx.executor().timer(Duration::from_millis(20)).await;
    }
}

impl Lock {
    fn release(self, table: &str) {
        build(
            &postgres_url(),
            &format!(
                "select pg_cancel_backend(pid) from pg_stat_activity \
                 where query like 'do $$ begin lock table {table} %' and pid <> pg_backend_pid()"
            ),
        );
        self.thread.join().unwrap();
    }
}

#[gpui_kit::test]
async fn postgres_cancel_leaves_the_table_unchanged(cx: &mut TestAppContext) {
    pg_orders(CANCEL);
    let table = format!("{CANCEL}.orders");
    let (saved, _, _) = saved_with_password("pg", &postgres_url());
    let window = window_on(cx, &saved).await;
    show_table(cx, window, "pg", Some(CANCEL), "orders").await;
    let lines: String = (2..=500).map(|n| format!("{n},s{n}\n")).collect();
    let file = csv("waiting.csv", format!("id,status\n{lines}").as_bytes());
    open_import(cx, window, "orders", 0, &file).await;

    let lock = lock(&table);
    act(cx, window, |window, cx| window.click("import-confirm", cx));
    settle(cx, window, "the import to run", |window, _| {
        shows(window, "import-cancel")
    })
    .await;
    waits_for(cx, &table).await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "import-cancel"), "Cancel Import");
        assert!(shows(window, "import-progress"));
        assert!(label(window, "import-sent").ends_with("rows sent"));
        // Esc is Cancel Import while it runs.
        keys(window, &["escape"], cx);
    });
    let cancelled = label_starting(cx, window, "import-cancelled", "Import cancelled").await;
    assert!(cancelled.ends_with("orders is unchanged."), "{cancelled}");
    lock.release(&table);
    assert_eq!(
        rows_of(&postgres_url(), &format!("select count(*) from {table}")),
        [["1"]]
    );
    let entries = recorded(cx, 1).await;
    assert_eq!(entries[0].status, Status::Cancelled);
    assert_eq!(
        entries[0].sql.as_deref(),
        Some(format!("-- Import waiting.csv into {CANCEL}.orders").as_str())
    );
    act(cx, window, |window, cx| {
        assert!(shows(window, "import-cancelled"));
        keys(window, &["enter"], cx);
    });
    settle(cx, window, "the dialog to close", |window, _| {
        !shows(window, "import-dialog")
    })
    .await;
}

#[gpui_kit::test]
async fn postgres_imports_through_copy(cx: &mut TestAppContext) {
    pg_orders(COPY);
    let (saved, _, _) = saved_with_password("pg", &postgres_url());
    let window = window_on(cx, &saved).await;
    show_table(cx, window, "pg", Some(COPY), "orders").await;
    let lines: String = (2..=1001).map(|n| format!("{n},s{n}\n")).collect();
    let file = csv("many.csv", format!("id,status\n{lines}").as_bytes());
    open_import(cx, window, "orders", 0, &file).await;
    act(cx, window, |window, cx| {
        assert_eq!(preview_lines(window).len(), 20, "20 rows of the file");
        window.click("import-confirm", cx);
    });
    label_starting(
        cx,
        window,
        "import-done",
        "Imported 1,000 rows into orders in ",
    )
    .await;
    assert_eq!(
        rows_of(
            &postgres_url(),
            &format!("select count(*), max(status) from {COPY}.orders")
        ),
        [["1001", "s999"]]
    );
    let entries = recorded(cx, 1).await;
    assert_eq!(
        entries[0].sql.as_deref(),
        Some(format!("-- Import many.csv into {COPY}.orders · 1,000 rows").as_str())
    );
    assert_eq!(entries[0].row_count, Some(1000));
}
