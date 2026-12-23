//! Run Script for people who work with data: Result tabs named by the `-- name:` line above their
//! statement, pinned tabs a run keeps at the front, a block of cells picked as in a spreadsheet and
//! the figures of the bar under the grid, worked out exactly from the loaded rows; and the sum of a
//! `numeric` column against the server's `sum()` on the five databases of `docker/compose.yml`.

use std::time::{Duration, Instant};

use gpui_kit::component::table::TableState;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ElementId, Entity, InputEvent as _, Modifiers,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, TestAppContext, Window, point, px,
};
use qd_core::ConnectionConfig;
use qd_desktop::grid::{Block, ResultGrid};
use qd_desktop::result::{Phase, Results, Shown};
use qd_store::{AddOptions, Prompt};

#[allow(dead_code)]
mod common;

use common::*;

const SALES: &str = "create table sales(
         id integer primary key,
         country text,
         orders integer,
         revenue numeric,
         note text
     );
     insert into sales values
         (1, 'SG', 3818, 4316258.28, 'a'),
         (2, 'US', 3758, 4288649.73, null),
         (3, 'DE', 3760, 4285807.25, 'b'),
         (4, 'AU', 3684, 4222551.29, null),
         (5, 'JP', 3615, 4123133.26, 'c'),
         (6, 'KR', 3683, 4095792.09, 'd'),
         (7, 'VN', 3655, 4095480.64, null),
         (8, 'FR', 3537, 4010419.57, 'e');";

/// A table `n` of `count` rows, more than the first 200 a result reads.
fn numbers(count: usize) -> String {
    let rows: String = (1..=count)
        .map(|n| format!("({n}, {n}.5)"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("create table n(id integer primary key, v real); insert into n values {rows};")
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

fn table(window: &Window, cx: &App) -> Entity<TableState<ResultGrid>> {
    main_window(window, cx)
        .read(cx)
        .active_query()
        .and_then(|tab| tab.read(cx).shown_table())
        .expect("a grid")
}

fn results<T>(window: &Window, cx: &App, f: impl FnOnce(&Results) -> T) -> T {
    let main = main_window(window, cx);
    let tab = main.read(cx).active_query().expect("a query tab").clone();
    f(tab.read(cx).results())
}

fn block(window: &Window, cx: &App) -> Option<Block> {
    table(window, cx).read(cx).delegate().block()
}

/// The words of the bar of a block, or `None` without one.
fn bar(window: &Window) -> Option<String> {
    window
        .try_find("selection-cells")
        .map(|found| found.label().unwrap_or_default().to_owned())
}

fn figure(window: &Window, name: &str) -> Option<String> {
    let id = gpui_kit::SharedString::from(format!("figure-{name}"));
    window
        .try_find(id)
        .map(|found| found.label().unwrap_or_default().to_owned())
}

async fn sqlite_window(cx: &mut TestAppContext, name: &str, sql: &str) -> AnyWindowHandle {
    let url = format!("sqlite://{}", sqlite_file(name).display());
    build(&url, sql);
    server_window(cx, &url).await
}

async fn server_window(cx: &mut TestAppContext, url: &str) -> AnyWindowHandle {
    let (config, password) = ConnectionConfig::from_url(url).unwrap();
    let saved = store(&[]);
    saved
        .store
        .add(
            "shop",
            &config,
            AddOptions::default(),
            password.as_ref(),
            Prompt::Never,
        )
        .unwrap();
    let window = open(cx, &saved);
    settle(cx, window, "the connection", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, _| window.activate_window());
    cx.run_until_parked();
    window
}

/// Replaces the editor's text with `script` and runs it as Run Script does.
async fn run_script(cx: &mut TestAppContext, window: AnyWindowHandle, script: &str, done: &str) {
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, script, cx);
        keys(window, &["cmd-shift-enter"], cx);
    });
    run_ended(cx, window).await;
    let shown = check(cx, window, |window, cx| {
        results(window, cx, |results| results.shown)
    });
    show(cx, window, Shown::Messages);
    summary_starting(cx, window, done).await;
    if let Some(shown) = shown {
        show(cx, window, shown);
    }
}

/// As a click on the tab does; four named tabs push Messages past the width of the test window,
/// where the bar scrolls.
fn show(cx: &mut TestAppContext, window: AnyWindowHandle, shown: Shown) {
    act(cx, window, move |window, cx| {
        let tab = main_window(window, cx)
            .read(cx)
            .active_query()
            .expect("a query tab")
            .clone();
        tab.update(cx, |tab, cx| tab.show(shown, cx));
    });
}

fn hover_click(cx: &mut TestAppContext, window: AnyWindowHandle, tab: &str, button: &'static str) {
    let tab = tab.to_owned();
    act(cx, window, move |window, cx| {
        let slot = slot_of(window, &tab);
        window.hover(("result-tab", slot), cx);
        window.render_frame(cx);
        window.click((button, slot), cx);
    });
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

/// The rows loaded in the grid of `slot`, and the rows it shows.
fn grid_rows(cx: &mut TestAppContext, window: AnyWindowHandle, slot: usize) -> (usize, usize) {
    show(cx, window, Shown::Slot(slot as u64));
    check(cx, window, |window, cx| {
        let table = table(window, cx);
        let grid = table.read(cx).delegate();
        (grid.loaded(), grid.row_count())
    })
}

fn slot_of(window: &Window, title: &str) -> usize {
    match result_tab(window, title) {
        ElementId::NamedInteger(_, slot) => slot as usize,
        other => panic!("{other:?}"),
    }
}

/// Load More until every row of the result is in.
async fn load_all(cx: &mut TestAppContext, window: AnyWindowHandle) {
    loop {
        let (loaded, whole) = check(cx, window, |window, cx| {
            let table = table(window, cx);
            let grid = table.read(cx).delegate();
            (grid.loaded(), grid.whole())
        });
        if whole {
            return;
        }
        act(cx, window, |window, cx| {
            table(window, cx).read(cx).delegate().load_more_rows();
        });
        settle(cx, window, "more rows", |window, cx| {
            let table = table(window, cx);
            let grid = table.read(cx).delegate();
            grid.loaded() > loaded || grid.whole()
        })
        .await;
    }
}

/// Names from the `-- name:` line above each statement; a name a tab of the run has gets ` (2)`;
/// a statement without one is Result N, numbered as before. The tab shows 32 characters of a long
/// name. Messages names the tabs and shows each statement from its first word.
#[gpui_kit::test]
async fn sqlite_result_tabs_take_their_names(cx: &mut TestAppContext) {
    let window = sqlite_window(cx, "names.sqlite", SALES).await;
    run_script(
        cx,
        window,
        "-- for the board\n-- name: Monthly revenue by country and channel, 2026\n\
         select country, revenue from sales order by id;\n\
         -- name: Top products\nselect 1 as a;\n\
         -- name: Top products\nselect 2 as b;\n\
         select 3 as c;",
        "4 of 4 statements ran",
    )
    .await;
    check(cx, window, |window, cx| {
        assert_eq!(
            result_tabs(window),
            [
                "Monthly revenue by country and channel, 2026",
                "Top products",
                "Top products (2)",
                "Result 4"
            ]
        );
        let shown: Vec<String> = results(window, cx, |results| {
            results
                .slots
                .iter()
                .map(|slot| slot.tab_title().to_string())
                .collect()
        });
        assert_eq!(shown[0], "Monthly revenue by country and c…");
        assert_eq!(shown[1..], ["Top products", "Top products (2)", "Result 4"]);
    });
    show(cx, window, Shown::Messages);
    check(cx, window, |window, _| {
        let lines = message_lines(window);
        let ran: Vec<&String> = lines.iter().filter(|line| line.contains(" row")).collect();
        assert_eq!(ran.len(), 4, "{lines:?}");
        assert!(
            ran[0].starts_with(
                "select country, revenue from sales order by id 8 rows · \
                 Monthly revenue by country and channel, 2026 · "
            ),
            "{lines:?}"
        );
        assert!(
            ran[1].starts_with("select 1 as a 1 row · Top products · "),
            "{lines:?}"
        );
        assert!(
            ran[2].starts_with("select 2 as b 1 row · Top products (2) · "),
            "{lines:?}"
        );
        assert!(
            ran[3].starts_with("select 3 as c 1 row · Result 4 · "),
            "{lines:?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains("-- name")),
            "{lines:?}"
        );
    });

    // A click on a line still selects the whole statement, its comments too.
    act(cx, window, |window, cx| {
        let ix = message_line(window, "select 1 as a");
        window.click(("message-line", ix), cx);
    });
    assert_eq!(
        selected_text(cx, window),
        "-- name: Top products\nselect 1 as a"
    );

    // Run alone: the name, else Result.
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(
            window,
            "-- NAME:   Countries  \nselect country from sales",
            cx,
        );
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "8 rows").await;
    check(cx, window, |window, _| {
        assert_eq!(result_tabs(window), ["Countries"]);
    });
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "/* name: Not a name */ select 1", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "1 row").await;
    check(cx, window, |window, _| {
        assert_eq!(result_tabs(window), ["Result"]);
    });
}

/// Pin Result on the tab's hover button: the pin before the name, the time it ran after. Run
/// Script again keeps it at the front, its rows as they were, and the new tabs come after it,
/// numbered among themselves, the first of them shown. Run Again on it reruns it in place and it
/// stays pinned. Close Other Results leaves it; Unpin Result of its menu lets the next run
/// replace it.
#[gpui_kit::test]
async fn sqlite_a_pinned_tab_stays_through_runs(cx: &mut TestAppContext) {
    let window = sqlite_window(cx, "pins.sqlite", &format!("{SALES} {}", numbers(300))).await;
    let script = "-- name: Revenue\nselect sum(revenue) as revenue from sales;\n\
                  -- name: Countries\nselect id from n order by id;\n\
                  select count(*) as n from sales;";
    run_script(cx, window, script, "3 of 3 statements ran").await;
    check(cx, window, |window, _| {
        assert_eq!(result_tabs(window), ["Revenue", "Countries", "Result 3"]);
        let slot = slot_of(window, "Countries");
        assert!(window.try_find(("result-pinned", slot)).is_none());
        assert!(
            !window.find(("pin-result", slot)).visible(),
            "the button shows on hover"
        );
    });
    hover_click(cx, window, "Countries", "pin-result");
    let (slot, ran_at) = check(cx, window, |window, _| {
        let slot = slot_of(window, "Countries");
        let tab = window.find(("result-tab", slot)).bounds();
        let pin = window.find(("result-pinned", slot)).bounds();
        let time = window.find(("result-ran-at", slot)).bounds();
        assert!(pin.left() - tab.left() < px(24.), "the pin before the name");
        assert!(time.left() - pin.right() > px(40.), "the time after it");
        let ran_at = label(window, ("result-ran-at", slot));
        assert_eq!(ran_at.len(), 5, "{ran_at}");
        assert_eq!(&ran_at[2..3], ":");
        assert_eq!(
            window.find(("result-tab", slot)).description(),
            Some("pinned")
        );
        (slot, ran_at)
    });

    // Another table's rows, so the pinned tab is seen to keep its own.
    let changed = "-- name: Revenue\nselect sum(revenue) as revenue from sales;\n\
                   -- name: Countries\nselect id from n where id < 3 order by id;\n\
                   select count(*) as n from sales;";
    run_script(cx, window, changed, "3 of 3 statements ran").await;
    check(cx, window, |window, cx| {
        assert_eq!(
            result_tabs(window),
            ["Countries", "Revenue", "Countries", "Result 3"],
            "the pinned tab first, then the run's in their order"
        );
        let ids = result_tab_ids(window);
        assert_eq!(ids[0], ("result-tab", slot).into());
        assert_eq!(label(window, ("result-ran-at", slot)), ran_at);
        let shown = results(window, cx, |results| {
            results.shown_slot().map(|slot| slot.id)
        });
        assert_eq!(
            ids[1],
            ("result-tab", shown.unwrap() as usize).into(),
            "the first new tab is shown"
        );
        let (pinned_rows, new_rows) = results(window, cx, |results| {
            let rows = |ix: usize| {
                results.slots[ix]
                    .status
                    .as_ref()
                    .map(|status| status.loaded)
            };
            (rows(0), rows(2))
        });
        assert_eq!(pinned_rows, Some(200), "the old rows stay");
        assert_eq!(new_rows, Some(2));
    });
    assert_eq!(
        grid_rows(cx, window, slot),
        (200, 200),
        "its grid keeps them"
    );

    // Run Again of the pinned tab, closed by the run with rows still to read: its own
    // statement, in its place, still pinned.
    act(cx, window, |window, cx| {
        window.click(("result-tab", slot), cx)
    });
    check(cx, window, |window, _| {
        assert!(
            label(window, "result-message").starts_with("Closed when statement 3 started"),
            "{}",
            label(window, "result-message")
        );
    });
    act(cx, window, |window, cx| {
        window.click("message-run-again", cx)
    });
    settle(cx, window, "the pinned tab run again", |window, cx| {
        results(window, cx, |results| {
            results.slots[0].status.as_ref().is_some_and(|status| {
                status.state == qd_engine::RunState::Reading && status.loaded == 200
            })
        })
    })
    .await;
    check(cx, window, |window, _| {
        assert_eq!(
            result_tabs(window),
            ["Countries", "Revenue", "Countries", "Result 3"]
        );
        assert_eq!(result_tab_ids(window)[0], ("result-tab", slot).into());
        assert!(window.try_find(("result-pinned", slot)).is_some());
    });

    // Run alone with a pinned tab: the new one is Result.
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select 42 as answer", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "1 row").await;
    check(cx, window, |window, _| {
        assert_eq!(result_tabs(window), ["Countries", "Result"]);
    });
    assert_eq!(grid_rows(cx, window, slot), (200, 200));

    act(cx, window, |window, cx| {
        window.click(("result-tab", slot), cx)
    });
    act(cx, window, |window, cx| {
        window.hover(("result-tab", slot), cx)
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    check(cx, window, |window, _| {
        assert!(window.try_find(("result-tab-tooltip", slot)).is_some());
    });
    act(cx, window, |window, cx| {
        window.right_click(("result-tab", slot), cx)
    });
    act(cx, window, |window, cx| {
        window.hover(("result-tab", slot), cx)
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    check(cx, window, |window, _| {
        assert!(
            window.try_find(("result-tab-tooltip", slot)).is_none(),
            "no tooltip over the menu"
        );
    });
    check(cx, window, |window, _| {
        assert!(shows(window, "result-menu"));
        assert_eq!(label(window, "result-menu-pin"), "Unpin Result");
        assert_eq!(label(window, "result-menu-close"), "Close Result");
        assert_eq!(
            label(window, "result-menu-close-others"),
            "Close Other Results"
        );
    });
    act(cx, window, |window, cx| {
        window.click("result-menu-close-others", cx)
    });
    check(cx, window, |window, _| {
        assert!(!shows(window, "result-menu"));
        assert_eq!(
            result_tabs(window),
            ["Countries"],
            "Result went, the pin stays"
        );
    });

    act(cx, window, |window, cx| {
        window.right_click(("result-tab", slot), cx)
    });
    act(cx, window, |window, cx| window.click("result-menu-pin", cx));
    check(cx, window, |window, _| {
        assert!(window.try_find(("result-pinned", slot)).is_none());
    });
    run_script(cx, window, script, "3 of 3 statements ran").await;
    check(cx, window, |window, _| {
        assert_eq!(
            result_tabs(window),
            ["Revenue", "Countries", "Result 3"],
            "unpinned, the run replaced it"
        );
    });

    // A pinned Result N keeps its number; the run's own count leaves it out.
    hover_click(cx, window, "Result 3", "pin-result");
    run_script(cx, window, script, "3 of 3 statements ran").await;
    check(cx, window, |window, _| {
        assert_eq!(
            result_tabs(window),
            ["Result 3", "Revenue", "Countries", "Result 3"]
        );
    });
}

/// A statement that ends at once goes on to the next: each one waited out the 100 ms tick that
/// draws the progress, so twenty `select`s took 2.2 s in the app.
#[gpui_kit::test]
async fn sqlite_a_script_goes_on_as_each_statement_ends(cx: &mut TestAppContext) {
    let window = sqlite_window(cx, "quick.sqlite", "create table t(n integer);").await;
    let script: String = (1..=40)
        .map(|n| format!("insert into t values ({n});\n"))
        .collect();
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, &script, cx);
    });
    cx.run_until_parked();

    let started = Instant::now();
    act(cx, window, |window, cx| {
        keys(window, &["cmd-shift-enter"], cx)
    });
    run_ended(cx, window).await;
    let took = started.elapsed();
    show(cx, window, Shown::Messages);
    summary_starting(cx, window, "40 of 40 statements ran").await;
    let most = time_limit::on_this_cpu(Duration::from_secs(2));
    assert!(took < most, "{took:?} for 40 statements");
}

/// A drag over the cells picks a block; the bar under the grid has its figures; Shift and a
/// click, Shift and an arrow move its far corner; `⌘C` copies it as TSV; a click on a figure
/// copies the figure; Select Column of a column's menu picks the column; `Esc` lets it go.
#[gpui_kit::test]
async fn sqlite_a_block_of_cells_has_its_figures(cx: &mut TestAppContext) {
    let window = sqlite_window(cx, "block.sqlite", SALES).await;
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(
            window,
            "select country, orders, revenue, note from sales order by id",
            cx,
        );
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "8 rows").await;

    act(cx, window, |window, cx| {
        window.drag_to(cell(0, 3), cell(7, 3), cx)
    });
    check(cx, window, |window, cx| {
        assert_eq!(
            block(window, cx),
            Some(Block {
                from: (0, 3),
                to: (7, 3)
            })
        );
        assert_eq!(bar(window).as_deref(), Some("8 cells selected"));
        assert_eq!(figure(window, "sum").as_deref(), Some("Sum 33438092.11"));
        assert_eq!(figure(window, "avg").as_deref(), Some("Avg 4179761.5138"));
        assert_eq!(figure(window, "count").as_deref(), Some("Count 8"));
        assert_eq!(figure(window, "min").as_deref(), Some("Min 4010419.57"));
        assert_eq!(figure(window, "max").as_deref(), Some("Max 4316258.28"));
        assert!(!shows(window, "selection-not-numbers"));
        assert!(!shows(window, "selection-loaded"), "every row is loaded");
        assert!(
            !shows(window, "result-rows"),
            "the bar takes the line's place"
        );
        assert_eq!(window.find("result-footer").description(), Some("picked"));
        assert_eq!(
            table(window, cx).read(cx).selected_cell(),
            Some((7, 3)),
            "the far corner is the cell selected"
        );
    });

    // Two columns, a text column with NULL among them.
    click(cx, window, cell(0, 3));
    click_with(cx, window, cell(3, 4), Modifiers::shift());
    check(cx, window, |window, cx| {
        assert_eq!(
            block(window, cx),
            Some(Block {
                from: (0, 3),
                to: (3, 4)
            })
        );
        assert_eq!(bar(window).as_deref(), Some("8 cells selected"));
        // Four numbers, two notes, two NULL.
        assert_eq!(figure(window, "count").as_deref(), Some("Count 6"));
        assert_eq!(figure(window, "sum").as_deref(), Some("Sum 17113266.55"));
        assert_eq!(figure(window, "avg").as_deref(), Some("Avg 4278316.6375"));
        assert_eq!(label(window, "selection-not-numbers"), "2 not numbers");
    });

    // Shift and the arrows.
    act(cx, window, |window, cx| {
        keys(window, &["shift-left", "shift-left"], cx)
    });
    check(cx, window, |window, cx| {
        assert_eq!(
            block(window, cx),
            Some(Block {
                from: (0, 3),
                to: (3, 2)
            })
        );
        assert_eq!(bar(window).as_deref(), Some("8 cells selected"));
        assert_eq!(figure(window, "min").as_deref(), Some("Min 3684"));
    });
    act(cx, window, |window, cx| {
        keys(window, &["shift-up", "shift-up", "shift-up"], cx)
    });
    check(cx, window, |window, cx| {
        assert_eq!(
            block(window, cx),
            Some(Block {
                from: (0, 3),
                to: (0, 2)
            })
        );
        assert_eq!(bar(window).as_deref(), Some("2 cells selected"));
        assert_eq!(figure(window, "sum").as_deref(), Some("Sum 4320076.28"));
    });
    act(cx, window, |window, cx| keys(window, &["cmd-c"], cx));
    assert_eq!(clipboard(cx), "3818\t4316258.28");
    label_starting(cx, window, "toast", "Copied 2 cells.").await;

    act(cx, window, |window, cx| window.click("figure-sum", cx));
    assert_eq!(clipboard(cx), "4320076.28");
    label_starting(cx, window, "toast", "Copied 4320076.28").await;

    // Text alone: the count only.
    act(cx, window, |window, cx| {
        window.drag_to(cell(0, 4), cell(7, 4), cx)
    });
    check(cx, window, |window, _| {
        assert_eq!(bar(window).as_deref(), Some("8 cells selected"));
        assert_eq!(figure(window, "count").as_deref(), Some("Count 5"));
        assert!(figure(window, "sum").is_none());
        assert!(!shows(window, "selection-not-numbers"));
    });

    // A click on another cell lets the block go; so does `Esc`.
    act(cx, window, |window, cx| window.click(cell(5, 1), cx));
    check(cx, window, |window, cx| {
        assert_eq!(block(window, cx), None);
        assert_eq!(bar(window), None);
        assert!(shows(window, "result-rows"));
    });
    act(cx, window, |window, cx| {
        window.right_click(("column-head", 2usize), cx)
    });
    check(cx, window, |window, _| {
        assert_eq!(label(window, "menu-select-column"), "Select Column");
    });
    act(cx, window, |window, cx| {
        window.click("menu-select-column", cx)
    });
    check(cx, window, |window, cx| {
        assert_eq!(
            block(window, cx),
            Some(Block {
                from: (7, 3),
                to: (0, 3)
            })
        );
        assert_eq!(figure(window, "sum").as_deref(), Some("Sum 33438092.11"));
    });
    act(cx, window, |window, cx| keys(window, &["escape"], cx));
    check(cx, window, |window, cx| {
        assert_eq!(block(window, cx), None);
        assert_eq!(bar(window), None);
    });

    // Picked rows and a block never stand together.
    act(cx, window, |window, cx| {
        window.drag_to(cell(1, 2), cell(2, 3), cx)
    });
    click(cx, window, cell(4, 0));
    click_with(cx, window, cell(6, 0), Modifiers::shift());
    check(cx, window, |window, cx| {
        assert_eq!(block(window, cx), None);
        assert_eq!(
            label(window, "selection-rows"),
            "3 rows selected",
            "the rows' bar as before"
        );
    });
}

/// A drag that goes below the grid keeps picking rows as the grid scrolls; the button let go
/// outside the grid ends the drag.
#[gpui_kit::test]
async fn sqlite_a_drag_past_the_edge_scrolls(cx: &mut TestAppContext) {
    let window = sqlite_window(cx, "edge.sqlite", &numbers(300)).await;
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select id, v from n order by id", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "200 rows loaded").await;
    let (from, below) = check(cx, window, |window, _| {
        let grid = window.find("result-grid").bounds();
        let from = window.find(cell(0, 2)).bounds().center();
        (
            from,
            point(from.x, grid.origin.y + grid.size.height + px(20.)),
        )
    });
    act(cx, window, |window, cx| {
        window.dispatch_event(
            MouseMoveEvent {
                position: from,
                pressed_button: None,
                modifiers: Modifiers::none(),
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            MouseDownEvent {
                button: MouseButton::Left,
                position: from,
                modifiers: Modifiers::none(),
                click_count: 1,
                first_mouse: false,
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
        window.dispatch_event(
            MouseMoveEvent {
                position: below,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::none(),
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
    });
    cx.executor().advance_clock(Duration::from_millis(2_000));
    cx.run_until_parked();
    let reached = check(cx, window, |window, cx| {
        assert!(table(window, cx).read(cx).delegate().dragging());
        block(window, cx).expect("a block").to
    });
    assert_eq!(reached.1, 2);
    assert!(reached.0 >= 40, "{reached:?}");
    check(cx, window, |window, cx| {
        let shown = table(window, cx).read(cx).visible_range().rows().clone();
        assert!(shown.contains(&reached.0), "{shown:?} {reached:?}");
    });
    act(cx, window, |window, cx| {
        window.dispatch_event(
            MouseUpEvent {
                button: MouseButton::Left,
                position: below,
                modifiers: Modifiers::none(),
                click_count: 1,
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
    });
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    let after = check(cx, window, |window, cx| {
        assert!(!table(window, cx).read(cx).delegate().dragging());
        block(window, cx).expect("a block").to
    });
    assert_eq!(after, reached, "the block stays where the drag ended");
    check(cx, window, |window, _| {
        let cells = (after.0 + 1).to_string();
        assert_eq!(
            bar(window),
            Some(format!(
                "{} cells selected",
                qd_desktop::result::count(cells.parse().unwrap())
            ))
        );
    });
}

/// A large block is worked out off the UI thread: the bar says Calculating… until its figures come.
/// Only the loaded rows count while more remain.
#[gpui_kit::test]
async fn sqlite_a_large_block_counts_the_loaded_rows(cx: &mut TestAppContext) {
    let sql = "create table big(id integer primary key, v numeric);
               with recursive k(n) as (select 1 union all select n + 1 from k where n < 30000)
               insert into big select n, n * 0.25 from k;";
    let window = sqlite_window(cx, "large.sqlite", sql).await;
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select v from big order by id", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "200 rows loaded").await;
    act(cx, window, |window, cx| {
        table(window, cx).update(cx, |table, cx| ResultGrid::select_column(table, 0, cx));
    });
    check(cx, window, |window, _| {
        assert_eq!(bar(window).as_deref(), Some("200 cells selected"));
        // 0.25 + 0.5 + … + 50 = 0.25 · 200 · 201 / 2
        assert_eq!(figure(window, "sum").as_deref(), Some("Sum 5025.00"));
        assert_eq!(label(window, "selection-loaded"), "of 200 loaded rows");
    });
    // Load More does not grow the block; Select Column again takes every row.
    load_all(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(table(window, cx).read(cx).delegate().loaded(), 30_000);
        assert_eq!(bar(window).as_deref(), Some("200 cells selected"));
        assert_eq!(figure(window, "sum").as_deref(), Some("Sum 5025.00"));
        assert!(
            !shows(window, "selection-loaded"),
            "every row is loaded now"
        );
    });
    act(cx, window, |window, cx| {
        table(window, cx).update(cx, |table, cx| ResultGrid::select_column(table, 0, cx));
    });
    check(cx, window, |window, _| {
        assert_eq!(bar(window).as_deref(), Some("30,000 cells selected"));
        assert!(
            shows(window, "selection-calculating"),
            "over 20,000 cells, off the UI thread"
        );
    });
    settle(cx, window, "the figures", |window, _| {
        figure(window, "sum").is_some()
    })
    .await;
    check(cx, window, |window, _| {
        // 0.25 · 30000 · 30001 / 2
        assert_eq!(figure(window, "sum").as_deref(), Some("Sum 112503750.00"));
        assert_eq!(figure(window, "avg").as_deref(), Some("Avg 3750.125"));
        assert_eq!(figure(window, "count").as_deref(), Some("Count 30,000"));
        assert!(!shows(window, "selection-loaded"));
        assert!(!shows(window, "selection-calculating"));
    });
}

/// The same script on each database: tabs named by `-- name:`, and the sum of a `decimal(20,4)`
/// column picked with Select Column is the server's `sum()` to the last digit; a block of times
/// has the earliest and the latest.
async fn sums_as_the_server(cx: &mut TestAppContext, url: &str, kind: Kind) {
    let (decimal, time) = match kind {
        Kind::Postgres => ("numeric(20,4)", "timestamptz"),
        Kind::MySql => ("decimal(20,4)", "datetime"),
        Kind::SqlServer => ("decimal(20,4)", "datetimeoffset"),
    };
    // On SQL Server the text and the instants go in other orders: 03:00, 04:00 and 05:30 UTC.
    let times = match kind {
        Kind::SqlServer => [
            "'2026-01-01 10:00:00 +07:00'",
            "'2026-01-01 04:00:00 +00:00'",
            "'2026-01-01 00:30:00 -05:00'",
        ],
        _ => [
            "'2026-03-01 10:00:00'",
            "'2026-01-15 08:30:00'",
            "'2026-02-01 00:00:00'",
        ],
    };
    build(
        url,
        &format!(
            "drop table if exists qd_m9_amounts;
             create table qd_m9_amounts(id int primary key, amount {decimal}, at {time});
             insert into qd_m9_amounts values
                 (1, 12345678901234.5678, {}),
                 (2, -0.0001, {}),
                 (3, 0.1, {}),
                 (4, 0.2, null),
                 (5, null, null),
                 (6, 99999999999999.9999, null);",
            times[0], times[1], times[2]
        ),
    );
    let window = server_window(cx, url).await;
    run_script(
        cx,
        window,
        "-- name: Amounts\nselect amount, at from qd_m9_amounts order by id;\n\
         -- name: Server sum\nselect sum(amount) as total from qd_m9_amounts;",
        "2 of 2 statements ran",
    )
    .await;
    check(cx, window, |window, _| {
        assert_eq!(result_tabs(window), ["Amounts", "Server sum"]);
    });
    act(cx, window, |window, cx| {
        let id = result_tab(window, "Server sum");
        window.click(id, cx);
    });
    let server = check(cx, window, |window, cx| {
        let grid = table(window, cx);
        gpui_kit::component::table::TableDelegate::cell_text(grid.read(cx).delegate(), 0, 1, cx)
    });
    assert_eq!(server, "112345678901234.8676", "{kind:?}");
    act(cx, window, |window, cx| {
        let id = result_tab(window, "Amounts");
        window.click(id, cx);
    });
    act(cx, window, |window, cx| {
        table(window, cx).update(cx, |table, cx| ResultGrid::select_column(table, 0, cx));
    });
    check(cx, window, |window, _| {
        assert_eq!(bar(window).as_deref(), Some("6 cells selected"));
        assert_eq!(
            figure(window, "sum"),
            Some(format!("Sum {server}")),
            "{kind:?}"
        );
        assert_eq!(figure(window, "count").as_deref(), Some("Count 5"));
        assert_eq!(figure(window, "min").as_deref(), Some("Min -0.0001"));
        assert_eq!(
            figure(window, "max").as_deref(),
            Some("Max 99999999999999.9999")
        );
    });
    act(cx, window, |window, cx| {
        table(window, cx).update(cx, |table, cx| ResultGrid::select_column(table, 1, cx));
    });
    check(cx, window, |window, _| {
        assert_eq!(figure(window, "count").as_deref(), Some("Count 3"));
        let earliest = figure(window, "earliest").expect("times");
        let latest = figure(window, "latest").expect("times");
        match kind {
            Kind::SqlServer => {
                assert!(
                    earliest.starts_with("Earliest 2026-01-01 10:00:00"),
                    "{earliest}"
                );
                assert!(latest.starts_with("Latest 2026-01-01 00:30:00"), "{latest}");
            }
            _ => {
                assert!(earliest.contains("2026-01-15 08:30:00"), "{earliest}");
                assert!(latest.contains("2026-03-01 10:00:00"), "{latest}");
            }
        }
    });
    build(url, "drop table qd_m9_amounts;");
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Postgres,
    MySql,
    SqlServer,
}

#[gpui_kit::test]
async fn postgres_sums_as_the_server(cx: &mut TestAppContext) {
    sums_as_the_server(cx, &postgres_url(), Kind::Postgres).await;
}

#[gpui_kit::test]
async fn mysql_sums_as_the_server(cx: &mut TestAppContext) {
    sums_as_the_server(cx, &mysql_url(), Kind::MySql).await;
}

#[gpui_kit::test]
async fn mariadb_sums_as_the_server(cx: &mut TestAppContext) {
    let url = std::env::var("QD_TEST_MARIADB_URL")
        .unwrap_or_else(|_| "mysql://qd:qd_test@127.0.0.1:53307/qd_test".to_owned());
    sums_as_the_server(cx, &url, Kind::MySql).await;
}

#[gpui_kit::test]
async fn sqlserver_sums_as_the_server(cx: &mut TestAppContext) {
    let url = std::env::var("QD_TEST_SQLSERVER_URL")
        .unwrap_or_else(|_| "sqlserver://qd:qd_test@127.0.0.1:51433/qd_test".to_owned());
    sums_as_the_server(cx, &url, Kind::SqlServer).await;
}

/// SQLite holds `numeric` as a float: the sum is the exact sum of what the grid shows.
#[gpui_kit::test]
async fn sqlite_sums_what_the_grid_shows(cx: &mut TestAppContext) {
    let window = sqlite_window(
        cx,
        "sum.sqlite",
        "create table t(id integer primary key, v numeric);
         insert into t(v) values (0.1), (0.2), (0.7), (null);",
    )
    .await;
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select id, v from t order by id", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "4 rows").await;
    label_starting(cx, window, "edit-state", "main.t · editable").await;
    act(cx, window, |window, cx| {
        table(window, cx).update(cx, |table, cx| ResultGrid::select_column(table, 1, cx));
    });
    check(cx, window, |window, _| {
        assert_eq!(figure(window, "sum").as_deref(), Some("Sum 1.0"));
        assert_eq!(figure(window, "avg").as_deref(), Some("Avg 0.3333"));
        assert_eq!(figure(window, "count").as_deref(), Some("Count 3"));
    });

    // A cell edited and not saved counts with its new value, in the same block again.
    act(cx, window, |window, cx| window.double_click(cell(1, 2), cx));
    check(cx, window, |window, _| {
        assert!(window.try_find("cell-editor").is_some())
    });
    act(cx, window, |window, cx| type_text(window, "0.5", cx));
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    act(cx, window, |window, cx| {
        table(window, cx).update(cx, |table, cx| ResultGrid::select_column(table, 1, cx));
    });
    check(cx, window, |window, _| {
        assert_eq!(figure(window, "sum").as_deref(), Some("Sum 1.3"));
        assert_eq!(figure(window, "max").as_deref(), Some("Max 0.7"));
        assert_eq!(figure(window, "count").as_deref(), Some("Count 3"));
    });

    // The frame after a change already has its figures: the app may draw no other frame until
    // the pointer moves.
    cx.update_window(window, |_, window, cx| {
        table(window, cx).update(cx, |table, cx| ResultGrid::revert(table, 1, 1, cx));
        window.render_frame(cx);
        assert_eq!(
            figure(window, "sum").as_deref(),
            Some("Sum 1.0"),
            "the cell reverted"
        );
    })
    .unwrap();
    cx.update_window(window, |_, window, cx| {
        table(window, cx).update(cx, |table, cx| ResultGrid::select_column(table, 0, cx));
        window.render_frame(cx);
        assert!(!shows(window, "selection-calculating"));
        assert_eq!(figure(window, "count").as_deref(), Some("Count 4"));
    })
    .unwrap();
}

/// `cargo test --release -p qd-desktop --test run_script_tabs -- --ignored --nocapture`: Select
/// Column over a million loaded rows. The part on the UI thread, then the figures, against 0.5 s.
#[gpui_kit::test]
#[ignore = "timing; run in release"]
async fn a_million_cells_figure_within_half_a_second(cx: &mut TestAppContext) {
    let window = sqlite_window(cx, "million.sqlite", "create table t(a integer);").await;
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(
            window,
            "with recursive c(n) as (select 1 union all select n + 1 from c where n < 1000000) \
             select n * 0.25 as v, n from c",
            cx,
        );
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "200 rows loaded").await;
    check(cx, window, |window, cx| {
        let main = main_window(window, cx);
        let tab = main.read(cx).active_query().unwrap().read(cx);
        if let Some(Phase::Run(run)) = tab.results().shown_slot().map(|slot| &slot.phase) {
            run.want_rows(1_000_000);
        }
    });
    label_starting(cx, window, "result-rows", "1,000,000 rows").await;

    let started = Instant::now();
    cx.update_window(window, |_, window, cx| {
        table(window, cx).update(cx, |table, cx| ResultGrid::select_column(table, 0, cx));
        window.render_frame(cx);
    })
    .unwrap();
    let ui = started.elapsed();
    check(cx, window, |window, _| {
        assert!(shows(window, "selection-calculating"));
    });
    settle(cx, window, "the figures", |window, _| {
        figure(window, "sum").is_some()
    })
    .await;
    let took = started.elapsed();
    check(cx, window, |window, _| {
        // 0.25 · 1000000 · 1000001 / 2
        assert_eq!(
            figure(window, "sum").as_deref(),
            Some("Sum 125000125000.00")
        );
        assert_eq!(figure(window, "avg").as_deref(), Some("Avg 125000.125"));
        assert_eq!(figure(window, "count").as_deref(), Some("Count 1,000,000"));
    });
    eprintln!("a million cells: {ui:?} on the UI thread, the figures in {took:?}");
    assert!(ui < Duration::from_millis(100), "{ui:?} on the UI thread");
    assert!(took < Duration::from_millis(500), "{took:?}");
}
