//! The query history and Format SQL, on a SQLite file and the PostgreSQL of `docker/compose.yml`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, ElementId, ScrollDelta, TestAppContext, Window, point, px};
use qd_core::DbKind;
use qd_desktop::history::History;
use qd_store::{
    ConnectionId, Entry, EntryKind, HistoryQuery, HistoryStore, NewEntry, Omitted, SavedConnection,
    Status,
};

#[allow(dead_code)]
mod common;

use common::*;

fn history_file() -> PathBuf {
    empty_dir().join("history.sqlite")
}

fn open_with_history(cx: &mut TestAppContext, saved: &Saved, path: PathBuf) -> AnyWindowHandle {
    start(cx, saved, None);
    cx.update(|cx| cx.set_global(History::open(Some(path))));
    open_window(cx)
}

fn history_store(cx: &mut TestAppContext) -> Arc<HistoryStore> {
    cx.update(|cx| cx.global::<History>().store().unwrap())
}

/// Newest first.
fn entries(cx: &mut TestAppContext) -> Vec<Entry> {
    history_store(cx).search(&HistoryQuery::default()).unwrap()
}

/// Recording runs on the engine's threads, after the statement ends.
async fn recorded(cx: &mut TestAppContext, count: usize) -> Vec<Entry> {
    cx.executor().allow_parking();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let found = entries(cx);
        if found.len() == count {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {count} entries, there are {}",
            found.len()
        );
        std::thread::sleep(Duration::from_millis(5));
        cx.executor().timer(Duration::from_millis(10)).await;
    }
}

/// A draft on the first connection of the sidebar.
async fn on_connection(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
}

async fn run(cx: &mut TestAppContext, window: AnyWindowHandle, sql: &str, rows: &str) {
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, sql, cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", rows).await;
}

fn entry_row(ix: usize) -> ElementId {
    ("history-entry", ix).into()
}

/// The statements the list shows, as one line each.
fn listed(window: &Window) -> Vec<String> {
    (0..)
        .map_while(|ix| window.try_find(entry_row(ix)))
        .map(|found| found.label().unwrap_or_default().to_owned())
        .collect()
}

async fn lists(cx: &mut TestAppContext, window: AnyWindowHandle, want: &[&str]) {
    let mut shown = Vec::new();
    settle(cx, window, &format!("the list {want:?}"), |window, _| {
        shown = listed(window);
        shown == want
    })
    .await;
}

fn status_message(window: &Window) -> String {
    window
        .try_find("status-message")
        .and_then(|found| found.label().map(str::to_owned))
        .unwrap_or_default()
}

fn new_entry(
    connection: ConnectionId,
    name: &str,
    sql: &str,
    ago: u64,
    status: Status,
    error: Option<&str>,
) -> NewEntry {
    NewEntry {
        connection_id: connection,
        connection_name: name.to_owned(),
        db_kind: DbKind::Sqlite.into(),
        started_at: SystemTime::now() - Duration::from_secs(ago),
        duration: Duration::from_millis(6),
        status,
        row_count: Some(4),
        error: error.map(str::to_owned),
        sql: sql.to_owned(),
        script_run: None,
        kind: EntryKind::Statement,
    }
}

fn sqlite_shop() -> (String, Saved, SavedConnection) {
    let path = sqlite_file("history.db");
    let url = format!("sqlite://{}", path.display());
    build(
        &url,
        "create table t (id integer primary key, name text);
         insert into t (name) values ('a'), ('b'), ('c');",
    );
    let saved = store(&[("shop", &url)]);
    let connection = saved.list().remove(0);
    (url, saved, connection)
}

#[gpui_kit::test]
async fn sqlite_records_each_statement(cx: &mut TestAppContext) {
    let (_, saved, shop) = sqlite_shop();
    let window = open_with_history(cx, &saved, history_file());
    on_connection(cx, window).await;

    run(cx, window, "select * from t", "3 rows").await;
    let found = recorded(cx, 1).await;
    let first = &found[0];
    assert_eq!(first.sql.as_deref(), Some("select * from t"));
    assert_eq!(first.connection_id, shop.id);
    assert_eq!(first.connection_name, "shop");
    assert_eq!(first.db_kind, DbKind::Sqlite);
    assert_eq!(first.status, Status::Ok);
    assert_eq!(first.row_count, Some(3));
    assert_eq!(first.script_run, None);

    act(cx, window, |window, cx| {
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, "select nope from t", cx);
        keys(window, &["cmd-enter"], cx);
    });
    run_ended(cx, window).await;
    let found = recorded(cx, 2).await;
    assert_eq!(found[0].status, Status::Error);
    let error = found[0].error.as_deref().unwrap_or_default();
    assert!(error.contains("no such column: nope"), "{error}");

    // The text of a statement with a password is not kept; the rest of the entry is.
    run(cx, window, "select 'my password' as p", "1 row").await;
    let found = recorded(cx, 3).await;
    assert_eq!(found[0].sql, None);
    assert_eq!(found[0].omitted, Some(Omitted::Password));
    assert_eq!(found[0].row_count, Some(1));

    run(cx, window, "update t set name = 'z' where id < 3", "").await;
    run_ended(cx, window).await;
    let found = recorded(cx, 4).await;
    assert_eq!(found[0].row_count, Some(2));

    // Run Script: one entry per statement, with the same script run.
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, "select 1;\nselect 2;", cx);
        keys(window, &["cmd-shift-enter"], cx);
    });
    run_ended(cx, window).await;
    let found = recorded(cx, 6).await;
    assert_eq!(found[0].sql.as_deref(), Some("select 2"));
    assert_eq!(found[1].sql.as_deref(), Some("select 1"));
    assert!(found[0].script_run.is_some());
    assert_eq!(found[0].script_run, found[1].script_run);
}

/// A result left open for more rows is recorded when it closes, with the rows read so far.
#[gpui_kit::test]
async fn an_open_result_is_recorded_when_it_closes(cx: &mut TestAppContext) {
    let (_, saved, _) = sqlite_shop();
    let window = open_with_history(cx, &saved, history_file());
    on_connection(cx, window).await;

    let many = "with recursive n(i) as (select 1 union all select i + 1 from n where i < 200000) \
                select i from n";
    run(cx, window, many, "").await;
    pause(cx).await;
    assert!(entries(cx).is_empty(), "recorded while still open");

    run(cx, window, "select 1", "1 row").await;
    let found = recorded(cx, 2).await;
    assert_eq!(found[1].sql.as_deref(), Some(many));
    assert_eq!(found[1].status, Status::Ok);
    let rows = found[1].row_count.unwrap_or_default();
    assert!(rows > 0 && rows < 200_000, "{rows}");
}

#[gpui_kit::test]
async fn the_dialog_searches_opens_inserts_and_deletes(cx: &mut TestAppContext) {
    let (_, saved, shop) = sqlite_shop();
    let path = history_file();
    let gone = ConnectionId::new();
    {
        let history = HistoryStore::open(&path).unwrap();
        let shop = shop.id;
        for entry in [
            new_entry(
                shop,
                "shop",
                "select * from orders where total > 100",
                40,
                Status::Ok,
                None,
            ),
            new_entry(
                shop,
                "shop",
                "select * from customers",
                30,
                Status::Ok,
                None,
            ),
            new_entry(
                gone,
                "old-db",
                "delete from orders\n  where id = 1",
                20,
                Status::Error,
                Some("ERROR 42703: column \"x\" does not exist."),
            ),
            new_entry(
                shop,
                "shop",
                "alter user x password 'y'",
                10,
                Status::Ok,
                None,
            ),
        ] {
            history.record(entry).unwrap();
        }
    }
    let window = open_with_history(cx, &saved, path);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;

    act(cx, window, |window, cx| keys(window, &["cmd-y"], cx));
    let all = [
        "Statement not saved: it contains a password.",
        "delete from orders where id = 1",
        "select * from customers",
        "select * from orders where total > 100",
    ];
    lists(cx, window, &all).await;
    act(cx, window, |window, _| {
        assert_eq!(window.find(entry_row(0)).selected(), Some(true));
        // An entry without text can only be deleted.
        assert_eq!(window.find("history-open").disabled(), Some(true));
        assert_eq!(window.find("history-copy").disabled(), Some(true));
        assert_ne!(window.find("history-delete").disabled(), Some(true));
    });

    // The arrows move in the list while the search field has the keys.
    act(cx, window, |window, cx| keys(window, &["down"], cx));
    act(cx, window, |window, _| {
        assert_eq!(window.find(entry_row(1)).selected(), Some(true));
        let detail = label(window, "history-detail");
        assert!(detail.starts_with("old-db · SQLite · Today"), "{detail}");
        assert!(detail.ends_with("· ERROR 42703 · 6 ms"), "{detail}");
    });

    act(cx, window, |window, cx| type_text(window, "ORDERS", cx));
    lists(
        cx,
        window,
        &[
            "delete from orders where id = 1",
            "select * from orders where total > 100",
        ],
    )
    .await;

    act(cx, window, |window, cx| {
        window.click("history-connection", cx)
    });
    act(cx, window, |window, cx| {
        window.click(("filter-saved", 0usize), cx)
    });
    lists(cx, window, &["select * from orders where total > 100"]).await;

    // Enter: Open in New Tab, on the connection of the entry; the dialog closes.
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    act(cx, window, |window, cx| {
        assert!(!shows(window, "history-dialog"));
        assert_eq!(groups(window), ["shop", "No Connection"]);
        assert_eq!(tabs(window), ["Query 2"]);
        assert_eq!(
            editor_text(window, cx),
            "select * from orders where total > 100"
        );
        assert_eq!(
            label(window, "status-connection"),
            "shop SQLite · history.db"
        );
    });

    // The filters stay for the next opening; the search does not.
    act(cx, window, |window, cx| {
        window.click(group(1), cx);
        keys(window, &["cmd-y"], cx)
    });
    lists(
        cx,
        window,
        &[
            "Statement not saved: it contains a password.",
            "select * from customers",
            "select * from orders where total > 100",
        ],
    )
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "history-connection"), "shop");
        window.click(entry_row(1), cx);
    });
    act(cx, window, |window, cx| window.click("history-insert", cx));
    act(cx, window, |window, cx| {
        assert!(!shows(window, "history-dialog"));
        assert_eq!(label(window, tab(active_tab(window))), "Query 1");
        assert_eq!(editor_text(window, cx), "select * from customers");
    });

    // Cmd+Backspace in the list: Delete, without a question.
    act(cx, window, |window, cx| keys(window, &["cmd-y"], cx));
    lists(
        cx,
        window,
        &[
            "Statement not saved: it contains a password.",
            "select * from customers",
            "select * from orders where total > 100",
        ],
    )
    .await;
    act(cx, window, |window, cx| window.click(entry_row(1), cx));
    act(cx, window, |window, cx| {
        keys(window, &["cmd-backspace"], cx)
    });
    lists(
        cx,
        window,
        &[
            "Statement not saved: it contains a password.",
            "select * from orders where total > 100",
        ],
    )
    .await;
    assert_eq!(entries(cx).len(), 3);

    // Clear History… asks first; Enter is Cancel. It clears by the connection filter.
    act(cx, window, |window, _| {
        let left = |id: &'static str| window.find(id).bounds().origin.x;
        assert!(
            left("history-clear") < left("history-delete"),
            "Clear History… stands apart, on the left (18)"
        );
    });
    act(cx, window, |window, cx| window.click("history-clear", cx));
    settle(cx, window, "the question", |window, _| {
        shows(window, "clear-dialog")
    })
    .await;
    act(cx, window, |window, cx| {
        opens_on(window, "clear-dialog", "clear-cancel", &["clear-confirm"]);
        assert!(!has_title_icon(window, "clear-dialog"));
        window.press("tab", cx);
        assert_eq!(
            window
                .within("clear-dialog")
                .find("clear-confirm")
                .focused(),
            Some(true),
            "Tab stays in the question"
        );
        window.press("tab", cx);
        keys(window, &["enter"], cx);
    });
    act(cx, window, |window, _| {
        assert!(!shows(window, "clear-dialog"));
        assert!(shows(window, "history-dialog"));
        assert!(!has_title_icon(window, "history-dialog"));
    });
    assert_eq!(entries(cx).len(), 3);
    act(cx, window, |window, cx| window.click("history-clear", cx));
    settle(cx, window, "the question", |window, _| {
        shows(window, "clear-dialog")
    })
    .await;
    act(cx, window, |window, cx| window.click("clear-confirm", cx));
    label_starting(cx, window, "history-empty", "No statements on shop.").await;
    let left = entries(cx);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].connection_id, gone);

    // A deleted connection is in the filter by its old name; its entry opens a tab that asks for a
    // connection.
    act(cx, window, |window, cx| {
        window.click("history-connection", cx)
    });
    act(cx, window, |window, cx| {
        assert_eq!(label(window, ("filter-deleted", 0usize)), "old-db");
        window.click(("filter-deleted", 0usize), cx);
    });
    lists(cx, window, &["delete from orders where id = 1"]).await;
    act(cx, window, |window, cx| window.click("history-open", cx));
    act(cx, window, |window, cx| {
        assert!(!shows(window, "history-dialog"));
        assert_eq!(
            editor_text(window, cx),
            "delete from orders\n  where id = 1"
        );
        assert_eq!(label(window, "status-connection"), "No connection");
        assert!(shows(window, "deleted-notice"));
    });

    act(cx, window, |window, cx| {
        keys(window, &["cmd-y", "escape"], cx)
    });
    act(cx, window, |window, _| {
        assert!(!shows(window, "history-dialog"))
    });
}

/// The menu opens on typing. Insert at Cursor puts in a whole statement that ends where a table
/// name goes, and opens nothing.
#[gpui_kit::test]
async fn insert_at_cursor_opens_no_suggestions(cx: &mut TestAppContext) {
    let (_, saved, _) = sqlite_shop();
    let window = open_with_history(cx, &saved, history_file());
    on_connection(cx, window).await;
    run(cx, window, "select * from t", "3 rows").await;
    recorded(cx, 1).await;

    // Typed, the same place opens it: the names are read.
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, "select * from t", cx);
    });
    settle(cx, window, "the suggestions", |window, _| {
        shows(window, "suggest-menu")
    })
    .await;
    act(cx, window, |window, cx| {
        keys(window, &["escape", "cmd-a", "backspace"], cx)
    });

    act(cx, window, |window, cx| keys(window, &["cmd-y"], cx));
    lists(cx, window, &["select * from t"]).await;
    act(cx, window, |window, cx| window.click(entry_row(0), cx));
    act(cx, window, |window, cx| window.click("history-insert", cx));
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert!(!shows(window, "history-dialog"));
        assert_eq!(editor_text(window, cx), "select * from t");
        assert!(!shows(window, "suggest-menu"));
    });
}

/// 200 entries a page; scrolling near the end of the list reads the next page.
#[gpui_kit::test]
async fn scrolling_reads_the_next_page(cx: &mut TestAppContext) {
    let (_, saved, shop) = sqlite_shop();
    let path = history_file();
    {
        let history = HistoryStore::open(&path).unwrap();
        for n in 0..230 {
            let sql = format!("select {n}");
            history
                .record(new_entry(shop.id, "shop", &sql, n, Status::Ok, None))
                .unwrap();
        }
    }
    let window = open_with_history(cx, &saved, path);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| keys(window, &["cmd-y"], cx));
    settle(cx, window, "the first entry", |window, _| {
        window.try_find(entry_row(0)).is_some()
    })
    .await;

    let down = ScrollDelta::Pixels(point(px(0.), px(-3000.)));
    let mut last = String::new();
    settle(
        cx,
        window,
        "the oldest entry, on the second page",
        |window, cx| {
            window.scroll("history-list", down, cx);
            last = window
                .try_find(entry_row(229))
                .and_then(|found| found.label().map(str::to_owned))
                .unwrap_or_default();
            !last.is_empty()
        },
    )
    .await;
    assert_eq!(last, "select 229");
    act(cx, window, |window, _| {
        assert!(window.try_find(entry_row(230)).is_none());
    });
}

/// In the smallest window the buttons stay in sight, the list still goes to its last entry, and an
/// error longer than the pane scrolls with the SQL under it; another entry starts at its top.
#[gpui_kit::test]
async fn it_fits_the_smallest_window(cx: &mut TestAppContext) {
    const BUTTONS: [&str; 6] = [
        "history-clear",
        "history-delete",
        "history-copy",
        "history-insert",
        "history-dismiss",
        "history-open",
    ];
    let (_, saved, shop) = sqlite_shop();
    let path = history_file();
    {
        let history = HistoryStore::open(&path).unwrap();
        let sql = "select *\nfrom t\nwhere id = 1;\n".repeat(20);
        let long = format!("ERROR 42703: {}", "column does not exist, ".repeat(60));
        for n in 0..40 {
            let (status, error) = match n {
                0 => (Status::Error, Some(long.as_str())),
                _ => (Status::Ok, None),
            };
            let entry = new_entry(shop.id, "shop", &sql, n, status, error);
            history.record(entry).unwrap();
        }
    }
    let window = open_with_history(cx, &saved, path);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| keys(window, &["cmd-y"], cx));
    settle(cx, window, "the first entry", |window, _| {
        window.try_find(entry_row(0)).is_some() && shows(window, "history-error")
    })
    .await;
    at_each_size(cx, window, |window, cx| {
        fits(window, "history-dialog", &BUTTONS);
        for id in ["history-search", "history-list", "history-pane"] {
            holds(window, "history-dialog", id);
        }
        if roomy(window) {
            assert_eq!(window.find("history-list").bounds().size.height, px(419.));
            holds(window, "history-pane", "history-detail");
            holds(window, "history-pane", "history-sql");
        }
        for (down, ix) in [(true, 39), (false, 0)] {
            // The list measures its rows as it draws them, so one turn of the wheel is not enough.
            for _ in 0..40 {
                wheel(window, "history-list", down, cx);
                if window.try_find(entry_row(ix)).is_some() {
                    break;
                }
            }
            wheel(window, "history-list", down, cx);
            holds(window, "history-list", entry_row(ix));
        }
        wheel(window, "history-pane", true, cx);
        holds(window, "history-pane", "history-sql");
        keys(window, &["down"], cx);
        assert!(!shows(window, "history-error"));
        holds(window, "history-pane", "history-detail");
        holds(window, "history-pane", "history-sql");
        keys(window, &["up"], cx);
        window.render_frame(cx);
        holds(window, "history-pane", "history-detail");
    });
    act(cx, window, |window, cx| window.click("history-clear", cx));
    settle(cx, window, "the question", |window, _| {
        shows(window, "clear-dialog")
    })
    .await;
    at_each_size(cx, window, |window, _| {
        for id in ["clear-dialog", "clear-confirm", "clear-cancel"] {
            holds(window, "history-dialog", id);
        }
    });
}

#[gpui_kit::test]
async fn an_empty_history_says_so(cx: &mut TestAppContext) {
    let (_, saved, _) = sqlite_shop();
    let window = open_with_history(cx, &saved, history_file());
    act(cx, window, |window, cx| keys(window, &["cmd-y"], cx));
    label_starting(
        cx,
        window,
        "history-empty",
        "No statements yet.\nStatements you run in querydo appear here.",
    )
    .await;
    act(cx, window, |window, cx| {
        window.click("history-period", cx);
    });
    act(cx, window, |window, cx| window.click("period-week", cx));
    label_starting(
        cx,
        window,
        "history-empty",
        "No statements in the last 7 days.",
    )
    .await;
    act(cx, window, |window, cx| window.click("search-any-time", cx));
    label_starting(cx, window, "history-empty", "No statements yet.").await;
}

/// Cancel closes History and opens nothing: `Esc` is not the only way out (owner, 2026-12-04).
#[gpui_kit::test]
async fn cancel_closes_the_history(cx: &mut TestAppContext) {
    let (_, saved, shop) = sqlite_shop();
    let path = history_file();
    HistoryStore::open(&path)
        .unwrap()
        .record(new_entry(
            shop.id,
            "shop",
            "select * from customers",
            10,
            Status::Ok,
            None,
        ))
        .unwrap();
    let window = open_with_history(cx, &saved, path);
    let mut before = Vec::new();
    act(cx, window, |window, _| before = tabs(window));
    act(cx, window, |window, cx| keys(window, &["cmd-y"], cx));
    lists(cx, window, &["select * from customers"]).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "history-dismiss"), "Cancel");
        assert_ne!(window.find("history-dismiss").disabled(), Some(true));
        let bounds = |id: &'static str| window.find(id).bounds();
        assert_eq!(f32::from(bounds("history-dismiss").size.height), 28.);
        assert!(bounds("history-insert").right() < bounds("history-dismiss").left());
        assert!(
            bounds("history-dismiss").right() < bounds("history-open").left(),
            "next to the button of Enter, as in Export"
        );
    });
    act(cx, window, |window, cx| window.click("history-dismiss", cx));
    settle(cx, window, "History to close", |window, _| {
        !shows(window, "history-dialog")
    })
    .await;
    act(cx, window, |window, _| assert_eq!(tabs(window), before));

    // With nothing to open, Cancel is still there.
    let empty = open_with_history(cx, &saved, history_file());
    act(cx, empty, |window, cx| keys(window, &["cmd-y"], cx));
    label_starting(cx, empty, "history-empty", "No statements yet.").await;
    act(cx, empty, |window, _| {
        assert_eq!(window.find("history-open").disabled(), Some(true));
        assert_ne!(window.find("history-dismiss").disabled(), Some(true));
    });
    act(cx, empty, |window, cx| window.click("history-dismiss", cx));
    settle(cx, empty, "History to close", |window, _| {
        !shows(window, "history-dialog")
    })
    .await;
}

/// The third pick lists the imports apart from the statements; its menu opens leftwards, inside the
/// dialog.
#[gpui_kit::test]
async fn the_kind_pick_lists_imports_apart(cx: &mut TestAppContext) {
    let (_, saved, shop) = sqlite_shop();
    let path = history_file();
    {
        let history = HistoryStore::open(&path).unwrap();
        let statement = new_entry(shop.id, "shop", "select 1", 30, Status::Ok, None);
        history.record(statement).unwrap();
        let mut import = new_entry(
            shop.id,
            "shop",
            "-- Import orders.csv into main.t · 4 rows",
            20,
            Status::Ok,
            None,
        );
        import.kind = EntryKind::Import;
        history.record(import).unwrap();
    }
    let window = open_with_history(cx, &saved, path);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| keys(window, &["cmd-y"], cx));
    lists(
        cx,
        window,
        &["-- Import orders.csv into main.t · 4 rows", "select 1"],
    )
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "history-kind"), "All Entries");
        window.click("history-kind", cx);
    });
    act(cx, window, |window, cx| {
        let pick = window.find("history-kind").bounds();
        let menu = window.find("kind-imports").bounds();
        let dialog = window.find("history-dialog").bounds();
        assert!(menu.right() <= pick.right(), "{menu:?} under {pick:?}");
        assert!(menu.right() <= dialog.right(), "{menu:?} in {dialog:?}");
        window.click("kind-imports", cx);
    });
    lists(cx, window, &["-- Import orders.csv into main.t · 4 rows"]).await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "history-kind"), "Imports");
        window.click("history-kind", cx);
    });
    act(cx, window, |window, cx| window.click("kind-statements", cx));
    lists(cx, window, &["select 1"]).await;

    // A search with no import says so.
    act(cx, window, |window, cx| window.click("history-kind", cx));
    act(cx, window, |window, cx| window.click("kind-imports", cx));
    act(cx, window, |window, cx| window.click("history-search", cx));
    act(cx, window, |window, cx| type_text(window, "zzz", cx));
    label_starting(cx, window, "history-empty", "No imports match \"zzz\".").await;
}

/// A history that does not open says so once, and the dialog says why.
#[gpui_kit::test]
async fn a_broken_history_file_is_reported(cx: &mut TestAppContext) {
    let (_, saved, _) = sqlite_shop();
    let path = history_file();
    std::fs::write(&path, vec![0x5a_u8; 4096]).unwrap();
    let window = open_with_history(cx, &saved, path.clone());
    act(cx, window, |window, _| {
        let text = status_message(window);
        assert!(text.starts_with("History is not being saved: "), "{text}");
    });
    on_connection(cx, window).await;
    run(cx, window, "select 1", "1 row").await;
    act(cx, window, |window, cx| keys(window, &["cmd-y"], cx));
    label_starting(cx, window, "history-empty", "History is not available: ").await;
    // The file is left as it was.
    assert_eq!(std::fs::read(&path).unwrap(), vec![0x5a_u8; 4096]);
}

#[gpui_kit::test]
async fn format_is_one_undo_step_and_needs_a_connection(cx: &mut TestAppContext) {
    let (_, saved, _) = sqlite_shop();
    let window = open_with_history(cx, &saved, history_file());

    // The first draft has no connection: formatting follows its database.
    // Each key is its own update, as when typing: the tab sees the edit before Format.
    act(cx, window, |window, cx| {
        type_text(window, "select a,b from t", cx)
    });
    act(cx, window, |window, cx| keys(window, &["shift-alt-f"], cx));
    act(cx, window, |window, cx| {
        assert_eq!(editor_text(window, cx), "select a,b from t");
        assert_eq!(
            status_message(window),
            "Choose a connection first: formatting follows its database."
        );
        type_text(window, " ", cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(status_message(window), "");
    });

    on_connection(cx, window).await;
    act(cx, window, |window, cx| {
        type_text(window, "select 1;\nselect a,b from t where a=1;\n", cx);
        keys(window, &["up"], cx);
    });
    act(cx, window, |window, cx| keys(window, &["shift-alt-f"], cx));
    let formatted = "select 1;\nSELECT a, b\nFROM t\nWHERE a = 1;\n";
    settle(cx, window, "the formatted statement", |window, cx| {
        editor_text(window, cx) == formatted
    })
    .await;
    act(cx, window, |window, cx| {
        // Every statement formatted: no line to say so.
        assert_eq!(status_message(window), "");
        keys(window, &["cmd-z"], cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            editor_text(window, cx),
            "select 1;\nselect a,b from t where a=1;\n"
        );
    });

    // The editor's own menu (7): Format SQL formats the statement at the click.
    act(cx, window, |window, cx| {
        window.right_click("editor-area", cx)
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "editor-menu"));
        window.click("menu-format", cx);
    });
    act(cx, window, |window, _| {
        assert!(!shows(window, "editor-menu"))
    });
    settle(cx, window, "a formatted text", |window, cx| {
        editor_text(window, cx).contains("SELECT")
    })
    .await;
}

/// MySQL keeps the words it does not reserve as written, and a statement that formatting
/// could change is left as is, with a line in the status bar (7).
#[gpui_kit::test]
async fn mysql_format_says_what_it_left(cx: &mut TestAppContext) {
    let saved = store(&[("mysql", &mysql_url())]);
    let window = open_with_history(cx, &saved, history_file());
    on_connection(cx, window).await;
    act(cx, window, |window, cx| {
        type_text(window, "select status, `select`, t.from, name from t", cx)
    });
    act(cx, window, |window, cx| keys(window, &["shift-alt-f"], cx));
    settle(cx, window, "the formatted statement", |window, cx| {
        editor_text(window, cx) == "SELECT status, `select`, t.from, name\nFROM t"
    })
    .await;

    act(cx, window, |window, cx| {
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, "select 1; delimiter x;\nselect 3", cx);
        keys(window, &["cmd-a"], cx);
    });
    act(cx, window, |window, cx| keys(window, &["shift-alt-f"], cx));
    settle(cx, window, "the formatted selection", |window, cx| {
        editor_text(window, cx) == "SELECT 1; delimiter x;\nSELECT 3"
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(
            status_message(window),
            "Formatted 2 of 3 statements. Line 1 was left as is: formatting could change it."
        );
        keys(window, &["right"], cx);
        type_text(window, ";", cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(status_message(window), "")
    });
}

#[gpui_kit::test]
async fn postgres_errors_keep_their_code(cx: &mut TestAppContext) {
    let (saved, _, _) = saved_with_password("pg", &postgres_url());
    let window = open_with_history(cx, &saved, history_file());
    on_connection(cx, window).await;
    act(cx, window, |window, cx| {
        type_text(window, "select nope_qd_history", cx);
        keys(window, &["cmd-enter"], cx);
    });
    run_ended(cx, window).await;
    let found = recorded(cx, 1).await;
    let error = found[0].error.as_deref().unwrap_or_default();
    assert!(error.starts_with("ERROR 42703: "), "{error}");
    assert_eq!(found[0].db_kind, DbKind::Postgres);

    act(cx, window, |window, cx| keys(window, &["cmd-y"], cx));
    lists(cx, window, &["select nope_qd_history"]).await;
    act(cx, window, |window, _| {
        let detail = label(window, "history-detail");
        assert!(detail.contains("· ERROR 42703 · "), "{detail}");
    });
}

/// The first page loads under a spinner. Copy says so at once, over History, and History stays
/// open.
#[gpui_kit::test]
async fn copy_says_so_over_history(cx: &mut TestAppContext) {
    let (_, saved, shop) = sqlite_shop();
    let path = history_file();
    {
        let history = HistoryStore::open(&path).unwrap();
        let entry = new_entry(
            shop.id,
            "shop",
            "select * from orders",
            10,
            Status::Ok,
            None,
        );
        history.record(entry).unwrap();
    }
    let window = open_with_history(cx, &saved, path);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| keys(window, &["cmd-y"], cx));
    act(cx, window, |window, _| {
        assert!(shows(window, "history-loading"), "the first page loads");
        assert_eq!(label(window, "history-loading"), "Loading…");
    });
    lists(cx, window, &["select * from orders"]).await;
    act(cx, window, |window, cx| {
        assert!(!shows(window, "history-loading"));
        window.click("history-copy", cx);
    });
    act(cx, window, |window, _| {
        assert!(shows(window, "history-dialog"), "History stays open");
        assert!(shows(window, "toast"), "over History");
        assert_eq!(label(window, "toast"), "Copied the statement.");
    });
    assert_eq!(clipboard(cx), "select * from orders");
}
