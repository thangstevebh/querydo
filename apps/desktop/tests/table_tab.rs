//! The table tab: Data and Properties of a table on the five databases of `docker/compose.yml`, the
//! tab kept with the workspace, what an account may not see, a part that fails on its own, and the
//! value panel in Data.

use std::time::{Duration, Instant};

use gpui_kit::component::table::TableDelegate as _;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ElementId, Entity, ScrollDelta, TestAppContext, Window,
    point, px,
};
use qd_core::ConnectionConfig;
use qd_desktop::history::History;
use qd_desktop::properties::Properties;
use qd_desktop::tree::{Line, Row};
use qd_desktop::workspace::Workspaces;
use qd_store::{AddOptions, HistoryQuery, MySqlProduct, Prompt};
use secrecy::SecretString;

#[allow(dead_code)]
mod common;

use common::*;

const PART_IDS: [&str; 7] = [
    "part-columns",
    "part-constraints",
    "part-foreign-keys",
    "part-references",
    "part-indexes",
    "part-triggers",
    "part-ddl",
];

/// The list of parts as it reads: each part's name and count.
fn nav(window: &Window) -> Vec<String> {
    PART_IDS
        .iter()
        .filter_map(|id| window.try_find(*id))
        .map(|found| found.label().unwrap_or_default().to_owned())
        .collect()
}

fn properties(window: &Window, cx: &App) -> Entity<Properties> {
    main_window(window, cx)
        .read(cx)
        .active_table(cx)
        .expect("a table tab in front")
        .read(cx)
        .properties()
        .expect("the tab's Properties")
        .clone()
}

/// Waits for every read of the Properties in front to end.
async fn read(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "Properties to be read", |window, cx| {
        let properties = properties(window, cx);
        let properties = properties.read(cx);
        properties.started() && !properties.is_reading()
    })
    .await;
}

/// The names of the columns of the part shown, and its rows as the grid shows them.
fn grid(window: &Window, cx: &App) -> (Vec<String>, Vec<Vec<String>>) {
    let table = properties(window, cx)
        .read(cx)
        .shown_table()
        .expect("a grid");
    let table = table.read(cx);
    let delegate = table.delegate();
    let buffer = delegate.buffer().expect("rows");
    let names: Vec<String> = buffer
        .columns()
        .iter()
        .map(|column| column.name.clone())
        .collect();
    let rows = (0..buffer.len())
        .map(|row| {
            (0..names.len())
                .map(|col| delegate.cell_text(row, col + 1, cx))
                .collect()
        })
        .collect();
    (names, rows)
}

/// The first cell of each row of the part shown.
fn names(window: &Window, cx: &App) -> Vec<String> {
    grid(window, cx)
        .1
        .into_iter()
        .map(|row| row[0].clone())
        .collect()
}

/// The row picked in the part shown.
fn picked(window: &Window, cx: &App) -> Option<usize> {
    let table = properties(window, cx).read(cx).shown_table()?;
    let table = table.read(cx);
    table
        .selected_row()
        .or_else(|| table.selected_cell().map(|(row, _)| row))
}

fn tree_rows(window: &Window, cx: &App) -> Vec<Row> {
    main_window(window, cx)
        .read(cx)
        .sidebar()
        .read(cx)
        .rows()
        .to_vec()
}

fn named(row: &Row, name: &str) -> bool {
    matches!(&row.line, Line::Node { name: shown, .. } if &**shown == name)
}

/// The place of the row at `path`: each name is looked for under the row of the name before it.
fn find(window: &Window, cx: &App, path: &[&str]) -> Option<usize> {
    let rows = tree_rows(window, cx);
    let mut range = 0..rows.len();
    let mut found = None;
    for name in path {
        let ix = range.clone().find(|&ix| named(&rows[ix], name))?;
        let end = (ix + 1..rows.len())
            .find(|&below| rows[below].depth <= rows[ix].depth)
            .unwrap_or(rows.len());
        range = ix + 1..end;
        found = Some(ix);
    }
    found
}

fn place(window: &Window, cx: &App, path: &[&str]) -> usize {
    find(window, cx, path).unwrap_or_else(|| panic!("no row {path:?}"))
}

fn is_open(window: &Window, cx: &App, path: &[&str]) -> bool {
    find(window, cx, path).is_some_and(|ix| {
        matches!(
            tree_rows(window, cx)[ix].line,
            Line::Node {
                open: Some(true),
                ..
            }
        )
    })
}

/// The element of the row at `ix`, scrolled whole into the sidebar first.
fn reveal(window: &mut Window, ix: usize, cx: &mut App) -> ElementId {
    let rows = tree_rows(window, cx);
    let id: ElementId = if rows[ix].depth == 0 {
        row(rows[..ix]
            .iter()
            .filter(|row| row.depth == 0 && row.is_node())
            .count())
    } else {
        ("tree-row", ix).into()
    };
    for _ in 0..200 {
        let list = window.find("connections").bounds();
        let shown = window.try_find(id.clone()).map(|found| found.bounds());
        let above =
            || (0..rows.len()).find(|&other| window.try_find(("tree-row", other)).is_some());
        let step = match shown {
            Some(shown) if shown.top() < list.top() => 60.,
            Some(shown) if shown.bottom() > list.bottom() => -60.,
            Some(_) => return id,
            None if above().is_some_and(|first| first > ix) => 60.,
            None => -60.,
        };
        window.scroll(
            "connections",
            ScrollDelta::Pixels(point(px(0.), px(step))),
            cx,
        );
        window.render_frame(cx);
    }
    panic!("row {ix} never shows whole");
}

fn row_at(window: &mut Window, path: &[&str], cx: &mut App) -> ElementId {
    let ix = place(window, cx, path);
    reveal(window, ix, cx)
}

/// Opens the node at `path`.
fn open_node(window: &mut Window, path: &[&str], cx: &mut App) {
    let ix = place(window, cx, path);
    reveal(window, ix, cx);
    window.click(("tree-toggle", ix), cx);
    window.render_frame(cx);
}

async fn tree_shows(cx: &mut TestAppContext, window: AnyWindowHandle, path: &[&str]) {
    settle(cx, window, &format!("{path:?}"), |window, cx| {
        find(window, cx, path).is_some()
    })
    .await;
}

/// The menu of the table at `path`, then its item `menu`.
fn table_menu(window: &mut Window, path: &[&str], menu: &'static str, cx: &mut App) {
    let table = row_at(window, path, cx);
    window.right_click(table, cx);
    window.render_frame(cx);
    window.click(menu, cx);
    window.render_frame(cx);
}

/// The connection `connection` of the sidebar, open down to the tables of `namespace`.
async fn open_tables(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    connection: &str,
    namespace: &str,
) {
    tree_shows(cx, window, &[connection]).await;
    act(cx, window, |window, cx| {
        open_node(window, &[connection], cx)
    });
    tree_shows(cx, window, &[connection, namespace]).await;
    let open = cx
        .update_window(window, |_, window, cx| {
            is_open(window, cx, &[connection, namespace])
        })
        .unwrap();
    if !open {
        act(cx, window, |window, cx| {
            open_node(window, &[connection, namespace], cx)
        });
    }
    // The branch is there before its tables, over the row that says they load.
    settle(cx, window, "the tables", |window, cx| {
        find(window, cx, &[connection, namespace, "Tables"]).is_some_and(|ix| {
            let below = tree_rows(window, cx).into_iter().nth(ix + 1);
            below.is_some_and(|row| !matches!(row.line, Line::Wait(_)))
        })
    })
    .await;
}

/// Shop: two customers, three orders, a check, a partial index, a trigger and a view.
const SHOP: &str = "create table customers (id integer primary key, email text not null unique);
     create table orders (
       id integer primary key,
       customer_id integer not null references customers (id) on delete restrict,
       status text not null check (status in ('new', 'paid')),
       note text);
     create index orders_note on orders (note) where note is not null;
     create trigger orders_touch after update on orders begin select 1; end;
     create view open_orders as select id, status from orders where status = 'new';
     insert into customers (email) values ('a@example.com'), ('b@example.com');
     insert into orders (customer_id, status) values (1, 'new'), (1, 'paid'), (2, 'new');";

fn shop() -> (String, Saved) {
    let path = sqlite_file("shop.db");
    let url = format!("sqlite://{}", path.display());
    build(&url, SHOP);
    let saved = store(&[("shop", &url)]);
    (url, saved)
}

/// SQLite: double-click opens Data, which runs once and is not kept in the history; Properties
/// shows the seven parts; a header click does not sort a part; View DDL, Copy to New Tab; a view
/// shows Columns and DDL.
#[gpui_kit::test]
async fn sqlite_opens_data_and_properties(cx: &mut TestAppContext) {
    let (url, saved) = shop();
    start(cx, &saved, None);
    let history = empty_dir().join("history.sqlite");
    cx.update(|cx| cx.set_global(History::open(Some(history))));
    let window = open_window(cx);
    open_tables(cx, window, "shop", "main").await;

    act(cx, window, |window, cx| {
        let orders = row_at(window, &["shop", "main", "orders"], cx);
        window.double_click(orders, cx);
    });
    label_starting(cx, window, "result-rows", "3 rows").await;
    act(cx, window, |window, _| {
        assert_eq!(groups(window), ["shop", "No Connection"]);
        assert_eq!(tabs(window), ["orders"]);
        assert_eq!(window.find("page-data").selected(), Some(true));
        assert_ne!(window.find("run").disabled(), Some(true));
        assert_eq!(window.find("run-script").disabled(), Some(true));
        assert!(!shows(window, "connection-picker"));
    });

    // A double-click on a table that has a tab goes to it without running again; `⌘↵` runs.
    build(
        &url,
        "insert into orders (customer_id, status) values (2, 'paid');",
    );
    act(cx, window, |window, cx| {
        let orders = row_at(window, &["shop", "main", "orders"], cx);
        window.double_click(orders, cx);
    });
    pause(cx).await;
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["orders"]);
        assert!(label(window, "result-rows").starts_with("3 rows"));
    });
    act(cx, window, |window, cx| keys(window, &["cmd-enter"], cx));
    label_starting(cx, window, "result-rows", "4 rows").await;

    // Properties: the header, then the seven parts, Columns first.
    act(cx, window, |window, cx| window.click("page-properties", cx));
    read(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(window.find("page-properties").selected(), Some(true));
        assert_eq!(label(window, "properties-title"), "main.orders");
        assert!(label(window, "properties-facts").starts_with("No row estimate"));
        assert!(label(window, "properties-read-at").starts_with("Read at "));
        assert_eq!(
            nav(window),
            [
                "Columns 4",
                "Constraints 2",
                "Foreign Keys 1",
                "References 0",
                "Indexes 1",
                "Triggers 1",
                "DDL",
            ]
        );
        assert_eq!(window.find("part-columns").selected(), Some(true));
        assert_eq!(window.find("run").disabled(), Some(true));
        let (columns, rows) = grid(window, cx);
        assert_eq!(
            columns,
            [
                "Name",
                "Key",
                "Type",
                "Length",
                "Precision",
                "Scale",
                "Not Null",
                "Auto",
                "Generated",
                "Default",
                "Collation",
                "Comment",
            ]
        );
        assert_eq!(
            rows.iter().map(|row| row[0].as_str()).collect::<Vec<_>>(),
            ["id", "customer_id", "status", "note"]
        );
        // A header click does not sort a part.
        window.click(("column-head", 0usize), cx);
        window.render_frame(cx);
        window.click(("column-head", 0usize), cx);
        window.render_frame(cx);
        assert_eq!(names(window, cx), ["id", "customer_id", "status", "note"]);
    });

    act(cx, window, |window, cx| window.click("part-references", cx));
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "part-empty"),
            "No other table points at orders."
        );
    });
    act(cx, window, |window, cx| window.click("part-triggers", cx));
    act(cx, window, |window, cx| {
        assert_eq!(names(window, cx), ["orders_touch"]);
        window.click(cell(0, 1), cx);
        window.render_frame(cx);
        assert!(
            label(window, "trigger-definition")
                .starts_with("CREATE TRIGGER orders_touch after update"),
            "{}",
            label(window, "trigger-definition")
        );
    });

    // The DDL reads the first time it shows, read-only.
    act(cx, window, |window, cx| window.click("part-ddl", cx));
    read(cx, window).await;
    let ddl = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let text = editor_text(window, cx);
            assert!(text.starts_with("CREATE TABLE orders ("), "{text}");
            assert!(text.contains("CREATE INDEX orders_note"), "{text}");
            type_text(window, "x", cx);
            assert_eq!(editor_text(window, cx), text);
            text
        })
        .unwrap();
    act(cx, window, |window, cx| window.click("ddl-copy", cx));
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window).len(), 2);
        assert_eq!(tabs(window)[0], "orders");
        assert_eq!(editor_text(window, cx), ddl);
        assert_ne!(window.find("run").disabled(), Some(true));
    });

    // A view: Columns and DDL, the parts with nothing in them left out.
    act(cx, window, |window, cx| {
        open_node(window, &["shop", "main", "Views"], cx)
    });
    tree_shows(cx, window, &["shop", "main", "open_orders"]).await;
    act(cx, window, |window, cx| {
        table_menu(
            window,
            &["shop", "main", "open_orders"],
            "menu-open-properties",
            cx,
        )
    });
    read(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(tabs(window)[2], "open_orders");
        assert_eq!(nav(window), ["Columns 2", "DDL"]);
    });

    // Data ran twice and Properties read; the history has none of it.
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, "select 1", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "1 row").await;
    pause(cx).await;
    let store = cx.update(|cx| cx.global::<History>().store().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    let entries = loop {
        let entries = store.search(&HistoryQuery::default()).unwrap();
        if !entries.is_empty() || Instant::now() > deadline {
            break entries;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.sql.as_deref().unwrap_or_default())
            .collect::<Vec<_>>(),
        ["select 1"]
    );
}

fn panel_text(window: &Window, cx: &App) -> Option<(Option<usize>, String)> {
    let panel = main_window(window, cx).read(cx).value_panel().read(cx);
    panel
        .is_ready()
        .then(|| (panel.row(), panel.text(cx)))
        .filter(|_| !panel.is_empty())
}

async fn panel_shows(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    row: Option<usize>,
    text: &str,
) {
    settle(cx, window, text, |window, cx| {
        panel_text(window, cx) == Some((row, text.to_owned()))
    })
    .await;
}

/// Data has no result bar: its strip has Value Panel, lit while the panel is open, and Properties
/// does not. A row picked on its number shows as JSON; a cell, its value. Results hidden in a SQL
/// tab stay shown in Data, and the panel goes on following there.
#[gpui_kit::test]
async fn data_has_the_value_panel_and_shows_a_row_as_json(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    start(cx, &saved, None);
    let window = open_window(cx);
    open_tables(cx, window, "shop", "main").await;
    act(cx, window, |window, cx| {
        let orders = row_at(window, &["shop", "main", "orders"], cx);
        window.double_click(orders, cx);
    });
    label_starting(cx, window, "result-rows", "3 rows").await;
    act(cx, window, |window, _| {
        for gone in [
            "result-bar",
            "hide-results",
            "maximize-results",
            "run-progress",
        ] {
            assert!(!shows(window, gone), "{gone}");
        }
        assert_eq!(label(window, "value-panel-button"), "Value Panel");
        assert_eq!(window.find("value-panel-button").checked(), Some(false));
        let strip = window.find("table-strip").bounds();
        let button = window.find("value-panel-button").bounds();
        assert!(strip.contains(&button.center()), "on the strip");
        assert!(strip.right() - button.right() <= px(8.), "at its end");
        assert!(!shows(window, "value-panel"));
    });

    act(cx, window, |window, cx| window.click("page-properties", cx));
    read(cx, window).await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "value-panel-button"));
        assert!(shows(window, "read-again"));
    });
    act(cx, window, |window, cx| window.click("page-data", cx));

    act(cx, window, |window, cx| {
        window.click("value-panel-button", cx)
    });
    act(cx, window, |window, _| {
        assert!(shows(window, "value-panel"));
        assert_eq!(
            window.find("value-panel-button").checked(),
            Some(true),
            "lit"
        );
    });
    act(cx, window, |window, cx| window.click(cell(1, 0), cx));
    panel_shows(
        cx,
        window,
        Some(1),
        "{\n  \"id\": 2,\n  \"customer_id\": 1,\n  \"status\": \"paid\",\n  \"note\": null\n}",
    )
    .await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "value-head"), "Row 2 4 columns · 52 B");
        assert_eq!(window.find("value-view-json").selected(), Some(true));
        assert_eq!(window.find("value-view-text").disabled(), Some(true));
        assert_eq!(window.find("value-view-hex").disabled(), Some(true));
        assert!(!shows(window, "value-edit-hint"));
    });

    act(cx, window, |window, cx| keys(window, &["cmd-t"], cx));
    act(cx, window, |window, cx| keys(window, &["cmd-j"], cx));
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["orders", "Query 2"]);
        assert!(!shows(window, "result-grid"), "hidden in the SQL tab");
    });
    act(cx, window, |window, cx| window.click(tab(0), cx));
    act(cx, window, |window, cx| window.click(cell(0, 3), cx));
    panel_shows(cx, window, None, "new").await;
    act(cx, window, |window, cx| window.click(cell(2, 0), cx));
    panel_shows(
        cx,
        window,
        Some(2),
        "{\n  \"id\": 3,\n  \"customer_id\": 2,\n  \"status\": \"new\",\n  \"note\": null\n}",
    )
    .await;

    act(cx, window, |window, cx| {
        window.click("value-panel-button", cx)
    });
    act(cx, window, |window, _| {
        assert!(!shows(window, "value-panel"));
        assert_eq!(window.find("value-panel-button").checked(), Some(false));
    });
}

/// The tab comes back with the app and waits for Load; once the connection is open, the next table
/// tab loads as it comes to the front. A deleted connection leaves its tabs with what they read,
/// and the app does not keep them.
#[gpui_kit::test]
async fn a_table_tab_comes_back_and_waits_for_load(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let root = empty_dir();
    let workspace = || Workspaces::open(Some(root.join("workspace")));
    start(cx, &saved, Some(workspace()));
    let window = open_window(cx);
    open_tables(cx, window, "shop", "main").await;
    act(cx, window, |window, cx| {
        table_menu(
            window,
            &["shop", "main", "orders"],
            "menu-open-properties",
            cx,
        )
    });
    read(cx, window).await;
    act(cx, window, |window, cx| {
        let customers = row_at(window, &["shop", "main", "customers"], cx);
        window.double_click(customers, cx);
    });
    label_starting(cx, window, "result-rows", "2 rows").await;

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
    act(cx, window, |window, _| {
        assert_eq!(open_group(window), "shop");
        assert_eq!(tabs(window), ["orders", "customers"]);
        assert_eq!(window.find("page-data").selected(), Some(true));
        assert_eq!(
            label(window, "table-load"),
            "main.customers is not loaded.\nLoad connects to shop and reads it."
        );
        assert!(!shows(window, "result-rows"));
    });
    act(cx, window, |window, cx| keys(window, &["cmd-enter"], cx));
    label_starting(cx, window, "result-rows", "2 rows").await;

    // The connection is open now: orders reads as it comes to the front, at the page it was on.
    act(cx, window, |window, cx| show_tab(window, "orders", cx));
    read(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(window.find("page-properties").selected(), Some(true));
        assert_eq!(nav(window)[0], "Columns 4");
    });

    // Properties in front: `⌘↵` reads it, then Data of the other tab runs as it comes to the
    // front.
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
    act(cx, window, |window, cx| {
        assert_eq!(window.find("page-properties").selected(), Some(true));
        assert!(label(window, "table-load").starts_with("main.orders is not loaded."));
        keys(window, &["cmd-enter"], cx);
    });
    read(cx, window).await;
    act(cx, window, |window, cx| show_tab(window, "customers", cx));
    label_starting(cx, window, "result-rows", "2 rows").await;
    act(cx, window, |window, cx| show_tab(window, "orders", cx));

    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-delete", cx);
    });
    act(cx, window, |window, cx| window.click("confirm-delete", cx));
    label_starting(cx, window, "properties-stale", "shop was deleted.").await;
    act(cx, window, |window, cx| {
        assert_eq!(nav(window)[0], "Columns 4");
        assert_eq!(names(window, cx), ["id", "customer_id", "status", "note"]);
        assert_eq!(window.find("read-again").disabled(), Some(true));
        assert_eq!(window.find("run").disabled(), Some(true));
    });

    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        cx.set_global(workspace());
    });
    let window = open_window(cx);
    act(cx, window, |window, _| {
        assert!(!tabs(window).iter().any(|tab| tab == "orders"));
        assert!(!tabs(window).iter().any(|tab| tab == "customers"));
    });
}

/// A statement that changes the table, run in another tab, reads Properties again.
#[gpui_kit::test]
async fn a_schema_change_reads_properties_again(cx: &mut TestAppContext) {
    let (_, saved) = shop();
    let window = open(cx, &saved);
    open_tables(cx, window, "shop", "main").await;
    act(cx, window, |window, cx| {
        table_menu(
            window,
            &["shop", "main", "orders"],
            "menu-open-properties",
            cx,
        )
    });
    read(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(nav(window)[0], "Columns 4");
        window.double_click(row(0), cx);
    });
    act(cx, window, |window, cx| {
        type_text(window, "alter table orders add column extra text", cx);
        keys(window, &["cmd-enter"], cx);
    });
    run_ended(cx, window).await;
    act(cx, window, |window, cx| show_tab(window, "orders", cx));
    settle(cx, window, "Columns 5", |window, _| {
        nav(window).first().map(String::as_str) == Some("Columns 5")
    })
    .await;
    read(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(
            names(window, cx),
            ["id", "customer_id", "status", "note", "extra"]
        );
    });
}

/// After Disconnect, Properties follows the schema cache the connection has now, so a Refresh of
/// the tree reads it again.
#[gpui_kit::test]
async fn properties_follow_the_cache_after_a_disconnect(cx: &mut TestAppContext) {
    let (url, saved) = shop();
    let window = open(cx, &saved);
    open_tables(cx, window, "shop", "main").await;
    act(cx, window, |window, cx| {
        table_menu(
            window,
            &["shop", "main", "orders"],
            "menu-open-properties",
            cx,
        )
    });
    read(cx, window).await;
    act(cx, window, |window, cx| window.right_click(row(0), cx));
    act(cx, window, |window, cx| window.click("menu-disconnect", cx));
    settle(cx, window, "not connected", |window, _| {
        label(window, ("connection-mark", 0usize)) == "Not connected"
    })
    .await;
    build(&url, "alter table orders add column extra text");
    act(cx, window, |window, cx| {
        window.click(("tree-toggle", 0usize), cx)
    });
    settle(cx, window, "connected", |window, _| {
        label(window, ("connection-mark", 0usize)) == "Connected · schema tree"
    })
    .await;
    act(cx, window, |window, cx| window.right_click(row(0), cx));
    act(cx, window, |window, cx| window.click("menu-refresh", cx));
    settle(cx, window, "Columns 5", |window, _| {
        nav(window).first().map(String::as_str) == Some("Columns 5")
    })
    .await;
    read(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(
            names(window, cx),
            ["id", "customer_id", "status", "note", "extra"]
        );
    });
}

/// Made for these tests and nothing else.
const TABLES: &str = "qd_desktop_table_tab";

fn postgres_shop() {
    build(
        &postgres_url(),
        &format!(
            "drop schema if exists {TABLES} cascade;
             create schema {TABLES};
             create table {TABLES}.customers (id integer primary key, email text not null unique);
             create table {TABLES}.orders (
               id integer primary key,
               customer_id integer not null references {TABLES}.customers (id) on delete restrict,
               status text not null check (status in ('new', 'paid')),
               note text);
             comment on table {TABLES}.orders is 'one per checkout';
             create table {TABLES}.order_items (
               order_id integer references {TABLES}.orders (id) on delete cascade,
               line integer);
             create index orders_note_idx on {TABLES}.orders (note) where note is not null;
             create function {TABLES}.touch() returns trigger language plpgsql
               as $$ begin return new; end $$;
             create trigger orders_touch before update on {TABLES}.orders
               for each row execute function {TABLES}.touch();
             insert into {TABLES}.customers values (1, 'a@example.com'), (2, 'b@example.com');
             insert into {TABLES}.orders values (1, 1, 'new', null), (2, 1, 'paid', 'x'),
               (3, 2, 'new', null);
             analyze {TABLES}.orders;"
        ),
    );
}

/// A double-click on a column, a key, an index or a trigger in the tree opens its part with its
/// row picked; `⌘↓` on a foreign key and a double-click on a reference open the other table.
#[gpui_kit::test]
async fn postgres_opens_a_part_from_the_tree_and_follows_keys(cx: &mut TestAppContext) {
    postgres_shop();
    let (saved, _, _) = saved_with_password("pg", &postgres_url());
    let window = open(cx, &saved);
    open_tables(cx, window, "pg", TABLES).await;
    tree_shows(cx, window, &["pg", TABLES, "orders"]).await;
    act(cx, window, |window, cx| {
        open_node(window, &["pg", TABLES, "orders"], cx)
    });
    tree_shows(cx, window, &["pg", TABLES, "orders", "Triggers"]).await;
    act(cx, window, |window, cx| {
        for part in ["Triggers", "Indexes", "Foreign Keys", "Columns"] {
            open_node(window, &["pg", TABLES, "orders", part], cx);
        }
    });
    tree_shows(
        cx,
        window,
        &["pg", TABLES, "orders", "Triggers", "orders_touch"],
    )
    .await;

    act(cx, window, |window, cx| {
        let status = row_at(window, &["pg", TABLES, "orders", "Columns", "status"], cx);
        window.double_click(status, cx);
    });
    read(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window).last().map(String::as_str), Some("orders"));
        assert_eq!(window.find("part-columns").selected(), Some(true));
        assert_eq!(picked(window, cx), Some(2));
        assert_eq!(
            label(window, "properties-title"),
            format!("{TABLES}.orders")
        );
        let facts = label(window, "properties-facts");
        assert!(facts.starts_with("About 3 rows · "), "{facts}");
        assert!(facts.contains(" in all: "), "{facts}");
        assert_eq!(label(window, "properties-comment"), "one per checkout");
        assert_eq!(
            nav(window),
            [
                "Columns 4",
                "Constraints 2",
                "Foreign Keys 1",
                "References 1",
                "Indexes 2",
                "Triggers 1",
                "DDL",
            ]
        );
    });

    act(cx, window, |window, cx| {
        let index = row_at(
            window,
            &["pg", TABLES, "orders", "Indexes", "orders_note_idx"],
            cx,
        );
        window.double_click(index, cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window).len(), 1, "the same tab");
        assert_eq!(window.find("part-indexes").selected(), Some(true));
        let row = picked(window, cx).expect("a row picked");
        assert_eq!(names(window, cx)[row], "orders_note_idx");
    });

    act(cx, window, |window, cx| {
        let trigger = row_at(
            window,
            &["pg", TABLES, "orders", "Triggers", "orders_touch"],
            cx,
        );
        window.double_click(trigger, cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(window.find("part-triggers").selected(), Some(true));
        assert_eq!(picked(window, cx), Some(0));
        let definition = label(window, "trigger-definition");
        assert!(
            definition.starts_with("CREATE TRIGGER orders_touch BEFORE UPDATE"),
            "{definition}"
        );
    });

    // `⌘↓` on the picked key: the table it points to, at Properties.
    act(cx, window, |window, cx| {
        let key = row_at(
            window,
            &[
                "pg",
                TABLES,
                "orders",
                "Foreign Keys",
                "orders_customer_id_fkey",
            ],
            cx,
        );
        window.double_click(key, cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(window.find("part-foreign-keys").selected(), Some(true));
        assert_eq!(picked(window, cx), Some(0));
        let (columns, rows) = grid(window, cx);
        let at = columns.iter().position(|c| c == "References").unwrap();
        assert_eq!(rows[0][at], format!("{TABLES}.customers"));
        window.click(cell(0, at + 1), cx);
    });
    act(cx, window, |window, cx| {
        assert!(window.try_find(("follow-key", 0usize)).is_some());
        keys(window, &["cmd-down"], cx);
    });
    read(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(tabs(window).last().map(String::as_str), Some("customers"));
        assert_eq!(window.find("page-properties").selected(), Some(true));
        assert_eq!(
            label(window, "properties-title"),
            format!("{TABLES}.customers")
        );
        assert_eq!(nav(window)[3], "References 1");
    });

    // A double-click on a reference: the table that points here, its key picked.
    act(cx, window, |window, cx| window.click("part-references", cx));
    act(cx, window, |window, cx| {
        assert_eq!(names(window, cx), [format!("{TABLES}.orders")]);
        window.double_click(cell(0, 1), cx);
    });
    act(cx, window, |window, cx| {
        let open = tabs(window);
        assert_eq!(
            open.iter().filter(|tab| *tab == "orders").count(),
            1,
            "{open:?}"
        );
        assert_eq!(
            label(window, "properties-title"),
            format!("{TABLES}.orders")
        );
        assert_eq!(window.find("part-foreign-keys").selected(), Some(true));
        assert_eq!(picked(window, cx), Some(0));
    });
}

/// The databases where `qd` may not make what the tests need: `root` does.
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

const READER: &str = "qd_desktop_tt_reader";

/// The tables of the MySQL family, and an account that may only `SELECT` them.
fn mysql_family_shop(root_url: &str) {
    build(
        root_url,
        &format!(
            "drop database if exists {TABLES};
             create database {TABLES};
             grant all on {TABLES}.* to 'qd'@'%';
             create table {TABLES}.customers (id int primary key, email varchar(80) not null unique);
             create table {TABLES}.orders (
               id int primary key,
               customer_id int not null,
               note text,
               constraint orders_customer foreign key (customer_id)
                 references {TABLES}.customers (id) on delete cascade);
             create trigger {TABLES}.orders_touch before insert on {TABLES}.orders
               for each row set new.note = new.note;
             drop user if exists '{READER}'@'%';
             create user '{READER}'@'%' identified by '{READER}';
             grant select on {TABLES}.* to '{READER}'@'%';"
        ),
    );
}

/// `saved` with a second connection, `name`, signed in as the reader; on the MySQL family, in the
/// database of the tests, the one it may read.
fn add_reader(saved: &Saved, name: &str, url: &str, kind: Family) {
    let (mut reader, _) = ConnectionConfig::from_url(url).unwrap();
    reader.user = Some(READER.to_owned());
    if kind != Family::SqlServer {
        reader.database = Some(TABLES.to_owned());
    }
    if kind == Family::MySql {
        reader
            .options
            .insert("get_server_public_key".to_owned(), "on".to_owned());
    }
    saved
        .store
        .add(
            name,
            &reader,
            AddOptions {
                product: (kind == Family::MariaDb).then_some(MySqlProduct::MariaDb),
                ..AddOptions::default()
            },
            Some(&SecretString::from(READER)),
            Prompt::Never,
        )
        .unwrap();
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    MySql,
    MariaDb,
    SqlServer,
}

/// Opens the Properties of `table` under the connection `connection` of the sidebar.
async fn open_properties(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    connection: &str,
    namespace: &str,
    table: &str,
) {
    open_tables(cx, window, connection, namespace).await;
    tree_shows(cx, window, &[connection, namespace, table]).await;
    act(cx, window, |window, cx| {
        table_menu(
            window,
            &[connection, namespace, table],
            "menu-open-properties",
            cx,
        )
    });
    read(cx, window).await;
}

/// With `SELECT` alone, MySQL lists no trigger; Triggers says why under a lock. The account with
/// `TRIGGER` sees it.
#[gpui_kit::test]
async fn mysql_reads_every_part_and_locks_triggers(cx: &mut TestAppContext) {
    mysql_family_shop(&mysql_root_url());
    let (saved, _, _) = saved_with_password("my", &mysql_url());
    add_reader(&saved, "my reader", &mysql_url(), Family::MySql);
    let window = open(cx, &saved);
    settle(cx, window, "the rows", |window, _| {
        window.try_find(row(1)).is_some()
    })
    .await;

    open_properties(cx, window, "my", TABLES, "orders").await;
    act(cx, window, |window, cx| {
        assert_eq!(
            nav(window),
            [
                "Columns 3",
                "Constraints 1",
                "Foreign Keys 1",
                "References 0",
                "Indexes 2",
                "Triggers 1",
                "DDL",
            ]
        );
        window.click("part-triggers", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(names(window, cx), ["orders_touch"]);
        assert!(!shows(window, "part-note"));
    });

    open_properties(cx, window, "my reader", TABLES, "orders").await;
    act(cx, window, |window, cx| {
        assert_eq!(nav(window)[5], "Triggers · Hidden from this account");
        window.click("part-triggers", cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "part-note"),
            "MySQL lists triggers only to accounts with the TRIGGER privilege on orders. \
             This account does not have it."
        );
        assert_eq!(label(window, "part-empty"), "No triggers to show.");
    });
}

/// MariaDB keeps the rules of a foreign key from an account with `SELECT` alone: the cells say
/// so, and the part says why.
#[gpui_kit::test]
async fn mariadb_reads_every_part_and_hides_key_rules(cx: &mut TestAppContext) {
    mysql_family_shop(&mariadb_root_url());
    let (saved, _, _) = saved_with_password("maria", &mariadb_url());
    add_reader(&saved, "maria reader", &mariadb_url(), Family::MariaDb);
    let window = open(cx, &saved);
    settle(cx, window, "the rows", |window, _| {
        window.try_find(row(1)).is_some()
    })
    .await;

    open_properties(cx, window, "maria", TABLES, "orders").await;
    act(cx, window, |window, cx| {
        assert_eq!(nav(window)[2], "Foreign Keys 1");
        assert_eq!(nav(window)[5], "Triggers 1");
        window.click("part-foreign-keys", cx);
    });
    act(cx, window, |window, cx| {
        let (columns, rows) = grid(window, cx);
        let on_delete = columns.iter().position(|c| c == "On Delete").unwrap();
        assert_eq!(rows[0][on_delete], "cascade");
        assert!(!shows(window, "part-note"));
    });

    open_properties(cx, window, "maria reader", TABLES, "orders").await;
    act(cx, window, |window, cx| {
        window.click("part-foreign-keys", cx)
    });
    act(cx, window, |window, cx| {
        let (columns, rows) = grid(window, cx);
        let on_delete = columns.iter().position(|c| c == "On Delete").unwrap();
        assert_eq!(rows[0][on_delete], "—");
        assert_eq!(
            label(window, "part-note"),
            "MariaDB hides the ON DELETE and ON UPDATE rules from this account."
        );
    });
}

/// SQL Server keeps definitions from an account without `VIEW DEFINITION`; a part whose read
/// fails says so on its own, the other parts keep their rows, and Retry reads it again.
#[gpui_kit::test]
async fn sqlserver_hides_definitions_and_a_part_fails_alone(cx: &mut TestAppContext) {
    let url = sqlserver_url();
    // The body of a trigger runs to the end of the script, so the trigger comes last.
    build(
        &url,
        &format!(
            "if object_id(N'{TABLES}.orders') is not null drop table {TABLES}.orders;
             if object_id(N'{TABLES}.customers') is not null drop table {TABLES}.customers;
             if schema_id(N'{TABLES}') is not null drop schema {TABLES};
             create schema {TABLES};
             create table {TABLES}.customers (id int primary key, email nvarchar(80) not null unique);
             create table {TABLES}.orders (
               id int primary key,
               customer_id int not null references {TABLES}.customers (id),
               status nvarchar(10) not null check (status in (N'new', N'paid')));
             if suser_id(N'{READER}') is null
               create login {READER} with password = N'{READER}', check_policy = off,
                 default_database = qd_test;
             if user_id(N'{READER}') is null create user {READER} for login {READER};
             revoke select on sys.trigger_events from {READER};
             grant select on schema::{TABLES} to {READER};
             create trigger {TABLES}.orders_touch on {TABLES}.orders after update as begin
               set nocount on; end;"
        ),
    );
    let (saved, _, _) = saved_with_password("ms", &url);
    add_reader(&saved, "ms reader", &url, Family::SqlServer);
    let window = open(cx, &saved);
    settle(cx, window, "the rows", |window, _| {
        window.try_find(row(1)).is_some()
    })
    .await;

    open_properties(cx, window, "ms", TABLES, "orders").await;
    act(cx, window, |window, cx| {
        assert_eq!(
            nav(window),
            [
                "Columns 3",
                "Constraints 2",
                "Foreign Keys 1",
                "References 0",
                "Indexes 1",
                "Triggers 1",
                "DDL",
            ]
        );
        window.click("part-triggers", cx);
    });
    act(cx, window, |window, cx| {
        let (columns, rows) = grid(window, cx);
        let definition = columns.iter().position(|c| c == "Definition");
        assert!(definition.is_none() || rows[0][definition.unwrap()] != "—");
        window.click(cell(0, 1), cx);
        window.render_frame(cx);
        assert!(label(window, "trigger-definition").contains("orders_touch"));
    });

    open_properties(cx, window, "ms reader", TABLES, "orders").await;
    act(cx, window, |window, cx| {
        assert_eq!(nav(window)[5], "Triggers 1");
        window.click("part-triggers", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "part-note"),
            "SQL Server shows definitions only to accounts with the VIEW DEFINITION permission. \
             This account does not have it."
        );
        window.click(cell(0, 1), cx);
        window.render_frame(cx);
        assert_eq!(label(window, "trigger-definition"), "—");
    });

    // The triggers alone cannot be read: their part says so, the others keep their rows.
    build(
        &url,
        &format!("deny select on sys.trigger_events to {READER};"),
    );
    act(cx, window, |window, cx| window.click("read-again", cx));
    read(cx, window).await;
    act(cx, window, |window, cx| {
        let text = label(window, "part-error");
        assert!(
            text.starts_with("Could not read the triggers of orders: "),
            "{text}"
        );
        assert!(shows(window, "part-retry"));
        assert_eq!(nav(window)[0], "Columns 3");
        window.click("part-columns", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(names(window, cx), ["id", "customer_id", "status"]);
        window.click("part-triggers", cx);
    });
    build(
        &url,
        &format!("revoke select on sys.trigger_events from {READER};"),
    );
    act(cx, window, |window, cx| window.click("part-retry", cx));
    read(cx, window).await;
    act(cx, window, |window, cx| {
        assert!(!shows(window, "part-error"));
        assert_eq!(names(window, cx), ["orders_touch"]);
    });
}

/// Made for the wide table.
const WIDE: &str = "qd_desktop_wide";

/// Properties of a table of 101 columns and 21 foreign keys reads in under a second, on an M1 Max.
/// That is the target of the release build; a debug build takes about a second by itself, so it has
/// a cap of its own.
#[gpui_kit::test]
async fn postgres_reads_a_wide_table_in_under_a_second(cx: &mut TestAppContext) {
    let mut sql = format!("drop schema if exists {WIDE} cascade; create schema {WIDE};");
    for n in 0..21 {
        sql.push_str(&format!(
            "create table {WIDE}.target_{n} (id integer primary key);"
        ));
    }
    let mut columns = vec!["id integer primary key".to_owned()];
    for n in 0..100 {
        if n < 21 {
            columns.push(format!("c_{n} integer references {WIDE}.target_{n} (id)"));
        } else {
            columns.push(format!("c_{n} text"));
        }
    }
    sql.push_str(&format!(
        "create table {WIDE}.wide ({});",
        columns.join(", ")
    ));
    build(&postgres_url(), &sql);
    let (saved, _, _) = saved_with_password("pg", &postgres_url());
    let window = open(cx, &saved);
    open_tables(cx, window, "pg", WIDE).await;
    tree_shows(cx, window, &["pg", WIDE, "wide"]).await;
    // The connection is open before the clock starts: a table tab opens on an open connection.
    let started = Instant::now();
    act(cx, window, |window, cx| {
        table_menu(window, &["pg", WIDE, "wide"], "menu-open-properties", cx)
    });
    read(cx, window).await;
    act(cx, window, |_, _| {});
    let took = started.elapsed();
    eprintln!("101 columns, 21 foreign keys: {took:?}");
    act(cx, window, |window, cx| {
        assert_eq!(nav(window)[0], "Columns 101");
        assert_eq!(nav(window)[2], "Foreign Keys 21");
        assert_eq!(names(window, cx).len(), 101);
    });
    let most = Duration::from_secs(if cfg!(debug_assertions) { 3 } else { 1 });
    assert!(took < time_limit::on_this_cpu(most), "{took:?}");
}
