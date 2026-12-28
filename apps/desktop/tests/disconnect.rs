//! The connection mark and Disconnect in the sidebar: the mark follows the sessions of the tabs and
//! the tree's connection, Disconnect closes them and asks first about work under way, and the next
//! Run or Save after it asks "Connect to …?". SQLite files in the temp directory.

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, AppContext as _, ElementId, TestAppContext, Window};
use qd_core::ConnectionConfig;
use qd_engine::{Engine, Secrets, Settings};
use qd_store::{AddOptions, Environment, EnvironmentColor, EnvironmentId, Prompt, Safety};

#[allow(dead_code)]
mod common;

use common::*;

const ROWS: &str = "create table t(x integer);
     insert into t values (1), (2), (3);";

const ORDERS: &str = "create table orders(id integer primary key, status text);
     insert into orders values (1, 'paid'), (2, 'pending');";

const SLOW: &str = "with recursive c(n) as (select 1 union all select n + 1 from c)\n\
                    select count(*) from c;";

fn sqlite_url(name: &str) -> String {
    format!("sqlite://{}", sqlite_file(name).display())
}

/// Manual commit, and no question before dangerous statements.
fn desk() -> Environment {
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

/// `t` with three rows in a SQLite file of its own, as connection `shop`.
async fn shop(
    cx: &mut TestAppContext,
    file: &str,
    environment: Option<Environment>,
) -> (AnyWindowHandle, String) {
    let url = sqlite_url(file);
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

fn mark(ix: usize) -> ElementId {
    ("connection-mark", ix).into()
}

fn bar(ix: usize) -> ElementId {
    ("connected-bar", ix).into()
}

/// Waits for the mark of connection `ix` to say `text`.
async fn mark_says(cx: &mut TestAppContext, window: AnyWindowHandle, ix: usize, text: &str) {
    let mut said = String::new();
    settle(cx, window, text, |window, _| {
        said = label(window, mark(ix));
        said == text
    })
    .await;
}

fn active_title(window: &Window) -> String {
    label(window, tab(active_tab(window)))
}

fn show_messages(window: &mut Window, cx: &mut App) {
    if window.try_find("messages-tab").is_some() && !shows(window, "messages") {
        window.click("messages-tab", cx);
        window.render_frame(cx);
    }
}

/// The lines of Messages of the active tab.
fn lines(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    let mut read = Vec::new();
    act(cx, window, |window, cx| {
        show_messages(window, cx);
        window.render_frame(cx);
        read = message_lines(window);
    });
    read
}

fn last_two(lines: &[String]) -> Vec<&str> {
    let from = lines.len().saturating_sub(2);
    lines[from..].iter().map(String::as_str).collect()
}

fn saying(lines: &[String], text: &str) -> usize {
    lines.iter().filter(|line| *line == text).count()
}

async fn asks(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| shows(window, id)).await;
}

async fn closed(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| !shows(window, id)).await;
}

fn no_question(window: &Window) {
    for id in [
        "transaction-dialog",
        "disconnect-dialog",
        "reconnect-dialog",
    ] {
        assert!(!shows(window, id), "{id} is open");
    }
}

fn disconnect_from_menu(cx: &mut TestAppContext, window: AnyWindowHandle, ix: usize) {
    act(cx, window, |window, cx| window.right_click(row(ix), cx));
    act(cx, window, |window, cx| {
        assert_ne!(window.find("menu-disconnect").disabled(), Some(true));
        window.click("menu-disconnect", cx);
    });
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

/// A run marks its connection, and only that one; Disconnect in the menu is off until then.
/// Disconnect clears the mark, and Messages and the status bar say so.
#[gpui_kit::test]
async fn a_run_marks_the_connection_until_disconnect(cx: &mut TestAppContext) {
    let shop_url = sqlite_url("mark-shop.sqlite");
    build(&shop_url, ROWS);
    let stock_url = sqlite_url("mark-stock.sqlite");
    build(&stock_url, ROWS);
    let window = window_of(cx, &[("shop", &shop_url), ("stock", &stock_url)], None).await;
    act(cx, window, |window, cx| {
        for ix in [0, 1] {
            assert_eq!(label(window, mark(ix)), "Not connected");
            assert!(window.try_find(bar(ix)).is_none());
        }
        window.right_click(row(0), cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(window.find("menu-disconnect").disabled(), Some(true));
        assert_eq!(label(window, "menu-disconnect"), "Disconnect");
        // An off item does nothing.
        window.click("menu-disconnect", cx);
    });
    act(cx, window, |window, cx| {
        keys(window, &["escape"], cx);
        no_question(window);
        assert!(window.try_find("menu-disconnect").is_none());
        window.click("editor-area", cx);
    });

    act(cx, window, |window, cx| {
        run(window, "select 1;", "cmd-enter", cx)
    });
    run_ended(cx, window).await;
    let title = act_read(cx, window, active_title);
    mark_says(cx, window, 0, &format!("Connected · {title}, schema tree")).await;
    act(cx, window, |window, _| {
        assert!(window.try_find(bar(0)).is_some());
        assert_eq!(label(window, mark(1)), "Not connected");
        assert!(window.try_find(bar(1)).is_none());
    });

    disconnect_from_menu(cx, window, 0);
    mark_says(cx, window, 0, "Not connected").await;
    act(cx, window, |window, _| {
        no_question(window);
        assert!(window.try_find(bar(0)).is_none());
        assert_eq!(label(window, "status-session"), "Not connected");
    });
    let read = lines(cx, window);
    assert_eq!(
        read.last().map(String::as_str),
        Some("Disconnected from shop."),
        "{read:?}"
    );
    assert_eq!(saying(&read, "Rolled back 1 statement."), 0, "{read:?}");
}

/// The green plug disconnects every tab on its connection at once, and leaves the others connected.
/// Past three tabs, the mark counts them.
#[gpui_kit::test]
async fn the_plug_disconnects_every_tab_of_the_connection(cx: &mut TestAppContext) {
    let shop_url = sqlite_url("plug-shop.sqlite");
    build(&shop_url, ROWS);
    let stock_url = sqlite_url("plug-stock.sqlite");
    build(&stock_url, ROWS);
    let window = window_of(cx, &[("shop", &shop_url), ("stock", &stock_url)], None).await;
    let mut titles = Vec::new();
    for _ in 0..4 {
        act(cx, window, |window, cx| {
            run(window, "select 1;", "cmd-enter", cx)
        });
        run_ended(cx, window).await;
        titles.push(act_read(cx, window, active_title));
        act(cx, window, |window, cx| window.double_click(row(0), cx));
    }
    // The last new tab never ran: it is not in the mark.
    mark_says(
        cx,
        window,
        0,
        &format!("Connected · {}, {} and 2 more tabs", titles[0], titles[1]),
    )
    .await;
    act(cx, window, |window, cx| window.double_click(row(1), cx));
    act(cx, window, |window, cx| {
        run(window, "select 1;", "cmd-enter", cx)
    });
    run_ended(cx, window).await;
    let stock_tab = act_read(cx, window, active_title);
    mark_says(
        cx,
        window,
        1,
        &format!("Connected · {stock_tab}, schema tree"),
    )
    .await;

    act(cx, window, |window, cx| window.click(mark(0), cx));
    mark_says(cx, window, 0, "Not connected").await;
    act(cx, window, |window, _| no_question(window));
    mark_says(
        cx,
        window,
        1,
        &format!("Connected · {stock_tab}, schema tree"),
    )
    .await;
    assert_eq!(
        saying(&lines(cx, window), "Disconnected from shop."),
        0,
        "the stock tab"
    );
    for title in &titles {
        act(cx, window, |window, cx| show_tab(window, title, cx));
        let read = lines(cx, window);
        assert_eq!(
            saying(&read, "Disconnected from shop."),
            1,
            "{title}: {read:?}"
        );
    }
}

/// After a Disconnect by hand, Run and Run Script ask first; Cancel runs nothing, Enter connects
/// and runs, and later runs on the connection do not ask. The tree connecting again marks the
/// connection but does not take the question away.
#[gpui_kit::test]
async fn run_after_disconnect_asks_to_connect(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, "reconnect.sqlite", None).await;
    act(cx, window, |window, cx| {
        run(window, "select 1;", "cmd-enter", cx)
    });
    run_ended(cx, window).await;
    let title = act_read(cx, window, active_title);
    mark_says(cx, window, 0, &format!("Connected · {title}, schema tree")).await;
    act(cx, window, |window, cx| window.click(mark(0), cx));
    mark_says(cx, window, 0, "Not connected").await;

    act(cx, window, |window, cx| {
        window.click(("tree-toggle", 0usize), cx)
    });
    mark_says(cx, window, 0, "Connected · schema tree").await;

    act(cx, window, |window, cx| {
        window.click("editor-area", cx);
        keys(window, &["cmd-enter"], cx);
    });
    asks(cx, window, "reconnect-dialog").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "reconnect-title"), "Connect to shop?");
        assert_eq!(
            label(window, "reconnect-explanation"),
            "You disconnected from shop. Run connects again, then runs the statement."
        );
        assert_eq!(label(window, "reconnect"), "Connect and Run");
        keys(window, &["escape"], cx);
    });
    closed(cx, window, "reconnect-dialog").await;
    pause(cx).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "status-session"), "Not connected")
    });
    assert_eq!(saying(&lines(cx, window), "Connected to shop."), 1);

    act(cx, window, |window, cx| {
        window.click("editor-area", cx);
        keys(window, &["cmd-shift-enter"], cx);
    });
    asks(cx, window, "reconnect-dialog").await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "reconnect-explanation"),
            "You disconnected from shop. Run Script connects again, then runs the script."
        );
        assert_eq!(label(window, "reconnect"), "Connect and Run Script");
        window.within("reconnect-dialog").click("cancel", cx);
    });
    closed(cx, window, "reconnect-dialog").await;

    act(cx, window, |window, cx| {
        window.click("editor-area", cx);
        run(window, "insert into t values (4);", "cmd-enter", cx);
    });
    asks(cx, window, "reconnect-dialog").await;
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    closed(cx, window, "reconnect-dialog").await;
    run_ended(cx, window).await;
    assert_eq!(saying(&lines(cx, window), "Connected to shop."), 2);
    assert_eq!(count(&url), 4);

    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        run(window, "select 1;", "cmd-enter", cx);
        no_question(window);
    });
    run_ended(cx, window).await;
    act(cx, window, |window, _| no_question(window));
    assert_eq!(saying(&lines(cx, window), "Connected to shop."), 1);
}

/// One tab with a transaction and nothing running asks like closing that tab; Enter is Cancel.
/// Rollback and Commit end it, then the connection closes.
#[gpui_kit::test]
async fn disconnect_asks_about_an_open_transaction(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, "disconnect-transaction.sqlite", Some(desk())).await;
    act(cx, window, |window, cx| {
        run(window, "insert into t values (4);", "cmd-enter", cx)
    });
    run_ended(cx, window).await;
    label_starting(
        cx,
        window,
        "status-transaction",
        "Transaction open · 1 statement",
    )
    .await;
    let title = act_read(cx, window, active_title);
    disconnect_from_menu(cx, window, 0);
    asks(cx, window, "transaction-dialog").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "transaction-title"), "Disconnect from shop?");
        assert_eq!(
            label(window, "transaction-explanation"),
            format!(
                "{title} has an open transaction on shop: 1 statement, not committed. \
                 Disconnecting rolls it back."
            )
        );
        assert_eq!(label(window, "end-rollback"), "Rollback and Disconnect");
        assert_eq!(label(window, "end-commit"), "Commit and Disconnect");
        keys(window, &["enter"], cx);
    });
    closed(cx, window, "transaction-dialog").await;
    act(cx, window, |window, _| {
        assert!(label(window, mark(0)).starts_with("Connected · "));
        assert!(label(window, "status-transaction").starts_with("Transaction open"));
    });

    act(cx, window, |window, cx| window.click(mark(0), cx));
    asks(cx, window, "transaction-dialog").await;
    act(cx, window, |window, cx| window.click("end-rollback", cx));
    mark_says(cx, window, 0, "Not connected").await;
    let read = lines(cx, window);
    assert_eq!(
        last_two(&read),
        ["Rolled back 1 statement.", "Disconnected from shop."]
    );
    assert_eq!(count(&url), 3);

    act(cx, window, |window, cx| {
        window.click("editor-area", cx);
        run(window, "insert into t values (5);", "cmd-enter", cx);
    });
    asks(cx, window, "reconnect-dialog").await;
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    run_ended(cx, window).await;
    label_starting(
        cx,
        window,
        "status-transaction",
        "Transaction open · 1 statement",
    )
    .await;
    act(cx, window, |window, cx| window.click(mark(0), cx));
    asks(cx, window, "transaction-dialog").await;
    act(cx, window, |window, cx| window.click("end-commit", cx));
    mark_says(cx, window, 0, "Not connected").await;
    let read = lines(cx, window);
    assert_eq!(
        last_two(&read),
        ["Committed 1 statement.", "Disconnected from shop."]
    );
    assert_eq!(count(&url), 4);
}

/// Transactions in two tabs list both, with no Commit All; Enter is Cancel. Disconnect rolls both
/// back.
#[gpui_kit::test]
async fn disconnect_lists_the_tabs_with_transactions(cx: &mut TestAppContext) {
    let (window, url) = shop(cx, "disconnect-two.sqlite", Some(desk())).await;
    let mut titles = Vec::new();
    for (ix, value) in [4, 5].into_iter().enumerate() {
        if ix > 0 {
            act(cx, window, |window, cx| window.double_click(row(0), cx));
        }
        act(cx, window, |window, cx| {
            run(
                window,
                &format!("insert into t values ({value});"),
                "cmd-enter",
                cx,
            )
        });
        run_ended(cx, window).await;
        label_starting(cx, window, "status-transaction", "Transaction open").await;
        titles.push(act_read(cx, window, active_title));
    }
    act(cx, window, |window, cx| window.click(mark(0), cx));
    asks(cx, window, "disconnect-dialog").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "disconnect-title"), "Disconnect from shop?");
        assert_eq!(
            label(window, "disconnect-explanation"),
            "Disconnecting rolls back open transactions and cancels running statements."
        );
        for (ix, title) in titles.iter().enumerate() {
            let row = label(window, ("disconnect-tab", ix));
            assert!(
                row.starts_with(&format!("{title} Transaction open 1 statement · 0:")),
                "{row}"
            );
        }
        assert!(window.try_find(("disconnect-tab", 2usize)).is_none());
        assert!(window.try_find("end-commit").is_none());
        assert_eq!(label(window, "disconnect-now"), "Disconnect");
        keys(window, &["enter"], cx);
    });
    closed(cx, window, "disconnect-dialog").await;
    act(cx, window, |window, _| {
        assert!(label(window, mark(0)).starts_with("Connected · "))
    });

    act(cx, window, |window, cx| window.click(mark(0), cx));
    asks(cx, window, "disconnect-dialog").await;
    act(cx, window, |window, cx| window.click("disconnect-now", cx));
    mark_says(cx, window, 0, "Not connected").await;
    for title in &titles {
        act(cx, window, |window, cx| show_tab(window, title, cx));
        let read = lines(cx, window);
        assert_eq!(
            last_two(&read),
            ["Rolled back 1 statement.", "Disconnected from shop."],
            "{title}"
        );
    }
    assert_eq!(count(&url), 3);
}

/// A statement running asks with the list; Disconnect cancels it, and the session closes once the
/// run ends.
#[gpui_kit::test]
async fn disconnect_cancels_a_running_statement(cx: &mut TestAppContext) {
    let (window, _) = shop(cx, "disconnect-running.sqlite", None).await;
    act(cx, window, |window, cx| {
        run(window, "select 1;", "cmd-enter", cx)
    });
    run_ended(cx, window).await;
    let title = act_read(cx, window, active_title);
    act(cx, window, |window, cx| run(window, SLOW, "cmd-enter", cx));
    label_starting(cx, window, "result-note", "Waiting for the first rows.").await;
    act(cx, window, |window, cx| window.click(mark(0), cx));
    asks(cx, window, "disconnect-dialog").await;
    act(cx, window, |window, cx| {
        let row = label(window, ("disconnect-tab", 0usize));
        assert!(
            row.starts_with(&format!(
                "{title} Running with recursive c(n) as (select 1 union all"
            )),
            "{row}"
        );
        assert!(row.contains(" · 0:"), "{row}");
        window.click("disconnect-now", cx);
    });
    run_ended(cx, window).await;
    mark_says(cx, window, 0, "Not connected").await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "status-session"), "Not connected");
        let text = label(window, "result-message");
        assert!(text.starts_with("Cancelled after "), "{text}");
    });
    assert_eq!(saying(&lines(cx, window), "Disconnected from shop."), 1);
}

/// Edits stay after a Disconnect; Save asks "Connect to …?", connects, then shows the statements,
/// which save.
#[gpui_kit::test]
async fn save_after_disconnect_connects_first(cx: &mut TestAppContext) {
    let url = sqlite_url("disconnect-save.sqlite");
    build(&url, ORDERS);
    let window = window_of(cx, &[("shop", &url)], None).await;
    act(cx, window, |window, cx| {
        run(window, "select * from orders order by id", "cmd-enter", cx)
    });
    run_ended(cx, window).await;
    label_starting(cx, window, "edit-state", "main.orders · editable").await;
    act(cx, window, |window, cx| window.double_click(cell(1, 2), cx));
    act(cx, window, |window, cx| type_text(window, "shipped", cx));
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    act(cx, window, |window, _| {
        assert_eq!(label(window, cell(1, 2)), "shipped")
    });

    act(cx, window, |window, cx| window.click(mark(0), cx));
    mark_says(cx, window, 0, "Not connected").await;
    act(cx, window, |window, cx| {
        no_question(window);
        let ix = (0..16usize)
            .rev()
            .find(|&ix| window.try_find(("result-tab", ix)).is_some())
            .expect("a result tab");
        window.click(("result-tab", ix), cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(label(window, cell(1, 2)), "shipped", "the edit stays");
        window.click("review-edits", cx);
    });
    asks(cx, window, "reconnect-dialog").await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "reconnect-explanation"),
            "You disconnected from shop. Save connects again, then shows the statements that \
             save your edits."
        );
        assert_eq!(label(window, "reconnect"), "Connect and Save");
        keys(window, &["enter"], cx);
    });
    asks(cx, window, "save-dialog").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "run-save"), "Run 1 Statement");
        window.click("run-save", cx);
    });
    label_starting(cx, window, "edit-notice", "Saved ").await;
    run_ended(cx, window).await;
    assert_eq!(
        rows(
            &url,
            "select * from orders where id = 2 and status = 'shipped'"
        ),
        1
    );
    let title = act_read(cx, window, active_title);
    mark_says(cx, window, 0, &format!("Connected · {title}, schema tree")).await;
}

fn act_read<T>(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    f: impl FnOnce(&Window) -> T,
) -> T {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        f(window)
    })
    .unwrap()
}

/// Closing a tab takes it out of the mark; the tree's connection keeps the mark until Disconnect.
#[gpui_kit::test]
async fn closing_a_tab_takes_it_out_of_the_mark(cx: &mut TestAppContext) {
    let (window, _) = shop(cx, "close-tab.sqlite", None).await;
    act(cx, window, |window, cx| {
        run(window, "select 1;", "cmd-enter", cx)
    });
    run_ended(cx, window).await;
    let title = act_read(cx, window, active_title);
    mark_says(cx, window, 0, &format!("Connected · {title}, schema tree")).await;
    act(cx, window, |window, cx| keys(window, &["cmd-w"], cx));
    asks(cx, window, "close-dialog").await;
    act(cx, window, |window, cx| window.click("discard", cx));
    mark_says(cx, window, 0, "Connected · schema tree").await;
    act(cx, window, |window, _| {
        assert!(!tabs(window).contains(&title), "{:?}", tabs(window))
    });
    act(cx, window, |window, cx| window.click(mark(0), cx));
    mark_says(cx, window, 0, "Not connected").await;
}

/// Of this file alone: other test programs connect to `qd_test` at the same time.
const OWN: &str = "qd_app_disconnect";

/// Connections of querydo to `OWN`, counted from another database.
fn app_backends(url: &str) -> usize {
    rows(
        url,
        &format!(
            "select pid from pg_stat_activity
              where application_name = 'querydo' and datname = '{OWN}'"
        ),
    )
}

async fn backends_become(cx: &mut TestAppContext, url: &str, count: usize) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let now = app_backends(url);
        if now == count {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{now} connections of the app, waiting for {count}"
        );
        pause(cx).await;
    }
}

/// Disconnect on a server: a run opens the tab's session and the metadata connection; after
/// Disconnect, `pg_stat_activity` has neither. Needs the PostgreSQL of `docker/compose.yml`.
#[gpui_kit::test]
async fn postgres_disconnect_closes_the_server_connections(cx: &mut TestAppContext) {
    let url = postgres_url();
    let drop_own = format!("drop database if exists {OWN} with (force)");
    rows(&url, &drop_own);
    rows(&url, &format!("create database {OWN}"));
    let (server, _) = url.rsplit_once('/').unwrap();
    let window = window_of(cx, &[("pg", &format!("{server}/{OWN}"))], None).await;
    act(cx, window, |window, cx| {
        run(window, "select 1;", "cmd-enter", cx)
    });
    run_ended(cx, window).await;
    let title = act_read(cx, window, active_title);
    mark_says(cx, window, 0, &format!("Connected · {title}, schema tree")).await;
    backends_become(cx, &url, 2).await;
    act(cx, window, |window, cx| window.click(mark(0), cx));
    mark_says(cx, window, 0, "Not connected").await;
    backends_become(cx, &url, 0).await;
    rows(&url, &drop_own);
}

/// The mark's tooltip says who uses the connection. A click that opens the question before
/// Disconnect leaves no tooltip over it, though the pointer stays on the plug.
#[gpui_kit::test]
async fn the_tooltip_does_not_cover_the_question(cx: &mut TestAppContext) {
    let (window, _) = shop(cx, "tooltip.sqlite", Some(desk())).await;
    act(cx, window, |window, cx| {
        run(window, "insert into t values (4);", "cmd-enter", cx)
    });
    run_ended(cx, window).await;
    let title = act_read(cx, window, active_title);
    mark_says(cx, window, 0, &format!("Connected · {title}, schema tree")).await;
    act(cx, window, |window, cx| window.hover(mark(0), cx));
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "mark-tip"),
            format!("Connected · {title}, schema tree")
        );
    });
    act(cx, window, |window, cx| window.hover(row(0), cx));
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    act(cx, window, |window, _| {
        assert!(window.try_find("mark-tip").is_none())
    });

    act(cx, window, |window, cx| window.click(mark(0), cx));
    asks(cx, window, "transaction-dialog").await;
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    act(cx, window, |window, _| {
        assert!(window.try_find("mark-tip").is_none(), "over the question")
    });
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    closed(cx, window, "transaction-dialog").await;
    act(cx, window, |window, cx| window.hover(row(0), cx));
    act(cx, window, |window, cx| window.hover(mark(0), cx));
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    act(cx, window, |window, _| {
        assert!(
            window.try_find("mark-tip").is_some(),
            "back once the pointer left"
        )
    });
}

async fn test_fails(cx: &mut TestAppContext, window: AnyWindowHandle) {
    act(cx, window, |window, cx| window.right_click(row(0), cx));
    act(cx, window, |window, cx| window.click("menu-test", cx));
    settle(cx, window, "the failed test", |window, _| {
        shows(window, "status-message")
            && label(window, "status-message").starts_with("shop: Could not connect: ")
    })
    .await;
}

/// The text of a failed Test Connection leaves the status bar once the connection opens or is
/// edited, and stays while it says something true.
#[gpui_kit::test]
async fn a_failed_test_is_forgotten_when_the_connection_works(cx: &mut TestAppContext) {
    let path = sqlite_file("failed-test.sqlite");
    let away = path.with_extension("away");
    let url = format!("sqlite://{}", path.display());
    std::fs::rename(&path, &away).unwrap();
    let window = window_of(cx, &[("shop", &url)], None).await;
    test_fails(cx, window).await;

    std::fs::rename(&away, &path).unwrap();
    act(cx, window, |window, cx| {
        assert!(shows(window, "status-message"), "nothing opened it yet");
        window.click("editor-area", cx);
        run(window, "select 1;", "cmd-enter", cx)
    });
    run_ended(cx, window).await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "status-message"), "the connection is open");
    });

    std::fs::rename(&path, &away).unwrap();
    test_fails(cx, window).await;
    act(cx, window, |window, cx| {
        window.click("editor-area", cx);
        run(window, "select 2;", "cmd-enter", cx)
    });
    run_ended(cx, window).await;
    act(cx, window, |window, _| {
        assert!(
            shows(window, "status-message"),
            "the open session does not take back what the test found"
        );
    });

    std::fs::rename(&away, &path).unwrap();
    act(cx, window, |window, cx| window.right_click(row(0), cx));
    act(cx, window, |window, cx| window.click("menu-edit", cx));
    act(cx, window, |window, cx| {
        fill(window, "field-name", "store", cx);
        window.click("save", cx);
    });
    settle(cx, window, "the message to go", |window, _| {
        !shows(window, "status-message")
    })
    .await;
}
