//! The bar of picked rows: it takes the place of the line under the grid from two rows picked on
//! their numbers; Copy, Export Selection… and × on it; `⌘A` and `Esc` in the grid; the rows shown
//! after a sort and a filter; rows loaded later; values saved and not saved in the file; and Export
//! Selection… of Data as SQL INSERT on the five databases of `docker/compose.yml`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::component::table::{TableDelegate as _, TableState};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ClipboardItem, ElementId, Entity, Modifiers,
    ScrollDelta, TestAppContext, Window, point, px,
};
use qd_desktop::filter::{Condition, Kind, Op};
use qd_desktop::grid::ResultGrid;
use qd_desktop::order::{Direction, SortBy};
use qd_desktop::result::count;

#[allow(dead_code)]
mod common;

use common::*;

/// Every note is text, so Copy writes no empty cell.
const ORDERS: &str = "create table orders(
         id integer primary key,
         status text not null,
         note text,
         amount real
     );
     insert into orders values
         (1, 'paid', 'a', 64.5),
         (2, 'pending', 'b', 129.5),
         (3, 'paid', 'gift wrap', 284.25),
         (4, 'open', 'rush', 99.5),
         (5, 'paid', 'x', 150.25);";

fn table(window: &Window, cx: &App) -> Entity<TableState<ResultGrid>> {
    main_window(window, cx)
        .read(cx)
        .active_query()
        .and_then(|tab| tab.read(cx).shown_table())
        .expect("a grid")
}

/// The first column of every row shown, drawn or not.
fn ids(window: &Window, cx: &App) -> Vec<String> {
    let table = table(window, cx);
    let grid = table.read(cx).delegate();
    (0..grid.row_count())
        .map(|row| grid.cell_text(row, 1, cx))
        .collect()
}

fn picked(window: &Window, cx: &App) -> usize {
    table(window, cx).read(cx).delegate().selected_rows().len()
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, move |window, cx| window.click(id, cx));
}

fn click_with(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: impl Into<ElementId>,
    modifiers: Modifiers,
) {
    let id = id.into();
    act(cx, window, move |window, cx| {
        window.click_with_modifiers(id, modifiers, cx)
    });
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    act(cx, window, |window, cx| keys(window, &[key], cx));
}

fn check<T>(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    f: impl FnOnce(&Window, &App) -> T,
) -> T {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        f(window, cx)
    })
    .unwrap()
}

/// The bar's words, or `None` while the line under the grid shows.
fn bar(window: &Window) -> Option<String> {
    window
        .try_find("selection-rows")
        .map(|found| found.label().unwrap_or_default().to_owned())
}

/// What the footer is: the bar of picked rows says so.
fn footer_picked(window: &Window) -> bool {
    window.find("result-footer").description() == Some("picked")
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

/// A SQLite tab with the orders, sorted by id: an editable result.
async fn orders_window(cx: &mut TestAppContext, name: &str) -> AnyWindowHandle {
    let url = format!("sqlite://{}", sqlite_file(name).display());
    build(&url, ORDERS);
    let window = window_on(cx, &url).await;
    act(cx, window, |window, cx| {
        type_text(window, "select * from orders order by id", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "5 rows").await;
    label_starting(cx, window, "edit-state", "main.orders · editable").await;
    window
}

fn tab_title(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    check(cx, window, |window, cx| {
        main_window(window, cx)
            .read(cx)
            .active_query()
            .unwrap()
            .read(cx)
            .title()
            .to_string()
    })
}

/// Waits for the sort or the filter to end.
async fn arranged(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the sort or the filter", |window, cx| {
        table(window, cx).read(cx).delegate().settled()
    })
    .await;
}

/// Filters the grid as Apply does.
async fn filter_by(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    conditions: &[(usize, Op, &str)],
) {
    act(cx, window, |window, cx| {
        let table = table(window, cx);
        let buffer = table.read(cx).delegate().buffer().unwrap();
        let conditions: Vec<Condition> = conditions
            .iter()
            .map(|(col, op, value)| {
                Condition::new(*col, Kind::of_column(&buffer, *col), *op, &[*value], false).unwrap()
            })
            .collect();
        table.update(cx, |table, cx| ResultGrid::filter_by(table, conditions, cx));
    });
    arranged(cx, window).await;
}

/// Export Selection… of the bar, then the dialog.
async fn open_selection_dialog(cx: &mut TestAppContext, window: AnyWindowHandle) {
    click(cx, window, "selection-export");
    settle(cx, window, "the dialog", |window, _| {
        shows(window, "export-dialog")
    })
    .await;
}

/// `Enter` in the dialog, then the save panel answers `path`.
async fn choose(cx: &mut TestAppContext, window: AnyWindowHandle, path: &Path) {
    press(cx, window, "enter");
    settle(cx, window, "the dialog to close", |window, _| {
        !shows(window, "export-dialog")
    })
    .await;
    assert!(cx.did_prompt_for_new_path(), "the save panel opens");
    let path = path.to_owned();
    cx.simulate_new_path_selection(move |_| Some(path));
}

/// The file once its last line is written.
async fn written(cx: &mut TestAppContext, path: &Path, last: &str) -> String {
    cx.executor().allow_parking();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && text.ends_with(last)
        {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "{} never written",
            path.display()
        );
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// From two rows picked the footer is the bar: Shift picks the rows from the last one picked,
/// ⌘ adds or takes one away. Copy copies as `⌘C` does, rows in the order they show; × brings
/// the line back. A new run leaves nothing picked.
#[gpui_kit::test]
async fn sqlite_the_bar_from_two_rows(cx: &mut TestAppContext) {
    let window = orders_window(cx, "bar.sqlite").await;
    check(cx, window, |window, _| {
        assert_eq!(bar(window), None);
        assert!(!footer_picked(window));
        assert!(shows(window, "footer-export"));
    });

    click(cx, window, cell(0, 0));
    check(cx, window, |window, cx| {
        assert_eq!(picked(window, cx), 1);
        assert_eq!(bar(window), None, "one row keeps the line");
    });
    click_with(cx, window, cell(2, 0), one_more());
    check(cx, window, |window, _| {
        assert_eq!(bar(window).as_deref(), Some("2 rows selected"));
        assert!(footer_picked(window));
        assert!(
            !shows(window, "footer-export"),
            "the bar takes the line's place"
        );
        assert!(!shows(window, "result-rows"));
        assert!(shows(window, "selection-copy"));
        assert_ne!(window.find("selection-export").disabled(), Some(true));
        assert!(shows(window, "selection-clear"));
    });
    click_with(cx, window, cell(4, 0), Modifiers::shift());
    check(cx, window, |window, _| {
        assert_eq!(
            bar(window).as_deref(),
            Some("3 rows selected"),
            "rows 3 to 5"
        );
    });
    click_with(cx, window, cell(0, 0), one_more());
    click_with(cx, window, cell(3, 0), one_more());
    check(cx, window, |window, _| {
        assert_eq!(
            bar(window).as_deref(),
            Some("3 rows selected"),
            "rows 1, 3, 5"
        );
    });

    let rows = "1\tpaid\ta\t64.5\n3\tpaid\tgift wrap\t284.25\n5\tpaid\tx\t150.25";
    click(cx, window, "selection-copy");
    assert_eq!(clipboard(cx), rows);
    label_starting(cx, window, "toast", "Copied 3 rows.").await;
    cx.write_to_clipboard(ClipboardItem::new_string("other".into()));
    press(cx, window, "cmd-c");
    assert_eq!(clipboard(cx), rows, "as ⌘C");

    check(cx, window, |window, _| {
        let toast = window.find("toast").bounds();
        let line = window.find("result-footer").bounds();
        assert_eq!(toast.bottom(), line.top() - px(12.), "over the bar");
        for button in ["selection-copy", "selection-export", "selection-clear"] {
            let button = window.find(button).bounds();
            assert!(!toast.intersects(&button), "{button:?}");
        }
    });
    click(cx, window, "selection-clear");
    check(cx, window, |window, cx| {
        assert_eq!(bar(window), None);
        assert!(!footer_picked(window));
        assert!(shows(window, "footer-export"));
        assert_eq!(picked(window, cx), 0);
        let toast = window.find("toast").bounds();
        assert!(!toast.intersects(&window.find("footer-export").bounds()));
    });
    click(cx, window, "messages-tab");
    check(cx, window, |window, _| {
        let toast = window.find("toast").bounds();
        let status = window.find("status-bar").bounds();
        assert_eq!(
            toast.bottom(),
            status.top() - px(12.),
            "Messages has no line"
        );
    });
    act(cx, window, |window, cx| {
        let id = result_tab_ids(window).pop().expect("a result tab");
        window.click(id, cx);
    });

    click(cx, window, cell(1, 0));
    click_with(cx, window, cell(3, 0), Modifiers::shift());
    check(cx, window, |window, _| {
        assert_eq!(bar(window).as_deref(), Some("3 rows selected"));
    });
    click(cx, window, "editor-area");
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "result-rows", "5 rows").await;
    run_ended(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(bar(window), None, "a new result has nothing picked");
        assert_eq!(picked(window, cx), 0);
    });
}

/// Copy in the menu of a cell: that cell, whatever is selected elsewhere, or all of what is picked
/// when the cell is part of it. `⌘C` stays with the selection.
#[gpui_kit::test]
async fn sqlite_copy_in_the_menu_takes_the_cell_right_clicked(cx: &mut TestAppContext) {
    let window = orders_window(cx, "menu-copy.sqlite").await;
    let copy = |cx: &mut TestAppContext, at: (usize, usize), item: &'static str| {
        cx.write_to_clipboard(ClipboardItem::new_string("before".into()));
        act(cx, window, |window, cx| {
            window.right_click(cell(at.0, at.1), cx);
            window.render_frame(cx);
        });
        click(cx, window, item);
        clipboard(cx)
    };

    assert_eq!(copy(cx, (2, 1), "menu-copy"), "3", "nothing selected");
    assert_eq!(copy(cx, (2, 1), "menu-copy-headers"), "id\n3");
    assert_eq!(
        copy(cx, (4, 0), "menu-copy"),
        "5\tpaid\tx\t150.25",
        "the number of a row"
    );

    click(cx, window, cell(0, 1));
    assert_eq!(copy(cx, (3, 1), "menu-copy"), "4", "another cell selected");
    assert_eq!(copy(cx, (0, 1), "menu-copy"), "1");
    copy(cx, (3, 1), "menu-copy");
    press(cx, window, "cmd-c");
    assert_eq!(clipboard(cx), "1", "the keys take the cell selected");

    click_with(cx, window, cell(1, 1), Modifiers::shift());
    assert_eq!(copy(cx, (1, 1), "menu-copy"), "1\n2", "in the block");
    assert_eq!(copy(cx, (4, 1), "menu-copy"), "5", "outside it");
    assert_eq!(copy(cx, (0, 2), "menu-copy"), "paid", "beside it");

    click(cx, window, cell(0, 0));
    click_with(cx, window, cell(4, 0), one_more());
    let rows = "1\tpaid\ta\t64.5\n5\tpaid\tx\t150.25";
    assert_eq!(copy(cx, (4, 2), "menu-copy"), rows, "in a row picked");
    assert_eq!(copy(cx, (0, 0), "menu-copy"), rows);
    assert_eq!(copy(cx, (2, 1), "menu-copy"), "3", "in a row not picked");
    press(cx, window, "cmd-c");
    assert_eq!(clipboard(cx), rows);
}

/// `⌘A` in the grid picks every row; `Esc` lets them go, after what is over them: the grid's
/// menu, then the rows. With a cell selected, `Esc` lets the cell go as before; a cell edited
/// lets the rows go, and its `Esc` closes the editor. In the editor `⌘A` selects the text, and
/// Find's `Esc` closes Find only.
#[gpui_kit::test]
async fn sqlite_select_all_and_esc(cx: &mut TestAppContext) {
    let window = orders_window(cx, "keys.sqlite").await;

    click(cx, window, cell(1, 2));
    check(cx, window, |window, _| {
        assert!(shows(window, "selected-cell"))
    });
    press(cx, window, "cmd-a");
    check(cx, window, |window, cx| {
        assert_eq!(bar(window).as_deref(), Some("5 rows selected"));
        assert_eq!(picked(window, cx), 5);
        assert_eq!(table(window, cx).read(cx).selected_cell(), None);
    });
    press(cx, window, "escape");
    check(cx, window, |window, cx| {
        assert_eq!(bar(window), None);
        assert_eq!(picked(window, cx), 0);
    });

    click(cx, window, cell(1, 2));
    press(cx, window, "escape");
    check(cx, window, |window, cx| {
        assert!(!shows(window, "selected-cell"), "the table's own Esc");
        assert_eq!(table(window, cx).read(cx).selected_cell(), None);
    });

    click(cx, window, cell(0, 0));
    click_with(cx, window, cell(1, 0), one_more());
    act(cx, window, |window, cx| {
        window.right_click("result-grid", cx)
    });
    check(cx, window, |window, _| {
        assert!(shows(window, "grid-menu"));
        assert_eq!(bar(window).as_deref(), Some("2 rows selected"));
    });
    click(cx, window, "menu-copy");
    assert_eq!(
        clipboard(cx),
        "1\tpaid\ta\t64.5\n2\tpending\tb\t129.5",
        "the menu's Copy takes the rows"
    );
    check(cx, window, |window, _| {
        assert!(!shows(window, "grid-menu"));
        assert_eq!(bar(window).as_deref(), Some("2 rows selected"));
    });
    press(cx, window, "escape");
    check(cx, window, |window, _| assert_eq!(bar(window), None));

    click(cx, window, cell(0, 0));
    click_with(cx, window, cell(2, 0), one_more());
    act(cx, window, |window, cx| window.double_click(cell(1, 2), cx));
    check(cx, window, |window, cx| {
        assert!(shows(window, "cell-editor"));
        assert_eq!(picked(window, cx), 0, "a cell lets the rows go");
        assert_eq!(bar(window), None);
    });
    press(cx, window, "escape");
    check(cx, window, |window, _| {
        assert!(!shows(window, "cell-editor"), "the editor's Esc");
        assert!(shows(window, "selected-cell"));
    });

    click(cx, window, cell(0, 0));
    click_with(cx, window, cell(4, 0), Modifiers::shift());
    press(cx, window, "cmd-f");
    check(cx, window, |window, _| {
        assert!(shows(window, "result-find-bar"))
    });
    press(cx, window, "escape");
    check(cx, window, |window, _| {
        assert!(!shows(window, "result-find-bar"));
        assert_eq!(
            bar(window).as_deref(),
            Some("5 rows selected"),
            "Find's Esc"
        );
    });
    click(cx, window, "selection-clear");

    click(cx, window, "editor-area");
    press(cx, window, "cmd-a");
    assert_eq!(
        selected_text(cx, window),
        "select * from orders order by id"
    );
    check(cx, window, |window, cx| {
        assert_eq!(bar(window), None, "the editor's ⌘A");
        assert_eq!(picked(window, cx), 0);
    });
}

/// Sorted and filtered, `⌘A` picks the rows shown; Copy and Export Selection… take them in the
/// order they show. A filter lets go the picked rows it keeps out; with one left the line
/// comes back.
#[gpui_kit::test]
async fn sqlite_the_rows_shown_in_their_order(cx: &mut TestAppContext) {
    let window = orders_window(cx, "shown.sqlite").await;
    act(cx, window, |window, cx| {
        let by = vec![SortBy {
            col: 3,
            direction: Direction::Descending,
        }];
        table(window, cx).update(cx, |table, cx| ResultGrid::sort_by(table, by, cx));
    });
    arranged(cx, window).await;
    filter_by(cx, window, &[(3, Op::Greater, "100")]).await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), ["3", "5", "2"]);
    });

    click(cx, window, cell(0, 2));
    press(cx, window, "cmd-a");
    check(cx, window, |window, _| {
        assert_eq!(
            bar(window).as_deref(),
            Some("3 rows selected"),
            "the rows shown"
        );
    });
    click(cx, window, "selection-copy");
    assert_eq!(
        clipboard(cx),
        "3\tpaid\tgift wrap\t284.25\n5\tpaid\tx\t150.25\n2\tpending\tb\t129.5"
    );

    open_selection_dialog(cx, window).await;
    let title = tab_title(cx, window);
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "export-subtitle"),
            format!("3 selected rows of {title}")
        );
        assert_eq!(
            label(window, "export-source"),
            "querydo writes the 3 selected rows from memory, in the order they show; the query \
             does not run again."
        );
        assert!(!shows(window, "export-unsaved"));
    });
    click(cx, window, "format-csv");
    let path = empty_dir().join("orders.csv");
    choose(cx, window, &path).await;
    let text = written(cx, &path, "2,pending,b,129.5\n").await;
    assert_eq!(
        text,
        "id,status,note,amount\n3,paid,gift wrap,284.25\n5,paid,x,150.25\n2,pending,b,129.5\n"
    );
    label_starting(
        cx,
        window,
        "messages-notice",
        "Exported 3 rows (1 KB) to orders.csv",
    )
    .await;
    run_ended(cx, window).await;

    act(cx, window, |window, cx| {
        let id = result_tab_ids(window).pop().expect("a result tab");
        window.click(id, cx);
    });
    check(cx, window, |window, _| {
        assert_eq!(
            bar(window).as_deref(),
            Some("3 rows selected"),
            "they stay picked"
        );
    });
    filter_by(cx, window, &[]).await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx).len(), 5);
        assert_eq!(bar(window).as_deref(), Some("3 rows selected"));
    });
    filter_by(cx, window, &[(3, Op::Greater, "200")]).await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), ["3"]);
        assert_eq!(picked(window, cx), 1);
        assert_eq!(bar(window), None, "one picked row left: the line");
        assert!(shows(window, "footer-export"));
    });
}

/// Rows that come in later keep the rows picked and are not picked themselves; `⌘A` then takes
/// every row loaded, not those still on the server. Export Selection… writes them all, past the
/// parts of 1,000 rows the writer reads them in.
#[gpui_kit::test]
async fn sqlite_rows_that_come_in_later(cx: &mut TestAppContext) {
    let url = format!("sqlite://{}", sqlite_file("more.sqlite").display());
    let window = window_on(cx, &url).await;
    act(cx, window, |window, cx| {
        type_text(
            window,
            "with recursive c(n) as (select 1 union all select n + 1 from c where n < 1500)\n\
             select n from c",
            cx,
        );
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "200 rows loaded").await;

    click(cx, window, cell(0, 0));
    press(cx, window, "cmd-a");
    check(cx, window, |window, _| {
        assert_eq!(bar(window).as_deref(), Some("200 rows selected"));
    });
    act(cx, window, |window, cx| {
        table(window, cx).read(cx).delegate().load_more_rows()
    });
    settle(cx, window, "1,200 rows taken in", |window, cx| {
        let grid = table(window, cx).read(cx).delegate();
        grid.loaded() >= 1200 && grid.taken() == grid.loaded() && grid.settled()
    })
    .await;
    check(cx, window, |window, cx| {
        assert!(table(window, cx).read(cx).delegate().more());
        assert_eq!(bar(window).as_deref(), Some("200 rows selected"));
        assert_eq!(picked(window, cx), 200);
    });

    press(cx, window, "cmd-a");
    check(cx, window, |window, cx| {
        assert_eq!(bar(window).as_deref(), Some("1,200 rows selected"));
        assert_eq!(picked(window, cx), 1200);
    });
    open_selection_dialog(cx, window).await;
    let title = tab_title(cx, window);
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "export-subtitle"),
            format!("1,200 selected rows of {title}")
        );
    });
    click(cx, window, "format-csv");
    let path = empty_dir().join("numbers.csv");
    choose(cx, window, &path).await;
    let text = written(cx, &path, "\n1200\n").await;
    let expected: String = std::iter::once("n".to_owned())
        .chain((1..=1200).map(|n| n.to_string()))
        .map(|line| line + "\n")
        .collect();
    assert_eq!(text, expected);
}

/// Export Selection… can write every row of the result instead: the box is off each time the dialog
/// opens, and on, the dialog says what Export… says. At the memory limit the grid stops, and its
/// message says that Export… writes every row: the file has them all.
#[gpui_kit::test]
async fn sqlite_every_row_of_the_result(cx: &mut TestAppContext) {
    let url = format!("sqlite://{}", sqlite_file("every.sqlite").display());
    let saved = store(&[("shop", &url)]);
    let window = open_with_memory_cap(cx, &saved, 16 << 10);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, _| window.activate_window());
    act(cx, window, |window, cx| {
        type_text(
            window,
            "with recursive c(n) as (select 1 union all select n + 1 from c where n < 3000)\n\
             select n, printf('%080d', n) as wide from c",
            cx,
        );
        keys(window, &["cmd-enter"], cx);
    });
    settle(cx, window, "the memory limit", |window, _| {
        window
            .try_find("result-rows")
            .and_then(|found| {
                found
                    .label()
                    .map(|label| label.ends_with("memory limit reached"))
            })
            .unwrap_or(false)
    })
    .await;
    let loaded = check(cx, window, |window, cx| {
        let message = label(window, "result-message");
        assert!(message.starts_with("Stopped at this tab's"), "{message}");
        assert!(message.ends_with(" Export… writes every row."), "{message}");
        table(window, cx).read(cx).delegate().loaded()
    });
    assert!(loaded < 3000, "{loaded} rows loaded");

    click(cx, window, "footer-export");
    settle(cx, window, "the dialog", |window, _| {
        shows(window, "export-dialog")
    })
    .await;
    check(cx, window, |window, _| {
        assert!(!shows(window, "export-every-row"), "Export… has no box");
    });
    press(cx, window, "escape");

    click(cx, window, cell(0, 0));
    press(cx, window, "cmd-a");
    let title = tab_title(cx, window);
    let selection = format!(
        "querydo writes the {} selected rows from memory, in the order they show; the query \
         does not run again.",
        count(loaded)
    );
    open_selection_dialog(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "export-every-row"),
            format!(
                "Every row of the result, not only the {} selected",
                count(loaded)
            )
        );
        assert_eq!(window.find("export-every-row").checked(), Some(false));
        assert_eq!(label(window, "export-source"), selection);
    });
    click(cx, window, "export-every-row");
    check(cx, window, |window, _| {
        assert_eq!(window.find("export-every-row").checked(), Some(true));
        assert_eq!(label(window, "export-subtitle"), format!("{title} on shop"));
        assert_eq!(
            label(window, "export-source"),
            format!(
                "{} rows are loaded, and the result has more. Export runs the query again on a \
                 new connection to shop and writes every row to the file. You can keep working in \
                 this tab. Rows may differ from what you see.",
                count(loaded)
            )
        );
    });
    click(cx, window, "export-every-row");
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "export-subtitle"),
            format!("{} selected rows of {title}", count(loaded))
        );
        assert_eq!(label(window, "export-source"), selection);
    });
    click(cx, window, "export-every-row");
    click(cx, window, "format-csv");
    let path = empty_dir().join("numbers.csv");
    choose(cx, window, &path).await;
    let text = written(cx, &path, &format!("\n3000,{:080}\n", 3000)).await;
    assert_eq!(text.lines().count(), 3001);
    assert!(text.starts_with("n,wide\n1,"));
    export_ended(cx, window).await;
    act(cx, window, |window, cx| {
        let id = result_tab_ids(window).pop().expect("a result tab");
        window.click(id, cx);
    });

    check(cx, window, |window, _| {
        assert_eq!(
            bar(window),
            Some(format!("{} rows selected", count(loaded))),
            "the rows stay picked"
        );
    });
    open_selection_dialog(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(
            window.find("export-every-row").checked(),
            Some(false),
            "off again"
        );
    });
}

/// Exporting the rows picked: a cell saved since the read has the value the server stored, in its
/// row's place in the file; a cell not saved the one read. The dialog counts only the picked rows
/// with cells not saved.
#[gpui_kit::test]
async fn sqlite_saved_and_unsaved_cells_of_the_picked_rows(cx: &mut TestAppContext) {
    let window = orders_window(cx, "cells.sqlite").await;
    edit(cx, window, 2, 3, "saved", "enter");
    click(cx, window, "review-edits");
    settle(cx, window, "the preview", |window, _| {
        shows(window, "save-dialog")
    })
    .await;
    press(cx, window, "enter");
    label_starting(cx, window, "edit-notice", "Saved ").await;
    run_ended(cx, window).await;
    edit(cx, window, 0, 3, "not saved", "enter");
    edit(cx, window, 3, 3, "not picked", "enter");

    click(cx, window, cell(0, 0));
    click_with(cx, window, cell(2, 0), one_more());
    open_selection_dialog(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "export-unsaved"),
            "1 row has unsaved edits. The file has the values in the database."
        );
    });
    click(cx, window, "format-json");
    let path = empty_dir().join("orders.json");
    choose(cx, window, &path).await;
    let text = written(cx, &path, "]\n").await;
    assert_eq!(
        text,
        "[\n{\"id\":1,\"status\":\"paid\",\"note\":\"a\",\"amount\":64.5},\n\
         {\"id\":3,\"status\":\"paid\",\"note\":\"saved\",\"amount\":284.25}\n]\n"
    );
    label_starting(
        cx,
        window,
        "messages-notice",
        "Exported 2 rows (1 KB) to orders.json",
    )
    .await;
}

/// Double-clicks a cell, types `text` over what it held, then presses `key`.
/// The rows on the screen stay until those of the next read come, which take their room too.
#[gpui_kit::test]
async fn sqlite_full_data_reads_again_as_far_as_before(cx: &mut TestAppContext) {
    let url = format!("sqlite://{}", sqlite_file("full.sqlite").display());
    build(
        &url,
        "create table numbers (n integer primary key);
         insert into numbers
             with recursive c(n) as (select 1 union all select n + 1 from c where n < 3000)
             select n from c;",
    );
    let saved = store(&[("shop", &url)]);
    let window = open_with_memory_cap(cx, &saved, 40_000);
    open_data(cx, window, "shop", "main", "numbers").await;
    let full = scrolled_to_the_cap(cx, window).await;
    assert_eq!(full, "1,200 rows · memory limit reached");
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "result-rows", "200 rows loaded").await;
    assert_eq!(scrolled_to_the_cap(cx, window).await, full);
}

/// Scrolls until the tab is full; the line under the rows then.
async fn scrolled_to_the_cap(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    for _ in 0..60 {
        act(cx, window, |window, cx| {
            let down = ScrollDelta::Pixels(point(px(0.), px(-4000.)));
            window.scroll("result-grid", down, cx);
            window.render_frame(cx);
        });
        let line = cx
            .update_window(window, |_, window, _| {
                window
                    .try_find("result-rows")
                    .and_then(|found| found.label().map(str::to_owned))
            })
            .unwrap()
            .unwrap_or_default();
        if line.ends_with("memory limit reached") {
            return line;
        }
        pause(cx).await;
    }
    panic!("the tab is not full");
}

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

const SCHEMA: &str = "qd_desktop_row_selection";

/// Four fruits; the names show in the file whatever the dialect quotes.
fn items(namespace: &str, text: &str) -> String {
    format!(
        "create table {namespace}.items (id int primary key, name {text} not null);
         insert into {namespace}.items values (1, 'apple'), (2, 'banana'), (3, 'cherry'), \
         (4, 'damson');"
    )
}

/// Data of `items`: the rows with ids 3 and 1 picked, Export Selection… as SQL INSERT writes
/// those two, in the order they show, and the grid keeps them picked.
async fn exports_picked_data(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    connection: &str,
    namespace: &str,
) {
    open_data(cx, window, connection, namespace, "items").await;
    let shown = check(cx, window, ids);
    let at = |id: &str| shown.iter().position(|shown| shown == id).expect(id);
    click(cx, window, cell(at("3"), 0));
    click_with(cx, window, cell(at("1"), 0), one_more());
    check(cx, window, |window, _| {
        assert_eq!(bar(window).as_deref(), Some("2 rows selected"));
    });
    open_selection_dialog(cx, window).await;
    check(cx, window, |window, _| {
        assert_eq!(label(window, "export-subtitle"), "2 selected rows of items");
        assert_eq!(
            label(window, "export-source"),
            "querydo writes the 2 selected rows from memory, in the order they show; the query \
             does not run again."
        );
    });
    click(cx, window, "format-insert");
    let path: PathBuf = empty_dir().join("items.sql");
    choose(cx, window, &path).await;
    let text = written(cx, &path, "-- 2 rows\n").await;
    let (apple, cherry) = (text.find("apple"), text.find("cherry"));
    assert!(apple.is_some() && cherry.is_some(), "{text}");
    assert!(
        !text.contains("banana") && !text.contains("damson"),
        "only the rows picked: {text}"
    );
    let first = if at("1") < at("3") { apple } else { cherry };
    assert_eq!(apple.min(cherry), first, "in the order they show: {text}");
    label_starting(
        cx,
        window,
        "toast",
        "Exported 2 rows (1 KB) to items.sql in ",
    )
    .await;
    check(cx, window, |window, _| {
        assert_eq!(
            bar(window).as_deref(),
            Some("2 rows selected"),
            "the grid stays"
        );
    });
}

#[gpui_kit::test]
async fn sqlite_export_selection_of_data(cx: &mut TestAppContext) {
    let url = format!("sqlite://{}", sqlite_file("items.sqlite").display());
    build(&url, &items("main", "text"));
    let saved = store(&[("shop", &url)]);
    let window = open(cx, &saved);
    exports_picked_data(cx, window, "shop", "main").await;
}

#[gpui_kit::test]
async fn postgres_export_selection_of_data(cx: &mut TestAppContext) {
    let url = postgres_url();
    build(
        &url,
        &format!(
            "drop schema if exists {SCHEMA} cascade;
             create schema {SCHEMA};
             {}",
            items(SCHEMA, "text")
        ),
    );
    let (saved, _, _) = saved_with_password("pg", &url);
    let window = open(cx, &saved);
    exports_picked_data(cx, window, "pg", SCHEMA).await;
}

fn mysql_family_items(root_url: &str) {
    build(
        root_url,
        &format!(
            "drop database if exists {SCHEMA};
             create database {SCHEMA};
             grant all on {SCHEMA}.* to 'qd'@'%';
             {}",
            items(SCHEMA, "varchar(20)")
        ),
    );
}

fn mysql_root_url() -> String {
    std::env::var("QD_TEST_MYSQL_ROOT_URL").unwrap_or_else(|_| {
        "mysql://root:qd_test@127.0.0.1:53306/qd_test?get_server_public_key=on".to_owned()
    })
}

fn mariadb_url() -> String {
    std::env::var("QD_TEST_MARIADB_URL")
        .unwrap_or_else(|_| "mysql://qd:qd_test@127.0.0.1:53307/qd_test".to_owned())
}

fn mariadb_root_url() -> String {
    std::env::var("QD_TEST_MARIADB_ROOT_URL")
        .unwrap_or_else(|_| "mysql://root:qd_test@127.0.0.1:53307/qd_test".to_owned())
}

#[gpui_kit::test]
async fn mysql_export_selection_of_data(cx: &mut TestAppContext) {
    mysql_family_items(&mysql_root_url());
    let (saved, _, _) = saved_with_password("my", &mysql_url());
    let window = open(cx, &saved);
    exports_picked_data(cx, window, "my", SCHEMA).await;
}

#[gpui_kit::test]
async fn mariadb_export_selection_of_data(cx: &mut TestAppContext) {
    mysql_family_items(&mariadb_root_url());
    let (saved, _, _) = saved_with_password("maria", &mariadb_url());
    let window = open(cx, &saved);
    exports_picked_data(cx, window, "maria", SCHEMA).await;
}

fn sqlserver_url() -> String {
    std::env::var("QD_TEST_SQLSERVER_URL")
        .unwrap_or_else(|_| "sqlserver://qd:qd_test@127.0.0.1:51433/qd_test".to_owned())
}

#[gpui_kit::test]
async fn sqlserver_export_selection_of_data(cx: &mut TestAppContext) {
    let url = sqlserver_url();
    build(
        &url,
        &format!(
            "if object_id(N'{SCHEMA}.items') is not null drop table {SCHEMA}.items;
             if schema_id(N'{SCHEMA}') is not null drop schema {SCHEMA};
             create schema {SCHEMA};
             {}",
            items(SCHEMA, "nvarchar(20)")
        ),
    );
    let (saved, _, _) = saved_with_password("ms", &url);
    let window = open(cx, &saved);
    exports_picked_data(cx, window, "ms", SCHEMA).await;
}
