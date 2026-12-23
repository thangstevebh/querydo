//! Export Tables: where it opens from, what the dialog ticks, names and warns of, the running list,
//! the toast of an export in the background, Cancel, and the question when quitting. SQLite files
//! in the temp directory; the tests named `postgres_`, `mysql_`, `mariadb_` and `sqlserver_` need
//! the databases of `docker/compose.yml`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    Action, AnyWindowHandle, App, AppContext as _, ElementId, TestAppContext, Window, px, size,
};
use qd_core::ConnectionConfig;
use qd_desktop::menu_row::InWindow;
use qd_desktop::tree::{Line, Row};
use qd_desktop::workspace::Workspaces;
use qd_desktop::{ExportTables, Quit};
use qd_store::{AddOptions, Prompt, Workspace};

#[allow(dead_code)]
mod common;

use common::*;

const SHOP: &str = "create table customers (id integer primary key, name text);
     insert into customers values (1, 'Ann'), (2, 'Bo'), (3, null);
     create table orders (id integer primary key, amount integer,
       doubled integer generated always as (amount * 2) stored);
     insert into orders (id, amount) values (1, 10), (2, 20);
     create table payments (id integer primary key);
     create table \"Order Items\" (id integer primary key);
     create view paid_orders as select id from orders;";

/// Its rows never end: an export of it runs until cancelled.
const ENDLESS: &str = "create view endless as
     with recursive n(i) as (select 1 union all select i + 1 from n) select i from n;";

/// Long enough for the list to be closed before the end.
const SLOW: &str = "create view slow as
     with recursive n(i) as (select 1 union all select i + 1 from n where i < 3000000)
     select i from n;";

/// Its table is gone, so reading it fails and reading the others does not.
const BROKEN: &str = "create table gone (id integer);
     create view broken as select id from gone;
     drop table gone;";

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

async fn asks(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| shows(window, id)).await;
}

async fn closed(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| !shows(window, id)).await;
}

fn disabled(window: &Window, id: &'static str) -> bool {
    window.find(id).disabled() == Some(true)
}

/// A store with `shop`, an SQLite file that ran `sql`.
fn shop(sql: &str) -> Saved {
    let url = format!("sqlite://{}", sqlite_file("shop.sqlite").display());
    build(&url, sql);
    with_connection(&url)
}

fn with_connection(url: &str) -> Saved {
    let saved = store(&[]);
    let (config, password) = ConnectionConfig::from_url(url).unwrap();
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
    saved
}

/// High enough for the dialog with every row of a short list in sight.
const TALL: f32 = 1200.;

/// A window whose exports of `shop` go to the folder returned: no test writes to the one the
/// dialog starts with, `~/Downloads`.
async fn window_on(cx: &mut TestAppContext, saved: &Saved) -> (AnyWindowHandle, PathBuf, PathBuf) {
    let (keep, out) = (empty_dir(), empty_dir());
    remember(&keep, saved, &out);
    let window = window_with(cx, saved, &keep).await;
    cx.simulate_window_resize(window, size(px(1200.), px(TALL)));
    (window, out, keep)
}

fn remember(keep: &Path, saved: &Saved, out: &Path) {
    let (workspace, mut index) = Workspace::open(keep.to_owned()).unwrap();
    let id = saved.list()[0].id;
    index.export_folders.insert(id, out.to_owned());
    workspace.save_index(&index).unwrap();
}

async fn window_with(cx: &mut TestAppContext, saved: &Saved, keep: &Path) -> AnyWindowHandle {
    start(cx, saved, Some(Workspaces::open(Some(keep.to_owned()))));
    let window = open_window(cx);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    window
}

fn rows(window: &Window, cx: &App) -> Vec<Row> {
    main_window(window, cx)
        .read(cx)
        .sidebar()
        .read(cx)
        .rows()
        .to_vec()
}

fn find_node(window: &Window, cx: &App, name: &str) -> Option<usize> {
    rows(window, cx)
        .iter()
        .position(|row| matches!(&row.line, Line::Node { name: shown, .. } if &**shown == name))
}

/// Opens the node named `name`, and waits for `then` under it.
async fn open_node(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str, then: &str) {
    act(cx, window, |window, cx| {
        let ix = find_node(window, cx, name).unwrap_or_else(|| panic!("no row {name:?}"));
        window.click(("tree-toggle", ix), cx);
    });
    settle(cx, window, then, |window, cx| {
        find_node(window, cx, then).is_some()
    })
    .await;
}

fn menu_of(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    act(cx, window, |window, cx| {
        let ix = find_node(window, cx, name).unwrap_or_else(|| panic!("no row {name:?}"));
        window.right_click(("tree-row", ix), cx);
        window.render_frame(cx);
    });
}

/// A row of the dialog, from the top: `customers customers.csv`, with ✓ when ticked.
fn listed(window: &Window) -> Vec<String> {
    (0usize..)
        .map_while(|ix| window.try_find(("tables-row", ix)))
        .map(|found| {
            let mark = match found.checked() {
                Some(true) => "✓ ",
                _ => "",
            };
            format!("{mark}{}", found.label().unwrap_or_default())
        })
        .collect()
}

/// Waits for the tables of the dialog, which are read in the background.
async fn tables_listed(cx: &mut TestAppContext, window: AnyWindowHandle) {
    asks(cx, window, "tables-dialog").await;
    settle(cx, window, "the tables", |window, _| {
        window.try_find(("tables-row", 0usize)).is_some()
    })
    .await;
    looked(cx).await;
}

/// The folder is looked at in the background after each change.
async fn looked(cx: &mut TestAppContext) {
    pause(cx).await;
}

/// Export Tables… of the branch Tables.
async fn open_dialog(cx: &mut TestAppContext, window: AnyWindowHandle) {
    if act_find(cx, window, "Tables").is_none() {
        open_node(cx, window, "shop", "Tables").await;
    }
    menu_of(cx, window, "Tables");
    click(cx, window, "menu-export-tables");
    tables_listed(cx, window).await;
}

fn act_find(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) -> Option<usize> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        find_node(window, cx, name)
    })
    .unwrap()
}

/// The lines of the running list.
fn run_lines(window: &Window) -> Vec<String> {
    (0usize..)
        .map_while(|ix| window.try_find(("export-run-row", ix)))
        .map(|found| found.label().unwrap_or_default().to_owned())
        .collect()
}

fn dispatch(cx: &mut TestAppContext, window: AnyWindowHandle, action: &dyn Action) {
    act(cx, window, |window, cx| {
        window.dispatch_action(action.boxed_clone(), cx)
    });
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Only `names` ticked, of those listed.
fn tick_only(cx: &mut TestAppContext, window: AnyWindowHandle, names: &[&str]) {
    click(cx, window, "tables-none");
    for name in names {
        let ix = check(cx, window, |window| {
            listed(window)
                .iter()
                .position(|line| line.split(' ').next() == Some(name))
                .unwrap_or_else(|| panic!("{name} is not listed"))
        });
        click(cx, window, ("tables-row", ix));
    }
}

/// The branch opens with every table ticked and no view; each says its file, and the ones there
/// already; two sentences under the form; then the files, the list and its end.
#[gpui_kit::test]
async fn every_table_of_the_schema_goes_to_a_file(cx: &mut TestAppContext) {
    let saved = shop(SHOP);
    let (window, out, keep) = window_on(cx, &saved).await;
    std::fs::write(out.join("orders.csv"), "old").unwrap();
    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(label(window, "tables-subtitle"), "From shop");
        assert_eq!(
            listed(window),
            [
                "✓ customers customers.csv",
                "✓ Order Items Order Items.csv",
                "✓ orders orders.csv · replaces a file",
                "✓ payments payments.csv",
                "paid_orders view",
            ]
        );
        assert_eq!(label(window, "tables-count"), "4 of 5 tables and views");
        assert_eq!(label(window, "tables-schema"), "main");
        assert_eq!(label(window, "tables-folder"), out.display().to_string());
        assert_eq!(
            label(window, "tables-replaced"),
            "1 file in this folder will be replaced: orders.csv."
        );
        assert!(label(window, "tables-own-moment").starts_with("Each table is read on its own"));
        assert_eq!(label(window, "tables-confirm"), "Export 4 Tables");
        assert!(!shows(window, "tables-computed"), "SQL INSERT only");
    });

    press(cx, window, "enter");
    asks(cx, window, "export-run").await;
    settle(cx, window, "the end", |window, _| {
        label(window, "export-run-title").starts_with("Exported")
    })
    .await;
    check(cx, window, |window| {
        assert!(!shows(window, "tables-dialog"));
        assert_eq!(
            label(window, "export-run-title"),
            "Exported 4 tables from shop"
        );
        let subtitle = label(window, "export-run-subtitle");
        assert!(subtitle.starts_with("4 of 4 done · to "), "{subtitle}");
        assert!(subtitle.contains(" · in "), "{subtitle}");
        let lines = run_lines(window);
        assert_eq!(lines.len(), 4);
        assert!(lines[0].starts_with("customers 3 rows · "), "{lines:?}");
        assert!(lines[3].starts_with("payments 0 rows · "), "{lines:?}");
        assert_eq!(label(window, "export-run-hide"), "Close");
        assert!(shows(window, "export-run-finder"));
        assert!(!shows(window, "export-run-cancel"));
    });
    press(cx, window, "enter");
    closed(cx, window, "export-run").await;
    check(cx, window, |window| {
        assert!(!shows(window, "toast"), "its list said it");
        assert!(!shows(window, "under-way"));
    });
    assert_eq!(
        entries(&out),
        [
            "Order Items.csv",
            "customers.csv",
            "orders.csv",
            "payments.csv"
        ]
    );
    assert_eq!(
        read(&out.join("customers.csv")),
        "id,name\n1,Ann\n2,Bo\n3,\n"
    );
    assert_eq!(
        read(&out.join("orders.csv")),
        "id,amount,doubled\n1,10,20\n2,20,40\n"
    );

    // The choices and the folder are there the next time the app runs.
    let kept = read(&keep.join("workspace.json"));
    assert!(kept.contains("\"export\""), "{kept}");
    assert!(kept.contains(&out.display().to_string()), "{kept}");
}

/// A table's item ticks that one, and File › Export Tables… follows the tree, else the connection
/// of the tab; with neither it is greyed out.
#[gpui_kit::test]
async fn it_opens_from_a_table_and_from_the_file_menu(cx: &mut TestAppContext) {
    let saved = shop(SHOP);
    let (window, ..) = window_on(cx, &saved).await;
    act(cx, window, |window, cx| {
        assert!(
            !window.is_action_available(&ExportTables, cx),
            "no connection"
        )
    });
    open_node(cx, window, "shop", "Tables").await;
    menu_of(cx, window, "orders");
    check(cx, window, |window| {
        let y = |id: &'static str| f32::from(window.find(id).bounds().origin.y);
        assert!(y("menu-copy-name") < y("menu-import-csv"));
        assert!(y("menu-import-csv") < y("menu-export-table"));
        assert!(y("menu-export-table") < y("menu-refresh"));
    });
    click(cx, window, "menu-export-table");
    tables_listed(cx, window).await;
    check(cx, window, |window| {
        let ticked: Vec<_> = listed(window)
            .into_iter()
            .filter(|line| line.starts_with('✓'))
            .collect();
        assert_eq!(ticked, ["✓ orders orders.csv"]);
        assert_eq!(label(window, "tables-confirm"), "Export 1 Table");
        assert!(!shows(window, "tables-own-moment"), "one table only");
    });
    press(cx, window, "escape");
    closed(cx, window, "tables-dialog").await;

    open_node(cx, window, "Views", "paid_orders").await;
    menu_of(cx, window, "Views");
    check(cx, window, |window| {
        assert!(shows(window, "menu-refresh"));
        assert!(window.try_find("menu-export-tables").is_none());
    });
    press(cx, window, "escape");
    menu_of(cx, window, "paid_orders");
    click(cx, window, "menu-export-table");
    tables_listed(cx, window).await;
    check(cx, window, |window| {
        assert!(listed(window).contains(&"✓ paid_orders paid_orders.csv".to_owned()));
        assert_eq!(label(window, "tables-count"), "1 of 5 tables and views");
    });
    press(cx, window, "escape");
    closed(cx, window, "tables-dialog").await;

    act(cx, window, |window, cx| window.double_click(row(0), cx));
    settle(cx, window, "File › Export Tables…", |window, cx| {
        window.is_action_available(&ExportTables, cx)
    })
    .await;
    dispatch(cx, window, &ExportTables);
    tables_listed(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(label(window, "tables-confirm"), "Export 4 Tables");
    });
}

/// The filter hides rows and unticks none; All and None are for the rows shown.
#[gpui_kit::test]
async fn the_filter_and_the_two_buttons(cx: &mut TestAppContext) {
    let saved = shop(SHOP);
    let (window, ..) = window_on(cx, &saved).await;
    open_dialog(cx, window).await;
    act(cx, window, |window, cx| {
        fill(window, "tables-filter", "ORD", cx)
    });
    check(cx, window, |window| {
        assert_eq!(
            listed(window),
            [
                "✓ Order Items Order Items.csv",
                "✓ orders orders.csv",
                "paid_orders view",
            ]
        );
        assert_eq!(label(window, "tables-count"), "4 of 5 tables and views");
    });
    click(cx, window, "tables-none");
    check(cx, window, |window| {
        assert_eq!(label(window, "tables-count"), "2 of 5 tables and views");
        assert_eq!(label(window, "tables-confirm"), "Export 2 Tables");
    });
    click(cx, window, "tables-all");
    check(cx, window, |window| {
        assert!(listed(window).contains(&"✓ paid_orders paid_orders.csv".to_owned()));
        assert_eq!(label(window, "tables-count"), "5 of 5 tables and views");
    });
    act(cx, window, |window, cx| {
        fill(window, "tables-filter", "zzz", cx)
    });
    check(cx, window, |window| {
        assert!(listed(window).is_empty());
        assert!(shows(window, "tables-no-match"));
        assert_eq!(label(window, "tables-confirm"), "Export 5 Tables");
    });
    act(cx, window, |window, cx| {
        window.click("tables-filter", cx);
        keys(window, &["cmd-a", "backspace"], cx);
    });
    click(cx, window, "tables-none");
    check(cx, window, |window| {
        assert_eq!(label(window, "tables-confirm"), "Export Tables");
        assert!(disabled(window, "tables-confirm"));
        assert!(!shows(window, "tables-own-moment"));
    });
    press(cx, window, "enter");
    pause(cx).await;
    check(cx, window, |window| {
        assert!(shows(window, "tables-dialog"), "nothing to export");
    });
}

/// The list takes the keys: arrows move, Space ticks, and Enter is still Export.
#[gpui_kit::test]
async fn the_keys_tick_tables(cx: &mut TestAppContext) {
    let saved = shop(SHOP);
    let (window, out, _) = window_on(cx, &saved).await;
    open_dialog(cx, window).await;
    click(cx, window, "tables-none");
    // From None, Tab goes to the list.
    press(cx, window, "tab");
    for key in ["down", "space", "end", "space"] {
        press(cx, window, key);
    }
    check(cx, window, |window| {
        let ticked: Vec<_> = listed(window)
            .into_iter()
            .filter(|line| line.starts_with('✓'))
            .collect();
        assert_eq!(
            ticked,
            ["✓ customers customers.csv", "✓ paid_orders paid_orders.csv"]
        );
    });
    press(cx, window, "enter");
    settle(cx, window, "the end", |window, _| {
        shows(window, "export-run-title")
            && label(window, "export-run-title") == "Exported 2 tables from shop"
    })
    .await;
    assert_eq!(entries(&out), ["customers.csv", "paid_orders.csv"]);
}

/// A folder kept from last time that is gone gives way to the first one; one chosen that is gone is
/// an error.
#[gpui_kit::test]
async fn the_folder_is_remembered_while_it_is_there(cx: &mut TestAppContext) {
    let saved = shop(SHOP);
    let (window, out, _) = window_on(cx, &saved).await;
    std::fs::remove_dir(&out).unwrap();
    open_dialog(cx, window).await;
    let downloads = qd_desktop::connect::home_as_tilde(&qd_desktop::export_tables::downloads());
    check(cx, window, |window| {
        assert_eq!(label(window, "tables-folder"), downloads);
        assert!(!shows(window, "tables-folder-gone"));
    });
    let chosen = empty_dir();
    click(cx, window, "tables-choose");
    cx.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files, "folders only");
        Some(vec![chosen.clone()])
    });
    settle(cx, window, "the folder", |window, _| {
        label(window, "tables-folder") == chosen.display().to_string()
    })
    .await;
    looked(cx).await;
    std::fs::remove_dir(&chosen).unwrap();
    click(cx, window, "tables-confirm");
    asks(cx, window, "tables-folder-gone").await;
    check(cx, window, |window| {
        assert!(shows(window, "tables-dialog"));
        assert!(disabled(window, "tables-confirm"));
        assert!(!disabled(window, "tables-choose"));
    });
}

/// A file that came after the warning was drawn is added to it, and Export waits for another press.
#[gpui_kit::test]
async fn a_file_that_came_since_is_warned_of_first(cx: &mut TestAppContext) {
    let saved = shop(SHOP);
    let (window, out, _) = window_on(cx, &saved).await;
    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert!(!shows(window, "tables-replaced"))
    });
    for name in ["customers.csv", "orders.csv"] {
        std::fs::write(out.join(name), "old").unwrap();
    }
    click(cx, window, "tables-confirm");
    let warning = label_starting(cx, window, "tables-replaced", "2 files").await;
    assert_eq!(
        warning,
        "2 files in this folder will be replaced: customers.csv, orders.csv."
    );
    assert_eq!(read(&out.join("orders.csv")), "old", "nothing written yet");
    check(cx, window, |window| {
        assert!(shows(window, "tables-dialog"));
        assert!(!disabled(window, "tables-confirm"));
    });
    press(cx, window, "enter");
    asks(cx, window, "export-run-finder").await;
    assert!(read(&out.join("orders.csv")).starts_with("id,amount"));
}

/// Files that split: the names in the list, what is there from before, and what stays after.
#[gpui_kit::test]
async fn split_and_compressed_tables(cx: &mut TestAppContext) {
    let big = "create table big (id integer primary key);
         with recursive n(i) as (select 1 union all select i + 1 from n where i < 2500)
         insert into big select i from n;
         create table small (id integer primary key);";
    let saved = shop(big);
    let (window, out, _) = window_on(cx, &saved).await;
    for number in [1, 7] {
        std::fs::write(out.join(format!("big-00{number}.csv.gz")), "old").unwrap();
    }
    open_dialog(cx, window).await;
    click(cx, window, "export-gzip");
    click(cx, window, "export-split");
    act(cx, window, |window, cx| {
        fill(window, "export-split-rows", "1000", cx)
    });
    looked(cx).await;
    check(cx, window, |window| {
        assert_eq!(
            listed(window),
            [
                "✓ big big-001.csv.gz, … · replaces a file",
                "✓ small small-001.csv.gz, …",
            ]
        );
        assert_eq!(
            label(window, "export-files-hint"),
            "Writes big-001.csv.gz, big-002.csv.gz, … for each table."
        );
        assert_eq!(
            label(window, "tables-replaced"),
            "big-001.csv.gz and big-007.csv.gz are in that folder already. The export replaces \
             the files whose numbers it uses and leaves the others."
        );
    });
    act(cx, window, |window, cx| {
        fill(window, "export-split-rows", "10", cx)
    });
    check(cx, window, |window| {
        assert!(disabled(window, "tables-confirm"));
        assert!(shows(window, "export-split-problem"));
        assert!(!shows(window, "export-files-hint"));
    });
    act(cx, window, |window, cx| {
        fill(window, "export-split-rows", "1000", cx)
    });
    looked(cx).await;
    click(cx, window, "tables-confirm");
    asks(cx, window, "export-run-finder").await;
    check(cx, window, |window| {
        let lines = run_lines(window);
        assert!(lines[0].starts_with("big 2,500 rows · "), "{lines:?}");
        assert!(lines[0].contains(" · 3 files · "), "{lines:?}");
        assert_eq!(
            label(window, "export-run-left"),
            "big-007.csv.gz in that folder is from an earlier export. querydo left it as it is."
        );
    });
    assert_eq!(
        entries(&out),
        [
            "big-001.csv.gz",
            "big-002.csv.gz",
            "big-003.csv.gz",
            "big-007.csv.gz",
            "small-001.csv.gz",
        ]
    );
}

/// SQL INSERT leaves the computed columns out and says so once; the file starts with where it is
/// from.
#[gpui_kit::test]
async fn insert_statements_leave_computed_columns_out(cx: &mut TestAppContext) {
    let saved = shop(SHOP);
    let (window, out, _) = window_on(cx, &saved).await;
    open_dialog(cx, window).await;
    click(cx, window, "format-insert");
    looked(cx).await;
    check(cx, window, |window| {
        assert!(listed(window).contains(&"✓ orders orders.sql".to_owned()));
        assert_eq!(
            label(window, "tables-computed"),
            "Columns the database computes are left out of the INSERT statements."
        );
    });
    click(cx, window, "tables-confirm");
    asks(cx, window, "export-run-finder").await;
    let orders = read(&out.join("orders.sql"));
    assert!(
        orders.contains(" from shop, written by querydo at "),
        "{orders}"
    );
    assert!(orders.contains("(\"id\", \"amount\")"), "{orders}");
    assert!(orders.contains("(2, 20)"), "{orders}");
    assert!(!orders.contains("doubled"), "{orders}");
}

/// Export reads the disk and the columns before it starts: what changes meanwhile is another
/// export, which waits for its own press.
#[gpui_kit::test]
async fn a_change_while_it_starts_takes_the_press_back(cx: &mut TestAppContext) {
    let saved = shop(SHOP);
    let (window, out, _) = window_on(cx, &saved).await;
    open_dialog(cx, window).await;
    click(cx, window, "format-insert");
    looked(cx).await;
    act(cx, window, |window, cx| {
        window.click("tables-confirm", cx);
        window.render_frame(cx);
        assert!(disabled(window, "tables-confirm"), "it is starting");
        window.click(("tables-row", 0usize), cx);
    });
    cx.executor().timer(Duration::from_millis(300)).await;
    looked(cx).await;
    check(cx, window, |window| {
        assert!(shows(window, "tables-dialog"), "nothing started");
        assert!(listed(window)[0].starts_with("customers"));
        assert!(!disabled(window, "tables-confirm"));
    });
    assert!(entries(&out).is_empty());
    click(cx, window, "tables-confirm");
    asks(cx, window, "export-run-finder").await;
    assert_eq!(
        entries(&out),
        ["Order Items.sql", "orders.sql", "payments.sql"]
    );
    assert!(read(&out.join("orders.sql")).contains("(\"id\", \"amount\")"));
}

/// A table that cannot be written as INSERT statements fails alone.
#[gpui_kit::test]
async fn insert_fails_for_one_table_alone(cx: &mut TestAppContext) {
    let saved = shop(&format!("{SHOP}{BROKEN}"));
    let (window, out, _) = window_on(cx, &saved).await;
    open_dialog(cx, window).await;
    tick_only(cx, window, &["broken", "customers"]);
    click(cx, window, "format-insert");
    looked(cx).await;
    click(cx, window, "tables-confirm");
    asks(cx, window, "export-run-finder").await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-run-title"),
            "Exported 1 of 2 tables from shop"
        );
        let lines = run_lines(window);
        assert!(lines[1].starts_with("broken no such table"), "{lines:?}");
    });
    assert_eq!(entries(&out), ["customers.sql"]);
}

/// One table fails, the others go on; in the background a yellow toast stays and Show opens the
/// list with the server's words.
#[gpui_kit::test]
async fn a_table_that_fails_leaves_the_others(cx: &mut TestAppContext) {
    let saved = shop(&format!("{SHOP}{BROKEN}{SLOW}"));
    let (window, out, _) = window_on(cx, &saved).await;
    open_dialog(cx, window).await;
    tick_only(cx, window, &["broken", "customers", "slow"]);
    click(cx, window, "tables-confirm");
    asks(cx, window, "export-run").await;
    press(cx, window, "enter");
    let toast = label_starting(cx, window, "toast", "Exported 2").await;
    assert_eq!(toast, "Exported 2 of 3 tables from shop. 1 failed.");
    check(cx, window, |window| {
        assert_eq!(label(window, "toast-action"), "Show");
        assert_eq!(
            label(window, "toast-action-2"),
            if cfg!(target_os = "linux") {
                "Show in Folder"
            } else {
                "Show in Finder"
            }
        );
        assert!(!shows(window, "under-way"), "it ended");
    });
    click(cx, window, "toast-action");
    asks(cx, window, "export-run").await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-run-title"),
            "Exported 2 of 3 tables from shop"
        );
        assert!(label(window, "export-run-subtitle").starts_with("2 of 3 done · 1 failed · to "));
        let lines = run_lines(window);
        assert!(lines[1].starts_with("broken "), "{lines:?}");
        assert!(lines[1].contains("gone"), "{lines:?}");
    });
    assert_eq!(entries(&out), ["customers.csv", "slow.csv"]);
}

/// Run in Background leaves the toast with its progress; Export Tables… opens the same list again;
/// a toast of something else stands above it; Cancel of the toast keeps the files of the tables
/// done.
#[gpui_kit::test]
async fn it_runs_in_the_background_until_cancelled(cx: &mut TestAppContext) {
    let saved = shop(&format!("{SHOP}{ENDLESS}"));
    let (window, out, _) = window_on(cx, &saved).await;
    open_dialog(cx, window).await;
    tick_only(cx, window, &["customers", "endless"]);
    click(cx, window, "tables-confirm");
    asks(cx, window, "export-run").await;
    settle(cx, window, "a table done", |window, _| {
        label(window, "export-run-subtitle").starts_with("1 of 2 done")
    })
    .await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-run-title"),
            "Exporting 2 tables from shop"
        );
        assert_eq!(label(window, "export-run-hide"), "Run in Background");
        assert_eq!(label(window, "export-run-cancel"), "Cancel");
        assert!(run_lines(window)[1].starts_with("endless "));
        assert!(!shows(window, "under-way"), "the list shows it");
    });
    press(cx, window, "escape");
    closed(cx, window, "export-run").await;
    let progress = label_starting(cx, window, "under-way", "Exporting").await;
    assert_eq!(progress, "Exporting tables from shop · 1 of 2");

    menu_of(cx, window, "customers");
    click(cx, window, "menu-copy-name");
    label_starting(cx, window, "toast", "Copied").await;
    check(cx, window, |window| {
        let (above, below) = (
            window.find("toast").bounds(),
            window.find("under-way").bounds(),
        );
        assert!(above.bottom() < below.top(), "{above:?} over {below:?}");
        assert_eq!(above.right(), below.right());
    });

    // One at a time: the item shows the one that runs.
    menu_of(cx, window, "Tables");
    click(cx, window, "menu-export-tables");
    asks(cx, window, "export-run").await;
    check(cx, window, |window| {
        assert!(!shows(window, "tables-dialog"));
        assert!(!shows(window, "under-way"));
    });
    press(cx, window, "enter");
    closed(cx, window, "export-run").await;

    click(cx, window, "under-way-cancel");
    let toast = label_starting(cx, window, "toast", "Export cancelled").await;
    assert_eq!(
        toast,
        "Export cancelled. 1 table was written; endless was not."
    );
    check(cx, window, |window| assert!(!shows(window, "under-way")));
    assert_eq!(entries(&out), ["customers.csv"]);
    click(cx, window, "toast-action");
    asks(cx, window, "export-run").await;
    check(cx, window, |window| {
        assert_eq!(label(window, "export-run-title"), "Export cancelled");
        assert_eq!(run_lines(window)[1], "endless not written");
    });
}

/// Cancel of the list itself: it stays open and says how it ended, and no toast follows.
#[gpui_kit::test]
async fn cancel_in_the_list_says_the_end_there(cx: &mut TestAppContext) {
    let saved = shop(&format!("{SHOP}{ENDLESS}"));
    let (window, out, _) = window_on(cx, &saved).await;
    open_dialog(cx, window).await;
    tick_only(cx, window, &["endless"]);
    check(cx, window, |window| {
        assert_eq!(label(window, "tables-confirm"), "Export 1 Table");
    });
    click(cx, window, "tables-confirm");
    asks(cx, window, "export-run").await;
    settle(cx, window, "rows", |window, _| {
        run_lines(window)
            .first()
            .is_some_and(|line| !line.starts_with("endless 0 rows"))
    })
    .await;
    click(cx, window, "export-run-cancel");
    let outcome = label_starting(cx, window, "export-run-outcome", "Export cancelled").await;
    assert_eq!(outcome, "Export cancelled. No table was written.");
    check(cx, window, |window| {
        assert!(!shows(window, "export-run-finder"));
        assert!(!shows(window, "export-run-cancel"));
    });
    assert!(entries(&out).is_empty(), "{:?}", entries(&out));
    press(cx, window, "enter");
    closed(cx, window, "export-run").await;
    pause(cx).await;
    check(cx, window, |window| assert!(!shows(window, "toast")));
}

/// A file the export of a result is writing is named, and nothing starts.
#[gpui_kit::test]
async fn a_file_under_way_elsewhere_stops_it(cx: &mut TestAppContext) {
    let saved = shop(&format!("{SHOP}{ENDLESS}"));
    let (window, out, _) = window_on(cx, &saved).await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    click(cx, window, "editor-area");
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select * from endless", cx);
        keys(window, &["cmd-enter"], cx);
    });
    run_ended(cx, window).await;
    press(cx, window, "cmd-shift-e");
    asks(cx, window, "export-dialog").await;
    press(cx, window, "enter");
    closed(cx, window, "export-dialog").await;
    let path = out.join("customers.csv");
    cx.simulate_new_path_selection(|_| Some(path));
    asks(cx, window, "export-progress").await;

    open_dialog(cx, window).await;
    tick_only(cx, window, &["customers", "orders"]);
    click(cx, window, "tables-confirm");
    let problem = label_starting(cx, window, "tables-problem", "Another export").await;
    assert_eq!(
        problem,
        "Another export is writing customers.csv. Choose another folder, or wait until it ends."
    );
    tick_only(cx, window, &["orders"]);
    click(cx, window, "tables-confirm");
    asks(cx, window, "export-run-finder").await;
    press(cx, window, "enter");
    closed(cx, window, "export-run").await;

    // Quitting asks about the tab's export too (h).
    dispatch(cx, window, &Quit);
    asks(cx, window, "quit-dialog").await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "quit-title"),
            "Quit while an export is running?"
        );
        assert_eq!(
            label(window, "quit-explanation"),
            "The export stops, and its file is not written."
        );
        let row = label(window, ("quit-export", 0usize));
        assert!(row.ends_with(" exporting to customers.csv"), "{row}");
        assert_eq!(label(window, "quit-only"), "Quit");
    });
    press(cx, window, "enter");
    closed(cx, window, "quit-dialog").await;
    check(cx, window, |window| {
        assert!(shows(window, "export-progress"), "Enter is Cancel");
    });
    press(cx, window, "cmd-.");
    export_ended(cx, window).await;
}

/// Quitting while it runs in the background asks, and the question goes when the export ends first.
#[gpui_kit::test]
async fn quitting_asks_about_the_tables(cx: &mut TestAppContext) {
    let saved = shop(&format!("{SHOP}{ENDLESS}"));
    let (window, ..) = window_on(cx, &saved).await;
    open_dialog(cx, window).await;
    tick_only(cx, window, &["customers", "endless"]);
    click(cx, window, "tables-confirm");
    asks(cx, window, "export-run").await;
    settle(cx, window, "a table done", |window, _| {
        label(window, "export-run-subtitle").starts_with("1 of 2 done")
    })
    .await;
    dispatch(cx, window, &Quit);
    asks(cx, window, "quit-dialog").await;
    check(cx, window, |window| {
        assert!(!shows(window, "export-run"));
        assert_eq!(
            label(window, "quit-title"),
            "Quit while 1 table is exporting?"
        );
        assert_eq!(
            label(window, "quit-explanation"),
            "The export stops. Tables already written keep their files; the others leave nothing."
        );
        assert_eq!(
            label(window, ("quit-tables", 0usize)),
            "Export Tables shop 1 of 2 tables exported"
        );
    });
    press(cx, window, "escape");
    closed(cx, window, "quit-dialog").await;
    asks(cx, window, "under-way").await;
    click(cx, window, "under-way-cancel");
    label_starting(cx, window, "toast", "Export cancelled").await;
}

/// Disconnect closes what the tree and the tabs use; the export has connections of its own and goes
/// on.
#[gpui_kit::test]
async fn disconnecting_leaves_it_running(cx: &mut TestAppContext) {
    let saved = shop(&format!("{SHOP}{ENDLESS}"));
    let (window, ..) = window_on(cx, &saved).await;
    open_dialog(cx, window).await;
    tick_only(cx, window, &["endless"]);
    click(cx, window, "tables-confirm");
    asks(cx, window, "export-run").await;
    press(cx, window, "enter");
    asks(cx, window, "under-way").await;
    let mark: ElementId = ("connection-mark", 0usize).into();
    label_starting(cx, window, mark.clone(), "Connected").await;
    click(cx, window, mark.clone());
    settle(cx, window, "the connection to close", |window, _| {
        window
            .try_find(mark.clone())
            .is_none_or(|found| !found.label().unwrap_or_default().starts_with("Connected"))
    })
    .await;
    pause(cx).await;
    click(cx, window, "under-way-show");
    asks(cx, window, "export-run").await;
    let rows = |window: &Window| run_lines(window)[0].clone();
    let before = check(cx, window, rows);
    assert!(before.contains(" rows · "), "{before}");
    settle(cx, window, "more rows", |window, _| rows(window) != before).await;
    click(cx, window, "export-run-cancel");
    asks(cx, window, "export-run-outcome").await;
}

/// The smallest window (720 × 420) still has the buttons in sight with every field and message,
/// and the list keeps four tables, on Linux with the menu row over it too.
#[gpui_kit::test]
async fn it_fits_the_smallest_window(cx: &mut TestAppContext) {
    let saved = shop(SHOP);
    let (window, out, _) = window_on(cx, &saved).await;
    std::fs::write(out.join("orders.csv"), "old").unwrap();
    open_dialog(cx, window).await;
    let sizes = [(720., 420.), (1200., 760.), (1600., 1200.)];
    for (row, (width, height)) in [false, true]
        .into_iter()
        .flat_map(|row| sizes.map(|size| (row, size)))
    {
        cx.update(|cx| cx.set_global(InWindow(row)));
        cx.simulate_window_resize(window, size(px(width), px(height)));
        check(cx, window, |window| {
            let panel = window.find("tables-dialog").bounds();
            let confirm = window.find("tables-confirm").bounds();
            assert!(f32::from(panel.bottom()) <= height, "{height}: {panel:?}");
            assert!(confirm.bottom() <= panel.bottom(), "{height}: {confirm:?}");
            let list = window.find("tables-list").bounds();
            assert!(f32::from(list.size.height) >= 96., "{height}: {list:?}");
            assert!(shows(window, "tables-confirm"));
            assert!(shows(window, "tables-replaced"));
        });
    }
}

/// A schema with 1,000 tables: the dialog opens, filters and unticks without reading the disk
/// for each row it draws.
#[gpui_kit::test]
async fn a_thousand_tables(cx: &mut TestAppContext) {
    let sql: String = (0..1000)
        .map(|ix| format!("create table t{ix:04} (id integer);"))
        .collect();
    let saved = shop(&sql);
    let (window, out, _) = window_on(cx, &saved).await;
    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "tables-count"),
            "1,000 of 1,000 tables and views"
        );
        assert!(
            listed(window).len() < 20,
            "only the rows in sight are drawn"
        );
    });
    let started = Instant::now();
    click(cx, window, "tables-none");
    act(cx, window, |window, cx| {
        fill(window, "tables-filter", "t01", cx)
    });
    click(cx, window, "tables-all");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    looked(cx).await;
    check(cx, window, |window| {
        assert_eq!(label(window, "tables-confirm"), "Export 100 Tables");
    });
    click(cx, window, "tables-confirm");
    settle(cx, window, "the end", |window, _| {
        shows(window, "export-run-title")
            && label(window, "export-run-title") == "Exported 100 tables from shop"
    })
    .await;
    assert_eq!(entries(&out).len(), 100);
}

/// The schema, or database, of the tests on the servers.
const SCHEMA: &str = "qd_desktop_tables";

fn server_tables(text: &str, computed: &str) -> String {
    let others: String = (1..=6)
        .map(|ix| {
            format!(
                "create table {SCHEMA}.t{ix} (id integer primary key);
                 insert into {SCHEMA}.t{ix} values ({ix});"
            )
        })
        .collect();
    format!(
        "create table {SCHEMA}.orders (id integer primary key, note {text}, {computed});
         insert into {SCHEMA}.orders (id, note) values (1, 'one'), (2, null);
         {others}
         create view {SCHEMA}.paid as select id from {SCHEMA}.orders;"
    )
}

/// From the menu of the schema to its files; then from every schema, as INSERT statements.
async fn exports_a_schema(cx: &mut TestAppContext, url: &str, view: &str) {
    let saved = with_connection(url);
    let (window, out, _) = window_on(cx, &saved).await;
    open_node(cx, window, "shop", SCHEMA).await;
    menu_of(cx, window, SCHEMA);
    check(cx, window, |window| {
        let y = |id: &'static str| f32::from(window.find(id).bounds().origin.y);
        assert!(y("menu-export-tables") < y("menu-copy-name"));
        assert!(y("menu-copy-name") < y("menu-refresh"));
    });
    click(cx, window, "menu-export-tables");
    tables_listed(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(label(window, "tables-schema"), SCHEMA);
        let rows = listed(window);
        assert_eq!(rows[0], "✓ orders orders.csv");
        assert!(rows.contains(&view.to_owned()), "{rows:?}");
        assert_eq!(label(window, "tables-confirm"), "Export 7 Tables");
    });
    click(cx, window, "tables-confirm");
    asks(cx, window, "export-run-finder").await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-run-title"),
            "Exported 7 tables from shop",
            "{:?}",
            run_lines(window)
        );
    });
    assert_eq!(
        read(&out.join("orders.csv")),
        "id,note,doubled\n1,one,2\n2,,4\n"
    );
    assert_eq!(read(&out.join("t6.csv")), "id\n6\n");
    assert_eq!(entries(&out).len(), 7);
    press(cx, window, "enter");
    closed(cx, window, "export-run").await;

    menu_of(cx, window, SCHEMA);
    click(cx, window, "menu-export-tables");
    tables_listed(cx, window).await;
    click(cx, window, "tables-schema");
    click(cx, window, ("tables-schema-item", 0usize));
    settle(cx, window, "every schema", |window, _| {
        label(window, "tables-schema") == "All schemas" && shows(window, "tables-count")
    })
    .await;
    click(cx, window, "tables-none");
    act(cx, window, |window, cx| {
        fill(window, "tables-filter", SCHEMA, cx)
    });
    click(cx, window, "tables-all");
    click(cx, window, "format-insert");
    looked(cx).await;
    check(cx, window, |window| {
        assert_eq!(
            listed(window)[0],
            format!("✓ {SCHEMA}.orders {SCHEMA}.orders.sql")
        );
    });
    click(cx, window, "tables-confirm");
    asks(cx, window, "export-run-finder").await;
    let orders = read(&out.join(format!("{SCHEMA}.orders.sql")));
    assert!(orders.contains("'one'"), "{orders}");
    assert!(!orders.contains("doubled"), "{orders}");
    check(cx, window, |window| {
        assert!(label(window, "export-run-title").starts_with("Exported "));
        assert!(!label(window, "export-run-subtitle").contains("failed"));
    });
}

#[gpui_kit::test]
async fn postgres_a_schema_and_every_schema(cx: &mut TestAppContext) {
    let url = postgres_url();
    let tables = server_tables(
        "text",
        "doubled integer generated always as (id * 2) stored",
    );
    build(
        &url,
        &format!(
            "drop schema if exists {SCHEMA} cascade;
             create schema {SCHEMA};
             {tables}
             create materialized view {SCHEMA}.kept as select id from {SCHEMA}.orders;"
        ),
    );
    exports_a_schema(cx, &url, "kept materialized view").await;
    build(&url, &format!("drop schema {SCHEMA} cascade;"));
}

async fn mysql_family(cx: &mut TestAppContext, root: &str, url: &str) {
    let tables = server_tables(
        "varchar(20)",
        "doubled integer generated always as (id * 2) stored",
    );
    build(
        root,
        &format!(
            "drop database if exists {SCHEMA};
             create database {SCHEMA};
             grant all on {SCHEMA}.* to 'qd'@'%';
             {tables}"
        ),
    );
    exports_a_schema(cx, url, "paid view").await;
    build(root, &format!("drop database {SCHEMA};"));
}

#[gpui_kit::test]
async fn mysql_a_database_and_every_database(cx: &mut TestAppContext) {
    mysql_family(cx, &mysql_root_url(), &mysql_url()).await;
}

fn mysql_root_url() -> String {
    std::env::var("QD_TEST_MYSQL_ROOT_URL").unwrap_or_else(|_| {
        "mysql://root:qd_test@127.0.0.1:53306/qd_test?get_server_public_key=on".to_owned()
    })
}

/// Ticks one table of `database` at a time: whether the dialog warns of `FLOAT` in 6 digits for
/// `measures`, which has one, and for `plain`, which has a `DOUBLE`.
async fn floats_warned(cx: &mut TestAppContext, database: &str, option: &str) -> [bool; 2] {
    let root = mysql_root_url();
    build(
        &root,
        &format!(
            "drop database if exists {database};
             create database {database};
             grant all on {database}.* to 'qd'@'%';
             create table {database}.measures (id integer primary key, f float);
             create table {database}.plain (id integer primary key, d double);"
        ),
    );
    let url = mysql_url();
    let joint = if url.contains('?') { '&' } else { '?' };
    let saved = with_connection(&format!("{url}{joint}{option}"));
    let (window, _, _) = window_on(cx, &saved).await;
    open_node(cx, window, "shop", database).await;
    menu_of(cx, window, database);
    click(cx, window, "menu-export-tables");
    tables_listed(cx, window).await;
    let mut warned = [false; 2];
    for (ix, table) in ["measures", "plain"].into_iter().enumerate() {
        tick_only(cx, window, &[table]);
        looked(cx).await;
        warned[ix] = check(cx, window, |window| {
            window.try_find("tables-short-floats").map(|found| {
                assert_eq!(
                    found.label(),
                    Some(
                        "FLOAT columns will have 6 digits: Exact FLOAT values is off for this \
                         connection."
                    )
                );
            })
        })
        .is_some();
    }
    build(&root, &format!("drop database {database};"));
    warned
}

/// With Exact FLOAT values off, a table ticked with a `FLOAT` is warned of.
#[gpui_kit::test]
async fn mysql_a_table_with_a_float_is_warned_of(cx: &mut TestAppContext) {
    let warned = floats_warned(cx, "qd_desktop_floats_off", "exact_floats=off").await;
    assert_eq!(warned, [true, false]);
}

/// On, as it is at first, nothing is said.
#[gpui_kit::test]
async fn mysql_floats_have_every_digit_by_default(cx: &mut TestAppContext) {
    let warned = floats_warned(cx, "qd_desktop_floats_on", "exact_floats=on").await;
    assert_eq!(warned, [false, false]);
}

#[gpui_kit::test]
async fn mariadb_a_database_and_every_database(cx: &mut TestAppContext) {
    let root = std::env::var("QD_TEST_MARIADB_ROOT_URL")
        .unwrap_or_else(|_| "mysql://root:qd_test@127.0.0.1:53307/qd_test".to_owned());
    let url = std::env::var("QD_TEST_MARIADB_URL")
        .unwrap_or_else(|_| "mysql://qd:qd_test@127.0.0.1:53307/qd_test".to_owned());
    mysql_family(cx, &root, &url).await;
}

#[gpui_kit::test]
async fn sqlserver_a_schema_and_every_schema(cx: &mut TestAppContext) {
    let url = std::env::var("QD_TEST_SQLSERVER_URL")
        .unwrap_or_else(|_| "sqlserver://qd:qd_test@127.0.0.1:51433/qd_test".to_owned());
    let gone: String = std::iter::once(format!("drop view if exists {SCHEMA}.paid;"))
        .chain(
            ["orders", "t1", "t2", "t3", "t4", "t5", "t6"]
                .map(|table| format!("drop table if exists {SCHEMA}.{table};")),
        )
        .chain([format!("drop schema if exists {SCHEMA};")])
        .collect();
    let tables = server_tables("nvarchar(20)", "doubled as (id * 2)");
    build(&url, &format!("{gone} create schema {SCHEMA}; {tables}"));
    exports_a_schema(cx, &url, "paid view").await;
    build(&url, &gone);
}
