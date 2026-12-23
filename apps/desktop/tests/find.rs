//! Find and Replace in the editor.

use std::time::{Duration, Instant};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, ElementId, Entity, Focusable as _, TestAppContext, Window};
use qd_desktop::find_bar::FindBar;

#[allow(dead_code)]
mod common;

use common::*;

/// `status` 8 times, 5 of them as a whole word, one `Status`.
const SQL: &str = "-- Orders whose status changed this week
select o.id,
       o.status,
       c.status   as customer_status,
       h.Status   as last_status,
       h.changed_at
from orders o
join status_history h on h.order_id = o.id
where o.status = 'open'";

fn find_bar(window: &Window, cx: &App) -> Entity<FindBar> {
    main_window(window, cx)
        .read(cx)
        .active_find(cx)
        .expect("the tab has an editor")
}

fn text(window: &Window, cx: &App) -> String {
    main_window(window, cx)
        .read(cx)
        .active_editor(cx)
        .expect("the tab has an editor")
        .read(cx)
        .value()
        .to_string()
}

/// The editor's text, with the cursor at `cursor`.
fn set_text(window: &mut Window, text: &str, cursor: usize, cx: &mut App) {
    let editor = main_window(window, cx)
        .read(cx)
        .active_editor(cx)
        .expect("the tab has an editor");
    editor.update(cx, |editor, cx| {
        editor.set_value(text.to_owned(), window, cx);
        editor.set_selected_range(cursor..cursor, cx);
        editor.focus(window, cx);
    });
    window.render_frame(cx);
}

fn select(window: &mut Window, range: std::ops::Range<usize>, cx: &mut App) {
    let editor = main_window(window, cx)
        .read(cx)
        .active_editor(cx)
        .expect("the tab has an editor");
    editor.update(cx, |editor, cx| editor.set_selected_range(range, cx));
    window.render_frame(cx);
}

fn selection(window: &Window, cx: &App) -> std::ops::Range<usize> {
    main_window(window, cx)
        .read(cx)
        .active_editor(cx)
        .expect("the tab has an editor")
        .read(cx)
        .selected_range()
}

fn editor_focused(window: &Window, cx: &App) -> bool {
    main_window(window, cx)
        .read(cx)
        .active_editor(cx)
        .expect("the tab has an editor")
        .focus_handle(cx)
        .is_focused(window)
}

fn count(window: &Window) -> String {
    window
        .try_find("find-count")
        .and_then(|found| found.label().map(str::to_owned))
        .unwrap_or_default()
}

fn on(window: &Window, id: &'static str) -> bool {
    window.find(id).checked() == Some(true)
}

fn height(window: &Window, id: &'static str) -> f32 {
    f32::from(window.find(id).bounds().size.height)
}

fn width(window: &Window, id: &'static str) -> f32 {
    f32::from(window.find(id).bounds().size.width)
}

/// One key, or a click, then what it does: events between views arrive when an update ends,
/// as between two keys in the app.
fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    act(cx, window, |window, cx| keys(window, &[key], cx));
}

fn typed(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    act(cx, window, |window, cx| type_text(window, text, cx));
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, |window, cx| window.click(id, cx));
}

fn check(cx: &mut TestAppContext, window: AnyWindowHandle, f: impl FnOnce(&mut Window, &mut App)) {
    act(cx, window, f);
}

/// A window with `SQL` in its draft and the find bar open with `query` in it.
fn finding(cx: &mut TestAppContext, query: &str) -> AnyWindowHandle {
    let window = open(cx, &store(&[]));
    act(cx, window, |window, cx| set_text(window, SQL, 0, cx));
    press(cx, window, "cmd-f");
    typed(cx, window, query);
    window
}

fn nth(n: usize) -> std::ops::Range<usize> {
    let at = SQL.to_lowercase().match_indices("status").nth(n).unwrap().0;
    at..at + 6
}

#[gpui_kit::test]
async fn the_bar_counts_every_match_and_goes_round(cx: &mut TestAppContext) {
    let window = finding(cx, "status");
    check(cx, window, |window, cx| {
        assert!(shows(window, "find-bar"));
        assert_eq!(count(window), "1 of 8");
        assert_eq!(selection(window, cx), nth(0), "at the first match");
        let bar = find_bar(window, cx);
        assert_eq!(bar.read(cx).painted(cx).len(), 8, "every match tinted");
    });
    press(cx, window, "enter");
    check(cx, window, |window, cx| {
        assert_eq!(count(window), "2 of 8");
        assert_eq!(selection(window, cx), nth(1));
    });
    press(cx, window, "shift-enter");
    press(cx, window, "shift-enter");
    check(cx, window, |window, _| {
        assert_eq!(count(window), "8 of 8", "round from the start to the end");
    });
    press(cx, window, "cmd-g");
    check(cx, window, |window, _| {
        assert_eq!(count(window), "1 of 8", "and from the end to the start");
    });
    press(cx, window, "cmd-shift-g");
    check(cx, window, |window, cx| {
        assert_eq!(count(window), "8 of 8");
        assert_eq!(selection(window, cx), nth(7));
    });
    click(cx, window, "find-previous");
    check(cx, window, |window, _| assert_eq!(count(window), "7 of 8"));
    click(cx, window, "find-next");
    check(cx, window, |window, _| assert_eq!(count(window), "8 of 8"));
}

#[gpui_kit::test]
async fn the_bar_takes_its_room_from_the_editor(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    let mut before = (0., 0.);
    act(cx, window, |window, cx| {
        set_text(window, SQL, 0, cx);
        before = (height(window, "editor-area"), height(window, "editor-pane"));
        assert!(!shows(window, "find-bar"));
    });
    press(cx, window, "cmd-f");
    check(cx, window, |window, _| {
        assert_eq!(height(window, "find-bar"), 46.);
        assert_eq!(width(window, "find-input"), 360.);
        assert_eq!(height(window, "find-input"), 28.);
        assert_eq!(
            height(window, "editor-area"),
            before.0,
            "the results stay put"
        );
        assert_eq!(height(window, "editor-pane"), before.1 - 46.);
        assert_eq!(count(window), "", "no count before a query");
    });
    press(cx, window, "alt-cmd-f");
    check(cx, window, |window, _| {
        assert!(shows(window, "replace-line"));
        assert_eq!(
            height(window, "find-bar"),
            79.,
            "8 + 28 + 6 + 28 + 8 and its line"
        );
        assert_eq!(height(window, "editor-area"), before.0);
    });
    click(cx, window, "find-replace");
    check(cx, window, |window, _| {
        assert!(!shows(window, "replace-line"));
        assert_eq!(height(window, "find-bar"), 46.);
    });
}

#[gpui_kit::test]
async fn escape_closes_the_bar_and_keeps_the_query(cx: &mut TestAppContext) {
    let window = finding(cx, "status");
    press(cx, window, "enter");
    press(cx, window, "escape");
    check(cx, window, |window, cx| {
        assert!(!shows(window, "find-bar"));
        assert!(
            editor_focused(window, cx),
            "the focus goes back to the editor"
        );
        assert_eq!(selection(window, cx), nth(1), "at the match");
        assert!(find_bar(window, cx).read(cx).painted(cx).is_empty());
    });
    press(cx, window, "cmd-g");
    check(cx, window, |window, cx| {
        assert_eq!(
            selection(window, cx),
            nth(2),
            "Find Next with the bar closed"
        );
        assert!(!shows(window, "find-bar"));
    });
    press(cx, window, "cmd-shift-g");
    press(cx, window, "cmd-shift-g");
    check(cx, window, |window, cx| {
        assert_eq!(selection(window, cx), nth(0));
    });
    // The selection is in one line: it goes into the field again.
    press(cx, window, "cmd-f");
    check(cx, window, |window, _| assert_eq!(count(window), "1 of 8"));
    click(cx, window, "find-close");
    check(cx, window, |window, cx| {
        assert!(!shows(window, "find-bar"));
        assert!(editor_focused(window, cx));
    });
}

#[gpui_kit::test]
async fn options_narrow_the_matches(cx: &mut TestAppContext) {
    let window = finding(cx, "status");
    click(cx, window, "find-case");
    check(cx, window, |window, _| {
        assert!(on(window, "find-case"));
        assert_eq!(count(window), "1 of 7", "not Status");
    });
    click(cx, window, "find-word");
    check(cx, window, |window, _| {
        assert!(on(window, "find-word"));
        assert_eq!(count(window), "1 of 4");
    });
    click(cx, window, "find-case");
    check(cx, window, |window, _| {
        assert!(!on(window, "find-case"));
        assert_eq!(count(window), "1 of 5");
    });
    click(cx, window, "find-word");
    click(cx, window, "find-regex");
    check(cx, window, |window, cx| {
        assert!(on(window, "find-regex"));
        assert!(!on(window, "find-word"));
        keys(window, &["cmd-a"], cx);
    });
    typed(cx, window, r"(\w+)_status");
    check(cx, window, |window, _| assert_eq!(count(window), "1 of 2"));
}

#[gpui_kit::test]
async fn no_match_and_a_pattern_that_is_not_valid_say_so(cx: &mut TestAppContext) {
    let window = finding(cx, "statsu");
    check(cx, window, |window, _| {
        assert_eq!(count(window), "No results");
        assert_eq!(window.find("find-next").disabled(), Some(true));
        assert_eq!(window.find("find-previous").disabled(), Some(true));
        assert!(!shows(window, "find-error"));
    });
    click(cx, window, "find-regex");
    press(cx, window, "cmd-a");
    typed(cx, window, "(order|item");
    check(cx, window, |window, _| {
        assert_eq!(count(window), "—");
        assert_eq!(
            label(window, "find-error"),
            "The pattern is not valid: a group is not closed."
        );
    });
    typed(cx, window, ")");
    check(cx, window, |window, _| {
        assert!(!shows(window, "find-error"));
        assert_eq!(count(window), "1 of 3", "Orders, orders, order_id");
    });
    // Only places between characters: no match.
    press(cx, window, "cmd-a");
    typed(cx, window, "^");
    check(cx, window, |window, _| {
        assert_eq!(count(window), "No results")
    });
}

#[gpui_kit::test]
async fn replace_takes_the_match_and_goes_on(cx: &mut TestAppContext) {
    let window = finding(cx, "status");
    click(cx, window, "find-word");
    press(cx, window, "alt-cmd-f");
    check(cx, window, |window, _| {
        assert!(shows(window, "replace-line"));
        assert_eq!(count(window), "1 of 5");
    });
    typed(cx, window, "state");
    press(cx, window, "enter");
    check(cx, window, |window, cx| {
        assert_eq!(count(window), "1 of 4");
        let text = text(window, cx);
        assert!(text.starts_with("-- Orders whose state changed"), "{text}");
        let next = nth(1).start - 1..nth(1).end - 1;
        assert_eq!(selection(window, cx), next, "at the next match");
        assert_eq!(&text[selection(window, cx)], "status");
    });
    click(cx, window, "replace-one");
    check(cx, window, |window, cx| {
        assert_eq!(count(window), "1 of 3");
        assert!(text(window, cx).contains("o.state,"));
    });
}

#[gpui_kit::test]
async fn replace_all_is_one_step_of_undo(cx: &mut TestAppContext) {
    let window = finding(cx, "status");
    press(cx, window, "alt-cmd-f");
    typed(cx, window, "state");
    press(cx, window, "alt-cmd-enter");
    check(cx, window, |window, cx| {
        assert_eq!(count(window), "Replaced 8");
        assert_eq!(
            text(window, cx),
            SQL.replace("status", "state").replace("Status", "state")
        );
        assert_eq!(window.find("find-next").disabled(), Some(true));
        assert!(find_bar(window, cx).read(cx).painted(cx).is_empty());
        assert_eq!(selection(window, cx), nth(0).start..nth(0).start);
    });
    // The count stays until the next key.
    typed(cx, window, "s");
    check(cx, window, |window, cx| {
        assert_eq!(count(window), "No results");
        let editor = main_window(window, cx)
            .read(cx)
            .active_editor(cx)
            .expect("the tab has an editor");
        editor.update(cx, |editor, cx| editor.focus(window, cx));
    });
    press(cx, window, "cmd-z");
    check(cx, window, |window, cx| {
        assert_eq!(text(window, cx), SQL, "every match back with one Undo");
        assert_eq!(count(window), "1 of 8");
    });
}

#[gpui_kit::test]
async fn groups_go_into_the_replacement(cx: &mut TestAppContext) {
    let window = finding(cx, "");
    click(cx, window, "find-regex");
    typed(cx, window, r"(\w+)_status");
    press(cx, window, "alt-cmd-f");
    typed(cx, window, "$1_state$$");
    press(cx, window, "alt-cmd-enter");
    check(cx, window, |window, cx| {
        assert_eq!(count(window), "Replaced 2");
        let text = text(window, cx);
        assert!(text.contains("as customer_state$,"), "{text}");
        assert!(text.contains("as last_state$,"), "{text}");
    });
}

/// Without Use Regular Expression, `$1` is what it says.
#[gpui_kit::test]
async fn plain_text_replaces_with_what_it_says(cx: &mut TestAppContext) {
    let window = finding(cx, "_status");
    press(cx, window, "alt-cmd-f");
    typed(cx, window, "$1");
    press(cx, window, "enter");
    check(cx, window, |window, cx| {
        let text = text(window, cx);
        assert!(text.contains("as customer$1,"), "{text}");
    });
}

#[gpui_kit::test]
async fn find_in_selection_keeps_to_the_lines_chosen(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    let lines = SQL.find("select").unwrap()..SQL.find("       h.changed_at").unwrap();
    act(cx, window, |window, cx| {
        set_text(window, SQL, 0, cx);
        select(window, lines.clone(), cx);
    });
    press(cx, window, "cmd-f");
    check(cx, window, |window, _| {
        assert!(
            on(window, "find-in-selection"),
            "more than one line selected"
        );
    });
    typed(cx, window, "status");
    check(cx, window, |window, cx| {
        assert_eq!(count(window), "1 of 5");
        let bar = find_bar(window, cx);
        assert_eq!(bar.read(cx).scope(cx), Some(lines.clone()));
        assert!(
            bar.read(cx)
                .matches()
                .iter()
                .all(|found| lines.start <= found.start && found.end <= lines.end)
        );
    });
    // The selection stays the place to search when the editor goes to a match.
    press(cx, window, "enter");
    press(cx, window, "enter");
    check(cx, window, |window, _| assert_eq!(count(window), "3 of 5"));
    press(cx, window, "alt-cmd-f");
    typed(cx, window, "state");
    press(cx, window, "alt-cmd-enter");
    check(cx, window, |window, cx| {
        assert_eq!(count(window), "Replaced 5");
        let text = text(window, cx);
        assert!(text.starts_with("-- Orders whose status changed"), "{text}");
        assert!(text.ends_with("where o.status = 'open'"), "{text}");
        assert!(text.contains("join status_history"), "{text}");
        assert_eq!(text.matches("state").count(), 5);
        let scope = find_bar(window, cx).read(cx).scope(cx).unwrap();
        assert_eq!(
            scope,
            lines.start..lines.end - 5,
            "the selection follows the edit"
        );
    });
    click(cx, window, "find-in-selection");
    check(cx, window, |window, cx| {
        assert!(!on(window, "find-in-selection"));
        assert_eq!(find_bar(window, cx).read(cx).scope(cx), None);
    });
}

#[gpui_kit::test]
async fn a_selection_in_one_line_goes_into_the_field(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    act(cx, window, |window, cx| {
        set_text(window, SQL, 0, cx);
        let at = SQL.find("orders o").unwrap();
        select(window, at..at + 6, cx);
    });
    press(cx, window, "cmd-f");
    check(cx, window, |window, _| {
        assert!(!on(window, "find-in-selection"));
        assert_eq!(count(window), "2 of 2", "Orders, orders");
    });
    // Typing replaces what went into the field: all of it is selected.
    typed(cx, window, "where");
    check(cx, window, |window, _| assert_eq!(count(window), "1 of 1"));
}

#[gpui_kit::test]
async fn edits_in_the_editor_count_again(cx: &mut TestAppContext) {
    let window = finding(cx, "status");
    check(cx, window, |window, cx| {
        assert_eq!(count(window), "1 of 8");
        let editor = main_window(window, cx)
            .read(cx)
            .active_editor(cx)
            .expect("the tab has an editor");
        editor.update(cx, |editor, cx| {
            editor.set_selected_range(0..0, cx);
            editor.focus(window, cx);
        });
    });
    typed(cx, window, "status ");
    check(cx, window, |window, cx| {
        assert_eq!(count(window), "2 of 9", "the first match after the cursor");
        assert_eq!(find_bar(window, cx).read(cx).painted(cx).len(), 9);
    });
}

#[gpui_kit::test]
async fn every_tab_keeps_its_own_find(cx: &mut TestAppContext) {
    let window = finding(cx, "status");
    press(cx, window, "cmd-t");
    check(cx, window, |window, cx| {
        assert!(!shows(window, "find-bar"), "the new tab's bar is closed");
        set_text(window, "select 1", 0, cx);
    });
    press(cx, window, "cmd-f");
    typed(cx, window, "1");
    check(cx, window, |window, _| assert_eq!(count(window), "1 of 1"));
    press(cx, window, "cmd-1");
    check(cx, window, |window, _| assert_eq!(count(window), "1 of 8"));
}

#[gpui_kit::test]
async fn cmd_f_in_the_tree_is_still_its_filter(cx: &mut TestAppContext) {
    let file = sqlite_file("find-tree.db");
    let saved = store(&[("scratch", &format!("sqlite://{}", file.display()))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    click(cx, window, row(0));
    press(cx, window, "cmd-f");
    check(cx, window, |window, _| {
        assert!(shows(window, "tree-filter"));
        assert!(!shows(window, "find-bar"));
    });
}

/// The tooltips name the buttons and their keys.
#[gpui_kit::test]
async fn the_buttons_say_what_they_do(cx: &mut TestAppContext) {
    let window = finding(cx, "status");
    for (id, said) in [
        ("find-case", "Match Case".to_owned()),
        ("find-word", "Match Whole Word".to_owned()),
        ("find-regex", "Use Regular Expression".to_owned()),
        (
            "find-previous",
            format!("Previous Match {}", shown_key("shift-cmd-g")),
        ),
        ("find-next", format!("Next Match {}", shown_key("cmd-g"))),
        (
            "find-replace",
            format!("Replace {}", shown_key("alt-cmd-f")),
        ),
        ("find-close", "Close Esc".to_owned()),
    ] {
        act(cx, window, |window, cx| window.hover(tab(0), cx));
        cx.executor().advance_clock(Duration::from_secs(1));
        act(cx, window, |window, cx| window.hover(id, cx));
        cx.executor().advance_clock(Duration::from_secs(1));
        act(cx, window, |window, _| {
            assert_eq!(label(window, format!("{id}-tooltip")), said);
        });
    }
    act(cx, window, |window, cx| window.hover(tab(0), cx));
    cx.executor().advance_clock(Duration::from_secs(1));
    act(cx, window, |window, cx| {
        window.hover("find-in-selection", cx)
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "find-in-selection-tooltip"),
            "Find in Selection"
        );
    });
}

/// The keys of Find are on the Keyboard Shortcuts page, from the same table.
#[test]
fn the_keys_are_in_the_table() {
    let rows: Vec<_> = qd_desktop::shortcuts::SHORTCUTS
        .iter()
        .map(|shortcut| (shortcut.name().to_string(), shortcut.shown_keys()))
        .collect();
    for (name, key) in [
        ("Find", "cmd-f"),
        ("Find Next", "cmd-g"),
        ("Find Previous", "cmd-shift-g"),
        ("Replace", "alt-cmd-f"),
        ("Replace All", "alt-cmd-enter"),
    ] {
        assert!(
            rows.contains(&(name.to_owned(), vec![key])),
            "{name} {key} in {rows:?}"
        );
    }
}

/// 10,000 lines: every match is counted, and the bar is at the first after the cursor.
#[gpui_kit::test]
async fn ten_thousand_lines(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    act(cx, window, |window, cx| set_text(window, &big(), 0, cx));
    press(cx, window, "cmd-f");
    typed(cx, window, "o.status");
    check(cx, window, |window, cx| {
        assert_eq!(count(window), "1 of 10,000");
        assert_eq!(find_bar(window, cx).read(cx).painted(cx).len(), 10_000);
    });
}

fn big() -> String {
    (0..10_000)
        .map(|line| format!("select o.id, o.status, c.name from orders o where o.id = {line};\n"))
        .collect()
}

/// `cargo test --release -p qd-desktop --test find -- --ignored --nocapture`: a key in the
/// field over 10,000 lines, the frame after it included, against one frame of 60 Hz. The first
/// key, `s`, finds 40,000 matches; `q` finds none and is the frame without Find.
#[gpui_kit::test]
#[ignore = "timing; run in release"]
async fn time_a_key_over_ten_thousand_lines(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    act(cx, window, |window, cx| set_text(window, &big(), 0, cx));
    press(cx, window, "cmd-f");
    let mut slowest = Duration::ZERO;
    for key in ["q", "backspace", "s", "t", "a", "t", "u", "s"] {
        let started = Instant::now();
        act(cx, window, |window, cx| {
            if key == "backspace" {
                window.press(key, cx);
            } else {
                window.input(key, cx);
            }
        });
        act(cx, window, |_, _| {});
        let took = started.elapsed();
        eprintln!("{key}: {took:?}");
        slowest = slowest.max(took);
    }
    check(cx, window, |window, _| {
        assert_eq!(count(window), "1 of 10,000")
    });
    assert!(slowest < Duration::from_millis(16), "slowest {slowest:?}");
}
