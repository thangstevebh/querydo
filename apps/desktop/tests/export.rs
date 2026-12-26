//! Export of one result: where Export… is and when it is off, the dialog and what it says of the
//! rows, the file from memory or from the statement run again, Cancel, a failed write, and the
//! choices kept for next time; the warning of `FLOAT` in 6 digits. SQLite files in the temp
//! directory; the tests named `postgres_` and `mysql_` need the databases of `docker/compose.yml`.
//!
//! The save panel is the test platform's: each export answers it with a path.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, ElementId, TestAppContext, Window};
use qd_core::ConnectionConfig;
use qd_desktop::history::History;
use qd_desktop::sidebar::Connections;
use qd_desktop::workspace::Workspaces;
use qd_engine::SessionOptions;
use qd_store::{AddOptions, HistoryQuery, Prompt};

#[allow(dead_code)]
mod common;

use common::*;

const ORDERS: &str = "create table orders(
         id integer primary key,
         status text not null,
         note text,
         amount real
     );
     insert into orders values
         (1, 'paid', null, 64.5),
         (2, 'pending', '', 129.5),
         (3, 'paid', 'gift wrap', 284.25);";

const BIG: &str = "create table big(id integer primary key, note text);
     with recursive n(i) as (select 1 union all select i + 1 from n where i < 1000)
     insert into big select i, 'n' || i from n;";

fn sqlite_url(name: &str) -> String {
    format!("sqlite://{}", sqlite_file(name).display())
}

#[derive(Default)]
struct Setup {
    history: bool,
    workspace: Option<PathBuf>,
}

/// A connection `name` on `url` and a window with a tab of it.
async fn window_of(
    cx: &mut TestAppContext,
    name: &str,
    url: &str,
    setup: Setup,
) -> AnyWindowHandle {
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
    start(
        cx,
        &saved,
        setup.workspace.map(|dir| Workspaces::open(Some(dir))),
    );
    if setup.history {
        let path = empty_dir().join("history.sqlite");
        cx.update(|cx| cx.set_global(History::open(Some(path))));
    }
    let window = open_window(cx);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    window
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, move |window, cx| window.click(id, cx));
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    act(cx, window, |window, cx| keys(window, &[key], cx));
}

fn check<T>(cx: &mut TestAppContext, window: AnyWindowHandle, f: impl FnOnce(&Window) -> T) -> T {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        f(window)
    })
    .unwrap()
}

fn start_run(cx: &mut TestAppContext, window: AnyWindowHandle, sql: &str) {
    click(cx, window, "editor-area");
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, sql, cx);
    });
    act(cx, window, |window, cx| keys(window, &["cmd-enter"], cx));
}

async fn run(cx: &mut TestAppContext, window: AnyWindowHandle, sql: &str) {
    start_run(cx, window, sql);
    run_ended(cx, window).await;
}

async fn asks(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| shows(window, id)).await;
}

async fn closed(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| !shows(window, id)).await;
}

fn disabled(window: &Window, id: &'static str) -> bool {
    window.find(id).disabled() == Some(true)
}

/// Export… of the footer, then the dialog.
async fn open_dialog(cx: &mut TestAppContext, window: AnyWindowHandle) {
    click(cx, window, "footer-export");
    asks(cx, window, "export-dialog").await;
}

/// `Enter` in the dialog, then the save panel answers `path`; gives the folder the panel opened
/// in.
async fn choose(cx: &mut TestAppContext, window: AnyWindowHandle, path: &Path) -> PathBuf {
    press(cx, window, "enter");
    closed(cx, window, "export-dialog").await;
    assert!(cx.did_prompt_for_new_path(), "the save panel opens");
    let path = path.to_owned();
    let mut opened = PathBuf::new();
    cx.simulate_new_path_selection(|dir| {
        opened = dir.to_owned();
        Some(path)
    });
    opened
}

/// What Messages says when the export ends.
async fn ended(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str) -> String {
    let text = label_starting(cx, window, "messages-notice", start).await;
    run_ended(cx, window).await;
    text
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn tab_title(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    cx.update_window(window, |_, window, cx| {
        let main = main_window(window, cx);
        main.read(cx)
            .active_query()
            .unwrap()
            .read(cx)
            .title()
            .to_string()
    })
    .unwrap()
}

/// Back from Messages to the last Result tab.
fn to_result(cx: &mut TestAppContext, window: AnyWindowHandle) {
    act(cx, window, |window, cx| {
        let id = result_tab_ids(window).pop().expect("a result tab");
        window.click(id, cx);
    });
}

fn history_len(cx: &mut TestAppContext) -> usize {
    let store = cx.update(|cx| cx.global::<History>().store().unwrap());
    store.search(&HistoryQuery::default()).unwrap().len()
}

async fn history_has(cx: &mut TestAppContext, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while history_len(cx) != n {
        assert!(Instant::now() < deadline, "{} entries", history_len(cx));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Every row loaded is written from memory, in the format and with the options picked; Messages
/// says so with Show in Finder; the choices come back in the next dialog and are kept in
/// `workspace.json`; the save panel opens where the last one was left.
#[gpui_kit::test]
async fn sqlite_export_from_memory_and_the_choices_kept(cx: &mut TestAppContext) {
    let url = sqlite_url("shop.sqlite");
    build(&url, ORDERS);
    let workspace = empty_dir().join("workspace");
    let setup = Setup {
        workspace: Some(workspace.clone()),
        ..Setup::default()
    };
    let window = window_of(cx, "shop", &url, setup).await;
    run(cx, window, "select * from orders order by id").await;
    label_starting(cx, window, "edit-state", "main.orders · editable").await;
    open_dialog(cx, window).await;
    let title = tab_title(cx, window);
    check(cx, window, |window| {
        assert_eq!(label(window, "export-subtitle"), format!("{title} on shop"));
        assert_eq!(
            label(window, "export-source"),
            "All 3 rows are loaded. querydo writes them from memory; the query does not run \
             again."
        );
        assert!(!shows(window, "export-unsaved"));
        assert_eq!(window.find("format-csv").selected(), Some(true));
        assert_eq!(window.find("format-tsv").selected(), Some(false));
        assert!(shows(window, "export-delimiter"));
        assert!(shows(window, "export-bom"));
        assert_eq!(
            label(window, "export-null-hint"),
            "Leave empty to write nothing for NULL."
        );
        assert_eq!(
            window.find("export-null").placeholder().unwrap_or_default(),
            "",
            "an empty field reads as empty, not as a value (21)"
        );
        assert!(!disabled(window, "export-confirm"));
    });
    let out = empty_dir();
    let csv = out.join("orders.csv");
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap();
    assert_eq!(choose(cx, window, &csv).await, home);
    let text = ended(cx, window, "Exported ").await;
    assert!(
        text.starts_with("Exported 3 rows (1 KB) to orders.csv in "),
        "{text}"
    );
    check(cx, window, |window| {
        assert_eq!(
            window.find("messages-tab").selected(),
            Some(true),
            "Messages comes to the front"
        );
        assert!(shows(window, "show-in-finder"));
    });
    assert_eq!(
        read(&csv),
        "id,status,note,amount\n1,paid,,64.5\n2,pending,\"\",129.5\n3,paid,gift wrap,284.25\n"
    );
    assert_eq!(entries(&out), ["orders.csv"]);

    // `Cmd+Shift+E`, from the editor: TSV without the header row.
    to_result(cx, window);
    click(cx, window, "editor-area");
    press(cx, window, "cmd-shift-e");
    asks(cx, window, "export-dialog").await;
    click(cx, window, "format-tsv");
    click(cx, window, "export-header");
    check(cx, window, |window| {
        assert_eq!(window.find("format-tsv").selected(), Some(true));
        assert!(!shows(window, "export-delimiter"));
        assert!(!shows(window, "export-bom"));
        assert!(shows(window, "export-null"));
    });
    let tsv = out.join("orders.tsv");
    assert_eq!(
        choose(cx, window, &tsv).await,
        out,
        "where the last one was left"
    );
    ended(cx, window, "Exported 3 rows (1 KB) to orders.tsv").await;
    assert_eq!(
        read(&tsv),
        "1\tpaid\t\\N\t64.5\n2\tpending\t\t129.5\n3\tpaid\tgift wrap\t284.25\n"
    );

    let index = workspace.join("workspace.json");
    let deadline = Instant::now() + Duration::from_secs(20);
    let kept = loop {
        let json: serde_json::Value = serde_json::from_str(&read(&index)).unwrap();
        if json["export"]["format"] == "tsv" {
            break json["export"].clone();
        }
        assert!(Instant::now() < deadline, "{json}");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(kept["header"], false);
    assert_eq!(kept["tsv_null"], "\\N");

    // The grid's menu: the dialog has the last choices; Esc closes it and nothing is written.
    to_result(cx, window);
    act(cx, window, |window, cx| window.right_click(cell(0, 2), cx));
    click(cx, window, "menu-export");
    asks(cx, window, "export-dialog").await;
    check(cx, window, |window| {
        assert_eq!(window.find("format-tsv").selected(), Some(true));
    });
    press(cx, window, "escape");
    closed(cx, window, "export-dialog").await;
    pause(cx).await;
    assert_eq!(entries(&out), ["orders.csv", "orders.tsv"]);
}

/// A `SELECT` with rows left runs again on the session and writes them all, outside the history;
/// the result read closes and keeps its rows. A statement that writes does not run again: the rows
/// loaded are written.
#[gpui_kit::test]
async fn sqlite_rows_left_run_again_but_not_a_write(cx: &mut TestAppContext) {
    let url = sqlite_url("big.sqlite");
    build(&url, BIG);
    let setup = Setup {
        history: true,
        ..Setup::default()
    };
    let window = window_of(cx, "shop", &url, setup).await;
    run(cx, window, "select * from big order by id").await;
    label_starting(cx, window, "result-rows", "200 rows").await;

    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-source"),
            "200 rows are loaded, and the result has more. Export runs the query again on a new \
             connection to shop and writes every row to the file. You can keep working in this \
             tab. Rows may differ from what you see."
        );
    });
    let out = empty_dir();
    let path = out.join("big.csv");
    choose(cx, window, &path).await;
    let text = ended(cx, window, "Exported 1,000 rows (").await;
    assert!(text.contains(" KB) to big.csv in "), "{text}");
    let text = read(&path);
    assert_eq!(text.lines().count(), 1001);
    assert_eq!(text.lines().nth(1000), Some("1000,n1000"));
    to_result(cx, window);
    check(cx, window, |window| {
        assert!(label(window, "result-rows").starts_with("200 rows"));
        assert!(
            !window
                .try_find("result-message")
                .and_then(|found| found.label().map(str::to_owned))
                .is_some_and(|said| said.starts_with("Closed to export")),
            "on a new connection the result stays open (8c)"
        );
    });
    pause(cx).await;
    assert_eq!(history_len(cx), 0, "the result is still open");

    run(
        cx,
        window,
        "update big set note = note || '!' where id > 0 returning id, note",
    )
    .await;
    label_starting(cx, window, "result-rows", "200 rows").await;
    // The `SELECT` is kept once its result closes, here at the next run.
    history_has(cx, 1).await;
    pause(cx).await;
    assert_eq!(history_len(cx), 1, "the export is not in the history");
    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-source"),
            "This statement changes data, so querydo won't run it again. Export writes the 200 \
             rows loaded."
        );
    });
    let path = out.join("changed.json");
    click(cx, window, "format-jsonl");
    choose(cx, window, &path).await;
    ended(cx, window, "Exported 200 rows (").await;
    let text = read(&path);
    assert_eq!(text.lines().count(), 200);
    assert_eq!(text.lines().next(), Some(r#"{"id":1,"note":"n1!"}"#));
}

/// The file has the values in the database: a cell saved since the read has the value the server
/// stored, a cell not saved the one read; the dialog counts the rows not saved.
#[gpui_kit::test]
async fn sqlite_unsaved_and_saved_cells(cx: &mut TestAppContext) {
    let url = sqlite_url("shop.sqlite");
    build(&url, ORDERS);
    let window = window_of(cx, "shop", &url, Setup::default()).await;
    run(cx, window, "select * from orders order by id").await;
    label_starting(cx, window, "edit-state", "main.orders · editable").await;
    edit(cx, window, 0, 3, "saved", "enter");
    click(cx, window, "review-edits");
    asks(cx, window, "save-dialog").await;
    press(cx, window, "enter");
    label_starting(cx, window, "edit-notice", "Saved ").await;
    run_ended(cx, window).await;
    edit(cx, window, 1, 3, "not saved", "enter");
    edit(cx, window, 2, 2, "lost", "enter");

    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-unsaved"),
            "2 rows have unsaved edits. The file has the values in the database."
        );
    });
    let path = empty_dir().join("orders.json");
    click(cx, window, "format-json");
    choose(cx, window, &path).await;
    ended(cx, window, "Exported 3 rows").await;
    assert_eq!(
        read(&path),
        "[\n{\"id\":1,\"status\":\"paid\",\"note\":\"saved\",\"amount\":64.5},\n\
         {\"id\":2,\"status\":\"pending\",\"note\":\"\",\"amount\":129.5},\n\
         {\"id\":3,\"status\":\"paid\",\"note\":\"gift wrap\",\"amount\":284.25}\n]\n"
    );
    to_result(cx, window);
    check(cx, window, |window| {
        assert_eq!(label(window, cell(1, 3)), "not saved", "the edits stay");
        assert!(shows(window, "edit-bar"));
    });
}

/// The file has the rows the database has: a new row saved is written, a row a save deleted is not;
/// a new row not saved is left out and the dialog says so, and a row marked to delete is still
/// written.
#[gpui_kit::test]
async fn sqlite_new_rows_and_rows_to_delete(cx: &mut TestAppContext) {
    let url = sqlite_url("rows.sqlite");
    build(&url, ORDERS);
    let window = window_of(cx, "shop", &url, Setup::default()).await;
    run(cx, window, "select * from orders order by id").await;
    label_starting(cx, window, "edit-state", "main.orders · editable").await;
    click(cx, window, cell(2, 2));
    press(cx, window, "alt-cmd-i");
    act(cx, window, |window, cx| type_text(window, "kept", cx));
    press(cx, window, "enter");
    click(cx, window, cell(1, 2));
    press(cx, window, "cmd-backspace");
    click(cx, window, "review-edits");
    asks(cx, window, "save-dialog").await;
    press(cx, window, "enter");
    label_starting(cx, window, "edit-notice", "Saved ").await;
    run_ended(cx, window).await;

    click(cx, window, cell(0, 2));
    press(cx, window, "alt-cmd-i");
    act(cx, window, |window, cx| type_text(window, "boxed", cx));
    press(cx, window, "enter");
    click(cx, window, cell(2, 2));
    press(cx, window, "cmd-backspace");
    check(cx, window, |window| {
        assert_eq!(label(window, "edit-bar"), "1 new row · 1 row to delete")
    });

    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-skipped"),
            "1 new row is not saved, so the file leaves it out."
        );
        assert_eq!(
            label(window, "export-unsaved"),
            "1 row has unsaved edits. The file has the values in the database."
        );
    });
    let path = empty_dir().join("orders.jsonl");
    click(cx, window, "format-jsonl");
    choose(cx, window, &path).await;
    ended(cx, window, "Exported 3 rows").await;
    assert_eq!(
        read(&path),
        "{\"id\":1,\"status\":\"paid\",\"note\":null,\"amount\":64.5}\n\
         {\"id\":3,\"status\":\"paid\",\"note\":\"gift wrap\",\"amount\":284.25}\n\
         {\"id\":4,\"status\":\"kept\",\"note\":null,\"amount\":null}\n"
    );
}

/// In the smallest window the buttons stay in sight under every format and message, and the fields
/// scroll between them and the title.
#[gpui_kit::test]
async fn sqlite_it_fits_the_smallest_window(cx: &mut TestAppContext) {
    let url = sqlite_url("shop.sqlite");
    build(&url, ORDERS);
    let window = window_of(cx, "shop", &url, Setup::default()).await;
    run(cx, window, "select * from orders order by id").await;
    label_starting(cx, window, "edit-state", "main.orders · editable").await;
    edit(cx, window, 1, 3, "not saved", "enter");
    open_dialog(cx, window).await;
    for format in [
        "format-csv",
        "format-tsv",
        "format-json",
        "format-jsonl",
        "format-insert",
    ] {
        click(cx, window, format);
        at_each_size(cx, window, |window, cx| {
            assert_eq!(window.find(format).selected(), Some(true));
            fits(
                window,
                "export-dialog",
                &["export-subtitle", "export-dismiss", "export-confirm"],
            );
            scrolls(window, "export-fields", "format-csv", "export-unsaved", cx);
        });
    }
}

/// Double-clicks a cell, types `text` over what it held, then presses `key`.
fn edit(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    row: usize,
    col: usize,
    text: &str,
    key: &str,
) {
    act(cx, window, |window, cx| {
        window.double_click(cell(row, col), cx)
    });
    act(cx, window, |window, cx| type_text(window, text, cx));
    press(cx, window, key);
}

/// Export… is off with no rows and while a statement runs; the dialog refuses a bad delimiter or
/// NULL text and says why; JSON has no options.
#[gpui_kit::test]
async fn sqlite_when_export_is_off_and_bad_options(cx: &mut TestAppContext) {
    let url = sqlite_url("shop.sqlite");
    build(&url, ORDERS);
    let window = window_of(cx, "shop", &url, Setup::default()).await;
    press(cx, window, "cmd-shift-e");
    pause(cx).await;
    check(cx, window, |window| {
        assert!(!shows(window, "export-dialog"), "no result yet")
    });

    run(cx, window, "select * from orders where 0").await;
    check(cx, window, |window| {
        assert!(disabled(window, "footer-export"))
    });
    press(cx, window, "cmd-shift-e");
    pause(cx).await;
    check(cx, window, |window| {
        assert!(!shows(window, "export-dialog"), "no rows")
    });

    run(cx, window, "select * from orders order by id").await;
    check(cx, window, |window| {
        assert!(!disabled(window, "footer-export"))
    });
    act(cx, window, |window, cx| window.right_click(cell(0, 1), cx));
    check(cx, window, |window| {
        assert!(!disabled(window, "menu-export"));
        assert_eq!(label(window, "menu-export"), "Export…");
    });
    press(cx, window, "escape");

    open_dialog(cx, window).await;
    act(cx, window, |window, cx| {
        fill(window, "export-delimiter", "ab", cx)
    });
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-delimiter-problem"),
            "Use one ASCII character other than a double quote."
        );
        assert!(disabled(window, "export-confirm"));
    });
    press(cx, window, "enter");
    pause(cx).await;
    check(cx, window, |window| {
        assert!(shows(window, "export-dialog"), "Enter does nothing")
    });
    assert!(!cx.did_prompt_for_new_path());
    act(cx, window, |window, cx| {
        fill(window, "export-delimiter", "\"", cx)
    });
    check(cx, window, |window| {
        assert!(shows(window, "export-delimiter-problem"))
    });
    act(cx, window, |window, cx| {
        fill(window, "export-delimiter", ";", cx)
    });
    act(cx, window, |window, cx| {
        fill(window, "export-null", "a;b", cx)
    });
    check(cx, window, |window| {
        assert!(!shows(window, "export-delimiter-problem"));
        assert_eq!(
            label(window, "export-null-problem"),
            "The NULL text cannot hold the delimiter, a double quote or a line break."
        );
        assert!(!shows(window, "export-null-hint"));
        assert!(disabled(window, "export-confirm"));
    });
    click(cx, window, "format-tsv");
    check(cx, window, |window| {
        assert!(!shows(window, "export-null-problem"), "TSV has its own");
        assert!(!disabled(window, "export-confirm"));
    });
    click(cx, window, "format-json");
    check(cx, window, |window| {
        assert!(!shows(window, "export-delimiter"));
        assert!(!shows(window, "export-null"));
        assert!(!shows(window, "export-header"));
        assert!(!disabled(window, "export-confirm"));
    });
    click(cx, window, "export-dismiss");
    closed(cx, window, "export-dialog").await;
}

/// A folder that can't be written: Messages says why, the old file stays, and nothing is left
/// beside it.
#[gpui_kit::test]
async fn sqlite_a_failed_write_keeps_the_old_file(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    let url = sqlite_url("shop.sqlite");
    build(&url, ORDERS);
    let window = window_of(cx, "shop", &url, Setup::default()).await;
    run(cx, window, "select * from orders order by id").await;
    let out = empty_dir();
    let path = out.join("orders.csv");
    std::fs::write(&path, "old").unwrap();
    std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o555)).unwrap();
    open_dialog(cx, window).await;
    choose(cx, window, &path).await;
    let text = ended(cx, window, "Export failed: ").await;
    std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        text,
        "Export failed: Permission denied. orders.csv was not written."
    );
    assert_eq!(read(&path), "old");
    assert_eq!(entries(&out), ["orders.csv"]);
    check(cx, window, |window| {
        assert!(!shows(window, "show-in-finder"));
        assert!(shows(window, "messages-error"), "the red dot of Messages")
    });
}

/// Inside an open transaction the statement runs again in it and sees what is not committed; Cancel
/// stops the export on the server, Run is off until then, and the old file stays.
#[gpui_kit::test]
async fn postgres_run_again_in_the_transaction_and_cancel(cx: &mut TestAppContext) {
    let pg = postgres_url();
    build(
        &pg,
        "drop table if exists qd_desktop_export;
         create table qd_desktop_export(id int primary key, note text);
         insert into qd_desktop_export select i, 'n' || i from generate_series(1, 1000) i;",
    );
    let window = window_of(cx, "pg", &pg, Setup::default()).await;
    run(cx, window, "begin").await;
    run(
        cx,
        window,
        "insert into qd_desktop_export values (1001, 'mine')",
    )
    .await;
    run(cx, window, "select * from qd_desktop_export order by id").await;
    label_starting(cx, window, "result-rows", "200 rows").await;
    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-source"),
            "200 rows are loaded, and the result has more. Export runs the query again inside \
             the open transaction on pg. Run waits until the export ends."
        );
    });
    let out = empty_dir();
    let path = out.join("qd_desktop_export.csv");
    choose(cx, window, &path).await;
    let text = ended(cx, window, "Exported 1,001 rows (").await;
    assert!(text.contains(" KB) to qd_desktop_export.csv in "), "{text}");
    assert_eq!(read(&path).lines().last(), Some("1001,mine"));
    label_starting(cx, window, "status-transaction", "Transaction open").await;
    run(cx, window, "rollback").await;

    // The session ran more than reads, so the export runs on it and Run waits. The rows after the
    // 250th wait 30 s on the server: only a cancel there ends it sooner.
    run(
        cx,
        window,
        "select i, repeat('x', 200) as pad from generate_series(1, 1000) i \
         where i <= 250 or (select true from pg_sleep(30))",
    )
    .await;
    label_starting(cx, window, "result-rows", "200 rows").await;
    let slow = out.join("slow.csv");
    std::fs::write(&slow, "old").unwrap();
    open_dialog(cx, window).await;
    choose(cx, window, &slow).await;
    let mut progress = String::new();
    settle(cx, window, "rows written", |window, _| {
        progress = window
            .try_find("export-progress")
            .and_then(|found| found.label().map(str::to_owned))
            .unwrap_or_default();
        progress.starts_with("Exporting to slow.csv · ") && !progress.contains(" · 0 rows · ")
    })
    .await;
    assert!(progress.ends_with(" KB"), "the bytes written: {progress}");
    check(cx, window, |window| {
        assert!(disabled(window, "run"), "Run is off during an export");
        assert_eq!(
            window.find("messages-tab").selected(),
            Some(false),
            "the result stays in view"
        );
    });
    press(cx, window, "cmd-shift-e");
    pause(cx).await;
    check(cx, window, |window| {
        assert!(!shows(window, "export-dialog"), "one export at a time")
    });
    press(cx, window, "cmd-.");
    let text = ended(cx, window, "Export cancelled").await;
    assert!(text.ends_with(" KB). slow.csv was not written."), "{text}");
    assert_eq!(read(&slow), "old");
    assert_eq!(entries(&out), ["qd_desktop_export.csv", "slow.csv"]);
    build(&pg, "drop table qd_desktop_export");
}

/// The session that read the result dropped: the export run again fails and says so; on the next
/// session the statement does not run again, and the rows loaded are written.
#[gpui_kit::test]
async fn postgres_a_lost_session_writes_the_rows_loaded(cx: &mut TestAppContext) {
    let pg = postgres_url();
    let window = window_of(cx, "pg", &pg, Setup::default()).await;
    // More than reads: the export runs again on this session, not on a new one.
    run(cx, window, "set application_name = 'qd export test'").await;
    run(cx, window, "select pg_backend_pid()").await;
    let pid = check(cx, window, |window| label(window, cell(0, 1)));
    run(cx, window, "select i from generate_series(1, 1000) i").await;
    label_starting(cx, window, "result-rows", "200 rows").await;
    build(&pg, &format!("select pg_terminate_backend({pid})"));

    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-source"),
            "200 rows are loaded, and the result has more. This tab's session has run more than \
             reads, such as SET or USE, so Export runs the query again on that session. Run \
             waits until the export ends."
        );
    });
    let out = empty_dir();
    let path = out.join("series.csv");
    choose(cx, window, &path).await;
    let text = ended(cx, window, "Export failed: ").await;
    assert!(text.ends_with(". series.csv was not written."), "{text}");
    assert!(entries(&out).is_empty());

    to_result(cx, window);
    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-source"),
            "The session that read this result is closed, so querydo won't run the query \
             again. Export writes the 200 rows loaded."
        );
    });
    choose(cx, window, &path).await;
    ended(cx, window, "Exported 200 rows (").await;
    assert_eq!(read(&path).lines().count(), 201);
}

/// A result read on a session that has since been replaced (the connection was edited, then Run
/// Again of another result opened a new one) is not run again on the new session, which may be
/// another server or see other rows.
#[gpui_kit::test]
async fn postgres_a_result_of_an_earlier_session_is_not_run_again(cx: &mut TestAppContext) {
    let pg = postgres_url();
    let window = window_of(cx, "pg", &pg, Setup::default()).await;
    click(cx, window, "editor-area");
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(
            window,
            "select i from generate_series(1, 1000) i;\nselect pg_backend_pid();",
            cx,
        );
        keys(window, &["cmd-shift-enter"], cx);
    });
    run_ended(cx, window).await;
    let first = check(cx, window, |window| {
        assert_eq!(result_tabs(window), ["Result 1", "Result 2"]);
        label(window, cell(0, 1))
    });
    act(cx, window, |window, cx| {
        let id = result_tab(window, "Result 1");
        window.click(id, cx);
    });
    label_starting(cx, window, "result-rows", "200 rows").await;
    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert!(
            label(window, "export-source")
                .contains("Export runs the query again on a new connection to pg"),
            "the session that read it is open"
        );
    });
    press(cx, window, "escape");
    closed(cx, window, "export-dialog").await;

    cx.update_window(window, |_, window, cx| {
        let main = main_window(window, cx);
        let tab = main.read(cx).active_query().unwrap().clone();
        let saved = cx.global::<Connections>().0.list().unwrap().connections[0].clone();
        let again = tab.read(cx).results().slots[1].id;
        let options = SessionOptions {
            idle_close: None,
            confirm: false,
            manual_commit: false,
            idle_rollback: None,
        };
        tab.update(cx, |tab, cx| {
            tab.settings_changed("pg", cx);
            tab.run_again(again, saved, options, window, cx);
        });
    })
    .unwrap();
    run_ended(cx, window).await;
    act(cx, window, |window, cx| {
        let id = result_tab(window, "Result 2");
        window.click(id, cx);
    });
    let second = label_starting(cx, window, cell(0, 1), "").await;
    assert_ne!(first, second, "a new session");
    act(cx, window, |window, cx| {
        let id = result_tab(window, "Result 1");
        window.click(id, cx);
    });
    label_starting(cx, window, "result-rows", "200 rows").await;
    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-source"),
            "The session that read this result is closed, so querydo won't run the query \
             again. Export writes the 200 rows loaded."
        );
    });
    press(cx, window, "escape");
    closed(cx, window, "export-dialog").await;
}

/// The rows after the 250th wait 30 s on the server: an export of it runs until cancelled.
const SLOW: &str = "select i, repeat('x', 200) as pad from generate_series(1, 1000) i \
                    where i <= 250 or (select true from pg_sleep(30))";

/// The export's line under the grid, once it counts some rows.
async fn exporting(cx: &mut TestAppContext, window: AnyWindowHandle, file: &str) -> String {
    let start = format!("Exporting to {file} · ");
    let mut progress = String::new();
    settle(cx, window, "rows written", |window, _| {
        progress = window
            .try_find("export-progress")
            .and_then(|found| found.label().map(str::to_owned))
            .unwrap_or_default();
        progress.starts_with(&start) && !progress.contains(" · 0 rows · ")
    })
    .await;
    progress
}

/// A plain read runs again on a new connection, so the tab runs another statement meanwhile. The
/// result replaced, the progress goes on in the status bar, with its bytes; Export… of the new
/// result is off. Cancel there stops the export: a toast and a line of Messages say so, Messages
/// stays behind, the old file stays.
#[gpui_kit::test]
async fn postgres_a_new_connection_leaves_the_tab_free(cx: &mut TestAppContext) {
    let pg = postgres_url();
    let window = window_of(cx, "pg", &pg, Setup::default()).await;
    run(cx, window, SLOW).await;
    label_starting(cx, window, "result-rows", "200 rows").await;
    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert!(
            label(window, "export-source").contains(" on a new connection to pg "),
            "{}",
            label(window, "export-source")
        );
    });
    let out = empty_dir();
    let slow = out.join("slow.csv");
    std::fs::write(&slow, "old").unwrap();
    choose(cx, window, &slow).await;
    let progress = exporting(cx, window, "slow.csv").await;
    assert!(progress.ends_with(" KB"), "{progress}");
    check(cx, window, |window| {
        assert!(!disabled(window, "run"), "Run is on");
        assert!(!disabled(window, "cancel"), "Cancel stops the export");
        assert!(
            !shows(window, "status-export"),
            "the line under the grid says it"
        );
    });

    run(cx, window, "select 42 as answer").await;
    label_starting(cx, window, "result-rows", "1 row").await;
    let status = label_starting(cx, window, "status-export", "Exporting to slow.csv · ").await;
    assert!(status.ends_with(" KB"), "{status}");
    check(cx, window, |window| {
        assert_eq!(label(window, cell(0, 1)), "42");
        assert!(!shows(window, "export-progress"));
        assert!(disabled(window, "footer-export"), "one export at a time");
    });
    click(cx, window, "status-export-cancel");
    let toast = label_starting(cx, window, "toast", "Export cancelled after ").await;
    assert!(
        toast.ends_with(" KB). slow.csv was not written."),
        "{toast}"
    );
    export_ended(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(
            window.find("messages-tab").selected(),
            Some(false),
            "the result in view stays in view"
        );
        assert!(!disabled(window, "footer-export"));
        assert!(disabled(window, "cancel"));
    });
    assert_eq!(read(&slow), "old");
    assert_eq!(entries(&out), ["slow.csv"]);
    click(cx, window, "messages-tab");
    check(cx, window, |window| {
        let lines = message_lines(window);
        assert!(
            lines
                .iter()
                .any(|line| line.contains("Export cancelled after ")),
            "{lines:?}"
        );
    });
}

/// A file one export writes is not written by another at the same time: the second does not start
/// and says why; another name works. `Cmd+.` of a tab that runs nothing stops its export.
#[gpui_kit::test]
async fn postgres_one_file_one_export(cx: &mut TestAppContext) {
    let pg = postgres_url();
    let window = window_of(cx, "pg", &pg, Setup::default()).await;
    run(cx, window, SLOW).await;
    label_starting(cx, window, "result-rows", "200 rows").await;
    let out = empty_dir();
    let slow = out.join("slow.csv");
    open_dialog(cx, window).await;
    choose(cx, window, &slow).await;
    exporting(cx, window, "slow.csv").await;
    let first = check(cx, window, |window| {
        tabs(window)[active_tab(window)].clone()
    });

    press(cx, window, "cmd-t");
    run(cx, window, "select i from generate_series(1, 1000) i").await;
    label_starting(cx, window, "result-rows", "200 rows").await;
    open_dialog(cx, window).await;
    choose(cx, window, &slow).await;
    let toast = label_starting(cx, window, "toast", "Another export").await;
    assert_eq!(
        toast,
        "Another export is writing slow.csv. Choose another name, or wait until it ends."
    );
    check(cx, window, |window| {
        assert!(!shows(window, "export-progress"));
        assert!(!disabled(window, "footer-export"));
    });
    let series = out.join("series.csv");
    open_dialog(cx, window).await;
    choose(cx, window, &series).await;
    ended(cx, window, "Exported 1,000 rows (").await;
    assert_eq!(read(&series).lines().count(), 1001);

    act(cx, window, |window, cx| show_tab(window, &first, cx));
    exporting(cx, window, "slow.csv").await;
    press(cx, window, "cmd-.");
    let text = ended(cx, window, "Export cancelled").await;
    assert!(text.ends_with(" slow.csv was not written."), "{text}");
    assert_eq!(entries(&out), ["series.csv"]);
}

/// SQLite in memory runs again on the tab's session, which holds the database; a new connection
/// would open an empty one. Run waits, and the result closes for it.
#[gpui_kit::test]
async fn sqlite_in_memory_runs_again_on_the_tab(cx: &mut TestAppContext) {
    let window = window_of(cx, "scratch", "sqlite::memory:", Setup::default()).await;
    run(
        cx,
        window,
        "create table big as with recursive n(i) as \
         (select 1 union all select i + 1 from n where i < 1000) \
         select i as id, 'n' || i as note from n",
    )
    .await;
    run(cx, window, "select * from big order by id").await;
    label_starting(cx, window, "result-rows", "200 rows").await;
    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-source"),
            "200 rows are loaded, and the result has more. This connection keeps its data in \
             memory, so Export runs the query again on this tab's session. Run waits until the \
             export ends."
        );
    });
    let path = empty_dir().join("big.csv");
    choose(cx, window, &path).await;
    ended(cx, window, "Exported 1,000 rows (").await;
    assert_eq!(read(&path).lines().nth(1000), Some("1000,n1000"));
    to_result(cx, window);
    label_starting(cx, window, "result-message", "Closed to export").await;
}

/// When the new connection does not open, the export runs on the tab's session. The file is gone: a
/// new connection cannot open it, the tab's session still reads it.
#[gpui_kit::test]
async fn sqlite_without_a_new_connection_exports_on_the_tab(cx: &mut TestAppContext) {
    let file = sqlite_file("gone.sqlite");
    let url = format!("sqlite://{}", file.display());
    build(&url, BIG);
    let window = window_of(cx, "shop", &url, Setup::default()).await;
    run(cx, window, "select * from big order by id").await;
    label_starting(cx, window, "result-rows", "200 rows").await;
    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert!(label(window, "export-source").contains(" on a new connection to shop "));
    });
    std::fs::remove_file(&file).unwrap();
    let path = empty_dir().join("big.csv");
    choose(cx, window, &path).await;
    ended(cx, window, "Exported 1,000 rows (").await;
    assert_eq!(read(&path).lines().count(), 1001);
    to_result(cx, window);
    label_starting(cx, window, "result-message", "Closed to export").await;
}

fn hdiutil(args: &[&std::ffi::OsStr]) {
    let status = std::process::Command::new("hdiutil")
        .args(args)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "hdiutil {args:?}");
}

/// Detaches the disk image when the test ends, passed or not.
struct Mounted(PathBuf);

impl Drop for Mounted {
    fn drop(&mut self) {
        let _ = std::process::Command::new("hdiutil")
            .args(["detach".as_ref(), "-force".as_ref(), self.0.as_os_str()])
            .stdout(std::process::Stdio::null())
            .status();
    }
}

/// A full disk says so with the bytes written, and leaves no file behind. Mounts a 20 MB disk image
/// with `hdiutil` (macOS), in the temp folder:
/// `cargo test -p qd-desktop --test export -- --ignored`.
#[gpui_kit::test]
#[ignore = "mounts a disk image with hdiutil"]
async fn sqlite_a_full_disk(cx: &mut TestAppContext) {
    let dir = empty_dir();
    let image = dir.join("full.dmg");
    let mount = dir.join("full");
    hdiutil(&[
        "create".as_ref(),
        "-size".as_ref(),
        "20m".as_ref(),
        "-fs".as_ref(),
        "HFS+".as_ref(),
        "-volname".as_ref(),
        "qdfull".as_ref(),
        image.as_os_str(),
    ]);
    hdiutil(&[
        "attach".as_ref(),
        image.as_os_str(),
        "-mountpoint".as_ref(),
        mount.as_os_str(),
        "-nobrowse".as_ref(),
    ]);
    let _mounted = Mounted(mount.clone());

    let url = sqlite_url("wide.sqlite");
    build(
        &url,
        "create table wide(id integer primary key, body text);
         with recursive n(i) as (select 1 union all select i + 1 from n where i < 100000)
         insert into wide select i, hex(zeroblob(256)) from n;",
    );
    let window = window_of(cx, "shop", &url, Setup::default()).await;
    run(cx, window, "select * from wide order by id").await;
    label_starting(cx, window, "result-rows", "200 rows").await;
    open_dialog(cx, window).await;
    choose(cx, window, &mount.join("wide.csv")).await;
    let text = ended(cx, window, "Export failed: the disk is full after ").await;
    assert!(text.ends_with(" MB. wide.csv was not written."), "{text}");
    let left: Vec<String> = entries(&mount)
        .into_iter()
        .filter(|name| name.contains("wide"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

fn mysql_with(option: &str) -> String {
    let url = mysql_url();
    let joint = if url.contains('?') { '&' } else { '?' };
    format!("{url}{joint}{option}")
}

const ONE_FLOAT: &str = "select cast(0.1234567 as float) as f";

/// With Exact FLOAT values off, a `FLOAT` shows in 6 digits, and Export says the file has them so,
/// from memory or run again on a new connection; a result without one says nothing.
#[gpui_kit::test]
async fn mysql_floats_in_6_digits_are_warned_of(cx: &mut TestAppContext) {
    let url = mysql_with("exact_floats=off");
    let window = window_of(cx, "my", &url, Setup::default()).await;
    run(cx, window, ONE_FLOAT).await;
    check(cx, window, |window| {
        assert_eq!(label(window, cell(0, 1)), "0.123457")
    });
    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-short-floats"),
            "FLOAT columns will have 6 digits: Exact FLOAT values is off for this connection."
        );
    });
    let out = empty_dir();
    let path = out.join("one.csv");
    choose(cx, window, &path).await;
    ended(cx, window, "Exported 1 row (").await;
    assert_eq!(read(&path), "f\n0.123457\n");

    run(cx, window, "select 0.1234567 as d, cast(1 as double) as e").await;
    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert!(!shows(window, "export-short-floats"))
    });
    press(cx, window, "escape");
    closed(cx, window, "export-dialog").await;

    run(
        cx,
        window,
        "with recursive n(i) as (select 1 union all select i + 1 from n where i < 500) \
         select i, cast(i / 7 as float) as f from n",
    )
    .await;
    label_starting(cx, window, "result-rows", "200 rows").await;
    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert!(label(window, "export-source").contains(" on a new connection to my "));
        assert!(shows(window, "export-short-floats"));
    });
}

/// On, as it is at first, a `FLOAT` has every digit in the grid and the file, and Export warns of
/// nothing.
#[gpui_kit::test]
async fn mysql_floats_have_every_digit_by_default(cx: &mut TestAppContext) {
    let window = window_of(cx, "my", &mysql_url(), Setup::default()).await;
    run(cx, window, ONE_FLOAT).await;
    check(cx, window, |window| {
        assert_eq!(label(window, cell(0, 1)), "0.1234567")
    });
    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert!(!shows(window, "export-short-floats"))
    });
    let out = empty_dir();
    let path = out.join("one.csv");
    choose(cx, window, &path).await;
    ended(cx, window, "Exported 1 row (").await;
    assert_eq!(read(&path), "f\n0.1234567\n");
}
