//! Following foreign keys on the five databases of `docker/compose.yml`: the arrow of a cell, `⌘↓`,
//! the menu of a cell in more than one key, a key of two columns, NULL and edited values, Show
//! Referencing Rows, `←` and `⌘[`, a table's key to itself, and the editable result of a SQL tab.

use std::time::Duration;

use gpui_kit::component::table::TableState;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, AppContext as _, ElementId, Entity, TestAppContext, Window};
use qd_core::FilterField;
use qd_desktop::edit::Editability;
use qd_desktop::grid::ResultGrid;

#[allow(dead_code)]
mod common;

use common::*;

fn shown_grid(window: &Window, cx: &App) -> Option<Entity<TableState<ResultGrid>>> {
    main_window(window, cx)
        .read(cx)
        .active_query()?
        .read(cx)
        .shown_table()
}

fn grid(window: &Window, cx: &App) -> Entity<TableState<ResultGrid>> {
    shown_grid(window, cx).expect("a grid")
}

async fn links_ready(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the keys of the table", |window, cx| {
        shown_grid(window, cx)
            .is_some_and(|table| table.read(cx).delegate().links.ready().is_some())
    })
    .await;
}

/// The arrow of the cell of column `col` of the result, in row `row`.
fn arrow(col: usize, row: usize) -> ElementId {
    ElementId::named_usize(format!("key-arrow-{col}"), row)
}

fn field_text(window: &Window, cx: &App, which: FilterField) -> String {
    main_window(window, cx)
        .read(cx)
        .active_table(cx)
        .and_then(|tab| {
            Some(
                tab.read(cx)
                    .table()?
                    .field(which)
                    .editor
                    .read(cx)
                    .value()
                    .to_string(),
            )
        })
        .unwrap_or_default()
}

/// The first column of every row the grid shows.
fn ids(window: &Window, cx: &App) -> Vec<String> {
    use gpui_kit::component::table::TableDelegate as _;
    let Some(table) = shown_grid(window, cx) else {
        return Vec::new();
    };
    let grid = table.read(cx).delegate();
    (0..grid.row_count())
        .map(|row| grid.cell_text(row, 1, cx))
        .collect()
}

fn active_title(window: &Window) -> String {
    tabs(window)[active_tab(window)].clone()
}

/// The table tab `title` is in front, its WHERE is `filter`, ORDER BY is empty, and its first
/// column shows `rows`.
async fn arrived(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    title: &str,
    filter: &str,
    rows: &[&str],
) {
    settle(
        cx,
        window,
        &format!("{title} where {filter}"),
        |window, cx| {
            active_title(window) == title
                && field_text(window, cx, FilterField::Where) == filter
                && ids(window, cx) == rows
        },
    )
    .await;
    run_ended(cx, window).await;
    cx.update_window(window, |_, window, cx| {
        assert_eq!(field_text(window, cx, FilterField::OrderBy), "");
    })
    .unwrap();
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

fn right_click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, move |window, cx| window.right_click(id, cx));
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    act(cx, window, |window, cx| keys(window, &[key], cx));
}

fn back_label(window: &Window) -> Option<String> {
    window
        .try_find("data-back")
        .map(|found| found.label().unwrap_or_default().to_owned())
}

/// The items of the menu beside Show Referencing Rows, by their labels.
fn referencing(window: &Window) -> Vec<String> {
    (0..8usize)
        .filter_map(|ix| window.try_find(("menu-referencing-item", ix)))
        .map(|found| found.label().unwrap_or_default().to_owned())
        .collect()
}

fn referencing_item(window: &Window, relation: &str) -> ElementId {
    (0..8usize)
        .map(|ix| ElementId::from(("menu-referencing-item", ix)))
        .find(|id| {
            window
                .try_find(id.clone())
                .is_some_and(|found| found.label() == Some(relation))
        })
        .unwrap_or_else(|| panic!("no {relation} beside Show Referencing Rows"))
}

const SHOP: &str = "create table customers (id integer primary key, name text not null);
     create table addresses (
       customer_id integer not null references customers (id),
       id integer not null,
       city text,
       primary key (customer_id, id));
     create table orders (
       id integer primary key,
       customer_id integer not null references customers (id),
       address_id integer,
       status text not null,
       foreign key (customer_id, address_id) references addresses (customer_id, id));
     create table staff (id integer primary key, boss_id integer references staff (id));
     create table notes (customer_id integer references customers (id), body text);
     insert into customers values (1, 'Mai'), (2, 'An');
     insert into addresses values (1, 10, 'Hue'), (2, 20, 'Hanoi');
     insert into orders values (1, 1, 10, 'new'), (2, 1, null, 'paid'), (3, 2, 20, 'new');
     insert into staff values (1, null), (2, 1);
     insert into notes values (2, 'call');";

/// SQLite: every way of following a key, and every way it does not go.
#[gpui_kit::test]
async fn sqlite_follows_keys_both_ways_and_back(cx: &mut TestAppContext) {
    let path = sqlite_file("follow.db");
    let url = format!("sqlite://{}", path.display());
    build(&url, SHOP);
    let saved = store(&[("shop", &url)]);
    start(cx, &saved, None);
    let window = open_window(cx);
    open_data(cx, window, "shop", "main", "orders").await;
    links_ready(cx, window).await;

    // `address_id` is in one key, of two columns: its arrow opens that address.
    click(cx, window, cell(0, 3));
    check(cx, window, |window, cx| {
        window.hover(arrow(2, 0), cx);
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "key-tip"),
            format!(
                "Open addresses where \"customer_id\" = 1 and \"id\" = 10 {}",
                shown_key("cmd-down")
            )
        );
        assert_eq!(back_label(window), None, "orders was not followed to");
    });
    click(cx, window, arrow(2, 0));
    arrived(
        cx,
        window,
        "addresses",
        "\"customer_id\" = 1 and \"id\" = 10",
        &["1"],
    )
    .await;
    check(cx, window, |window, _| {
        assert_eq!(back_label(window).as_deref(), Some("orders"));
    });

    // `⌘[` goes back to orders, on the cell it stood on; the WHERE of orders is as it was.
    press(cx, window, "cmd-[");
    check(cx, window, |window, cx| {
        assert_eq!(active_title(window), "orders");
        assert_eq!(grid(window, cx).read(cx).selected_cell(), Some((0, 3)));
        assert_eq!(field_text(window, cx, FilterField::Where), "");
    });

    // `customer_id` is in two keys: `⌘↓` opens a menu of them, its table and columns.
    click(cx, window, cell(0, 2));
    press(cx, window, "cmd-down");
    let to_customers = check(cx, window, |window, _| {
        assert_eq!(active_title(window), "orders", "a menu first");
        let items: Vec<(String, Option<String>)> = (0..2usize)
            .map(|ix| {
                let found = window.find(("key-menu-item", ix));
                (
                    found.label().unwrap_or_default().to_owned(),
                    found.description().map(str::to_owned),
                )
            })
            .collect();
        assert!(window.try_find(("key-menu-item", 2usize)).is_none());
        let mut names: Vec<&str> = items.iter().map(|(name, _)| name.as_str()).collect();
        names.sort();
        assert_eq!(names, ["addresses", "customers"]);
        items
            .iter()
            .position(|(name, _)| name == "customers")
            .unwrap()
    });
    click(cx, window, ("key-menu-item", to_customers));
    arrived(cx, window, "customers", "\"id\" = 1", &["1"]).await;
    check(cx, window, |window, _| {
        assert_eq!(back_label(window).as_deref(), Some("orders"));
        assert!(window.try_find(("key-menu-item", 0usize)).is_none());
    });

    // Show Referencing Rows of customer 1: the tables that point at it, beside the item.
    links_ready(cx, window).await;
    right_click(cx, window, cell(0, 1));
    check(cx, window, |window, _| {
        assert_eq!(window.find("menu-follow-key").disabled(), Some(true));
        assert_ne!(window.find("menu-referencing").disabled(), Some(true));
        assert!(referencing(window).is_empty(), "not open yet");
    });
    click(cx, window, "menu-referencing");
    let target = check(cx, window, |window, _| {
        let mut shown = referencing(window);
        shown.sort();
        assert_eq!(shown, ["addresses", "notes", "orders"]);
        referencing_item(window, "orders")
    });
    // `←` closes the menu beside it and leaves the cell's menu open.
    press(cx, window, "left");
    check(cx, window, |window, _| {
        assert!(referencing(window).is_empty());
        assert!(window.try_find("menu-referencing").is_some());
    });
    press(cx, window, "right");
    check(cx, window, |window, _| {
        assert_eq!(referencing(window).len(), 3, "→ opens it again");
    });
    press(cx, window, "left");
    press(cx, window, "enter");
    check(cx, window, |window, _| {
        assert_eq!(referencing(window).len(), 3, "↵ opens it too");
        assert!(window.try_find("menu-referencing").is_some());
    });
    click(cx, window, target);
    arrived(cx, window, "orders", "\"customer_id\" = 1", &["1", "2"]).await;
    check(cx, window, |window, _| {
        assert_eq!(back_label(window).as_deref(), Some("customers"));
        assert!(window.try_find("menu-referencing").is_none());
    });

    // A NULL value leads nowhere: no arrow goes, `⌘↓` stays, the menu says why.
    links_ready(cx, window).await;
    click(cx, window, cell(1, 3));
    press(cx, window, "cmd-down");
    right_click(cx, window, cell(1, 3));
    check(cx, window, |window, _| {
        assert_eq!(active_title(window), "orders");
        let follow = window.find("menu-follow-key");
        assert_eq!(follow.disabled(), Some(true));
        assert_eq!(
            follow.description(),
            Some("The value is NULL, so no row matches.")
        );
        // No table points at orders.
        assert_eq!(window.find("menu-referencing").disabled(), Some(true));
    });
    press(cx, window, "escape");

    // An edited value, not saved, leads nowhere either.
    settle(cx, window, "the cells can be edited", |window, cx| {
        matches!(
            grid(window, cx).read(cx).delegate().edit.state,
            Editability::Yes(_)
        )
    })
    .await;
    act(cx, window, |window, cx| window.double_click(cell(0, 2), cx));
    act(cx, window, |window, cx| type_text(window, "2", cx));
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    click(cx, window, cell(0, 2));
    press(cx, window, "cmd-down");
    right_click(cx, window, cell(0, 2));
    check(cx, window, |window, _| {
        assert_eq!(active_title(window), "orders");
        assert!(window.try_find(("key-menu-item", 0usize)).is_none());
        let follow = window.find("menu-follow-key");
        assert_eq!(follow.disabled(), Some(true));
        assert_eq!(
            follow.description(),
            Some("Save or revert the change first.")
        );
    });
    press(cx, window, "escape");
    click(cx, window, cell(0, 2));
    press(cx, window, "cmd-z");

    // `←` goes back to customers, which keeps its own way back to the first orders.
    click(cx, window, "data-back");
    check(cx, window, |window, cx| {
        assert_eq!(active_title(window), "customers");
        assert_eq!(field_text(window, cx, FilterField::Where), "\"id\" = 1");
        assert_eq!(back_label(window).as_deref(), Some("orders"));
    });

    // A key of a table to itself stays in its tab, with no way back to itself; ORDER BY goes.
    open_data(cx, window, "shop", "main", "staff").await;
    links_ready(cx, window).await;
    act(cx, window, |window, cx| {
        let editor = main_window(window, cx)
            .read(cx)
            .active_table(cx)
            .and_then(|tab| {
                Some(
                    tab.read(cx)
                        .table()?
                        .field(FilterField::OrderBy)
                        .editor
                        .clone(),
                )
            })
            .expect("Data");
        editor.update(cx, |editor, cx| editor.set_value("id", window, cx));
    });
    click(cx, window, cell(1, 2));
    press(cx, window, "cmd-down");
    arrived(cx, window, "staff", "\"id\" = 1", &["1"]).await;
    check(cx, window, |window, _| {
        assert_eq!(back_label(window), None);
    });

    // The way back goes with the tab it leads to.
    show(cx, window, "orders");
    press(cx, window, "cmd-w");
    show(cx, window, "customers");
    check(cx, window, |window, _| {
        assert_eq!(active_title(window), "customers");
        assert_eq!(back_label(window), None);
    });
    press(cx, window, "cmd-[");
    check(cx, window, |window, _| {
        assert_eq!(active_title(window), "customers");
    });

    // Data of a table with no primary key can't edit its cells, and still leads by its keys.
    open_data(cx, window, "shop", "main", "notes").await;
    links_ready(cx, window).await;
    click(cx, window, cell(0, 1));
    press(cx, window, "cmd-down");
    arrived(cx, window, "customers", "\"id\" = 2", &["2"]).await;
    check(cx, window, |window, _| {
        assert_eq!(back_label(window).as_deref(), Some("notes"));
    });

    // The editable result of a SQL tab leads where Data does, and back to the SQL tab.
    press(cx, window, "cmd-t");
    let sql_tab = check(cx, window, |window, _| active_title(window));
    click(cx, window, "editor-area");
    act(cx, window, |window, cx| {
        type_text(window, "select * from orders order by id", cx);
        keys(window, &["cmd-enter"], cx);
    });
    run_ended(cx, window).await;
    links_ready(cx, window).await;
    click(cx, window, cell(2, 3));
    press(cx, window, "cmd-down");
    arrived(
        cx,
        window,
        "addresses",
        "\"customer_id\" = 2 and \"id\" = 20",
        &["2"],
    )
    .await;
    check(cx, window, |window, _| {
        assert_eq!(back_label(window), Some(sql_tab.clone()));
    });
    press(cx, window, "cmd-[");
    check(cx, window, |window, cx| {
        assert_eq!(active_title(window), sql_tab);
        assert_eq!(grid(window, cx).read(cx).selected_cell(), Some((2, 3)));
    });
}

/// The arrow clicked before its tooltip showed: the menu of its keys opens, and the tooltip does
/// not come up over it; the menu closed, the tooltip is back.
#[gpui_kit::test]
async fn sqlite_no_tip_over_the_key_menu(cx: &mut TestAppContext) {
    let path = sqlite_file("follow-tip.db");
    let url = format!("sqlite://{}", path.display());
    build(&url, SHOP);
    let saved = store(&[("shop", &url)]);
    start(cx, &saved, None);
    let window = open_window(cx);
    open_data(cx, window, "shop", "main", "orders").await;
    links_ready(cx, window).await;

    click(cx, window, cell(0, 2));
    click(cx, window, arrow(1, 0));
    cx.executor().advance_clock(Duration::from_secs(1));
    check(cx, window, |window, _| {
        assert!(window.try_find(("key-menu-item", 1usize)).is_some());
        assert!(window.try_find("key-tip").is_none(), "no tip over the menu");
    });
    check(cx, window, |window, cx| window.hover(arrow(1, 0), cx));
    cx.executor().advance_clock(Duration::from_secs(1));
    check(cx, window, |window, _| {
        assert!(window.try_find("key-tip").is_none(), "nor after a move");
    });

    press(cx, window, "escape");
    check(cx, window, |window, cx| {
        assert!(window.try_find(("key-menu-item", 0usize)).is_none());
        window.hover(cell(0, 1), cx);
        window.hover(arrow(1, 0), cx);
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    check(cx, window, |window, _| {
        assert_eq!(
            label(window, "key-tip"),
            format!("2 foreign keys: pick one {}", shown_key("cmd-down"))
        );
    });
}

/// Brings the tab `title` to the front.
fn show(cx: &mut TestAppContext, window: AnyWindowHandle, title: &str) {
    act(cx, window, |window, cx| show_tab(window, title, cx));
}

const SCHEMA: &str = "qd_desktop_follow_key";

/// `customers (code, name)` and `orders (id, customer, note)` in `SCHEMA`, a key of `orders` on
/// `customers`; the code is text, which SQL Server compares as its type.
fn tables(text: &str, varchar: &str) -> String {
    format!(
        "create table {SCHEMA}.customers (code {varchar} primary key, name {text} not null);
         create table {SCHEMA}.orders (
           id int primary key,
           customer {varchar} not null,
           note {text},
           foreign key (customer) references {SCHEMA}.customers (code));
         insert into {SCHEMA}.customers values ('mai', 'Mai'), ('an', 'An');
         insert into {SCHEMA}.orders values (1, 'mai', 'x'), (2, 'an', null), (3, 'mai', null);"
    )
}

/// What following does on a database server: the arrow from an order to its customer, back with
/// `⌘[`, the orders of a customer by Show Referencing Rows. `quote` quotes a name as the server's
/// SQL does.
async fn follows_on(
    cx: &mut TestAppContext,
    name: &str,
    url: &str,
    quote: impl Fn(&str) -> String,
    text: impl Fn(&str) -> String,
) {
    let (saved, _, _) = saved_with_password(name, url);
    let window = open(cx, &saved);
    open_data(cx, window, name, SCHEMA, "orders").await;
    links_ready(cx, window).await;
    let rows = check(cx, window, |window, cx| ids(window, cx));
    let first = rows.iter().position(|id| id == "1").expect("order 1");

    click(cx, window, cell(first, 2));
    click(cx, window, arrow(1, first));
    let filter = format!("{} = {}", quote("code"), text("mai"));
    arrived(cx, window, "customers", &filter, &["mai"]).await;
    check(cx, window, |window, _| {
        assert_eq!(back_label(window).as_deref(), Some("orders"));
    });

    links_ready(cx, window).await;
    right_click(cx, window, cell(0, 1));
    check(cx, window, |window, _| {
        let item = window.find("menu-referencing");
        assert_ne!(item.disabled(), Some(true), "{:?}", item.description());
    });
    click(cx, window, "menu-referencing");
    let target = check(cx, window, |window, _| {
        assert_eq!(referencing(window), ["orders"]);
        referencing_item(window, "orders")
    });
    click(cx, window, target);
    let filter = format!("{} = {}", quote("customer"), text("mai"));
    settle(cx, window, "the orders of mai", |window, cx| {
        let mut shown = ids(window, cx);
        shown.sort();
        active_title(window) == "orders"
            && field_text(window, cx, FilterField::Where) == filter
            && shown == ["1", "3"]
    })
    .await;
    check(cx, window, |window, _| {
        assert_eq!(back_label(window).as_deref(), Some("customers"));
    });

    press(cx, window, "cmd-[");
    check(cx, window, |window, _| {
        assert_eq!(active_title(window), "customers")
    });
}

fn double_quoted(name: &str) -> String {
    format!("\"{name}\"")
}

fn single_quoted(text: &str) -> String {
    format!("'{text}'")
}

#[gpui_kit::test]
async fn postgres_follows_keys(cx: &mut TestAppContext) {
    let url = postgres_url();
    build(
        &url,
        &format!(
            "drop schema if exists {SCHEMA} cascade;
             create schema {SCHEMA};
             {}",
            tables("text", "varchar(10)")
        ),
    );
    follows_on(cx, "pg", &url, double_quoted, single_quoted).await;
}

fn backquoted(name: &str) -> String {
    format!("`{name}`")
}

fn mysql_family_tables(root_url: &str) {
    build(
        root_url,
        &format!(
            "drop database if exists {SCHEMA};
             create database {SCHEMA};
             grant all on {SCHEMA}.* to 'qd'@'%';
             {}",
            tables("varchar(20)", "varchar(10)")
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
async fn mysql_follows_keys(cx: &mut TestAppContext) {
    mysql_family_tables(&mysql_root_url());
    follows_on(cx, "my", &mysql_url(), backquoted, single_quoted).await;
}

#[gpui_kit::test]
async fn mariadb_follows_keys(cx: &mut TestAppContext) {
    mysql_family_tables(&mariadb_root_url());
    follows_on(cx, "maria", &mariadb_url(), backquoted, single_quoted).await;
}

fn sqlserver_url() -> String {
    std::env::var("QD_TEST_SQLSERVER_URL")
        .unwrap_or_else(|_| "sqlserver://qd:qd_test@127.0.0.1:51433/qd_test".to_owned())
}

fn bracketed(name: &str) -> String {
    format!("[{name}]")
}

/// SQL Server: a `varchar` key of ASCII text compares as `'…'`.
#[gpui_kit::test]
async fn sqlserver_follows_keys(cx: &mut TestAppContext) {
    let url = sqlserver_url();
    build(
        &url,
        &format!(
            "if object_id(N'{SCHEMA}.orders') is not null drop table {SCHEMA}.orders;
             if object_id(N'{SCHEMA}.customers') is not null drop table {SCHEMA}.customers;
             if schema_id(N'{SCHEMA}') is not null drop schema {SCHEMA};
             create schema {SCHEMA};
             {}",
            tables("nvarchar(20)", "varchar(10)")
        ),
    );
    follows_on(cx, "ms", &url, bracketed, single_quoted).await;
}
