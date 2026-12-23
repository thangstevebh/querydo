//! Saved queries: a new tab is a query kept in the app, closing it never asks, the tree lists the
//! queries of each connection under Queries and the others under No Connection. SQLite files in the
//! temp directory.

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, ElementId, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent,
    PlatformInput, TestAppContext, Window,
};

use qd_desktop::tree::{Line, Note, Row};
use qd_desktop::workspace::{self, Workspaces};
use qd_store::{ConnectionId, QueryStore};

#[allow(dead_code)]
mod common;

use common::*;

fn sqlite_url(name: &str) -> String {
    format!("sqlite://{}", sqlite_file(name).display())
}

fn connections(names: &[&str]) -> Saved {
    let urls: Vec<(String, String)> = names
        .iter()
        .map(|name| (name.to_string(), sqlite_url(&format!("{name}.sqlite"))))
        .collect();
    let pairs: Vec<(&str, &str)> = urls
        .iter()
        .map(|(name, url)| (name.as_str(), url.as_str()))
        .collect();
    store(&pairs)
}

/// A window on a workspace of its own, its saved queries beside it in `<root>/queries`.
async fn start_in(cx: &mut TestAppContext, saved: &Saved) -> (PathBuf, AnyWindowHandle) {
    let root = empty_dir();
    start(
        cx,
        saved,
        Some(Workspaces::open(Some(root.join("workspace")))),
    );
    let window = open_window(cx);
    let rows = saved.list().len();
    if rows > 0 {
        settle(cx, window, "the rows", |window, _| {
            window.try_find(row(rows - 1)).is_some()
        })
        .await;
    }
    cx.run_until_parked();
    (root, window)
}

fn queries_of(cx: &mut TestAppContext) -> Arc<QueryStore> {
    cx.update(|cx| workspace::queries_of(cx))
        .expect("the saved queries")
}

/// Every saved query: its name, its connection and its text, by name.
fn saved_queries(cx: &mut TestAppContext) -> Vec<(String, Option<ConnectionId>, String)> {
    cx.run_until_parked();
    let store = queries_of(cx);
    let mut all: Vec<_> = store
        .list()
        .into_iter()
        .map(|query| {
            let text = store.read_text(query.id).unwrap();
            (query.name, query.connection, text)
        })
        .collect();
    all.sort();
    all
}

fn names(cx: &mut TestAppContext) -> Vec<String> {
    saved_queries(cx)
        .into_iter()
        .map(|(name, ..)| name)
        .collect()
}

fn later(cx: &mut TestAppContext, seconds: f32) {
    cx.executor()
        .advance_clock(Duration::from_secs_f32(seconds));
    cx.run_until_parked();
}

fn toast(window: &Window) -> Option<String> {
    window
        .try_find("toast")
        .filter(|found| found.visible())
        .map(|found| found.label().unwrap_or_default().to_owned())
}

fn rows(window: &Window, cx: &App) -> Vec<Row> {
    main_window(window, cx)
        .read(cx)
        .sidebar()
        .read(cx)
        .rows()
        .to_vec()
}

/// The tree as text: `-` open, `+` closed, then the name and its note. A query's time is left
/// out: [`times`] reads them.
fn outline(window: &Window, cx: &App) -> Vec<String> {
    rows(window, cx)
        .iter()
        .map(|row| {
            let indent = "  ".repeat(row.depth);
            match &row.line {
                Line::Node {
                    name, note, open, ..
                } => {
                    let mark = match open {
                        Some(true) => "- ",
                        Some(false) => "+ ",
                        None => "",
                    };
                    let note = match note {
                        _ if row.key.query().is_some() => String::new(),
                        Note::Count(count) => format!(" ({count})"),
                        Note::Detail(detail) => format!(" : {detail}"),
                        _ => String::new(),
                    };
                    format!("{indent}{mark}{name}{note}")
                }
                Line::NoQueries => format!("{indent}No saved queries."),
                Line::Message(text) => format!("{indent}message: {text}"),
                Line::Error { text, .. } => format!("{indent}error: {text}"),
                Line::Wait(_) => format!("{indent}…"),
                Line::Empty => format!("{indent}No tables or views."),
                Line::NoConnections => format!("{indent}No connections."),
                Line::Nothing(nothing) => format!("{indent}{}", nothing.text()),
                Line::Problem(text) => format!("{indent}problem: {text}"),
            }
        })
        .collect()
}

/// The time at the end of each query's row.
fn times(window: &Window, cx: &App) -> Vec<String> {
    rows(window, cx)
        .iter()
        .filter(|row| row.key.query().is_some())
        .filter_map(|row| match &row.line {
            Line::Node {
                note: Note::Detail(when),
                ..
            } => Some(when.to_string()),
            _ => None,
        })
        .collect()
}

fn tip(window: &Window, cx: &App, name: &str) -> String {
    rows(window, cx)
        .iter()
        .find_map(|row| match &row.line {
            Line::Node {
                name: shown,
                tip: Some(tip),
                ..
            } if &**shown == name && row.key.query().is_some() => Some(tip.to_string()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no query {name:?}"))
}

fn position(window: &Window, cx: &App, name: &str) -> usize {
    rows(window, cx)
        .iter()
        .position(|row| matches!(&row.line, Line::Node { name: shown, .. } if &**shown == name))
        .unwrap_or_else(|| panic!("no row {name:?} in {:#?}", outline(window, cx)))
}

/// The element of the row named `name`; a connection's row has its own.
fn node(window: &Window, cx: &App, name: &str) -> ElementId {
    let rows = rows(window, cx);
    let ix = position(window, cx, name);
    if rows[ix].depth == 0 && rows[ix].key.connection().is_some() {
        let before = rows[..ix]
            .iter()
            .filter(|row| row.depth == 0 && row.key.connection().is_some() && row.is_node())
            .count();
        return row(before);
    }
    ("tree-row", ix).into()
}

/// Opens the closed branch named `name`, the first of that name from the top.
fn open_node(window: &mut Window, name: &str, cx: &mut App) {
    let ix = position(window, cx, name);
    window.click(("tree-toggle", ix), cx);
    window.render_frame(cx);
}

/// Opens the closed branch named `name`, the last of that name.
fn open_last(window: &mut Window, name: &str, cx: &mut App) {
    let ix = rows(window, cx)
        .iter()
        .rposition(|row| matches!(&row.line, Line::Node { name: shown, .. } if &**shown == name))
        .unwrap_or_else(|| panic!("no row {name:?} in {:#?}", outline(window, cx)));
    window.click(("tree-toggle", ix), cx);
    window.render_frame(cx);
}

/// Chooses `item` in the menu of the row named `name`.
fn menu(window: &mut Window, name: &str, item: &'static str, cx: &mut App) {
    let node = node(window, cx, name);
    window.right_click(node, cx);
    window.render_frame(cx);
    window.click(item, cx);
    window.render_frame(cx);
}

/// Waits for a line of the tree to be `line`, trimmed.
async fn tree_shows(cx: &mut TestAppContext, window: AnyWindowHandle, line: &str) {
    settle(cx, window, line, |window, cx| {
        outline(window, cx).iter().any(|shown| shown.trim() == line)
    })
    .await;
}

fn is_time_of_day(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 5
        && bytes[2] == b':'
        && [0, 1, 3, 4].iter().all(|ix| bytes[*ix].is_ascii_digit())
}

#[gpui_kit::test]
async fn a_new_tab_is_a_query_kept_as_it_is_typed(cx: &mut TestAppContext) {
    let (_root, window) = start_in(cx, &store(&[])).await;
    assert_eq!(
        saved_queries(cx),
        [("Query 1".to_owned(), None, String::new())]
    );
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["Query 1"]);
        assert_eq!(
            outline(window, cx),
            Vec::<String>::new(),
            "an empty query is not listed"
        );
        type_text(window, "select 1;", cx);
    });
    later(cx, 0.5);
    assert_eq!(
        saved_queries(cx)[0].2,
        "",
        "not a second after the last key"
    );
    later(cx, 1.);
    assert_eq!(saved_queries(cx)[0].2, "select 1;");
    act(cx, window, |window, cx| {
        assert_eq!(outline(window, cx), ["+ No Connection"]);
        type_text(window, " -- now", cx);
        keys(window, &["cmd-s"], cx);
    });
    cx.run_until_parked();
    act(cx, window, |window, _| {
        assert_eq!(
            toast(window).as_deref(),
            Some("Saved Query 1 in No Connection › Queries.")
        );
    });
    assert!(
        !cx.did_prompt_for_new_path(),
        "⌘S of a query asks for no file"
    );
    assert_eq!(
        saved_queries(cx)[0].2,
        "select 1; -- now",
        "⌘S writes at once"
    );

    act(cx, window, |window, cx| {
        keys(window, &["cmd-t"], cx);
        assert_eq!(tabs(window), ["Query 1", "Query 2"]);
        keys(window, &["cmd-w"], cx);
        assert!(!shows(window, "close-dialog"), "closing never asks");
        assert_eq!(tabs(window), ["Query 1"]);
    });
    assert_eq!(names(cx), ["Query 1"], "an empty query goes with its tab");

    act(cx, window, |window, cx| {
        keys(window, &["cmd-t"], cx);
        assert_eq!(
            tabs(window),
            ["Query 1", "Query 2"],
            "its name is free again"
        );
        type_text(window, "select 2;", cx);
        keys(window, &["cmd-w"], cx);
        assert!(!shows(window, "close-dialog"));
    });
    assert_eq!(
        saved_queries(cx)[1],
        ("Query 2".to_owned(), None, "select 2;".to_owned()),
        "a query with text stays, with what was typed in its last second"
    );
    act(cx, window, |window, cx| {
        keys(window, &["cmd-t"], cx);
        assert_eq!(
            tabs(window),
            ["Query 1", "Query 3"],
            "the number goes past the closed query"
        );
    });
}

#[gpui_kit::test]
async fn the_tree_lists_queries_under_their_connection(cx: &mut TestAppContext) {
    let saved = connections(&["a", "b"]);
    let (_root, window) = start_in(cx, &saved).await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["Query 2"]);
        type_text(window, "\n  select 'a';\nfrom nowhere", cx);
        keys(window, &["cmd-s"], cx);
    });
    cx.run_until_parked();
    act(cx, window, |window, cx| {
        assert_eq!(
            toast(window).as_deref(),
            Some("Saved Query 2 in a › Queries.")
        );
        assert_eq!(
            outline(window, cx),
            ["+ a : SQLite", "+ b : SQLite"],
            "Query 1 is empty: no No Connection"
        );
        open_node(window, "a", cx);
    });
    tree_shows(cx, window, "+ Queries (1)").await;
    act(cx, window, |window, cx| {
        assert_eq!(
            outline(window, cx)[..2],
            ["- a : SQLite", "  + Queries (1)"],
            "the first row under the connection"
        );
        open_node(window, "Queries", cx);
    });
    settle(cx, window, "the first line", |window, cx| {
        tip(window, cx, "Query 2").ends_with("select 'a';")
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(
            outline(window, cx)[..3],
            ["- a : SQLite", "  - Queries (1)", "    Query 2"]
        );
        let times = times(window, cx);
        assert!(is_time_of_day(&times[0]), "{times:?}");
        let tip = tip(window, cx, "Query 2");
        let lines: Vec<&str> = tip.lines().collect();
        assert_eq!(lines.len(), 4, "{tip}");
        assert_eq!(lines[..2], ["Query 2", "a"]);
        assert!(lines[2].starts_with("Changed ") && lines[2].ends_with(&times[0]));
        assert_eq!(lines[3], "select 'a';", "the first line with text");
        open_node(window, "b", cx);
    });
    tree_shows(cx, window, "+ Queries").await;
    act(cx, window, |window, cx| {
        open_last(window, "Queries", cx);
        assert!(
            outline(window, cx).contains(&"    No saved queries.".to_owned()),
            "{:#?}",
            outline(window, cx)
        );
    });

    act(cx, window, |window, cx| {
        show_tab(window, "Query 2", cx);
        keys(window, &["cmd-w"], cx);
    });
    act(cx, window, |window, cx| {
        menu(window, "a", "menu-delete", cx)
    });
    act(cx, window, |window, cx| {
        assert!(
            label(window, "delete-explanation").ends_with(" Its query moves to No Connection."),
            "{}",
            label(window, "delete-explanation")
        );
        window.click("confirm-delete", cx);
    });
    tree_shows(cx, window, "+ No Connection").await;
    act(cx, window, |window, cx| {
        open_node(window, "No Connection", cx);
        open_last(window, "Queries", cx);
        let outline = outline(window, cx);
        let last = outline.len() - 3;
        assert_eq!(
            outline[last..],
            ["- No Connection", "  - Queries (1)", "    Query 2"]
        );
        let tip = tip(window, cx, "Query 2");
        assert_eq!(tip.lines().nth(1), Some("No Connection"));
        let query = node(window, cx, "Query 2");
        window.double_click(query, cx);
    });
    settle(cx, window, "the tab of Query 2", |window, _| {
        tabs(window).contains(&"Query 2".to_owned())
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(open_group(window), "No Connection");
        assert_eq!(tabs(window), ["Query 1", "Query 2"]);
        assert_eq!(editor_text(window, cx), "\n  select 'a';\nfrom nowhere");
        keys(window, &["cmd-1"], cx);
        let query = node(window, cx, "Query 2");
        window.double_click(query, cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            tabs(window),
            ["Query 1", "Query 2"],
            "its tab, not a new one"
        );
        assert_eq!(editor_text(window, cx), "\n  select 'a';\nfrom nowhere");
    });
    assert_eq!(
        saved_queries(cx)[1].1,
        None,
        "a query of a deleted connection keeps none once opened"
    );
}

#[gpui_kit::test]
async fn a_query_is_renamed_on_its_tab_and_in_the_tree(cx: &mut TestAppContext) {
    let (_root, window) = start_in(cx, &store(&[])).await;
    // The field tells of Enter once the update ends: each rename takes an update of its own.
    let rename_tab = |cx: &mut TestAppContext, typed: &str, key: &'static str| {
        act(cx, window, |window, cx| {
            window.double_click(("tab-title", 0usize), cx);
            window.render_frame(cx);
            assert!(window.try_find(("tab-rename-input", 0usize)).is_some());
            type_text(window, typed, cx);
            keys(window, &[key], cx);
        });
        let mut shown = Vec::new();
        act(cx, window, |window, _| {
            assert!(window.try_find(("tab-rename-input", 0usize)).is_none());
            shown = tabs(window);
        });
        shown
    };
    act(cx, window, |window, cx| {
        type_text(window, "select 1;", cx);
        keys(window, &["cmd-s"], cx);
    });
    assert_eq!(
        rename_tab(cx, "  Order 42 items  ", "enter"),
        ["Order 42 items"]
    );
    assert_eq!(names(cx), ["Order 42 items"]);
    assert_eq!(
        rename_tab(cx, "Nope", "escape"),
        ["Order 42 items"],
        "Esc keeps the name"
    );
    assert_eq!(
        rename_tab(cx, "   ", "enter"),
        ["Order 42 items"],
        "nothing left keeps the name"
    );
    act(cx, window, |window, cx| {
        window.double_click(("tab-title", 0usize), cx);
        window.render_frame(cx);
        type_text(window, &"x".repeat(128), cx);
        type_text(window, "y", cx);
        keys(window, &["enter"], cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["x".repeat(128)], "the field stops at 128");
    });
    assert_eq!(names(cx), ["x".repeat(128)]);

    act(cx, window, |window, cx| {
        open_node(window, "No Connection", cx);
        open_node(window, "Queries", cx);
        let name = "x".repeat(128);
        menu(window, &name, "menu-rename-query", cx);
    });
    act(cx, window, |window, cx| {
        let ix = position(window, cx, &"x".repeat(128));
        assert!(window.try_find(("tree-rename-input", ix)).is_some());
        type_text(window, " Weekly ", cx);
        keys(window, &["enter"], cx);
    });
    cx.run_until_parked();
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["Weekly"], "the tab follows the tree");
        assert!(outline(window, cx).contains(&"    Weekly".to_owned()));
        menu(window, "Weekly", "menu-rename-query", cx);
    });
    act(cx, window, |window, cx| {
        type_text(window, "Nope", cx);
        keys(window, &["escape"], cx);
    });
    act(cx, window, |window, cx| {
        let ix = position(window, cx, "Weekly");
        assert!(window.try_find(("tree-rename-input", ix)).is_none());
        assert_eq!(tabs(window), ["Weekly"], "Esc in the tree keeps the name");
        window.double_click(("tab-title", 0usize), cx);
        window.render_frame(cx);
        type_text(window, "Pressed outside", cx);
        window.click("status-connection", cx);
    });
    act(cx, window, |window, cx| {
        assert!(window.try_find(("tab-rename-input", 0usize)).is_none());
        assert_eq!(
            tabs(window),
            ["Pressed outside"],
            "a press where nothing takes the focus keeps the name"
        );
        assert_eq!(editor_text(window, cx), "select 1;");
    });
    cx.run_until_parked();
    act(cx, window, |window, cx| {
        menu(window, "Pressed outside", "menu-rename-query", cx)
    });
    act(cx, window, |window, cx| {
        type_text(window, "From the tree", cx);
        window.click("status-connection", cx);
    });
    cx.run_until_parked();
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["From the tree"]);
        assert!(outline(window, cx).contains(&"    From the tree".to_owned()));
    });
    assert_eq!(names(cx), ["From the tree"]);
}

/// Enter and the arrows are the field's, not the tree's, while a query is renamed there.
#[gpui_kit::test]
async fn renaming_in_the_tree_opens_no_query(cx: &mut TestAppContext) {
    let (_root, window) = start_in(cx, &store(&[])).await;
    act(cx, window, |window, cx| {
        type_text(window, "select 1;", cx);
        keys(window, &["cmd-s", "cmd-t"], cx);
        type_text(window, "select 2;", cx);
        keys(window, &["cmd-s"], cx);
    });
    cx.run_until_parked();
    act(cx, window, |window, cx| {
        open_node(window, "No Connection", cx);
        open_node(window, "Queries", cx);
        menu(window, "Query 1", "menu-rename-query", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(editor_text(window, cx), "select 2;");
        type_text(window, "First", cx);
        keys(window, &["up", "up", "enter"], cx);
    });
    cx.run_until_parked();
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["First", "Query 2"]);
        assert_eq!(active_tab(window), 1, "Enter names it and opens nothing");
        assert_eq!(editor_text(window, cx), "select 2;");
        keys(window, &["enter"], cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            active_tab(window),
            0,
            "the tree has the focus, its row is selected"
        );
        assert_eq!(editor_text(window, cx), "select 1;");
    });
}

/// Tabs shrink to 96 px; the one being renamed keeps its field inside it, off the next one.
#[gpui_kit::test]
async fn the_field_of_a_rename_stays_inside_a_narrow_tab(cx: &mut TestAppContext) {
    let (_root, window) = start_in(cx, &store(&[])).await;
    act(cx, window, |window, cx| {
        for _ in 0..14 {
            keys(window, &["cmd-t"], cx);
        }
        keys(window, &["cmd-5"], cx);
    });
    act(cx, window, |window, cx| {
        window.render_frame(cx);
        let ix = active_tab(window);
        assert_eq!(f32::from(window.find(tab(ix)).bounds().size.width), 96.);
        window.double_click(("tab-title", ix), cx);
        window.render_frame(cx);
        window.render_frame(cx);
        let outer = window.find(tab(ix)).bounds();
        let field = window.find(("tab-rename", ix)).bounds();
        assert!(
            field.left() >= outer.left() && field.right() <= outer.right(),
            "{field:?} in {outer:?}"
        );
        type_text(window, "a", cx);
        keys(window, &["enter"], cx);
    });
    act(cx, window, |window, cx| {
        window.render_frame(cx);
        let ix = active_tab(window);
        assert_eq!(tabs(window)[ix], "a");
        let outer = window.find(tab(ix)).bounds();
        let close = window.find(("close-tab", ix)).bounds();
        assert!(
            f32::from(outer.right() - close.right()) <= 6.,
            "a short name leaves × at the end: {close:?} in {outer:?}"
        );
    });
}

#[gpui_kit::test]
async fn delete_query_asks_first_and_enter_is_cancel(cx: &mut TestAppContext) {
    let (_root, window) = start_in(cx, &store(&[])).await;
    act(cx, window, |window, cx| {
        type_text(window, "select 1;", cx);
        keys(window, &["cmd-s"], cx);
    });
    cx.run_until_parked();
    act(cx, window, |window, cx| {
        open_node(window, "No Connection", cx);
        open_node(window, "Queries", cx);
        menu(window, "Query 1", "menu-delete-query", cx);
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "delete-query-dialog"));
        let facts = label(window, "delete-query-facts");
        assert!(
            facts.starts_with("Connection No Connection, Changed "),
            "{facts}"
        );
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(!shows(window, "delete-query-dialog"), "Enter is Cancel");
        assert_eq!(tabs(window), ["Query 1"]);
    });
    assert_eq!(names(cx), ["Query 1"]);

    act(cx, window, |window, cx| {
        menu(window, "Query 1", "menu-delete-query", cx)
    });
    act(cx, window, |window, cx| {
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(!shows(window, "delete-query-dialog"));
        menu(window, "Query 1", "menu-delete-query", cx);
    });
    act(cx, window, |window, cx| {
        window.click("confirm-delete-query", cx)
    });
    cx.run_until_parked();
    act(cx, window, |window, cx| {
        assert!(
            !shows(window, "close-dialog"),
            "its tab closes without asking"
        );
        assert!(
            !tabs(window).contains(&"Query 1".to_owned()),
            "{:?}",
            tabs(window)
        );
        assert!(
            !outline(window, cx).contains(&"    Query 1".to_owned()),
            "{:#?}",
            outline(window, cx)
        );
    });
    assert!(!names(cx).contains(&"Query 1".to_owned()));
}

#[gpui_kit::test]
async fn save_to_file_writes_a_copy_and_remembers_the_folder(cx: &mut TestAppContext) {
    let (_root, window) = start_in(cx, &store(&[])).await;
    let folder = empty_dir();
    act(cx, window, |window, cx| {
        type_text(window, "select 'copy';", cx);
        keys(window, &["cmd-s"], cx);
    });
    cx.run_until_parked();
    act(cx, window, |window, cx| {
        open_node(window, "No Connection", cx);
        open_node(window, "Queries", cx);
        menu(window, "Query 1", "menu-save-to-file", cx);
    });
    assert!(cx.did_prompt_for_new_path());
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let mut asked_in = PathBuf::new();
    cx.simulate_new_path_selection(|dir| {
        asked_in = dir.to_path_buf();
        Some(folder.join("first.sql"))
    });
    cx.run_until_parked();
    assert_eq!(asked_in, home, "the first panel opens in the home folder");
    assert_eq!(
        std::fs::read_to_string(folder.join("first.sql")).unwrap(),
        "select 'copy';"
    );
    act(cx, window, |window, _| {
        assert_eq!(
            toast(window).as_deref(),
            Some("Saved a copy of Query 1 to first.sql.")
        );
        assert_eq!(tabs(window), ["Query 1"], "the tab stays the query");
    });

    act(cx, window, |window, cx| {
        window.click(tab(0), cx);
        type_text(window, " -- edited", cx);
        keys(window, &["cmd-shift-s"], cx);
    });
    assert!(cx.did_prompt_for_new_path(), "⇧⌘S is Save to File…");
    cx.simulate_new_path_selection(|dir| {
        asked_in = dir.to_path_buf();
        Some(folder.join("second.sql"))
    });
    cx.run_until_parked();
    assert_eq!(asked_in, folder, "the panel opens where it was left");
    assert_eq!(
        std::fs::read_to_string(folder.join("second.sql")).unwrap(),
        "select 'copy'; -- edited",
        "what the tab shows, written or not"
    );

    act(cx, window, |window, cx| keys(window, &["cmd-w"], cx));
    cx.run_until_parked();
    act(cx, window, |window, cx| {
        menu(window, "Query 1", "menu-save-to-file", cx)
    });
    cx.run_until_parked();
    assert!(
        cx.did_prompt_for_new_path(),
        "from the file of a query no tab shows"
    );
    cx.simulate_new_path_selection(|_| Some(folder.join("third.sql")));
    cx.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(folder.join("third.sql")).unwrap(),
        "select 'copy'; -- edited"
    );

    act(cx, window, |window, cx| {
        menu(window, "Query 1", "menu-save-to-file", cx)
    });
    cx.run_until_parked();
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    assert_eq!(
        std::fs::read_dir(&folder).unwrap().count(),
        3,
        "Cancel writes nothing"
    );
}

/// Select Rows fills a tab: closed untouched, its query goes; changed or saved, it stays.
#[gpui_kit::test]
async fn a_tab_the_app_filled_and_nobody_touched_goes_on_close(cx: &mut TestAppContext) {
    let path = sqlite_file("shop.db");
    build(
        &format!("sqlite://{}", path.display()),
        "create table orders (id integer primary key);",
    );
    let saved = store(&[("shop", &format!("sqlite://{}", path.display()))]);
    let (_root, window) = start_in(cx, &saved).await;
    act(cx, window, |window, cx| open_node(window, "shop", cx));
    tree_shows(cx, window, "+ orders").await;
    let select_rows = |cx: &mut TestAppContext| {
        act(cx, window, |window, cx| {
            menu(window, "orders", "menu-select-rows", cx)
        });
        act(cx, window, |window, cx| {
            assert_eq!(editor_text(window, cx), "select * from orders;");
        });
    };
    select_rows(cx);
    act(cx, window, |window, cx| keys(window, &["cmd-w"], cx));
    assert!(
        !saved_queries(cx)
            .iter()
            .any(|(_, _, text)| text.contains("orders")),
        "{:?}",
        saved_queries(cx)
    );

    select_rows(cx);
    act(cx, window, |window, cx| {
        type_text(window, " -- mine", cx);
        keys(window, &["cmd-w"], cx);
    });
    select_rows(cx);
    act(cx, window, |window, cx| {
        keys(window, &["cmd-s", "cmd-w"], cx)
    });
    let mut kept: Vec<String> = saved_queries(cx)
        .into_iter()
        .filter(|(_, connection, _)| connection.is_some())
        .map(|(_, _, text)| text)
        .collect();
    kept.sort();
    assert_eq!(
        kept,
        ["select * from orders;", "select * from orders; -- mine"],
        "saved with ⌘S, and changed"
    );
}

#[gpui_kit::test]
async fn the_filter_finds_queries_of_connections_not_connected(cx: &mut TestAppContext) {
    let saved = connections(&["a", "b"]);
    let (_root, window) = start_in(cx, &saved).await;
    act(cx, window, |window, cx| window.double_click(row(1), cx));
    act(cx, window, |window, cx| {
        type_text(window, "select 2;", cx);
        window.double_click(("tab-title", 0usize), cx);
        window.render_frame(cx);
        type_text(window, "Monthly orders", cx);
        keys(window, &["enter", "cmd-s"], cx);
    });
    cx.run_until_parked();
    act(cx, window, |window, cx| {
        window.click(row(0), cx);
        keys(window, &["cmd-f"], cx);
        type_text(window, "orders", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            outline(window, cx),
            ["- b : SQLite", "  - Queries (1)", "    Monthly orders"]
        );
        assert_eq!(label(window, "status-session"), "Not connected");
    });
}

#[gpui_kit::test]
async fn changing_the_tab_connection_moves_its_query(cx: &mut TestAppContext) {
    let saved = connections(&["a", "b"]);
    let ids: Vec<ConnectionId> = saved.list().iter().map(|saved| saved.id).collect();
    let (_root, window) = start_in(cx, &saved).await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, "select 1;", cx);
        keys(window, &["cmd-s"], cx);
    });
    assert_eq!(saved_queries(cx)[1].1, Some(ids[0]));
    act(cx, window, |window, cx| {
        window.click("connection", cx);
        window.render_frame(cx);
        window.click(("pick", 1usize), cx);
    });
    assert_eq!(saved_queries(cx)[1].1, Some(ids[1]));
    act(cx, window, |window, cx| {
        assert_eq!(open_group(window), "b");
        open_node(window, "b", cx);
    });
    tree_shows(cx, window, "+ Queries (1)").await;
}

#[gpui_kit::test]
async fn query_tabs_and_their_names_come_back_after_a_restart(cx: &mut TestAppContext) {
    let saved = connections(&["a"]);
    let (root, window) = start_in(cx, &saved).await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, "select 'a';", cx);
        window.double_click(("tab-title", 0usize), cx);
        window.render_frame(cx);
        type_text(window, "Daily", cx);
        keys(window, &["enter"], cx);
    });
    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        cx.set_global(Workspaces::open(Some(root.join("workspace"))));
    });
    let window = open_window(cx);
    settle(cx, window, "the name of the group", |window, _| {
        groups(window) == ["a", "No Connection"]
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(open_group(window), "a");
        assert_eq!(tabs(window), ["Daily"]);
        assert_eq!(editor_text(window, cx), "select 'a';");
    });
    assert_eq!(names(cx), ["Daily", "Query 1"]);
}

/// Another querydo holds the saved queries, or their list cannot be read: tabs are drafts as
/// before, closing one with text asks, and the Queries branch says why.
#[gpui_kit::test]
async fn without_the_saved_queries_tabs_are_drafts(cx: &mut TestAppContext) {
    let saved = connections(&["a"]);
    let root = empty_dir();
    let held = QueryStore::open(root.join("queries")).unwrap();
    start(
        cx,
        &saved,
        Some(Workspaces::open(Some(root.join("workspace")))),
    );
    let window = open_window(cx);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        type_text(window, "select 1;", cx);
        keys(window, &["cmd-w"], cx);
        assert!(shows(window, "close-dialog"), "a draft with text asks");
        keys(window, &["escape"], cx);
        open_node(window, "a", cx);
    });
    tree_shows(cx, window, "+ Queries").await;
    act(cx, window, |window, cx| {
        open_node(window, "Queries", cx);
        assert_eq!(
            outline(window, cx)[..3],
            [
                "- a : SQLite",
                "  - Queries",
                "    message: The saved queries are open in another querydo window."
            ]
        );
    });
    drop(held);

    let root = empty_dir();
    std::fs::create_dir_all(root.join("queries")).unwrap();
    std::fs::write(root.join("queries/queries.json"), "{ broken").unwrap();
    let opened = Workspaces::open(Some(root.join("workspace")));
    assert!(opened.workspace.is_some());
    assert!(workspace_problem(&opened).starts_with("Could not read the saved queries: "));
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        cx.set_global(opened);
    });
    let window = open_window(cx);
    act(cx, window, |window, cx| {
        type_text(window, "select 2;", cx);
        keys(window, &["cmd-t", "cmd-w"], cx);
        assert!(!shows(window, "close-dialog"), "an empty draft closes");
    });
    cx.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(root.join("queries/queries.json")).unwrap(),
        "{ broken",
        "the list is left as it was"
    );
}

fn workspace_problem(opened: &Workspaces) -> String {
    opened.queries_problem.clone().unwrap_or_default()
}

/// A write that fails says so in the status bar, until one works.
#[gpui_kit::test]
async fn a_failed_write_shows_until_one_works(cx: &mut TestAppContext) {
    let (root, window) = start_in(cx, &store(&[])).await;
    let folder = root.join("queries");
    let permissions = |mode: u32| {
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    permissions(0o555);
    act(cx, window, |window, cx| type_text(window, "select 1;", cx));
    later(cx, 2.);
    act(cx, window, |window, _| {
        assert!(
            label(window, "status-message").starts_with("Could not save the queries: "),
            "{}",
            label(window, "status-message")
        );
    });
    permissions(0o755);
    act(cx, window, |window, cx| type_text(window, " -- 2", cx));
    later(cx, 2.);
    act(cx, window, |window, _| {
        assert!(!shows(window, "status-message"), "the next write worked");
    });
    assert_eq!(saved_queries(cx)[0].2, "select 1; -- 2");
}

/// The first click on a tab cut by the edge scrolls it into view, so the second one of a
/// double click may land on a ×, or on the name of another tab: it belongs to the tab of the
/// first.
#[gpui_kit::test]
async fn a_double_click_on_a_tab_cut_by_the_edge_renames_it(cx: &mut TestAppContext) {
    let (_root, window) = start_in(cx, &store(&[])).await;
    act(cx, window, |window, cx| {
        for _ in 0..14 {
            keys(window, &["cmd-t"], cx);
        }
        keys(window, &["cmd-1"], cx);
    });
    let second_click = |window: &mut Window, at: ElementId, cx: &mut App| {
        let position = window.find(at).bounds().center();
        let (button, modifiers, click_count) = (MouseButton::Left, Modifiers::default(), 2);
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button,
                position,
                modifiers,
                click_count,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button,
                position,
                modifiers,
                click_count,
            }),
            cx,
        );
        window.render_frame(cx);
    };
    act(cx, window, |window, cx| {
        let count = tabs(window).len();
        window.click(tab(4), cx);
        window.render_frame(cx);
        second_click(window, ("close-tab", 4usize).into(), cx);
        assert_eq!(tabs(window).len(), count, "the tab stays open");
        assert!(window.try_find(("tab-rename", 4usize)).is_some());
        keys(window, &["escape"], cx);
    });
    act(cx, window, |window, cx| {
        window.click(tab(5), cx);
        window.render_frame(cx);
        second_click(window, ("tab-title", 6usize).into(), cx);
        assert!(window.try_find(("tab-rename", 5usize)).is_some());
        assert!(window.try_find(("tab-rename", 6usize)).is_none());
        keys(window, &["escape"], cx);
    });
    act(cx, window, |window, cx| {
        let count = tabs(window).len();
        window.click(("close-tab", 5usize), cx);
        window.render_frame(cx);
        second_click(window, ("close-tab", 5usize).into(), cx);
        assert_eq!(tabs(window).len(), count - 2, "quick clicks on × close two");
    });
}
