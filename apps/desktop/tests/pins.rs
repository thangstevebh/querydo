//! Pinned columns: Pin Column and Unpin Column of a column's menu, the pinned part while the rest
//! scrolls, half the grid at most, pins kept by name over runs, and what goes by the order shown
//! (keys, `Tab`, Find, a new row) or by the order of the result (Copy, Export, the value panel).

use gpui_kit::component::table::TableState;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ElementId, Entity, Focusable as _, Modifiers, Pixels,
    ScrollDelta, TestAppContext, VisualTestContext, Window, point, px,
};
use qd_core::{ConnectionConfig, FilterField, Value};
use qd_desktop::grid::ResultGrid;
use qd_engine::{Engine, Outcome, RunState, Secrets, Settings};
use qd_export::value_text;

#[allow(dead_code)]
mod common;

use common::*;

const COLUMNS: usize = 24;

/// `id`, `customer`, `status`, `total`, then `c4` to `c23`; thirty orders.
fn orders(namespace: &str) -> String {
    let more: Vec<String> = (4..COLUMNS).map(|col| format!("c{col} text")).collect();
    let mut sql = format!(
        "create table {namespace}orders (id integer primary key, customer text not null, \
         status text, total numeric(8,2), {});",
        more.join(", ")
    );
    for id in 1..=30 {
        let status = if id % 2 == 0 { "'paid'" } else { "'new'" };
        let cells: Vec<String> = (4..COLUMNS).map(|col| format!("'r{id}c{col}'")).collect();
        sql.push_str(&format!(
            "insert into {namespace}orders values ({id}, 'customer {id}', {status}, {id}.5, {});",
            cells.join(", ")
        ));
    }
    sql
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    act(cx, window, |window, cx| keys(window, &[key], cx));
}

fn write(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    act(cx, window, |window, cx| type_text(window, text, cx));
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, move |window, cx| window.click(id, cx));
}

fn check<T>(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    f: impl FnOnce(&mut Window, &mut App) -> T,
) -> T {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        f(window, cx)
    })
    .unwrap()
}

fn head(col: usize) -> ElementId {
    ("column-head", col).into()
}

/// The header cell the table counts as `ix`, as wide as its column.
fn head_cell(ix: usize) -> ElementId {
    ("col-header", ix).into()
}

fn table(window: &Window, cx: &App) -> Entity<TableState<ResultGrid>> {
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

/// The columns drawn, by column of the result, from left to right on the screen.
fn drawn(window: &Window) -> Vec<usize> {
    let mut heads: Vec<(Pixels, usize)> = (0..COLUMNS + 8)
        .filter_map(|col| {
            let head = window.try_find(head(col))?;
            Some((head.bounds().left(), col))
        })
        .collect();
    heads.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    heads.into_iter().map(|(_, col)| col).collect()
}

/// The text of a cell by its place: pinned or not, the table names them apart.
fn cell_at(window: &Window, row: usize, place: usize) -> ElementId {
    let pinned: ElementId = ElementId::Name(format!("table-cell:{row}:{}", place + 1).into());
    match window.try_find(pinned.clone()) {
        Some(_) => pinned,
        None => cell(row, place + 1),
    }
}

/// A click and keys as the app gets them, each an update of its own: what the table says of a
/// click is heard before the next frame. `act` draws before that.
fn click_pinned(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, place: usize) {
    let at = check(cx, window, |window, _| {
        let id = ElementId::Name(format!("table-cell:{row}:{}", place + 1).into());
        window.find(id).bounds().center()
    });
    let mut events = VisualTestContext::from_window(window, cx);
    events.simulate_mouse_move(at, None, Modifiers::none());
    events.simulate_click(at, Modifiers::none());
}

fn press_key(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    VisualTestContext::from_window(window, cx).simulate_keystrokes(&common::key(key));
}

fn click_cell(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, place: usize) {
    act(cx, window, |window, cx| {
        window.click(cell_at(window, row, place), cx)
    });
}

fn double_click_cell(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, place: usize) {
    act(cx, window, |window, cx| {
        window.double_click(cell_at(window, row, place), cx)
    });
}

fn text_at(window: &Window, row: usize, place: usize) -> String {
    label(window, cell_at(window, row, place))
}

fn pins(window: &Window, cx: &App) -> Vec<usize> {
    let table = table(window, cx);
    let grid = table.read(cx).delegate();
    (0..grid.columns().len())
        .filter(|&col| grid.pins().has(col))
        .collect()
}

/// The result's column of the cell being edited, and its row as shown.
fn editing(window: &Window, cx: &App) -> Option<(usize, usize)> {
    table(window, cx).read(cx).delegate().editing_cell()
}

/// The line after the last pinned column, the `last` of the table: at its right edge, down
/// to the last row drawn or the end of the grid.
fn assert_line_after(window: &Window, last: usize) {
    let line = window.find("pinned-edge").bounds();
    let grid = window.find("result-grid").bounds();
    let head = window.find(head_cell(last)).bounds();
    // Widths have fractions, which the two round on their own.
    assert!(
        (line.right() - head.right()).abs() <= px(0.5),
        "{line:?} {head:?}"
    );
    assert_eq!(line.size.width, px(2.));
    assert_eq!((line.top(), line.bottom()), (grid.top(), grid.bottom()));
}

/// How far the columns that are not pinned have scrolled.
fn scrolled(window: &Window, cx: &App) -> Pixels {
    -table(window, cx)
        .read(cx)
        .horizontal_scroll_handle
        .offset()
        .x
}

fn scroll_by(cx: &mut TestAppContext, window: AnyWindowHandle, by: f32) {
    act(cx, window, |window, cx| {
        let delta = ScrollDelta::Pixels(point(px(-by), px(0.)));
        window.scroll("result-grid", delta, cx);
    });
}

fn open_menu(cx: &mut TestAppContext, window: AnyWindowHandle, col: usize) {
    act(cx, window, |window, cx| window.right_click(head(col), cx));
    check(cx, window, |window, _| {
        assert!(shows(window, "column-menu"));
    });
}

/// Pin Column or Unpin Column, whichever the menu of the column has.
fn choose_pin(cx: &mut TestAppContext, window: AnyWindowHandle, col: usize, item: &str) {
    open_menu(cx, window, col);
    check(cx, window, |window, _| {
        assert_eq!(label(window, "menu-pin-column"), item);
        assert_ne!(window.find("menu-pin-column").disabled(), Some(true));
    });
    click(cx, window, "menu-pin-column");
    check(cx, window, |window, _| {
        assert!(!shows(window, "column-menu"))
    });
}

fn pin(cx: &mut TestAppContext, window: AnyWindowHandle, col: usize) {
    choose_pin(cx, window, col, "Pin Column");
}

fn unpin(cx: &mut TestAppContext, window: AnyWindowHandle, col: usize) {
    choose_pin(cx, window, col, "Unpin Column");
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

/// A SQL tab on a file with `orders`, and the address of the file.
async fn shop(cx: &mut TestAppContext, name: &str) -> (AnyWindowHandle, String) {
    let url = format!("sqlite://{}", sqlite_file(name).display());
    build(&url, &orders(""));
    (window_on(cx, &url).await, url)
}

/// Replaces the text of the editor and runs it.
async fn run(cx: &mut TestAppContext, window: AnyWindowHandle, sql: &str) {
    run_with(cx, window, sql, "cmd-enter").await;
}

async fn run_with(cx: &mut TestAppContext, window: AnyWindowHandle, sql: &str, key: &str) {
    click(cx, window, "editor-area");
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, sql, cx);
        keys(window, &[key], cx);
    });
    run_ended(cx, window).await;
}

const ALL: &str = "select * from orders order by id;";

/// Pinned columns stand first, in the order of the result, whichever was pinned first; a pin
/// icon and the menu say so; unpinned, a column is back in its place.
#[gpui_kit::test]
async fn the_menu_pins_and_unpins(cx: &mut TestAppContext) {
    let (window, _) = shop(cx, "pins-menu.sqlite").await;
    run(cx, window, ALL).await;
    check(cx, window, |window, _| {
        assert_eq!(drawn(window)[..5], [0, 1, 2, 3, 4]);
        assert_eq!(window.find(head(3)).description(), None);
    });

    pin(cx, window, 3);
    check(cx, window, |window, cx| {
        assert_eq!(drawn(window)[..5], [3, 0, 1, 2, 4]);
        assert!(window.try_find(("column-pinned", 3usize)).is_some());
        assert!(window.try_find(("column-pinned", 0usize)).is_none());
        assert_eq!(window.find(head(3)).description(), Some("pinned"));
        assert_eq!(text_at(window, 0, 0), "1.5");
        assert_eq!(text_at(window, 0, 1), "1");
        assert!(
            table(window, cx)
                .read(cx)
                .focus_handle(cx)
                .is_focused(window),
            "the keys go to the grid"
        );
    });
    pin(cx, window, 1);
    check(cx, window, |window, _| {
        assert_eq!(drawn(window)[..5], [1, 3, 0, 2, 4]);
        assert_eq!(text_at(window, 4, 0), "customer 5");
        assert_eq!(text_at(window, 4, 1), "5.5");
        assert_eq!(text_at(window, 4, 2), "5");
        assert_eq!(text_at(window, 4, 3), "new");
    });

    // A click on a pinned header sorts by its own column, and one on the others by theirs.
    click(cx, window, head(3));
    click(cx, window, head(3));
    settle(cx, window, "the sort", |window, cx| {
        table(window, cx).read(cx).delegate().settled()
    })
    .await;
    check(cx, window, |window, _| {
        assert_eq!(
            window.find(head(3)).description(),
            Some("descending 1, pinned")
        );
        assert_eq!(text_at(window, 0, 0), "customer 30");
        assert_eq!(text_at(window, 0, 2), "30");
    });

    unpin(cx, window, 3);
    check(cx, window, |window, _| {
        assert_eq!(drawn(window)[..5], [1, 0, 2, 3, 4]);
        assert_eq!(window.find(head(3)).description(), Some("descending 1"));
    });
    unpin(cx, window, 1);
    check(cx, window, |window, cx| {
        assert_eq!(drawn(window)[..5], [0, 1, 2, 3, 4]);
        assert!(pins(window, cx).is_empty());
        assert_eq!(text_at(window, 0, 1), "customer 30");
    });
}

/// The item is after the filters and before Copy, and the keys of the menu reach every item.
#[gpui_kit::test]
async fn the_keys_of_the_menu_reach_pin_column(cx: &mut TestAppContext) {
    let (window, _) = shop(cx, "pins-menu-keys.sqlite").await;
    run(cx, window, ALL).await;
    open_menu(cx, window, 2);
    check(cx, window, |window, _| {
        let top = |id: &'static str| window.find(id).bounds().top();
        assert!(top("menu-clear-filter") < top("menu-pin-column"));
        assert!(top("menu-pin-column") < top("menu-select-column"));
        assert!(top("menu-select-column") < top("menu-copy-column"));
    });
    // From the end: Copy Name, Copy Column, Select Column, Pin Column.
    for key in ["end", "up", "up", "up", "enter"] {
        press(cx, window, key);
    }
    check(cx, window, |window, cx| assert_eq!(pins(window, cx), [2]));

    open_menu(cx, window, 0);
    press(cx, window, "end");
    press(cx, window, "enter");
    assert_eq!(clipboard(cx), "id", "the last item is still Copy Name");

    // The cell whose menu was open last keeps a faint frame, which goes rather than stand on
    // another column.
    act(cx, window, |window, cx| window.right_click(cell(0, 4), cx));
    press(cx, window, "escape");
    check(cx, window, |window, cx| {
        assert!(table(window, cx).read(cx).right_clicked_cell().is_some())
    });
    pin(cx, window, 0);
    check(cx, window, |window, cx| {
        let table = table(window, cx);
        assert_eq!(table.read(cx).right_clicked_cell(), None);
        assert_eq!(table.read(cx).selected_cell(), None);
    });

    open_menu(cx, window, 0);
    press(cx, window, "escape");
    check(cx, window, |window, _| {
        assert!(!shows(window, "column-menu"))
    });
}

/// The rest scrolls under the pinned columns, which stay; a click and the keys in a pinned
/// column leave the rest where it is. Widths dragged in both parts stay through a pin, and so
/// does the selected cell.
#[gpui_kit::test]
async fn the_pinned_part_stays_while_the_rest_scrolls(cx: &mut TestAppContext) {
    let (window, _) = shop(cx, "pins-scroll.sqlite").await;
    run(cx, window, ALL).await;
    check(cx, window, |window, _| {
        assert!(!shows(window, "pinned-edge"))
    });
    pin(cx, window, 0);
    pin(cx, window, 2);
    let before = check(cx, window, |window, _| {
        assert_line_after(window, 2);
        (window.find(head(0)).bounds(), window.find(head(2)).bounds())
    });

    scroll_by(cx, window, 500.);
    check(cx, window, |window, cx| {
        assert_eq!(scrolled(window, cx), px(500.));
        assert_eq!(
            (window.find(head(0)).bounds(), window.find(head(2)).bounds()),
            before
        );
        assert!(window.try_find(head(1)).is_none(), "customer went under");
        assert_eq!(drawn(window)[..2], [0, 2]);
        assert_line_after(window, 2);
    });

    click_pinned(cx, window, 3, 1);
    check(cx, window, |window, cx| {
        assert_eq!(label(window, "selected-cell"), "Row 4 · status");
        assert_eq!(scrolled(window, cx), px(500.), "a click on a pinned cell");
    });
    press_key(cx, window, "down");
    press_key(cx, window, "left");
    check(cx, window, |window, cx| {
        assert_eq!(label(window, "selected-cell"), "Row 5 · id");
        assert_eq!(
            scrolled(window, cx),
            px(500.),
            "the keys among pinned cells"
        );
    });

    // Right goes over the pinned part, then to the first column after it.
    press_key(cx, window, "right");
    press_key(cx, window, "right");
    check(cx, window, |window, cx| {
        assert_eq!(label(window, "selected-cell"), "Row 5 · customer");
        assert_eq!(scrolled(window, cx), px(0.));
    });
    press_key(cx, window, "left");
    check(cx, window, |window, _| {
        assert_eq!(label(window, "selected-cell"), "Row 5 · status")
    });

    // Drag the right edge of `status`, pinned, and of `customer`, the first of the rest.
    let widths = check(cx, window, |window, _| {
        [2, 3].map(|ix| window.find(head_cell(ix)).bounds().size.width)
    });
    for (ix, by) in [(2, 60.), (3, 90.)] {
        act(cx, window, |window, cx| {
            let edge = window.find(head_cell(ix)).bounds();
            let from = point(edge.right() - px(2.), edge.center().y);
            window.drag(from, from + point(px(by), px(0.)), cx);
        });
    }
    check(cx, window, |window, _| {
        assert_eq!(
            window.find(head_cell(2)).bounds().size.width,
            widths[0] + px(60.)
        );
        assert_eq!(
            window.find(head_cell(3)).bounds().size.width,
            widths[1] + px(90.)
        );
        assert_line_after(window, 2);
    });

    scroll_by(cx, window, 300.);
    click_pinned(cx, window, 2, 0);
    let (sixth, dragged) = check(cx, window, |window, cx| {
        let table = table(window, cx);
        let width = |ix| table.read(cx).col_width(ix);
        (window.find(head(6)).bounds(), [width(2), width(3)])
    });
    unpin(cx, window, 0);
    check(cx, window, |window, cx| {
        assert_eq!(drawn(window)[0], 2);
        // `status` is the first column of the table now, `customer` the third.
        let table = table(window, cx);
        let width = |ix| table.read(cx).col_width(ix);
        assert_eq!([width(1), width(3)], dragged);
        assert_eq!(scrolled(window, cx), px(300.));
        assert_eq!(
            window.find(head(6)).bounds(),
            sixth,
            "what was in view stays"
        );
        assert_eq!(label(window, "selected-cell"), "Row 3 · id");
        assert_line_after(window, 1);
    });

    // Few rows: the line ends with the last one.
    run(cx, window, "select * from orders where id <= 2").await;
    check(cx, window, |window, _| {
        let line = window.find("pinned-edge").bounds();
        let last = window.find(cell_at(window, 1, 0)).bounds();
        assert!(line.bottom() - last.bottom() <= px(1.), "{line:?} {last:?}");
        assert!(line.bottom() >= last.bottom(), "{line:?} {last:?}");
    });
    unpin(cx, window, 2);
    check(cx, window, |window, _| {
        assert!(!shows(window, "pinned-edge"))
    });
}

/// A name as wide as its column is not cut by the pin beside it, after the next run either; a
/// column dragged too narrow for its name stays as it is.
#[gpui_kit::test]
async fn a_pinned_name_keeps_room_for_its_pin(cx: &mut TestAppContext) {
    let (window, _) = shop(cx, "pins-room.sqlite").await;
    run(cx, window, ALL).await;
    let width = |cx: &mut TestAppContext, place: usize| {
        check(cx, window, |window, cx| {
            table(window, cx).read(cx).col_width(place + 1).unwrap()
        })
    };
    let fits = width(cx, 2);
    pin(cx, window, 2);
    let pinned = width(cx, 0);
    assert!(pinned >= fits + px(18.), "{pinned:?} from {fits:?}");

    run(cx, window, "select * from orders where id < 9 order by id;").await;
    assert_eq!(width(cx, 0), pinned);

    unpin(cx, window, 2);
    act(cx, window, |window, cx| {
        let edge = window.find(head_cell(3)).bounds();
        let from = point(edge.right() - px(2.), edge.center().y);
        window.drag(from, from - point(px(200.), px(0.)), cx);
    });
    let narrow = width(cx, 2);
    assert!(narrow < fits, "{narrow:?}");
    pin(cx, window, 2);
    assert_eq!(width(cx, 0), narrow);
}

/// The pinned part, with the row numbers, takes at most half the grid: past it Pin Column is
/// off and says why. A column dragged wider later stays pinned.
#[gpui_kit::test]
async fn half_the_grid_is_the_most_that_pins(cx: &mut TestAppContext) {
    let (window, _) = shop(cx, "pins-half.sqlite").await;
    run(cx, window, ALL).await;
    let mut pinned = 0;
    let refused = loop {
        assert!(pinned < COLUMNS, "every column pinned");
        open_menu(cx, window, pinned);
        let off = check(cx, window, |window, _| {
            let item = window.find("menu-pin-column");
            let off = item.disabled() == Some(true);
            assert_eq!(
                item.description(),
                off.then_some("Pinned columns would take more than half the grid.")
            );
            off
        });
        if off {
            click(cx, window, "menu-pin-column");
            press(cx, window, "escape");
            break pinned;
        }
        click(cx, window, "menu-pin-column");
        pinned += 1;
    };
    check(cx, window, |window, cx| {
        assert_eq!(pins(window, cx), (0..refused).collect::<Vec<_>>());
        let grid = window.find("result-grid").bounds();
        let edge = window.find(head_cell(refused)).bounds().right() - grid.left();
        let next = window.find(head_cell(refused + 1)).bounds().size.width;
        assert!(edge <= grid.size.width / 2., "{edge:?} of {grid:?}");
        assert!(edge + next > grid.size.width / 2., "{edge:?} of {grid:?}");
    });

    act(cx, window, |window, cx| {
        let edge = window.find(head_cell(1)).bounds();
        let from = point(edge.right() - px(2.), edge.center().y);
        window.drag(from, from + point(px(200.), px(0.)), cx);
    });
    check(cx, window, |window, cx| {
        assert_eq!(pins(window, cx).len(), refused)
    });
    // Off only for one more: Unpin Column works, and a narrow part takes pins again.
    unpin(cx, window, 0);
    unpin(cx, window, 1);
    check(cx, window, |window, cx| {
        assert_eq!(pins(window, cx).len(), refused - 2)
    });
}

/// The next run pins the columns of the same names, wherever they are in it; one that is gone
/// is let go, and a run that fails lets none go.
#[gpui_kit::test]
async fn the_next_run_keeps_the_pins_by_name(cx: &mut TestAppContext) {
    let (window, _) = shop(cx, "pins-rerun.sqlite").await;
    run(cx, window, ALL).await;
    pin(cx, window, 0);
    pin(cx, window, 2);

    run(
        cx,
        window,
        "select * from orders where id > 10 order by id;",
    )
    .await;
    check(cx, window, |window, cx| {
        assert_eq!(pins(window, cx), [0, 2]);
        assert_eq!(drawn(window)[..4], [0, 2, 1, 3]);
        assert_eq!(text_at(window, 0, 0), "11");
        assert_eq!(text_at(window, 0, 1), "new");
    });

    run(cx, window, "select no_such from orders;").await;
    run(
        cx,
        window,
        "select customer, status, total, id from orders order by id;",
    )
    .await;
    check(cx, window, |window, cx| {
        assert_eq!(pins(window, cx), [1, 3], "after a run that failed");
        assert_eq!(text_at(window, 0, 0), "new");
        assert_eq!(text_at(window, 0, 1), "1");
    });

    run(cx, window, "select id, total from orders order by id;").await;
    check(cx, window, |window, cx| assert_eq!(pins(window, cx), [0]));
    run(cx, window, ALL).await;
    check(cx, window, |window, cx| {
        assert_eq!(pins(window, cx), [0], "status was let go")
    });

    // Two columns of one name: the second stays the second.
    run(cx, window, "select id, total, id from orders;").await;
    unpin(cx, window, 0);
    pin(cx, window, 2);
    run(cx, window, "select total, id, customer, id from orders;").await;
    check(cx, window, |window, cx| assert_eq!(pins(window, cx), [3]));
}

/// Each result of a script has its own pins, and the same script run again gives them back to
/// the same result, also when one of the others was closed. Run Again keeps those of its result.
#[gpui_kit::test]
async fn each_result_of_a_script_keeps_its_own(cx: &mut TestAppContext) {
    const SCRIPT: &str = "select id, status from orders order by id;\n\
                          select id, customer from orders order by id;\n\
                          select id, total from orders order by id;";
    let (window, _) = shop(cx, "pins-script.sqlite").await;
    run_with(cx, window, SCRIPT, "cmd-shift-enter").await;
    let show = |cx: &mut TestAppContext, name: &str| {
        act(cx, window, |window, cx| {
            let id = result_tab(window, name);
            window.click(id, cx);
        });
    };
    show(cx, "Result 1");
    check(cx, window, |window, cx| {
        assert!(pins(window, cx).is_empty())
    });
    pin(cx, window, 1);
    show(cx, "Result 2");
    check(cx, window, |window, cx| {
        assert!(pins(window, cx).is_empty())
    });
    pin(cx, window, 0);
    show(cx, "Result 3");
    pin(cx, window, 1);

    let all_kept = |cx: &mut TestAppContext, why: &str| {
        for (name, want) in [("Result 1", 1), ("Result 2", 0), ("Result 3", 1)] {
            show(cx, name);
            check(cx, window, |window, cx| {
                assert_eq!(pins(window, cx), [want], "{name} {why}")
            });
        }
    };
    run_with(cx, window, SCRIPT, "cmd-shift-enter").await;
    all_kept(cx, "after the same script");

    // Without its first tab the tabs left stand one place further to the left.
    show(cx, "Result 1");
    act(cx, window, |window, cx| {
        let ElementId::NamedInteger(_, id) = result_tab(window, "Result 1") else {
            panic!("a result tab")
        };
        window.click(ElementId::NamedInteger("close-result".into(), id), cx);
    });
    check(cx, window, |window, _| {
        assert_eq!(result_tabs(window), ["Result 2", "Result 3"])
    });
    run_with(cx, window, SCRIPT, "cmd-shift-enter").await;
    all_kept(cx, "after a tab was closed");
}

/// Editing goes by the order shown: `Tab` from the last pinned cell to the first of the rest, a
/// new row from its first cell that takes a value. What is saved goes to the right columns.
async fn edits_go_where_they_show(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    url: &str,
    namespace: &str,
    third: &str,
) {
    // Asked after the run ends: until it is known, a double click opens no editor.
    let table = if namespace.is_empty() {
        "main."
    } else {
        namespace
    };
    let editable = format!("{table}orders · editable");
    label_starting(cx, window, "edit-state", &editable).await;
    pin(cx, window, 3);
    pin(cx, window, 2);
    check(cx, window, |window, _| {
        assert_eq!(drawn(window)[..4], [2, 3, 0, 1]);
    });

    double_click_cell(cx, window, 0, 0);
    check(cx, window, |window, cx| {
        assert_eq!(editing(window, cx), Some((0, 2)))
    });
    write(cx, window, "packed");
    press(cx, window, "tab");
    check(cx, window, |window, cx| {
        assert_eq!(editing(window, cx), Some((0, 3)))
    });
    write(cx, window, "7.25");
    press(cx, window, "tab");
    check(cx, window, |window, cx| {
        // `id` is the key: PostgreSQL and SQLite both take a typed one.
        assert_eq!(editing(window, cx), Some((0, 0)))
    });
    press(cx, window, "tab");
    write(cx, window, "Linh");
    press(cx, window, "shift-tab");
    press(cx, window, "shift-tab");
    check(cx, window, |window, cx| {
        assert_eq!(editing(window, cx), Some((0, 3)))
    });
    press(cx, window, "enter");
    check(cx, window, |window, _| {
        assert_eq!(label(window, "selected-cell"), "Row 1 · total");
        assert_eq!(text_at(window, 0, 0), "packed");
        assert_eq!(text_at(window, 0, 1), "7.25");
        assert_eq!(text_at(window, 0, 3), "Linh");
        assert_eq!(label(window, "edit-bar"), "1 row changed · 3 cells");
    });

    // A pin made while a cell is edited goes on with the edit, where the cell is now.
    double_click_cell(cx, window, 1, 0);
    write(cx, window, "half");
    pin(cx, window, 1);
    check(cx, window, |window, cx| {
        assert_eq!(editing(window, cx), Some((1, 2)));
        assert_eq!(
            window.find("cell-editor").bounds().left(),
            window.find(head(2)).bounds().left()
        );
    });
    press(cx, window, "enter");
    check(cx, window, |window, _| {
        assert_eq!(text_at(window, 1, 1), "half");
        assert_eq!(label(window, "selected-cell"), "Row 2 · status");
    });
    press(cx, window, "cmd-z");
    check(cx, window, |window, _| {
        assert_eq!(text_at(window, 1, 1), "paid")
    });
    unpin(cx, window, 1);

    // Undo takes the cell back by its own column, and a pin made meanwhile moves nothing.
    pin(cx, window, 1);
    press(cx, window, "cmd-z");
    check(cx, window, |window, _| {
        assert_eq!(label(window, "selected-cell"), "Row 1 · customer");
        assert_eq!(text_at(window, 0, 0), "customer 1");
        assert_eq!(text_at(window, 0, 1), "packed");
    });
    unpin(cx, window, 1);

    // The new row starts at `status`, the first cell shown that takes a value.
    click_cell(cx, window, 0, 0);
    press(cx, window, "alt-cmd-i");
    check(cx, window, |window, cx| {
        assert_eq!(editing(window, cx), Some((1, 2)))
    });
    write(cx, window, "new one");
    press(cx, window, "tab");
    press(cx, window, "tab");
    check(cx, window, |window, cx| {
        assert_eq!(editing(window, cx), Some((1, 0)))
    });
    write(cx, window, "31");
    press(cx, window, "tab");
    write(cx, window, "Mai");
    press(cx, window, "enter");
    click_cell(cx, window, 2, 0);
    press(cx, window, "cmd-backspace");
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "edit-bar"),
            "1 new row · 1 row changed · 1 row to delete"
        )
    });

    click(cx, window, "review-edits");
    settle(cx, window, "the preview", |window, _| {
        shows(window, "save-dialog")
    })
    .await;
    press(cx, window, "enter");
    label_starting(cx, window, "edit-notice", "Saved ").await;
    run_ended(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(pins(window, cx), [2, 3], "a save keeps the pins");
        assert_eq!(text_at(window, 1, 0), "new one");
        assert_eq!(text_at(window, 1, 2), "31");
    });
    assert_eq!(
        query(
            url,
            &format!(
                "select id, customer, status, total from {namespace}orders \
                 where id < 4 or id > 30 order by id"
            )
        ),
        [
            ["1", "customer 1", "packed", "7.25"],
            ["3", "customer 3", "new", third],
            ["31", "Mai", "new one", "NULL"],
        ]
    );
}

/// The values of `sql`, read on a session of its own.
fn query(url: &str, sql: &str) -> Vec<Vec<String>> {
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
        assert!(
            matches!(status.outcome, Some(Outcome::Rows { .. })),
            "{sql}"
        );
        let rows = run.buffer().rows(0..run.buffer().len());
        let values = rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|value| match value {
                        Value::Null => "NULL".to_owned(),
                        value => value_text(value, &mut String::new()).to_owned(),
                    })
                    .collect()
            })
            .collect();
        let _ = session.close().await;
        values
    })
}

#[gpui_kit::test]
async fn sqlite_edits_go_where_they_show(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, "pins-edit.sqlite").await;
    run(cx, window, ALL).await;
    edits_go_where_they_show(cx, window, &url, "", "3.5").await;
}

const SCHEMA: &str = "qd_desktop_pins";

/// Data of a table on PostgreSQL: the same edits, then Refresh and a WHERE keep the pins, and
/// Properties has none.
#[gpui_kit::test]
async fn postgres_data_keeps_its_pins(cx: &mut TestAppContext) {
    build(
        &postgres_url(),
        &format!(
            "drop schema if exists {SCHEMA} cascade; create schema {SCHEMA}; {}",
            orders(&format!("{SCHEMA}."))
        ),
    );
    let (saved, _, _) = saved_with_password("pg", &postgres_url());
    let window = open(cx, &saved);
    open_data(cx, window, "pg", SCHEMA, "orders").await;
    let put = |cx: &mut TestAppContext, which: FilterField, text: &str| {
        act(cx, window, |window, cx| {
            let editor = main_window(window, cx)
                .read(cx)
                .active_table(cx)
                .expect("a table tab in front")
                .read(cx)
                .table()
                .expect("Data")
                .field(which)
                .editor
                .clone();
            editor.update(cx, |editor, cx| {
                editor.focus(window, cx);
                let all = 0..editor.value().len();
                editor.set_selected_range(all, cx);
                editor.replace(text.to_owned(), window, cx);
            });
            window.render_frame(cx);
            keys(window, &["enter"], cx);
        });
    };
    put(cx, FilterField::OrderBy, "id");
    run_ended(cx, window).await;
    edits_go_where_they_show(cx, window, &postgres_url(), &format!("{SCHEMA}."), "3.50").await;

    put(cx, FilterField::Where, "id > 20");
    run_ended(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(pins(window, cx), [2, 3], "after a WHERE");
        assert_eq!(drawn(window)[..4], [2, 3, 0, 1]);
        assert_eq!(text_at(window, 0, 2), "21");
    });
    // Data that fails keeps the rows and the pins of the run before.
    put(cx, FilterField::Where, "no_such > 20");
    settle(cx, window, "the error", |window, _| {
        shows(window, "data-problem")
    })
    .await;
    check(cx, window, |window, cx| {
        assert_eq!(pins(window, cx), [2, 3]);
        assert_eq!(text_at(window, 0, 2), "21");
    });
    unpin(cx, window, 3);
    put(cx, FilterField::Where, "");
    run_ended(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(pins(window, cx), [2], "the pins as last shown");
        assert_eq!(drawn(window)[..4], [2, 0, 1, 3]);
    });
    build(&postgres_url(), &format!("drop schema {SCHEMA} cascade;"));
}

/// Find goes through the cells in the order shown; the value panel names the column selected.
/// Copy, Copy Column, the row as JSON and Export keep the order of the result.
#[gpui_kit::test]
async fn find_goes_by_the_order_shown_and_copies_by_the_result(cx: &mut TestAppContext) {
    let (window, _) = shop(cx, "pins-copy.sqlite").await;
    run(
        cx,
        window,
        "select id, 'x' || id as a, 'x-' || id as b, 'x+' || id as c from orders where id < 4;",
    )
    .await;
    pin(cx, window, 3);
    click_cell(cx, window, 0, 1);
    press(cx, window, "cmd-f");
    write(cx, window, "x");
    label_starting(cx, window, "find-count", "").await;
    settle(cx, window, "the cells found", |window, cx| {
        table(window, cx).read(cx).delegate().found.cells.len() == 9
    })
    .await;
    let mut went = Vec::new();
    for _ in 0..5 {
        went.push(check(cx, window, |window, _| {
            label(window, "selected-cell")
        }));
        press(cx, window, "enter");
    }
    assert_eq!(
        went,
        [
            "Row 1 · a",
            "Row 1 · b",
            "Row 2 · c",
            "Row 2 · a",
            "Row 2 · b"
        ]
    );
    // A pin made while Find is at a cell leaves it there, and the next cell is the one shown.
    check(cx, window, |window, _| {
        assert_eq!(label(window, "selected-cell"), "Row 3 · c")
    });
    pin(cx, window, 2);
    check(cx, window, |window, cx| {
        let table = table(window, cx);
        let found = &table.read(cx).delegate().found;
        assert_eq!(found.current.map(|at| found.cells[at]), Some((2, 3)));
        assert_eq!(found.cells[6..], [(2, 2), (2, 3), (2, 1)]);
        assert_eq!(label(window, "selected-cell"), "Row 3 · c");
    });
    press(cx, window, "cmd-g");
    check(cx, window, |window, _| {
        assert_eq!(label(window, "selected-cell"), "Row 3 · a")
    });
    press(cx, window, "cmd-f");
    press(cx, window, "escape");

    click_cell(cx, window, 1, 0);
    press(cx, window, "cmd-c");
    assert_eq!(clipboard(cx), "x-2", "b, pinned before c");
    click(cx, window, cell(1, 0));
    press(cx, window, "cmd-c");
    assert_eq!(clipboard(cx), "2\tx2\tx-2\tx+2");
    open_menu(cx, window, 3);
    click(cx, window, "menu-copy-column");
    assert_eq!(clipboard(cx), "x+1\nx+2\nx+3");

    click(cx, window, "footer-export");
    settle(cx, window, "the dialog", |window, _| {
        shows(window, "export-dialog")
    })
    .await;
    press(cx, window, "enter");
    settle(cx, window, "the dialog to close", |window, _| {
        !shows(window, "export-dialog")
    })
    .await;
    assert!(cx.did_prompt_for_new_path(), "the save panel opens");
    let path = empty_dir().join("pins.csv");
    let chosen = path.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    label_starting(cx, window, "messages-notice", "Exported 3 rows").await;
    run_ended(cx, window).await;
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "id,a,b,c\n1,x1,x-1,x+1\n2,x2,x-2,x+2\n3,x3,x-3,x+3\n"
    );
}
