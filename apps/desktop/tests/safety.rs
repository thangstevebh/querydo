//! The safety checks in the window: a statement the read-only flag blocks, the server's refusal,
//! and the question before dangerous statements. SQLite files in the temp directory; the tests
//! named `postgres_` need the PostgreSQL of `docker/compose.yml`.

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, AppContext as _, TestAppContext, Window};
use qd_core::ConnectionConfig;
use qd_store::{AddOptions, Environment, EnvironmentColor, EnvironmentId, Prompt, Safety, Update};

#[allow(dead_code)]
mod common;

use common::*;

const ROWS: &str = "create table t(x integer);
     insert into t values (1), (2), (3);";

fn sqlite_url(name: &str) -> String {
    format!("sqlite://{}", sqlite_file(name).display())
}

/// A window with one connection, `name`, on a SQLite file holding `t` with three rows, and a tab
/// of it.
async fn shop(
    cx: &mut TestAppContext,
    name: &str,
    environment: Option<Environment>,
    read_only: bool,
) -> AnyWindowHandle {
    let url = sqlite_url(&format!("{name}.sqlite"));
    build(&url, ROWS);
    let saved = store(&[]);
    let environment = environment.map(|environment| {
        saved.store.add_environment(&environment).unwrap();
        environment.id
    });
    let (config, _) = ConnectionConfig::from_url(&url).unwrap();
    saved
        .store
        .add(
            name,
            &config,
            AddOptions {
                environment,
                read_only,
                ..AddOptions::default()
            },
            None,
            Prompt::Never,
        )
        .unwrap();
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    window
}

/// Replaces the editor's text and runs it with `keystroke`.
fn run(window: &mut Window, text: &str, keystroke: &str, cx: &mut App) {
    keys(window, &["cmd-a"], cx);
    type_text(window, text, cx);
    keys(window, &[keystroke], cx);
}

async fn asks(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the question", |window, _| {
        shows(window, "confirm-dialog")
    })
    .await;
}

async fn answered(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the question to close", |window, _| {
        !shows(window, "confirm-dialog")
    })
    .await;
}

/// Waits for the line of a run that was cancelled at the question.
async fn cancelled(cx: &mut TestAppContext, window: AnyWindowHandle, count: usize) {
    settle(cx, window, "the cancelled line", |window, _| {
        message_lines(window)
            .iter()
            .filter(|line| *line == CANCELLED)
            .count()
            == count
    })
    .await;
}

fn dangers(window: &Window) -> Vec<String> {
    (0usize..)
        .map_while(|ix| window.try_find(("danger", ix)))
        .map(|found| found.label().unwrap_or_default().to_owned())
        .collect()
}

fn last_line(window: &Window) -> String {
    message_lines(window).pop().unwrap_or_default()
}

/// The byte offset of the cursor in the active editor.
fn cursor(cx: &mut TestAppContext, window: AnyWindowHandle) -> usize {
    cx.update_window(window, |_, window, cx| {
        let main = main_window(window, cx);
        let editor = main
            .read(cx)
            .active_editor(cx)
            .expect("the tab has an editor")
            .read(cx);
        let range = editor.selected_range();
        assert_eq!(range.start, range.end, "a selection");
        range.start
    })
    .unwrap()
}

fn quiet() -> Environment {
    Environment {
        id: EnvironmentId::new(),
        name: "Quiet".into(),
        label: "Quiet".into(),
        color: EnvironmentColor::Teal,
        read_only: false,
        safety: Safety {
            confirm: false,
            ..Safety::NO_ENVIRONMENT
        },
    }
}

const CANCELLED: &str = "Cancelled before running: no statement ran.";

/// Cancel and Enter send nothing and keep what the tab showed; Run Anyway runs it.
#[gpui_kit::test]
async fn a_dangerous_statement_asks_before_it_runs(cx: &mut TestAppContext) {
    let window = shop(cx, "shop", None, false).await;
    act(cx, window, |window, cx| {
        run(window, "select * from t;", "cmd-enter", cx)
    });
    label_starting(cx, window, "result-rows", "3 rows").await;
    act(cx, window, |window, cx| {
        run(window, "select 1;\n\ndelete from t;", "cmd-enter", cx)
    });
    asks(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "confirm-title"), "Run DELETE without WHERE?");
        assert_eq!(
            label(window, "confirm-explanation"),
            "This deletes every row in t on shop."
        );
        assert_eq!(label(window, "confirm-statement"), "delete from t;");
        assert!(window.try_find("go-to-line").is_none());
        assert!(dangers(window).is_empty());
        opens_on(window, "confirm-dialog", "cancel", &["run-anyway"]);
        assert!(
            has_title_icon(window, "confirm-dialog"),
            "the red shield stays"
        );
        window.within("confirm-dialog").click("cancel", cx);
    });
    answered(cx, window).await;
    cancelled(cx, window, 1).await;
    act(cx, window, |window, cx| {
        assert_eq!(result_tabs(window), ["Result"]);
        assert_eq!(last_line(window), CANCELLED);
        assert!(window.try_find("messages-notice").is_none());
        run(window, "select * from t;", "cmd-enter", cx);
    });
    label_starting(cx, window, "result-rows", "3 rows").await;

    act(cx, window, |window, cx| {
        run(window, "delete from t;", "cmd-enter", cx)
    });
    asks(cx, window).await;
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    answered(cx, window).await;
    cancelled(cx, window, 2).await;
    act(cx, window, |window, cx| keys(window, &["cmd-enter"], cx));
    asks(cx, window).await;
    act(cx, window, |window, cx| window.click("run-anyway", cx));
    answered(cx, window).await;
    label_starting(
        cx,
        window,
        "result-message",
        "DELETE 3 · 3 rows affected in ",
    )
    .await;
}

/// One question for the script, with each dangerous statement on its line of the editor.
#[gpui_kit::test]
async fn a_script_names_its_dangerous_statements_by_line(cx: &mut TestAppContext) {
    let window = shop(cx, "shop", None, false).await;
    act(cx, window, |window, cx| {
        run(
            window,
            "select 1;\nupdate t set x = 0;\n\ndrop table t;",
            "cmd-shift-enter",
            cx,
        )
    });
    asks(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "confirm-title"),
            "Run a script with 2 dangerous statements?"
        );
        assert_eq!(
            label(window, "confirm-explanation"),
            "The script has 3 statements and runs on shop. Nothing has run yet. Run Anyway runs \
             all 3 without asking again."
        );
        assert_eq!(
            dangers(window),
            [
                "Line 2 UPDATE without WHERE update t set x = 0;",
                "Line 4 DROP TABLE drop table t;"
            ]
        );
        assert_eq!(label(window, "go-to-line"), "Go to Line 2");
        assert!(window.try_find("confirm-statement").is_none());
        window.click("go-to-line", cx);
    });
    answered(cx, window).await;
    cancelled(cx, window, 1).await;
    assert_eq!(cursor(cx, window), "select 1;\n".len());
    act(cx, window, |window, cx| {
        assert!(result_tabs(window).is_empty(), "nothing ran");
        keys(
            window,
            &["shift-down", "shift-down", "shift-down", "cmd-shift-enter"],
            cx,
        );
    });
    asks(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(
            selected_text_of(window, cx),
            "update t set x = 0;\n\ndrop table t;"
        );
        assert_eq!(
            label(window, "confirm-explanation"),
            "The script has 2 statements and runs on shop. Nothing has run yet. Run Anyway runs \
             all 2 without asking again."
        );
        assert_eq!(
            dangers(window),
            [
                "Line 2 UPDATE without WHERE update t set x = 0;",
                "Line 4 DROP TABLE drop table t;"
            ],
            "the lines of the editor, not of the selection"
        );
        window.click("run-anyway", cx);
    });
    answered(cx, window).await;
    summary_starting(cx, window, "2 of 2 statements ran").await;
    act(cx, window, |window, cx| {
        run(window, "select * from t;", "cmd-enter", cx)
    });
    let text = label_starting(cx, window, "messages-notice", "ERROR").await;
    assert_eq!(text, "ERROR 1: no such table: t.");
}

fn selected_text_of(window: &mut Window, cx: &mut App) -> String {
    let main = main_window(window, cx);
    let editor = main
        .read(cx)
        .active_editor(cx)
        .expect("the tab has an editor")
        .read(cx);
    editor.value()[editor.selected_range()].to_owned()
}

/// The environment's Confirm is what the session runs with.
#[gpui_kit::test]
async fn an_environment_without_confirm_runs_at_once(cx: &mut TestAppContext) {
    let window = shop(cx, "quiet", Some(quiet()), false).await;
    act(cx, window, |window, cx| {
        run(window, "delete from t;", "cmd-enter", cx)
    });
    label_starting(
        cx,
        window,
        "result-message",
        "DELETE 3 · 3 rows affected in ",
    )
    .await;
}

/// Nothing goes to the server; the line, the reason and Edit Connection… say why.
#[gpui_kit::test]
async fn a_read_only_connection_sends_no_write(cx: &mut TestAppContext) {
    let window = shop(cx, "orders", None, true).await;
    act(cx, window, |window, cx| {
        run(window, "select * from t;", "cmd-enter", cx)
    });
    label_starting(cx, window, "result-rows", "3 rows").await;
    act(cx, window, |window, cx| {
        run(
            window,
            "select 1;\n\ninsert into t values (4);",
            "cmd-enter",
            cx,
        )
    });
    let text = label_starting(cx, window, "messages-notice", "Read-only").await;
    assert_eq!(
        text,
        "Read-only connection: querydo runs only statements that read. Line 3 is an INSERT, so \
         nothing was sent to the server."
    );
    act(cx, window, |window, cx| {
        assert_eq!(result_tabs(window), ["Result"], "the earlier rows stay");
        assert_eq!(last_line(window), "insert into t values (4) Not run");
        assert!(window.try_find("result-footer").is_none());
        assert!(window.try_find("go-to-error").is_none());
        assert!(window.try_find("continue").is_none());
        window.click("edit-connection", cx);
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "connection-dialog"));
        assert_eq!(window.find("field-read-only").checked(), Some(true));
        window.within("connection-dialog").click("cancel", cx);
    });
    dialog_closed(cx, window).await;

    // A dangerous statement is blocked before anyone is asked about it.
    act(cx, window, |window, cx| {
        run(window, "delete from t;", "cmd-enter", cx)
    });
    let text = label_starting(
        cx,
        window,
        "messages-notice",
        "Read-only connection: querydo runs only statements that read. Line 1 is a DELETE,",
    )
    .await;
    assert!(
        text.ends_with("so nothing was sent to the server."),
        "{text}"
    );
    act(cx, window, |window, cx| {
        assert!(!shows(window, "confirm-dialog"));
        run(window, "select count(*) from t;", "cmd-enter", cx);
    });
    label_starting(cx, window, "result-rows", "1 row").await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, cell(0, 1)), "3");
    });
}

/// A script with a statement that does not read runs none of its statements.
#[gpui_kit::test]
async fn a_read_only_script_runs_no_statement(cx: &mut TestAppContext) {
    let window = shop(cx, "orders", None, true).await;
    act(cx, window, |window, cx| {
        run(window, "select * from t;", "cmd-enter", cx)
    });
    label_starting(cx, window, "result-rows", "3 rows").await;
    act(cx, window, |window, cx| {
        run(
            window,
            "select 1;\ndelete from t where x = 1;\nselect 2;",
            "cmd-shift-enter",
            cx,
        )
    });
    let text = label_starting(cx, window, "messages-notice", "Read-only").await;
    assert_eq!(
        text,
        "Read-only connection: querydo runs only statements that read. Line 2 is a DELETE, so \
         no statement of the script ran."
    );
    act(cx, window, |window, _| {
        assert_eq!(summary(window), "0 of 3 statements ran");
        assert_eq!(result_tabs(window), ["Result"]);
        assert!(window.try_find("edit-connection").is_none());
        assert!(window.try_find("continue").is_none());
        assert!(
            !message_lines(window)
                .iter()
                .any(|line| line.starts_with("select 2")),
            "{:?}",
            message_lines(window)
        );
    });
}

/// A tab's first run opens the session, then checks: the Result tab it made while connecting
/// goes.
#[gpui_kit::test]
async fn the_first_run_checks_once_the_session_is_open(cx: &mut TestAppContext) {
    let window = shop(cx, "orders", None, true).await;
    act(cx, window, |window, cx| {
        run(window, "insert into t values (4);", "cmd-enter", cx)
    });
    label_starting(cx, window, "messages-notice", "Read-only").await;
    act(cx, window, |window, _| {
        assert!(result_tabs(window).is_empty(), "{:?}", result_tabs(window));
        assert_eq!(
            message_lines(window),
            [
                "Connected to orders. The session is read-only.",
                "insert into t values (4) Not run"
            ]
        );
        assert_eq!(label(window, "status-session"), "Connected");
        assert!(shows(window, "edit-connection"));
    });
}

#[gpui_kit::test]
async fn the_first_run_asks_once_the_session_is_open(cx: &mut TestAppContext) {
    let window = shop(cx, "shop", None, false).await;
    act(cx, window, |window, cx| {
        run(window, "delete from t;", "cmd-enter", cx)
    });
    asks(cx, window).await;
    act(cx, window, |window, cx| {
        window.within("confirm-dialog").click("cancel", cx)
    });
    answered(cx, window).await;
    cancelled(cx, window, 1).await;
    act(cx, window, |window, cx| {
        assert!(result_tabs(window).is_empty(), "{:?}", result_tabs(window));
        assert_eq!(message_lines(window), ["Connected to shop.", CANCELLED]);
        assert!(window.try_find("messages-notice").is_none());
        window.double_click(row(0), cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "status-session"), "Not connected");
        run(window, "delete from t;", "cmd-enter", cx);
    });
    asks(cx, window).await;
    act(cx, window, |window, cx| window.click("run-anyway", cx));
    answered(cx, window).await;
    label_starting(
        cx,
        window,
        "result-message",
        "DELETE 3 · 3 rows affected in ",
    )
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(result_tabs(window), ["Result"]);
        window.click("messages-tab", cx);
        window.render_frame(cx);
        assert_eq!(message_lines(window)[0], "Connected to shop.");
    });
}

/// Two tabs that connect at once ask in turn: the second question waits for the first answer,
/// and each shows over the tab that asks.
#[gpui_kit::test]
async fn questions_of_two_tabs_wait_their_turn(cx: &mut TestAppContext) {
    let window = shop(cx, "shop", None, false).await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    let mut second = 0;
    act(cx, window, |window, cx| {
        second = active_tab(window);
        run(window, "update t set x = 0;", "cmd-enter", cx);
        window.click(tab(second - 1), cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(active_tab(window), second - 1);
        run(window, "delete from t;", "cmd-enter", cx);
    });
    let mut titles = Vec::new();
    for _ in 0..2 {
        asks(cx, window).await;
        act(cx, window, |window, cx| {
            let title = label(window, "confirm-title");
            let asker = if title.starts_with("Run UPDATE") {
                second
            } else {
                second - 1
            };
            assert_eq!(active_tab(window), asker, "{title}");
            titles.push(title);
            window.within("confirm-dialog").click("cancel", cx);
        });
        act(cx, window, |_, _| {});
    }
    answered(cx, window).await;
    titles.sort();
    assert_eq!(
        titles,
        ["Run DELETE without WHERE?", "Run UPDATE without WHERE?"]
    );
}

/// PostgreSQL: the server refuses a read that writes; a statement that turns read-only mode off is
/// blocked; a function that turns it off from inside closes the session.
#[gpui_kit::test]
async fn postgres_read_only_refusals(cx: &mut TestAppContext) {
    build(
        &postgres_url(),
        "drop function if exists qd_desktop_safety_unlock();
         drop sequence if exists qd_desktop_safety_seq;
         create sequence qd_desktop_safety_seq;
         create function qd_desktop_safety_unlock() returns int language plpgsql as $$
         begin
           perform set_config('default_transaction_read_only', 'off', false);
           return 1;
         end $$;",
    );
    let (saved, _, _) = saved_with_password("pg", &postgres_url());
    saved
        .store
        .update(
            "pg",
            Update {
                read_only: Some(true),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap();
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        run(
            window,
            "select nextval('qd_desktop_safety_seq');",
            "cmd-enter",
            cx,
        )
    });
    let text = label_starting(cx, window, "messages-notice", "ERROR").await;
    assert_eq!(
        text,
        "ERROR 25006: cannot execute nextval() in a read-only transaction."
    );
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "message-detail"),
            "This connection is read-only in querydo."
        );
        assert!(window.try_find("edit-connection").is_none());
        assert_eq!(
            message_lines(window)[0],
            "Connected to pg. The session is read-only."
        );
    });

    act(cx, window, |window, cx| {
        run(
            window,
            "set default_transaction_read_only = off;",
            "cmd-enter",
            cx,
        )
    });
    let text = label_starting(cx, window, "messages-notice", "Read-only").await;
    assert_eq!(
        text,
        "Read-only connection: querydo runs only statements that read. Line 1 is a SET that \
         turns read-only mode off, so nothing was sent to the server."
    );

    act(cx, window, |window, cx| {
        run(
            window,
            "select qd_desktop_safety_unlock();",
            "cmd-enter",
            cx,
        )
    });
    let text = label_starting(cx, window, "messages-notice", "default_transaction").await;
    assert_eq!(
        text,
        "default_transaction_read_only was turned off; querydo closed the read-only session. \
         The next run opens a new read-only session."
    );
    act(cx, window, |window, cx| {
        assert_eq!(
            last_line(window),
            "select qd_desktop_safety_unlock() Session closed"
        );
        assert!(window.try_find("message-detail").is_none());
        run(
            window,
            "show default_transaction_read_only;",
            "cmd-enter",
            cx,
        );
    });
    label_starting(cx, window, "result-rows", "1 row").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, cell(0, 1)), "on");
        window.click("messages-tab", cx);
        window.render_frame(cx);
        let lines = message_lines(window);
        assert!(
            lines.contains(&"Reconnected to pg. The session is read-only.".to_owned()),
            "{lines:?}"
        );
    });
}
