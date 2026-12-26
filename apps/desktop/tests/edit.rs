//! Editing cells in the window: whether a result can be edited and why not, the cell editor, the
//! edit bar and the cell's menu, the preview of the statements, and what a save leaves in the grid,
//! Messages and the history. Rows added and marked to delete at the end. SQLite files in the temp
//! directory; the tests named `postgres_` and `mysql_` need the databases of `docker/compose.yml`.
//!
//! The table's events and the cell editor's reach the tab when an update ends, so each click and
//! key is an update of its own, as when a person does it.

use std::time::{Duration, Instant};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    Action as _, AnyWindowHandle, App, AppContext as _, ElementId, Modifiers, TestAppContext,
    Window, px,
};
use qd_core::{ConnectionConfig, Value, value_text};
use qd_desktop::history::History;
use qd_engine::{Engine, Outcome, RunState, Secrets, Settings};
use qd_store::{
    AddOptions, Environment, EnvironmentColor, EnvironmentId, HistoryQuery, Prompt, Safety,
};

#[allow(dead_code)]
mod common;

use common::*;

const ORDERS: &str = "create table orders(
         id integer primary key,
         status text not null check (status <> 'lost'),
         note text,
         amount real
     );
     insert into orders values
         (1, 'paid', null, 64.5),
         (2, 'pending', '', 129.5),
         (3, 'paid', 'gift wrap', 284.25);";

const EDITABLE: &str = "main.orders · editable";

fn sqlite_url(name: &str) -> String {
    format!("sqlite://{}", sqlite_file(name).display())
}

fn manual_commit() -> Environment {
    Environment {
        id: EnvironmentId::new(),
        name: "Desk".into(),
        label: "Desk".into(),
        color: EnvironmentColor::Amber,
        read_only: false,
        safety: Safety {
            confirm: false,
            manual_commit: true,
            idle_close: None,
            idle_rollback: None,
        },
    }
}

#[derive(Default)]
struct Setup {
    environment: Option<Environment>,
    read_only: bool,
    history: bool,
}

/// A connection `name` on `url` and a window with a tab of it.
async fn window_of(
    cx: &mut TestAppContext,
    name: &str,
    url: &str,
    setup: Setup,
) -> AnyWindowHandle {
    let saved = store(&[]);
    let environment = setup.environment.map(|environment| {
        saved.store.add_environment(&environment).unwrap();
        environment.id
    });
    let (config, password) = ConnectionConfig::from_url(url).unwrap();
    saved
        .store
        .add(
            name,
            &config,
            AddOptions {
                environment,
                read_only: setup.read_only,
                ..AddOptions::default()
            },
            password.as_ref(),
            Prompt::Never,
        )
        .unwrap();
    start(cx, &saved, None);
    if setup.history {
        let path = empty_dir().join("history.sqlite");
        cx.update(|cx| cx.set_global(History::open(Some(path))));
    }
    let window = open_window(cx);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    window
}

/// `orders` in a SQLite file of its own, as connection `shop`.
async fn shop(cx: &mut TestAppContext, file: &str, setup: Setup) -> (AnyWindowHandle, String) {
    let url = sqlite_url(file);
    build(&url, ORDERS);
    let window = window_of(cx, "shop", &url, setup).await;
    (window, url)
}

/// Runs `sql` in the tab, for statements whose result is not looked at.
async fn run(cx: &mut TestAppContext, window: AnyWindowHandle, sql: &str) {
    click(cx, window, "editor-area");
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, sql, cx);
        keys(window, &["cmd-enter"], cx);
    });
    run_ended(cx, window).await;
}

/// Runs `sql` and waits for the footer to say whether its result can be edited.
async fn select(cx: &mut TestAppContext, window: AnyWindowHandle, sql: &str, footer: &str) {
    run(cx, window, sql).await;
    let said = label_starting(cx, window, "edit-state", footer).await;
    assert_eq!(said, footer, "{sql}");
}

/// Commit or Rollback of the bar has done all it does: the transaction bar can say so before.
async fn ended(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the end of the transaction", |window, cx| {
        let main = main_window(window, cx);
        !main.read(cx).active_query().unwrap().read(cx).is_ending()
    })
    .await;
}

/// A test window is not active until asked, and fields of an inactive window never lose focus:
/// the large editor stays open after a click elsewhere, the editor's suggestions stay up.
fn activate(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
}

/// Runs `sql` over a result with cells not saved: the app asks first, and Discard Edits lets it
/// run.
async fn run_discarding(cx: &mut TestAppContext, window: AnyWindowHandle, sql: &str) {
    start_run(cx, window, sql);
    asks(cx, window, "unsaved-dialog").await;
    click(cx, window, "unsaved-discard");
    run_ended(cx, window).await;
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

fn visible(window: &Window, id: impl Into<ElementId>) -> bool {
    window.try_find(id).is_some_and(|found| found.visible())
}

fn text_at(window: &Window, row: usize, col: usize) -> String {
    label(window, cell(row, col))
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, move |window, cx| window.click(id, cx));
}

fn double_click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, move |window, cx| window.double_click(id, cx));
}

fn right_click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, move |window, cx| window.right_click(id, cx));
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    act(cx, window, |window, cx| keys(window, &[key], cx));
}

fn write(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    act(cx, window, |window, cx| type_text(window, text, cx));
}

/// Double-clicks a cell, types `text` over what it held, then presses `key`.
fn edit(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    row: usize,
    col: usize,
    text: &str,
    key: &str,
) {
    double_click(cx, window, cell(row, col));
    check(cx, window, |window| {
        assert_eq!(
            editor_cell(window),
            Some(cell(row, col)),
            "the editor opens on {row}, {col}"
        )
    });
    write(cx, window, text);
    press(cx, window, key);
}

/// The cell the editor is in, by the cell element it is drawn in.
fn editor_cell(window: &Window) -> Option<ElementId> {
    let editor = window.try_find("cell-editor")?;
    editor
        .path()
        .iter()
        .find(|id| {
            matches!(id, ElementId::Name(name) if name.starts_with("table-cell-")
                || name.starts_with("table-cell:"))
        })
        .cloned()
}

fn check<T>(cx: &mut TestAppContext, window: AnyWindowHandle, f: impl FnOnce(&Window) -> T) -> T {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        f(window)
    })
    .unwrap()
}

async fn notice(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str) -> String {
    label_starting(cx, window, "edit-notice", start).await
}

async fn saved(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    let text = notice(cx, window, "Saved ").await;
    run_ended(cx, window).await;
    text
}

/// Review & Save…, then waits for the preview.
async fn review(cx: &mut TestAppContext, window: AnyWindowHandle) {
    click(cx, window, "review-edits");
    settle(cx, window, "the preview", |window, _| {
        shows(window, "save-dialog")
    })
    .await;
}

fn show_messages(window: &mut Window, cx: &mut App) {
    if window.try_find("messages-tab").is_some() && !shows(window, "messages") {
        window.click("messages-tab", cx);
        window.render_frame(cx);
    }
}

/// Back from Messages, where a rollback the user did not ask for is said, to the result.
async fn back_to_result(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the notice", |window, _| {
        shows(window, "messages-notice")
    })
    .await;
    act(cx, window, |window, cx| {
        let ix = (0..16usize)
            .rev()
            .find(|&ix| visible(window, ("result-tab", ix)))
            .expect("a result tab");
        window.click(("result-tab", ix), cx);
    });
}

fn messages(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    act(cx, window, show_messages);
    check(cx, window, message_lines)
}

/// The yellow dot of a tab whose result has cells edited and not saved.
fn tab_dot(window: &Window) -> bool {
    (0..8usize).any(|ix| visible(window, ("edits", ix)))
}

fn stressed(window: &Window) -> bool {
    window.find("edit-state").description() == Some("stressed")
}

fn failed_row(cx: &mut TestAppContext, window: AnyWindowHandle) -> Option<usize> {
    cx.update_window(window, |_, window, cx| {
        let main = main_window(window, cx);
        let main = main.read(cx);
        let tab = main.active_query().unwrap().read(cx);
        let table = tab.results().shown_slot().unwrap().table.clone().unwrap();
        table.read(cx).delegate().edit.failed
    })
    .unwrap()
}

/// Cells edited to text, to an empty string and to NULL; the edit bar and the tab's dot; the
/// preview and Copy SQL; Run writes what the grid shows, Messages has the statements and the
/// history keeps them as one run.
#[gpui_kit::test]
async fn sqlite_edit_review_and_save(cx: &mut TestAppContext) {
    let setup = Setup {
        history: true,
        ..Setup::default()
    };
    let (window, url) = shop(cx, "save.sqlite", setup).await;
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    check(cx, window, |window| {
        assert!(visible(window, ("column-key", 0usize)), "id is the key");
        assert!(window.try_find(("column-key", 1usize)).is_none());
        assert!(window.try_find("edit-bar").is_none());
    });

    edit(cx, window, 0, 2, "shipped", "enter");
    check(cx, window, |window| {
        assert!(window.try_find("cell-editor").is_none());
        assert_eq!(text_at(window, 0, 2), "shipped");
        assert_eq!(label(window, "edit-bar"), "1 row changed · 1 cell");
        assert!(tab_dot(window), "the tab's yellow dot");
    });

    // NULL to an empty string: typed and deleted, the empty text counts.
    edit(cx, window, 0, 3, "x", "backspace");
    press(cx, window, "enter");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 3), "");
        assert_eq!(label(window, "edit-bar"), "1 row changed · 2 cells");
    });

    // An empty string to NULL: Cmd+Shift+N on the selected cell.
    click(cx, window, cell(1, 3));
    press(cx, window, "cmd-shift-n");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 1, 3), "NULL");
        assert_eq!(label(window, "edit-bar"), "2 rows changed · 3 cells");
    });

    // A value opened and closed, a value kept as it was, a value typed back to what it was:
    // no edit.
    double_click(cx, window, cell(2, 4));
    press(cx, window, "escape");
    double_click(cx, window, cell(2, 2));
    press(cx, window, "enter");
    edit(cx, window, 2, 3, "gift wrap!", "backspace");
    press(cx, window, "enter");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 2, 3), "gift wrap");
        assert_eq!(label(window, "edit-bar"), "2 rows changed · 3 cells")
    });

    review(cx, window).await;
    let sql = check(cx, window, |window| {
        assert_eq!(label(window, "save-title"), "Save changes to main.orders?");
        assert_eq!(
            label(window, "save-explanation"),
            "2 statements on shop, in one transaction. Each must change exactly one row, or \
             nothing is saved."
        );
        assert_eq!(label(window, "run-save"), "Run 2 Statements");
        label(window, "save-sql")
    });
    let lines: Vec<&str> = sql.lines().collect();
    assert_eq!(lines.first(), Some(&"begin;"), "{sql}");
    assert_eq!(lines.last(), Some(&"commit;"), "{sql}");
    assert_eq!(
        sql.matches("update \"main\".\"orders\" set ").count(),
        2,
        "{sql}"
    );
    click(cx, window, "copy-sql");
    assert_eq!(clipboard(cx), sql, "Copy SQL copies what the preview shows");
    check(cx, window, |window| {
        assert!(shows(window, "save-dialog"), "Copy SQL keeps it open")
    });

    press(cx, window, "enter");
    let text = saved(cx, window).await;
    assert!(
        text.starts_with("Saved 2 rows of main.orders in ")
            && text.ends_with(" ms. The grid shows the values the server stored."),
        "{text}"
    );
    check(cx, window, |window| {
        assert!(!shows(window, "save-dialog"));
        assert!(window.try_find("edit-bar").is_none());
        assert!(!tab_dot(window));
        assert_eq!(text_at(window, 0, 2), "shipped");
        assert_eq!(text_at(window, 0, 3), "");
        assert_eq!(text_at(window, 1, 3), "NULL");
    });
    assert_eq!(
        query(&url, "select status, note from orders order by id"),
        [["shipped", ""], ["pending", "NULL"], ["paid", "gift wrap"]]
    );
    let updated: Vec<String> = messages(cx, window)
        .into_iter()
        .filter(|line| line.ends_with("1 row updated"))
        .collect();
    assert_eq!(updated.len(), 2, "{updated:?}");
    assert!(
        updated
            .iter()
            .all(|line| line.contains("update \"main\".\"orders\" set ")),
        "{updated:?}"
    );

    let store = cx.update(|cx| cx.global::<History>().store().unwrap());
    let deadline = Instant::now() + Duration::from_secs(20);
    let entries = loop {
        let found = store.search(&HistoryQuery::default()).unwrap();
        if found.len() == 3 {
            break found;
        }
        assert!(Instant::now() < deadline, "{} entries", found.len());
        std::thread::sleep(Duration::from_millis(20));
    };
    let updates: Vec<_> = entries
        .iter()
        .filter(|entry| {
            entry
                .sql
                .as_deref()
                .is_some_and(|sql| sql.starts_with("update"))
        })
        .collect();
    assert_eq!(updates.len(), 2, "{entries:?}");
    assert!(updates[0].script_run.is_some());
    assert_eq!(updates[0].script_run, updates[1].script_run, "one run");
    assert!(updates.iter().all(|entry| entry.row_count == Some(1)));
    assert!(
        updates
            .iter()
            .all(|entry| entry.sql.as_deref().is_some_and(|sql| !sql.ends_with(';')))
    );
}

/// The footer says why a result can't be edited; a double-click stresses the reason and opens no
/// editor, and the menu's edit items are off.
#[gpui_kit::test]
async fn sqlite_footer_says_why_not(cx: &mut TestAppContext) {
    let url = sqlite_url("why.sqlite");
    build(
        &url,
        &format!(
            "{ORDERS}
             create table items(order_id integer, sku text);
             insert into items values (1, 'a'), (1, 'b');
             create table import_rows(a text);
             insert into import_rows values ('x');
             create view open_orders as select * from orders;"
        ),
    );
    let window = window_of(cx, "shop", &url, Setup::default()).await;
    for (sql, footer) in [
        (
            "select o.id, i.sku from orders o join items i on i.order_id = o.id",
            "Read-only: columns come from 2 tables",
        ),
        (
            "select * from import_rows",
            "Read-only: import_rows has no primary key",
        ),
        (
            "select status, note from orders",
            "Read-only: add id, the primary key of orders",
        ),
        (
            "select id, note from orders UNION ALL select id, note from orders",
            "Read-only: UNION result",
        ),
        (
            "select * from open_orders",
            "Read-only: columns come from orders, which the statement does not name",
        ),
        (
            "update orders set note = note where id = 3 returning *",
            "Read-only: not a SELECT",
        ),
    ] {
        select(cx, window, sql, footer).await;
        check(cx, window, |window| assert!(!stressed(window), "{sql}"));
        double_click(cx, window, cell(0, 1));
        check(cx, window, |window| {
            assert!(window.try_find("cell-editor").is_none(), "{sql}");
            assert!(stressed(window), "{sql}");
        });
        right_click(cx, window, cell(0, 1));
        check(cx, window, |window| {
            assert_eq!(
                window.find("menu-edit-cell").disabled(),
                Some(true),
                "{sql}"
            );
            assert_eq!(window.find("menu-set-null").disabled(), Some(true));
            assert_eq!(window.find("menu-revert").disabled(), Some(true));
            assert_ne!(window.find("menu-copy").disabled(), Some(true));
        });
        press(cx, window, "escape");
        press(cx, window, "cmd-shift-n");
        press(cx, window, "enter");
        // Another cell takes the stress away.
        click(cx, window, cell(0, 0));
        check(cx, window, |window| {
            assert!(!stressed(window), "{sql}");
            assert!(window.try_find("cell-editor").is_none(), "{sql}");
            assert!(window.try_find("edit-bar").is_none(), "{sql}");
        });
    }
}

/// Computed and binary columns of an editable result, and a value with line breaks, which the
/// one-line editor would change: the footer says why; the other cells still edit.
#[gpui_kit::test]
async fn sqlite_read_only_cells_say_why(cx: &mut TestAppContext) {
    let url = sqlite_url("cells.sqlite");
    build(
        &url,
        &format!(
            "{ORDERS}
             create table files(id integer primary key, data blob, note text);
             insert into files values
                 (1, x'89504e47', 'two' || char(10) || 'lines'),
                 (2, null, 'tab' || char(9) || 'here');"
        ),
    );
    let window = window_of(cx, "shop", &url, Setup::default()).await;
    select(
        cx,
        window,
        "select id, amount * 2 as gross, status from orders order by id",
        EDITABLE,
    )
    .await;
    check(cx, window, |window| {
        assert!(visible(window, ("column-computed", 1usize)))
    });
    double_click(cx, window, cell(0, 2));
    check(cx, window, |window| {
        assert!(window.try_find("cell-editor").is_none());
        assert_eq!(
            label(window, "edit-warning"),
            "gross is computed, so it can't be edited."
        );
    });
    click(cx, window, cell(1, 3));
    check(cx, window, |window| {
        assert!(window.try_find("edit-warning").is_none())
    });
    edit(cx, window, 0, 3, "void", "enter");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 3), "void")
    });

    run_discarding(cx, window, "select * from files order by id").await;
    label_starting(cx, window, "edit-state", "main.files · editable").await;
    check(cx, window, |window| {
        assert!(visible(window, ("column-binary", 1usize)))
    });
    double_click(cx, window, cell(1, 2));
    check(cx, window, |window| {
        assert_eq!(
            label(window, "edit-warning"),
            "data is binary, so it can't be edited."
        )
    });
    // Line breaks and tabs go to the large editor.
    for row in [0, 1] {
        click(cx, window, cell(row, 1));
        double_click(cx, window, cell(row, 3));
        check(cx, window, |window| {
            assert!(window.try_find("cell-editor").is_none());
            assert!(visible(window, "cell-area"));
            assert!(window.try_find("edit-warning").is_none());
        });
        press(cx, window, "escape");
    }
    // Set to NULL still works on it.
    click(cx, window, cell(0, 3));
    press(cx, window, "cmd-shift-n");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 3), "NULL")
    });
}

/// `Esc` drops the typed text; `Tab` keeps it and goes on to the next editable cell, across rows
/// and past computed columns; the menu edits, sets NULL and reverts a cell; Copy takes what the
/// grid shows; Discard drops every edit.
#[gpui_kit::test]
async fn sqlite_keys_and_the_menu(cx: &mut TestAppContext) {
    let (window, _) = shop(cx, "keys.sqlite", Setup::default()).await;
    select(
        cx,
        window,
        "select id, status, amount * 2 as gross, note from orders order by id",
        EDITABLE,
    )
    .await;
    // A NULL opened and closed with `Enter`, nothing typed, stays NULL.
    double_click(cx, window, cell(0, 4));
    press(cx, window, "enter");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 4), "NULL");
        assert!(window.try_find("edit-bar").is_none());
    });

    edit(cx, window, 0, 2, "lost", "escape");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "paid");
        assert!(window.try_find("edit-bar").is_none());
        assert_eq!(
            label(window, "selected-cell"),
            "Row 1 · status",
            "Esc gives the cell back"
        );
    });

    edit(cx, window, 0, 2, "boxed", "tab");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "boxed");
        assert_eq!(editor_cell(window), Some(cell(0, 4)), "past gross");
    });
    write(cx, window, "ring twice");
    press(cx, window, "tab");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 4), "ring twice");
        assert_eq!(editor_cell(window), Some(cell(1, 1)), "the next row");
    });
    press(cx, window, "shift-tab");
    check(cx, window, |window| {
        assert_eq!(editor_cell(window), Some(cell(0, 4)))
    });
    press(cx, window, "escape");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 4), "ring twice");
        assert_eq!(label(window, "edit-bar"), "1 row changed · 2 cells");
    });

    // `Enter` on a selected cell opens the editor.
    click(cx, window, cell(2, 4));
    press(cx, window, "enter");
    check(cx, window, |window| {
        assert_eq!(editor_cell(window), Some(cell(2, 4)))
    });
    press(cx, window, "escape");

    // Copy takes the edited text.
    click(cx, window, cell(0, 2));
    press(cx, window, "cmd-c");
    assert_eq!(clipboard(cx), "boxed");

    right_click(cx, window, cell(0, 4));
    check(cx, window, |window| {
        assert_ne!(window.find("menu-revert").disabled(), Some(true))
    });
    click(cx, window, "menu-revert");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 4), "NULL");
        assert_eq!(label(window, "edit-bar"), "1 row changed · 1 cell");
    });

    right_click(cx, window, cell(1, 4));
    check(cx, window, |window| {
        assert_eq!(window.find("menu-revert").disabled(), Some(true))
    });
    click(cx, window, "menu-set-null");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 1, 4), "NULL")
    });

    right_click(cx, window, cell(1, 3));
    check(cx, window, |window| {
        assert_eq!(
            window.find("menu-edit-cell").disabled(),
            Some(true),
            "gross"
        )
    });
    press(cx, window, "escape");

    right_click(cx, window, cell(2, 2));
    click(cx, window, "menu-edit-cell");
    check(cx, window, |window| {
        assert_eq!(editor_cell(window), Some(cell(2, 2)))
    });
    press(cx, window, "escape");

    click(cx, window, "discard-edits");
    check(cx, window, |window| {
        assert!(window.try_find("edit-bar").is_none());
        assert_eq!(text_at(window, 0, 2), "paid");
        assert_eq!(text_at(window, 1, 4), "");
    });
}

/// `Cmd+S` in the grid opens the preview while there are edits; Cancel gives the keys back to the
/// grid, and nothing runs.
#[gpui_kit::test]
async fn sqlite_cmd_s_in_the_grid(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, "cmd-s.sqlite", Setup::default()).await;
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    edit(cx, window, 1, 2, "paid", "enter");
    press(cx, window, "cmd-s");
    check(cx, window, |window| {
        assert!(shows(window, "save-dialog"));
        assert_eq!(label(window, "run-save"), "Run 1 Statement");
        assert_eq!(
            label(window, "save-explanation"),
            "1 statement on shop, in one transaction. The statement must change exactly one row, \
             or nothing is saved."
        );
    });
    act(cx, window, |window, cx| {
        window.within("save-dialog").click("cancel", cx)
    });
    check(cx, window, |window| assert!(!shows(window, "save-dialog")));
    press(cx, window, "enter");
    check(cx, window, |window| {
        assert_eq!(
            editor_cell(window),
            Some(cell(1, 2)),
            "the grid has the keys"
        )
    });
    press(cx, window, "escape");
    pause(cx).await;
    assert_eq!(
        query(&url, "select status from orders where id = 2"),
        [["pending"]]
    );
    check(cx, window, |window| {
        assert_eq!(text_at(window, 1, 2), "paid", "the edit stays")
    });
}

/// The value saved is the old value of the next save; a row changed since it was read saves
/// nothing, and Discard Edits drops the edits.
#[gpui_kit::test]
async fn sqlite_row_changed_since_read(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, "changed.sqlite", Setup::default()).await;
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    edit(cx, window, 2, 4, "300.50", "enter");
    review(cx, window).await;
    press(cx, window, "enter");
    saved(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(text_at(window, 2, 4), "300.5", "as SQLite stored it")
    });
    edit(cx, window, 2, 4, "310", "enter");
    check(cx, window, |window| {
        assert!(
            window.try_find("edit-notice").is_none(),
            "the next edit takes the line away"
        )
    });
    review(cx, window).await;
    press(cx, window, "enter");
    saved(cx, window).await;
    assert_eq!(
        query(&url, "select amount from orders where id = 3"),
        [["310"]]
    );

    edit(cx, window, 0, 2, "shipped", "enter");
    build(&url, "update orders set status = 'void' where id = 1");
    review(cx, window).await;
    press(cx, window, "enter");
    let text = notice(cx, window, "Nothing was saved.").await;
    assert_eq!(
        text,
        "Nothing was saved. Row 1 (id 1) changed since it was read: its UPDATE matched 0 rows. \
         Your edits are kept."
    );
    run_ended(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "shipped", "the edit is kept")
    });
    click(cx, window, "notice-discard");
    check(cx, window, |window| {
        assert!(window.try_find("edit-bar").is_none());
        assert!(window.try_find("edit-notice").is_none());
        assert_eq!(text_at(window, 0, 2), "paid", "as read");
    });
    assert!(
        messages(cx, window)
            .iter()
            .any(|line| line.contains("changed since it was read")),
        "Messages has the error"
    );
    assert_eq!(
        query(&url, "select status from orders where id = 1"),
        [["void"]]
    );
}

/// The same row twice saves nothing and runs nothing; a server error names the row and keeps the
/// edits, with the row marked until it is edited again.
#[gpui_kit::test]
async fn sqlite_same_row_and_server_error(cx: &mut TestAppContext) {
    let url = sqlite_url("twice.sqlite");
    build(
        &url,
        &format!(
            "{ORDERS}
             create table items(order_id integer, sku text);
             insert into items values (1, 'a'), (1, 'b');"
        ),
    );
    let window = window_of(cx, "shop", &url, Setup::default()).await;
    select(
        cx,
        window,
        "select o.* from orders o join items i on i.order_id = o.id order by i.sku",
        EDITABLE,
    )
    .await;
    edit(cx, window, 0, 3, "first", "enter");
    edit(cx, window, 1, 3, "second", "enter");
    click(cx, window, "review-edits");
    let text = notice(cx, window, "Can't save").await;
    assert_eq!(
        text,
        "Can't save: rows 1 and 2 are the same row of orders (id 1). Edit only one of them."
    );
    check(cx, window, |window| assert!(!shows(window, "save-dialog")));

    run_discarding(cx, window, "select * from orders order by id").await;
    label_starting(cx, window, "edit-state", EDITABLE).await;
    edit(cx, window, 1, 3, "kept", "enter");
    edit(cx, window, 2, 2, "lost", "enter");
    review(cx, window).await;
    press(cx, window, "enter");
    let text = notice(cx, window, "Nothing was saved. Row 3 (id 3): ").await;
    assert!(
        text.contains("CHECK constraint failed") && text.ends_with(". Your edits are kept."),
        "{text}"
    );
    run_ended(cx, window).await;
    assert_eq!(failed_row(cx, window), Some(2));
    check(cx, window, |window| {
        assert_eq!(text_at(window, 1, 3), "kept");
        assert_eq!(label(window, "edit-bar"), "2 rows changed · 2 cells");
    });
    edit(cx, window, 2, 2, "boxed", "enter");
    assert_eq!(failed_row(cx, window), None, "edited again");
    assert_eq!(
        query(&url, "select note from orders where id = 2"),
        [[""]],
        "nothing saved"
    );
}

/// A save closes the results of the tab still reading rows; the grid keeps the loaded rows and
/// shows what was saved.
#[gpui_kit::test]
async fn sqlite_save_closes_a_result_still_reading(cx: &mut TestAppContext) {
    let url = sqlite_url("big.sqlite");
    build(
        &url,
        "create table big(id integer primary key, note text);
         with recursive n(i) as (select 1 union all select i + 1 from n where i < 1000)
         insert into big select i, 'n' || i from n;",
    );
    let window = window_of(cx, "shop", &url, Setup::default()).await;
    select(
        cx,
        window,
        "select * from big order by id",
        "main.big · editable",
    )
    .await;
    label_starting(cx, window, "result-rows", "200 rows").await;
    edit(cx, window, 0, 2, "first", "enter");
    review(cx, window).await;
    press(cx, window, "enter");
    saved(cx, window).await;
    let text = label_starting(cx, window, "result-message", "Closed to save").await;
    assert_eq!(
        text,
        "Closed to save the edits. The 200 loaded rows stay here."
    );
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "first");
        assert!(label(window, "result-rows").starts_with("200 rows"));
    });
    assert_eq!(
        query(&url, "select note from big where id = 1"),
        [["first"]]
    );
}

/// In a manual-commit tab the `SELECT` opened a transaction, and the save goes inside it; after
/// Commit, the save opens a new one and leaves it for Commit.
#[gpui_kit::test]
async fn sqlite_manual_commit_leaves_the_transaction_open(cx: &mut TestAppContext) {
    let setup = Setup {
        environment: Some(manual_commit()),
        ..Setup::default()
    };
    let (window, url) = shop(cx, "manual.sqlite", setup).await;
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    label_starting(
        cx,
        window,
        "status-transaction",
        "Transaction open · 1 statement",
    )
    .await;
    edit(cx, window, 0, 2, "shipped", "enter");
    review(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "save-explanation"),
            "1 statement on shop, inside the open transaction. Commit stays yours."
        )
    });
    press(cx, window, "escape");
    check(cx, window, |window| assert!(!shows(window, "save-dialog")));

    click(cx, window, "status-commit");
    label_starting(cx, window, "status-transaction", "No open transaction").await;
    review(cx, window).await;
    let sql = check(cx, window, |window| {
        assert_eq!(
            label(window, "save-explanation"),
            "1 statement on shop, in a new transaction. Commit stays yours."
        );
        label(window, "save-sql")
    });
    assert!(sql.starts_with("begin;\nupdate "), "{sql}");
    assert!(!sql.contains("commit"), "{sql}");
    click(cx, window, "run-save");
    saved(cx, window).await;
    label_starting(
        cx,
        window,
        "status-transaction",
        "Transaction open · 1 statement",
    )
    .await;
    assert_eq!(
        query(&url, "select status from orders where id = 1"),
        [["paid"]],
        "not committed"
    );
    click(cx, window, "status-commit");
    label_starting(cx, window, "status-transaction", "No open transaction").await;
    assert_eq!(
        query(&url, "select status from orders where id = 1"),
        [["shipped"]]
    );
}

/// A read-only connection edits nothing.
#[gpui_kit::test]
async fn sqlite_read_only_connection(cx: &mut TestAppContext) {
    let setup = Setup {
        read_only: true,
        ..Setup::default()
    };
    let (window, _) = shop(cx, "read-only.sqlite", setup).await;
    select(
        cx,
        window,
        "select * from orders order by id",
        "Read-only connection",
    )
    .await;
    double_click(cx, window, cell(0, 2));
    check(cx, window, |window| {
        assert!(window.try_find("cell-editor").is_none());
        assert!(stressed(window));
    });
    click(cx, window, cell(1, 2));
    check(cx, window, |window| assert!(!stressed(window)));
    press(cx, window, "cmd-shift-n");
    check(cx, window, |window| {
        assert!(stressed(window), "Set to NULL says why too")
    });
    press(cx, window, "cmd-s");
    check(cx, window, |window| {
        assert!(window.try_find("edit-bar").is_none());
        assert!(!shows(window, "save-dialog"));
    });
}

/// Inside a transaction the user opened, the save runs in a savepoint and commits nothing: a
/// `ROLLBACK` takes it back. The grid shows what the server stored; a server error leaves the
/// transaction open.
#[gpui_kit::test]
async fn postgres_savepoint_and_stored_values(cx: &mut TestAppContext) {
    let pg = postgres_url();
    build(
        &pg,
        "drop table if exists qd_desktop_edit;
         create table qd_desktop_edit(
             id int primary key,
             amount numeric(12,2) check (amount < 10000),
             note text
         );
         insert into qd_desktop_edit values (1, 64.00, null), (2, 2057.40, 'gift');",
    );
    let window = window_of(cx, "pg", &pg, Setup::default()).await;
    activate(cx, window);
    run(cx, window, "begin").await;
    select(
        cx,
        window,
        "select * from qd_desktop_edit order by id",
        "public.qd_desktop_edit · editable",
    )
    .await;
    edit(cx, window, 1, 2, "2075.4", "enter");
    review(cx, window).await;
    let sql = check(cx, window, |window| {
        assert_eq!(
            label(window, "save-explanation"),
            "1 statement on pg, inside the open transaction. Commit stays yours."
        );
        label(window, "save-sql")
    });
    assert!(sql.starts_with("savepoint "), "{sql}");
    assert!(
        sql.contains("\nupdate \"public\".\"qd_desktop_edit\" set "),
        "{sql}"
    );
    assert!(
        sql.lines()
            .last()
            .unwrap()
            .starts_with("release savepoint "),
        "{sql}"
    );
    press(cx, window, "enter");
    saved(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(text_at(window, 1, 2), "2075.40", "as the server stored it")
    });
    assert_eq!(
        query(&pg, "select amount::text from qd_desktop_edit where id = 2"),
        [["2057.40"]],
        "inside the open transaction"
    );

    edit(cx, window, 0, 2, "20000", "enter");
    review(cx, window).await;
    press(cx, window, "enter");
    let text = notice(cx, window, "Nothing was saved. Row 1 (id 1): ERROR 23514: ").await;
    assert!(text.contains("qd_desktop_edit_amount_check"), "{text}");
    run_ended(cx, window).await;
    label_starting(cx, window, "status-transaction", "Transaction open").await;
    run_discarding(cx, window, "rollback").await;
    settle(cx, window, "the transaction bar goes", |window, _| {
        window.try_find("status-transaction").is_none()
    })
    .await;
    assert_eq!(
        query(&pg, "select amount::text from qd_desktop_edit where id = 2"),
        [["2057.40"]],
        "ROLLBACK took the save back"
    );
    build(&pg, "drop table qd_desktop_edit");
}

/// Cancel stops a save that runs; nothing is saved and the edits stay.
#[gpui_kit::test]
async fn postgres_cancel_a_save(cx: &mut TestAppContext) {
    let pg = postgres_url();
    build(
        &pg,
        "drop table if exists qd_desktop_slow;
         create table qd_desktop_slow(id int primary key, note text);
         insert into qd_desktop_slow values (1, 'a');
         create or replace function qd_desktop_slow() returns trigger language plpgsql as
             $$ begin perform pg_sleep(10); return new; end $$;
         create trigger qd_desktop_slow before update on qd_desktop_slow
             for each row execute function qd_desktop_slow();",
    );
    let window = window_of(cx, "pg", &pg, Setup::default()).await;
    select(
        cx,
        window,
        "select * from qd_desktop_slow",
        "public.qd_desktop_slow · editable",
    )
    .await;
    edit(cx, window, 0, 2, "b", "enter");
    review(cx, window).await;
    press(cx, window, "enter");
    settle(cx, window, "the save to run", |window, _| {
        window.find("run").disabled() == Some(true)
    })
    .await;
    pause(cx).await;
    let started = Instant::now();
    press(cx, window, "cmd-.");
    let text = notice(cx, window, "Nothing was saved").await;
    assert_eq!(text, "Nothing was saved: query cancelled");
    assert!(started.elapsed() < Duration::from_secs(8), "not the sleep");
    run_ended(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "b", "the edit is kept")
    });
    assert_eq!(query(&pg, "select note from qd_desktop_slow"), [["a"]]);
    build(
        &pg,
        "drop table qd_desktop_slow; drop function qd_desktop_slow();",
    );
}

/// The connection drops before the save: nothing is saved, the edits stay, and the next run
/// reconnects.
#[gpui_kit::test]
async fn postgres_save_on_a_lost_connection(cx: &mut TestAppContext) {
    let pg = postgres_url();
    build(
        &pg,
        "drop table if exists qd_desktop_lost;
         create table qd_desktop_lost(id int primary key, note text);
         insert into qd_desktop_lost values (1, 'a');",
    );
    let window = window_of(cx, "pg", &pg, Setup::default()).await;
    run(cx, window, "select pg_backend_pid()").await;
    let pid = check(cx, window, |window| text_at(window, 0, 1));
    let pid: i32 = pid.parse().unwrap_or_else(|_| panic!("a pid: {pid:?}"));
    select(
        cx,
        window,
        "select * from qd_desktop_lost",
        "public.qd_desktop_lost · editable",
    )
    .await;
    edit(cx, window, 0, 2, "b", "enter");
    build(&pg, &format!("select pg_terminate_backend({pid});"));
    review(cx, window).await;
    press(cx, window, "enter");
    notice(cx, window, "Nothing was saved: connection lost").await;
    run_ended(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "b", "the edit is kept");
        assert_eq!(label(window, "edit-bar"), "1 row changed · 1 cell");
    });
    assert_eq!(query(&pg, "select note from qd_desktop_lost"), [["a"]]);
    let last = messages(cx, window).pop().unwrap_or_default();
    assert!(
        last.starts_with("update \"public\".\"qd_desktop_lost\" set ")
            && last.contains("Nothing was saved: connection lost"),
        "{last:?}"
    );
    run_discarding(cx, window, "select 1").await;
    assert!(
        messages(cx, window)
            .iter()
            .any(|line| line == "Reconnected to pg."),
        "the next run reconnects"
    );
    build(&pg, "drop table qd_desktop_lost");
}

/// MySQL reads the cells back with a `SELECT` after each `UPDATE`, which the preview does not show.
#[gpui_kit::test]
async fn mysql_save_reads_back(cx: &mut TestAppContext) {
    let my = mysql_url();
    build(
        &my,
        "drop table if exists qd_desktop_edit;
         create table qd_desktop_edit(id int primary key, qty int, note varchar(40));
         insert into qd_desktop_edit values (1, 3, null), (2, 5, 'x');",
    );
    let window = window_of(cx, "my", &my, Setup::default()).await;
    select(
        cx,
        window,
        "select * from qd_desktop_edit order by id",
        "qd_test.qd_desktop_edit · editable",
    )
    .await;
    edit(cx, window, 0, 2, "007", "enter");
    click(cx, window, cell(1, 3));
    press(cx, window, "cmd-shift-n");
    review(cx, window).await;
    let sql = check(cx, window, |window| label(window, "save-sql"));
    assert!(!sql.contains("select"), "{sql}");
    assert_eq!(
        sql.matches("update `qd_test`.`qd_desktop_edit` set ")
            .count(),
        2,
        "{sql}"
    );
    press(cx, window, "enter");
    let text = saved(cx, window).await;
    assert!(
        text.starts_with("Saved 2 rows of qd_test.qd_desktop_edit in "),
        "{text}"
    );
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "7", "read back");
        assert_eq!(text_at(window, 1, 3), "NULL");
    });
    assert_eq!(
        query(&my, "select qty, note from qd_desktop_edit order by id"),
        [["7", "NULL"], ["5", "NULL"]]
    );
    build(&my, "drop table qd_desktop_edit");
}

async fn asks(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| shows(window, id)).await;
}

async fn closed(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| !shows(window, id)).await;
}

/// Types `sql` over the editor's text and runs the statement, without waiting.
fn start_run(cx: &mut TestAppContext, window: AnyWindowHandle, sql: &str) {
    click(cx, window, "editor-area");
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, sql, cx);
        keys(window, &["cmd-enter"], cx);
    });
}

fn quit(cx: &mut TestAppContext, window: AnyWindowHandle) {
    act(cx, window, |window, cx| {
        window.dispatch_action(qd_desktop::Quit.boxed_clone(), cx)
    });
}

fn rows_of(window: &Window, id: &'static str) -> Vec<String> {
    (0usize..)
        .map_while(|ix| window.try_find((id, ix)))
        .map(|found| found.label().unwrap_or_default().to_owned())
        .collect()
}

/// What `Cmd+C` takes from the cell: line breaks and tabs as they are.
/// A click on the selected cell picks its row, so another cell is clicked first.
fn copied(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, col: usize) -> String {
    click(cx, window, cell(row, if col == 1 { 2 } else { 1 }));
    click(cx, window, cell(row, col));
    press(cx, window, "cmd-c");
    clipboard(cx)
}

/// Running the statement again, running another, and closing the tab ask while a result has cells
/// not saved. Cancel keeps everything; Review & Save… saves, then the run goes on, and a save that
/// fails or is cancelled stops it; Discard Edits drops them and goes on.
#[gpui_kit::test]
async fn sqlite_unsaved_edits_ask_first(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, "unsaved.sqlite", Setup::default()).await;
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    edit(cx, window, 0, 2, "shipped", "enter");

    click(cx, window, "editor-area");
    press(cx, window, "cmd-enter");
    asks(cx, window, "unsaved-dialog").await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "unsaved-title"),
            "Save changes to 1 row of orders?"
        );
        assert_eq!(
            label(window, "unsaved-explanation"),
            "Running the query again replaces the result. Unsaved edits are lost."
        );
        assert_eq!(label(window, "unsaved-discard"), "Discard Edits");
        assert_eq!(label(window, "unsaved-review"), "Review & Save…");
    });
    press(cx, window, "escape");
    closed(cx, window, "unsaved-dialog").await;
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "shipped", "nothing ran");
        assert_eq!(label(window, "edit-bar"), "1 row changed · 1 cell");
    });

    start_run(cx, window, "select 'other'");
    asks(cx, window, "unsaved-dialog").await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "unsaved-explanation"),
            "Running another statement replaces the result. Unsaved edits are lost."
        )
    });
    act(cx, window, |window, cx| {
        window.within("unsaved-dialog").click("cancel", cx)
    });
    closed(cx, window, "unsaved-dialog").await;
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "shipped")
    });

    // Review & Save…, then Cancel in the preview: nothing runs.
    press(cx, window, "cmd-enter");
    asks(cx, window, "unsaved-dialog").await;
    press(cx, window, "enter");
    asks(cx, window, "save-dialog").await;
    press(cx, window, "escape");
    closed(cx, window, "save-dialog").await;
    pause(cx).await;
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "shipped", "the run waits no more");
        assert!(!shows(window, "unsaved-dialog"));
    });

    // Review & Save…, a save the server refuses: the run does not go on.
    edit(cx, window, 1, 2, "lost", "enter");
    press(cx, window, "cmd-enter");
    asks(cx, window, "unsaved-dialog").await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "unsaved-title"),
            "Save changes to 2 rows of orders?"
        )
    });
    press(cx, window, "enter");
    asks(cx, window, "save-dialog").await;
    press(cx, window, "enter");
    notice(cx, window, "Nothing was saved. Row 2 (id 2): ").await;
    run_ended(cx, window).await;
    pause(cx).await;
    check(cx, window, |window| {
        assert_eq!(text_at(window, 1, 2), "lost", "the result stays");
        assert!(!shows(window, "unsaved-dialog"));
    });

    // Review & Save… that saves: the run goes on.
    edit(cx, window, 1, 2, "pending", "enter");
    click(cx, window, "editor-area");
    press(cx, window, "cmd-enter");
    asks(cx, window, "unsaved-dialog").await;
    click(cx, window, "unsaved-review");
    asks(cx, window, "save-dialog").await;
    press(cx, window, "enter");
    settle(cx, window, "the run after the save", |window, _| {
        window
            .try_find(cell(0, 1))
            .is_some_and(|_| label(window, cell(0, 1)) == "other")
    })
    .await;
    run_ended(cx, window).await;
    assert_eq!(
        query(&url, "select status from orders order by id"),
        [["shipped"], ["pending"], ["paid"]]
    );

    // Discard Edits: the run goes on without them.
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    edit(cx, window, 2, 2, "boxed", "enter");
    start_run(cx, window, "select 'other'");
    asks(cx, window, "unsaved-dialog").await;
    click(cx, window, "unsaved-discard");
    closed(cx, window, "unsaved-dialog").await;
    run_ended(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 1), "other");
        assert!(!tab_dot(window));
    });
    assert_eq!(
        query(&url, "select status from orders where id = 3"),
        [["paid"]]
    );

    // Closing the tab: the question about the edits, then the one about the draft.
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    edit(cx, window, 2, 2, "boxed", "enter");
    press(cx, window, "cmd-w");
    asks(cx, window, "unsaved-dialog").await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "unsaved-explanation"),
            "Closing the tab removes the result. Unsaved edits are lost."
        )
    });
    act(cx, window, |window, cx| {
        window.within("unsaved-dialog").click("cancel", cx)
    });
    closed(cx, window, "unsaved-dialog").await;
    check(cx, window, |window| {
        assert_eq!(text_at(window, 2, 2), "boxed", "the tab stays")
    });
    press(cx, window, "cmd-w");
    asks(cx, window, "unsaved-dialog").await;
    click(cx, window, "unsaved-discard");
    asks(cx, window, "close-dialog").await;
    act(cx, window, |window, cx| {
        window.within("close-dialog").click("cancel", cx)
    });
    closed(cx, window, "close-dialog").await;
    check(cx, window, |window| {
        assert_eq!(text_at(window, 2, 2), "paid", "the edits went");
        assert!(!tab_dot(window));
    });
}

/// Run Script asks too; Run with nothing to run does not.
#[gpui_kit::test]
async fn sqlite_run_script_asks_and_nothing_to_run_does_not(cx: &mut TestAppContext) {
    let (window, _) = shop(cx, "unsaved-script.sqlite", Setup::default()).await;
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    edit(cx, window, 0, 2, "shipped", "enter");

    click(cx, window, "editor-area");
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select 1; select 2;", cx);
        keys(window, &["cmd-shift-enter"], cx);
    });
    asks(cx, window, "unsaved-dialog").await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "unsaved-explanation"),
            "Running another statement replaces the result. Unsaved edits are lost."
        )
    });
    press(cx, window, "escape");
    closed(cx, window, "unsaved-dialog").await;

    act(cx, window, |window, cx| {
        keys(window, &["cmd-a", "backspace", "cmd-enter"], cx)
    });
    check(cx, window, |window| {
        assert!(!shows(window, "unsaved-dialog"), "nothing to run");
        assert_eq!(label(window, "edit-bar"), "1 row changed · 1 cell");
        assert_eq!(text_at(window, 0, 2), "shipped");
    });
}

/// A tab with cells not saved and an open transaction asks about the cells, then about the
/// transaction, then about the text.
#[gpui_kit::test]
async fn sqlite_closing_asks_about_edits_then_the_transaction(cx: &mut TestAppContext) {
    let setup = Setup {
        environment: Some(manual_commit()),
        ..Setup::default()
    };
    let (window, _) = shop(cx, "close-both.sqlite", setup).await;
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    label_starting(cx, window, "status-transaction", "Transaction open").await;
    edit(cx, window, 0, 2, "shipped", "enter");
    press(cx, window, "cmd-w");
    asks(cx, window, "unsaved-dialog").await;
    check(cx, window, |window| {
        assert!(!shows(window, "transaction-dialog"))
    });
    click(cx, window, "unsaved-discard");
    asks(cx, window, "transaction-dialog").await;
    check(cx, window, |window| {
        assert!(!shows(window, "unsaved-dialog"))
    });
    click(cx, window, "end-rollback");
    asks(cx, window, "close-dialog").await;
}

/// Quit lists tabs with cells not saved, after the open transactions; with no transaction open it
/// still asks, and its button only quits.
#[gpui_kit::test]
async fn sqlite_quit_with_unsaved_edits(cx: &mut TestAppContext) {
    let (window, _) = shop(cx, "quit-edits.sqlite", Setup::default()).await;
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    let title = check(cx, window, |window| label(window, tab(active_tab(window))));
    edit(cx, window, 0, 2, "shipped", "enter");
    edit(cx, window, 1, 2, "paid", "enter");
    quit(cx, window);
    asks(cx, window, "quit-dialog").await;
    check(cx, window, |window| {
        assert_eq!(label(window, "quit-title"), "Quit with unsaved edits?");
        assert_eq!(
            label(window, "quit-explanation"),
            "Quitting discards them. To keep them, cancel and save them in their tabs."
        );
        assert!(rows_of(window, "quit-tab").is_empty());
        assert_eq!(
            rows_of(window, "quit-edits"),
            [format!("{title} shop 2 rows not saved")]
        );
        assert_eq!(label(window, "quit-only"), "Quit");
        assert!(window.try_find("rollback-quit").is_none());
    });
    press(cx, window, "enter");
    closed(cx, window, "quit-dialog").await;
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "shipped", "Enter is Cancel")
    });

    click(cx, window, "discard-edits");
    quit(cx, window);
    pause(cx).await;
    check(cx, window, |window| {
        assert!(!shows(window, "quit-dialog"), "nothing to lose")
    });
}

/// With a transaction open too, the rows of cells not saved follow its rows, and the dialog keeps
/// its words and its button.
#[gpui_kit::test]
async fn sqlite_quit_with_a_transaction_and_edits(cx: &mut TestAppContext) {
    let setup = Setup {
        environment: Some(manual_commit()),
        ..Setup::default()
    };
    let (window, _) = shop(cx, "quit-both.sqlite", setup).await;
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    label_starting(cx, window, "status-transaction", "Transaction open").await;
    let title = check(cx, window, |window| label(window, tab(active_tab(window))));
    edit(cx, window, 0, 2, "shipped", "enter");
    quit(cx, window);
    asks(cx, window, "quit-dialog").await;
    check(cx, window, |window| {
        assert_eq!(label(window, "quit-title"), "Quit with 1 open transaction?");
        let transactions = rows_of(window, "quit-tab");
        assert_eq!(transactions.len(), 1, "{transactions:?}");
        assert_eq!(
            rows_of(window, "quit-edits"),
            [format!("{title} shop 1 row not saved")]
        );
        assert_eq!(label(window, "rollback-quit"), "Rollback All and Quit");
        assert!(window.try_find("quit-only").is_none());
    });
    act(cx, window, |window, cx| {
        window.within("quit-dialog").click("cancel", cx)
    });
    closed(cx, window, "quit-dialog").await;
}

/// A value with line breaks or tabs opens the large editor under the cell, and so does
/// `Shift+Enter` in the cell editor. `Enter` and `Shift+Enter` break lines, `Tab` is a tab,
/// `Cmd+Enter` and Apply put the text in the cell, `Esc` and Cancel drop it, a click elsewhere
/// keeps it. Opened and applied untouched, a value stays as it was.
#[gpui_kit::test]
async fn sqlite_the_large_editor(cx: &mut TestAppContext) {
    let url = sqlite_url("large.sqlite");
    build(
        &url,
        &format!(
            "{ORDERS}
             create table notes(id integer primary key, body text);
             insert into notes values
                 (1, 'two' || char(10) || 'lines'),
                 (2, 'tab' || char(9) || 'here'),
                 (3, 'dos' || char(13) || char(10) || 'line'),
                 (4, 'one line');"
        ),
    );
    let window = window_of(cx, "shop", &url, Setup::default()).await;
    select(
        cx,
        window,
        "select * from notes order by id",
        "main.notes · editable",
    )
    .await;

    double_click(cx, window, cell(0, 2));
    check(cx, window, |window| {
        assert!(visible(window, "cell-area"), "the large editor");
        assert!(window.try_find("cell-editor").is_none());
        assert!(window.try_find("edit-warning").is_none());
        assert_eq!(
            label(window, "area-hint"),
            format!("{} apply · esc cancel", shown_key("cmd-enter"))
        );
    });
    press(cx, window, "escape");
    check(cx, window, |window| {
        assert!(window.try_find("cell-area").is_none());
        assert!(window.try_find("edit-bar").is_none());
        assert_eq!(label(window, "selected-cell"), "Row 1 · body");
    });

    // Untouched, a value with CR LF stays as it was.
    double_click(cx, window, cell(2, 2));
    check(cx, window, |window| assert!(visible(window, "cell-area")));
    press(cx, window, "cmd-enter");
    check(cx, window, |window| {
        assert!(window.try_find("cell-area").is_none());
        assert!(window.try_find("edit-bar").is_none());
    });

    // Typed at the end: `Enter` breaks the line, `Cmd+Enter` applies.
    double_click(cx, window, cell(0, 2));
    write(cx, window, "!");
    press(cx, window, "enter");
    write(cx, window, "more");
    press(cx, window, "shift-enter");
    write(cx, window, "end");
    press(cx, window, "cmd-enter");
    check(cx, window, |window| {
        assert!(window.try_find("cell-area").is_none());
        assert_eq!(text_at(window, 0, 2), "two\nlines!\nmore\nend");
        assert_eq!(label(window, "edit-bar"), "1 row changed · 1 cell");
    });
    assert_eq!(copied(cx, window, 0, 2), "two\nlines!\nmore\nend");

    // `Tab` is a tab; Apply puts the text in the cell.
    double_click(cx, window, cell(1, 2));
    press(cx, window, "tab");
    write(cx, window, "x");
    click(cx, window, "area-apply");
    check(cx, window, |window| {
        assert!(window.try_find("cell-area").is_none())
    });
    assert_eq!(copied(cx, window, 1, 2), "tab\there\tx");

    // Cancel drops what was typed.
    double_click(cx, window, cell(1, 2));
    write(cx, window, "zzz");
    click(cx, window, "area-cancel");
    assert_eq!(copied(cx, window, 1, 2), "tab\there\tx");

    // A click elsewhere keeps the text.
    activate(cx, window);
    double_click(cx, window, cell(0, 2));
    write(cx, window, "!");
    click(cx, window, cell(3, 1));
    settle(cx, window, "the large editor closes", |window, _| {
        window.try_find("cell-area").is_none()
    })
    .await;
    assert_eq!(copied(cx, window, 0, 2), "two\nlines!\nmore\nend!");

    // `Shift+Enter` in the cell editor breaks the line at the cursor, in the large editor.
    double_click(cx, window, cell(3, 2));
    check(cx, window, |window| {
        assert_eq!(editor_cell(window), Some(cell(3, 2)))
    });
    press(cx, window, "right");
    press(cx, window, "shift-enter");
    check(cx, window, |window| {
        assert!(visible(window, "cell-area"));
        assert!(window.try_find("cell-editor").is_none());
    });
    write(cx, window, "two");
    press(cx, window, "cmd-enter");
    assert_eq!(copied(cx, window, 3, 2), "one line\ntwo");

    review(cx, window).await;
    press(cx, window, "enter");
    saved(cx, window).await;
    assert_eq!(
        query(&url, "select body from notes order by id"),
        [
            ["two\nlines!\nmore\nend!"],
            ["tab\there\tx"],
            ["dos\r\nline"],
            ["one line\ntwo"]
        ]
    );
}

/// `Cmd+Z` in the grid undoes the last change to a cell, one at a time: an edit, Set to NULL,
/// Revert Cell. Discard and a save clear what can be undone; in the cell editor it undoes the
/// typing.
#[gpui_kit::test]
async fn sqlite_cmd_z_undoes_edits(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, "undo.sqlite", Setup::default()).await;
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    edit(cx, window, 0, 2, "a", "enter");
    edit(cx, window, 0, 2, "b", "enter");
    click(cx, window, cell(1, 3));
    press(cx, window, "cmd-shift-n");
    right_click(cx, window, cell(0, 2));
    click(cx, window, "menu-revert");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "paid");
        assert_eq!(text_at(window, 1, 3), "NULL");
    });

    click(cx, window, cell(2, 1));
    press(cx, window, "cmd-z");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "b", "Revert Cell undone");
        assert_eq!(label(window, "selected-cell"), "Row 1 · status");
    });
    press(cx, window, "cmd-z");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 1, 3), "", "Set to NULL undone");
        assert_eq!(label(window, "selected-cell"), "Row 2 · note");
    });
    press(cx, window, "cmd-z");
    check(cx, window, |window| assert_eq!(text_at(window, 0, 2), "a"));
    press(cx, window, "cmd-z");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "paid");
        assert!(window.try_find("edit-bar").is_none());
    });
    press(cx, window, "cmd-z");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "paid");
        assert!(window.try_find("edit-bar").is_none(), "nothing left");
    });

    edit(cx, window, 0, 2, "x", "enter");
    edit(cx, window, 0, 2, "y", "enter");
    click(cx, window, "discard-edits");
    focus_grid_at(cx, window, 0, 2);
    press(cx, window, "cmd-z");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "paid", "Discard can't be undone");
        assert!(window.try_find("edit-bar").is_none());
    });

    edit(cx, window, 0, 2, "x", "enter");
    edit(cx, window, 0, 2, "shipped", "enter");
    review(cx, window).await;
    press(cx, window, "enter");
    saved(cx, window).await;
    focus_grid_at(cx, window, 0, 2);
    press(cx, window, "cmd-z");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "shipped", "a save can't be undone");
        assert!(window.try_find("edit-bar").is_none());
    });

    edit(cx, window, 2, 2, "boxed", "enter");
    double_click(cx, window, cell(1, 2));
    write(cx, window, "z");
    press(cx, window, "cmd-z");
    press(cx, window, "enter");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 1, 2), "pending", "the typing was undone");
        assert_eq!(text_at(window, 2, 2), "boxed", "not the grid's edit");
    });
    assert_eq!(
        query(&url, "select status from orders order by id"),
        [["shipped"], ["pending"], ["paid"]]
    );
}

fn focus_grid_at(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, col: usize) {
    click(cx, window, cell(row, col));
}

/// Cells saved in a transaction that rolls back are edits again, the next save matches the values
/// the database holds, and after Commit they stay saved.
#[gpui_kit::test]
async fn sqlite_saved_cells_come_back_after_rollback(cx: &mut TestAppContext) {
    let setup = Setup {
        environment: Some(manual_commit()),
        ..Setup::default()
    };
    let (window, url) = shop(cx, "rollback.sqlite", setup).await;
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    edit(cx, window, 0, 2, "shipped", "enter");
    edit(cx, window, 0, 3, "ring", "enter");
    review(cx, window).await;
    press(cx, window, "enter");
    saved(cx, window).await;
    check(cx, window, |window| {
        assert!(window.try_find("edit-bar").is_none());
        assert!(!tab_dot(window));
    });
    edit(cx, window, 0, 3, "ring twice", "enter");

    click(cx, window, "status-rollback");
    label_starting(cx, window, "status-transaction", "No open transaction").await;
    label_starting(cx, window, "edit-bar", "1 row changed · 2 cells").await;
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "shipped");
        assert_eq!(text_at(window, 0, 3), "ring twice", "the newer edit stays");
        assert_eq!(label(window, "edit-bar"), "1 row changed · 2 cells");
        assert!(tab_dot(window));
        assert!(
            window.try_find("edit-notice").is_none(),
            "the saved line is gone"
        );
    });
    assert_eq!(
        query(&url, "select status, note from orders where id = 1"),
        [["paid", "NULL"]]
    );

    review(cx, window).await;
    press(cx, window, "enter");
    saved(cx, window).await;
    click(cx, window, "status-commit");
    label_starting(cx, window, "status-transaction", "No open transaction").await;
    ended(cx, window).await;
    check(cx, window, |window| {
        assert!(
            window.try_find("edit-bar").is_none(),
            "Commit keeps them saved"
        );
        assert_eq!(text_at(window, 0, 2), "shipped");
    });
    assert_eq!(
        query(&url, "select status, note from orders where id = 1"),
        [["shipped", "ring twice"]]
    );
}

/// The engine's idle rollback brings the saved cells back as edits.
#[gpui_kit::test]
async fn sqlite_idle_rollback_brings_saved_cells_back(cx: &mut TestAppContext) {
    // Long enough for the save to be seen before the rollback on a loaded machine.
    let mut environment = manual_commit();
    environment.safety.idle_rollback = Some(Duration::from_secs(4));
    let setup = Setup {
        environment: Some(environment),
        ..Setup::default()
    };
    let (window, url) = shop(cx, "idle-rollback.sqlite", setup).await;
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    edit(cx, window, 1, 2, "paid", "enter");
    review(cx, window).await;
    press(cx, window, "enter");
    saved(cx, window).await;
    check(cx, window, |window| {
        assert!(window.try_find("edit-bar").is_none())
    });
    back_to_result(cx, window).await;
    label_starting(cx, window, "edit-bar", "1 row changed").await;
    check(cx, window, |window| {
        assert_eq!(text_at(window, 1, 2), "paid");
        assert!(
            window.try_find("edit-notice").is_none(),
            "the saved line is gone"
        );
    });
    assert_eq!(
        query(&url, "select status from orders where id = 2"),
        [["pending"]]
    );
}

/// A result closed after a while without scrolling keeps its edits, takes new ones, and saves them.
#[gpui_kit::test]
async fn sqlite_a_closed_result_keeps_its_edits(cx: &mut TestAppContext) {
    let url = sqlite_url("idle-close.sqlite");
    build(
        &url,
        "create table big(id integer primary key, note text);
         with recursive n(i) as (select 1 union all select i + 1 from n where i < 1000)
         insert into big select i, 'n' || i from n;",
    );
    let mut environment = manual_commit();
    environment.safety.manual_commit = false;
    environment.safety.idle_close = Some(Duration::from_secs(1));
    let setup = Setup {
        environment: Some(environment),
        ..Setup::default()
    };
    let window = window_of(cx, "shop", &url, setup).await;
    select(
        cx,
        window,
        "select * from big order by id",
        "main.big · editable",
    )
    .await;
    edit(cx, window, 0, 2, "first", "enter");
    label_starting(cx, window, "result-message", "Closed after").await;
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 2), "first");
        assert_eq!(label(window, "edit-bar"), "1 row changed · 1 cell");
    });
    click(cx, window, "message-run-again");
    asks(cx, window, "unsaved-dialog").await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "unsaved-title"),
            "Save changes to 1 row of big?"
        );
        assert_eq!(
            label(window, "unsaved-explanation"),
            "Running the query again replaces the result. Unsaved edits are lost."
        );
    });
    press(cx, window, "escape");
    closed(cx, window, "unsaved-dialog").await;
    edit(cx, window, 1, 2, "second", "enter");
    review(cx, window).await;
    press(cx, window, "enter");
    saved(cx, window).await;
    assert_eq!(
        query(&url, "select note from big where id <= 2 order by id"),
        [["first"], ["second"]]
    );
}

/// The connection drops with saved cells in the open transaction: Commit says the transaction is
/// lost, and the cells are edits again.
#[gpui_kit::test]
async fn postgres_a_lost_transaction_brings_saved_cells_back(cx: &mut TestAppContext) {
    let pg = postgres_url();
    build(
        &pg,
        "drop table if exists qd_desktop_back;
         create table qd_desktop_back(id int primary key, note text);
         insert into qd_desktop_back values (1, 'a');",
    );
    let window = window_of(cx, "pg", &pg, Setup::default()).await;
    run(cx, window, "select pg_backend_pid()").await;
    let pid = check(cx, window, |window| text_at(window, 0, 1));
    let pid: i32 = pid.parse().unwrap_or_else(|_| panic!("a pid: {pid:?}"));
    run(cx, window, "begin").await;
    select(
        cx,
        window,
        "select * from qd_desktop_back",
        "public.qd_desktop_back · editable",
    )
    .await;
    edit(cx, window, 0, 2, "b", "enter");
    review(cx, window).await;
    press(cx, window, "enter");
    saved(cx, window).await;
    check(cx, window, |window| {
        assert!(window.try_find("edit-bar").is_none())
    });
    build(&pg, &format!("select pg_terminate_backend({pid});"));
    click(cx, window, "status-commit");
    back_to_result(cx, window).await;
    label_starting(cx, window, "edit-bar", "1 row changed").await;
    check(cx, window, |window| assert_eq!(text_at(window, 0, 2), "b"));
    assert_eq!(query(&pg, "select note from qd_desktop_back"), [["a"]]);
    build(&pg, "drop table qd_desktop_back");
}

fn result_tabs(window: &Window) -> Vec<usize> {
    (0..64usize)
        .filter(|&ix| visible(window, ("result-tab", ix)))
        .collect()
}

/// × of a Result tab asks when that result has cells not saved. Cancel keeps it; Review & Save…
/// saves, then closes it; Discard Edits closes it. Closing another result, or one with no edits,
/// does not ask.
#[gpui_kit::test]
async fn sqlite_closing_a_result_asks(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, "close-result.sqlite", Setup::default()).await;
    click(cx, window, "editor-area");
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(
            window,
            "select * from orders order by id; select * from orders order by id;",
            cx,
        );
        keys(window, &["cmd-shift-enter"], cx);
    });
    run_ended(cx, window).await;
    let tabs = check(cx, window, result_tabs);
    assert_eq!(tabs.len(), 2);
    click(cx, window, ("result-tab", tabs[0]));
    label_starting(cx, window, "edit-state", EDITABLE).await;
    edit(cx, window, 0, 2, "shipped", "enter");

    click(cx, window, ("close-result", tabs[1]));
    check(cx, window, |window| {
        assert!(
            !shows(window, "unsaved-dialog"),
            "the other result has no edits"
        );
        assert_eq!(result_tabs(window), [tabs[0]]);
        assert_eq!(label(window, "edit-bar"), "1 row changed · 1 cell");
    });

    click(cx, window, ("close-result", tabs[0]));
    asks(cx, window, "unsaved-dialog").await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "unsaved-title"),
            "Save changes to 1 row of orders?"
        );
        assert_eq!(
            label(window, "unsaved-explanation"),
            "Closing the result removes it. Unsaved edits are lost."
        );
    });
    press(cx, window, "escape");
    closed(cx, window, "unsaved-dialog").await;
    check(cx, window, |window| {
        assert_eq!(result_tabs(window), [tabs[0]]);
        assert_eq!(text_at(window, 0, 2), "shipped");
    });

    click(cx, window, ("close-result", tabs[0]));
    asks(cx, window, "unsaved-dialog").await;
    click(cx, window, "unsaved-review");
    asks(cx, window, "save-dialog").await;
    press(cx, window, "escape");
    closed(cx, window, "save-dialog").await;
    check(cx, window, |window| {
        assert_eq!(result_tabs(window), [tabs[0]], "a cancelled save keeps it")
    });

    click(cx, window, ("close-result", tabs[0]));
    asks(cx, window, "unsaved-dialog").await;
    click(cx, window, "unsaved-review");
    asks(cx, window, "save-dialog").await;
    press(cx, window, "enter");
    settle(cx, window, "the result to close", |window, _| {
        result_tabs(window).is_empty()
    })
    .await;
    assert_eq!(
        query(&url, "select status from orders where id = 1"),
        [["shipped"]]
    );

    select(cx, window, "select * from orders order by id", EDITABLE).await;
    edit(cx, window, 1, 2, "returned", "enter");
    let tabs = check(cx, window, result_tabs);
    click(cx, window, ("close-result", tabs[0]));
    asks(cx, window, "unsaved-dialog").await;
    click(cx, window, "unsaved-discard");
    closed(cx, window, "unsaved-dialog").await;
    check(cx, window, |window| assert!(result_tabs(window).is_empty()));
    assert_eq!(
        query(&url, "select status from orders where id = 2"),
        [["pending"]]
    );

    select(cx, window, "select * from orders order by id", EDITABLE).await;
    let tabs = check(cx, window, result_tabs);
    click(cx, window, ("close-result", tabs[0]));
    check(cx, window, |window| {
        assert!(!shows(window, "unsaved-dialog"));
        assert!(result_tabs(window).is_empty());
    });
}

fn number(window: &Window, row: usize) -> String {
    label(window, cell(row, 0))
}

/// The value panel says the number the grid shows, not how far down the row is.
#[gpui_kit::test]
async fn sqlite_the_panel_names_a_row_under_a_new_one(cx: &mut TestAppContext) {
    let (window, _) = shop(cx, "panel_rows.sqlite", Setup::default()).await;
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    click(cx, window, cell(0, 2));
    press(cx, window, "space");
    press(cx, window, "cmd-d");
    check(cx, window, |window| {
        assert_eq!(number(window, 1), "+1");
        assert_eq!(number(window, 2), "2");
    });
    for (row, name) in [(2, "row 2"), (1, "row +1"), (0, "row 1")] {
        click(cx, window, cell(row, 2));
        settle(cx, window, name, |window, _| {
            let head = window.find("value-head");
            let text = head.label().unwrap_or_default();
            text.split(" · ").any(|part| part == name)
        })
        .await;
    }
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

/// Add Row under the row picked, the empty cells' words and the editor past the counter, Duplicate
/// Row, Delete Row and Restore Row from the keys and the cell's menu, a new row deleted, then the
/// preview's order and words, the save's line, the grid after it (new rows in place, deleted rows
/// gone, the footer's count), Messages, and the selection bar.
#[gpui_kit::test]
async fn sqlite_add_duplicate_and_delete_rows(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, "rows.sqlite", Setup::default()).await;
    select(cx, window, "select * from orders order by id", EDITABLE).await;

    click(cx, window, cell(1, 2));
    press(cx, window, "alt-cmd-i");
    check(cx, window, |window| {
        assert_eq!(editor_cell(window), Some(cell(2, 2)), "past the counter id");
        assert_eq!(number(window, 2), "+1", "under row 2");
        assert_eq!(number(window, 3), "3", "rows below keep their number");
        assert_eq!(text_at(window, 2, 1), "auto");
        assert_eq!(text_at(window, 2, 3), "DEFAULT");
        assert_eq!(text_at(window, 2, 4), "DEFAULT");
        assert_eq!(label(window, "edit-bar"), "1 new row");
        assert_eq!(label(window, "result-rows"), "3 rows", "until it is saved");
        assert!(tab_dot(window));
    });
    press(cx, window, "escape");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 2, 2), "required");
        assert_eq!(label(window, "edit-bar"), "1 new row", "Esc keeps the row");
    });
    edit(cx, window, 2, 2, "packed", "enter");
    click(cx, window, cell(2, 3));
    press(cx, window, "cmd-c");
    assert_eq!(clipboard(cx), "", "a DEFAULT cell copies as nothing");

    // Row 1's note is NULL: the copy says NULL; its id is left to the server.
    click(cx, window, cell(0, 2));
    press(cx, window, "cmd-d");
    check(cx, window, |window| {
        assert_eq!(number(window, 1), "+1");
        assert_eq!(
            number(window, 3),
            "+2",
            "new rows number in the order they show"
        );
        assert_eq!(text_at(window, 1, 1), "auto");
        assert_eq!(text_at(window, 1, 2), "paid");
        assert_eq!(text_at(window, 1, 3), "NULL");
        assert_eq!(text_at(window, 1, 4), "64.5");
        assert_eq!(label(window, "edit-bar"), "2 new rows");
    });

    click(cx, window, cell(4, 2));
    press(cx, window, "cmd-backspace");
    check(cx, window, |window| {
        assert_eq!(number(window, 4), "3, to delete");
        assert_eq!(label(window, "edit-bar"), "2 new rows · 1 row to delete");
    });
    double_click(cx, window, cell(4, 2));
    check(cx, window, |window| {
        assert!(window.try_find("cell-editor").is_none(), "a row to delete");
    });
    right_click(cx, window, cell(4, 2));
    check(cx, window, |window| {
        assert_eq!(label(window, "menu-delete-row"), "Restore Row");
        assert_ne!(window.find("menu-add-row").disabled(), Some(true));
        assert_eq!(window.find("menu-edit-cell").disabled(), Some(true));
    });
    click(cx, window, "menu-delete-row");
    check(cx, window, |window| {
        assert_eq!(number(window, 4), "3");
        assert_eq!(label(window, "edit-bar"), "2 new rows");
    });
    click(cx, window, cell(4, 3));
    press(cx, window, "cmd-backspace");

    edit(cx, window, 2, 2, "shipped", "enter");
    check(cx, window, |window| {
        assert_eq!(
            label(window, "edit-bar"),
            "2 new rows · 1 row changed · 1 row to delete"
        );
    });

    // Delete Row on a new row drops it, and the next new row takes its number.
    right_click(cx, window, cell(1, 2));
    check(cx, window, |window| {
        assert_eq!(label(window, "menu-delete-row"), "Delete Row")
    });
    click(cx, window, "menu-delete-row");
    check(cx, window, |window| {
        assert_eq!(number(window, 1), "2");
        assert_eq!(number(window, 2), "+1");
        assert_eq!(text_at(window, 2, 2), "packed");
        assert_eq!(number(window, 3), "3, to delete");
        assert_eq!(
            label(window, "edit-bar"),
            "1 new row · 1 row changed · 1 row to delete"
        );
    });

    review(cx, window).await;
    let sql = check(cx, window, |window| {
        assert_eq!(
            label(window, "save-explanation"),
            "3 statements on shop, in one transaction. querydo first reads the row to delete \
             again; if it changed, nothing is saved."
        );
        assert_eq!(label(window, "run-save"), "Run 3 Statements");
        label(window, "save-sql")
    });
    let at = |what: &str| sql.find(what).unwrap_or_else(|| panic!("{what}: {sql}"));
    assert!(
        at("delete from \"main\".\"orders\"") < at("update \"main\".\"orders\"")
            && at("update \"main\".\"orders\"") < at("insert into \"main\".\"orders\""),
        "{sql}"
    );
    check(cx, window, |window| {
        assert!(
            window.try_find("save-cascade").is_none(),
            "no table refers to orders"
        )
    });
    press(cx, window, "enter");
    let text = saved(cx, window).await;
    assert!(
        text.starts_with("Saved main.orders in ")
            && text.ends_with(
                " ms: 1 new row, 1 row changed, 1 row deleted. The grid shows the values the \
                 server stored."
            ),
        "{text}"
    );
    assert_eq!(
        query(&url, "select id, status, note from orders order by id"),
        [
            ["1", "paid", "NULL"],
            ["2", "shipped", ""],
            ["3", "packed", "NULL"]
        ]
    );
    check(cx, window, |window| {
        assert!(window.try_find("edit-bar").is_none());
        assert!(!tab_dot(window));
        assert_eq!(number(window, 2), "3", "a saved new row is a row");
        assert_eq!(text_at(window, 2, 1), "3", "as the server numbered it");
        assert_eq!(text_at(window, 2, 3), "NULL");
        assert!(
            window.try_find(cell(3, 0)).is_none(),
            "the deleted row left"
        );
        assert_eq!(label(window, "result-rows"), "3 rows");
    });
    let lines = messages(cx, window);
    let wrote: Vec<&str> = lines
        .iter()
        .filter_map(|line| {
            ["1 row deleted", "1 row updated", "1 row inserted"]
                .into_iter()
                .find(|end| line.ends_with(end))
        })
        .collect();
    assert_eq!(
        wrote,
        ["1 row deleted", "1 row updated", "1 row inserted"],
        "{lines:?}"
    );
    back_to_last_result(cx, window);

    edit(cx, window, 2, 3, "fragile", "enter");
    check(cx, window, |window| {
        assert_eq!(label(window, "edit-bar"), "1 row changed · 1 cell")
    });
    click(cx, window, "discard-edits");

    // Delete Rows of the selection bar drops the selection; the same rows picked again give
    // Restore Rows.
    click(cx, window, cell(0, 0));
    click_with(cx, window, cell(1, 0), one_more());
    check(cx, window, |window| {
        assert_eq!(label(window, "selection-delete"), "Delete Rows")
    });
    click(cx, window, "selection-delete");
    check(cx, window, |window| {
        assert_eq!(number(window, 0), "1, to delete");
        assert_eq!(number(window, 1), "2, to delete");
        assert_eq!(label(window, "edit-bar"), "2 rows to delete");
        assert!(window.try_find("selection-rows").is_none());
    });
    click(cx, window, cell(0, 0));
    click_with(cx, window, cell(1, 0), one_more());
    check(cx, window, |window| {
        assert_eq!(label(window, "selection-restore"), "Restore Rows")
    });
    click(cx, window, "selection-restore");
    check(cx, window, |window| {
        assert_eq!(number(window, 0), "1");
        assert!(window.try_find("edit-bar").is_none());
    });
}

/// A row added and saved is a row like those read: deleted by a later save, it leaves the grid and
/// the rows under it move up.
#[gpui_kit::test]
async fn sqlite_a_saved_new_row_deleted_leaves_the_grid(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, "rows-saved-then-deleted.sqlite", Setup::default()).await;
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    click(cx, window, cell(1, 2));
    press(cx, window, "alt-cmd-i");
    press(cx, window, "escape");
    edit(cx, window, 2, 2, "packed", "enter");
    review(cx, window).await;
    press(cx, window, "enter");
    saved(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(text_at(window, 2, 1), "4");
        assert_eq!(text_at(window, 2, 2), "packed");
        assert_eq!(label(window, "result-rows"), "4 rows");
    });

    click(cx, window, cell(2, 2));
    press(cx, window, "cmd-backspace");
    check(cx, window, |window| {
        assert_eq!(label(window, "edit-bar"), "1 row to delete")
    });
    review(cx, window).await;
    press(cx, window, "enter");
    saved(cx, window).await;
    assert_eq!(
        query(&url, "select id from orders order by id"),
        [["1"], ["2"], ["3"]]
    );
    check(cx, window, |window| {
        assert_eq!(label(window, "result-rows"), "3 rows");
        assert_eq!(text_at(window, 2, 1), "3", "the row under it moved up");
        assert_eq!(number(window, 2), "3");
        assert!(
            window.try_find(cell(3, 0)).is_none(),
            "the deleted row left"
        );
    });
}

fn back_to_last_result(cx: &mut TestAppContext, window: AnyWindowHandle) {
    act(cx, window, |window, cx| {
        let ix = (0..16usize)
            .rev()
            .find(|&ix| visible(window, ("result-tab", ix)))
            .expect("a result tab");
        window.click(("result-tab", ix), cx);
    });
}

/// A result that can't be edited takes no rows: the menu's row items are off and the keys do
/// nothing, while the footer says why.
#[gpui_kit::test]
async fn sqlite_a_read_only_result_takes_no_rows(cx: &mut TestAppContext) {
    let (window, _) = shop(cx, "rows-read-only.sqlite", Setup::default()).await;
    select(
        cx,
        window,
        "select status, count(*) from orders group by status",
        "Read-only: add id, the primary key of orders",
    )
    .await;
    right_click(cx, window, cell(0, 1));
    check(cx, window, |window| {
        for item in ["menu-add-row", "menu-duplicate-row", "menu-delete-row"] {
            assert_eq!(window.find(item).disabled(), Some(true), "{item}");
        }
    });
    press(cx, window, "escape");
    click(cx, window, cell(0, 1));
    for key in ["alt-cmd-i", "cmd-d", "cmd-backspace"] {
        press(cx, window, key);
        check(cx, window, |window| {
            assert_eq!(number(window, 0), "1", "{key}");
            assert!(window.try_find("edit-bar").is_none(), "{key}");
        });
    }
}

/// New rows and marks ask before the query runs again; in a transaction the user commits, Rollback
/// brings saved new rows back with their text and deleted rows back marked, and Commit keeps them.
#[gpui_kit::test]
async fn sqlite_rows_come_back_after_rollback(cx: &mut TestAppContext) {
    let setup = Setup {
        environment: Some(manual_commit()),
        ..Setup::default()
    };
    let (window, url) = shop(cx, "rows-rollback.sqlite", setup).await;
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    click(cx, window, cell(0, 2));
    press(cx, window, "alt-cmd-i");
    press(cx, window, "escape");
    start_run(cx, window, "select * from orders order by id");
    asks(cx, window, "unsaved-dialog").await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "unsaved-title"),
            "Save changes to 1 row of orders?"
        )
    });
    click(cx, window, "unsaved-discard");
    run_ended(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(number(window, 1), "2");
        assert!(window.try_find("edit-bar").is_none());
    });

    click(cx, window, cell(2, 2));
    press(cx, window, "alt-cmd-i");
    write(cx, window, "boxed");
    press(cx, window, "enter");
    click(cx, window, cell(0, 2));
    press(cx, window, "cmd-backspace");
    review(cx, window).await;
    press(cx, window, "enter");
    saved(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(number(window, 2), "3");
        assert_eq!(text_at(window, 2, 2), "boxed");
        assert!(window.try_find("edit-bar").is_none());
    });

    click(cx, window, "status-rollback");
    label_starting(cx, window, "status-transaction", "No open transaction").await;
    label_starting(cx, window, "edit-bar", "1 new row · 1 row to delete").await;
    check(cx, window, |window| {
        assert_eq!(number(window, 0), "1, to delete");
        assert_eq!(number(window, 3), "+1");
        assert_eq!(text_at(window, 3, 1), "auto");
        assert_eq!(text_at(window, 3, 2), "boxed");
        assert!(tab_dot(window));
    });
    assert_eq!(
        query(&url, "select id from orders order by id"),
        [["1"], ["2"], ["3"]]
    );

    review(cx, window).await;
    press(cx, window, "enter");
    saved(cx, window).await;
    click(cx, window, "status-commit");
    label_starting(cx, window, "status-transaction", "No open transaction").await;
    ended(cx, window).await;
    check(cx, window, |window| {
        assert!(window.try_find("edit-bar").is_none(), "Commit keeps them");
        assert_eq!(number(window, 2), "3");
    });
    assert_eq!(
        query(&url, "select id, status from orders order by id"),
        [["2", "pending"], ["3", "paid"], ["4", "boxed"]]
    );
}

/// A new row stays under the row it was added under when the loaded rows are sorted.
#[gpui_kit::test]
async fn sqlite_new_rows_stay_under_their_row_when_sorted(cx: &mut TestAppContext) {
    let (window, _) = shop(cx, "rows-sorted.sqlite", Setup::default()).await;
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    click(cx, window, cell(1, 2));
    press(cx, window, "alt-cmd-i");
    write(cx, window, "aaa");
    press(cx, window, "enter");
    click(cx, window, ("column-head", 1usize));
    settle(cx, window, "the sort", |window, _| {
        text_at(window, 2, 2) == "pending"
    })
    .await;
    check(cx, window, |window| {
        assert_eq!(text_at(window, 0, 1), "1");
        assert_eq!(text_at(window, 1, 1), "3");
        assert_eq!(number(window, 3), "+1");
        assert_eq!(text_at(window, 3, 2), "aaa");
    });
    click(cx, window, ("column-head", 1usize));
    settle(cx, window, "the sort", |window, _| {
        text_at(window, 0, 2) == "pending"
    })
    .await;
    check(cx, window, |window| {
        assert_eq!(number(window, 1), "+1");
        assert_eq!(number(window, 2), "2");
        assert_eq!(text_at(window, 2, 2), "paid");
    });
}

/// Rows added and deleted on PostgreSQL: an identity, a generated column and a default; the cascade
/// warning in the preview; the row read back with the values the server stored; a delete the server
/// refuses names the row and marks its number.
#[gpui_kit::test]
async fn postgres_rows_read_back_and_a_refused_delete(cx: &mut TestAppContext) {
    let pg = postgres_url();
    build(
        &pg,
        "drop table if exists qd_desktop_rows_notes;
         drop table if exists qd_desktop_rows_items;
         drop table if exists qd_desktop_rows;
         create table qd_desktop_rows(
             id int generated by default as identity primary key,
             status text not null,
             amount numeric(12,2) default 0,
             total numeric(12,2) generated always as (amount * 2) stored,
             note text
         );
         insert into qd_desktop_rows(status, amount)
             values ('paid', 10), ('pending', 20), ('paid', 30);
         create table qd_desktop_rows_items(
             order_id int references qd_desktop_rows(id) on delete cascade,
             sku text
         );
         insert into qd_desktop_rows_items values (1, 'a'), (1, 'b');
         create table qd_desktop_rows_notes(
             order_id int references qd_desktop_rows(id),
             body text
         );
         insert into qd_desktop_rows_notes values (2, 'keep');",
    );
    let window = window_of(cx, "pg", &pg, Setup::default()).await;
    activate(cx, window);
    select(
        cx,
        window,
        "select * from qd_desktop_rows order by id",
        "public.qd_desktop_rows · editable",
    )
    .await;
    right_click(cx, window, cell(2, 2));
    click(cx, window, "menu-add-row");
    check(cx, window, |window| {
        assert_eq!(editor_cell(window), Some(cell(3, 2)));
        assert_eq!(number(window, 3), "+1");
        assert_eq!(text_at(window, 3, 1), "auto");
        assert_eq!(text_at(window, 3, 3), "DEFAULT");
        assert_eq!(text_at(window, 3, 4), "generated");
        assert_eq!(text_at(window, 3, 5), "DEFAULT");
    });
    write(cx, window, "pending");
    press(cx, window, "tab");
    check(cx, window, |window| {
        assert_eq!(
            editor_cell(window),
            Some(cell(3, 3)),
            "past nothing typeable"
        )
    });
    write(cx, window, "12.5");
    press(cx, window, "enter");
    click(cx, window, cell(0, 2));
    press(cx, window, "cmd-backspace");

    review(cx, window).await;
    settle(cx, window, "the cascade warning", |window, _| {
        shows(window, "save-cascade")
    })
    .await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "save-cascade"),
            "Deleting rows of qd_desktop_rows also deletes their rows in qd_desktop_rows_items \
             (ON DELETE CASCADE). querydo can't tell how many."
        );
        assert_eq!(
            label(window, "save-explanation"),
            "2 statements on pg, in one transaction. querydo first reads the row to delete \
             again; if it changed, nothing is saved."
        );
        assert_eq!(label(window, "run-save"), "Run 2 Statements");
    });
    press(cx, window, "enter");
    let text = saved(cx, window).await;
    assert!(
        text.ends_with(
            " ms: 1 new row, 1 row deleted. The grid shows the values the server stored."
        ),
        "{text}"
    );
    check(cx, window, |window| {
        assert_eq!(number(window, 0), "1");
        assert_eq!(text_at(window, 0, 1), "2");
        assert_eq!(number(window, 2), "3");
        assert_eq!(text_at(window, 2, 1), "4");
        assert_eq!(text_at(window, 2, 3), "12.50");
        assert_eq!(text_at(window, 2, 4), "25.00", "computed by the server");
        assert_eq!(text_at(window, 2, 5), "NULL");
        assert_eq!(label(window, "result-rows"), "3 rows");
    });
    assert_eq!(
        query(
            &pg,
            "select id::text, status, total::text from qd_desktop_rows order by id"
        ),
        [
            ["2", "pending", "40.00"],
            ["3", "paid", "60.00"],
            ["4", "pending", "25.00"]
        ]
    );
    assert_eq!(
        query(&pg, "select count(*)::text from qd_desktop_rows_items"),
        [["0"]],
        "the cascade"
    );

    click(cx, window, cell(0, 2));
    press(cx, window, "cmd-backspace");
    review(cx, window).await;
    press(cx, window, "enter");
    let text = notice(cx, window, "Nothing was saved. Row 1 (id 2): ERROR 23503: ").await;
    assert!(text.ends_with("Your edits are kept."), "{text}");
    run_ended(cx, window).await;
    assert_eq!(failed_row(cx, window), Some(1), "the row of id 2");
    check(cx, window, |window| {
        assert_eq!(number(window, 0), "1, to delete");
        assert_eq!(label(window, "edit-bar"), "1 row to delete");
    });
    click(cx, window, "discard-edits");
    build(
        &pg,
        "drop table qd_desktop_rows_notes;
         drop table qd_desktop_rows_items;
         drop table qd_desktop_rows;",
    );
}

/// MySQL has no way to read back a row whose key comes from DEFAULT. The line says so; the row
/// shows the text typed, takes no edit, and Delete Row is off for it and says why.
#[gpui_kit::test]
async fn mysql_a_new_row_not_read_back(cx: &mut TestAppContext) {
    let my = mysql_url();
    build(
        &my,
        "drop table if exists qd_desktop_rows;
         create table qd_desktop_rows(
             id char(36) primary key default (uuid()),
             name varchar(20)
         );
         insert into qd_desktop_rows(name) values ('Kiosk 1');",
    );
    let window = window_of(cx, "my", &my, Setup::default()).await;
    select(
        cx,
        window,
        "select * from qd_desktop_rows",
        "qd_test.qd_desktop_rows · editable",
    )
    .await;
    click(cx, window, cell(0, 2));
    press(cx, window, "alt-cmd-i");
    check(cx, window, |window| {
        assert_eq!(
            editor_cell(window),
            Some(cell(1, 1)),
            "a key with a default takes a value"
        )
    });
    press(cx, window, "tab");
    write(cx, window, "Kiosk 3");
    press(cx, window, "enter");
    check(cx, window, |window| {
        assert_eq!(text_at(window, 1, 1), "DEFAULT");
        assert_eq!(text_at(window, 1, 2), "Kiosk 3");
    });
    review(cx, window).await;
    press(cx, window, "enter");
    let text = saved(cx, window).await;
    assert!(
        text.starts_with("Saved qd_test.qd_desktop_rows in ")
            && text.ends_with(
                " ms: 1 new row. MySQL gives no way to read it back, because its key comes from \
                 DEFAULT. Run the query again to see what the server stored."
            ),
        "{text}"
    );
    check(cx, window, |window| {
        assert!(window.try_find("edit-bar").is_none());
        assert_eq!(number(window, 1), "2", "saved");
        assert_eq!(text_at(window, 1, 2), "Kiosk 3", "the text typed");
        assert_eq!(label(window, "result-rows"), "2 rows");
    });
    double_click(cx, window, cell(1, 2));
    check(cx, window, |window| {
        assert!(window.try_find("cell-editor").is_none());
        assert_eq!(
            label(window, "edit-warning"),
            "This row was saved but not read back: run the query again to edit it."
        );
    });
    right_click(cx, window, cell(1, 2));
    check(cx, window, |window| {
        assert_eq!(window.find("menu-delete-row").disabled(), Some(true));
        assert_ne!(window.find("menu-duplicate-row").disabled(), Some(true));
    });
    press(cx, window, "escape");
    click(cx, window, cell(1, 1));
    press(cx, window, "cmd-backspace");
    check(cx, window, |window| {
        assert_eq!(number(window, 1), "2");
        assert_eq!(
            label(window, "edit-warning"),
            "This row was saved but not read back: run the query again to delete it."
        );
    });
    assert_eq!(
        query(&my, "select name from qd_desktop_rows order by name"),
        [["Kiosk 1"], ["Kiosk 3"]]
    );
    build(&my, "drop table qd_desktop_rows");
}

/// SQLite deletes the rows that refer to a row deleted only when the connection turns foreign keys
/// on; without it the preview gives no cascade warning.
#[gpui_kit::test]
async fn sqlite_the_cascade_warning_follows_foreign_keys(cx: &mut TestAppContext) {
    let tables = "create table orders(id integer primary key, status text);
         insert into orders values (1, 'paid'), (2, 'open');
         create table items(order_id integer references orders(id) on delete cascade, sku text);
         insert into items values (1, 'a'), (1, 'b');";
    for keys in [false, true] {
        let file = sqlite_url(&format!("cascade-{keys}.sqlite"));
        build(&file, tables);
        let url = if keys {
            format!("{file}?foreign_keys=on")
        } else {
            file.clone()
        };
        let window = window_of(cx, "shop", &url, Setup::default()).await;
        select(cx, window, "select * from orders order by id", EDITABLE).await;
        click(cx, window, cell(0, 2));
        press(cx, window, "cmd-backspace");
        review(cx, window).await;
        if keys {
            settle(cx, window, "the cascade warning", |window, _| {
                shows(window, "save-cascade")
            })
            .await;
            check(cx, window, |window| {
                assert_eq!(
                    label(window, "save-cascade"),
                    "Deleting rows of orders also deletes their rows in items (ON DELETE \
                     CASCADE). querydo can't tell how many."
                )
            });
        } else {
            // Time for a warning to come, as it does above with foreign keys on.
            cx.executor().allow_parking();
            std::thread::sleep(Duration::from_millis(600));
            cx.run_until_parked();
            check(cx, window, |window| {
                assert!(
                    window.try_find("save-cascade").is_none(),
                    "foreign keys off"
                )
            });
        }
        press(cx, window, "enter");
        saved(cx, window).await;
        let left = if keys { "0" } else { "2" };
        assert_eq!(
            query(&file, "select count(*) from items"),
            [[left]],
            "{keys}"
        );
        cx.update(|cx| cx.quit());
    }
}

/// The statements give way in a low window: the warning and the buttons are there without a scroll.
#[gpui_kit::test]
async fn sqlite_the_preview_fits_the_smallest_window(cx: &mut TestAppContext) {
    let file = sqlite_url("low-window.sqlite");
    build(
        &file,
        "create table orders(id integer primary key, note text);
         insert into orders values (1, 'a'), (2, 'b'), (3, 'c'), (4, 'd');
         create table items(order_id integer references orders(id) on delete cascade);",
    );
    let url = format!("{file}?foreign_keys=on");
    let window = window_of(cx, "shop", &url, Setup::default()).await;
    select(cx, window, "select * from orders order by id", EDITABLE).await;
    let long = "a note long enough to take more than one line of the preview ".repeat(4);
    for row in 0..3 {
        edit(cx, window, row, 2, &long, "enter");
    }
    click(cx, window, cell(3, 2));
    press(cx, window, "cmd-backspace");
    review(cx, window).await;
    settle(cx, window, "the cascade warning", |window, _| {
        shows(window, "save-cascade")
    })
    .await;
    at_each_size(cx, window, |window, _| {
        let stay = [
            "save-title",
            "save-explanation",
            "save-cascade",
            "copy-sql",
            "run-save",
        ];
        fits(window, "save-dialog", &stay);
        let statements = window.find("save-sql").bounds();
        assert!(statements.size.height >= px(54.), "{statements:?}");
        let below = window.find("save-cascade").bounds();
        assert!(
            statements.bottom() < below.top(),
            "{statements:?}, {below:?}"
        );
    });
}
