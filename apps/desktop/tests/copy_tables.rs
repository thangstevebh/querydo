//! Copy Tables: where it opens from, the connections it copies into and those it refuses, what the
//! check says of each table, the check again on Copy, the running list, the toast of a copy in the
//! background, Cancel, the question when quitting, Show in Tree and the entry of History. SQLite
//! files in the temp directory; the tests named `postgres_` need the database of
//! `docker/compose.yml`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    Action, AnyWindowHandle, AppContext as _, ElementId, TestAppContext, Window, px, size,
};
use qd_core::{ConnectionConfig, Value};
use qd_desktop::history::History;
use qd_desktop::menu_row::InWindow;
use qd_desktop::workspace::Workspaces;
use qd_desktop::{CopyTables, ExportTables, Quit};
use qd_engine::{Engine, RunState, Secrets, Settings};
use qd_store::{
    AddOptions, ConnectionId, CopyTarget, EntryKind, EnvironmentId, HistoryQuery, Prompt, Status,
    Workspace,
};

#[allow(dead_code)]
mod common;

use common::*;

const SHOP: &str = "create table customers (id integer primary key, name text not null);
     insert into customers values (1, 'Ann'), (2, 'Bo');
     create table orders (id integer primary key,
       customer_id integer references customers (id), note text, amount integer);
     insert into orders values (1, 1, 'first', 10), (2, 2, null, 20);
     create index orders_customer on orders (customer_id);
     create table payments (id integer primary key, amount integer);
     insert into payments values (1, 10);
     create table sessions (id integer primary key);
     create view paid_orders as select id from orders;";

/// `orders` there without rows and other columns, `payments` with rows.
const DEV: &str = "create table orders (id integer primary key, customer_id integer,
       amount integer, currency text default 'EUR');
     create table payments (id integer primary key, amount integer);
     insert into payments values (7, 70);";

/// Rows enough for the copy to be under way while the test looks at it.
const BIG: &str = "create table visits (id integer primary key, body text);
     insert into visits
       with recursive n(i) as (select 1 union all select i + 1 from n where i < 3000000)
       select i, 'row ' || i from n;";

struct Ends {
    saved: Saved,
    shop: String,
    dev: String,
}

/// `shop` and `dev`, SQLite files that ran `shop` and `dev`; `prod` in Production and `report`
/// read-only, which tables never go to; `pg`, of another kind of database; `bad`, a file that
/// cannot be opened.
fn ends(shop: &str, dev: &str) -> Ends {
    let (shop_url, dev_url) = (
        format!("sqlite://{}", sqlite_file("shop.sqlite").display()),
        format!("sqlite://{}", sqlite_file("dev.sqlite").display()),
    );
    build(&shop_url, shop);
    if !dev.is_empty() {
        build(&dev_url, dev);
    }
    let saved = store(&[]);
    let lite = format!("sqlite://{}", sqlite_file("other.sqlite").display());
    let add = |name: &str, url: &str, options: AddOptions| {
        let (config, password) = ConnectionConfig::from_url(url).unwrap();
        saved
            .store
            .add(name, &config, options, password.as_ref(), Prompt::Never)
            .unwrap();
    };
    add("shop", &shop_url, AddOptions::default());
    add("dev", &dev_url, AddOptions::default());
    add(
        "prod",
        &lite,
        AddOptions {
            environment: Some(EnvironmentId::PRODUCTION),
            ..AddOptions::default()
        },
    );
    add(
        "report",
        &lite,
        AddOptions {
            read_only: true,
            ..AddOptions::default()
        },
    );
    add("pg", &postgres_url(), AddOptions::default());
    add(
        "bad",
        "sqlite:///nonexistent-qd-folder/x.sqlite",
        AddOptions::default(),
    );
    Ends {
        saved,
        shop: shop_url,
        dev: dev_url,
    }
}

fn id_of(saved: &Saved, name: &str) -> ConnectionId {
    saved
        .list()
        .into_iter()
        .find(|saved| saved.name == name)
        .unwrap()
        .id
}

/// A window with a history and a workspace of its own, high enough for the whole dialog.
async fn window_on(cx: &mut TestAppContext, saved: &Saved, keep: &Path) -> AnyWindowHandle {
    start(cx, saved, Some(Workspaces::open(Some(keep.to_owned()))));
    let history = empty_dir().join("history.sqlite");
    cx.update(|cx| cx.set_global(History::open(Some(history))));
    let window = open_window(cx);
    cx.simulate_window_resize(window, size(px(1200.), px(1200.)));
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    window
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, move |window, cx| window.click(id, cx));
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    act(cx, window, |window, cx| keys(window, &[key], cx));
}

fn check<T>(cx: &mut TestAppContext, window: AnyWindowHandle, f: impl FnOnce(&Window) -> T) -> T {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        f(window)
    })
    .unwrap()
}

fn dispatch(cx: &mut TestAppContext, window: AnyWindowHandle, action: &dyn Action) {
    act(cx, window, |window, cx| {
        window.dispatch_action(action.boxed_clone(), cx)
    });
}

async fn asks(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| shows(window, id)).await;
}

async fn closed(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| !shows(window, id)).await;
}

fn disabled(window: &Window, id: impl Into<ElementId>) -> bool {
    window.find(id).disabled() == Some(true)
}

/// Opens the node at `path` and waits for `then` under it.
async fn open_to(cx: &mut TestAppContext, window: AnyWindowHandle, path: &[&str], then: &str) {
    act(cx, window, |window, cx| open_node(window, path, cx));
    tree_shows(cx, window, &[path, &[then]].concat()).await;
}

fn menu_of(cx: &mut TestAppContext, window: AnyWindowHandle, path: &[&str]) {
    act(cx, window, |window, cx| {
        let ix = place(window, cx, path);
        let id = reveal(window, ix, cx);
        window.right_click(id, cx);
        window.render_frame(cx);
    });
}

/// The rows of the dialog: `✓ customers new table`.
fn listed(window: &Window) -> Vec<String> {
    (0usize..)
        .map_while(|ix| window.try_find(("copy-row", ix)))
        .map(|found| {
            let mark = match found.checked() {
                Some(true) => "✓ ",
                _ => "",
            };
            format!("{mark}{}", found.label().unwrap_or_default())
        })
        .collect()
}

/// The lines of the running list.
fn run_lines(window: &Window) -> Vec<String> {
    (0usize..)
        .map_while(|ix| window.try_find(("copy-run-row", ix)))
        .map(|found| found.label().unwrap_or_default().to_owned())
        .collect()
}

/// Opens `shop` and Copy Tables To… of its Tables branch, and waits for the tables.
async fn open_dialog(cx: &mut TestAppContext, window: AnyWindowHandle) {
    open_to(cx, window, &["shop"], "Tables").await;
    menu_of(cx, window, &["shop", "Tables"]);
    click(cx, window, "menu-copy-tables");
    tables_listed(cx, window).await;
}

async fn tables_listed(cx: &mut TestAppContext, window: AnyWindowHandle) {
    asks(cx, window, "copy-dialog").await;
    settle(cx, window, "the tables", |window, _| {
        window.try_find(("copy-row", 0usize)).is_some()
    })
    .await;
}

/// Picks `name` in Copy to, and waits for the check.
async fn copy_to(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    click(cx, window, "copy-target");
    let ix = check(cx, window, |window| {
        (0usize..)
            .map_while(|ix| window.try_find(("copy-target-item", ix)))
            .position(|found| found.label() == Some(name))
            .unwrap_or_else(|| panic!("{name} is not offered"))
    });
    click(cx, window, ("copy-target-item", ix));
    checked(cx, window).await;
}

/// Waits for the check that runs after a change.
async fn checked(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the check", |window, _| {
        let Some(count) = window.try_find("copy-count") else {
            return false;
        };
        !count.label().unwrap_or_default().contains("checking") && !disabled(window, "copy-confirm")
            || shows(window, "copy-check-failed")
            || shows(window, "copy-has-rows")
    })
    .await;
}

fn text(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_owned(),
        Value::Int(n) => n.to_string(),
        Value::Decimal(text) | Value::Text(text) => text.clone(),
        other => format!("{other:?}"),
    }
}

/// The rows of `sql`, read outside the app, as text.
fn rows_of(url: &str, sql: &str) -> Vec<Vec<String>> {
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
        assert_eq!(status.state, RunState::Done, "{sql}: {status:?}");
        let buffer = run.buffer();
        let width = buffer.columns().len();
        let rows = buffer
            .rows(0..buffer.len())
            .iter()
            .map(|row| (0..width).map(|ix| text(&row[ix])).collect())
            .collect();
        let _ = session.close().await;
        rows
    })
}

/// The copies History holds, once written on the engine's threads.
async fn copies(cx: &mut TestAppContext, count: usize) -> Vec<qd_store::Entry> {
    cx.executor().allow_parking();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let store = cx.update(|cx| cx.global::<History>().store().unwrap());
        let found = store
            .search(&HistoryQuery {
                kinds: vec![EntryKind::Copy],
                ..HistoryQuery::default()
            })
            .unwrap();
        if found.len() == count {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {count} copies in History, there are {}",
            found.len()
        );
        std::thread::sleep(Duration::from_millis(5));
        cx.executor().timer(Duration::from_millis(10)).await;
    }
}

/// The branch's item opens the dialog with Copy to empty; the connections offered and refused; what
/// the check finds; the copy, its list, Show in Tree, History and the workspace.
#[gpui_kit::test]
async fn the_first_copy_chooses_where_and_copies(cx: &mut TestAppContext) {
    let ends = ends(SHOP, DEV);
    let keep = empty_dir();
    let window = window_on(cx, &ends.saved, &keep).await;
    open_to(cx, window, &["shop"], "Tables").await;
    menu_of(cx, window, &["shop", "Tables"]);
    check(cx, window, |window| {
        let y = |id: &'static str| f32::from(window.find(id).bounds().origin.y);
        assert!(y("menu-export-tables") < y("menu-copy-tables"));
        assert!(y("menu-copy-tables") < y("menu-refresh"));
        assert_eq!(label(window, "menu-copy-tables"), "Copy Tables To…");
    });
    click(cx, window, "menu-copy-tables");
    tables_listed(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(label(window, "copy-subtitle"), "From shop");
        assert_eq!(label(window, "copy-schema"), "main");
        assert_eq!(label(window, "copy-target"), "Choose a connection");
        assert_eq!(label(window, "copy-into"), "");
        assert_eq!(
            listed(window),
            ["✓ customers", "✓ orders", "✓ payments", "✓ sessions"],
            "only tables, no view; nothing checked yet"
        );
        assert_eq!(label(window, "copy-count"), "4 of 4 tables");
        assert_eq!(label(window, "copy-confirm"), "Copy Tables");
        assert!(disabled(window, "copy-confirm"));
    });

    click(cx, window, "copy-target");
    check(cx, window, |window| {
        let offered: Vec<String> = (0usize..)
            .map_while(|ix| window.try_find(("copy-target-item", ix)))
            .map(|found| {
                let off = if found.disabled() == Some(true) {
                    " (off)"
                } else {
                    ""
                };
                format!("{}{off}", found.label().unwrap_or_default())
            })
            .collect();
        assert_eq!(
            offered,
            ["bad", "dev", "prod (off)", "report (off)"],
            "SQLite only, without shop itself"
        );
        let described = |ix: usize| {
            window
                .find(("copy-target-item", ix))
                .description()
                .unwrap_or_default()
                .to_owned()
        };
        assert_eq!(described(2), "Tables are never copied into Production.");
        // The short label, as the toolbar shows it, not the environment's name.
        assert_eq!(label(window, ("copy-target-env", 2usize)), "Prod");
        assert_eq!(described(3), "This connection is read-only.");
        assert_eq!(
            label(window, "copy-target-note"),
            "Only SQLite connections are listed."
        );
    });
    press(cx, window, "escape");
    copy_to(cx, window, "dev").await;
    check(cx, window, |window| {
        assert_eq!(label(window, "copy-target"), "dev");
        assert_eq!(label(window, "copy-into"), "main");
        assert_eq!(
            listed(window),
            [
                "✓ customers new table",
                "✓ orders empty table · 2 columns differ",
                "payments has rows",
                "✓ sessions new table"
            ]
        );
        assert_eq!(label(window, "copy-count"), "3 of 4 tables");
        assert_eq!(
            label(window, "copy-has-rows"),
            "payments has rows in dev. querydo copies only into tables that are new or empty. \
             To copy it, delete its rows there or drop it first."
        );
        assert_eq!(
            label(window, "copy-differ"),
            "orders has other columns in dev: note is not there, so its values stay behind; \
             currency is only there and takes its default."
        );
        assert_eq!(
            window
                .find(("copy-row", 1usize))
                .description()
                .unwrap_or_default(),
            "note is not there, so its values stay behind; currency is only there and takes \
             its default."
        );
        assert_eq!(
            label(window, "copy-own-moment"),
            "Each table is read on its own, one at a time. Rows written while the copy runs \
             can make the tables disagree: one may refer to rows another does not have.",
            "into SQLite, one table at a time"
        );
        assert!(
            !shows(window, "copy-missing-keys"),
            "SQLite keeps no keys apart"
        );
        assert_eq!(label(window, "copy-confirm"), "Copy 3 Tables");
    });
    // A table that has rows is not ticked by a click.
    click(cx, window, ("copy-row", 2usize));
    check(cx, window, |window| {
        assert_eq!(listed(window)[2], "payments has rows");
    });

    press(cx, window, "enter");
    asks(cx, window, "copy-run").await;
    settle(cx, window, "the end", |window, _| {
        label(window, "copy-run-title").starts_with("Copied")
    })
    .await;
    check(cx, window, |window| {
        assert!(!shows(window, "copy-dialog"));
        assert_eq!(
            label(window, "copy-run-title"),
            "Copied 3 tables from shop to dev"
        );
        let subtitle = label(window, "copy-run-subtitle");
        assert!(
            subtitle.starts_with("3 of 3 done · into main · in "),
            "{subtitle}"
        );
        let lines = run_lines(window);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[0].starts_with("customers 2 rows · "), "{lines:?}");
        assert!(lines[1].starts_with("orders 2 rows · "), "{lines:?}");
        assert!(lines[2].starts_with("sessions 0 rows · "), "{lines:?}");
        assert_eq!(label(window, "copy-run-hide"), "Close");
        assert!(shows(window, "copy-run-tree"));
        assert!(!shows(window, "copy-run-cancel"));
    });
    assert_eq!(
        rows_of(&ends.dev, "select id, name from customers order by id"),
        [["1", "Ann"], ["2", "Bo"]]
    );
    assert_eq!(
        rows_of(
            &ends.dev,
            "select id, customer_id, amount, currency from orders order by id"
        ),
        [["1", "1", "10", "EUR"], ["2", "2", "20", "EUR"]]
    );
    assert_eq!(
        rows_of(&ends.dev, "select id, amount from payments"),
        [["7", "70"]],
        "a table with rows is left as it was"
    );

    // Show in Tree opens the Tables branch of dev, with the new tables in it.
    click(cx, window, "copy-run-tree");
    closed(cx, window, "copy-run").await;
    tree_shows(cx, window, &["dev", "Tables", "customers"]).await;
    act(cx, window, |window, cx| {
        let sidebar = main_window(window, cx).read(cx).sidebar().read(cx);
        assert!(sidebar.focus_handle().contains_focused(window, cx));
    });

    let entries = copies(cx, 1).await;
    assert_eq!(
        entries[0].sql.as_deref(),
        Some("-- Copy 3 tables from shop (main) into main: customers, orders, sessions · 4 rows")
    );
    assert_eq!(entries[0].connection_name, "dev");
    assert_eq!(entries[0].status, Status::Ok);
    assert_eq!(entries[0].row_count, Some(4));

    let index = std::fs::read_to_string(keep.join("workspace.json")).unwrap();
    let index: serde_json::Value = serde_json::from_str(&index).unwrap();
    assert_eq!(
        index["copy"][id_of(&ends.saved, "shop").to_string()],
        serde_json::json!({
            "connection": id_of(&ends.saved, "dev").to_string(),
            "namespace": "main",
        })
    );

    press(cx, window, "cmd-y");
    asks(cx, window, "history-dialog").await;
    click(cx, window, "history-kind");
    click(cx, window, "kind-copies");
    check(cx, window, |window| {
        assert_eq!(label(window, "history-kind"), "Table Copies");
    });
    let shown = label_starting(cx, window, ("history-entry", 0usize), "-- Copy 3").await;
    assert!(shown.contains("customers, orders, sessions"), "{shown}");
}

/// A workspace folder where tables of `source` were copied into `namespace` of `target` last. With
/// no other connection of its kind, the note under the list says all of it on two lines; it was one
/// row cut with "…".
#[gpui_kit::test]
async fn the_note_of_an_empty_list_wraps(cx: &mut TestAppContext) {
    let url = format!("sqlite://{}", sqlite_file("alone.sqlite").display());
    build(&url, SHOP);
    let saved = store(&[("shop", &url)]);
    let keep = empty_dir();
    let window = window_on(cx, &saved, &keep).await;
    open_dialog(cx, window).await;
    click(cx, window, "copy-target");
    check(cx, window, |window| {
        assert!(window.try_find(("copy-target-item", 0usize)).is_none());
        assert_eq!(
            label(window, "copy-target-note"),
            "There is no other SQLite connection to copy to. Add one in the sidebar."
        );
        let note = window.find("copy-target-note").bounds();
        let picker = window.find("copy-target").bounds();
        assert!(note.size.height > picker.size.height, "{note:?}");
        assert!(note.size.width <= picker.size.width, "{note:?}");
    });
}

fn copied_into(saved: &Saved, source: &str, target: &str, namespace: &str) -> PathBuf {
    let keep = empty_dir();
    let (workspace, mut index) = Workspace::open(keep.clone()).unwrap();
    index.copy.insert(
        id_of(saved, source),
        CopyTarget {
            connection: id_of(saved, target),
            namespace: namespace.to_owned(),
        },
    );
    workspace.save_index(&index).unwrap();
    keep
}

/// The next time, the dialog starts at the connection and schema copied into last, and checks at
/// once; a table's item ticks that table only, and File › Copy Tables To… follows the tree.
#[gpui_kit::test]
async fn the_target_is_remembered(cx: &mut TestAppContext) {
    let ends = ends(SHOP, "");
    let keep = copied_into(&ends.saved, "shop", "dev", "main");
    let window = window_on(cx, &ends.saved, &keep).await;
    act(cx, window, |window, cx| {
        assert!(
            !window.is_action_available(&CopyTables, cx),
            "no connection"
        );
    });
    open_to(cx, window, &["shop"], "Tables").await;
    tree_shows(cx, window, &["shop", "Tables", "orders"]).await;
    menu_of(cx, window, &["shop", "Tables", "orders"]);
    check(cx, window, |window| {
        let y = |id: &'static str| f32::from(window.find(id).bounds().origin.y);
        assert!(y("menu-export-table") < y("menu-copy-table"));
        assert!(y("menu-copy-table") < y("menu-refresh"));
    });
    click(cx, window, "menu-copy-table");
    asks(cx, window, "copy-dialog").await;
    checked(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(label(window, "copy-target"), "dev");
        assert_eq!(label(window, "copy-into"), "main");
        assert_eq!(
            listed(window),
            ["customers", "✓ orders new table", "payments", "sessions"]
        );
        assert_eq!(label(window, "copy-confirm"), "Copy 1 Table");
        assert!(!shows(window, "copy-own-moment"), "one table only");
    });
    press(cx, window, "escape");
    closed(cx, window, "copy-dialog").await;

    // Views have no item.
    open_to(cx, window, &["shop", "Views"], "paid_orders").await;
    menu_of(cx, window, &["shop", "Views", "paid_orders"]);
    check(cx, window, |window| {
        assert!(shows(window, "menu-export-table"));
        assert!(window.try_find("menu-copy-table").is_none());
    });
    press(cx, window, "escape");

    act(cx, window, |window, cx| {
        let ix = place(window, cx, &["shop"]);
        let shop = reveal(window, ix, cx);
        window.double_click(shop, cx);
    });
    settle(cx, window, "File › Copy Tables To…", |window, cx| {
        window.is_action_available(&CopyTables, cx)
    })
    .await;
    dispatch(cx, window, &CopyTables);
    asks(cx, window, "copy-dialog").await;
    checked(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(label(window, "copy-confirm"), "Copy 4 Tables");
    });
}

/// A connection tables no longer go to, read-only or in Production since, is not chosen again.
#[gpui_kit::test]
async fn a_remembered_target_now_refused_is_not_chosen(cx: &mut TestAppContext) {
    let ends = ends(SHOP, "");
    let keep = copied_into(&ends.saved, "shop", "prod", "main");
    let window = window_on(cx, &ends.saved, &keep).await;
    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(label(window, "copy-target"), "Choose a connection");
        assert!(disabled(window, "copy-confirm"));
    });
    click(cx, window, "copy-target");
    click(cx, window, ("copy-target-item", 2usize));
    check(cx, window, |window| {
        assert_eq!(
            label(window, "copy-target"),
            "Choose a connection",
            "prod is off"
        );
    });
}

/// Copy to lists the connections as the tree does, folders before connections; over 10 of them the
/// menu has a filter.
#[gpui_kit::test]
async fn the_targets_follow_the_tree(cx: &mut TestAppContext) {
    let ends = ends(SHOP, "");
    let work = ends.saved.store.add_folder("Work", None).unwrap();
    common::folders::add_in(&ends.saved, "zeta", Some(work.id));
    let window = window_on(cx, &ends.saved, &empty_dir()).await;
    open_dialog(cx, window).await;
    click(cx, window, "copy-target");
    let offered = |window: &Window| -> Vec<String> {
        (0usize..)
            .map_while(|ix| window.try_find(("copy-target-item", ix)))
            .map(|found| found.label().unwrap_or_default().to_owned())
            .collect()
    };
    check(cx, window, |window| {
        assert_eq!(offered(window), ["zeta", "bad", "dev", "prod", "report"]);
        assert!(!shows(window, "menu-filter"));
    });
    press(cx, window, "escape");
    press(cx, window, "escape");
    closed(cx, window, "copy-dialog").await;

    for ix in 0..6 {
        common::folders::add_in(&ends.saved, &format!("more {ix}"), None);
    }
    let window = window_on(cx, &ends.saved, &empty_dir()).await;
    open_dialog(cx, window).await;
    click(cx, window, "copy-target");
    check(cx, window, |window| {
        assert_eq!(offered(window).len(), 11);
        assert!(shows(window, "menu-filter"));
    });
}

/// The filter hides rows and unticks none; All and None are for the rows shown, and All leaves a
/// table with rows unticked.
#[gpui_kit::test]
async fn the_filter_and_the_two_buttons(cx: &mut TestAppContext) {
    let ends = ends(SHOP, DEV);
    let window = window_on(cx, &ends.saved, &empty_dir()).await;
    open_dialog(cx, window).await;
    copy_to(cx, window, "dev").await;
    act(cx, window, |window, cx| {
        fill(window, "copy-filter", "SES", cx)
    });
    click(cx, window, "copy-none");
    check(cx, window, |window| {
        assert_eq!(listed(window), ["sessions"]);
        assert_eq!(label(window, "copy-count"), "2 of 4 tables");
    });
    act(cx, window, |window, cx| {
        fill(window, "copy-filter", "zzz", cx)
    });
    check(cx, window, |window| {
        assert!(listed(window).is_empty());
        assert_eq!(label(window, "copy-count"), "2 of 4 tables");
    });
    act(cx, window, |window, cx| {
        fill(window, "copy-filter", " ", cx)
    });
    click(cx, window, "copy-none");
    check(cx, window, |window| {
        assert_eq!(
            listed(window),
            ["customers", "orders", "payments has rows", "sessions"]
        );
        assert!(!shows(window, "copy-has-rows"), "nothing asks for it");
        assert!(disabled(window, "copy-confirm"));
    });
    click(cx, window, "copy-all");
    check(cx, window, |window| {
        assert_eq!(label(window, "copy-count"), "3 of 4 tables");
        assert_eq!(listed(window)[2], "payments has rows");
    });
}

/// Tables that cannot be copied say why and take no tick, All leaves them; every table with rows
/// says so in one sentence.
#[gpui_kit::test]
async fn what_cannot_be_copied_says_why(cx: &mut TestAppContext) {
    let dev = "create table customers (id integer primary key);
         insert into customers values (9);
         create view orders as select 1 as id;
         create table payments (other integer);
         create table sessions (id integer primary key);
         insert into sessions values (1);";
    let ends = ends(SHOP, dev);
    let window = window_on(cx, &ends.saved, &empty_dir()).await;
    open_dialog(cx, window).await;
    copy_to(cx, window, "dev").await;
    check(cx, window, |window| {
        assert_eq!(
            listed(window),
            [
                "customers has rows",
                "orders a view has this name",
                "payments empty table · no column in common",
                "sessions has rows"
            ]
        );
        assert_eq!(label(window, "copy-count"), "0 of 4 tables");
        assert_eq!(
            label(window, "copy-has-rows"),
            "customers and sessions have rows in dev. querydo copies only into tables that are \
             new or empty. To copy these two, delete their rows there or drop them first."
        );
        assert!(disabled(window, "copy-confirm"));
        assert_eq!(label(window, "copy-confirm"), "Copy Tables");
    });
    click(cx, window, "copy-none");
    click(cx, window, "copy-all");
    check(cx, window, |window| {
        assert_eq!(label(window, "copy-count"), "0 of 4 tables");
    });

    press(cx, window, "escape");
    closed(cx, window, "copy-dialog").await;

    build(
        &ends.dev,
        "drop view orders; drop table payments;
         create table orders (id integer primary key); insert into orders values (1);
         create table payments (id integer primary key); insert into payments values (1);",
    );
    menu_of(cx, window, &["shop", "Tables"]);
    click(cx, window, "menu-copy-tables");
    tables_listed(cx, window).await;
    copy_to(cx, window, "dev").await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "copy-has-rows"),
            "Every table here has rows in dev. querydo copies only into tables that are new or \
             empty. Delete their rows there or drop them first."
        );
        assert!(disabled(window, "copy-confirm"));
    });
}

/// A table dropped since the tree read it is not counted among those to copy.
#[gpui_kit::test]
async fn a_table_gone_from_the_source_is_not_copied(cx: &mut TestAppContext) {
    let ends = ends(SHOP, "");
    let window = window_on(cx, &ends.saved, &empty_dir()).await;
    open_to(cx, window, &["shop"], "Tables").await;
    tree_shows(cx, window, &["shop", "Tables", "sessions"]).await;
    build(&ends.shop, "drop table sessions");
    menu_of(cx, window, &["shop", "Tables"]);
    click(cx, window, "menu-copy-tables");
    tables_listed(cx, window).await;
    copy_to(cx, window, "dev").await;
    check(cx, window, |window| {
        assert_eq!(listed(window)[3], "sessions no longer in the source");
        assert_eq!(label(window, "copy-count"), "3 of 4 tables");
        assert_eq!(label(window, "copy-confirm"), "Copy 3 Tables");
    });
}

/// Copy checks once more; a table that got rows since leaves the list as it is now, and waits for
/// another press.
#[gpui_kit::test]
async fn copy_checks_again_and_waits_for_rows_that_came(cx: &mut TestAppContext) {
    let ends = ends(SHOP, "");
    let window = window_on(cx, &ends.saved, &empty_dir()).await;
    open_dialog(cx, window).await;
    copy_to(cx, window, "dev").await;
    check(cx, window, |window| {
        assert_eq!(label(window, "copy-confirm"), "Copy 4 Tables");
    });
    build(
        &ends.dev,
        "create table sessions (id integer primary key); insert into sessions values (5);",
    );
    click(cx, window, "copy-confirm");
    settle(cx, window, "the check again", |window, _| {
        shows(window, "copy-has-rows")
    })
    .await;
    check(cx, window, |window| {
        assert!(shows(window, "copy-dialog"), "it waits");
        assert!(!shows(window, "copy-run"));
        assert_eq!(listed(window)[3], "sessions has rows");
        assert_eq!(label(window, "copy-confirm"), "Copy 3 Tables");
    });
    click(cx, window, "copy-confirm");
    asks(cx, window, "copy-run").await;
    settle(cx, window, "the end", |window, _| {
        label(window, "copy-run-title") == "Copied 3 tables from shop to dev"
    })
    .await;
    assert_eq!(
        rows_of(&ends.dev, "select id from sessions"),
        [["5"]],
        "the rows that came stay"
    );
}

/// A target that cannot be opened says so, with Retry; another target is chosen in its place and
/// the old reading is dropped.
#[gpui_kit::test]
async fn a_target_that_does_not_open(cx: &mut TestAppContext) {
    let ends = ends(SHOP, "");
    let window = window_on(cx, &ends.saved, &empty_dir()).await;
    open_dialog(cx, window).await;
    click(cx, window, "copy-target");
    click(cx, window, ("copy-target-item", 0usize));
    let failed = label_starting(cx, window, "copy-schemas-failed", "Could not connect").await;
    assert!(failed.starts_with("Could not connect to bad: "), "{failed}");
    check(cx, window, |window| {
        assert!(disabled(window, "copy-confirm"));
        assert!(shows(window, "copy-schemas-retry"));
        assert_eq!(
            listed(window)[0],
            "✓ customers",
            "nothing checked, nothing unticked"
        );
    });
    copy_to(cx, window, "dev").await;
    check(cx, window, |window| {
        assert!(!shows(window, "copy-schemas-failed"));
        assert_eq!(label(window, "copy-confirm"), "Copy 4 Tables");
    });
}

/// Run in Background leaves a toast with the progress; Export Tables is off while the copy runs,
/// with the reason; Cancel keeps the tables done; the toast says how it ended.
#[gpui_kit::test]
async fn it_runs_in_the_background_until_cancelled(cx: &mut TestAppContext) {
    let ends = ends(&format!("{SHOP}{BIG}"), "");
    let window = window_on(cx, &ends.saved, &empty_dir()).await;
    open_dialog(cx, window).await;
    copy_to(cx, window, "dev").await;
    click(cx, window, "copy-confirm");
    asks(cx, window, "copy-run").await;
    settle(cx, window, "the last table under way", |window, _| {
        run_lines(window)
            .last()
            .is_some_and(|line| line.starts_with("visits ") && line.ends_with(" rows"))
    })
    .await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "copy-run-title"),
            "Copying 5 tables from shop to dev"
        );
        assert_eq!(label(window, "copy-run-hide"), "Run in Background");
        assert_eq!(label(window, "copy-run-cancel"), "Cancel");
        assert!(!shows(window, "under-way"), "the list shows it");
    });
    press(cx, window, "escape");
    closed(cx, window, "copy-run").await;
    let progress = label_starting(cx, window, "under-way", "Copying").await;
    assert_eq!(progress, "Copying tables from shop to dev · 4 of 5");

    // One at a time: Export Tables is off, with the reason.
    act(cx, window, |window, cx| {
        assert!(!window.is_action_available(&ExportTables, cx));
    });
    menu_of(cx, window, &["shop", "Tables"]);
    check(cx, window, |window| {
        assert!(disabled(window, "menu-export-tables"));
        assert_eq!(
            window
                .find("menu-export-tables")
                .description()
                .unwrap_or_default(),
            "Tables are being copied."
        );
        assert!(!disabled(window, "menu-copy-tables"));
    });
    click(cx, window, "menu-copy-tables");
    asks(cx, window, "copy-run").await;
    check(cx, window, |window| assert!(!shows(window, "copy-dialog")));
    press(cx, window, "enter");
    closed(cx, window, "copy-run").await;

    click(cx, window, "under-way-cancel");
    let toast = label_starting(cx, window, "toast", "Copy cancelled").await;
    assert_eq!(
        toast,
        "Copy cancelled. 4 tables were copied; visits was not."
    );
    check(cx, window, |window| assert!(!shows(window, "under-way")));
    assert_eq!(
        rows_of(
            &ends.dev,
            "select count(*) from sqlite_master where name = 'visits'"
        ),
        [["0"]],
        "the table being copied leaves nothing"
    );
    click(cx, window, "toast-action");
    asks(cx, window, "copy-run").await;
    check(cx, window, |window| {
        assert_eq!(label(window, "copy-run-title"), "Copy cancelled");
        assert!(
            run_lines(window).contains(&"visits not copied".to_owned()),
            "{:?}",
            run_lines(window)
        );
    });
    press(cx, window, "enter");
    closed(cx, window, "copy-run").await;
    let entries = copies(cx, 1).await;
    assert_eq!(entries[0].status, Status::Cancelled);
    menu_of(cx, window, &["shop", "Tables"]);
    check(cx, window, |window| {
        assert!(!disabled(window, "menu-export-tables"), "back on");
    });
}

/// A table that fails leaves nothing and the others go on; in the background a yellow toast says
/// how many, with Show and Show in Tree.
#[gpui_kit::test]
async fn a_table_that_fails_leaves_the_others(cx: &mut TestAppContext) {
    let ends = ends(
        &format!("{SHOP}{BIG}"),
        "create table orders (id integer primary key, customer_id integer, note text,
           amount integer check (amount < 15));",
    );
    let window = window_on(cx, &ends.saved, &empty_dir()).await;
    open_dialog(cx, window).await;
    copy_to(cx, window, "dev").await;
    click(cx, window, "copy-confirm");
    asks(cx, window, "copy-run").await;
    press(cx, window, "escape");
    closed(cx, window, "copy-run").await;
    let toast = label_starting(cx, window, "toast", "Copied").await;
    assert_eq!(toast, "Copied 4 of 5 tables from shop to dev. 1 failed.");
    check(cx, window, |window| {
        assert_eq!(label(window, "toast-action"), "Show");
        assert_eq!(label(window, "toast-action-2"), "Show in Tree");
    });
    click(cx, window, "toast-action");
    asks(cx, window, "copy-run").await;
    check(cx, window, |window| {
        let lines = run_lines(window);
        assert!(lines[1].starts_with("orders "), "{lines:?}");
        assert!(lines[1].to_lowercase().contains("check"), "{lines:?}");
        assert!(
            label(window, "copy-run-subtitle").starts_with("4 of 5 done · 1 failed · into main"),
            "{}",
            label(window, "copy-run-subtitle")
        );
    });
    assert_eq!(
        rows_of(&ends.dev, "select count(*) from orders"),
        [["0"]],
        "the rows before the one that failed are not kept"
    );
    assert_eq!(
        rows_of(&ends.dev, "select count(*) from visits"),
        [["3000000"]]
    );
    let entries = copies(cx, 1).await;
    let text = entries[0].sql.as_deref().unwrap();
    assert!(text.ends_with(" · 3,000,003 rows · 1 failed"), "{text}");
}

/// The smallest window (720 × 420) still has the buttons in sight with every field and message,
/// and the list keeps four tables, on Linux with the menu row over it too.
#[gpui_kit::test]
async fn it_fits_the_smallest_window(cx: &mut TestAppContext) {
    let ends = ends(SHOP, DEV);
    let window = window_on(cx, &ends.saved, &empty_dir()).await;
    open_dialog(cx, window).await;
    copy_to(cx, window, "dev").await;
    let sizes = [(720., 420.), (900., 600.), (1200., 760.), (1600., 1200.)];
    for (row, (width, height)) in [false, true]
        .into_iter()
        .flat_map(|row| sizes.map(|size| (row, size)))
    {
        cx.update(|cx| cx.set_global(InWindow(row)));
        cx.simulate_window_resize(window, size(px(width), px(height)));
        check(cx, window, |window| {
            let panel = window.find("copy-dialog").bounds();
            let confirm = window.find("copy-confirm").bounds();
            assert!(f32::from(panel.bottom()) <= height, "{height}: {panel:?}");
            assert!(confirm.bottom() <= panel.bottom(), "{height}: {confirm:?}");
            let list = window.find("copy-list").bounds();
            assert!(f32::from(list.size.height) >= 96., "{height}: {list:?}");
            if height >= 600. {
                assert!(
                    list.bottom() <= confirm.top(),
                    "{height}: the messages scroll away before the list, {list:?}"
                );
            }
            assert!(shows(window, "copy-confirm"));
        });
    }
}

/// Quitting while it copies asks first, with the copy in the list.
#[gpui_kit::test]
async fn quitting_asks_about_the_copy(cx: &mut TestAppContext) {
    let ends = ends(BIG, "");
    let window = window_on(cx, &ends.saved, &empty_dir()).await;
    open_dialog(cx, window).await;
    copy_to(cx, window, "dev").await;
    click(cx, window, "copy-confirm");
    asks(cx, window, "copy-run").await;
    dispatch(cx, window, &Quit);
    asks(cx, window, "quit-dialog").await;
    check(cx, window, |window| {
        assert!(!shows(window, "copy-run"));
        assert_eq!(
            label(window, "quit-title"),
            "Quit while 1 table is copying?"
        );
        assert_eq!(
            label(window, "quit-explanation"),
            "The copy stops. Tables already copied stay; the rows of the others are not kept."
        );
        assert_eq!(
            label(window, ("quit-copy", 0usize)),
            "Copy Tables shop to dev 0 of 1 tables copied"
        );
    });
    press(cx, window, "escape");
    closed(cx, window, "quit-dialog").await;
    asks(cx, window, "under-way").await;
    click(cx, window, "under-way-cancel");
    label_starting(cx, window, "toast", "Copy cancelled").await;
}

/// A schema with 1,000 tables: the dialog opens, checks, filters and ticks without waiting on
/// each row it draws.
#[gpui_kit::test]
async fn a_thousand_tables(cx: &mut TestAppContext) {
    let sql: String = (0..1000)
        .map(|ix| format!("create table t{ix:04} (id integer);"))
        .collect();
    let ends = ends(&sql, "");
    let window = window_on(cx, &ends.saved, &empty_dir()).await;
    open_to(cx, window, &["shop"], "Tables").await;
    let started = Instant::now();
    menu_of(cx, window, &["shop", "Tables"]);
    click(cx, window, "menu-copy-tables");
    tables_listed(cx, window).await;
    let opened = started.elapsed();
    copy_to(cx, window, "dev").await;
    let checked_in = started.elapsed() - opened;
    check(cx, window, |window| {
        assert_eq!(label(window, "copy-count"), "1,000 of 1,000 tables");
        assert!(
            listed(window).len() < 20,
            "only the rows in sight are drawn"
        );
    });
    let ticking = Instant::now();
    click(cx, window, "copy-none");
    act(cx, window, |window, cx| {
        fill(window, "copy-filter", "t01", cx)
    });
    click(cx, window, "copy-all");
    let ticked = ticking.elapsed();
    let frames = Instant::now();
    for _ in 0..20 {
        check(cx, window, |_| ());
    }
    let frame = frames.elapsed() / 20;
    eprintln!(
        "1,000 tables: opened in {opened:?}, checked in {checked_in:?}, filter and ticks in \
         {ticked:?}, a frame in {frame:?}"
    );
    assert!(ticked < Duration::from_secs(5), "{ticked:?}");
    check(cx, window, |window| {
        assert_eq!(label(window, "copy-confirm"), "Copy 100 Tables");
    });
    click(cx, window, "copy-confirm");
    let copying = Instant::now();
    let mut slowest = Duration::ZERO;
    settle(cx, window, "the end", |window, cx| {
        let drawn = Instant::now();
        window.render_frame(cx);
        slowest = slowest.max(drawn.elapsed());
        shows(window, "copy-run-title")
            && label(window, "copy-run-title") == "Copied 100 tables from shop to dev"
    })
    .await;
    eprintln!(
        "100 tables copied in {:?}; the slowest frame of the list {slowest:?}",
        copying.elapsed()
    );
}

/// The schemas of a test on the server, dropped once it ends, whether it passed or not: the
/// tree of the other window tests lists every schema.
struct Schemas {
    url: String,
    names: Vec<String>,
}

impl Schemas {
    fn new(url: &str, names: &[&str]) -> Self {
        for name in names {
            build(url, &format!("drop schema if exists {name} cascade"));
            build(url, &format!("create schema {name}"));
        }
        Self {
            url: url.to_owned(),
            names: names.iter().map(|name| name.to_string()).collect(),
        }
    }
}

impl Drop for Schemas {
    fn drop(&mut self) {
        for name in &self.names {
            build(&self.url, &format!("drop schema if exists {name} cascade"));
        }
    }
}

fn with_password(name: &str, url: &str) -> Saved {
    let saved = store(&[]);
    let (config, password) = ConnectionConfig::from_url(url).unwrap();
    saved
        .store
        .add(
            name,
            &config,
            AddOptions::default(),
            password.as_ref(),
            Prompt::Never,
        )
        .unwrap();
    saved
}

/// Into another schema of the same connection, which lists itself and leaves the source schema out
/// of Into schema; a foreign key to a table not copied is said before, not after.
#[gpui_kit::test]
async fn postgres_into_another_schema_of_the_same_connection(cx: &mut TestAppContext) {
    let url = postgres_url();
    let (from, into) = ("qd_zcopy_src", "qd_zcopy_dst");
    let _schemas = Schemas::new(&url, &[from, into]);
    build(
        &url,
        &format!(
            "create table {from}.customers (id integer primary key, name text not null);
             insert into {from}.customers values (1, 'Ann');
             create table {from}.orders (id integer primary key,
               customer_id integer constraint orders_customer_fk references {from}.customers (id),
               amount numeric(12,2));
             insert into {from}.orders values (1, 1, 9.50);"
        ),
    );
    let saved = with_password("pg", &url);
    let window = window_on(cx, &saved, &empty_dir()).await;
    open_to(cx, window, &["pg"], from).await;
    menu_of(cx, window, &["pg", from]);
    click(cx, window, "menu-copy-tables");
    tables_listed(cx, window).await;
    click(cx, window, "copy-target");
    check(cx, window, |window| {
        assert_eq!(label(window, ("copy-target-item", 0usize)), "pg");
        assert_eq!(
            window
                .find(("copy-target-item", 0usize))
                .description()
                .unwrap_or_default(),
            "The connection you copy from: choose another schema."
        );
        assert_eq!(
            label(window, "copy-target-note"),
            "Only PostgreSQL connections are listed."
        );
    });
    click(cx, window, ("copy-target-item", 0usize));
    settle(cx, window, "the schemas of pg", |window, _| {
        !label(window, "copy-into").is_empty()
    })
    .await;
    click(cx, window, "copy-into");
    let offered: Vec<String> = check(cx, window, |window| {
        (0usize..)
            .map_while(|ix| window.try_find(("copy-into-item", ix)))
            .map(|found| found.label().unwrap_or_default().to_owned())
            .collect()
    });
    assert!(!offered.contains(&from.to_owned()), "{offered:?}");
    let ix = offered.iter().position(|name| name == into).unwrap();
    act(cx, window, |window, cx| {
        fill(window, "menu-filter", into, cx)
    });
    click(cx, window, ("copy-into-item", ix));
    checked(cx, window).await;
    click(cx, window, ("copy-row", 0usize));
    check(cx, window, |window| {
        assert_eq!(listed(window), ["customers", "✓ orders new table"]);
        assert_eq!(
            label(window, "copy-missing-keys"),
            format!(
                "orders will have no foreign key orders_customer_fk: customers is not in {into} \
                 and is not copied."
            )
        );
    });
    click(cx, window, "copy-confirm");
    asks(cx, window, "copy-run").await;
    settle(cx, window, "the end", |window, _| {
        label(window, "copy-run-title") == "Copied 1 table from pg to pg"
    })
    .await;
    check(cx, window, |window| {
        assert!(
            !shows(window, "copy-run-missing"),
            "the key the dialog named is not named again"
        );
    });
    assert_eq!(
        rows_of(
            &url,
            &format!("select id, customer_id, amount from {into}.orders")
        ),
        [["1", "1", "9.50"]]
    );
    let entries = copies(cx, 1).await;
    assert_eq!(
        entries[0].sql.as_deref(),
        Some(format!("-- Copy 1 table from pg ({from}) into {into}: orders · 1 row").as_str())
    );

    // Both schemas are in pg: the sentence about the rows to delete names the schema.
    press(cx, window, "enter");
    closed(cx, window, "copy-run").await;
    menu_of(cx, window, &["pg", from]);
    click(cx, window, "menu-copy-tables");
    tables_listed(cx, window).await;
    checked(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(label(window, "copy-into"), into, "remembered");
        let rows = label(window, "copy-has-rows");
        assert!(
            rows.starts_with(&format!("orders has rows in {into}. ")),
            "{rows}"
        );
    });
}

/// A foreign key the server refuses, as the rows it points at are not there, leaves the table
/// copied and says so in yellow.
#[gpui_kit::test]
async fn postgres_a_key_that_cannot_be_made_is_said(cx: &mut TestAppContext) {
    let url = postgres_url();
    let (from, into) = ("qd_zcopy_key_src", "qd_zcopy_key_dst");
    let _schemas = Schemas::new(&url, &[from, into]);
    build(
        &url,
        &format!(
            "create table {from}.customers (id integer primary key);
             insert into {from}.customers values (1), (2);
             create table {from}.orders (id integer primary key,
               customer_id integer constraint orders_customer_fk references {from}.customers (id));
             insert into {from}.orders values (1, 1), (2, 2);
             create table {into}.customers (id integer primary key);
             insert into {into}.customers values (1);"
        ),
    );
    let saved = with_password("pg", &url);
    let keep = copied_into(&saved, "pg", "pg", into);
    let window = window_on(cx, &saved, &keep).await;
    open_to(cx, window, &["pg"], from).await;
    menu_of(cx, window, &["pg", from]);
    click(cx, window, "menu-copy-tables");
    tables_listed(cx, window).await;
    checked(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(listed(window), ["customers has rows", "✓ orders new table"]);
        assert!(
            !shows(window, "copy-missing-keys"),
            "the table it points at is there"
        );
    });
    click(cx, window, "copy-confirm");
    asks(cx, window, "copy-run").await;
    let missing = label_starting(cx, window, "copy-run-missing", "orders has").await;
    assert!(
        missing.starts_with("orders has no foreign key orders_customer_fk: "),
        "{missing}"
    );
    settle(cx, window, "the end", |window, _| {
        label(window, "copy-run-title") == "Copied 1 table from pg to pg"
    })
    .await;
    assert_eq!(
        rows_of(&url, &format!("select count(*) from {into}.orders")),
        [["2"]]
    );
}
