//! Transactions in the window: the commit mode of a tab, the transaction bar with Commit and
//! Rollback, what Messages says when a transaction ends, and the questions while one is open.
//! SQLite files in the temp directory; the tests named `postgres_` and `mysql_` need the databases
//! of `docker/compose.yml`.

use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Action as _, AnyWindowHandle, App, AppContext as _, TestAppContext, Window};
use qd_core::ConnectionConfig;
use qd_engine::{Engine, Secrets, Settings};
use qd_store::{AddOptions, Environment, EnvironmentColor, EnvironmentId, Prompt, Safety};

#[allow(dead_code)]
mod common;

use common::*;

const ROWS: &str = "create table t(x integer);
     insert into t values (1), (2), (3);";

fn sqlite_url(name: &str) -> String {
    format!("sqlite://{}", sqlite_file(name).display())
}

/// Manual commit, no question before dangerous statements, and `idle_rollback`.
fn desk(idle_rollback: Option<Duration>) -> Environment {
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
            idle_rollback,
        },
    }
}

/// Connections on `urls`, all in `environment`, and a window with a tab of the first.
async fn window_of(
    cx: &mut TestAppContext,
    urls: &[(&str, &str)],
    environment: Option<Environment>,
) -> AnyWindowHandle {
    let saved = store(&[]);
    let environment = environment.map(|environment| {
        saved.store.add_environment(&environment).unwrap();
        environment.id
    });
    for (name, url) in urls {
        let (config, password) = ConnectionConfig::from_url(url).unwrap();
        saved
            .store
            .add(
                name,
                &config,
                AddOptions {
                    environment,
                    ..AddOptions::default()
                },
                password.as_ref(),
                Prompt::Never,
            )
            .unwrap();
    }
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    window
}

/// A SQLite file holding `t` with three rows, as connection `shop`, in `environment`.
async fn shop(
    cx: &mut TestAppContext,
    environment: Option<Environment>,
) -> (AnyWindowHandle, String) {
    let url = sqlite_url("shop.sqlite");
    build(&url, ROWS);
    let window = window_of(cx, &[("shop", &url)], environment).await;
    (window, url)
}

/// Replaces the editor's text and runs it with `keystroke`.
fn run(window: &mut Window, text: &str, keystroke: &str, cx: &mut App) {
    keys(window, &["cmd-a"], cx);
    type_text(window, text, cx);
    keys(window, &[keystroke], cx);
}

/// Once the run ends: Commit and Rollback are off while a statement runs.
async fn bar_says(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str) -> String {
    run_ended(cx, window).await;
    label_starting(cx, window, "status-transaction", start).await
}

async fn no_bar(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the transaction bar to go", |window, _| {
        window.try_find("status-transaction").is_none()
    })
    .await;
}

/// Waits for a line of Messages, which shows its lines only while it is the tab in front.
async fn line(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    settle(cx, window, text, |window, cx| {
        show_messages(window, cx);
        message_lines(window).iter().any(|line| line == text)
    })
    .await;
}

fn show_messages(window: &mut Window, cx: &mut App) {
    if window.try_find("messages-tab").is_some() && !shows(window, "messages") {
        window.click("messages-tab", cx);
        window.render_frame(cx);
    }
}

fn lines_saying(window: &Window, text: &str) -> usize {
    message_lines(window)
        .iter()
        .filter(|line| *line == text)
        .count()
}

async fn asks(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| shows(window, id)).await;
}

async fn closed(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| !shows(window, id)).await;
}

/// Rows `sql` reads, from a session of its own.
fn rows(url: &str, sql: &str) -> usize {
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
        run.finished().await;
        let rows = run.buffer().len();
        let _ = session.close().await;
        rows
    })
}

fn count(url: &str) -> usize {
    rows(url, "select * from t")
}

/// Manual commit holds the statements until Commit; Rollback drops them. Only the app's Commit and
/// Rollback write a line; a `COMMIT` the user types has its own.
#[gpui_kit::test]
async fn manual_commit_holds_changes_until_commit(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, Some(desk(None))).await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "status-mode"), "Manual commit");
        assert!(
            window.try_find("status-transaction").is_none(),
            "no session"
        );
        run(window, "insert into t values (4);", "cmd-enter", cx);
    });
    let open = bar_says(cx, window, "Transaction open · 1 statement · 0:0").await;
    assert!(!open.contains("rolls back"), "{open}");
    act(cx, window, |window, _| {
        assert!(shows(window, "status-rollback"));
        assert!(shows(window, "status-commit"));
    });
    assert_eq!(count(&url), 3, "nothing committed yet");

    act(cx, window, |window, cx| window.click("status-commit", cx));
    line(cx, window, "Committed 1 statement.").await;
    bar_says(cx, window, "No open transaction").await;
    act(cx, window, |window, _| {
        assert!(window.try_find("status-commit").is_none());
        assert!(window.try_find("status-rollback").is_none());
    });
    assert_eq!(count(&url), 4);

    act(cx, window, |window, cx| {
        run(
            window,
            "delete from t where x = 4;\nupdate t set x = 0;",
            "cmd-shift-enter",
            cx,
        )
    });
    bar_says(cx, window, "Transaction open · 2 statements").await;
    act(cx, window, |window, cx| window.click("status-rollback", cx));
    line(cx, window, "Rolled back 2 statements.").await;
    bar_says(cx, window, "No open transaction").await;
    assert_eq!(rows(&url, "select * from t where x = 0"), 0);
    assert_eq!(count(&url), 4);

    act(cx, window, |window, cx| {
        run(window, "insert into t values (5);", "cmd-enter", cx)
    });
    bar_says(cx, window, "Transaction open · 1 statement").await;
    act(cx, window, |window, cx| {
        run(window, "commit;", "cmd-enter", cx)
    });
    bar_says(cx, window, "No open transaction").await;
    run_ended(cx, window).await;
    pause(cx).await;
    act(cx, window, |window, cx| {
        show_messages(window, cx);
        assert_eq!(lines_saying(window, "Committed 1 statement."), 1);
        assert!(window.try_find("messages-notice").is_none());
    });
    assert_eq!(count(&url), 5);
}

/// The mode menu; changing the mode with a transaction open asks to end it first. In auto-commit, a
/// `BEGIN` the user types shows the same bar.
#[gpui_kit::test]
async fn the_mode_menu_ends_the_transaction_first(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, Some(desk(None))).await;
    act(cx, window, |window, cx| {
        run(window, "insert into t values (4);", "cmd-enter", cx)
    });
    bar_says(cx, window, "Transaction open · 1 statement").await;
    act(cx, window, |window, cx| window.click("status-mode", cx));
    act(cx, window, |window, cx| {
        assert!(shows(window, "mode-menu"));
        assert!(shows(window, "mode-manual"));
        window.click("mode-auto", cx);
    });
    asks(cx, window, "transaction-dialog").await;
    let tab = act_read(cx, window, |window| label(window, tab(active_tab(window))));
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "transaction-title"),
            "End the transaction first?"
        );
        assert_eq!(
            label(window, "transaction-explanation"),
            format!(
                "{tab} has an open transaction with 1 statement on shop. Auto-commit starts \
                 after it ends."
            )
        );
        assert!(shows(window, "end-rollback"));
        assert!(shows(window, "end-commit"));
        keys(window, &["enter"], cx);
    });
    closed(cx, window, "transaction-dialog").await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "status-mode"),
            "Manual commit",
            "Enter is Cancel"
        );
        assert!(label(window, "status-transaction").starts_with("Transaction open"));
        window.click("status-mode", cx);
    });
    act(cx, window, |window, cx| window.click("mode-auto", cx));
    asks(cx, window, "transaction-dialog").await;
    act(cx, window, |window, cx| window.click("end-commit", cx));
    line(cx, window, "Committed 1 statement.").await;
    settle(cx, window, "auto-commit", |window, _| {
        label(window, "status-mode") == "Auto-commit"
    })
    .await;
    no_bar(cx, window).await;
    assert_eq!(count(&url), 4);

    act(cx, window, |window, cx| {
        run(window, "insert into t values (5);", "cmd-enter", cx)
    });
    run_ended(cx, window).await;
    assert_eq!(count(&url), 5, "auto-commit");
    act(cx, window, |window, _| {
        assert!(window.try_find("status-transaction").is_none())
    });

    act(cx, window, |window, cx| {
        run(window, "begin;", "cmd-enter", cx)
    });
    bar_says(cx, window, "Transaction open · 0 statements").await;
    act(cx, window, |window, cx| {
        run(window, "insert into t values (6);", "cmd-enter", cx)
    });
    bar_says(cx, window, "Transaction open · 1 statement").await;
    act(cx, window, |window, cx| window.click("status-rollback", cx));
    line(cx, window, "Rolled back 1 statement.").await;
    no_bar(cx, window).await;
    assert_eq!(count(&url), 5);

    act(cx, window, |window, cx| window.click("status-mode", cx));
    act(cx, window, |window, cx| window.click("mode-manual", cx));
    act(cx, window, |window, _| {
        assert!(!shows(window, "transaction-dialog"), "nothing open");
        assert!(!shows(window, "mode-menu"));
        assert_eq!(label(window, "status-mode"), "Manual commit");
    });
    act(cx, window, |window, cx| {
        run(window, "insert into t values (7);", "cmd-enter", cx)
    });
    bar_says(cx, window, "Transaction open · 1 statement").await;
    assert_eq!(count(&url), 5, "manual again");
}

fn act_read<T>(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    f: impl FnOnce(&mut Window) -> T,
) -> T {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        f(window)
    })
    .unwrap()
}

/// Closing a tab asks about its transaction first, then about its text.
#[gpui_kit::test]
async fn closing_a_tab_ends_its_transaction_first(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, Some(desk(None))).await;
    act(cx, window, |window, cx| {
        run(window, "insert into t values (4);", "cmd-enter", cx)
    });
    bar_says(cx, window, "Transaction open · 1 statement").await;
    let before = act_read(cx, window, |window| tabs(window));
    let tab = act_read(cx, window, |window| label(window, tab(active_tab(window))));
    act(cx, window, |window, cx| keys(window, &["cmd-w"], cx));
    asks(cx, window, "transaction-dialog").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "transaction-title"), format!("Close {tab}?"));
        assert_eq!(
            label(window, "transaction-explanation"),
            format!(
                "{tab} has an open transaction on shop: 1 statement, not committed. Closing the \
                 tab rolls it back."
            )
        );
        assert_eq!(label(window, "end-rollback"), "Rollback and Close");
        assert_eq!(label(window, "end-commit"), "Commit and Close");
        opens_on(
            window,
            "transaction-dialog",
            "cancel",
            &["end-commit", "end-rollback"],
        );
        let left = |window: &mut Window, id: &'static str| {
            window
                .within("transaction-dialog")
                .find(id)
                .bounds()
                .origin
                .x
        };
        assert!(left(window, "end-commit") < left(window, "end-rollback"));
        assert!(!has_title_icon(window, "transaction-dialog"));
        window.within("transaction-dialog").click("cancel", cx);
    });
    closed(cx, window, "transaction-dialog").await;
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), before);
        keys(window, &["cmd-w"], cx);
    });
    asks(cx, window, "transaction-dialog").await;
    act(cx, window, |window, cx| window.click("end-rollback", cx));
    asks(cx, window, "close-dialog").await;
    act(cx, window, |window, cx| {
        assert!(!shows(window, "transaction-dialog"));
        opens_on(window, "close-dialog", "save", &["discard", "cancel"]);
        assert!(!has_title_icon(window, "close-dialog"));
        window.click("discard", cx);
    });
    closed(cx, window, "close-dialog").await;
    act(cx, window, |window, _| {
        assert_eq!(before, std::slice::from_ref(&tab));
        assert_eq!(
            groups(window),
            ["No Connection"],
            "the tab was the only one of shop"
        );
    });
    assert_eq!(count(&url), 3, "rolled back");
}

/// A `SELECT` still reading its rows is in the open transaction: the bar and the question
/// before closing the tab count it.
#[gpui_kit::test]
async fn a_select_still_reading_counts_in_the_transaction(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, Some(desk(None))).await;
    act(cx, window, |window, cx| {
        run(
            window,
            "with recursive c(n) as (select 1 union all select n + 1 from c where n < 5000)\n\
             select n from c;",
            "cmd-enter",
            cx,
        )
    });
    label_starting(
        cx,
        window,
        "result-rows",
        "200 rows loaded · scroll for more",
    )
    .await;
    bar_says(cx, window, "Transaction open · 1 statement").await;
    let tab = act_read(cx, window, |window| label(window, tab(active_tab(window))));
    act(cx, window, |window, cx| keys(window, &["cmd-w"], cx));
    asks(cx, window, "transaction-dialog").await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "transaction-explanation"),
            format!(
                "{tab} has an open transaction on shop: 1 statement, not committed. Closing the \
                 tab rolls it back."
            )
        );
        window.within("transaction-dialog").click("cancel", cx);
    });
    closed(cx, window, "transaction-dialog").await;

    act(cx, window, |window, cx| {
        run(window, "insert into t values (4);", "cmd-enter", cx)
    });
    bar_says(cx, window, "Transaction open · 2 statements").await;
    act(cx, window, |window, cx| window.click("status-commit", cx));
    line(cx, window, "Committed 2 statements.").await;
    assert_eq!(count(&url), 4);
}

/// Switching the tab to another connection, and saving its connection, end the transaction first;
/// Cancel over the connection dialog leaves the dialog open.
#[gpui_kit::test]
async fn switching_and_saving_end_the_transaction_first(cx: &mut TestAppContext) {
    let url = sqlite_url("shop.sqlite");
    build(&url, ROWS);
    let other = sqlite_url("other.sqlite");
    build(&other, ROWS);
    let window = window_of(cx, &[("shop", &url), ("stock", &other)], Some(desk(None))).await;
    act(cx, window, |window, cx| {
        run(window, "insert into t values (4);", "cmd-enter", cx)
    });
    bar_says(cx, window, "Transaction open · 1 statement").await;
    let tab = act_read(cx, window, |window| label(window, tab(active_tab(window))));
    act(cx, window, |window, cx| {
        window.click("connection", cx);
        window.render_frame(cx);
        window.click(("pick", 1usize), cx);
    });
    asks(cx, window, "transaction-dialog").await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "transaction-title"),
            format!("Switch {tab} to stock?")
        );
        assert_eq!(
            label(window, "transaction-explanation"),
            format!(
                "{tab} has an open transaction on shop: 1 statement, not committed. Switching \
                 rolls it back."
            )
        );
        assert_eq!(label(window, "end-commit"), "Commit and Switch");
        window.click("end-commit", cx);
    });
    line(cx, window, "Committed 1 statement.").await;
    settle(cx, window, "the switch", |window, _| {
        label(window, "status-connection").starts_with("stock ")
    })
    .await;
    assert_eq!(count(&url), 4);

    act(cx, window, |window, cx| {
        run(window, "insert into t values (4);", "cmd-enter", cx)
    });
    bar_says(cx, window, "Transaction open · 1 statement").await;
    act(cx, window, |window, cx| {
        window.right_click(row(1), cx);
        window.render_frame(cx);
        window.click("menu-edit", cx);
    });
    asks(cx, window, "connection-dialog").await;
    act(cx, window, |window, cx| window.click("save", cx));
    asks(cx, window, "transaction-dialog").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "transaction-title"), "Save stock?");
        assert_eq!(
            label(window, "transaction-explanation"),
            format!("{tab} has an open transaction with 1 statement. Saving closes its session.")
        );
        assert_eq!(label(window, "end-rollback"), "Rollback and Save");
        window.within("transaction-dialog").click("cancel", cx);
    });
    closed(cx, window, "transaction-dialog").await;
    act(cx, window, |window, cx| {
        assert!(
            shows(window, "connection-dialog"),
            "Cancel keeps the dialog"
        );
        window.click("save", cx);
    });
    asks(cx, window, "transaction-dialog").await;
    act(cx, window, |window, cx| window.click("end-rollback", cx));
    closed(cx, window, "connection-dialog").await;
    line(cx, window, "Rolled back 1 statement.").await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "transaction-dialog"));
        assert!(
            window.try_find("status-transaction").is_none(),
            "session closed"
        );
    });
    assert_eq!(count(&other), 3);
}

/// Quit lists every tab with an open transaction; there is no Commit All.
#[gpui_kit::test]
async fn quit_lists_the_open_transactions(cx: &mut TestAppContext) {
    let url = sqlite_url("shop.sqlite");
    build(&url, ROWS);
    let other = sqlite_url("other.sqlite");
    build(&other, ROWS);
    let window = window_of(cx, &[("shop", &url), ("stock", &other)], Some(desk(None))).await;
    act(cx, window, |window, cx| {
        run(window, "insert into t values (4);", "cmd-enter", cx)
    });
    bar_says(cx, window, "Transaction open · 1 statement").await;
    let first = act_read(cx, window, |window| label(window, tab(active_tab(window))));
    act(cx, window, |window, cx| window.double_click(row(1), cx));
    act(cx, window, |window, cx| {
        run(
            window,
            "insert into t values (4);\ninsert into t values (5);",
            "cmd-shift-enter",
            cx,
        )
    });
    bar_says(cx, window, "Transaction open · 2 statements").await;
    let second = act_read(cx, window, |window| label(window, tab(active_tab(window))));
    act(cx, window, |window, cx| {
        window.dispatch_action(qd_desktop::Quit.boxed_clone(), cx)
    });
    asks(cx, window, "quit-dialog").await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "quit-title"),
            "Quit with 2 open transactions?"
        );
        assert_eq!(
            label(window, "quit-explanation"),
            "Quitting rolls them back. To keep the changes, cancel and commit them in their tabs."
        );
        let rows: Vec<String> = (0usize..)
            .map_while(|ix| window.try_find(("quit-tab", ix)))
            .map(|found| found.label().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(
            rows[0].starts_with(&format!("{first} shop 1 statement · 0:")),
            "{rows:?}"
        );
        assert!(
            rows[1].starts_with(&format!("{second} stock 2 statements · 0:")),
            "{rows:?}"
        );
        assert_eq!(label(window, "rollback-quit"), "Rollback All and Quit");
        assert!(window.try_find("end-commit").is_none());
        keys(window, &["enter"], cx);
    });
    closed(cx, window, "quit-dialog").await;
    act(cx, window, |window, _| {
        assert!(label(window, "status-transaction").starts_with("Transaction open"))
    });
    assert_eq!(count(&url), 3);
    assert_eq!(count(&other), 3);

    act(cx, window, |window, cx| window.click("status-rollback", cx));
    bar_says(cx, window, "No open transaction").await;
    act(cx, window, |window, cx| {
        window.dispatch_action(qd_desktop::Quit.boxed_clone(), cx)
    });
    asks(cx, window, "quit-dialog").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "quit-title"), "Quit with 1 open transaction?");
        assert_eq!(
            label(window, "quit-explanation"),
            "Quitting rolls it back. To keep the changes, cancel and commit it in its tab."
        );
        window.within("quit-dialog").click("cancel", cx);
    });
    closed(cx, window, "quit-dialog").await;
}

/// The bar counts down the last minute, then the engine rolls back and Messages says whose limit it
/// was.
#[gpui_kit::test]
async fn an_idle_transaction_rolls_back(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, Some(desk(Some(Duration::from_secs(2))))).await;
    act(cx, window, |window, cx| {
        run(window, "insert into t values (4);", "cmd-enter", cx)
    });
    let open = bar_says(cx, window, "Transaction open · 1 statement · 0:0").await;
    assert!(open.contains(" · rolls back in 0:0"), "{open}");
    let notice = label_starting(cx, window, "messages-notice", "Rolled back").await;
    assert_eq!(
        notice,
        "Rolled back 1 statement after 2 sec with no statement running. Desk ends idle \
         transactions after 2 sec."
    );
    bar_says(cx, window, "No open transaction").await;
    act(cx, window, |window, cx| {
        show_messages(window, cx);
        assert_eq!(lines_saying(window, "Rolled back 1 statement."), 0)
    });
    assert_eq!(count(&url), 3);
}

/// Deleting the connection closes the session, and Messages says what that rolled back.
#[gpui_kit::test]
async fn deleting_the_connection_says_what_was_rolled_back(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, Some(desk(None))).await;
    act(cx, window, |window, cx| {
        run(window, "insert into t values (4);", "cmd-enter", cx)
    });
    bar_says(cx, window, "Transaction open · 1 statement").await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.click("menu-delete", cx);
    });
    act(cx, window, |window, cx| window.click("confirm-delete", cx));
    line(cx, window, "Rolled back 1 statement: shop was deleted.").await;
    act(cx, window, |window, _| {
        assert!(window.try_find("status-transaction").is_none())
    });
    assert_eq!(count(&url), 3);
}

/// A script that stops in a transaction claims nothing is committed.
#[gpui_kit::test]
async fn a_script_stopped_in_a_transaction_commits_nothing(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, Some(desk(None))).await;
    act(cx, window, |window, cx| {
        run(
            window,
            "insert into t values (4);\ninsert into nope values (1);\nselect 1;",
            "cmd-shift-enter",
            cx,
        )
    });
    let notice = label_starting(cx, window, "messages-notice", "Script stopped").await;
    assert_eq!(notice, "Script stopped at statement 2 of 3.");
    bar_says(cx, window, "Transaction open").await;
    assert_eq!(count(&url), 3);
}

/// A failed transaction offers only Rollback; a `COMMIT` typed on it rolls back, and Messages says
/// so.
#[gpui_kit::test]
async fn postgres_failed_transaction(cx: &mut TestAppContext) {
    let pg = postgres_url();
    build(
        &pg,
        "drop table if exists qd_desktop_tx;
         create table qd_desktop_tx(x int);",
    );
    let window = window_of(cx, &[("pg", &pg)], Some(desk(None))).await;
    act(cx, window, |window, cx| {
        run(
            window,
            "insert into qd_desktop_tx values (1);",
            "cmd-enter",
            cx,
        )
    });
    bar_says(cx, window, "Transaction open · 1 statement").await;
    // Commit, Rollback and the mode are off while a statement runs.
    act(cx, window, |window, cx| {
        run(window, "select pg_sleep(1);", "cmd-enter", cx)
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "status-commit"));
        window.click("status-commit", cx);
        window.click("status-rollback", cx);
        window.click("status-mode", cx);
    });
    act(cx, window, |window, _| assert!(!shows(window, "mode-menu")));
    bar_says(cx, window, "Transaction open · 2 statements").await;
    pause(cx).await;
    act(cx, window, |window, cx| {
        show_messages(window, cx);
        let lines = message_lines(window);
        assert!(
            !lines
                .iter()
                .any(|line| line.starts_with("Committed") || line.starts_with("Rolled back")),
            "{lines:?}"
        );
        run(window, "select 1/0;", "cmd-enter", cx)
    });
    bar_says(
        cx,
        window,
        "Transaction failed · statements are ignored until Rollback",
    )
    .await;
    act(cx, window, |window, cx| {
        assert!(shows(window, "status-rollback"));
        assert!(window.try_find("status-commit").is_none());
        run(window, "commit;", "cmd-enter", cx);
    });
    line(
        cx,
        window,
        "COMMIT rolled back the transaction: a statement in it had failed (3 statements).",
    )
    .await;
    bar_says(cx, window, "No open transaction").await;
    pause(cx).await;
    act(cx, window, |window, cx| {
        show_messages(window, cx);
        assert_eq!(
            lines_saying(
                window,
                "COMMIT rolled back the transaction: a statement in it had failed (3 statements)."
            ),
            1
        );
    });
    assert_eq!(rows(&pg, "select * from qd_desktop_tx"), 0);

    act(cx, window, |window, cx| {
        run(window, "select 1/0;", "cmd-enter", cx)
    });
    bar_says(cx, window, "Transaction failed").await;
    act(cx, window, |window, cx| window.click("status-rollback", cx));
    line(cx, window, "Rolled back 1 statement.").await;
    bar_says(cx, window, "No open transaction").await;
}

/// The connection drops with a transaction open: the next statement is not run, Messages says what
/// the server rolled back, and the run after opens a new session.
#[gpui_kit::test]
async fn postgres_lost_transaction(cx: &mut TestAppContext) {
    let pg = postgres_url();
    let window = window_of(cx, &[("pg", &pg)], Some(desk(None))).await;
    act(cx, window, |window, cx| {
        run(window, "select pg_backend_pid();", "cmd-enter", cx)
    });
    bar_says(cx, window, "Transaction open · 1 statement").await;
    let pid = act_read(cx, window, |window| label(window, cell(0, 1)));
    let pid: i32 = pid.parse().unwrap_or_else(|_| panic!("a pid: {pid:?}"));
    build(&pg, &format!("select pg_terminate_backend({pid});"));
    act(cx, window, |window, cx| {
        run(window, "commit;", "cmd-enter", cx)
    });
    let notice = label_starting(cx, window, "messages-notice", "The connection").await;
    assert_eq!(
        notice,
        "The connection was lost while a transaction was open. The server rolled back 1 \
         statement. Run again to reconnect."
    );
    bar_says(cx, window, "Transaction lost · the connection dropped").await;
    act(cx, window, |window, _| {
        let last = message_lines(window).pop().unwrap_or_default();
        assert!(last.ends_with("Not run"), "{last:?}");
        assert!(window.try_find("go-to-error").is_none());
    });

    act(cx, window, |window, cx| {
        run(window, "select 1;", "cmd-enter", cx)
    });
    line(cx, window, "Reconnected to pg.").await;
    bar_says(cx, window, "Transaction open · 1 statement").await;
}

/// The connection drops while the transaction waits. The idle rollback finds it gone, and the bar
/// and Messages say so before the next run.
#[gpui_kit::test]
async fn postgres_transaction_lost_while_idle(cx: &mut TestAppContext) {
    let pg = postgres_url();
    let window = window_of(cx, &[("pg", &pg)], Some(desk(Some(Duration::from_secs(2))))).await;
    act(cx, window, |window, cx| {
        run(window, "select pg_backend_pid();", "cmd-enter", cx)
    });
    bar_says(cx, window, "Transaction open · 1 statement").await;
    let pid = act_read(cx, window, |window| label(window, cell(0, 1)));
    let pid: i32 = pid.parse().unwrap_or_else(|_| panic!("a pid: {pid:?}"));
    build(&pg, &format!("select pg_terminate_backend({pid});"));
    let notice = label_starting(cx, window, "messages-notice", "The connection").await;
    assert_eq!(
        notice,
        "The connection was lost while a transaction was open. The server rolled back 1 \
         statement. Run again to reconnect."
    );
    bar_says(cx, window, "Transaction lost · the connection dropped").await;

    act(cx, window, |window, cx| {
        run(window, "select 1;", "cmd-enter", cx)
    });
    line(cx, window, "Reconnected to pg.").await;
    bar_says(cx, window, "Transaction open · 1 statement").await;
}

/// MySQL commits the open transaction before DDL; Messages says so in yellow.
#[gpui_kit::test]
async fn mysql_ddl_commits_the_open_transaction(cx: &mut TestAppContext) {
    let my = mysql_url();
    build(
        &my,
        "drop table if exists qd_desktop_tx;
         create table qd_desktop_tx(x int);",
    );
    let window = window_of(cx, &[("my", &my)], Some(desk(None))).await;
    act(cx, window, |window, cx| {
        run(
            window,
            "insert into qd_desktop_tx values (1);",
            "cmd-enter",
            cx,
        )
    });
    bar_says(cx, window, "Transaction open · 1 statement").await;
    assert_eq!(rows(&my, "select * from qd_desktop_tx"), 0);
    act(cx, window, |window, cx| {
        run(
            window,
            "alter table qd_desktop_tx add column y int;",
            "cmd-enter",
            cx,
        )
    });
    let notice = label_starting(cx, window, "messages-notice", "MySQL").await;
    assert_eq!(
        notice,
        "MySQL committed the open transaction (1 statement) before ALTER TABLE."
    );
    bar_says(cx, window, "No open transaction").await;
    cx.update_window(window, |_, window, cx| {
        let main = main_window(window, cx);
        let tab = main.read(cx).active_query().unwrap().read(cx);
        let notice = tab.results().notice.as_ref().unwrap();
        assert_eq!(
            notice.look,
            Some((qd_desktop::ui::Tone::Warn, qd_desktop::result::Icon::Warn))
        );
    })
    .unwrap();
    assert_eq!(rows(&my, "select * from qd_desktop_tx"), 1);
}

/// A tab with no session takes the mode picked in its menu when the session opens; a new tab
/// follows the environment again.
#[gpui_kit::test]
async fn a_mode_picked_before_connecting_applies_when_the_session_opens(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, Some(desk(None))).await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "status-session"), "Not connected");
        window.click("status-mode", cx);
    });
    act(cx, window, |window, cx| window.click("mode-auto", cx));
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "status-mode"), "Auto-commit");
        run(window, "insert into t values (4);", "cmd-enter", cx);
    });
    run_ended(cx, window).await;
    act(cx, window, |window, _| {
        assert!(window.try_find("status-transaction").is_none());
        assert_eq!(label(window, "status-mode"), "Auto-commit");
    });
    assert_eq!(count(&url), 4, "committed at once");

    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, _| {
        assert_eq!(label(window, "status-mode"), "Manual commit")
    });
}

/// A `COMMIT` the server refuses rolls the transaction back: Messages says both, and a tab
/// waiting to close stays open.
#[gpui_kit::test]
async fn postgres_refused_commit(cx: &mut TestAppContext) {
    let pg = postgres_url();
    build(
        &pg,
        "drop table if exists qd_desktop_tx_child;
         drop table if exists qd_desktop_tx_parent;
         create table qd_desktop_tx_parent(id int primary key);
         create table qd_desktop_tx_child(
           p int references qd_desktop_tx_parent deferrable initially deferred
         );",
    );
    let window = window_of(cx, &[("pg", &pg)], Some(desk(None))).await;
    act(cx, window, |window, cx| {
        run(
            window,
            "insert into qd_desktop_tx_child values (9);",
            "cmd-enter",
            cx,
        )
    });
    bar_says(cx, window, "Transaction open · 1 statement").await;
    act(cx, window, |window, cx| window.click("status-commit", cx));
    let notice = label_starting(cx, window, "messages-notice", "ERROR 23503").await;
    assert!(notice.contains("qd_desktop_tx_child"), "{notice}");
    line(cx, window, "Rolled back 1 statement.").await;
    bar_says(cx, window, "No open transaction").await;

    act(cx, window, |window, cx| {
        run(
            window,
            "insert into qd_desktop_tx_child values (9);",
            "cmd-enter",
            cx,
        )
    });
    bar_says(cx, window, "Transaction open · 1 statement").await;
    let before = act_read(cx, window, |window| tabs(window));
    act(cx, window, |window, cx| keys(window, &["cmd-w"], cx));
    asks(cx, window, "transaction-dialog").await;
    act(cx, window, |window, cx| window.click("end-commit", cx));
    label_starting(cx, window, "messages-notice", "ERROR 23503").await;
    bar_says(cx, window, "No open transaction").await;
    pause(cx).await;
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), before, "the tab stays");
        assert!(!shows(window, "close-dialog"));
    });
    assert_eq!(rows(&pg, "select * from qd_desktop_tx_child"), 0);
}
