//! Suggestions in the editor, on a SQLite file and the PostgreSQL and MySQL of
//! `docker/compose.yml`.

use std::sync::atomic::Ordering;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, ClipboardItem, TestAppContext, Window};
use qd_desktop::suggest::ItemKind;

#[allow(dead_code)]
mod common;

use common::*;

/// Made for these tests and nothing else.
const NAMESPACE: &str = "qd_desktop_suggest";

/// What each row is. The icon follows it, and an icon has no label to find.
fn kinds(window: &Window, cx: &App) -> Vec<ItemKind> {
    main_window(window, cx)
        .read(cx)
        .active_query()
        .expect("a query tab")
        .read(cx)
        .suggest()
        .read(cx)
        .menu()
        .map(|menu| menu.items.iter().map(|item| item.kind).collect())
        .unwrap_or_default()
}

fn note(window: &Window, ix: usize) -> String {
    window
        .find(suggestion(ix))
        .description()
        .unwrap_or_default()
        .to_owned()
}

fn footer(window: &Window) -> String {
    window
        .try_find("suggest-footer")
        .and_then(|found| found.label().map(str::to_owned))
        .unwrap_or_default()
}

async fn footer_says(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    settle(cx, window, text, |window, _| footer(window) == text).await;
}

/// A query tab on the first connection, after a run: the run connects the names too.
async fn ran_once(cx: &mut TestAppContext, window: AnyWindowHandle) {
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
}

fn shop_file() -> std::path::PathBuf {
    let path = sqlite_file("suggest.db");
    build(
        &format!("sqlite://{}", path.display()),
        "create table customers (id integer primary key, email text not null unique, name text);
         create table \"order\" (
           id integer primary key,
           customer_id integer references customers (id),
           total numeric(12,2));
         create view open_orders as select id, total from \"order\";",
    );
    path
}

#[gpui_kit::test]
async fn sqlite_suggests_tables_and_columns(cx: &mut TestAppContext) {
    let path = shop_file();
    let saved = store(&[("shop", &format!("sqlite://{}", path.display()))]);
    let window = open(cx, &saved);
    ran_once(cx, window).await;

    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select * from cu", cx);
    });
    assert_eq!(suggests(cx, window, "customers").await, ["customers"]);
    act(cx, window, |window, _| {
        assert_eq!(note(window, 0), "table");
        assert_eq!(footer(window), "main.customers · table");
    });
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    act(cx, window, |window, cx| {
        assert!(!shows(window, "suggest-menu"));
        assert_eq!(editor_text(window, cx), "select * from customers");
    });

    // A column where a column is wanted, ahead of the keywords that match too.
    act(cx, window, |window, cx| type_text(window, " where e", cx));
    suggests(cx, window, "email").await;
    act(cx, window, |window, _| {
        assert_eq!(footer(window), "customers.email · not null");
    });
    act(cx, window, |window, cx| keys(window, &["escape"], cx));
    act(cx, window, |window, cx| {
        assert!(!shows(window, "suggest-menu"));
        assert_eq!(editor_text(window, cx), "select * from customers where e");
    });

    // Nothing typed after `alias.`: the columns in the table's order.
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select * from customers c where c.", cx);
    });
    assert_eq!(suggests(cx, window, "id").await, ["id", "email", "name"]);
    act(cx, window, |window, cx| {
        // The key from the read of the columns; the tree never opened the table.
        assert_eq!(
            kinds(window, cx),
            [ItemKind::KeyColumn, ItemKind::Column, ItemKind::Column]
        );
        assert_eq!(note(window, 0), "INTEGER");
        keys(window, &["down", "tab"], cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            editor_text(window, cx),
            "select * from customers c where c.email"
        );
    });

    // A keyword as a table name goes in quoted, and the menu says so.
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select * from ord", cx);
    });
    suggests(cx, window, "order").await;
    act(cx, window, |window, _| {
        assert_eq!(note(window, 0), "table · inserts \"order\"");
        assert_eq!(
            footer(window),
            "main.order · table. ORDER is a keyword, so the name is quoted."
        );
    });
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    act(cx, window, |window, cx| {
        assert_eq!(editor_text(window, cx), "select * from \"order\"");
    });

    // A space closes the menu and keeps what was typed.
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select * from op", cx);
    });
    suggests(cx, window, "open_orders").await;
    act(cx, window, |window, cx| type_text(window, " ", cx));
    act(cx, window, |window, cx| {
        assert!(!shows(window, "suggest-menu"));
        assert_eq!(editor_text(window, cx), "select * from op ");
    });
}

/// The menu opens on typing. A paste that ends where a table name goes opens nothing, from the keys
/// or the editor's menu, even one as long as the selection it replaces.
#[gpui_kit::test]
async fn a_paste_opens_no_menu(cx: &mut TestAppContext) {
    let path = shop_file();
    let saved = store(&[("shop", &format!("sqlite://{}", path.display()))]);
    let window = open(cx, &saved);
    ran_once(cx, window).await;

    // Typed, the same place opens it: the names are read.
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select * from cu", cx);
    });
    suggests(cx, window, "customers").await;
    act(cx, window, |window, cx| keys(window, &["escape"], cx));

    cx.write_to_clipboard(ClipboardItem::new_string("select * from cu".into()));
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a", "cmd-v"], cx)
    });
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert_eq!(editor_text(window, cx), "select * from cu");
        assert!(!shows(window, "suggest-menu"));
    });

    // Typing after the paste does.
    act(cx, window, |window, cx| type_text(window, "s", cx));
    suggests(cx, window, "customers").await;
    act(cx, window, |window, cx| keys(window, &["escape"], cx));

    cx.write_to_clipboard(ClipboardItem::new_string("select * from ope".into()));
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a", "cmd-v"], cx)
    });
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert_eq!(editor_text(window, cx), "select * from ope");
        assert!(!shows(window, "suggest-menu"));
    });

    act(cx, window, |window, cx| {
        keys(window, &["cmd-a", "backspace"], cx)
    });
    act(cx, window, |window, cx| {
        window.right_click("editor-area", cx)
    });
    act(cx, window, |window, cx| window.click("menu-paste", cx));
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert_eq!(editor_text(window, cx), "select * from ope");
        assert!(!shows(window, "suggest-menu"));
    });
}

/// Typing never connects; the menu offers keywords and says how to get names.
#[gpui_kit::test]
async fn keywords_only_until_cmd_i_connects(cx: &mut TestAppContext) {
    let path = shop_file();
    let saved = store(&[("shop", &format!("sqlite://{}", path.display()))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, "select * from cu", cx)
    });
    footer_says(
        cx,
        window,
        &format!(
            "Keywords only: not connected to shop yet. Press {} to connect and add table and \
             column names.",
            shown_key("cmd-i")
        ),
    )
    .await;
    act(cx, window, |window, _| {
        assert!(!suggestions(window).contains(&"customers".to_owned()));
    });

    act(cx, window, |window, cx| keys(window, &["cmd-i"], cx));
    suggests(cx, window, "customers").await;
    act(cx, window, |window, _| {
        assert_eq!(footer(window), "main.customers · table");
    });

    // Cmd+I before a word is typed: keywords, then in the case being typed.
    act(cx, window, |window, cx| {
        keys(window, &["escape", "cmd-a", "backspace"], cx);
    });
    act(cx, window, |window, _| {
        assert!(!shows(window, "suggest-menu"))
    });
    act(cx, window, |window, cx| keys(window, &["cmd-i"], cx));
    suggests(cx, window, "AS").await;
    act(cx, window, |window, cx| type_text(window, "sel", cx));
    suggests(cx, window, "SELECT").await;
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    act(cx, window, |window, cx| {
        assert_eq!(editor_text(window, cx), "select");
    });
}

/// Where a keyword goes, the first letter typed opens the keywords, with phrases as one item; Tab
/// takes the item, Enter only after the arrows; a whole keyword with nothing longer shuts the menu.
#[gpui_kit::test]
async fn keywords_open_as_typed(cx: &mut TestAppContext) {
    let path = shop_file();
    let saved = store(&[("shop", &format!("sqlite://{}", path.display()))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));

    act(cx, window, |window, cx| type_text(window, "sel", cx));
    assert_eq!(
        suggests(cx, window, "SELECT").await,
        ["SELECT", "SELECT DISTINCT"]
    );
    act(cx, window, |window, cx| keys(window, &["tab"], cx));
    act(cx, window, |window, cx| {
        assert!(!shows(window, "suggest-menu"));
        assert_eq!(editor_text(window, cx), "select");
    });

    act(cx, window, |window, cx| {
        type_text(window, " * from customers gro", cx)
    });
    assert_eq!(
        suggests(cx, window, "GROUP").await,
        ["GROUP", "GROUPS", "GROUP BY"]
    );
    act(cx, window, |window, cx| {
        keys(window, &["down", "down", "tab"], cx)
    });
    act(cx, window, |window, cx| {
        assert!(!shows(window, "suggest-menu"));
        assert_eq!(editor_text(window, cx), "select * from customers group by");
    });

    // A statement's phrases at its start only, SQLite's own among them.
    act(cx, window, |window, cx| type_text(window, " name ins", cx));
    settle(cx, window, "keywords after a name", |window, _| {
        suggestions(window).contains(&"INSTEAD".to_owned())
    })
    .await;
    act(cx, window, |window, _| {
        assert!(!suggestions(window).contains(&"INSERT INTO".to_owned()));
    });
    act(cx, window, |window, cx| {
        keys(window, &["escape", "cmd-a"], cx);
        type_text(window, "INS", cx);
    });
    assert_eq!(
        suggests(cx, window, "INSERT").await,
        [
            "INSERT",
            "INSTEAD",
            "INSERT INTO",
            "INSERT OR IGNORE INTO",
            "INSERT OR REPLACE INTO"
        ]
    );
    act(cx, window, |window, cx| {
        keys(window, &["down", "down", "tab"], cx)
    });
    act(cx, window, |window, cx| {
        assert_eq!(editor_text(window, cx), "INSERT INTO");
    });

    // A name where a keyword could go stays as typed: Enter makes a new line.
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select * from customers c", cx);
    });
    settle(cx, window, "keywords for the alias", |window, _| {
        !suggestions(window).is_empty()
    })
    .await;
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    act(cx, window, |window, cx| {
        assert!(!shows(window, "suggest-menu"));
        assert_eq!(editor_text(window, cx), "select * from customers c\n");
    });

    // After the arrows Enter takes the item; typing on gives Enter back to the editor.
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select * from customers gr", cx);
    });
    suggests(cx, window, "GROUP").await;
    act(cx, window, |window, cx| keys(window, &["down"], cx));
    act(cx, window, |window, cx| type_text(window, "o", cx));
    suggests(cx, window, "GROUP").await;
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    act(cx, window, |window, cx| {
        assert_eq!(editor_text(window, cx), "select * from customers gro\n");
    });
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select * from customers gro", cx);
    });
    suggests(cx, window, "GROUP").await;
    act(cx, window, |window, cx| {
        keys(window, &["down", "down", "enter"], cx)
    });
    act(cx, window, |window, cx| {
        assert!(!shows(window, "suggest-menu"));
        assert_eq!(editor_text(window, cx), "select * from customers group by");
    });

    // A whole keyword with nothing longer: no menu, and Enter makes a new line.
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select * from customers wher", cx);
    });
    suggests(cx, window, "WHERE").await;
    act(cx, window, |window, cx| type_text(window, "e", cx));
    pause(cx).await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "suggest-menu"))
    });
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    act(cx, window, |window, cx| {
        assert_eq!(editor_text(window, cx), "select * from customers where\n");
    });
}

/// A run closes the menu that opened as typed; it stayed over the editor after the result, still
/// saying the tab was not connected.
#[gpui_kit::test]
async fn a_run_closes_the_keyword_menu(cx: &mut TestAppContext) {
    let path = shop_file();
    let saved = store(&[("shop", &format!("sqlite://{}", path.display()))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, "select * from customers c", cx)
    });
    settle(cx, window, "keywords for the alias", |window, _| {
        !suggestions(window).is_empty()
    })
    .await;

    act(cx, window, |window, cx| keys(window, &["cmd-enter"], cx));
    label_starting(cx, window, "result-rows", "0 rows").await;
    act(cx, window, |window, cx| {
        assert!(!shows(window, "suggest-menu"));
        assert_eq!(editor_text(window, cx), "select * from customers c");
    });
}

/// `Cmd+Enter` before the menu of the last letter is there: the look for it ends with the run, and
/// no menu opens over the result. The keys are two updates, as in the app, with no time for the
/// look between them.
#[gpui_kit::test]
async fn a_run_right_after_typing_opens_no_menu(cx: &mut TestAppContext) {
    let path = shop_file();
    let saved = store(&[("shop", &format!("sqlite://{}", path.display()))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, "select * from customers c", cx)
    });
    act(cx, window, |window, cx| {
        assert!(!shows(window, "suggest-menu"), "still looking");
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "0 rows").await;
    pause(cx).await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "suggest-menu"));
    });

    act(cx, window, |window, cx| type_text(window, "u", cx));
    settle(cx, window, "the next letter opens it", |window, _| {
        !suggestions(window).is_empty()
    })
    .await;
}

/// A dialog takes the cursor from the editor, and the menu goes with it.
#[gpui_kit::test]
async fn a_dialog_closes_the_menu(cx: &mut TestAppContext) {
    let path = shop_file();
    let saved = store(&[("shop", &format!("sqlite://{}", path.display()))]);
    let window = open(cx, &saved);
    ran_once(cx, window).await;
    act(cx, window, |window, _| window.activate_window());
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select * from cu", cx);
    });
    suggests(cx, window, "customers").await;

    act(cx, window, |window, cx| keys(window, &["cmd-shift-e"], cx));
    settle(cx, window, "the export dialog", |window, _| {
        shows(window, "export-dialog")
    })
    .await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "suggest-menu"));
    });
}

/// Needs the PostgreSQL of `docker/compose.yml`.
#[gpui_kit::test]
async fn postgres_quotes_capitals_and_reads_the_keychain_on_cmd_i(cx: &mut TestAppContext) {
    build(
        &postgres_url(),
        &format!(
            "drop schema if exists {NAMESPACE} cascade;
             create schema {NAMESPACE};
             create table {NAMESPACE}.\"Invoice\" (id integer primary key, total numeric);
             create table {NAMESPACE}.items (id integer primary key, \"Name\" text, sku text);"
        ),
    );
    let (saved, counting, _) = saved_with_password("pg", &postgres_url());
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, &format!("select * from {NAMESPACE}.it"), cx);
    });
    footer_says(
        cx,
        window,
        &format!(
            "Keywords only: not connected to pg yet. Press {} to connect and add table and \
             column names.",
            shown_key("cmd-i")
        ),
    )
    .await;
    pause(cx).await;
    assert_eq!(counting.reads.load(Ordering::SeqCst), 0);

    act(cx, window, |window, cx| keys(window, &["cmd-i"], cx));
    assert_eq!(suggests(cx, window, "items").await, ["items"]);
    assert_eq!(counting.reads.load(Ordering::SeqCst), 1);
    act(cx, window, |window, cx| {
        keys(window, &["backspace", "backspace"], cx);
        type_text(window, "Inv", cx);
    });
    suggests(cx, window, "Invoice").await;
    act(cx, window, |window, _| {
        assert_eq!(note(window, 0), "table · inserts \"Invoice\"");
        assert_eq!(
            footer(window),
            format!("{NAMESPACE}.Invoice · table. The name has capitals, so it is quoted.")
        );
    });
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    act(cx, window, |window, cx| {
        assert_eq!(
            editor_text(window, cx),
            format!("select * from {NAMESPACE}.\"Invoice\"")
        );
        type_text(window, " o where o.", cx);
    });
    assert_eq!(suggests(cx, window, "id").await, ["id", "total"]);
    act(cx, window, |window, cx| {
        assert_eq!(kinds(window, cx), [ItemKind::KeyColumn, ItemKind::Column]);
    });

    act(cx, window, |window, cx| {
        keys(window, &["escape", "cmd-a"], cx);
        type_text(
            window,
            &format!("select * from {NAMESPACE}.items i where i."),
            cx,
        );
    });
    assert_eq!(suggests(cx, window, "id").await, ["id", "Name", "sku"]);
    act(cx, window, |window, cx| {
        assert_eq!(
            kinds(window, cx),
            [ItemKind::KeyColumn, ItemKind::Column, ItemKind::Column]
        );
    });
    act(cx, window, |window, cx| {
        keys(window, &["down", "enter"], cx)
    });
    act(cx, window, |window, cx| {
        assert!(editor_text(window, cx).ends_with("where i.\"Name\""));
    });
    assert_eq!(counting.reads.load(Ordering::SeqCst), 1);
}

/// Needs the MySQL 8.4 of `docker/compose.yml`; `qd` may not create databases, so `root` builds
/// the tables.
#[gpui_kit::test]
async fn mysql_quotes_with_backticks(cx: &mut TestAppContext) {
    let root_url = std::env::var("QD_TEST_MYSQL_ROOT_URL").unwrap_or_else(|_| {
        "mysql://root:qd_test@127.0.0.1:53306/qd_test?get_server_public_key=on".to_owned()
    });
    build(
        &root_url,
        &format!(
            "drop database if exists {NAMESPACE};
             create database {NAMESPACE};
             grant all on {NAMESPACE}.* to 'qd'@'%';
             create table {NAMESPACE}.`order` (
               id int not null primary key,
               total decimal(12,2));"
        ),
    );
    let (saved, _, _) = saved_with_password("my", &mysql_url());
    let window = open(cx, &saved);
    ran_once(cx, window).await;
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, &format!("select * from {NAMESPACE}.ord"), cx);
    });
    suggests(cx, window, "order").await;
    act(cx, window, |window, _| {
        assert_eq!(note(window, 0), "table · inserts `order`");
    });
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    act(cx, window, |window, cx| {
        assert_eq!(
            editor_text(window, cx),
            format!("select * from {NAMESPACE}.`order`")
        );
        type_text(window, " o where o.", cx);
    });
    assert_eq!(suggests(cx, window, "id").await, ["id", "total"]);
    act(cx, window, |window, cx| {
        assert_eq!(kinds(window, cx), [ItemKind::KeyColumn, ItemKind::Column]);
    });
}
