//! Filtering the loaded rows: Filter… from a column's menu and from a chip, every comparison of
//! each kind, values of the wrong kind, the chips, Clear, Clear All, rows that come in later,
//! edited rows kept in view until they are saved or discarded, and Copy, Find and the value panel
//! on the rows shown. Export keeps every row the database returned.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui_kit::component::table::{TableDelegate as _, TableState};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, Entity, Focusable as _, TestAppContext, Window,
};
use qd_core::ConnectionConfig;
use qd_desktop::filter::{self, Condition, Kind, Op};
use qd_desktop::grid::{ResultGrid, Under};
use qd_desktop::order::{self, Direction, SortBy};
use qd_engine::{Engine, RunState, Secrets, Settings};

#[allow(dead_code)]
mod common;

use common::*;

/// Six orders: a status that differs by case, one that holds `open`, an empty one, a NULL one;
/// an amount that is an integer, a real, and NULL.
const ORDERS: &str = "select 1 as id, 'open' as status, 104.5 as amount \
     union all select 2, 'Open', 98 \
     union all select 3, 'reopened', 120.0 \
     union all select 4, '', 12 \
     union all select 5, null, 300 \
     union all select 6, 'closed', null;";

/// The numbers 1 to 5,000: the first 200 load, more as the grid scrolls.
const NUMBERS: &str = "with recursive c(n) as (select 1 union all select n + 1 from c where n < 5000)\n\
     select n from c;";

const SHOP: &str = "create table orders(
         id integer primary key,
         status text not null,
         amount real
     );
     insert into orders values
         (1, 'paid', 64.5),
         (2, 'pending', 129.5),
         (3, 'paid', 284.25),
         (4, 'paid', 104.5);";

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    act(cx, window, |window, cx| keys(window, &[key], cx));
}

fn typed(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    act(cx, window, |window, cx| type_text(window, text, cx));
}

fn retype(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, text, cx);
    });
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, move |window, cx| window.click(id, cx));
}

fn right_click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, move |window, cx| window.right_click(id, cx));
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

/// The header of a column, as the result counts its columns.
fn head(col: usize) -> ElementId {
    ("column-head", col).into()
}

fn chip(col: usize) -> ElementId {
    ("filter-chip", col).into()
}

/// The funnel in a column's header.
fn funnel(col: usize) -> ElementId {
    ("column-filtered", col).into()
}

/// A comparison in the menu of Filter…, in its order.
fn op_item(ix: usize) -> ElementId {
    ("filter-op-item", ix).into()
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

/// The first column of every row shown, drawn or not.
fn ids(window: &Window, cx: &gpui_kit::App) -> Vec<String> {
    let table = table(window, cx);
    let grid = table.read(cx).delegate();
    (0..grid.row_count())
        .map(|row| grid.cell_text(row, 1, cx))
        .collect()
}

/// The value of the first column of the row shown at `row`, drawn or not.
fn id_at(window: &Window, cx: &gpui_kit::App, row: usize) -> String {
    table(window, cx).read(cx).delegate().cell_text(row, 1, cx)
}

/// The selected cell, as the result counts its columns.
fn selected(window: &Window, cx: &gpui_kit::App) -> Option<(usize, usize)> {
    let (row, col) = table(window, cx).read(cx).selected_cell()?;
    Some((row, col.checked_sub(1)?))
}

fn toast(window: &Window) -> String {
    label(window, "toast")
}

fn problem(window: &Window) -> Option<String> {
    window
        .try_find("filter-problem")
        .and_then(|found| found.label().map(str::to_owned))
}

fn apply_off(window: &Window) -> bool {
    window.find("filter-apply").disabled() == Some(true)
}

/// Filter… while it is open: its column, what it is under, and its comparison.
fn filter_open(window: &Window, cx: &gpui_kit::App) -> Option<(usize, Under, Op)> {
    let (col, under, filter_box) = table(window, cx).read(cx).delegate().filter_open()?;
    Some((col, under, filter_box.read(cx).op()))
}

/// Waits for the sort or the filter, or the rows going into their places, to end.
async fn filtered(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the filter", |window, cx| {
        table(window, cx).read(cx).delegate().settled()
    })
    .await;
}

/// Filters the grid by the conditions given, as Apply does, each of the kind its column has.
async fn filter_by(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    conditions: &[(usize, Op, &[&str])],
) -> Vec<String> {
    act(cx, window, |window, cx| {
        let table = table(window, cx);
        let buffer = table.read(cx).delegate().buffer().unwrap();
        let conditions: Vec<Condition> = conditions
            .iter()
            .map(|(col, op, values)| {
                let kind = Kind::of_column(&buffer, *col);
                Condition::new(*col, kind, *op, values, false).unwrap()
            })
            .collect();
        table.update(cx, |table, cx| ResultGrid::filter_by(table, conditions, cx));
    });
    filtered(cx, window).await;
    check(cx, window, |window, cx| ids(window, cx))
}

/// A SQLite tab that ran `sql`, whose footer starts with `rows`.
async fn ran(cx: &mut TestAppContext, name: &str, sql: &str, rows: &str) -> AnyWindowHandle {
    let file = sqlite_file(name);
    let window = window_on(cx, &format!("sqlite://{}", file.display())).await;
    run(cx, window, sql, rows).await;
    window
}

async fn window_on(cx: &mut TestAppContext, url: &str) -> AnyWindowHandle {
    let saved = store(&[("shop", url)]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, _| window.activate_window());
    cx.run_until_parked();
    window
}

async fn run(cx: &mut TestAppContext, window: AnyWindowHandle, sql: &str, rows: &str) {
    act(cx, window, |window, cx| {
        type_text(window, sql, cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", rows).await;
}

/// Filter… opens under the column's header from its menu, with the comparisons of text; `Enter`
/// applies. The chip reads as a `WHERE`, the header has a funnel, the line under the grid counts
/// the rows shown. A click on the chip opens Filter… again under it, with the filter in it; Esc
/// and a press outside leave the filter as it was; Clear, Clear Filter, × and Clear All take it
/// away.
#[gpui_kit::test]
async fn filter_opens_from_the_menu_and_from_its_chip(cx: &mut TestAppContext) {
    let window = ran(cx, "filter-menu.sqlite", ORDERS, "6 rows").await;
    right_click(cx, window, head(1));
    check(cx, window, |window, _| {
        assert_eq!(window.find("menu-clear-filter").disabled(), Some(true));
        assert_ne!(window.find("menu-filter").disabled(), Some(true));
    });
    click(cx, window, "menu-filter");
    check(cx, window, |window, cx| {
        assert!(!shows(window, "column-menu"));
        assert_eq!(
            filter_open(window, cx),
            Some((1, Under::Header, Op::Equals))
        );
        let filter_box = window.find("filter-box").bounds();
        let header = window.find(head(1)).bounds();
        assert!(filter_box.top() >= header.bottom(), "under the header");
        assert_eq!(filter_box.size.width, gpui_kit::px(300.));
        assert_eq!(window.find("filter-low-input").focused(), Some(true));
        assert!(
            window.try_find("filter-clear").is_none(),
            "nothing to clear"
        );
        assert!(shows(window, "filter-match-case"));
        assert!(window.try_find("filter-high-input").is_none());
    });
    typed(cx, window, "OPEN");
    press(cx, window, "enter");
    filtered(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(filter_open(window, cx), None);
        assert_eq!(ids(window, cx), ["1", "2"], "case is ignored");
        assert_eq!(label(window, chip(1)), "status = 'OPEN'");
        assert!(window.try_find(funnel(1)).is_some());
        assert!(window.try_find(funnel(2)).is_none());
        assert_eq!(window.find(head(1)).description(), Some("filtered"));
        assert_eq!(label(window, "result-rows"), "2 of 6 rows");
        assert!(
            window.try_find("sort-loaded").is_none(),
            "every row is loaded"
        );
        assert!(!shows(window, "load-more"));
    });

    // The chip opens Filter… under it, with the filter; Match case turns on.
    click(cx, window, chip(1));
    check(cx, window, |window, cx| {
        assert_eq!(filter_open(window, cx), Some((1, Under::Chip, Op::Equals)));
        let filter_box = window.find("filter-box").bounds();
        assert!(filter_box.top() >= window.find(chip(1)).bounds().bottom());
        assert!(shows(window, "filter-clear"));
    });
    click(cx, window, "filter-match-case");
    click(cx, window, "filter-apply");
    filtered(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), Vec::<String>::new(), "no OPEN in capitals");
        assert_eq!(label(window, chip(1)), "status = 'OPEN', match case");
        assert_eq!(label(window, "result-rows"), "0 of 6 rows");
    });

    // Another comparison from the picker: the value and Match case stay.
    click(cx, window, chip(1));
    click(cx, window, "filter-op");
    check(cx, window, |window, _| {
        assert!(shows(window, "filter-op-menu"));
        assert_eq!(window.find(op_item(0)).selected(), Some(true), "equals");
    });
    click(cx, window, op_item(2));
    check(cx, window, |window, cx| {
        assert!(!shows(window, "filter-op-menu"));
        assert_eq!(
            filter_open(window, cx),
            Some((1, Under::Chip, Op::Contains))
        );
        assert_eq!(window.find("filter-low-input").focused(), Some(true));
    });
    retype(cx, window, "open");
    click(cx, window, "filter-match-case");
    press(cx, window, "enter");
    filtered(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), ["1", "2", "3"]);
        assert_eq!(label(window, chip(1)), "status contains 'open'");
    });

    // Esc and a press outside close it and leave the filter.
    click(cx, window, chip(1));
    retype(cx, window, "zzz");
    press(cx, window, "escape");
    check(cx, window, |window, cx| {
        assert_eq!(filter_open(window, cx), None);
        assert_eq!(label(window, chip(1)), "status contains 'open'");
        let grid = table(window, cx).read(cx).focus_handle(cx);
        assert!(grid.is_focused(window), "the keys go back to the grid");
    });
    click(cx, window, chip(1));
    click(cx, window, "result-rows");
    check(cx, window, |window, cx| {
        assert_eq!(filter_open(window, cx), None);
        assert_eq!(ids(window, cx), ["1", "2", "3"]);
    });
    click(cx, window, chip(1));
    click(cx, window, chip(1));
    check(cx, window, |window, cx| {
        assert_eq!(
            filter_open(window, cx),
            None,
            "the press on the chip that closed it does not open it again"
        );
    });

    // A comparison without a value: the box takes `Enter`.
    click(cx, window, chip(1));
    click(cx, window, "filter-op");
    click(cx, window, op_item(9));
    check(cx, window, |window, _| {
        assert!(window.try_find("filter-low-input").is_none());
        assert!(!shows(window, "filter-match-case"));
    });
    press(cx, window, "enter");
    filtered(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), ["1", "2", "3", "4", "6"]);
        assert_eq!(label(window, chip(1)), "status is not NULL");
    });

    // Clear in the box.
    click(cx, window, chip(1));
    click(cx, window, "filter-clear");
    filtered(cx, window).await;
    check(cx, window, |window, cx| {
        assert!(!shows(window, "sort-strip"));
        assert_eq!(ids(window, cx).len(), 6);
        assert_eq!(label(window, "result-rows"), "6 rows");
        assert!(window.try_find(funnel(1)).is_none());
    });

    // Clear Filter of the menu.
    filter_by(cx, window, &[(2, Op::Greater, &["100"])]).await;
    right_click(cx, window, head(2));
    check(cx, window, |window, _| {
        assert_ne!(window.find("menu-clear-filter").disabled(), Some(true));
    });
    click(cx, window, "menu-clear-filter");
    filtered(cx, window).await;
    check(cx, window, |window, _| {
        assert!(!shows(window, "sort-strip"));
    });

    // × of the chip takes its filter away; the other stays.
    filter_by(
        cx,
        window,
        &[(2, Op::Greater, &["100"]), (1, Op::Contains, &["open"])],
    )
    .await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), ["1", "3"], "the columns' filters all hold");
    });
    click(cx, window, ("filter-chip-remove", 2usize));
    filtered(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), ["1", "2", "3"]);
        assert!(window.try_find(chip(2)).is_none());
        assert_eq!(filter_open(window, cx), None, "× opens nothing");
    });

    // Clear All takes the sort and the filters.
    click(cx, window, head(2));
    filtered(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), ["2", "1", "3"], "sorted by amount");
        assert!(window.try_find(("sort-chip", 2usize)).is_some());
    });
    click(cx, window, "sort-clear");
    filtered(cx, window).await;
    check(cx, window, |window, cx| {
        assert!(!shows(window, "sort-strip"));
        assert_eq!(ids(window, cx), ["1", "2", "3", "4", "5", "6"]);
    });
}

/// Every comparison of text and of numbers, NULL passing `is NULL` alone, the empty string
/// apart from NULL, numbers by value; filters of two columns hold together, under a sort.
#[gpui_kit::test]
async fn every_comparison_of_text_and_numbers(cx: &mut TestAppContext) {
    let window = ran(cx, "filter-ops.sqlite", ORDERS, "6 rows").await;
    let cases: [(usize, Op, &[&str], &[&str]); 19] = [
        (1, Op::Equals, &["open"], &["1", "2"]),
        (1, Op::NotEquals, &["open"], &["3", "4", "6"]),
        (1, Op::Contains, &["PEN"], &["1", "2", "3"]),
        (1, Op::NotContains, &["pen"], &["4", "6"]),
        (1, Op::StartsWith, &["re"], &["3"]),
        (1, Op::EndsWith, &["ED"], &["3", "6"]),
        (1, Op::Empty, &[], &["4"]),
        (1, Op::NotEmpty, &[], &["1", "2", "3", "6"]),
        (1, Op::Null, &[], &["5"]),
        (1, Op::NotNull, &[], &["1", "2", "3", "4", "6"]),
        (2, Op::Equals, &["120"], &["3"]),
        (2, Op::NotEquals, &["98.0"], &["1", "3", "4", "5"]),
        (2, Op::Greater, &["104.5"], &["3", "5"]),
        (2, Op::AtLeast, &["104.5"], &["1", "3", "5"]),
        (2, Op::Less, &["98"], &["4"]),
        (2, Op::AtMost, &["98"], &["2", "4"]),
        (2, Op::Between, &["98", "120"], &["1", "2", "3"]),
        (2, Op::Null, &[], &["6"]),
        (2, Op::NotNull, &[], &["1", "2", "3", "4", "5"]),
    ];
    for (col, op, values, expected) in cases {
        let ids = filter_by(cx, window, &[(col, op, values)]).await;
        assert_eq!(ids, expected, "{col} {op:?} {values:?}");
    }
    check(cx, window, |window, cx| {
        let buffer = table(window, cx).read(cx).delegate().buffer().unwrap();
        assert_eq!(Kind::of_column(&buffer, 1), Kind::Text);
        assert_eq!(Kind::of_column(&buffer, 2), Kind::Number);
    });

    let both = filter_by(
        cx,
        window,
        &[(1, Op::NotNull, &[]), (2, Op::AtLeast, &["98"])],
    )
    .await;
    assert_eq!(both, ["1", "2", "3"]);
    click(cx, window, head(2));
    click(cx, window, head(2));
    filtered(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), ["3", "1", "2"], "sorted, then filtered");
        let chips: Vec<String> = [
            ("sort-chip", 2usize),
            ("filter-chip", 1),
            ("filter-chip", 2),
        ]
        .into_iter()
        .map(|id| label(window, id))
        .collect();
        assert_eq!(
            chips,
            ["amount descending", "status is not NULL", "amount ≥ 98"]
        );
        let sort = window.find(("sort-chip", 2usize)).bounds();
        let filter = window.find(chip(1)).bounds();
        assert!(sort.right() <= filter.left(), "the sort's chips go first");
        assert_eq!(
            window.find(head(2)).description(),
            Some("descending 1, filtered")
        );
    });
}

/// `Space` types into Filter…, under the header and under the chip, typed or pressed: the grid
/// takes it for the value panel only while the grid has the keys.
#[gpui_kit::test]
async fn a_space_types_into_filter(cx: &mut TestAppContext) {
    let holds = "select 1 as id, 'on hold' as status \
         union all select 2, 'open' \
         union all select 3, 'put on hold';";
    let window = ran(cx, "filter-space.sqlite", holds, "3 rows").await;
    right_click(cx, window, head(1));
    click(cx, window, "menu-filter");
    act(cx, window, |window, cx| {
        type_text(window, "on", cx);
        keys(window, &["space"], cx);
        type_text(window, "hold", cx);
        keys(window, &["enter"], cx);
    });
    filtered(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), ["1"]);
        assert_eq!(label(window, chip(1)), "status = 'on hold'");
        assert!(window.try_find("value-panel").is_none());
    });

    click(cx, window, chip(1));
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, "put", cx);
        keys(window, &["space"], cx);
        type_text(window, "on hold", cx);
        keys(window, &["enter"], cx);
    });
    filtered(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), ["3"]);
        assert_eq!(label(window, chip(1)), "status = 'put on hold'");
        assert!(window.try_find("value-panel").is_none());
    });

    click(cx, window, cell(0, 2));
    press(cx, window, "space");
    label_starting(cx, window, "value-head", "status row 1").await;
}

/// A value that does not read as the column's kind says why under its field once `Enter` is
/// pressed, and Apply stays off until it reads; `is between` takes two in order.
#[gpui_kit::test]
async fn a_value_of_the_wrong_kind_turns_apply_off(cx: &mut TestAppContext) {
    let window = ran(cx, "filter-wrong.sqlite", ORDERS, "6 rows").await;
    right_click(cx, window, head(2));
    click(cx, window, "menu-filter");
    check(cx, window, |window, _| {
        assert!(apply_off(window), "no value yet");
        assert_eq!(problem(window), None, "nothing typed, nothing said");
        assert!(!shows(window, "filter-match-case"), "numbers have no case");
    });
    typed(cx, window, "abc");
    check(cx, window, |window, _| {
        assert!(apply_off(window));
        assert_eq!(problem(window), None, "said once Enter is pressed");
    });
    press(cx, window, "enter");
    check(cx, window, |window, cx| {
        assert_eq!(problem(window).as_deref(), Some("Not a number."));
        assert!(filter_open(window, cx).is_some(), "Enter does not apply it");
    });
    retype(cx, window, "1e2");
    check(cx, window, |window, _| {
        assert_eq!(problem(window), None);
        assert!(!apply_off(window));
    });

    click(cx, window, "filter-op");
    click(cx, window, op_item(6));
    check(cx, window, |window, _| {
        assert!(shows(window, "filter-high-input"));
        assert!(apply_off(window), "the second value is missing");
        assert_eq!(problem(window), None);
        assert_eq!(label(window, "filter-note"), "Both ends included.");
        let low = window.find("filter-low-input").bounds();
        let high = window.find("filter-high-input").bounds();
        assert_eq!(low.top(), high.top(), "side by side");
    });
    click(cx, window, "filter-high-input");
    typed(cx, window, "50");
    check(cx, window, |window, _| {
        assert_eq!(
            problem(window).as_deref(),
            Some("The first value is over the second.")
        );
        assert!(apply_off(window));
    });
    retype(cx, window, "200");
    check(cx, window, |window, _| assert!(!apply_off(window)));
    press(cx, window, "enter");
    filtered(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), ["1", "3"]);
        assert_eq!(label(window, chip(2)), "amount between 1e2 and 200");
    });
}

/// Rows that come in later pass through the filter into their places. Filtered, few rows may
/// not reach the end of the grid: Load 1,000 More asks for more; the line under the grid counts
/// the rows shown of those loaded.
#[gpui_kit::test]
async fn rows_that_come_in_pass_through_the_filter(cx: &mut TestAppContext) {
    let window = ran(cx, "filter-more.sqlite", NUMBERS, "200 rows loaded").await;
    let shown = filter_by(cx, window, &[(0, Op::Greater, &["150"])]).await;
    assert_eq!(shown.len(), 50);
    check(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "50 of 200 loaded rows");
        assert_eq!(label(window, "sort-loaded"), "In the 200 loaded rows");
        assert!(shows(window, "load-more"));
    });
    click(cx, window, "load-more");
    settle(cx, window, "1,200 rows taken in", |window, cx| {
        let grid = table(window, cx).read(cx).delegate();
        grid.loaded() >= 1200 && grid.taken() == grid.loaded() && grid.settled()
    })
    .await;
    check(cx, window, |window, cx| {
        assert_eq!(table(window, cx).read(cx).delegate().row_count(), 1050);
        assert_eq!(label(window, "result-rows"), "1,050 of 1,200 loaded rows");
        assert_eq!(label(window, "sort-loaded"), "In the 1,200 loaded rows");
        assert_eq!(id_at(window, cx, 0), "151");
        assert_eq!(id_at(window, cx, 50), "201", "the new rows after the first");
    });

    // Sorted the other way, the new rows go into their places.
    click(cx, window, head(0));
    click(cx, window, head(0));
    filtered(cx, window).await;
    click(cx, window, "load-more");
    settle(cx, window, "2,200 rows taken in", |window, cx| {
        let grid = table(window, cx).read(cx).delegate();
        grid.loaded() >= 2200 && grid.taken() == grid.loaded() && grid.settled()
    })
    .await;
    check(cx, window, |window, cx| {
        let grid = table(window, cx);
        let grid = grid.read(cx).delegate();
        assert_eq!(grid.row_count(), 2050);
        assert_eq!(grid.row_at(0), 2199, "2,200 goes first");
    });

    // A filter that keeps every row out.
    let none = filter_by(cx, window, &[(0, Op::Less, &["0"])]).await;
    assert!(none.is_empty());
    check(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "0 of 2,200 loaded rows");
        assert!(shows(window, "load-more"));
    });
    click(cx, window, "load-more");
    settle(cx, window, "3,200 rows taken in", |window, cx| {
        let grid = table(window, cx).read(cx).delegate();
        grid.loaded() >= 3200 && grid.taken() == grid.loaded() && grid.settled()
    })
    .await;
    check(cx, window, |window, cx| {
        assert_eq!(table(window, cx).read(cx).delegate().row_count(), 0);
    });
}

/// A row with cells not saved stays in view when it no longer passes, in `sel`, and the strip
/// says so; a new filter keeps it too. Saved or discarded, the filter applies to it again. Copy
/// takes the rows shown; Export every row.
#[gpui_kit::test]
async fn an_edited_row_stays_in_view_until_saved_or_discarded(cx: &mut TestAppContext) {
    let path = sqlite_file("filter-edit.sqlite");
    let url = format!("sqlite://{}", path.display());
    build(&url, SHOP);
    let window = window_on(cx, &url).await;
    run(cx, window, "select * from orders order by id", "4 rows").await;
    label_starting(cx, window, "edit-state", "main.orders · editable").await;

    // Edited before the filter: it passes by the value it shows, until Discard.
    act(cx, window, |window, cx| window.double_click(cell(0, 3), cx));
    typed(cx, window, "200");
    press(cx, window, "enter");
    let shown = filter_by(cx, window, &[(2, Op::Greater, &["100"])]).await;
    assert_eq!(shown, ["1", "2", "3", "4"]);
    check(cx, window, |window, cx| {
        assert_eq!(table(window, cx).read(cx).delegate().kept_rows(), 0);
        assert!(window.try_find("filter-kept").is_none());
    });
    click(cx, window, "discard-edits");
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), ["2", "3", "4"], "64.5 is not over 100");
    });

    // Edited to fail: it stays, kept.
    act(cx, window, |window, cx| window.double_click(cell(2, 3), cx));
    typed(cx, window, "98");
    press(cx, window, "enter");
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), ["2", "3", "4"]);
        assert_eq!(label(window, cell(2, 3)), "98");
        assert_eq!(table(window, cx).read(cx).delegate().kept_rows(), 1);
        assert_eq!(label(window, "filter-kept"), "1 edited row kept in view");
    });
    let shown = filter_by(
        cx,
        window,
        &[(2, Op::Greater, &["100"]), (1, Op::Equals, &["paid"])],
    )
    .await;
    assert_eq!(shown, ["3", "4"], "a new filter keeps it");

    // Copy takes the rows shown.
    right_click(cx, window, head(2));
    click(cx, window, "menu-copy-column");
    assert_eq!(clipboard(cx), "284.25\n98");
    check(cx, window, |window, _| {
        assert!(
            toast(window).contains("Copied 2 values."),
            "{}",
            toast(window)
        );
    });
    click(cx, window, cell(1, 0));
    press(cx, window, "cmd-c");
    assert!(
        clipboard(cx).starts_with("4\tpaid\t98"),
        "{}",
        clipboard(cx)
    );

    // Saved, the filter applies to it again.
    click(cx, window, "review-edits");
    settle(cx, window, "the preview", |window, _| {
        shows(window, "save-dialog")
    })
    .await;
    press(cx, window, "enter");
    label_starting(cx, window, "edit-notice", "Saved ").await;
    run_ended(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), ["3"]);
        assert!(window.try_find("filter-kept").is_none());
        assert_eq!(selected(window, cx), None, "the row it was on left");
    });
    assert_eq!(
        query(&url, "select amount from orders where id = 4"),
        [["98"]]
    );

    // The toast of Copy sits over Export….
    click(cx, window, "toast-close");
    click(cx, window, "footer-export");
    settle(cx, window, "the export dialog", |window, _| {
        shows(window, "export-dialog")
    })
    .await;
    press(cx, window, "enter");
    settle(cx, window, "the save panel", |window, _| {
        !shows(window, "export-dialog")
    })
    .await;
    let csv = empty_dir().join("orders.csv");
    let answer = csv.clone();
    cx.simulate_new_path_selection(move |_| Some(answer));
    label_starting(cx, window, "messages-notice", "Exported ").await;
    run_ended(cx, window).await;
    let text = std::fs::read_to_string(&csv).unwrap();
    let ids: Vec<&str> = text
        .lines()
        .skip(1)
        .map(|line| line.split(',').next().unwrap())
        .collect();
    assert_eq!(ids, ["1", "2", "3", "4"], "{text}");
}

/// Find counts the cells of the rows shown, and finds again when the filter changes; picked
/// rows a filter keeps out are no longer picked; the value panel counts rows as shown.
#[gpui_kit::test]
async fn find_and_the_value_panel_follow_the_filter(cx: &mut TestAppContext) {
    let window = ran(cx, "filter-find.sqlite", ORDERS, "6 rows").await;
    click(cx, window, cell(0, 2));
    press(cx, window, "cmd-f");
    typed(cx, window, "open");
    label_starting(cx, window, "result-find-count", "1 of 3").await;

    filter_by(cx, window, &[(2, Op::Greater, &["100"])]).await;
    label_starting(cx, window, "result-find-count", "1 of 2").await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), ["1", "3", "5"]);
        assert_eq!(selected(window, cx), Some((0, 1)));
    });
    press(cx, window, "enter");
    check(cx, window, |window, cx| {
        assert_eq!(label(window, "result-find-count"), "2 of 2");
        assert_eq!(selected(window, cx), Some((1, 1)), "reopened, second shown");
    });
    filter_by(cx, window, &[]).await;
    settle(cx, window, "Find again on every row", |window, _| {
        window
            .try_find("result-find-count")
            .and_then(|found| found.label().map(str::to_owned))
            .is_some_and(|count| count.ends_with(" of 3"))
    })
    .await;
    press(cx, window, "escape");

    // Rows picked on the numbers that the filter keeps out are no longer picked.
    click(cx, window, cell(0, 0));
    act(cx, window, |window, cx| {
        window.click_with_modifiers(cell(3, 0), one_more(), cx)
    });
    filter_by(cx, window, &[(2, Op::Greater, &["100"])]).await;
    press(cx, window, "cmd-c");
    assert_eq!(clipboard(cx), "1\topen\t104.5", "row 4 is no longer picked");
    filter_by(cx, window, &[]).await;
    press(cx, window, "cmd-c");
    assert_eq!(clipboard(cx), "1\topen\t104.5", "nor when it shows again");

    // A selected row the filter keeps out is no longer selected.
    click(cx, window, cell(3, 1));
    filter_by(cx, window, &[(2, Op::Greater, &["100"])]).await;
    check(cx, window, |window, cx| {
        assert_eq!(selected(window, cx), None, "row 4 left");
    });
    click(cx, window, cell(2, 2));
    press(cx, window, "space");
    label_starting(cx, window, "value-head", "status row 3").await;
}

/// Dates, timestamps with an offset, times of day and booleans of PostgreSQL: the date and time
/// picker in Filter…, values compared by the instant, the offset of the column's values.
#[gpui_kit::test]
async fn dates_times_and_booleans_of_postgres(cx: &mut TestAppContext) {
    let (saved, _, _) = saved_with_password("pg", &postgres_url());
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, _| window.activate_window());
    cx.run_until_parked();
    act(cx, window, |window, cx| {
        type_text(
            window,
            "set time zone 'Asia/Ho_Chi_Minh';\n\
             select * from (values \
             (1, timestamptz '2026-12-04 10:31:00+07', date '2026-12-03', time '08:59:59', true), \
             (2, timestamptz '2026-12-04 03:31:00+00', date '2026-12-04', time '09:00:00', false), \
             (3, timestamptz '2026-12-04 10:32:00+07', date '2026-12-05', time '17:30:00', null), \
             (4, null, null, null, true)) as t(id, at, day, clock, paid);",
            cx,
        );
        keys(window, &["cmd-shift-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "4 rows").await;
    run_ended(cx, window).await;

    right_click(cx, window, head(1));
    click(cx, window, "menu-filter");
    check(cx, window, |window, cx| {
        let (_, _, filter_box) = table(window, cx).read(cx).delegate().filter_open().unwrap();
        let ict = chrono::FixedOffset::east_opt(7 * 3600).unwrap();
        assert_eq!(
            filter_box.read(cx).kind(),
            Kind::Moment(qd_desktop::date_text::Kind::Zoned(ict))
        );
        assert!(
            shows(window, "filter-low-calendar"),
            "the date and time picker"
        );
    });
    click(cx, window, "filter-op");
    click(cx, window, op_item(6));
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "filter-note"),
            "Both ends included. Times are in +07:00, as the values."
        );
        let low = window.find("filter-low-input").bounds();
        let high = window.find("filter-high-input").bounds();
        assert!(high.top() > low.bottom(), "a time each on its own line");
    });
    click(cx, window, "filter-low-input");
    typed(cx, window, "2026-12-04 10:31");
    click(cx, window, "filter-high-input");
    typed(cx, window, "2026-12-04 10:32");
    press(cx, window, "enter");
    filtered(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(
            ids(window, cx),
            ["1", "2", "3"],
            "03:31 UTC is 10:31 at +07"
        );
        assert_eq!(
            label(window, chip(1)),
            "at between '2026-12-04 10:31:00 +07:00' and '2026-12-04 10:32:00 +07:00'"
        );
    });

    // A wrong date says so under its field, as the picker does.
    right_click(cx, window, head(2));
    click(cx, window, "menu-filter");
    typed(cx, window, "2026-02-30");
    press(cx, window, "enter");
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "filter-low-problem"),
            "Not a date: February 2026 has 28 days."
        );
        assert!(apply_off(window));
    });
    retype(cx, window, "2026-12-04");
    press(cx, window, "enter");
    filtered(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), ["2"]);
    });

    let shown = filter_by(cx, window, &[(3, Op::AtLeast, &["9:00"])]).await;
    assert_eq!(shown, ["2", "3"]);
    let shown = filter_by(cx, window, &[(2, Op::Greater, &["2026-12-04"])]).await;
    assert_eq!(shown, ["3"]);

    // A boolean: no value; `Enter` in the box applies.
    right_click(cx, window, head(4));
    click(cx, window, "menu-filter");
    check(cx, window, |window, cx| {
        assert_eq!(filter_open(window, cx), Some((4, Under::Header, Op::True)));
        assert!(window.try_find("filter-low-input").is_none());
    });
    press(cx, window, "enter");
    filtered(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), Vec::<String>::new(), "row 3 is not paid");
        assert_eq!(label(window, chip(4)), "paid is true");
    });
    let shown = filter_by(cx, window, &[(4, Op::Null, &[])]).await;
    assert_eq!(shown, ["3"]);
    let shown = filter_by(cx, window, &[(4, Op::False, &[])]).await;
    assert_eq!(shown, ["2"]);
}

/// The values of `sql`, read on a session of its own.
fn query(url: &str, sql: &str) -> Vec<Vec<String>> {
    let buffer = rows(url, sql);
    let rows = buffer.rows(0..buffer.len());
    rows.iter()
        .map(|row| {
            row.iter()
                .map(|value| qd_core::value_text(value, &mut String::new()).to_owned())
                .collect()
        })
        .collect()
}

/// Every row of `sql`.
fn rows(url: &str, sql: &str) -> std::sync::Arc<qd_engine::ResultBuffer> {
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
        assert_eq!(status.state, RunState::Done, "{sql}");
        let buffer = run.buffer().clone();
        let _ = session.close().await;
        buffer
    })
}

/// Filtered on every core, many rows pass as one thread would let them: in the order loaded, edited
/// values tested, kept rows kept.
#[test]
fn many_rows_filter_on_every_core_as_on_one() {
    let path: PathBuf = sqlite_file("filter-many.sqlite");
    let url = format!("sqlite://{}", path.display());
    let buffer = rows(
        &url,
        "with recursive c(n) as (select 0 union all select n + 1 from c where n < 99999)\n\
         select n, case when n % 11 = 0 then null else 'v' || (n % 13) end as t from c;",
    );
    assert_eq!(buffer.len(), 100_000);
    let condition = |col, op, values: &[&str]| {
        Condition::new(col, Kind::of_column(&buffer, col), op, values, false).unwrap()
    };
    let conditions = [
        condition(0, Op::AtLeast, &["20000"]),
        condition(1, Op::EndsWith, &["2"]),
    ];
    let none = (HashMap::new(), HashSet::new());
    let rows = filter::passing(&buffer, 0..100_000, &conditions, &none.0, &none.1);
    let expected: Vec<u32> = (20_000..100_000u32)
        .filter(|n| n % 11 != 0 && (n % 13) % 10 == 2)
        .collect();
    assert_eq!(rows, expected);

    let shown = HashMap::from([
        ((5, 1), qd_core::Value::Text("v2".into())),
        ((20_002, 1), qd_core::Value::Null),
    ]);
    let kept = HashSet::from([7]);
    let rows = filter::passing(
        &buffer,
        0..100_000,
        &[condition(1, Op::EndsWith, &["2"])],
        &shown,
        &kept,
    );
    assert_eq!(&rows[..4], [2, 5, 7, 12], "edited to pass, and kept");
    assert!(!rows.contains(&20_002), "edited to NULL");
    let tail = filter::passing(&buffer, 60_000..100_000, &[], &none.0, &none.1);
    assert_eq!(tail.first(), Some(&60_000));
    assert_eq!(tail.len(), 40_000);
}

/// A million rows filter, then sort, in under a second, off the UI thread, on an M1 Max. Measure
/// with `--release`.
#[test]
#[ignore = "a timing; run with --release -- --ignored"]
fn a_million_rows_filter_in_under_a_second() {
    let path: PathBuf = sqlite_file("filter-million.sqlite");
    let url = format!("sqlite://{}", path.display());
    let buffer = rows(
        &url,
        "with recursive c(n) as (select 1 union all select n + 1 from c where n < 1000000)\n\
         select n, 'Name ' || ((n * 7919) % 1000003) as name, \
             ((n * 37) % 1000) + 0.5 as amount from c;",
    );
    assert_eq!(buffer.len(), 1_000_000);
    let filter = [
        Condition::new(1, Kind::Text, Op::Contains, &["name 1"], false).unwrap(),
        Condition::new(2, Kind::Number, Op::Between, &["100", "899.5"], false).unwrap(),
    ];
    let by = [SortBy {
        col: 2,
        direction: Direction::Descending,
    }];
    let none = (HashMap::new(), HashSet::new());
    let mut times = Vec::new();
    for _ in 0..3 {
        let started = Instant::now();
        let rows = filter::passing(&buffer, 0..buffer.len(), &filter, &none.0, &none.1);
        let keys = order::keys(&buffer, 0..buffer.len(), &by, &none.0);
        let order = order::order_rows(&keys, &by, rows);
        let place = order::places_of(&order, buffer.len());
        times.push(started.elapsed());
        assert!(!order.is_empty());
        assert_eq!(place.len(), 1_000_000);
    }
    let best = times.iter().min().copied().unwrap();
    eprintln!("1,000,000 rows by two filters and a sort: {times:?}");
    assert!(best < Duration::from_secs(1), "{best:?}");
}
