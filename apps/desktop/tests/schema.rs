//! The schema tree in the sidebar, on a SQLite file and the PostgreSQL and MySQL of
//! `docker/compose.yml`. The table tab it opens: `table_tab.rs`.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, ElementId, TestAppContext, Window, point, px};
use qd_core::ConnectionConfig;
use qd_desktop::catalogs::Catalogs;
use qd_desktop::tree::{Line, Note, Row, Wait};
use qd_engine::{Engine, Load, RunState, Secrets, Settings};
use qd_store::{AddOptions, Prompt};
use secrecy::SecretString;

#[allow(dead_code)]
mod common;

use common::*;

/// Made for these tests and nothing else, so other tests' tables never show in them.
const NAMESPACE: &str = "qd_desktop_tree";

/// The tree as text: `-` open, `+` closed, then the name and what the row notes; `!` failed, `~`
/// dim.
fn line_text(row: &Row) -> String {
    let indent = "  ".repeat(row.depth);
    match &row.line {
        Line::Node {
            name,
            note,
            open,
            failed,
            dim,
            ..
        } => {
            let mark = match open {
                Some(true) => "- ",
                Some(false) => "+ ",
                None => "",
            };
            let note = match note {
                Note::None => String::new(),
                Note::Default => " (default)".to_owned(),
                Note::Count(count) => format!(" ({count})"),
                Note::Detail(detail) => format!(" : {detail}"),
                Note::Waiting => " (…)".to_owned(),
                Note::Locked => " (locked)".to_owned(),
                // They come after the names; `sizes` reads them.
                Note::Size { .. } => String::new(),
            };
            let failed = if *failed { " !" } else { "" };
            let dim = if *dim { " ~" } else { "" };
            format!("{indent}{mark}{name}{note}{failed}{dim}")
        }
        Line::Wait(Wait::Connecting) => format!("{indent}Connecting…"),
        Line::Wait(Wait::Loading | Wait::Part) => format!("{indent}Loading…"),
        Line::Empty => format!("{indent}No tables or views."),
        Line::NoQueries => format!("{indent}No saved queries."),
        Line::Error { text, .. } => format!("{indent}error: {text}"),
        Line::Message(text) => format!("{indent}message: {text}"),
        Line::NoConnections => format!("{indent}No connections."),
        Line::Nothing(nothing) => format!("{indent}{}", nothing.text()),
        Line::Problem(text) => format!("{indent}problem: {text}"),
    }
}

fn rows(window: &Window, cx: &App) -> Vec<Row> {
    main_window(window, cx)
        .read(cx)
        .sidebar()
        .read(cx)
        .rows()
        .to_vec()
}

fn outline(window: &Window, cx: &App) -> Vec<String> {
    rows(window, cx).iter().map(line_text).collect()
}

/// Waits until a line of the tree is `line`, trimmed, and returns the whole tree.
async fn tree_shows(cx: &mut TestAppContext, window: AnyWindowHandle, line: &str) -> Vec<String> {
    let mut seen = Vec::new();
    settle(cx, window, line, |window, cx| {
        seen = outline(window, cx);
        seen.iter().any(|shown| shown.trim() == line)
    })
    .await;
    seen
}

/// The element of the node row named `name`, scrolled into the tree: schemas other tests leave in
/// the database can push it under the edge, where a click finds nothing.
fn node(window: &mut Window, cx: &mut App, name: &str) -> ElementId {
    let ix = node_at(window, cx, name);
    reveal(window, ix, cx)
}

/// The element of the row named `name` under a part of a table, where a table of the same name may
/// stand higher up; scrolled into the tree, as `node`.
fn item(window: &mut Window, cx: &mut App, name: &str) -> ElementId {
    let ix = rows(window, cx)
        .iter()
        .position(|row| {
            row.depth == 5
                && matches!(&row.line, Line::Node { name: shown, .. } if &**shown == name)
        })
        .unwrap_or_else(|| panic!("no item {name:?} in {:#?}", outline(window, cx)));
    reveal(window, ix, cx)
}

fn node_at(window: &Window, cx: &App, name: &str) -> usize {
    rows(window, cx)
        .iter()
        .position(|row| matches!(&row.line, Line::Node { name: shown, .. } if &**shown == name))
        .unwrap_or_else(|| panic!("no row {name:?} in {:#?}", outline(window, cx)))
}

fn open_node(window: &mut Window, name: &str, cx: &mut App) {
    let ix = node_at(window, cx, name);
    reveal(window, ix, cx);
    window.click(("tree-toggle", ix), cx);
    window.render_frame(cx);
}

/// A SQLite file with two tables, a view, keys and an index.
fn shop_file() -> std::path::PathBuf {
    let path = sqlite_file("shop.db");
    build(
        &format!("sqlite://{}", path.display()),
        "create table customers (id integer primary key, email text not null unique);
         create table orders (
           id integer primary key,
           customer_id integer references customers (id),
           amount numeric(12,2));
         create index orders_customer on orders (customer_id);
         create view open_orders as select id, amount from orders;
         insert into customers (email) values ('a@example.com'), ('b@example.com');",
    );
    path
}

#[gpui_kit::test]
async fn the_tree_opens_sqlite_and_a_table_tab(cx: &mut TestAppContext) {
    let path = shop_file();
    let saved = store(&[("shop", &format!("sqlite://{}", path.display()))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(outline(window, cx), ["+ shop : SQLite"]);
        open_node(window, "shop", cx);
    });
    let tree = tree_shows(cx, window, "+ orders").await;
    assert_eq!(
        tree,
        [
            "- shop : SQLite",
            "  - main (default)",
            "    - Tables (2)",
            "      + customers",
            "      + orders",
            "    + Views (1)",
        ]
    );

    act(cx, window, |window, cx| {
        open_node(window, "orders", cx);
        open_node(window, "Views", cx);
    });
    tree_shows(cx, window, "+ Indexes (1)").await;
    // Columns is a branch beside the other parts, closed when the table opens; orders has no
    // References and no Triggers, so they do not show.
    act(cx, window, |window, cx| {
        assert_eq!(
            outline(window, cx)[4..],
            [
                "      - orders",
                "        + Columns (3)",
                "        + Constraints (1)",
                "        + Foreign Keys (1)",
                "        + Indexes (1)",
                "    - Views (1)",
                "      + open_orders",
            ]
        );
        open_node(window, "Columns", cx);
        open_node(window, "Constraints", cx);
        open_node(window, "Foreign Keys", cx);
        open_node(window, "Indexes", cx);
        assert_eq!(
            outline(window, cx)[4..],
            [
                "      - orders",
                "        - Columns (3)",
                "          id : INTEGER",
                "          customer_id : INTEGER",
                "          amount : numeric(12,2)",
                "        - Constraints (1)",
                "          (id) : primary · id",
                "        - Foreign Keys (1)",
                "          (customer_id) : → customers",
                "        - Indexes (1)",
                "          orders_customer : customer_id",
                "    - Views (1)",
                "      + open_orders",
            ]
        );
        open_node(window, "open_orders", cx);
    });
    // A view has Columns only.
    let tree = tree_shows(cx, window, "+ Columns (2)").await;
    assert_eq!(
        tree[tree.len() - 2..],
        ["      - open_orders", "        + Columns (2)"]
    );

    // Copy Name on a column under Columns; `←` `→` close and open Columns.
    act(cx, window, |window, cx| {
        let column = node(window, cx, "customer_id");
        window.click(column, cx);
        keys(window, &["cmd-c"], cx);
    });
    assert_eq!(clipboard(cx), "customer_id");
    act(cx, window, |window, cx| {
        let columns = node(window, cx, "Columns");
        window.click(columns, cx);
        keys(window, &["left"], cx);
        assert!(outline(window, cx).contains(&"        + Columns (3)".to_owned()));
        assert!(!outline(window, cx).contains(&"          customer_id : INTEGER".to_owned()));
        keys(window, &["right"], cx);
        assert!(outline(window, cx).contains(&"        - Columns (3)".to_owned()));
        assert!(outline(window, cx).contains(&"          customer_id : INTEGER".to_owned()));
    });

    // Double-click on a table: its table tab, at Data, in the group of its connection.
    act(cx, window, |window, cx| {
        let customers = node(window, cx, "customers");
        window.double_click(customers, cx);
    });
    label_starting(cx, window, "result-rows", "2 rows").await;
    act(cx, window, |window, _| {
        assert_eq!(groups(window), ["shop", "No Connection"]);
        assert_eq!(tabs(window), ["customers"]);
        assert_eq!(window.find("page-data").selected(), Some(true));
        assert!(label(window, "status-connection").starts_with("shop SQLite"));
    });

    // Copy Name from the keyboard, with the tree focused.
    act(cx, window, |window, cx| {
        let orders = node(window, cx, "orders");
        window.click(orders, cx);
        keys(window, &["cmd-c"], cx);
    });
    assert_eq!(clipboard(cx), "orders");

    // Arrows walk the tree; `←` closes a node, then goes to its parent. `Enter` on a table that
    // has a tab goes to it.
    act(cx, window, |window, cx| {
        keys(window, &["left"], cx);
        assert!(outline(window, cx).contains(&"      + orders".to_owned()));
        keys(window, &["up", "enter"], cx);
    });
    label_starting(cx, window, "result-rows", "2 rows").await;
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["customers"]);
    });
}

/// A row's note gives way to its name: cut with `…` while it has room for two letters, gone on a
/// narrower sidebar, never a lone `…`.
#[gpui_kit::test]
async fn a_note_gives_way_then_goes(cx: &mut TestAppContext) {
    let path = shop_file();
    let saved = store(&[("shop", &format!("sqlite://{}", path.display()))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| open_node(window, "shop", cx));
    tree_shows(cx, window, "+ orders").await;
    act(cx, window, |window, cx| open_node(window, "orders", cx));
    tree_shows(cx, window, "+ Foreign Keys (1)").await;
    act(cx, window, |window, cx| {
        open_node(window, "Columns", cx);
        open_node(window, "Foreign Keys", cx);
    });

    // Per row with a note: its width while in the row, None once the row clips it.
    let notes = |window: &Window| -> Vec<(usize, Option<f32>)> {
        (0..40)
            .filter_map(|ix| {
                let row = window.try_find(("tree-row", ix))?.bounds();
                let note = window.try_find(("tree-note", ix))?.bounds();
                let shown = note.top() >= row.top() && note.bottom() <= row.bottom();
                Some((ix, shown.then(|| f32::from(note.size.width))))
            })
            .collect()
    };
    let mut wide = Vec::new();
    let mut cut = false;
    let mut gone = false;
    for to in [400., 320., 280., 240., 210., 180.] {
        act(cx, window, |window, cx| {
            let grab = window.find("sidebar-splitter").bounds().center();
            window.drag(grab, point(px(to), grab.y), cx);
        });
        act(cx, window, |window, _| {
            let shown = notes(window);
            assert!(shown.len() >= 5, "{shown:?}");
            if wide.is_empty() {
                assert!(shown.iter().all(|(_, width)| width.is_some()), "{shown:?}");
                wide = shown.clone();
            }
            for (ix, width) in &shown {
                let full = wide.iter().find(|(at, _)| at == ix).and_then(|(_, w)| *w);
                match (width, full) {
                    (Some(width), Some(full)) if *width < full => {
                        assert!(*width >= 26., "row {ix} at {to}: {width} of {full}");
                        cut = true;
                    }
                    (Some(_), _) => {}
                    (None, _) => gone = true,
                }
            }
        });
    }
    assert!(cut, "a note was cut on the way");
    assert!(gone, "a note went on a narrow sidebar");
}

#[gpui_kit::test]
async fn the_filter_finds_loaded_names_only(cx: &mut TestAppContext) {
    let path = shop_file();
    let other = sqlite_file("empty.db");
    let saved = store(&[
        ("shop", &format!("sqlite://{}", path.display())),
        ("zzz", &format!("sqlite://{}", other.display())),
    ]);
    let window = open(cx, &saved);
    settle(cx, window, "the rows", |window, _| {
        window.try_find(row(1)).is_some()
    })
    .await;
    act(cx, window, |window, cx| open_node(window, "shop", cx));
    tree_shows(cx, window, "+ orders").await;
    act(cx, window, |window, cx| {
        open_node(window, "orders", cx);
        open_node(window, "Views", cx);
    });
    tree_shows(cx, window, "+ open_orders").await;
    act(cx, window, |window, cx| {
        open_node(window, "open_orders", cx)
    });
    tree_shows(cx, window, "+ Columns (2)").await;
    act(cx, window, |window, cx| open_node(window, "zzz", cx));
    tree_shows(cx, window, "No tables or views.").await;

    act(cx, window, |window, cx| {
        let shop = node(window, cx, "shop");
        window.click(shop, cx);
        keys(window, &["cmd-f"], cx);
        assert!(shows(window, "tree-filter"));
        type_text(window, "CUST", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            outline(window, cx),
            [
                "- shop : SQLite",
                "  - main",
                "    - Tables",
                "      + customers",
                "      - orders",
                "        - Columns",
                "          customer_id : INTEGER",
            ]
        );
        assert_eq!(
            label(window, "tree-filter-note"),
            "Searching loaded schemas only."
        );
        type_text(window, "xyz", cx);
    });
    act(cx, window, |window, cx| {
        assert!(outline(window, cx).is_empty());
        assert!(shows(window, "tree-no-match"));
        keys(window, &["escape"], cx);
        assert!(!shows(window, "tree-filter"));
        assert_eq!(outline(window, cx)[0], "- shop : SQLite");
        assert!(outline(window, cx).contains(&"    - Views (1)".to_owned()));
        assert!(outline(window, cx).contains(&"        + Columns (3)".to_owned()));
    });

    // A column found in a table and in a view, each under its own Columns.
    act(cx, window, |window, cx| {
        let shop = node(window, cx, "shop");
        window.click(shop, cx);
        keys(window, &["cmd-f"], cx);
        type_text(window, "amo", cx);
    });
    act(cx, window, |window, cx| {
        let tree = outline(window, cx);
        assert_eq!(
            tree[..7],
            [
                "- shop : SQLite",
                "  - main",
                "    - Tables",
                "      - orders",
                "        - Columns",
                "          amount : numeric(12,2)",
                "    - Views",
            ]
        );
        assert_eq!(tree[7..9], ["      - open_orders", "        - Columns"]);
        assert!(tree[9].starts_with("          amount"), "{tree:#?}");
        assert_eq!(tree.len(), 10, "{tree:#?}");
    });
}

/// A change of schema run in a tab reads the open branches again, and suggestions see it.
#[gpui_kit::test]
async fn a_schema_change_in_a_tab_reaches_the_tree_and_suggestions(cx: &mut TestAppContext) {
    let path = sqlite_file("changes.db");
    let url = format!("sqlite://{}", path.display());
    build(&url, "create table customers (id integer primary key);");
    let saved = store(&[("shop", &url)]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| open_node(window, "shop", cx));
    tree_shows(cx, window, "+ customers").await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(
            window,
            "create table invoices (id integer primary key, total numeric);",
            cx,
        );
        keys(window, &["cmd-enter"], cx);
    });
    run_ended(cx, window).await;
    tree_shows(cx, window, "+ invoices").await;
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select * from inv", cx);
    });
    settle(cx, window, "invoices in the menu", |window, _| {
        window
            .try_find(("suggest-row", 0usize))
            .is_some_and(|found| found.label() == Some("invoices"))
    })
    .await;

    // A script reads again once, after it stops.
    act(cx, window, |window, cx| {
        keys(window, &["escape", "cmd-a"], cx);
        type_text(
            window,
            "drop table invoices;\ncreate table bills (id integer primary key);",
            cx,
        );
        keys(window, &["cmd-shift-enter"], cx);
    });
    run_anyway(cx, window).await;
    run_ended(cx, window).await;
    let tree = tree_shows(cx, window, "+ bills").await;
    assert!(
        !tree.iter().any(|line| line.trim() == "+ invoices"),
        "{tree:?}"
    );
}

#[gpui_kit::test]
async fn a_connection_that_fails_offers_retry_and_edit(cx: &mut TestAppContext) {
    let saved = store(&[("down", "postgres://qd@127.0.0.1:1/qd_test")]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| open_node(window, "down", cx));
    let mut tree = Vec::new();
    settle(cx, window, "the error", |window, cx| {
        tree = outline(window, cx);
        tree.get(1).is_some_and(|line| line.starts_with("error: "))
    })
    .await;
    assert_eq!(tree[0], "- down : PostgreSQL !");
    assert!(
        tree[1].starts_with("error: Could not connect: "),
        "{tree:?}"
    );
    act(cx, window, |window, cx| {
        window.click(("tree-retry", 1usize), cx);
        window.render_frame(cx);
        assert_eq!(outline(window, cx)[1], "  Connecting…");
    });
    settle(cx, window, "the error again", |window, cx| {
        outline(window, cx)
            .get(1)
            .is_some_and(|line| line.starts_with("error: "))
    })
    .await;
    act(cx, window, |window, cx| {
        window.click(("tree-edit", 1usize), cx);
    });
    act(cx, window, |window, _| {
        assert!(shows(window, "connection-dialog"));
    });
}

/// Needs the PostgreSQL of `docker/compose.yml`.
#[gpui_kit::test]
async fn postgres_shares_the_keychain_read_of_the_tab(cx: &mut TestAppContext) {
    build(
        &postgres_url(),
        &format!(
            "drop schema if exists {NAMESPACE} cascade;
             create schema {NAMESPACE};
             create table {NAMESPACE}.\"Odd Name\" (id integer primary key, note text);
             insert into {NAMESPACE}.\"Odd Name\" values (1, 'a'), (2, 'b');
             create view {NAMESPACE}.v as select id from {NAMESPACE}.\"Odd Name\";"
        ),
    );
    let (saved, counting, connection) = saved_with_password("pg", &postgres_url());
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, "select 1;", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "1 row").await;
    settle(cx, window, "the metadata connection", |_, cx| {
        Catalogs::get(connection.id, cx).is_some_and(|metadata| metadata.is_connected())
    })
    .await;
    assert_eq!(counting.reads.load(Ordering::SeqCst), 1);

    act(cx, window, |window, cx| {
        open_node(window, "pg", cx);
        assert!(
            !outline(window, cx)
                .iter()
                .any(|line| line.contains("Connecting")),
            "{:?}",
            outline(window, cx)
        );
    });
    let tree = tree_shows(cx, window, "+ qd_desktop_tree").await;
    assert!(
        tree.contains(&"  - public (default)".to_owned()),
        "{tree:#?}"
    );
    assert_eq!(counting.reads.load(Ordering::SeqCst), 1);

    act(cx, window, |window, cx| {
        open_node(window, "qd_desktop_tree", cx)
    });
    tree_shows(cx, window, "+ Odd Name").await;
    act(cx, window, |window, cx| {
        let odd = node(window, cx, "Odd Name");
        window.click(odd, cx);
        keys(window, &["cmd-c", "enter"], cx);
    });
    assert_eq!(clipboard(cx), "qd_desktop_tree.\"Odd Name\"");
    label_starting(cx, window, "result-rows", "2 rows").await;
    act(cx, window, |window, _| {
        assert_eq!(tabs(window).last().map(String::as_str), Some("Odd Name"));
    });
    // The table tab runs on a session of its own, which reads the password too.
    assert_eq!(counting.reads.load(Ordering::SeqCst), 2);

    // Refresh reads a dropped table out of the tree.
    build(&postgres_url(), &format!("drop view {NAMESPACE}.v;"));
    act(cx, window, |window, cx| {
        let schema = node(window, cx, "qd_desktop_tree");
        window.click(schema, cx);
        keys(window, &["cmd-r"], cx);
    });
    settle(cx, window, "the view to go", |window, cx| {
        let tree = outline(window, cx);
        tree.iter().any(|line| line.trim() == "+ Odd Name")
            && !tree.iter().any(|line| line.trim().starts_with("+ Views"))
    })
    .await;
    assert_eq!(counting.reads.load(Ordering::SeqCst), 2);
}

/// Made for the Columns branch, so the other PostgreSQL tests' drops never reach it.
const COLUMNS: &str = "qd_desktop_columns";

/// PostgreSQL allows a table with no columns, which still shows Columns 0; Refresh on Columns reads
/// the table again and keeps the branch open.
#[gpui_kit::test]
async fn postgres_columns_counts_none_and_refreshes(cx: &mut TestAppContext) {
    build(
        &postgres_url(),
        &format!(
            "drop schema if exists {COLUMNS} cascade;
             create schema {COLUMNS};
             create table {COLUMNS}.bare ();
             create table {COLUMNS}.items (id integer primary key, name text);"
        ),
    );
    let (saved, _, _) = saved_with_password("pg", &postgres_url());
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| open_node(window, "pg", cx));
    tree_shows(cx, window, &format!("+ {COLUMNS}")).await;
    act(cx, window, |window, cx| open_node(window, COLUMNS, cx));
    tree_shows(cx, window, "+ bare").await;
    act(cx, window, |window, cx| open_node(window, "bare", cx));
    let tree = tree_shows(cx, window, "+ Columns (0)").await;
    let at = tree
        .iter()
        .position(|line| line.trim() == "- bare")
        .unwrap();
    assert_eq!(
        tree[at + 1..at + 3],
        ["        + Columns (0)", "      + items"],
        "no other part: {tree:#?}"
    );
    act(cx, window, |window, cx| {
        open_node(window, "Columns", cx);
        let tree = outline(window, cx);
        assert_eq!(
            tree[at + 1..at + 3],
            ["        - Columns (0)", "      + items"]
        );
    });

    build(
        &postgres_url(),
        &format!("alter table {COLUMNS}.bare add column note text;"),
    );
    act(cx, window, |window, cx| {
        let columns = node(window, cx, "Columns");
        window.right_click(columns, cx);
        window.render_frame(cx);
        assert!(!shows(window, "menu-copy-name"));
        window.click("menu-refresh", cx);
    });
    let tree = tree_shows(cx, window, "- Columns (1)").await;
    assert_eq!(
        tree[at + 1..at + 4],
        [
            "        - Columns (1)",
            "          note : text",
            "      + items",
        ]
    );
}

/// Needs the MySQL 8.4 of `docker/compose.yml`; `qd` may not create databases, so `root` builds
/// the tables.
#[gpui_kit::test]
async fn mysql_reads_tables_and_the_ddl(cx: &mut TestAppContext) {
    let root_url = std::env::var("QD_TEST_MYSQL_ROOT_URL").unwrap_or_else(|_| {
        "mysql://root:qd_test@127.0.0.1:53306/qd_test?get_server_public_key=on".to_owned()
    });
    build(
        &root_url,
        &format!(
            "drop database if exists {NAMESPACE};
             create database {NAMESPACE};
             grant all on {NAMESPACE}.* to 'qd'@'%';
             create table {NAMESPACE}.orders (
               id int not null primary key,
               code varchar(20) not null unique,
               note text) comment 'one per checkout';"
        ),
    );
    let (saved, _, _) = saved_with_password("my", &mysql_url());
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| open_node(window, "my", cx));
    let tree = tree_shows(cx, window, "+ qd_desktop_tree").await;
    assert!(
        tree.contains(&"  - qd_test (default)".to_owned()),
        "{tree:#?}"
    );
    act(cx, window, |window, cx| {
        open_node(window, "qd_desktop_tree", cx)
    });
    tree_shows(cx, window, "+ orders").await;
    act(cx, window, |window, cx| open_node(window, "orders", cx));
    let tree = tree_shows(cx, window, "+ Indexes (2)").await;
    let at = tree
        .iter()
        .position(|line| line.trim() == "- orders")
        .unwrap();
    assert_eq!(
        tree[at + 1..at + 4]
            .iter()
            .map(|line| line.trim())
            .collect::<Vec<_>>(),
        ["+ Columns (3)", "+ Constraints (2)", "+ Indexes (2)"]
    );
    act(cx, window, |window, cx| {
        open_node(window, "Columns", cx);
        let tree = outline(window, cx);
        assert_eq!(
            tree[at + 1..at + 5],
            [
                "        - Columns (3)",
                "          id : int",
                "          code : varchar(20)",
                "          note : text",
            ]
        );
    });

    // View DDL: the table tab at the DDL of Properties; Read Again reads it again.
    act(cx, window, |window, cx| {
        let orders = node(window, cx, "orders");
        window.right_click(orders, cx);
        window.render_frame(cx);
        window.click("menu-view-ddl", cx);
    });
    label_starting(cx, window, "properties-read-at", "Read at ").await;
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window).last().map(String::as_str), Some("orders"));
        assert_eq!(window.find("part-ddl").selected(), Some(true));
        let text = editor_text(window, cx);
        assert!(text.starts_with("CREATE TABLE `orders` ("), "{text}");
        assert!(text.contains("COMMENT='one per checkout'"), "{text}");
        window.click("read-again", cx);
        window.render_frame(cx);
        assert_eq!(window.find("read-again").disabled(), Some(true));
    });
    settle(cx, window, "the read again", |window, _| {
        window.find("read-again").disabled() != Some(true)
    })
    .await;
    act(cx, window, |window, cx| {
        assert!(editor_text(window, cx).starts_with("CREATE TABLE `orders` ("));
    });
}

/// Made for the six parts of a table.
const PARTS: &str = "qd_desktop_parts";

/// The six parts under a PostgreSQL table, in their order, with what each row says; Open <table> of
/// a foreign key, Copy Name of an index and of a reference.
#[gpui_kit::test]
async fn postgres_shows_the_six_parts_of_a_table(cx: &mut TestAppContext) {
    build(
        &postgres_url(),
        &format!(
            "drop schema if exists {PARTS} cascade;
             create schema {PARTS};
             create table {PARTS}.customers (id integer primary key, email text not null unique);
             create table {PARTS}.orders (
               id integer primary key,
               customer_id integer not null references {PARTS}.customers (id) on delete restrict,
               status text not null check (status in ('new', 'paid')),
               note text);
             create table {PARTS}.order_items (
               order_id integer references {PARTS}.orders (id) on delete cascade,
               line integer);
             create index orders_note_idx on {PARTS}.orders (note) where note is not null;
             create function {PARTS}.touch() returns trigger language plpgsql
               as $$ begin return new; end $$;
             create trigger orders_touch before update on {PARTS}.orders
               for each row execute function {PARTS}.touch();
             create trigger orders_audit after insert or update or delete on {PARTS}.orders
               for each row execute function {PARTS}.touch();
             alter table {PARTS}.orders disable trigger orders_audit;
             insert into {PARTS}.customers values (1, 'a@example.com'), (2, 'b@example.com');"
        ),
    );
    let (saved, _, _) = saved_with_password("pg", &postgres_url());
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| open_node(window, "pg", cx));
    tree_shows(cx, window, &format!("+ {PARTS}")).await;
    act(cx, window, |window, cx| open_node(window, PARTS, cx));
    tree_shows(cx, window, "+ orders").await;
    act(cx, window, |window, cx| open_node(window, "orders", cx));
    tree_shows(cx, window, "+ References (1)").await;
    let tree = tree_shows(cx, window, "+ Triggers (2)").await;
    let at = tree
        .iter()
        .position(|line| line.trim() == "- orders")
        .unwrap();
    assert_eq!(
        tree[at + 1..at + 7]
            .iter()
            .map(|line| line.trim())
            .collect::<Vec<_>>(),
        [
            "+ Columns (4)",
            "+ Constraints (2)",
            "+ Foreign Keys (1)",
            "+ References (1)",
            "+ Indexes (2)",
            "+ Triggers (2)",
        ]
    );
    act(cx, window, |window, cx| {
        // From the bottom up, so each part is still on screen when its arrow is clicked.
        for part in [
            "Triggers",
            "Indexes",
            "References",
            "Foreign Keys",
            "Constraints",
        ] {
            open_node(window, part, cx);
        }
        let tree = outline(window, cx);
        assert_eq!(
            tree[at + 2..at + 15]
                .iter()
                .map(|line| line.trim())
                .collect::<Vec<_>>(),
            [
                "- Constraints (2)",
                "orders_pkey : primary · id",
                "orders_status_check : check",
                "- Foreign Keys (1)",
                "orders_customer_id_fkey : → customers",
                "- References (1)",
                "order_items : order_id",
                "- Indexes (2)",
                "orders_pkey : primary · btree · id",
                "orders_note_idx : btree · note",
                "- Triggers (2)",
                "orders_audit : after insert, update, delete · disabled ~",
                "orders_touch : before update",
            ]
        );
    });

    // Copy Name of an index, and of a reference: the table that points here.
    act(cx, window, |window, cx| {
        let index = item(window, cx, "orders_note_idx");
        window.click(index, cx);
        keys(window, &["cmd-c"], cx);
    });
    assert_eq!(clipboard(cx), "orders_note_idx");
    act(cx, window, |window, cx| {
        let reference = item(window, cx, "order_items");
        window.right_click(reference, cx);
        window.render_frame(cx);
        assert_eq!(label(window, "menu-open-other"), "Open order_items");
        window.click("menu-copy-name", cx);
    });
    assert_eq!(clipboard(cx), format!("{PARTS}.order_items"));

    // The table's menu: Open Table, Open Properties, Select Rows, View DDL.
    act(cx, window, |window, cx| {
        let orders = node(window, cx, "orders");
        window.right_click(orders, cx);
        window.render_frame(cx);
        for item in [
            "menu-open-table",
            "menu-open-properties",
            "menu-select-rows",
            "menu-view-ddl",
            "menu-copy-name",
            "menu-import-csv",
            "menu-refresh",
        ] {
            assert!(shows(window, item), "{item}");
        }
        keys(window, &["escape"], cx);
    });

    // A row's whole text waits under the pointer, and steps aside for the row's menu.
    act(cx, window, |window, cx| {
        let key = item(window, cx, "orders_customer_id_fkey");
        window.hover(key, cx);
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "tree-tip"),
            "orders_customer_id_fkey: customer_id → customers (id) · on delete restrict"
        );
    });

    // Open <table> of a foreign key: the table tab of the table it points to, at Data.
    // The pointer comes from elsewhere, so the tooltip's wait starts with the click.
    act(cx, window, |window, cx| window.hover("new-tab", cx));
    act(cx, window, |window, cx| {
        let key = item(window, cx, "orders_customer_id_fkey");
        window.right_click(key, cx);
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    act(cx, window, |window, cx| {
        assert!(!shows(window, "tree-tip"), "the tooltip covers the menu");
        assert_eq!(label(window, "menu-open-other"), "Open customers");
        window.click("menu-open-other", cx);
    });
    label_starting(cx, window, "result-rows", "2 rows").await;
    act(cx, window, |window, _| {
        assert_eq!(tabs(window).last().map(String::as_str), Some("customers"));
        assert_eq!(window.find("page-data").selected(), Some(true));
    });
}

/// Made for the triggers MySQL keeps from an account.
const LOCKS: &str = "qd_desktop_locks";
const READER: &str = "qd_desktop_reader";

/// An account with `SELECT` alone sees a lock for the triggers of a table that has one, and why;
/// the account with `TRIGGER` sees the trigger.
#[gpui_kit::test]
async fn mysql_triggers_kept_from_an_account_show_a_lock(cx: &mut TestAppContext) {
    let root_url = std::env::var("QD_TEST_MYSQL_ROOT_URL").unwrap_or_else(|_| {
        "mysql://root:qd_test@127.0.0.1:53306/qd_test?get_server_public_key=on".to_owned()
    });
    build(
        &root_url,
        &format!(
            "drop database if exists {LOCKS};
             create database {LOCKS};
             grant all on {LOCKS}.* to 'qd'@'%';
             create table {LOCKS}.customers (id int primary key);
             create trigger {LOCKS}.customers_touch before insert on {LOCKS}.customers
               for each row set new.id = new.id;
             drop user if exists '{READER}'@'%';
             create user '{READER}'@'%' identified by '{READER}';
             grant select on {LOCKS}.* to '{READER}'@'%';"
        ),
    );
    let (saved, _, _) = saved_with_password("my", &mysql_url());
    let (mut reader, _) = ConnectionConfig::from_url(&mysql_url()).unwrap();
    reader.user = Some(READER.to_owned());
    reader.database = Some(LOCKS.to_owned());
    reader
        .options
        .insert("get_server_public_key".to_owned(), "on".to_owned());
    saved
        .store
        .add(
            "my reader",
            &reader,
            AddOptions::default(),
            Some(&SecretString::from(READER)),
            Prompt::Never,
        )
        .unwrap();
    let window = open(cx, &saved);
    settle(cx, window, "the rows", |window, _| {
        window.try_find(row(1)).is_some()
    })
    .await;

    act(cx, window, |window, cx| open_node(window, "my reader", cx));
    tree_shows(cx, window, &format!("- {LOCKS} (default)")).await;
    tree_shows(cx, window, "+ customers").await;
    act(cx, window, |window, cx| open_node(window, "customers", cx));
    tree_shows(cx, window, "+ Triggers (locked)").await;
    act(cx, window, |window, cx| open_node(window, "Triggers", cx));
    let tree = tree_shows(cx, window, "- Triggers (locked)").await;
    let at = tree
        .iter()
        .position(|line| line.trim() == "- Triggers (locked)")
        .unwrap();
    assert_eq!(
        tree[at + 1].trim(),
        "message: MySQL lists triggers only to accounts with the TRIGGER privilege on customers. \
         This account does not have it."
    );
    act(cx, window, |window, cx| {
        let reader = node(window, cx, "my reader");
        window.click(reader, cx);
        keys(window, &["left"], cx);
        open_node(window, "my", cx);
    });
    tree_shows(cx, window, &format!("+ {LOCKS}")).await;
    act(cx, window, |window, cx| open_node(window, LOCKS, cx));
    tree_shows(cx, window, "+ customers").await;
    act(cx, window, |window, cx| open_node(window, "customers", cx));
    tree_shows(cx, window, "+ Triggers (1)").await;
    act(cx, window, |window, cx| {
        open_node(window, "Triggers", cx);
        assert!(
            outline(window, cx)
                .iter()
                .any(|line| line.trim() == "customers_touch : before insert"),
            "{:#?}",
            outline(window, cx)
        );
    });
}

/// Made for the tests of a busy tab.
const BUSY: &str = "qd_desktop_busy";

const BUSY_TABLES: &str = "create table {ns}customers (id integer primary key, email text);
     create table {ns}orders (id integer primary key, note text);";

/// The tree and the suggestions read through a connection of their own, so a statement that keeps
/// the tab's session busy holds neither. The slow statement is the tab's first run, which also
/// opens the names' connection. `namespace` is where the tables are, `None` when that is the
/// default one, open on its own.
async fn names_answer_while_the_tab_runs(
    cx: &mut TestAppContext,
    saved: &Saved,
    connection: &str,
    namespace: Option<&str>,
    slow: &str,
) {
    let window = open(cx, saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, slow, cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-note", "Waiting for the first rows.").await;

    let prefix = namespace
        .map(|namespace| format!("{namespace}."))
        .unwrap_or_default();
    act(cx, window, |window, cx| {
        type_text(window, &format!("\nselect * from {prefix}"), cx);
        type_text(window, "o", cx);
    });
    let tables = suggests(cx, window, "orders").await;
    assert_eq!(tables, ["orders", "customers"]);
    act(cx, window, |window, cx| {
        keys(window, &["escape"], cx);
        type_text(window, "rders o where o", cx);
        type_text(window, ".", cx);
    });
    let columns = suggests(cx, window, "id").await;
    assert_eq!(columns, ["id", "note"]);
    act(cx, window, |window, cx| keys(window, &["escape"], cx));

    act(cx, window, |window, cx| open_node(window, connection, cx));
    if let Some(namespace) = namespace {
        tree_shows(cx, window, &format!("+ {namespace}")).await;
        act(cx, window, |window, cx| open_node(window, namespace, cx));
    }
    tree_shows(cx, window, "+ customers").await;
    act(cx, window, |window, cx| open_node(window, "customers", cx));
    tree_shows(cx, window, "+ Columns (2)").await;
    act(cx, window, |window, cx| open_node(window, "Columns", cx));
    // SQLite gives the type in capitals.
    settle(cx, window, "the columns of customers", |window, cx| {
        outline(window, cx)
            .iter()
            .any(|line| line.trim().eq_ignore_ascii_case("email : text"))
    })
    .await;

    act(cx, window, |window, cx| {
        assert_eq!(label(window, "result-note"), "Waiting for the first rows.");
        keys(window, &["cmd-."], cx);
    });
    run_ended(cx, window).await;
    act(cx, window, |window, _| {
        let text = label(window, "result-message");
        assert!(text.starts_with("Cancelled after "), "{text}");
    });
}

#[gpui_kit::test]
async fn postgres_names_answer_while_the_tab_runs(cx: &mut TestAppContext) {
    let tables = BUSY_TABLES.replace("{ns}", &format!("{BUSY}."));
    build(
        &postgres_url(),
        &format!("drop schema if exists {BUSY} cascade; create schema {BUSY}; {tables}"),
    );
    let (saved, _, _) = saved_with_password("pg", &postgres_url());
    names_answer_while_the_tab_runs(cx, &saved, "pg", Some(BUSY), "select pg_sleep(30);").await;
}

/// `qd` may not create databases, so `root` builds the tables.
fn mysql_busy(root_url: &str) {
    let tables = BUSY_TABLES.replace("{ns}", &format!("{BUSY}."));
    build(
        root_url,
        &format!(
            "drop database if exists {BUSY};
             create database {BUSY};
             grant all on {BUSY}.* to 'qd'@'%';
             {tables}"
        ),
    );
}

#[gpui_kit::test]
async fn mysql_names_answer_while_the_tab_runs(cx: &mut TestAppContext) {
    mysql_busy(
        &std::env::var("QD_TEST_MYSQL_ROOT_URL").unwrap_or_else(|_| {
            "mysql://root:qd_test@127.0.0.1:53306/qd_test?get_server_public_key=on".to_owned()
        }),
    );
    let (saved, _, _) = saved_with_password("my", &mysql_url());
    names_answer_while_the_tab_runs(cx, &saved, "my", Some(BUSY), "select sleep(30);").await;
}

#[gpui_kit::test]
async fn mariadb_names_answer_while_the_tab_runs(cx: &mut TestAppContext) {
    mysql_busy(
        &std::env::var("QD_TEST_MARIADB_ROOT_URL")
            .unwrap_or_else(|_| "mysql://root:qd_test@127.0.0.1:53307/qd_test".to_owned()),
    );
    let url = std::env::var("QD_TEST_MARIADB_URL")
        .unwrap_or_else(|_| "mysql://qd:qd_test@127.0.0.1:53307/qd_test".to_owned());
    let (saved, _, _) = saved_with_password("maria", &url);
    names_answer_while_the_tab_runs(cx, &saved, "maria", Some(BUSY), "select sleep(30);").await;
}

/// The tab's statement never ends on its own; the names read the same file meanwhile.
#[gpui_kit::test]
async fn sqlite_names_answer_while_the_tab_runs(cx: &mut TestAppContext) {
    let path = sqlite_file("busy.db");
    let url = format!("sqlite://{}", path.display());
    build(&url, &BUSY_TABLES.replace("{ns}", ""));
    let saved = store(&[("lite", &url)]);
    let slow = "with recursive c(n) as (select 1 union all select n + 1 from c)\n\
                select count(*) from c;";
    names_answer_while_the_tab_runs(cx, &saved, "lite", None, slow).await;
}

/// The size the first row named `name` shows, and its tooltip; `None` for a row without one.
fn size_of(window: &Window, cx: &App, name: &str) -> Option<(String, String)> {
    let rows = rows(window, cx);
    let note = rows
        .iter()
        .find_map(|row| match &row.line {
            Line::Node {
                name: shown, note, ..
            } if &**shown == name => Some(note),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no row {name:?} in {:#?}", outline(window, cx)));
    match note {
        Note::Size { text, tip } => Some((text.to_string(), tip.to_string())),
        _ => None,
    }
}

async fn sized(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) -> (String, String) {
    let mut size = None;
    settle(cx, window, &format!("the size of {name}"), |window, cx| {
        size = size_of(window, cx, name);
        size.is_some()
    })
    .await;
    size.unwrap()
}

/// What the Properties of the table tab shown says of its size: `… in all: …`.
async fn properties_size(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    let mut facts = String::new();
    settle(cx, window, "the size in Properties", |window, _| {
        facts = window
            .try_find("properties-facts")
            .map(|_| label(window, "properties-facts"))
            .unwrap_or_default();
        facts.contains(" in all: ")
    })
    .await;
    facts
        .split(" · ")
        .find(|fact| fact.contains(" in all: "))
        .unwrap()
        .to_owned()
}

/// A SQLite file whose tables sort one way by name and another by size: `big` holds 2,000 rows
/// and an index, `alpha` one row, `zeta` none, and the view `v` has no size.
fn sized_file() -> std::path::PathBuf {
    let path = sqlite_file("sized.db");
    build(
        &format!("sqlite://{}", path.display()),
        "create table alpha (id integer primary key, note text);
         insert into alpha values (1, 'one');
         create table big (id integer primary key, note text);
         create index big_note on big (note);
         with recursive n(i) as (select 1 union all select i + 1 from n where i < 2000)
           insert into big select i, printf('%080d', i) from n;
         create table zeta (id integer primary key);
         create view v as select id from big;",
    );
    path
}

/// A number cut to `32…` could be KB or MB: on a narrowing sidebar a table's size shows whole until
/// the row has no room for it, then goes.
#[gpui_kit::test]
async fn a_size_shows_whole_or_not_at_all(cx: &mut TestAppContext) {
    let path = sized_file();
    let saved = store(&[("shop", &format!("sqlite://{}", path.display()))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| open_node(window, "shop", cx));
    tree_shows(cx, window, "+ zeta").await;
    sized(cx, window, "big").await;

    let big = |window: &Window, cx: &App| -> Option<f32> {
        let ix = rows(window, cx)
            .iter()
            .position(|row| matches!(&row.line, Line::Node { name, .. } if &**name == "big"))
            .unwrap();
        let row = window.find(("tree-row", ix)).bounds();
        let note = window.find(("tree-note", ix)).bounds();
        let shown = note.top() >= row.top() && note.bottom() <= row.bottom();
        shown.then(|| f32::from(note.size.width))
    };
    let mut full = None;
    let mut widths = Vec::new();
    for to in (160..=400).rev().step_by(4) {
        act(cx, window, |window, cx| {
            let grab = window.find("sidebar-splitter").bounds().center();
            window.drag(grab, point(px(to as f32), grab.y), cx);
        });
        act(cx, window, |window, cx| {
            let width = big(window, cx);
            full = full.or(width);
            widths.push((to, width));
        });
    }
    let full = full.expect("the size shows on a wide sidebar");
    assert!(
        widths
            .iter()
            .all(|(_, width)| width.is_none_or(|width| (width - full).abs() < 0.5)),
        "{full}: {widths:?}"
    );
    assert!(widths.last().unwrap().1.is_none(), "{widths:?}");
}

/// Names first, then the size of each table, none for the view; the tooltip and Properties say the
/// same; Sort by Size orders every connection's tables, ties by name, and Sort by Name puts them
/// back; Properties read later bring the tree their number.
#[gpui_kit::test]
async fn sqlite_tables_show_their_size_and_sort_by_it(cx: &mut TestAppContext) {
    let path = sized_file();
    let url = format!("sqlite://{}", path.display());
    let saved = store(&[("shop", &url), ("twin", &url)]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| open_node(window, "shop", cx));
    tree_shows(cx, window, "+ zeta").await;
    let (big, tip) = sized(cx, window, "big").await;
    assert!(big.ends_with(" KB"), "{big}");
    assert!(tip.starts_with(&format!("{big} in all: ")), "{tip}");
    assert!(tip.ends_with(" indexes"), "{tip}");
    act(cx, window, |window, cx| {
        assert_eq!(
            size_of(window, cx, "alpha"),
            Some(("4 KB".into(), "4 KB in all: 4 KB data, 0 B indexes".into()))
        );
        assert_eq!(size_of(window, cx, "zeta").unwrap().0, "4 KB");
        open_node(window, "Views", cx);
        assert_eq!(size_of(window, cx, "v"), None);
        assert_eq!(
            outline(window, cx),
            [
                "- shop : SQLite",
                "  - main (default)",
                "    - Tables (3)",
                "      + alpha",
                "      + big",
                "      + zeta",
                "    - Views (1)",
                "      + v",
                "+ twin : SQLite",
            ]
        );
    });

    // The tooltip of the number, on the number.
    act(cx, window, |window, cx| {
        let ix = rows(window, cx)
            .iter()
            .position(|row| matches!(&row.line, Line::Node { name, .. } if &**name == "big"))
            .unwrap();
        window.hover(("tree-note", ix), cx);
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    act(cx, window, |window, _| {
        assert_eq!(label(window, "tree-size-tip"), tip);
    });

    // Sort by Size, from the menu of Tables; the menu marks the order in use.
    act(cx, window, |window, cx| {
        let tables = node(window, cx, "Tables");
        window.right_click(tables, cx);
        window.render_frame(cx);
        assert_eq!(window.find("menu-sort-by-name").selected(), Some(true));
        assert_eq!(window.find("menu-sort-by-size").selected(), Some(false));
        window.click("menu-sort-by-size", cx);
        window.render_frame(cx);
        assert_eq!(
            outline(window, cx)[3..6],
            ["      + big", "      + alpha", "      + zeta"]
        );
        assert_eq!(
            qd_desktop::settings::get(cx).table_order,
            qd_desktop::tree::TableOrder::Size
        );
        open_node(window, "twin", cx);
    });
    // Every connection's Tables: the twin's sort once its sizes are read.
    sized(cx, window, "big").await;
    settle(cx, window, "the twin's sizes", |window, cx| {
        let tree = outline(window, cx);
        tree.len() > 13 && tree[11..14] == ["      + big", "      + alpha", "      + zeta"]
    })
    .await;

    // Rows written outside the app: the tree keeps its number until Properties reads the table
    // again, and then shows Properties' number, in its place by size.
    build(
        &url,
        "with recursive n(i) as (select 1 union all select i + 1 from n where i < 5000)
           insert into alpha select i + 1, printf('%0200d', i) from n;",
    );
    act(cx, window, |window, cx| {
        assert_eq!(size_of(window, cx, "alpha").unwrap().0, "4 KB");
        let alpha = node(window, cx, "alpha");
        window.right_click(alpha, cx);
        window.render_frame(cx);
        window.click("menu-open-properties", cx);
    });
    let shown = properties_size(cx, window).await;
    let mut tree = Vec::new();
    settle(cx, window, "the new size of alpha", |window, cx| {
        tree = outline(window, cx);
        size_of(window, cx, "alpha").is_some_and(|(_, tip)| tip == shown)
    })
    .await;
    assert_eq!(
        tree[3..6],
        ["      + alpha", "      + big", "      + zeta"],
        "{shown}"
    );

    act(cx, window, |window, cx| {
        let tables = node(window, cx, "Tables");
        window.right_click(tables, cx);
        window.render_frame(cx);
        assert_eq!(window.find("menu-sort-by-size").selected(), Some(true));
        window.click("menu-sort-by-name", cx);
        window.render_frame(cx);
        let tree = outline(window, cx);
        assert_eq!(tree[3..6], ["      + alpha", "      + big", "      + zeta"]);
        assert_eq!(
            tree[11..14],
            ["      + alpha", "      + big", "      + zeta"]
        );
    });
}

/// Made for the sizes in the tree: another session locks their tables.
const SIZES: &str = "qd_desktop_sizes";
const SIZES_FAILED: &str = "qd_desktop_sizes_failed";

/// A session of its own, outside the app, that runs `sql` and keeps what it took, such as a lock,
/// until dropped; then it rolls back.
struct Holding {
    release: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Holding {
    fn start(url: &str, sql: &str) -> Self {
        let (url, sql) = (url.to_owned(), sql.to_owned());
        let (held, ready) = std::sync::mpsc::channel();
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let thread = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let engine = Engine::with_default_drivers(Settings::default());
                let (config, password) = ConnectionConfig::from_url(&url).unwrap();
                let session = engine
                    .open(
                        &config,
                        &Secrets::database(password),
                        engine.session_options(),
                    )
                    .await
                    .unwrap();
                let run = |text: String| {
                    let session = &session;
                    async move {
                        let mut run = session.run(&text).await.unwrap();
                        run.load_all();
                        assert_eq!(run.finished().await.state, RunState::Done, "{text}");
                    }
                };
                for statement in qd_sql::split(&sql, config.kind.sql().unwrap()) {
                    run(statement.text(&sql).to_owned()).await;
                }
                held.send(()).unwrap();
                let _ = released.await;
                run("rollback".to_owned()).await;
                let _ = session.close().await;
            });
        });
        ready.recv().expect("the locks are taken");
        Self {
            release: Some(release),
            thread: Some(thread),
        }
    }
}

impl Drop for Holding {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            let _ = release.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A table another session locks has no number while the others have theirs; a materialized view
/// has one, a view none. A read that waits on a lock it cannot see coming, on the index of a
/// partition, gives up after a second: no number at all, and no error in the tree. Refresh of the
/// schema reads them again once the locks are gone, even when a read it replaced fails after it.
#[gpui_kit::test]
async fn postgres_sizes_leave_out_what_is_locked_and_fail_quietly(cx: &mut TestAppContext) {
    build(
        &postgres_url(),
        &format!(
            "drop schema if exists {SIZES} cascade;
             drop schema if exists {SIZES_FAILED} cascade;
             create schema {SIZES};
             create table {SIZES}.free (id integer primary key, note text);
             insert into {SIZES}.free select n, repeat('x', 100) from generate_series(1, 2000) n;
             create table {SIZES}.held (id integer primary key);
             create view {SIZES}.v as select id from {SIZES}.free;
             create materialized view {SIZES}.mv as select id from {SIZES}.free;
             create schema {SIZES_FAILED};
             create table {SIZES_FAILED}.parted (id integer primary key) partition by range (id);
             create table {SIZES_FAILED}.parted_1 partition of {SIZES_FAILED}.parted
               for values from (0) to (10);
             create table {SIZES_FAILED}.other (id integer primary key);"
        ),
    );
    let holding = Holding::start(
        &postgres_url(),
        &format!("begin; lock table {SIZES}.held; reindex index {SIZES_FAILED}.parted_1_pkey;"),
    );
    let (saved, _, connection) = saved_with_password("pg", &postgres_url());
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| open_node(window, "pg", cx));
    tree_shows(cx, window, &format!("+ {SIZES_FAILED}")).await;
    act(cx, window, |window, cx| {
        open_node(window, SIZES, cx);
        open_node(window, SIZES_FAILED, cx);
    });
    tree_shows(cx, window, "+ parted").await;
    act(cx, window, |window, cx| open_node(window, "Views", cx));
    sized(cx, window, "free").await;
    sized(cx, window, "mv").await;
    let failed = |cx: &App| {
        Catalogs::get(connection.id, cx).is_some_and(|metadata| {
            matches!(metadata.snapshot().sizes(SIZES_FAILED), Load::Failed(_))
        })
    };
    settle(cx, window, "the read that waits on the lock", |_, cx| {
        failed(cx)
    })
    .await;
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert_eq!(size_of(window, cx, "held"), None);
        assert_eq!(size_of(window, cx, "v"), None);
        assert_eq!(size_of(window, cx, "parted"), None);
        assert_eq!(size_of(window, cx, "other"), None);
        let errors: Vec<String> = outline(window, cx)
            .into_iter()
            .filter(|line| line.contains("error") || line.ends_with('!'))
            .collect();
        assert!(errors.is_empty(), "{errors:?}");
    });

    // Refresh while the lock stays: the schema is read again and its sizes fail again. Their
    // answer comes back after the next Refresh, which must not take it for its own.
    let refresh = |cx: &mut TestAppContext, schema: &str| {
        act(cx, window, |window, cx| {
            let namespace = node(window, cx, schema);
            window.right_click(namespace, cx);
            window.render_frame(cx);
            window.click("menu-refresh", cx);
        });
    };
    refresh(cx, SIZES_FAILED);
    settle(cx, window, "the second read of the sizes", |_, cx| {
        Catalogs::get(connection.id, cx).is_some_and(|metadata| {
            matches!(metadata.snapshot().sizes(SIZES_FAILED), Load::Loading)
        })
    })
    .await;
    // No await here: the tree gets the failure only after the Refresh below.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !cx.update(|cx| failed(cx)) {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the second failure"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(holding);
    refresh(cx, SIZES);
    refresh(cx, SIZES_FAILED);
    sized(cx, window, "held").await;
    sized(cx, window, "parted").await;
    sized(cx, window, "other").await;
}
