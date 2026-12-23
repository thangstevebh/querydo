//! Sorting the loaded rows: a click on a column name, `⇧` + click, the column's menu, the strip of
//! chips, rows that come in later, edits, and Copy, Find and the value panel in the order the rows
//! show. Export keeps the order the database returned.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui_kit::component::table::TableState;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, Entity, Modifiers, ScrollDelta, TestAppContext,
    Window, point, px,
};
use qd_core::ConnectionConfig;
use qd_desktop::grid::ResultGrid;
use qd_desktop::order::{self, Direction, SortBy};
use qd_engine::{Engine, RunState, Secrets, Settings};

#[allow(dead_code)]
mod common;

use common::*;

/// Six fruits: names that differ only by case, a NULL name, an amount that ties, an integer
/// and a real that tie, and a NULL amount.
const FRUIT: &str = "select 1 as id, 'pear' as name, 3.5 as amount \
     union all select 2, 'Apple', null \
     union all select 3, 'apple', 12 \
     union all select 4, null, 3.5 \
     union all select 5, 'banana', 0.25 \
     union all select 6, 'Banana', 12.0;";

const ORDERS: &str = "select 1 as id, 'paid' as status, 64.5 as amount \
     union all select 2, 'pending', 129.5 \
     union all select 3, 'paid', 284.25 \
     union all select 4, 'pending', 12 \
     union all select 5, 'paid', null;";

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
         (3, 'paid', 284.25);";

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

fn shift_click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, move |window, cx| {
        window.click_with_modifiers(id, Modifiers::shift(), cx)
    });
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

/// The first column of the rows as they show.
fn ids(window: &Window, count: usize) -> Vec<String> {
    (0..count).map(|row| label(window, cell(row, 1))).collect()
}

/// The selected cell, as the result counts its columns.
fn selected(window: &Window, cx: &gpui_kit::App) -> Option<(usize, usize)> {
    let (row, col) = table(window, cx).read(cx).selected_cell()?;
    Some((row, col.checked_sub(1)?))
}

fn toast(window: &Window) -> String {
    label(window, "toast")
}

/// Waits for the sort, or the rows going into their places, to end.
async fn sorted(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the sort", |window, cx| {
        table(window, cx).read(cx).delegate().settled()
    })
    .await;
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
    window
}

async fn run(cx: &mut TestAppContext, window: AnyWindowHandle, sql: &str, rows: &str) {
    act(cx, window, |window, cx| {
        type_text(window, sql, cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", rows).await;
}

/// A click on a name sorts ascending, then descending, then puts the rows back as loaded: NULL
/// last both ways, text by Unicode without case then with it, numbers by value, ties in the
/// order they were loaded. The arrow is beside the name; the strip lists the order.
#[gpui_kit::test]
async fn a_click_on_a_column_name_sorts_up_down_and_back(cx: &mut TestAppContext) {
    let window = ran(cx, "sort-click.sqlite", FRUIT, "6 rows").await;
    check(cx, window, |window, _| {
        assert!(!shows(window, "sort-strip"), "no strip before a sort");
        assert_eq!(window.find(head(1)).description(), None);
    });

    click(cx, window, cell(4, 2));
    click(cx, window, head(1));
    sorted(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, 6), ["2", "3", "6", "5", "1", "4"]);
        assert_eq!(window.find(head(1)).description(), Some("ascending 1"));
        assert!(shows(window, "sort-strip"));
        assert_eq!(label(window, ("sort-chip", 1usize)), "name ascending");
        assert!(
            !shows(window, "sort-loaded"),
            "every row is loaded: the strip says nothing of loaded rows"
        );
        assert_eq!(label(window, cell(0, 0)), "1", "row numbers count as shown");
        assert_eq!(
            selected(window, cx),
            Some((3, 1)),
            "the selected cell stays on its row"
        );
        assert_eq!(label(window, "selected-cell"), "Row 4 · name");
    });

    click(cx, window, head(1));
    sorted(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(ids(window, 6), ["1", "5", "6", "3", "2", "4"]);
        assert_eq!(window.find(head(1)).description(), Some("descending 1"));
        assert_eq!(label(window, ("sort-chip", 1usize)), "name descending");
    });

    click(cx, window, head(1));
    sorted(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(ids(window, 6), ["1", "2", "3", "4", "5", "6"]);
        assert!(!shows(window, "sort-strip"));
        assert_eq!(window.find(head(1)).description(), None);
    });

    click(cx, window, head(2));
    sorted(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(ids(window, 6), ["5", "1", "4", "3", "6", "2"]);
    });
    click(cx, window, head(2));
    sorted(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(
            ids(window, 6),
            ["3", "6", "1", "4", "5", "2"],
            "12 and 12.0 tie and keep their order, NULL stays last"
        );
    });

    // The header of the row numbers sorts nothing.
    click(cx, window, ("col-header", 0usize));
    sorted(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(ids(window, 6), ["3", "6", "1", "4", "5", "2"]);
        assert_eq!(window.find(head(2)).description(), Some("descending 1"));
    });
}

/// `⇧` + click adds a column to the order, or turns it where it is; the headers number the
/// order; a chip's × takes its column out, Clear All all of them.
#[gpui_kit::test]
async fn shift_click_adds_a_column_and_the_chips_take_them_away(cx: &mut TestAppContext) {
    let window = ran(cx, "sort-shift.sqlite", ORDERS, "5 rows").await;
    click(cx, window, head(1));
    shift_click(cx, window, head(2));
    sorted(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(ids(window, 5), ["1", "3", "5", "4", "2"]);
        assert_eq!(window.find(head(1)).description(), Some("ascending 1"));
        assert_eq!(window.find(head(2)).description(), Some("ascending 2"));
    });
    shift_click(cx, window, head(2));
    sorted(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(ids(window, 5), ["3", "1", "5", "2", "4"]);
        assert_eq!(window.find(head(2)).description(), Some("descending 2"));
        assert_eq!(label(window, ("sort-chip", 1usize)), "status ascending");
        assert_eq!(label(window, ("sort-chip", 2usize)), "amount descending");
        let first = window.find(("sort-chip", 1usize)).bounds();
        let second = window.find(("sort-chip", 2usize)).bounds();
        assert!(first.right() < second.left(), "the chips go in the order");
        let clear = window.find("sort-clear").bounds();
        assert!(second.right() < clear.left(), "Clear All after the chips");
    });
    shift_click(cx, window, head(1));
    sorted(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(ids(window, 5), ["2", "4", "3", "1", "5"]);
        assert_eq!(
            window.find(head(1)).description(),
            Some("descending 1"),
            "turned where it is"
        );
    });

    click(cx, window, ("sort-chip-remove", 1usize));
    sorted(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(ids(window, 5), ["3", "2", "1", "4", "5"]);
        assert!(window.try_find(("sort-chip", 1usize)).is_none());
        assert_eq!(window.find(head(2)).description(), Some("descending 1"));
    });

    shift_click(cx, window, head(0));
    sorted(cx, window).await;
    click(cx, window, "sort-clear");
    sorted(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(ids(window, 5), ["1", "2", "3", "4", "5"]);
        assert!(!shows(window, "sort-strip"));
        assert_eq!(window.find(head(0)).description(), None);
        assert_eq!(window.find(head(2)).description(), None);
    });
}

/// A right-click on a header opens the column's menu, and underlines the header while it is
/// open. The menu sorts, clears, and copies the column in the order shown, or its name. Copy
/// takes rows in that order too.
#[gpui_kit::test]
async fn the_column_menu_sorts_and_copies(cx: &mut TestAppContext) {
    let window = ran(cx, "sort-menu.sqlite", FRUIT, "6 rows").await;
    right_click(cx, window, head(2));
    check(cx, window, |window, cx| {
        assert!(shows(window, "column-menu"));
        assert!(!shows(window, "grid-menu"));
        assert_eq!(table(window, cx).read(cx).delegate().menu_col, Some(2));
        assert_eq!(window.find("menu-sort-ascending").selected(), Some(false));
        assert_eq!(window.find("menu-sort-descending").selected(), Some(false));
        assert_eq!(window.find("menu-clear-sort").disabled(), Some(true));
        assert_ne!(window.find("menu-filter").disabled(), Some(true));
        assert_eq!(window.find("menu-clear-filter").disabled(), Some(true));
    });
    click(cx, window, "menu-sort-descending");
    sorted(cx, window).await;
    check(cx, window, |window, cx| {
        assert!(!shows(window, "column-menu"));
        assert_eq!(table(window, cx).read(cx).delegate().menu_col, None);
        assert_eq!(ids(window, 6), ["3", "6", "1", "4", "5", "2"]);
    });

    right_click(cx, window, head(2));
    check(cx, window, |window, _| {
        assert_eq!(window.find("menu-sort-descending").selected(), Some(true));
        assert_ne!(window.find("menu-clear-sort").disabled(), Some(true));
    });
    press(cx, window, "escape");

    right_click(cx, window, head(1));
    click(cx, window, "menu-copy-column");
    assert_eq!(clipboard(cx), "apple\nBanana\npear\n\nbanana\nApple");
    check(cx, window, |window, _| {
        assert!(
            toast(window).contains("Copied 6 values."),
            "{}",
            toast(window)
        );
    });

    right_click(cx, window, head(1));
    click(cx, window, "menu-copy-name");
    assert_eq!(clipboard(cx), "name");
    check(cx, window, |window, _| {
        assert!(toast(window).contains("Copied the name."));
    });

    // Rows picked on the numbers copy in the order they show.
    click(cx, window, cell(0, 0));
    shift_click(cx, window, cell(2, 0));
    let lines = check(cx, window, |window, _| {
        (0..3)
            .map(|row| {
                (1..4)
                    .map(|col| label(window, cell(row, col)))
                    .collect::<Vec<_>>()
                    .join("\t")
            })
            .collect::<Vec<_>>()
            .join("\n")
    });
    press(cx, window, "cmd-c");
    assert_eq!(clipboard(cx), lines);
    assert!(clipboard(cx).starts_with("3\tapple\t"), "{}", clipboard(cx));

    // The rows stay picked through a sort: the same rows, in their new places.
    click(cx, window, head(0));
    sorted(cx, window).await;
    press(cx, window, "cmd-c");
    assert!(clipboard(cx).starts_with("1\tpear\t"), "{}", clipboard(cx));
    assert_eq!(clipboard(cx).lines().count(), 3);

    right_click(cx, window, head(0));
    click(cx, window, "menu-clear-sort");
    sorted(cx, window).await;
    check(cx, window, |window, _| {
        assert!(!shows(window, "sort-strip"))
    });

    right_click(cx, window, cell(0, 1));
    check(cx, window, |window, cx| {
        assert!(shows(window, "grid-menu"), "a cell keeps its own menu");
        assert!(!shows(window, "column-menu"));
        assert_eq!(table(window, cx).read(cx).delegate().menu_col, None);
    });
}

/// Find goes through the cells in the order they show; the value panel counts rows as shown.
#[gpui_kit::test]
async fn find_and_the_value_panel_follow_the_order(cx: &mut TestAppContext) {
    let window = ran(cx, "sort-find.sqlite", FRUIT, "6 rows").await;
    click(cx, window, head(1));
    sorted(cx, window).await;
    click(cx, window, cell(0, 2));
    press(cx, window, "cmd-f");
    typed(cx, window, "an");
    label_starting(cx, window, "result-find-count", "1 of 2").await;
    check(cx, window, |window, cx| {
        assert_eq!(selected(window, cx), Some((2, 1)), "Banana shows first");
    });
    press(cx, window, "enter");
    check(cx, window, |window, cx| {
        assert_eq!(label(window, "result-find-count"), "2 of 2");
        assert_eq!(selected(window, cx), Some((3, 1)));
    });

    // Sorted the other way, Find stays on its cell and goes on in the new order.
    press(cx, window, "escape");
    click(cx, window, head(1));
    sorted(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(selected(window, cx), Some((1, 1)), "banana, now second");
    });

    press(cx, window, "space");
    let head = label_starting(cx, window, "value-head", "name ").await;
    assert_eq!(head, "name row 2 · 6 B");
}

/// Sorted, the rows that come in go into their places: the row at the top and the selected one
/// stay put, and scrolling to the end is not taken for a wish for more until the grid scrolls
/// again. Load 1,000 More asks for them.
#[gpui_kit::test]
async fn rows_that_come_in_go_into_their_places(cx: &mut TestAppContext) {
    let window = ran(cx, "sort-more.sqlite", NUMBERS, "200 rows loaded").await;
    click(cx, window, head(0));
    click(cx, window, head(0));
    sorted(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(ids(window, 3), ["200", "199", "198"]);
        assert_eq!(label(window, "sort-loaded"), "In the 200 loaded rows");
        assert!(shows(window, "load-more"));
    });
    right_click(cx, window, head(0));
    click(cx, window, "menu-copy-column");
    assert!(clipboard(cx).starts_with("200\n199\n"));
    assert_eq!(clipboard(cx).lines().count(), 200);
    check(cx, window, |window, _| {
        assert!(
            toast(window)
                .contains("Copied the 200 loaded values. The result has more rows on the server."),
            "{}",
            toast(window)
        );
    });
    click(cx, window, cell(5, 1));

    click(cx, window, "load-more");
    settle(cx, window, "1,200 rows in their places", |window, cx| {
        let grid = table(window, cx).read(cx).delegate();
        grid.loaded() >= 1200 && grid.row_count() == grid.loaded() && grid.settled()
    })
    .await;
    check(cx, window, |window, cx| {
        let table = table(window, cx);
        let table = table.read(cx);
        assert_eq!(table.delegate().loaded(), 1200);
        assert_eq!(label(window, "sort-loaded"), "In the 1,200 loaded rows");
        assert_eq!(selected(window, cx), Some((1005, 0)), "195 stays selected");
        assert_eq!(label(window, "selected-cell"), "Row 1006 · n");
        assert_eq!(
            table.visible_range().rows().start,
            1000,
            "200 stays at the top"
        );
        assert_eq!(label(window, cell(1000, 1)), "200");
        assert_eq!(label(window, cell(1005, 1)), "195");
    });

    // The rows in view are near the end, yet no more come without a scroll.
    pause(cx).await;
    check(cx, window, |window, cx| {
        assert_eq!(table(window, cx).read(cx).delegate().loaded(), 1200);
    });
    act(cx, window, |window, cx| {
        window.scroll(
            "result-grid",
            ScrollDelta::Pixels(point(px(0.), px(-30.))),
            cx,
        )
    });
    settle(cx, window, "2,200 rows in their places", |window, cx| {
        let grid = table(window, cx).read(cx).delegate();
        grid.loaded() >= 2200 && grid.row_count() == grid.loaded() && grid.settled()
    })
    .await;
    pause(cx).await;
    check(cx, window, |window, cx| {
        assert_eq!(
            table(window, cx).read(cx).delegate().loaded(),
            2200,
            "one scroll, one batch"
        );
        assert_eq!(label(window, "selected-cell"), "Row 2006 · n");
    });

    click(cx, window, "sort-clear");
    sorted(cx, window).await;
    check(cx, window, |window, _| {
        assert!(
            !shows(window, "load-more"),
            "unsorted, scrolling loads more"
        );
        assert_eq!(label(window, "selected-cell"), "Row 195 · n");
    });
}

/// An edit keyed by its row: sorted, the cell edited stays where it is, a new sort places it by
/// the value it shows, and the save changes the right rows. Export writes the rows as the
/// database returned them.
#[gpui_kit::test]
async fn an_edit_stays_on_its_row_and_saves_there(cx: &mut TestAppContext) {
    let path = sqlite_file("sort-edit.sqlite");
    let url = format!("sqlite://{}", path.display());
    build(&url, SHOP);
    let window = window_on(cx, &url).await;
    run(cx, window, "select * from orders order by id", "3 rows").await;
    label_starting(cx, window, "edit-state", "main.orders · editable").await;
    click(cx, window, head(2));
    click(cx, window, head(2));
    sorted(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(ids(window, 3), ["3", "2", "1"]);
    });

    act(cx, window, |window, cx| window.double_click(cell(0, 3), cx));
    typed(cx, window, "1");
    press(cx, window, "enter");
    act(cx, window, |window, cx| window.double_click(cell(2, 2), cx));
    typed(cx, window, "shipped");
    press(cx, window, "enter");
    check(cx, window, |window, _| {
        assert_eq!(ids(window, 3), ["3", "2", "1"], "an edit moves no row");
        assert_eq!(label(window, cell(0, 3)), "1");
        assert_eq!(label(window, cell(2, 2)), "shipped");
        assert_eq!(label(window, "edit-bar"), "2 rows changed · 2 cells");
    });

    right_click(cx, window, head(2));
    click(cx, window, "menu-sort-descending");
    sorted(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(
            ids(window, 3),
            ["2", "1", "3"],
            "sorted again by the values shown"
        );
    });

    click(cx, window, "review-edits");
    settle(cx, window, "the preview", |window, _| {
        shows(window, "save-dialog")
    })
    .await;
    press(cx, window, "enter");
    label_starting(cx, window, "edit-notice", "Saved ").await;
    run_ended(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(ids(window, 3), ["2", "1", "3"]);
        assert_eq!(label(window, cell(2, 3)), "1");
    });
    let saved = query(&url, "select id, status, amount from orders order by id");
    assert_eq!(
        saved,
        [
            ["1", "shipped", "64.5"],
            ["2", "pending", "129.5"],
            ["3", "paid", "1"]
        ]
    );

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
    assert_eq!(ids, ["1", "2", "3"], "{text}");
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

/// Sorted on every core, many rows go as one thread would put them: the keys of each part in their
/// rows, ties in the order loaded, new rows merged into their places.
#[test]
fn many_rows_sort_on_every_core_as_on_one() {
    let path: PathBuf = sqlite_file("sort-many.sqlite");
    let url = format!("sqlite://{}", path.display());
    let buffer = rows(
        &url,
        "with recursive c(n) as (select 0 union all select n + 1 from c where n < 99999)\n\
         select n, n % 7 as k, case when n % 11 = 0 then null else 'v' || (n % 13) end as t \
         from c;",
    );
    assert_eq!(buffer.len(), 100_000);
    let by = [
        SortBy {
            col: 2,
            direction: Direction::Descending,
        },
        SortBy {
            col: 1,
            direction: Direction::Ascending,
        },
    ];
    let keys = order::keys(&buffer, 0..buffer.len(), &by, &HashMap::new());
    let order = order::order(&keys, &by, buffer.len());

    let values: Vec<(Option<String>, i64)> = (0..100_000i64)
        .map(|n| ((n % 11 != 0).then(|| format!("v{}", n % 13)), n % 7))
        .collect();
    let mut expected: Vec<u32> = (0..100_000).collect();
    expected.sort_by(|&a, &b| {
        let (a_text, a_k) = &values[a as usize];
        let (b_text, b_k) = &values[b as usize];
        let text = match (a_text, b_text) {
            (Some(a), Some(b)) => b.cmp(a),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        };
        text.then(a_k.cmp(b_k))
    });
    assert_eq!(order, expected);

    let first = order::order(&keys, &by, 60_000);
    let old = vec![keys[0][..60_000].to_vec(), keys[1][..60_000].to_vec()];
    let new = vec![keys[0][60_000..].to_vec(), keys[1][60_000..].to_vec()];
    let merged = order::merge(&old, &new, &by, &first, 60_000);
    assert_eq!(
        merged, expected,
        "the rows that come later go where a whole sort puts them"
    );
}

/// A million rows sort in under a second, off the UI thread, on an M1 Max. Measure with
/// `--release`.
#[test]
#[ignore = "a timing; run with --release -- --ignored"]
fn a_million_rows_sort_in_under_a_second() {
    let path: PathBuf = sqlite_file("sort-million.sqlite");
    let url = format!("sqlite://{}", path.display());
    let buffer = rows(
        &url,
        "with recursive c(n) as (select 1 union all select n + 1 from c where n < 1000000)\n\
         select n, 'name ' || ((n * 7919) % 1000003) as name, \
             ((n * 37) % 1000) + 0.5 as amount from c;",
    );
    assert_eq!(buffer.len(), 1_000_000);
    let by = [
        SortBy {
            col: 1,
            direction: Direction::Ascending,
        },
        SortBy {
            col: 2,
            direction: Direction::Descending,
        },
    ];
    let mut times = Vec::new();
    for _ in 0..3 {
        let started = Instant::now();
        let keys = order::keys(&buffer, 0..buffer.len(), &by, &HashMap::new());
        let order = order::order(&keys, &by, buffer.len());
        let place = order::places(&order);
        times.push(started.elapsed());
        assert_eq!(place.len(), 1_000_000);
    }
    let best = times.iter().min().copied().unwrap();
    eprintln!("1,000,000 rows by two columns: {times:?}");
    assert!(best < Duration::from_secs(1), "{best:?}");
}
