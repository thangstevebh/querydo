//! Data of the table tab on the five databases of `docker/compose.yml`: the WHERE and ORDER BY
//! fields, text the app does not send, what the server refuses or points at, the heads, Sort and
//! Filter… writing the fields, the run's progress and Cancel, the history, the fields kept with the
//! workspace, and SQL INSERT.
//!
//! The save panel is the test platform's: each export answers it with a path.

use std::path::Path;
use std::time::{Duration, Instant};

use gpui_kit::component::input::EditorState;
use gpui_kit::component::table::TableDelegate as _;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ElementId, Entity, Focusable as _, ScrollDelta,
    TestAppContext, Window, point, px,
};
use qd_core::FilterField;
use qd_desktop::history::History;
use qd_desktop::table_tab::Problem;
use qd_desktop::workspace::Workspaces;
use qd_store::HistoryQuery;

#[allow(dead_code)]
mod common;

use common::*;

fn field(window: &Window, cx: &App, which: FilterField) -> Entity<EditorState> {
    main_window(window, cx)
        .read(cx)
        .active_table(cx)
        .expect("a table tab in front")
        .read(cx)
        .table()
        .expect("Data")
        .field(which)
        .editor
        .clone()
}

fn text_of(window: &Window, cx: &App, which: FilterField) -> String {
    field(window, cx, which).read(cx).value().to_string()
}

fn problem(window: &Window, cx: &App) -> Option<Problem> {
    main_window(window, cx)
        .read(cx)
        .active_table(cx)?
        .read(cx)
        .table()?
        .problem
        .clone()
}

/// `text` in a field in place of what it had, as a paste does.
fn put(window: &mut Window, which: FilterField, text: &str, cx: &mut App) {
    let editor = field(window, cx, which);
    editor.update(cx, |editor, cx| {
        editor.focus(window, cx);
        let all = 0..editor.value().len();
        editor.set_selected_range(all, cx);
        editor.replace(text.to_owned(), window, cx);
    });
    window.render_frame(cx);
}

/// `text` in a field, then `↵` there; waits for the run to end.
async fn write(cx: &mut TestAppContext, window: AnyWindowHandle, which: FilterField, text: &str) {
    act(cx, window, |window, cx| put(window, which, text, cx));
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    run_ended(cx, window).await;
}

/// The first column of every row the grid shows.
fn ids(window: &Window, cx: &App) -> Vec<String> {
    let tab = main_window(window, cx)
        .read(cx)
        .active_query()
        .unwrap()
        .read(cx);
    let table = tab
        .results()
        .shown_slot()
        .and_then(|slot| slot.table.clone())
        .expect("a grid");
    let grid = table.read(cx).delegate();
    (0..grid.row_count())
        .map(|row| grid.cell_text(row, 1, cx))
        .collect()
}

fn head(col: usize) -> ElementId {
    ("column-head", col).into()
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

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, move |window, cx| window.click(id, cx));
}

async fn ids_are(cx: &mut TestAppContext, window: AnyWindowHandle, want: &[&str]) {
    settle(cx, window, &format!("rows {want:?}"), |window, cx| {
        ids(window, cx) == want
    })
    .await;
}

async fn problem_starts(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str) -> String {
    label_starting(cx, window, "data-problem", start).await
}

/// `orders (id, customer_id, status, note)`: 1 and 3 are new, 2 is paid.
fn orders(kind: Db) -> String {
    let text = match kind {
        Db::SqlServer => "nvarchar(10)",
        _ => "varchar(10)",
    };
    format!(
        "create table {ORDERS} (id int primary key, customer_id int not null, \
         status {text} not null, note {text});
         insert into {ORDERS} values (1, 1, 'new', null), (2, 1, 'paid', 'x'), \
         (3, 2, 'new', null);"
    )
}

const SCHEMA: &str = "qd_desktop_table_data";
const ORDERS: &str = "qd_desktop_table_data.orders";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Db {
    Sqlite,
    Postgres,
    MySql,
    SqlServer,
}

/// What Data does on every database: WHERE and ORDER BY with `↵`, the arrows of the heads, a
/// click on a head, text that is not sent, an error of the server, no rows. `orders` is open in
/// Data, with its three rows.
async fn reads_with_the_fields(cx: &mut TestAppContext, window: AnyWindowHandle, kind: Db) {
    check(cx, window, |window, cx| {
        let mut shown = ids(window, cx);
        shown.sort();
        assert_eq!(shown, ["1", "2", "3"], "{kind:?}");
        assert!(shows(window, "data-bar"));
        assert_eq!(label(window, "data-where"), "WHERE");
        assert_eq!(label(window, "data-order"), "ORDER BY");
        // WHERE is twice as wide as ORDER BY.
        let wide = window.find("data-where").bounds().size.width;
        let narrow = window.find("data-order").bounds().size.width;
        assert!((wide / narrow - 2.).abs() < 0.1, "{wide:?} {narrow:?}");
        assert!(!shows(window, "data-problem"));
    });

    write(cx, window, FilterField::Where, "status = 'new'").await;
    label_starting(cx, window, "result-rows", "2 rows").await;
    write(cx, window, FilterField::OrderBy, "id desc").await;
    ids_are(cx, window, &["3", "1"]).await;
    check(cx, window, |window, _| {
        assert_eq!(
            window.find(head(0)).description(),
            Some("descending 1"),
            "{kind:?}"
        );
        assert_eq!(window.find(head(2)).description(), None);
    });

    // A click on a head writes the ORDER BY and runs again: descending → none → ascending.
    click(cx, window, head(0));
    run_ended(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(text_of(window, cx, FilterField::OrderBy), "");
        assert_eq!(window.find(head(0)).description(), None, "{kind:?}");
    });
    click(cx, window, head(0));
    run_ended(cx, window).await;
    ids_are(cx, window, &["1", "3"]).await;
    check(cx, window, |window, cx| {
        assert_eq!(text_of(window, cx, FilterField::OrderBy), "id");
        assert_eq!(window.find(head(0)).description(), Some("ascending 1"));
    });

    // Text that would end the WHERE is not sent: the field says where, the grid keeps its rows.
    write(
        cx,
        window,
        FilterField::Where,
        "status = 'new'; delete from orders",
    )
    .await;
    problem_starts(
        cx,
        window,
        "Only a condition fits in WHERE. The ; at character 15 would end it",
    )
    .await;
    check(cx, window, |window, cx| {
        assert!(shows(window, "data-problem-open"));
        assert_eq!(
            problem(window, cx).unwrap().at,
            Some((FilterField::Where, 14..34)),
            "from the ; to the end"
        );
        assert_eq!(ids(window, cx), ["1", "3"], "{kind:?}");
    });

    // The server's error: its words under the bar, the rows of the run before.
    write(cx, window, FilterField::Where, "totl > 1").await;
    let said = problem_starts(cx, window, "").await;
    check(cx, window, |window, cx| {
        assert!(said.contains("totl"), "{kind:?}: {said}");
        assert!(!shows(window, "data-problem-open"));
        assert_eq!(ids(window, cx), ["1", "3"], "{kind:?}");
        if kind == Db::Postgres {
            assert_eq!(
                problem(window, cx).unwrap().at,
                Some((FilterField::Where, 0..4))
            );
        }
    });

    // An edit takes the line away; no rows says so in the grid.
    write(cx, window, FilterField::Where, "status = 'gone'").await;
    label_starting(cx, window, "data-empty", "No rows match this WHERE.").await;
    check(cx, window, |window, cx| {
        assert!(!shows(window, "data-problem"));
        assert!(problem(window, cx).is_none());
    });
    write(cx, window, FilterField::Where, "").await;
    write(cx, window, FilterField::OrderBy, "").await;
    label_starting(cx, window, "result-rows", "3 rows").await;
}

/// A keyword menu that opened by itself in a field leaves Enter to the field, which runs what was
/// typed; after the arrows, Enter takes the item.
#[gpui_kit::test]
async fn sqlite_enter_runs_a_field_past_a_keyword_menu(cx: &mut TestAppContext) {
    let path = sqlite_file("data-keyword.db");
    let url = format!("sqlite://{}", path.display());
    build(&url, &orders(Db::Sqlite).replace(ORDERS, "orders"));
    let saved = store(&[("shop", &url)]);
    start(cx, &saved, None);
    let window = open_window(cx);
    open_data(cx, window, "shop", "main", "orders").await;
    let keyword_menu = |window: &mut Window, _: &mut App| {
        suggestions(window)
            .first()
            .is_some_and(|first| first == "DESC")
    };

    act(cx, window, |window, cx| {
        put(window, FilterField::OrderBy, "", cx);
        type_text(window, "id de", cx);
    });
    settle(cx, window, "the keyword menu", keyword_menu).await;
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    settle(cx, window, "the server's error", |window, cx| {
        problem(window, cx).is_some()
    })
    .await;
    let said = problem_starts(cx, window, "").await;
    check(cx, window, |window, cx| {
        assert!(said.contains("\"de\""), "{said}");
        assert!(!shows(window, "suggest-menu"));
        assert_eq!(text_of(window, cx, FilterField::OrderBy), "id de");
    });

    act(cx, window, |window, cx| type_text(window, "sc", cx));
    pause(cx).await;
    check(cx, window, |window, _| {
        assert!(!shows(window, "suggest-menu"), "DESC is whole")
    });
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    run_ended(cx, window).await;
    ids_are(cx, window, &["3", "2", "1"]).await;

    act(cx, window, |window, cx| {
        put(window, FilterField::OrderBy, "", cx);
        type_text(window, "id de", cx);
    });
    settle(cx, window, "the keyword menu", keyword_menu).await;
    act(cx, window, |window, cx| {
        keys(window, &["down", "up", "enter"], cx)
    });
    check(cx, window, |window, cx| {
        assert!(!shows(window, "suggest-menu"));
        assert_eq!(text_of(window, cx, FilterField::OrderBy), "id desc");
    });
}

/// A suggestion taken in WHERE is followed by a space, so the next word can be typed at once; one
/// that is there already is stepped over, and none goes before `)`. ORDER BY has none.
#[gpui_kit::test]
async fn sqlite_a_suggestion_in_where_ends_with_a_space(cx: &mut TestAppContext) {
    let path = sqlite_file("data-space.db");
    let url = format!("sqlite://{}", path.display());
    build(&url, &orders(Db::Sqlite).replace(ORDERS, "orders"));
    let saved = store(&[("shop", &url)]);
    start(cx, &saved, None);
    let window = open_window(cx);
    open_data(cx, window, "shop", "main", "orders").await;
    let state = |cx: &mut TestAppContext, which: FilterField| {
        check(cx, window, |window, cx| {
            let field = field(window, cx, which).read(cx);
            let mut text = field.value().to_string();
            text.insert(field.cursor(), '|');
            text
        })
    };

    for (key, after) in [("tab", "status |"), ("enter", "status |")] {
        act(cx, window, |window, cx| {
            put(window, FilterField::Where, "", cx);
            type_text(window, "sta", cx);
        });
        suggests(cx, window, "status").await;
        act(cx, window, |window, cx| keys(window, &[key], cx));
        assert_eq!(state(cx, FilterField::Where), after, "{key}");
        check(cx, window, |window, _| {
            assert!(!shows(window, "suggest-menu"), "the space opens nothing")
        });
    }
    act(cx, window, |window, cx| type_text(window, "is", cx));
    let words = suggests(cx, window, "IS").await;
    let null = words.iter().position(|word| word == "IS NULL");
    click(cx, window, suggestion(null.expect("IS NULL")));
    assert_eq!(state(cx, FilterField::Where), "status is null |");

    // A space that is there already is stepped over.
    act(cx, window, |window, cx| {
        put(window, FilterField::Where, "st = 'new'", cx);
        field(window, cx, FilterField::Where)
            .update(cx, |editor, cx| editor.set_selected_range(2..2, cx));
        type_text(window, "a", cx);
    });
    suggests(cx, window, "status").await;
    act(cx, window, |window, cx| keys(window, &["tab"], cx));
    assert_eq!(state(cx, FilterField::Where), "status |= 'new'");
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    run_ended(cx, window).await;
    ids_are(cx, window, &["1", "3"]).await;

    act(cx, window, |window, cx| {
        put(window, FilterField::Where, "", cx);
        type_text(window, "lower(sta", cx);
    });
    suggests(cx, window, "status").await;
    act(cx, window, |window, cx| keys(window, &["tab"], cx));
    assert_eq!(state(cx, FilterField::Where), "lower(status|)");

    act(cx, window, |window, cx| {
        put(window, FilterField::OrderBy, "", cx);
        type_text(window, "sta", cx);
    });
    suggests(cx, window, "status").await;
    act(cx, window, |window, cx| keys(window, &["tab"], cx));
    assert_eq!(state(cx, FilterField::OrderBy), "status|");
}

/// SQLite: the fields, Sort and Filter… of the column menu, Open in SQL Editor, the history, an
/// empty table, the fields kept with the workspace, and SQL INSERT of Data.
#[gpui_kit::test]
async fn sqlite_reads_with_the_fields_and_keeps_them(cx: &mut TestAppContext) {
    let path = sqlite_file("data.db");
    let url = format!("sqlite://{}", path.display());
    build(
        &url,
        &format!(
            "attach database ':memory:' as unused;
             {}
             create table archive (id integer primary key);",
            orders(Db::Sqlite).replace(ORDERS, "orders"),
        ),
    );
    let saved = store(&[("shop", &url)]);
    let root = empty_dir();
    let workspace = || Workspaces::open(Some(root.join("workspace")));
    start(cx, &saved, Some(workspace()));
    let history = empty_dir().join("history.sqlite");
    cx.update(|cx| cx.set_global(History::open(Some(history))));
    let window = open_window(cx);
    open_data(cx, window, "shop", "main", "orders").await;
    reads_with_the_fields(cx, window, Db::Sqlite).await;

    // Shift and a click adds a column to the order; Sort of the menu puts it alone.
    click(cx, window, head(2));
    run_ended(cx, window).await;
    act(cx, window, |window, cx| {
        window.click_with_modifiers(head(0), gpui_kit::Modifiers::shift(), cx)
    });
    run_ended(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(text_of(window, cx, FilterField::OrderBy), "status, id");
        assert_eq!(window.find(head(2)).description(), Some("ascending 1"));
        assert_eq!(window.find(head(0)).description(), Some("ascending 2"));
    });
    ids_are(cx, window, &["1", "3", "2"]).await;
    // The text sits in the middle of its 28 px field.
    check(cx, window, |window, cx| {
        let bounds = window.find("data-order").bounds();
        let first = field(window, cx, FilterField::OrderBy)
            .read(cx)
            .range_to_bounds(&(0..1))
            .expect("the first character is laid out");
        assert_eq!(f32::from(bounds.size.height), 28.);
        let box_middle = f32::from(bounds.origin.y + bounds.size.height / 2.);
        let text_middle = f32::from(first.origin.y + first.size.height / 2.);
        assert!(
            (text_middle - box_middle).abs() <= 1.,
            "{first:?} in {bounds:?}"
        );
    });
    act(cx, window, |window, cx| window.right_click(head(0), cx));
    check(cx, window, |window, _| {
        assert!(shows(window, "menu-filter"));
        assert!(window.try_find("menu-clear-filter").is_none(), "no chips");
        assert_ne!(window.find("menu-clear-sort").disabled(), Some(true));
    });
    click(cx, window, "menu-sort-descending");
    run_ended(cx, window).await;
    ids_are(cx, window, &["3", "2", "1"]).await;
    check(cx, window, |window, cx| {
        assert_eq!(text_of(window, cx, FilterField::OrderBy), "id desc");
    });
    act(cx, window, |window, cx| window.right_click(head(0), cx));
    click(cx, window, "menu-clear-sort");
    run_ended(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(text_of(window, cx, FilterField::OrderBy), "");
    });

    // Filter… adds its condition to the WHERE as `qd-sql` writes it; there is no chip.
    write(cx, window, FilterField::Where, "id > 1").await;
    act(cx, window, |window, cx| window.right_click(head(2), cx));
    click(cx, window, "menu-filter");
    act(cx, window, |window, cx| {
        type_text(window, "PAID", cx);
        keys(window, &["enter"], cx);
    });
    run_ended(cx, window).await;
    check(cx, window, |window, cx| {
        assert_eq!(
            text_of(window, cx, FilterField::Where),
            "id > 1 and \"status\" = 'PAID' collate nocase"
        );
        assert!(window.try_find(("filter-chip", 2usize)).is_none());
        assert!(window.try_find(("column-filtered", 2usize)).is_none());
    });
    ids_are(cx, window, &["2"]).await;

    // Open in SQL Editor: a new query on the connection with the statement of the fields.
    click(cx, window, "data-open-in-editor");
    check(cx, window, |window, cx| {
        assert_eq!(tabs(window).len(), 2);
        assert!(tabs(window)[1].starts_with("Query "), "{:?}", tabs(window));
        assert_eq!(
            editor_text(window, cx),
            "select * from \"main\".\"orders\" where (id > 1 and \"status\" = 'PAID' collate \
             nocase);\n"
        );
    });
    act(cx, window, |window, cx| show_tab(window, "orders", cx));

    // Text that needs a whole statement: the problem's button puts the fields in as typed.
    write(cx, window, FilterField::OrderBy, "id limit 1").await;
    problem_starts(cx, window, "ORDER BY takes columns and directions only.").await;
    check(cx, window, |window, cx| {
        assert!(label(window, "data-problem").contains("LIMIT is not needed here"));
        assert_eq!(ids(window, cx), ["2"]);
    });
    write(cx, window, FilterField::OrderBy, "id union select 1").await;
    problem_starts(
        cx,
        window,
        "ORDER BY takes columns and directions only. UNION at character 4 starts another clause.",
    )
    .await;
    click(cx, window, "data-problem-open");
    check(cx, window, |window, cx| {
        assert_eq!(tabs(window).len(), 3);
        assert_eq!(
            editor_text(window, cx),
            "select * from \"main\".\"orders\"\nwhere id > 1 and \"status\" = 'PAID' collate \
             nocase\norder by id union select 1\n"
        );
    });
    act(cx, window, |window, cx| show_tab(window, "orders", cx));
    write(cx, window, FilterField::OrderBy, "id desc").await;
    ids_are(cx, window, &["2"]).await;

    // The history keeps the runs with text in a field, not the first one.
    let store = cx.update(|cx| cx.global::<History>().store().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    let entries = loop {
        let entries = store.search(&HistoryQuery::default()).unwrap();
        if entries.iter().any(|entry| {
            entry
                .sql
                .as_deref()
                .is_some_and(|sql| sql.ends_with("order by id desc"))
        }) || Instant::now() > deadline
        {
            break entries;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let sql: Vec<&str> = entries
        .iter()
        .map(|entry| entry.sql.as_deref().unwrap_or_default())
        .collect();
    assert!(
        sql.contains(&"select * from \"main\".\"orders\" where (status = 'new')"),
        "{sql:?}"
    );
    assert!(
        !sql.contains(&"select * from \"main\".\"orders\""),
        "blank fields are not kept: {sql:?}"
    );
    assert!(
        !sql.iter().any(|sql| sql.contains("delete")),
        "text not sent is not kept: {sql:?}"
    );

    // SQL INSERT of Data: the table is known, the rows are in memory.
    click(cx, window, "footer-export");
    settle(cx, window, "the dialog", |window, _| {
        shows(window, "export-dialog")
    })
    .await;
    click(cx, window, "format-insert");
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "export-table-hint"),
            "The statements insert into this table. Change it to load the rows somewhere else."
        );
        assert_ne!(window.find("export-confirm").disabled(), Some(true));
        assert!(shows(window, "export-one-row"));
    });
    let file = empty_dir().join("orders.sql");
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    settle(cx, window, "the dialog to close", |window, _| {
        !shows(window, "export-dialog")
    })
    .await;
    assert!(cx.did_prompt_for_new_path());
    let chosen = file.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    run_ended(cx, window).await;
    label_starting(
        cx,
        window,
        "toast",
        "Exported 1 row (1 KB) to orders.sql in ",
    )
    .await;
    let written = wait_for_file(cx, &file).await;
    let lines: Vec<&str> = written.lines().collect();
    assert!(
        lines[0].starts_with("-- main.orders from shop, written by querydo at "),
        "{written}"
    );
    assert!(
        lines[1].starts_with(
            "INSERT INTO \"main\".\"orders\" (\"id\", \"customer_id\", \"status\", \"note\") \
             VALUES"
        ),
        "{written}"
    );
    assert_eq!(lines.last(), Some(&"-- 1 row"), "{written}");
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx), ["2"], "the grid stays");
        assert!(!shows(window, "messages-notice"));
    });

    // An empty table says so.
    open_data(cx, window, "shop", "main", "archive").await;
    label_starting(cx, window, "data-empty", "This table has no rows.").await;

    // The fields come back with the app, and Load runs them.
    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        cx.set_global(workspace());
    });
    let window = open_window(cx);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| show_tab(window, "orders", cx));
    check(cx, window, |window, cx| {
        assert_eq!(
            text_of(window, cx, FilterField::Where),
            "id > 1 and \"status\" = 'PAID' collate nocase"
        );
        assert_eq!(text_of(window, cx, FilterField::OrderBy), "id desc");
        if shows(window, "table-load") {
            keys(window, &["cmd-enter"], cx);
        }
    });
    run_ended(cx, window).await;
    ids_are(cx, window, &["2"]).await;
}

fn click_in(window: &mut Window, id: ElementId, cx: &mut App) {
    window.click(id, cx);
    window.render_frame(cx);
}

fn is_focused(window: &Window, cx: &App, which: FilterField) -> bool {
    field(window, cx, which).focus_handle(cx).is_focused(window)
}

fn expanded(window: &Window, cx: &App) -> Option<FilterField> {
    main_window(window, cx)
        .read(cx)
        .active_table(cx)?
        .read(cx)
        .table()?
        .expanded
}

/// The numbers `1` to `last`, as an IN list long enough to wrap.
fn long_where(last: usize) -> String {
    let list: Vec<String> = (1..=last).map(|n| n.to_string()).collect();
    format!("id in ({}) or status = 'new'", list.join(", "))
}

/// A field longer than its box shows its start cut with `…` and the whole text in a tooltip; it
/// opens as a box of six to ten rows over the grid, from the field's top and as wide as the field,
/// and the grid stays where it was; the button, `⌥↵`, `Esc`, a press on the grid and the focus
/// leaving close it, `↵` runs and leaves it open; a paste with line breaks is one line; on one line
/// the field does not scroll up or down, and `⌘→` reaches the end of the text.
#[gpui_kit::test]
async fn sqlite_a_long_field_opens_over_the_grid(cx: &mut TestAppContext) {
    let path = sqlite_file("long.db");
    let url = format!("sqlite://{}", path.display());
    build(&url, &orders(Db::Sqlite).replace(ORDERS, "orders"));
    let saved = store(&[("shop", &url)]);
    start(cx, &saved, None);
    let window = open_window(cx);
    open_data(cx, window, "shop", "main", "orders").await;
    // A test window is not active until asked, and an inactive window's fields never lose focus.
    act(cx, window, |window, _| window.activate_window());
    cx.run_until_parked();
    let long = long_where(120);
    let (bar, head_place) = check(cx, window, |window, cx| {
        assert!(shows(window, "data-where-expand"));
        assert!(shows(window, "data-order-expand"));
        put(window, FilterField::Where, &long, cx);
        (
            window.find("data-bar").bounds(),
            window.find(head(0)).bounds(),
        )
    });

    // One line: `⌘→` goes to the end of the text, not of a wrapped row; no scroll up or down.
    check(cx, window, |window, cx| {
        keys(window, &[text_key("cmd-left")], cx);
        assert_eq!(field(window, cx, FilterField::Where).read(cx).cursor(), 0);
        keys(window, &[text_key("cmd-right")], cx);
        assert_eq!(
            field(window, cx, FilterField::Where).read(cx).cursor(),
            long.len()
        );
        window.scroll(
            "data-where",
            ScrollDelta::Pixels(point(px(0.), px(-80.))),
            cx,
        );
        window.render_frame(cx);
        let offset = field(window, cx, FilterField::Where)
            .read(cx)
            .scroll_offset();
        assert_eq!(f32::from(offset.y), 0., "{offset:?}");
        assert_eq!(
            f32::from(window.find("data-where").bounds().size.height),
            28.
        );
        assert!(!shows(window, "data-where-cut"), "the caret is in it");
    });

    // Left, it shows its start cut with `…`, and the whole text in a tooltip.
    click(cx, window, cell(0, 1));
    check(cx, window, |window, cx| {
        assert!(!is_focused(window, cx, FilterField::Where));
        window.render_frame(cx);
        assert!(shows(window, "data-where-cut"));
        assert!(!shows(window, "data-order-cut"), "ORDER BY is empty");
        window.hover("data-where-text", cx);
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    check(cx, window, |window, _| {
        assert_eq!(label(window, "data-where-whole"), long);
    });

    // The button: a box from the field's top, as wide as it, over the grid.
    click(cx, window, "data-where-expand");
    check(cx, window, |window, cx| {
        assert_eq!(expanded(window, cx), Some(FilterField::Where));
        assert!(is_focused(window, cx, FilterField::Where));
        assert!(!shows(window, "data-where-cut"));
        let field_place = window.find("data-where").bounds();
        let open = window.find("data-where-box").bounds();
        assert!(
            (open.top() - field_place.top()).abs() <= px(0.5),
            "{open:?} {field_place:?}"
        );
        assert!((open.left() - field_place.left()).abs() <= px(0.5));
        assert!((open.size.width - field_place.size.width).abs() <= px(0.5));
        let rows = field(window, cx, FilterField::Where)
            .read(cx)
            .display_map()
            .wrap_row_count();
        assert!(rows > 1, "the text wraps in the box: {rows}");
        let shown = qd_desktop::table_tab::box_rows(rows) as f32;
        assert!((6. ..=10.).contains(&shown));
        assert_eq!(f32::from(open.size.height), shown * 20. + 8.);
        assert!(open.bottom() > head_place.bottom(), "it covers the heads");
        assert_eq!(window.find("data-bar").bounds(), bar);
        assert_eq!(window.find(head(0)).bounds(), head_place, "the grid stays");
        assert!(shows(window, "data-where-collapse"));
    });

    // `Esc` closes it; the caret stays in the field. `⌥↵` opens and closes it.
    check(cx, window, |window, cx| {
        keys(window, &["escape"], cx);
        assert_eq!(expanded(window, cx), None);
        assert!(!shows(window, "data-where-box"));
        assert!(is_focused(window, cx, FilterField::Where));
        keys(window, &["alt-enter"], cx);
        assert_eq!(expanded(window, cx), Some(FilterField::Where));
        keys(window, &["alt-enter"], cx);
        assert_eq!(expanded(window, cx), None);
        keys(window, &["alt-enter"], cx);
    });

    // `↵` runs, and the box stays open; a press on the grid closes it.
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    run_ended(cx, window).await;
    ids_are(cx, window, &["1", "2", "3"]).await;
    check(cx, window, |window, cx| {
        assert_eq!(expanded(window, cx), Some(FilterField::Where));
        assert!(shows(window, "data-where-box"));
    });
    // The rows the grid shows under the box are the box's: a press there stays inside.
    click(cx, window, cell(0, 1));
    check(cx, window, |window, cx| {
        assert_eq!(expanded(window, cx), Some(FilterField::Where));
    });
    click(cx, window, "result-rows");
    check(cx, window, |window, cx| {
        assert_eq!(expanded(window, cx), None);
        assert!(
            is_focused(window, cx, FilterField::Where),
            "the footer takes no focus"
        );
    });

    // Past ten rows the box scrolls; the collapse button closes it, the caret stays.
    check(cx, window, |window, cx| {
        put(window, FilterField::Where, &long_where(600), cx);
        keys(window, &["alt-enter"], cx);
        window.render_frame(cx);
        let rows = field(window, cx, FilterField::Where)
            .read(cx)
            .display_map()
            .wrap_row_count();
        assert!(rows > 10, "{rows}");
        let open = window.find("data-where-box").bounds();
        assert_eq!(f32::from(open.size.height), 10. * 20. + 8.);
        window.click("data-where-collapse", cx);
        window.render_frame(cx);
        assert_eq!(expanded(window, cx), None);
        assert!(is_focused(window, cx, FilterField::Where));
    });

    // `Tab` to ORDER BY closes the box of WHERE; ORDER BY opens as wide as its own field.
    check(cx, window, |window, cx| {
        keys(window, &["alt-enter"], cx);
        assert_eq!(expanded(window, cx), Some(FilterField::Where));
        keys(window, &["tab"], cx);
        assert!(is_focused(window, cx, FilterField::OrderBy));
        assert_eq!(expanded(window, cx), None);
        window.click("data-order-expand", cx);
        window.render_frame(cx);
        assert_eq!(expanded(window, cx), Some(FilterField::OrderBy));
        let open = window.find("data-order-box").bounds();
        let field_place = window.find("data-order").bounds();
        assert!((open.size.width - field_place.size.width).abs() <= px(0.5));
        assert_eq!(window.find(head(0)).bounds(), head_place);
    });

    // A paste with line breaks is one line: each break is a space.
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
        "status = 'new'\nand id > 1\r\nor id = 2\r".to_owned(),
    ));
    check(cx, window, |window, cx| {
        put(window, FilterField::Where, "", cx);
        keys(window, &["cmd-v"], cx);
        assert_eq!(
            text_of(window, cx, FilterField::Where),
            "status = 'new' and id > 1 or id = 2 "
        );
    });
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    run_ended(cx, window).await;
    settle(cx, window, "rows 2 and 3", |window, cx| {
        let mut shown = ids(window, cx);
        shown.sort();
        shown == ["2", "3"]
    })
    .await;

    // Text that is not sent: the open box says why at its foot, as the line under the bar does.
    check(cx, window, |window, cx| {
        put(window, FilterField::Where, "status in (1", cx);
        keys(window, &["alt-enter", "enter"], cx);
        assert_eq!(expanded(window, cx), Some(FilterField::Where));
        let said = label(window, "data-problem");
        assert!(said.contains("is not closed"), "{said}");
        assert_eq!(label(window, "data-where-box-problem"), said);
        // Shown on one line first, the problem is in the box the button opens.
        keys(window, &["escape"], cx);
        click_in(window, cell(0, 1), cx);
        window.click("data-where-expand", cx);
        window.render_frame(cx);
        assert_eq!(expanded(window, cx), Some(FilterField::Where));
        assert_eq!(label(window, "data-where-box-problem"), said);
        let open = window.find("data-where-box").bounds();
        let foot = window.find("data-where-box-problem").bounds();
        assert!(foot.size.height > px(20.), "{foot:?}");
        assert!(
            (foot.bottom() - open.bottom()).abs() <= px(1.),
            "{foot:?} {open:?}"
        );
    });
}

/// The file of an export, once its last line is there.
async fn wait_for_file(cx: &mut TestAppContext, path: &Path) -> String {
    cx.executor().allow_parking();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && text.ends_with('\n')
            && text
                .lines()
                .last()
                .is_some_and(|line| line.starts_with("-- "))
            && text.lines().count() > 1
        {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "{} never written",
            path.display()
        );
        cx.executor().timer(Duration::from_millis(20)).await;
    }
}

fn postgres_tables() {
    build(
        &postgres_url(),
        &format!(
            "drop schema if exists {SCHEMA} cascade;
             create schema {SCHEMA};
             {}
             create table {SCHEMA}.big (
               id int generated always as identity primary key,
               twice int generated always as (id * 2) stored,
               note text);
             insert into {SCHEMA}.big (note) select 'n' || i from generate_series(1, 500) i;
             create table {SCHEMA}.log (id int);
             insert into {SCHEMA}.log values (1);
             create function {SCHEMA}.cleanup() returns int language plpgsql as $$ begin
               delete from {SCHEMA}.log; return 1; end $$;",
            orders(Db::Postgres)
        ),
    );
}

/// PostgreSQL: the fields; an error at a place in a field; a function that writes is refused, and
/// the table keeps its row; Read only while the result is open; Cancel within a second; SQL INSERT
/// of a result not read to its end, read again as Data reads.
#[gpui_kit::test]
async fn postgres_marks_errors_refuses_writes_and_exports(cx: &mut TestAppContext) {
    postgres_tables();
    let (saved, _, _) = saved_with_password("pg", &postgres_url());
    let window = open(cx, &saved);
    open_data(cx, window, "pg", SCHEMA, "orders").await;
    reads_with_the_fields(cx, window, Db::Postgres).await;

    write(
        cx,
        window,
        FilterField::Where,
        &format!("{SCHEMA}.cleanup() > 0"),
    )
    .await;
    problem_starts(
        cx,
        window,
        "Table data only reads. The server refused: cannot execute DELETE in a read-only \
         transaction",
    )
    .await;
    check(cx, window, |window, cx| {
        let mut shown = ids(window, cx);
        shown.sort();
        assert_eq!(shown, ["1", "2", "3"]);
    });
    assert_eq!(
        count(
            &postgres_url(),
            &format!("select count(*) from {SCHEMA}.log")
        ),
        1
    );

    // With a transaction open, the function is refused there too, and the transaction goes on.
    click(cx, window, "status-mode");
    click(cx, window, "mode-manual");
    act(cx, window, |window, cx| window.double_click(cell(0, 4), cx));
    act(cx, window, |window, cx| type_text(window, "edited", cx));
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    click(cx, window, "review-edits");
    settle(cx, window, "the preview", |window, _| {
        shows(window, "save-dialog")
    })
    .await;
    click(cx, window, "run-save");
    label_starting(
        cx,
        window,
        "status-transaction",
        "Transaction open · 1 statement",
    )
    .await;
    run_ended(cx, window).await;
    write(
        cx,
        window,
        FilterField::Where,
        &format!("{SCHEMA}.cleanup() > 0"),
    )
    .await;
    problem_starts(cx, window, "Table data only reads. The server refused: ").await;
    check(cx, window, |window, cx| {
        assert!(label(window, "status-transaction").starts_with("Transaction open"));
        assert_eq!(ids(window, cx).len(), 3);
    });
    click(cx, window, "status-rollback");
    label_starting(cx, window, "status-transaction", "No open transaction").await;
    assert_eq!(
        count(
            &postgres_url(),
            &format!("select count(*) from {SCHEMA}.log")
        ),
        1
    );
    assert_eq!(
        count(
            &postgres_url(),
            &format!("select count(*) from {ORDERS} where note = 'edited'")
        ),
        0
    );
    settle(cx, window, "the end of Rollback", |window, _| {
        window.find("status-mode").disabled() != Some(true)
    })
    .await;
    click(cx, window, "status-mode");
    click(cx, window, "mode-auto");

    // Rollback gives the saved value back as an edit: the next run asks about it.
    act(cx, window, |window, cx| {
        put(window, FilterField::Where, "", cx)
    });
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    settle(cx, window, "the question", |window, _| {
        shows(window, "unsaved-dialog")
    })
    .await;
    click(cx, window, "unsaved-discard");
    run_ended(cx, window).await;

    // Cancel stops it within a second; the grid shows the rows before.
    act(cx, window, |window, cx| {
        put(window, FilterField::Where, "pg_sleep(5) is null", cx)
    });
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    settle(cx, window, "the run", |window, _| {
        window.find("run").disabled() == Some(true)
    })
    .await;
    pause(cx).await;
    // Data has no result bar: the run's progress is on its strip, before Value Panel.
    check(cx, window, |window, _| {
        let progress = window.find("run-progress");
        assert!(
            progress
                .label()
                .unwrap_or_default()
                .starts_with("Running · "),
            "{:?}",
            progress.label()
        );
        let strip = window.find("table-strip").bounds();
        assert!(strip.contains(&progress.bounds().center()));
        assert!(progress.bounds().right() < window.find("value-panel-button").bounds().left());
    });
    let pressed = Instant::now();
    act(cx, window, |window, cx| keys(window, &["cmd-."], cx));
    run_ended(cx, window).await;
    let took = pressed.elapsed();
    assert!(took < Duration::from_secs(1), "{took:?}");
    problem_starts(cx, window, "Cancelled before any row came.").await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx).len(), 3);
        assert!(!shows(window, "run-progress"));
    });

    // A result read in part holds a read-only transaction: the status bar says so.
    open_data(cx, window, "pg", SCHEMA, "big").await;
    label_starting(cx, window, "result-rows", "200 rows").await;
    label_starting(
        cx,
        window,
        "cursor-position",
        &format!("Read only · {SCHEMA}.big"),
    )
    .await;

    // SQL INSERT: the generated column is left out, the identity keeps its numbers; the rows
    // left are read again, every one of them.
    click(cx, window, "footer-export");
    settle(cx, window, "the dialog", |window, _| {
        shows(window, "export-dialog")
    })
    .await;
    click(cx, window, "format-insert");
    label_starting(
        cx,
        window,
        "export-columns",
        "twice is a generated column, so the file leaves it out. id keeps its values: the \
         INSERT says OVERRIDING SYSTEM VALUE",
    )
    .await;
    click(cx, window, "export-one-row");
    let file = empty_dir().join("big.sql");
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    settle(cx, window, "the dialog to close", |window, _| {
        !shows(window, "export-dialog")
    })
    .await;
    let chosen = file.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    run_ended(cx, window).await;
    let written = wait_for_file(cx, &file).await;
    let lines: Vec<&str> = written.lines().collect();
    assert_eq!(
        lines[1],
        format!(
            "INSERT INTO \"{SCHEMA}\".\"big\" (\"id\", \"note\") OVERRIDING SYSTEM VALUE \
             VALUES (1, 'n1');"
        ),
        "{}",
        &written[..400.min(written.len())]
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("INSERT INTO"))
            .count(),
        500
    );
    assert!(
        lines[lines.len() - 2].starts_with("SELECT setval(pg_get_serial_sequence("),
        "{}",
        lines[lines.len() - 2]
    );
    assert_eq!(lines.last(), Some(&"-- 500 rows"));
    label_starting(cx, window, "result-rows", "200 rows").await;
    check(cx, window, |window, _| {
        assert!(!shows(window, "messages-notice"), "a toast, not Messages")
    });

    // A result of no one table: the Table field is empty and Export… waits for a name.
    act(cx, window, |window, cx| {
        keys(window, &["cmd-t"], cx);
        type_text(window, "select 1 as a", cx);
        keys(window, &["cmd-enter"], cx);
    });
    run_ended(cx, window).await;
    click(cx, window, "footer-export");
    settle(cx, window, "the dialog", |window, _| {
        shows(window, "export-dialog")
    })
    .await;
    click(cx, window, "format-insert");
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "export-table-problem"),
            "Name the table the statements insert into."
        );
        assert_eq!(window.find("export-confirm").disabled(), Some(true));
        assert!(
            label(window, "export-columns").starts_with("This result does not come from one table")
        );
    });
    click(cx, window, "export-table");
    act(cx, window, |window, cx| type_text(window, "copy_of", cx));
    check(cx, window, |window, _| {
        assert_ne!(window.find("export-confirm").disabled(), Some(true));
    });
    act(cx, window, |window, cx| keys(window, &["escape"], cx));
}

fn count(url: &str, sql: &str) -> i64 {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let engine = qd_engine::Engine::with_default_drivers(qd_engine::Settings::default());
        let (config, password) = qd_core::ConnectionConfig::from_url(url).unwrap();
        let session = engine
            .open(
                &config,
                &qd_engine::Secrets::database(password),
                engine.session_options(),
            )
            .await
            .unwrap();
        let mut run = session.run(sql).await.unwrap();
        run.load_all();
        run.finished().await;
        let value = run.buffer().rows(0..1).get(0).expect("a row")[0].clone();
        let _ = session.close().await;
        match value {
            qd_core::Value::Int(n) => n,
            qd_core::Value::UInt(n) => n as i64,
            other => panic!("{other:?}"),
        }
    })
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

fn sqlserver_url() -> String {
    std::env::var("QD_TEST_SQLSERVER_URL")
        .unwrap_or_else(|_| "sqlserver://qd:qd_test@127.0.0.1:51433/qd_test".to_owned())
}

/// The database of the tests on MySQL or MariaDB, and a function that writes to another table:
/// MySQL lets no function change the table its statement reads.
fn mysql_family_tables(root_url: &str) {
    build(
        root_url,
        &format!(
            "drop database if exists {SCHEMA};
             create database {SCHEMA};
             grant all on {SCHEMA}.* to 'qd'@'%';
             {}
             create table {SCHEMA}.log (id int);
             insert into {SCHEMA}.log values (1);
             DELIMITER //
             create function {SCHEMA}.cleanup() returns int deterministic modifies sql data
               begin delete from {SCHEMA}.log; return 1; end//
             DELIMITER ;",
            orders(Db::MySql)
        ),
    );
}

async fn mysql_family(cx: &mut TestAppContext, name: &str, url: &str) {
    let (saved, _, _) = saved_with_password(name, url);
    let window = open(cx, &saved);
    open_data(cx, window, name, SCHEMA, "orders").await;
    reads_with_the_fields(cx, window, Db::MySql).await;
    write(
        cx,
        window,
        FilterField::Where,
        &format!("{SCHEMA}.cleanup() > 0"),
    )
    .await;
    problem_starts(cx, window, "Table data only reads. The server refused: ").await;
    check(cx, window, |window, cx| {
        assert_eq!(ids(window, cx).len(), 3)
    });
    assert_eq!(count(url, &format!("select count(*) from {SCHEMA}.log")), 1);
}

#[gpui_kit::test]
async fn mysql_reads_with_the_fields_and_refuses_writes(cx: &mut TestAppContext) {
    mysql_family_tables(&mysql_root_url());
    mysql_family(cx, "my", &mysql_url()).await;
}

#[gpui_kit::test]
async fn mariadb_reads_with_the_fields_and_refuses_writes(cx: &mut TestAppContext) {
    mysql_family_tables(&mariadb_root_url());
    mysql_family(cx, "maria", &mariadb_url()).await;
}

/// SQL Server: the fields, and SQL INSERT turns `IDENTITY_INSERT` on around the statements, with
/// `GO` after each batch.
#[gpui_kit::test]
async fn sqlserver_reads_with_the_fields_and_exports_go(cx: &mut TestAppContext) {
    let url = sqlserver_url();
    build(
        &url,
        &format!(
            "if object_id(N'{ORDERS}') is not null drop table {ORDERS};
             if object_id(N'{SCHEMA}.counted') is not null drop table {SCHEMA}.counted;
             if schema_id(N'{SCHEMA}') is not null drop schema {SCHEMA};
             create schema {SCHEMA};
             {}
             create table {SCHEMA}.counted (id int identity primary key, note nvarchar(10));
             insert into {SCHEMA}.counted (note) values (N'a'), (N'b');",
            orders(Db::SqlServer)
        ),
    );
    let (saved, _, _) = saved_with_password("ms", &url);
    let window = open(cx, &saved);
    open_data(cx, window, "ms", SCHEMA, "orders").await;
    reads_with_the_fields(cx, window, Db::SqlServer).await;

    open_data(cx, window, "ms", SCHEMA, "counted").await;
    label_starting(cx, window, "result-rows", "2 rows").await;
    click(cx, window, "footer-export");
    settle(cx, window, "the dialog", |window, _| {
        shows(window, "export-dialog")
    })
    .await;
    click(cx, window, "format-insert");
    label_starting(
        cx,
        window,
        "export-columns",
        "id keeps its values: the file turns IDENTITY_INSERT on around the statements.",
    )
    .await;
    let file = empty_dir().join("counted.sql");
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    settle(cx, window, "the dialog to close", |window, _| {
        !shows(window, "export-dialog")
    })
    .await;
    let chosen = file.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    run_ended(cx, window).await;
    let written = wait_for_file(cx, &file).await;
    let lines: Vec<&str> = written.lines().collect();
    assert_eq!(
        lines[1..3],
        [
            format!("SET IDENTITY_INSERT [{SCHEMA}].[counted] ON;").as_str(),
            "GO"
        ],
        "{written}"
    );
    assert!(written.contains("\nGO\n"), "{written}");
    assert_eq!(lines.last(), Some(&"-- 2 rows"), "{written}");
}
