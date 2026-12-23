//! Find in the results: `⌘F` in the grid, cells counted once, NULL apart from the text `NULL`, the
//! loaded rows, rows that come later, edits, and the focus.

use std::time::{Duration, Instant};

use gpui_kit::component::table::TableState;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, Entity, Focusable as _, TestAppContext, Window,
};
use qd_desktop::grid::ResultGrid;
use qd_desktop::result::Phase;
use qd_desktop::result_find::ResultFind;
use qd_engine::RunState;

#[allow(dead_code)]
mod common;

use common::*;

/// Five orders: `open` in four cells of three rows, a NULL, and the text `NULL`.
const ORDERS: &str = "select 1 as id, 'open' as status, 'gift wrap' as note \
     union all select 2, 'shipped', null \
     union all select 3, 'open', 'open, then open again' \
     union all select 4, 'shipped', 'reopened by support' \
     union all select 5, 'NULL', null;";

/// The numbers 1 to 5,000: the first 200 load, more as the grid scrolls.
const NUMBERS: &str = "with recursive c(n) as (select 1 union all select n + 1 from c where n < 5000)\n\
     select n from c;";

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    act(cx, window, |window, cx| keys(window, &[key], cx));
}

fn typed(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    act(cx, window, |window, cx| type_text(window, text, cx));
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, move |window, cx| window.click(id, cx));
}

fn check<T>(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    f: impl FnOnce(&mut Window, &mut gpui_kit::App) -> T,
) -> T {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        f(window, cx)
    })
    .unwrap()
}

fn table(window: &Window, cx: &gpui_kit::App) -> Entity<TableState<ResultGrid>> {
    main_window(window, cx)
        .read(cx)
        .active_query()
        .unwrap()
        .read(cx)
        .results()
        .shown_slot()
        .and_then(|slot| slot.table.clone())
        .expect("a grid")
}

fn finder(window: &Window, cx: &gpui_kit::App) -> Option<Entity<ResultFind>> {
    main_window(window, cx)
        .read(cx)
        .active_query()
        .unwrap()
        .read(cx)
        .results()
        .shown_slot()
        .and_then(|slot| slot.find.clone())
}

/// The cells found, as the result counts its columns.
fn found(window: &Window, cx: &gpui_kit::App) -> Vec<(usize, usize)> {
    table(window, cx).read(cx).delegate().found.cells.clone()
}

/// The selected cell, as the result counts its columns.
fn selected(window: &Window, cx: &gpui_kit::App) -> Option<(usize, usize)> {
    let (row, col) = table(window, cx).read(cx).selected_cell()?;
    Some((row, col.checked_sub(1)?))
}

fn grid_focused(window: &Window, cx: &gpui_kit::App) -> bool {
    table(window, cx)
        .read(cx)
        .focus_handle(cx)
        .is_focused(window)
}

fn shows(window: &Window, id: &'static str) -> bool {
    window.try_find(id).is_some()
}

/// The count once the search has ended.
async fn count(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str) -> String {
    settle(cx, window, "the end of the search", |window, cx| {
        finder(window, cx).is_some_and(|find| !find.read(cx).is_counting())
    })
    .await;
    label_starting(cx, window, "result-find-count", start).await
}

/// A SQLite tab that ran `sql`, whose footer starts with `rows`.
async fn ran(cx: &mut TestAppContext, name: &str, sql: &str, rows: &str) -> AnyWindowHandle {
    let file = sqlite_file(name);
    let saved = store(&[("scratch", &format!("sqlite://{}", file.display()))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, sql, cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", rows).await;
    window
}

/// Every cell with the text counts once, whatever the column; the first found goes in the
/// selection, `⌘G` and `⇧⌘G` go round. NULL is not the text `NULL`; the text is.
#[gpui_kit::test]
async fn cmd_f_in_the_grid_finds_in_the_cells(cx: &mut TestAppContext) {
    let window = ran(cx, "find-cells.sqlite", ORDERS, "5 rows").await;
    click(cx, window, cell(0, 1));
    press(cx, window, "cmd-f");
    check(cx, window, |window, cx| {
        assert!(shows(window, "result-find-bar"));
        assert!(!shows(window, "find-bar"), "the editor's bar stays closed");
        assert!(!shows(window, "result-find-loaded"), "every row is loaded");
        assert!(!shows(window, "result-find-in-selection"));
        assert!(!shows(window, "find-replace"));
        assert!(
            finder(window, cx)
                .unwrap()
                .read(cx)
                .query()
                .focus_handle(cx)
                .is_focused(window)
        );
    });
    typed(cx, window, "open");
    assert_eq!(count(cx, window, "1 of").await, "1 of 4");
    check(cx, window, |window, cx| {
        assert_eq!(found(window, cx), [(0, 1), (2, 1), (2, 2), (3, 2)]);
        assert_eq!(selected(window, cx), Some((0, 1)));
        assert_eq!(label(window, "selected-cell"), "Row 1 · status");
    });
    press(cx, window, "enter");
    press(cx, window, "cmd-g");
    check(cx, window, |window, cx| {
        assert_eq!(label(window, "result-find-count"), "3 of 4");
        assert_eq!(selected(window, cx), Some((2, 2)), "one cell, two matches");
    });
    press(cx, window, "cmd-g");
    press(cx, window, "cmd-g");
    check(cx, window, |window, cx| {
        assert_eq!(
            label(window, "result-find-count"),
            "1 of 4",
            "round to the first"
        );
        assert_eq!(selected(window, cx), Some((0, 1)));
    });
    press(cx, window, "shift-enter");
    check(cx, window, |window, cx| {
        assert_eq!(label(window, "result-find-count"), "4 of 4");
        assert_eq!(selected(window, cx), Some((3, 2)));
    });
    // `⌘C` with no text selected in the field copies the cell Find is at.
    press(cx, window, "cmd-c");
    assert_eq!(clipboard(cx), "reopened by support");

    press(cx, window, "cmd-a");
    typed(cx, window, "null");
    assert_eq!(count(cx, window, "1 of").await, "1 of 1");
    check(cx, window, |window, cx| {
        assert_eq!(found(window, cx), [(4, 1)], "the text NULL, not a NULL");
    });
    press(cx, window, "cmd-a");
    typed(cx, window, "lost");
    assert_eq!(count(cx, window, "No").await, "No results");
    check(cx, window, |window, cx| {
        assert!(found(window, cx).is_empty());
        assert!(window.find("result-find-next").disabled() == Some(true));
    });
}

/// The options narrow what is found; a pattern that is not valid says what is wrong.
#[gpui_kit::test]
async fn options_and_patterns(cx: &mut TestAppContext) {
    let window = ran(cx, "find-options.sqlite", ORDERS, "5 rows").await;
    click(cx, window, cell(0, 1));
    press(cx, window, "cmd-f");
    typed(cx, window, "Open");
    assert_eq!(count(cx, window, "1 of").await, "1 of 4");
    click(cx, window, "result-find-case");
    assert_eq!(count(cx, window, "No").await, "No results");
    click(cx, window, "result-find-case");
    click(cx, window, "result-find-word");
    assert_eq!(count(cx, window, "1 of").await, "1 of 3", "not reopened");
    click(cx, window, "result-find-word");
    click(cx, window, "result-find-regex");
    press(cx, window, "cmd-a");
    typed(cx, window, "^(open|shipped)$");
    assert_eq!(count(cx, window, "1 of").await, "1 of 4");
    typed(cx, window, "(");
    check(cx, window, |window, _| {
        assert_eq!(label(window, "result-find-count"), "—");
        assert_eq!(
            label(window, "result-find-error"),
            "The pattern is not valid: a group is not closed."
        );
    });
}

/// "In the N loaded rows" while rows are left to load; rows loaded later are searched too, and
/// Find stays at its cell. A result stopped before its end keeps saying so.
#[gpui_kit::test]
async fn the_bar_says_when_rows_are_not_loaded(cx: &mut TestAppContext) {
    let window = ran(cx, "find-loaded.sqlite", NUMBERS, "200 rows loaded").await;
    click(cx, window, cell(0, 1));
    press(cx, window, "cmd-f");
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "result-find-loaded"),
            "In the 200 loaded rows"
        );
    });
    typed(cx, window, "7");
    assert_eq!(count(cx, window, "1 of").await, "1 of 38");
    press(cx, window, "cmd-g");
    press(cx, window, "cmd-g");
    check(cx, window, |window, cx| {
        assert_eq!(label(window, "result-find-count"), "3 of 38");
        assert_eq!(selected(window, cx), Some((26, 0)), "27");
        table(window, cx).update(cx, |table, cx| table.scroll_to_row(199, cx));
    });
    label_starting(cx, window, "result-rows", "1,200 rows loaded").await;
    assert_eq!(count(cx, window, "3 of 309").await, "3 of 309");
    check(cx, window, |window, cx| {
        assert_eq!(
            label(window, "result-find-loaded"),
            "In the 1,200 loaded rows"
        );
        assert_eq!(
            selected(window, cx),
            Some((26, 0)),
            "Find stays at its cell"
        );
        let cells = found(window, cx);
        assert_eq!(cells.len(), 309);
        assert!(cells.windows(2).all(|pair| pair[0] < pair[1]), "in order");
    });
    // A result closed before its end: cancelled, capped, or closed while left open.
    check(cx, window, |window, cx| {
        table(window, cx).update(cx, |table, cx| {
            table.delegate_mut().set_state(&RunState::Cancelled);
            cx.notify();
        });
    });
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "result-find-loaded"),
            "In the 1,200 loaded rows"
        );
    });
}

/// `⌘F` goes where the focus is: the editor finds in the editor, the grid in its results, and
/// both bars can be open. `Esc` gives the focus back to the grid; the results have nothing to
/// replace.
#[gpui_kit::test]
async fn cmd_f_follows_the_focus(cx: &mut TestAppContext) {
    let window = ran(cx, "find-focus.sqlite", ORDERS, "5 rows").await;
    click(cx, window, "editor-area");
    press(cx, window, "cmd-f");
    typed(cx, window, "open");
    check(cx, window, |window, _| {
        assert!(shows(window, "find-bar"));
        assert!(!shows(window, "result-find-bar"));
        assert_eq!(label(window, "find-count"), "1 of 5");
    });
    click(cx, window, cell(1, 2));
    press(cx, window, "cmd-f");
    typed(cx, window, "shipped");
    assert_eq!(count(cx, window, "1 of").await, "1 of 2");
    check(cx, window, |window, cx| {
        assert!(shows(window, "find-bar"), "both bars are open");
        assert_eq!(selected(window, cx), Some((1, 1)));
    });
    press(cx, window, "cmd-g");
    press(cx, window, "alt-cmd-f");
    press(cx, window, "alt-cmd-enter");
    check(cx, window, |window, cx| {
        assert_eq!(label(window, "result-find-count"), "2 of 2");
        assert_eq!(
            label(window, "find-count"),
            "1 of 5",
            "the editor's bar did not move"
        );
        assert!(!shows(window, "replace-line"));
        assert!(editor_text(window, cx).contains("'open'"));
    });
    press(cx, window, "escape");
    check(cx, window, |window, cx| {
        assert!(!shows(window, "result-find-bar"));
        assert!(found(window, cx).is_empty(), "no tint once closed");
        assert!(grid_focused(window, cx));
    });
    press(cx, window, "cmd-g");
    check(cx, window, |window, cx| {
        assert!(!shows(window, "result-find-bar"));
        assert_eq!(label(window, "find-count"), "1 of 5");
        assert_eq!(
            selected(window, cx),
            Some((3, 1)),
            "⌘G in the grid is not the editor's"
        );
    });
    press(cx, window, "cmd-f");
    check(cx, window, |window, cx| {
        let find = finder(window, cx).unwrap();
        assert_eq!(
            find.read(cx).query().read(cx).value(),
            "shipped",
            "the query stays"
        );
    });
    assert_eq!(
        count(cx, window, "2 of").await,
        "2 of 2",
        "again from the selected cell"
    );
}

/// The bar takes its room from the grid, and the results keep their least height with it.
#[gpui_kit::test]
async fn the_bar_takes_its_room_from_the_grid(cx: &mut TestAppContext) {
    let window = ran(cx, "find-room.sqlite", ORDERS, "5 rows").await;
    let before = check(cx, window, |window, _| {
        window.find("results").bounds().size.height
    });
    click(cx, window, cell(0, 1));
    press(cx, window, "cmd-f");
    check(cx, window, |window, _| {
        let bar = window.find("result-find-bar").bounds();
        let header = window.find("result-bar").bounds();
        assert_eq!(f32::from(bar.size.height), 46.);
        assert_eq!(bar.origin.y, header.origin.y + header.size.height);
        assert_eq!(window.find("results").bounds().size.height, before);
        let field = window.find("result-find-input").bounds();
        assert_eq!(f32::from(field.size.width), 360.);
    });
}

/// An edited cell is found by what it shows, not by what was read.
#[gpui_kit::test]
async fn an_edit_is_found_as_it_shows(cx: &mut TestAppContext) {
    let url = format!("sqlite://{}", sqlite_file("find-edit.sqlite").display());
    build(
        &url,
        "create table orders(id integer primary key, status text, note text);
         insert into orders values (1, 'open', null), (2, 'paid', 'gift wrap');",
    );
    let saved = store(&[("shop", &url)]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, "select * from orders;", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "edit-state", "main.orders · editable").await;
    click(cx, window, cell(0, 1));
    press(cx, window, "cmd-f");
    typed(cx, window, "open");
    assert_eq!(count(cx, window, "1 of").await, "1 of 1");
    act(cx, window, |window, cx| window.double_click(cell(1, 3), cx));
    typed(cx, window, "reopen");
    press(cx, window, "enter");
    assert_eq!(count(cx, window, "1 of 2").await, "1 of 2");
    act(cx, window, |window, cx| window.double_click(cell(0, 2), cx));
    typed(cx, window, "closed");
    press(cx, window, "enter");
    check(cx, window, |window, cx| {
        assert_eq!(found(window, cx), [(1, 2)]);
        assert_eq!(label(window, "result-find-count"), "1 of 1");
    });
}

/// `cargo test --release -p qd-desktop --test find_results -- --ignored --nocapture`: a million
/// loaded rows of four columns, counted from the key to the end of the search, against 1 s.
#[gpui_kit::test]
#[ignore = "timing; run in release"]
async fn a_million_rows_count_within_a_second(cx: &mut TestAppContext) {
    let sql = "with recursive c(n) as (select 1 union all select n + 1 from c where n < 1000000)\n\
               select n, 'order ' || n as name, n % 7 as day, 'note ' || (n * 31 % 1000) as note \
               from c;";
    let window = ran(cx, "find-million.sqlite", sql, "200 rows loaded").await;
    check(cx, window, |window, cx| {
        let main = main_window(window, cx);
        let tab = main.read(cx).active_query().unwrap().read(cx);
        if let Some(Phase::Run(run)) = tab.results().shown_slot().map(|slot| &slot.phase) {
            run.want_rows(1_000_000);
        }
    });
    label_starting(cx, window, "result-rows", "1,000,000 rows").await;
    click(cx, window, cell(0, 1));
    press(cx, window, "cmd-f");
    for query in ["note 99", "order 12345", "7"] {
        press(cx, window, "cmd-a");
        let started = Instant::now();
        typed(cx, window, query);
        let said = count(cx, window, "").await;
        let took = started.elapsed();
        eprintln!("{query:?}: {said} in {took:?}");
        assert!(took < Duration::from_secs(1), "{query:?} took {took:?}");
    }
}
