//! The main window in a headless GPUI window: sidebar, sidebar toggle, status bar, the
//! connection dialogs, the editor tabs with their files and workspace, and the results of a run.
//! The SQLite tests use files in the temp directory; two tests need the PostgreSQL of
//! `docker/compose.yml`, one its MySQL.

use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use gpui_kit::test::{TestAppContextExt as _, TestWindowExt as _};
use gpui_kit::{AppContext as _, ElementId, Modifiers, TestAppContext, VisualTestContext};
use qd_core::{ConnectionConfig, DbKind};
use qd_desktop::workspace::Workspaces;
use qd_store::{AddOptions, MySqlProduct, PasswordStorage, Prompt, SecretStore as _};
use secrecy::ExposeSecret as _;

#[allow(dead_code)]
mod common;

use common::*;

#[gpui_kit::test]
async fn the_sidebar_lists_connections_by_name(cx: &mut TestAppContext) {
    let saved = store(&[
        ("orders-dev", "postgres://qd@127.0.0.1:55432/qd_test"),
        ("Analytics", "mysql://qd@127.0.0.1:53306/qd_test"),
        ("scratch", "sqlite:///tmp/qd-desktop-scratch.db"),
        ("tmp-1", "sqlite:///tmp/qd-desktop-scratch.db"),
        ("tmp-2", "sqlite:///tmp/qd-desktop-scratch.db"),
        ("tmp-3", "sqlite:///tmp/qd-desktop-scratch.db"),
    ]);
    let window = open(cx, &saved);
    cx.wait_for(window, Duration::from_secs(5), |window, _| {
        window.try_find(row(2)).is_some()
    })
    .await;
    cx.update_window(window, |_, window, cx| {
        let names: Vec<_> = (0..3).map(|ix| label(window, row(ix))).collect();
        assert_eq!(names, ["Analytics", "orders-dev", "scratch"]);
        assert!(window.try_find("first-run").is_none());

        window.click(row(1), cx);
        window.render_frame(cx);
        assert_eq!(window.find(row(1)).selected(), Some(true));
        assert_eq!(window.find(row(0)).selected(), Some(false));

        // The menu of the first row lies over the rows below it; a click on it stays there.
        window.right_click(row(0), cx);
        window.render_frame(cx);
        assert_eq!(window.find(row(0)).selected(), Some(true));
        let edit = window.find("menu-edit").bounds();
        let under = (1..6)
            .find(|ix| window.find(row(*ix)).bounds().intersects(&edit))
            .expect("a row under Edit Connection…");
        window.click("menu-edit", cx);
        window.render_frame(cx);
        assert_eq!(window.find(row(0)).selected(), Some(true));
        assert_eq!(window.find(row(under)).selected(), Some(false));
    })
    .unwrap();
}

#[gpui_kit::test]
async fn the_sidebar_names_the_type_mariadb_too(cx: &mut TestAppContext) {
    let saved = store(&[
        ("a-mysql", "mysql://qd@127.0.0.1:53306/qd_test"),
        ("c-pg", "postgres://qd@127.0.0.1:55432/qd_test"),
        ("d-sqlite", "sqlite:///tmp/qd-desktop-scratch.db"),
    ]);
    let (maria, _) = ConnectionConfig::from_url("mariadb://qd@127.0.0.1:53307/qd_test").unwrap();
    saved
        .store
        .add(
            "b-maria",
            &maria,
            AddOptions {
                product: Some(MySqlProduct::MariaDb),
                ..AddOptions::default()
            },
            None,
            Prompt::Never,
        )
        .unwrap();
    let window = open(cx, &saved);
    cx.wait_for(window, Duration::from_secs(5), |window, _| {
        window.try_find(row(3)).is_some()
    })
    .await;
    cx.update_window(window, |_, window, _| {
        let kinds: Vec<_> = (0..4)
            .map(|ix| window.find(row(ix)).description().unwrap().to_owned())
            .collect();
        assert_eq!(kinds, ["MySQL", "MariaDB", "PostgreSQL", "SQLite"]);
    })
    .unwrap();
}

#[gpui_kit::test]
async fn without_connections_the_window_says_how_to_start(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    cx.wait_for(window, Duration::from_secs(5), |window, _| {
        window.try_find("first-run").is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        assert_ne!(window.find("new-connection").disabled(), Some(true));
        assert!(window.try_find(row(0)).is_none());
        window.press(&common::key("cmd-enter"), cx);
        window.render_frame(cx);
        assert!(shows(window, "connection-dialog"));
    });
}

#[gpui_kit::test]
fn the_sidebar_button_hides_and_shows_the_sidebar(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("sidebar").visible());
        window.click("toggle-sidebar", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find("sidebar")
                .is_none_or(|sidebar| !sidebar.visible())
        );
        window.click("toggle-sidebar", cx);
        window.render_frame(cx);
        assert!(window.find("sidebar").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
fn the_status_bar_follows_the_cursor(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("cursor-position").label(), Some("Ln 1, Col 1"));
        window.input("select 1", cx);
        window.press("enter", cx);
        window.input("from t", cx);
        window.render_frame(cx);
        assert_eq!(window.find("cursor-position").label(), Some("Ln 2, Col 7"));
    })
    .unwrap();
}

#[gpui_kit::test]
async fn new_connection_tests_then_saves_a_sqlite_file(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let file = sqlite_file("scratch.sqlite");
    let window = open(cx, &saved);
    settle(cx, window, "the first-run button", |window, _| {
        shows(window, "new-connection")
    })
    .await;
    act(cx, window, |window, cx| window.click("new-connection", cx));
    act(cx, window, |window, cx| {
        assert!(shows(window, "connection-dialog"));
        pick_type(window, "type-sqlite", cx);
        assert!(window.try_find("field-host").is_none());
        fill(window, "field-name", "scratch", cx);
        fill(window, "field-file", &file.display().to_string(), cx);
        window.click("test-connection", cx);
    });
    let text = message_starting(cx, window, "Connected to SQLite ").await;
    assert!(text.ends_with(" ms."), "{text}");
    assert!(saved.list().is_empty(), "Test Connection saves nothing");

    act(cx, window, |window, cx| window.click("save", cx));
    dialog_closed(cx, window).await;
    settle(cx, window, "the new row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, row(0)), "scratch");
        assert_eq!(window.find(row(0)).selected(), Some(true));
        assert_eq!(window.find(row(0)).description(), Some("SQLite"));
    });
    let list = saved.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].config.kind, DbKind::Sqlite);
    assert_eq!(list[0].config.path.as_deref(), Some(file.as_path()));
    assert_eq!(list[0].password, PasswordStorage::None);
}

#[gpui_kit::test]
async fn a_failed_save_saves_nothing_until_asked(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let window = open(cx, &saved);
    let missing = empty_dir().join("missing.sqlite");
    act(cx, window, |window, cx| {
        window.click("new-connection-icon", cx)
    });
    act(cx, window, |window, cx| {
        pick_type(window, "type-sqlite", cx);
        window.press("enter", cx);
        assert_eq!(label(window, "dialog-message"), "Enter a name.");
        fill(window, "field-name", "gone", cx);
        window.press("enter", cx);
        assert_eq!(label(window, "dialog-message"), "Choose a file.");
        fill(window, "field-file", &missing.display().to_string(), cx);
        assert!(window.try_find("save-without-testing").is_none());
        window.press("enter", cx);
    });
    let text = message_starting(cx, window, "Could not connect: ").await;
    assert!(text.ends_with(". Nothing was saved."), "{text}");
    assert!(saved.list().is_empty());

    act(cx, window, |window, cx| {
        window.click("save-without-testing", cx)
    });
    dialog_closed(cx, window).await;
    let list = saved.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "gone");
    assert_eq!(list[0].config.path.as_deref(), Some(missing.as_path()));
}

/// An address holds a password, and what is in Host goes to the file as it is.
#[gpui_kit::test]
async fn an_address_in_host_is_not_saved(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let window = open(cx, &saved);
    let said = "Enter a host name, not a whole address.";
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        fill(window, "field-name", "shop", cx);
    });
    for (type_id, address) in [
        ("type-postgres", "postgres://qd:s3cret@127.0.0.1:1/shop"),
        ("type-mysql", "qd:s3cret@127.0.0.1"),
        ("type-sqlserver", "sqlserver://127.0.0.1"),
        ("type-qdrant", "https://127.0.0.1:1"),
        ("type-mongodb", "postgres://qd:s3cret@127.0.0.1:1/shop"),
        ("type-mongodb", "qd:s3cret@127.0.0.1"),
    ] {
        act(cx, window, |window, cx| {
            // The form as it was: a message scrolls the fields away.
            window.click("page-tls", cx);
            window.render_frame(cx);
            window.click("page-general", cx);
            window.render_frame(cx);
            pick_type(window, type_id, cx);
            fill(window, "field-host", address, cx);
            for button in ["test-connection", "save"] {
                window.click(button, cx);
                window.render_frame(cx);
                assert_eq!(label(window, "dialog-message"), said, "{type_id} {address}");
            }
            assert!(window.try_find("save-without-testing").is_none());
        });
    }

    act(cx, window, |window, cx| {
        window.click("page-ssh", cx);
        window.render_frame(cx);
        window.click("page-general", cx);
        window.render_frame(cx);
        pick_type(window, "type-postgres", cx);
        fill(window, "field-host", "127.0.0.1", cx);
        window.click("page-ssh", cx);
        window.render_frame(cx);
        window.click("field-ssh", cx);
        window.render_frame(cx);
        fill(window, "field-ssh-host", "ssh://qd:s3cret@127.0.0.1", cx);
        fill(window, "field-ssh-user", "qd", cx);
        window.click("save", cx);
        window.render_frame(cx);
        assert_eq!(label(window, "dialog-message"), said);
    });
    assert!(saved.list().is_empty());
    assert!(!saved.store.path().exists(), "nothing was written");
}

#[gpui_kit::test]
async fn the_port_follows_the_type(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let window = open(cx, &saved);
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        assert!(shows(window, "connection-dialog"));
        fill(window, "field-name", "maria", cx);
        // Nothing listens there, so the save fails and Save Without Testing shows.
        fill(window, "field-host", "127.0.0.1", cx);
        pick_type(window, "type-mariadb", cx);
        window.click("save", cx);
    });
    message_starting(cx, window, "Could not connect: ").await;
    act(cx, window, |window, cx| {
        window.click("save-without-testing", cx)
    });
    dialog_closed(cx, window).await;
    let list = saved.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].config.kind, DbKind::MySql);
    assert_eq!(list[0].config.port, Some(3306));
    assert_eq!(list[0].config.host.as_deref(), Some("127.0.0.1"));
    assert_eq!(list[0].product, Some(MySqlProduct::MariaDb));

    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(window.find(row(0)).description(), Some("MariaDB"));
        window.right_click(row(0), cx);
        window.click("menu-edit", cx);
    });
    act(cx, window, |window, cx| {
        pick_type(window, "type-postgres", cx);
        window.click("save", cx);
    });
    message_starting(cx, window, "Could not connect: ").await;
    act(cx, window, |window, cx| {
        window.click("save-without-testing", cx)
    });
    dialog_closed(cx, window).await;
    let list = saved.list();
    assert_eq!(list[0].config.kind, DbKind::Postgres);
    assert_eq!(list[0].config.port, Some(5432));
    assert_eq!(list[0].product, None);
}

/// Exact FLOAT values is a switch of MySQL and MariaDB only, on at first. Off is saved as
/// `exact_floats = off`; on again leaves no option, and the options the dialog does not show stay.
#[gpui_kit::test]
async fn exact_float_values_is_for_mysql_and_mariadb(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let window = open(cx, &saved);
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        fill(window, "field-name", "maria", cx);
        // Nothing listens there, so the save fails and Save Without Testing shows.
        fill(window, "field-host", "127.0.0.1", cx);
        for kind in ["type-postgres", "type-sqlserver", "type-sqlite"] {
            pick_type(window, kind, cx);
            assert!(window.try_find("field-exact-floats").is_none(), "{kind}");
        }
        for kind in ["type-mysql", "type-mariadb"] {
            pick_type(window, kind, cx);
            assert_eq!(
                window.find("field-exact-floats").checked(),
                Some(true),
                "{kind}"
            );
        }
        window.click("field-exact-floats", cx);
        window.render_frame(cx);
        assert_eq!(window.find("field-exact-floats").checked(), Some(false));
        window.click("save", cx);
    });
    message_starting(cx, window, "Could not connect: ").await;
    act(cx, window, |window, cx| {
        window.click("save-without-testing", cx)
    });
    dialog_closed(cx, window).await;
    let config = &saved.list()[0].config;
    assert_eq!(
        config.options.get("exact_floats").map(String::as_str),
        Some("off")
    );
    assert!(!config.exact_floats());

    let saved = store(&[(
        "my",
        "mysql://qd@127.0.0.1:1/x?get_server_public_key=on&exact_floats=off",
    )]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.click("menu-edit", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(window.find("field-exact-floats").checked(), Some(false));
        window.click("field-exact-floats", cx);
        window.click("save", cx);
    });
    message_starting(cx, window, "Could not connect: ").await;
    act(cx, window, |window, cx| {
        window.click("save-without-testing", cx)
    });
    dialog_closed(cx, window).await;
    let config = &saved.list()[0].config;
    assert!(config.exact_floats());
    assert_eq!(
        config.options.keys().collect::<Vec<_>>(),
        ["get_server_public_key"]
    );
}

#[gpui_kit::test]
async fn edit_renames_and_keeps_the_id(cx: &mut TestAppContext) {
    let file = sqlite_file("old.sqlite");
    let saved = store(&[("old", &format!("sqlite://{}", file.display()))]);
    let id = saved.list()[0].id;
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        assert!(shows(window, "connection-menu"));
        assert_ne!(window.find("menu-new-tab").disabled(), Some(true));
        window.click("menu-edit", cx);
    });
    act(cx, window, |window, cx| {
        assert!(!shows(window, "connection-menu"));
        assert!(shows(window, "connection-dialog"));
        fill(window, "field-name", "renamed", cx);
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    settle(cx, window, "the renamed row", |window, _| {
        window
            .try_find(row(0))
            .is_some_and(|found| found.label() == Some("renamed"))
    })
    .await;
    let list = saved.list();
    assert_eq!(list.len(), 1);
    assert_eq!((list[0].id, list[0].name.as_str()), (id, "renamed"));
    assert_eq!(list[0].config.path.as_deref(), Some(file.as_path()));
}

#[gpui_kit::test]
async fn delete_asks_first_and_enter_is_cancel(cx: &mut TestAppContext) {
    let saved = store(&[
        ("keep", "sqlite:///tmp/qd-desktop-keep.db"),
        ("orders-staging", "postgres://qd@127.0.0.1:55432/qd_test"),
    ]);
    let window = open(cx, &saved);
    settle(cx, window, "the rows", |window, _| {
        window.try_find(row(1)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        window.right_click(row(1), cx);
        window.click("menu-delete", cx);
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "delete-dialog"));
        assert_eq!(
            window.find("delete-dialog").label(),
            None,
            "the title is text, not a label"
        );
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(!shows(window, "delete-dialog"));
    });
    pause(cx).await;
    assert_eq!(saved.list().len(), 2);

    act(cx, window, |window, cx| {
        window.right_click(row(1), cx);
        window.click("menu-delete", cx);
    });
    act(cx, window, |window, cx| {
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(!shows(window, "delete-dialog"));
        window.right_click(row(1), cx);
        window.click("menu-delete", cx);
    });
    act(cx, window, |window, cx| window.click("confirm-delete", cx));
    settle(cx, window, "the row to go", |window, _| {
        window.try_find(row(1)).is_none() && window.try_find(row(0)).is_some()
    })
    .await;
    let names: Vec<_> = saved.list().into_iter().map(|saved| saved.name).collect();
    assert_eq!(names, ["keep"]);
}

#[gpui_kit::test]
async fn escape_closes_the_dialog_and_the_menu(cx: &mut TestAppContext) {
    let saved = store(&[("keep", "sqlite:///tmp/qd-desktop-keep.db")]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        window.click("new-connection-icon", cx)
    });
    act(cx, window, |window, cx| {
        fill(window, "field-name", "not-saved", cx);
        window.press("escape", cx);
    });
    act(cx, window, |window, cx| {
        assert!(!shows(window, "connection-dialog"));
        window.right_click(row(0), cx);
        window.render_frame(cx);
        assert!(shows(window, "connection-menu"));
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(!shows(window, "connection-menu"));
    });
    assert_eq!(saved.list().len(), 1);
}

/// Needs the PostgreSQL of `docker/compose.yml`.
#[gpui_kit::test]
async fn postgres_saves_its_password_and_edit_keeps_it(cx: &mut TestAppContext) {
    let (config, password) = ConnectionConfig::from_url(&postgres_url()).unwrap();
    let password = password.expect("a password in QD_TEST_POSTGRES_URL");
    let saved = store(&[]);
    let window = open(cx, &saved);
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        fill(window, "field-name", "pg", cx);
        fill(window, "field-host", config.host.as_deref().unwrap(), cx);
        fill(window, "field-port", &config.port.unwrap().to_string(), cx);
        fill(
            window,
            "field-database",
            config.database.as_deref().unwrap(),
            cx,
        );
        fill(window, "field-user", config.user.as_deref().unwrap(), cx);
        fill(window, "field-password", password.expose_secret(), cx);
        window.click("test-connection", cx);
    });
    message_starting(cx, window, "Connected to PostgreSQL ").await;
    act(cx, window, |window, cx| window.click("save", cx));
    dialog_closed(cx, window).await;
    let list = saved.list();
    assert_eq!(list.len(), 1);
    let id = list[0].id;
    assert_eq!(list[0].password, PasswordStorage::Keychain);
    assert_eq!(saved.secrets.accounts(), [id.password_account()]);

    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.click("menu-test", cx);
    });
    let mut status = String::new();
    settle(cx, window, "the test in the status bar", |window, _| {
        status = window
            .try_find("status-message")
            .and_then(|found| found.label().map(str::to_owned))
            .unwrap_or_default();
        status.starts_with("pg: Connected to PostgreSQL ")
    })
    .await;

    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.click("menu-edit", cx);
    });
    act(cx, window, |window, cx| {
        fill(window, "field-name", "pg-renamed", cx);
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    let list = saved.list();
    assert_eq!((list[0].id, list[0].name.as_str()), (id, "pg-renamed"));
    assert_eq!(list[0].password, PasswordStorage::Keychain);
    let kept = saved
        .secrets
        .get(&id.password_account(), Prompt::Never)
        .unwrap()
        .unwrap();
    assert_eq!(kept.expose_secret(), password.expose_secret());
}

#[gpui_kit::test]
fn tabs_open_switch_and_close_by_key(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["Query 1"]);
        keys(window, &["cmd-t", "cmd-t"], cx);
        assert_eq!(tabs(window), ["Query 1", "Query 2", "Query 3"]);
        assert_eq!(active_tab(window), 2);
        let steps = [
            ("ctrl-tab", 0),
            ("ctrl-shift-tab", 2),
            ("cmd-1", 0),
            ("cmd-shift-]", 1),
            ("cmd-shift-[", 0),
            ("cmd-9", 2),
            ("cmd-2", 1),
        ];
        for (key, active) in steps {
            keys(window, &[key], cx);
            assert_eq!(active_tab(window), active, "after {key}");
        }

        keys(window, &["cmd-w"], cx);
        assert!(
            !shows(window, "close-dialog"),
            "an empty draft closes at once"
        );
        assert_eq!(tabs(window), ["Query 1", "Query 3"]);
        assert_eq!(active_tab(window), 1);

        type_text(window, "select 1;", cx);
        keys(window, &["cmd-w"], cx);
        assert!(shows(window, "close-dialog"));
        assert_eq!(label(window, "close-preview"), "select 1;");
        keys(window, &["escape"], cx);
        assert!(!shows(window, "close-dialog"));
        assert_eq!(tabs(window), ["Query 1", "Query 3"]);

        keys(window, &["cmd-w"], cx);
        window.click("discard", cx);
        window.render_frame(cx);
        assert_eq!(tabs(window), ["Query 1"]);
        keys(window, &["cmd-w"], cx);
        assert_eq!(
            tabs(window),
            ["Query 1"],
            "the last tab gives way to a new draft"
        );

        window.click("new-tab", cx);
        window.render_frame(cx);
        assert_eq!(tabs(window), ["Query 1", "Query 2"]);
        window.click(tab(0), cx);
        window.render_frame(cx);
        assert_eq!(active_tab(window), 0);
    });
}

#[gpui_kit::test]
async fn open_and_save_keep_the_file_as_it_was(cx: &mut TestAppContext) {
    let dir = empty_dir();
    let file = dir.join("orders.sql");
    std::fs::write(&file, "\u{feff}select 1;\r\nselect 2;\r\n").unwrap();
    let window = open(cx, &store(&[]));
    act(cx, window, |window, cx| keys(window, &["cmd-o"], cx));
    cx.simulate_path_prompt_response(|_| Some(vec![file.clone()]));
    settle(cx, window, "the file tab", |window, _| {
        tabs(window) == ["Query 1", "orders.sql"]
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(active_tab(window), 1);
        assert!(window.try_find(unsaved(1)).is_none());
        keys(window, &[text_key("cmd-down")], cx);
        type_text(window, "-- end", cx);
    });
    act(cx, window, |window, cx| {
        assert!(window.try_find(unsaved(1)).is_some());
        keys(window, &["cmd-s"], cx);
    });
    settle(cx, window, "the save", |window, _| {
        window.try_find(unsaved(1)).is_none()
    })
    .await;
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "\u{feff}select 1;\r\nselect 2;\r\n-- end"
    );

    act(cx, window, |window, cx| {
        keys(window, &["cmd-1", "cmd-o"], cx)
    });
    cx.simulate_path_prompt_response(|_| Some(vec![file.clone()]));
    settle(cx, window, "the open tab", |window, _| {
        active_tab(window) == 1
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["Query 1", "orders.sql"]);
    });

    let shift_jis = dir.join("shift-jis.sql");
    std::fs::write(&shift_jis, b"select '\x82\xa0';").unwrap();
    act(cx, window, |window, cx| keys(window, &["cmd-o"], cx));
    cx.simulate_path_prompt_response(|_| Some(vec![shift_jis.clone()]));
    settle(cx, window, "7c", |window, _| {
        shows(window, "not-utf8-dialog")
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "iconv-command"),
            "iconv -f SHIFT_JIS -t UTF-8 shift-jis.sql > shift-jis-utf8.sql"
        );
        keys(window, &["enter"], cx);
        assert!(!shows(window, "not-utf8-dialog"));
        assert_eq!(tabs(window), ["Query 1", "orders.sql"]);
    });
}

#[gpui_kit::test]
async fn save_as_turns_a_draft_into_a_file(cx: &mut TestAppContext) {
    let dir = empty_dir();
    let saved_as = dir.join("refunds.sql");
    let closed_as = dir.join("closed.sql");
    let window = open(cx, &store(&[]));
    act(cx, window, |window, cx| {
        type_text(window, "select 'refunded';", cx);
        keys(window, &["cmd-s"], cx);
    });
    assert!(cx.did_prompt_for_new_path(), "Save on a draft is Save As");
    cx.simulate_new_path_selection(|_| Some(saved_as.clone()));
    settle(cx, window, "the file tab", |window, _| {
        tabs(window) == ["refunds.sql"]
    })
    .await;
    assert_eq!(
        std::fs::read_to_string(&saved_as).unwrap(),
        "select 'refunded';"
    );

    act(cx, window, |window, cx| {
        keys(window, &["cmd-t"], cx);
        type_text(window, "select 2;", cx);
        keys(window, &["cmd-w"], cx);
        assert!(shows(window, "close-dialog"));
        keys(window, &["enter"], cx);
    });
    cx.simulate_new_path_selection(|_| Some(closed_as.clone()));
    settle(cx, window, "the tab to close", |window, _| {
        tabs(window) == ["refunds.sql"]
    })
    .await;
    assert_eq!(std::fs::read_to_string(&closed_as).unwrap(), "select 2;");
}

#[gpui_kit::test]
async fn a_file_changed_elsewhere_asks_first(cx: &mut TestAppContext) {
    let file = empty_dir().join("report.sql");
    std::fs::write(&file, "select 1;\n").unwrap();
    let window = open(cx, &store(&[]));
    act(cx, window, |window, cx| keys(window, &["cmd-o"], cx));
    cx.simulate_path_prompt_response(|_| Some(vec![file.clone()]));
    settle(cx, window, "the file tab", |window, _| {
        tabs(window).len() == 2
    })
    .await;
    act(cx, window, |window, cx| {
        keys(window, &[text_key("cmd-down")], cx);
        type_text(window, "select 2;", cx);
    });
    std::fs::write(&file, "select 9;\n-- changed elsewhere\n").unwrap();
    act(cx, window, |window, cx| keys(window, &["cmd-s"], cx));
    settle(cx, window, "7b before the save", |window, _| {
        shows(window, "changed-dialog")
    })
    .await;
    act(cx, window, |window, cx| {
        window.click("keep", cx);
        window.render_frame(cx);
        assert!(!shows(window, "changed-dialog"));
    });
    settle(cx, window, "the save", |window, _| {
        window.try_find(unsaved(1)).is_none()
    })
    .await;
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "select 1;\nselect 2;"
    );

    std::fs::write(&file, "select 3;\n").unwrap();
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.deactivate_window();
    act(cx, window, |window, _| window.activate_window());
    settle(cx, window, "7b on focus", |window, _| {
        shows(window, "changed-dialog")
    })
    .await;
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    settle(cx, window, "the reload", |window, _| {
        label(window, "cursor-position") == "Ln 2, Col 1"
    })
    .await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "changed-dialog"));
        assert!(window.try_find(unsaved(1)).is_none());
    });
}

#[gpui_kit::test]
async fn tabs_come_back_after_a_restart(cx: &mut TestAppContext) {
    let root = empty_dir();
    let kept = root.join("kept.sql");
    std::fs::write(&kept, "select 'file';\n").unwrap();
    let saved = store(&[]);
    start(
        cx,
        &saved,
        Some(Workspaces::open(Some(root.join("workspace")))),
    );
    let window = open_window(cx);
    act(cx, window, |window, cx| {
        type_text(window, "select 1;", cx);
        keys(window, &["cmd-t"], cx);
        type_text(window, "select 22;", cx);
        keys(window, &["cmd-o"], cx);
    });
    cx.simulate_path_prompt_response(|_| Some(vec![kept.clone()]));
    settle(cx, window, "the file tab", |window, _| {
        tabs(window).len() == 3
    })
    .await;
    act(cx, window, |window, cx| {
        keys(window, &[text_key("cmd-down")], cx);
        type_text(window, "-- mine", cx);
        keys(window, &["cmd-1"], cx);
    });
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    let kept_texts = std::fs::read_dir(root.join("workspace").join("tabs"))
        .unwrap()
        .count();
    assert_eq!(
        kept_texts, 1,
        "the changes to kept.sql; the queries keep their text in the app"
    );
    let texts = |cx: &mut TestAppContext| {
        let store = cx
            .update(|cx| qd_desktop::workspace::queries_of(cx))
            .unwrap();
        let mut texts: Vec<(String, String)> = store
            .list()
            .into_iter()
            .map(|query| (query.name, store.read_text(query.id).unwrap()))
            .collect();
        texts.sort();
        texts
    };
    assert_eq!(
        texts(cx),
        [
            ("Query 1".to_owned(), "select 1;".to_owned()),
            ("Query 2".to_owned(), "select 22;".to_owned())
        ],
        "typing is kept a second after the last key"
    );

    act(cx, window, |window, cx| type_text(window, " -- late", cx));
    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        cx.set_global(Workspaces::open(Some(root.join("workspace"))));
    });
    let window = open_window(cx);
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["Query 1", "Query 2", "kept.sql"]);
        assert_eq!(active_tab(window), 0);
        assert!(window.try_find(unsaved(2)).is_some());
        assert_eq!(label(window, "cursor-position"), "Ln 1, Col 18");
        assert_eq!(editor_text(window, cx), "select 1; -- late");
        keys(window, &["cmd-w"], cx);
        assert!(
            !shows(window, "close-dialog"),
            "a query tab closes without asking"
        );
        assert_eq!(tabs(window), ["Query 2", "kept.sql"]);
        keys(window, &["cmd-1"], cx);
        assert_eq!(editor_text(window, cx), "select 22;");
        keys(window, &["cmd-2", "cmd-w"], cx);
        assert!(
            shows(window, "close-dialog"),
            "kept.sql has unsaved changes"
        );
    });
    cx.run_until_parked();
    assert_eq!(
        texts(cx),
        [
            ("Query 1".to_owned(), "select 1; -- late".to_owned()),
            ("Query 2".to_owned(), "select 22;".to_owned())
        ],
        "the closed query stays, with what was typed before quitting"
    );
}

#[gpui_kit::test]
fn a_second_app_says_its_tabs_are_not_kept(cx: &mut TestAppContext) {
    let dir = empty_dir().join("workspace");
    let first = Workspaces::open(Some(dir.clone()));
    assert!(!first.in_use);
    start(cx, &store(&[]), Some(Workspaces::open(Some(dir))));
    let window = open_window(cx);
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "in-use-notice"),
            "querydo is already open in another window. Tabs in this window are not kept when you quit."
        );
    });
    drop(first);
}

#[gpui_kit::test]
async fn the_sidebar_opens_tabs_on_its_connections(cx: &mut TestAppContext) {
    let file = sqlite_file("scratch.sqlite");
    let saved = store(&[("scratch", &format!("sqlite://{}", file.display()))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        window.click(row(0), cx);
        window.render_frame(cx);
        assert_eq!(tabs(window), ["Query 1"], "a single click only selects");
        window.double_click(row(0), cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(groups(window), ["scratch", "No Connection"]);
        assert_eq!(tabs(window), ["Query 2"], "the group of scratch is open");
        assert_eq!(active_tab(window), 0);
        assert_eq!(
            label(window, "status-connection"),
            "scratch SQLite · scratch.sqlite"
        );
        assert_eq!(label(window, "status-session"), "Not connected");
        window.click(group(1), cx);
        assert_eq!(tabs(window), ["Query 1"]);
        assert_eq!(window.find(row(0)).selected(), Some(false));
        assert_eq!(label(window, "status-connection"), "No connection");
        window.right_click(row(0), cx);
        window.click("menu-new-tab", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["Query 2", "Query 3"]);
        assert_eq!(open_group(window), "scratch");
        assert_eq!(window.find(row(0)).selected(), Some(true));
        window.right_click(row(0), cx);
        window.click("menu-delete", cx);
    });
    act(cx, window, |window, cx| window.click("confirm-delete", cx));
    settle(cx, window, "the notice", |window, _| {
        shows(window, "deleted-notice")
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "deleted-notice"),
            "This tab used scratch, which was deleted. Choose a connection to run it."
        );
        assert_eq!(
            groups(window),
            ["scratch", "No Connection"],
            "the group keeps the name"
        );
    });
}

#[gpui_kit::test]
async fn run_asks_for_a_connection_then_runs_on_sqlite(cx: &mut TestAppContext) {
    let file = sqlite_file("run.sqlite");
    let saved = store(&[("scratch", &format!("sqlite://{}", file.display()))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        type_text(window, "select 1;", cx);
        keys(window, &["cmd-enter"], cx);
        assert!(shows(window, "connection-picker"));
        assert_eq!(label(window, ("pick", 0usize)), "scratch");
        keys(window, &["escape"], cx);
        assert!(!shows(window, "connection-picker"));
        window.click("connection", cx);
        window.render_frame(cx);
        window.click(("pick", 0usize), cx);
        window.render_frame(cx);
        assert!(!shows(window, "connection-picker"));
        assert_eq!(label(window, "status-session"), "Not connected");
        assert_eq!(window.find(row(0)).selected(), Some(true));
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "1 row").await;
    act(cx, window, |window, cx| {
        assert_eq!(result_tabs(window), ["Result"]);
        assert_eq!(label(window, "status-session"), "Connected");
        assert!(
            label(window, "status-connection").starts_with("scratch SQLite 3."),
            "{}",
            label(window, "status-connection")
        );
        window.click("messages-tab", cx);
        window.render_frame(cx);
        let lines = message_lines(window);
        assert_eq!(lines[0], "Connected to scratch.", "{lines:?}");
        assert!(lines[1].starts_with("select 1 1 row · "), "{lines:?}");
        keys(window, &["cmd-a"], cx);
        type_text(
            window,
            "create table t(x int);\ninsert into t values (1), (2);\nupdate t set x = x + 1 where x > 0;",
            cx,
        );
        keys(window, &["cmd-shift-enter"], cx);
    });
    summary_starting(cx, window, "3 of 3 statements ran").await;
    act(cx, window, |window, cx| {
        assert!(result_tabs(window).is_empty());
        let lines = message_lines(window);
        assert_eq!(lines.len(), 6, "{lines:?}");
        keys(window, &["cmd-enter"], cx);
    });
    let text = label_starting(
        cx,
        window,
        "result-message",
        "UPDATE 2 · 2 rows affected in ",
    )
    .await;
    assert!(text.ends_with(" ms."), "{text}");

    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select 1;\nselect * from nope;\nselect 2;", cx);
        keys(window, &["cmd-shift-enter"], cx);
    });
    summary_starting(cx, window, "2 of 3 statements ran · 1 error").await;
    act(cx, window, |window, cx| {
        assert_eq!(result_tabs(window), ["Result 1"]);
        assert!(shows(window, "messages-error"));
        assert_eq!(
            label(window, "messages-notice"),
            "Script stopped at statement 2 of 3. Statement 1 is already committed."
        );
        let failed = message_lines(window)[message_line(window, "select * from nope")].clone();
        assert!(
            failed.contains("ERROR") && failed.contains("nope"),
            "{failed}"
        );
        assert_eq!(label(window, "continue"), "Continue from Statement 3");
        window.click("go-to-error", cx);
    });
    assert_eq!(selected_text(cx, window), "select * from nope");

    act(cx, window, |window, cx| window.click("continue", cx));
    label_starting(cx, window, "result-rows", "1 row").await;
    run_ended(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(result_tabs(window), ["Result 1"]);
        assert!(!shows(window, "messages-error"));
        window.click("messages-tab", cx);
        window.render_frame(cx);
        let line = summary(window);
        assert!(line.starts_with("3 of 3 statements ran · "), "{line}");
        assert!(!shows(window, "messages-notice"));
        keys(window, &["cmd-a"], cx);
        type_text(window, "select 1;\nselect * from nope;", cx);
        keys(window, &["cmd-enter"], cx);
    });
    let text = label_starting(cx, window, "messages-notice", "ERROR").await;
    assert!(text.contains("nope") && !text.contains("Line "), "{text}");
    act(cx, window, |window, cx| {
        assert_eq!(result_tabs(window), ["Result"]);
        assert!(shows(window, "messages-error"));
        window.click("go-to-error", cx);
    });
    assert_eq!(selected_text(cx, window), "select * from nope");

    act(cx, window, |window, cx| {
        let ix = message_line(window, "select 1 1 row");
        window.click(("message-line", ix), cx);
    });
    assert_eq!(selected_text(cx, window), "select 1");
    act(cx, window, |window, cx| {
        let ix = message_line(window, "select 2");
        window.click(("message-line", ix), cx);
    });
    assert_eq!(
        selected_text(cx, window),
        "select 1",
        "the text of that line is gone"
    );
}

#[gpui_kit::test]
async fn the_grid_loads_more_near_the_end_and_copies(cx: &mut TestAppContext) {
    let file = sqlite_file("grid.sqlite");
    let saved = store(&[("scratch", &format!("sqlite://{}", file.display()))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(
            window,
            "with recursive c(n) as (select 1 union all select n + 1 from c where n < 5000)\n\
             select n from c;",
            cx,
        );
        keys(window, &["cmd-enter"], cx);
    });
    let first = "200 rows loaded · scroll for more";
    label_starting(cx, window, "result-rows", first).await;
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "result-rows"), first);
        let main = main_window(window, cx);
        let table = main
            .read(cx)
            .active_query()
            .unwrap()
            .read(cx)
            .results()
            .shown_slot()
            .and_then(|slot| slot.table.clone())
            .expect("a grid");
        table.update(cx, |table, cx| table.scroll_to_row(199, cx));
    });
    label_starting(
        cx,
        window,
        "result-rows",
        "1,200 rows loaded · scroll for more",
    )
    .await;

    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(
            window,
            "select 1 as n, null as v, 'a' || char(9) || 'b' as w\n\
             union all select 2, 'x', 'say \"hi\"';",
            cx,
        );
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "2 rows").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, cell(0, 0)), "1");
        assert_eq!(label(window, cell(1, 3)), "say \"hi\"");
        window.click(cell(1, 2), cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "selected-cell"), "Row 2 · v");
        keys(window, &["cmd-c"], cx);
    });
    assert_eq!(clipboard(cx), "x");

    act(cx, window, |window, cx| window.click(cell(0, 0), cx));
    act(cx, window, |window, cx| {
        window.click_with_modifiers(cell(1, 0), Modifiers::shift(), cx)
    });
    act(cx, window, |window, cx| {
        assert!(!shows(window, "selected-cell"));
        keys(window, &["cmd-c"], cx);
    });
    assert_eq!(clipboard(cx), "1\t\t\"a\tb\"\n2\tx\t\"say \"\"hi\"\"\"");
    act(cx, window, |window, cx| {
        window.right_click("result-grid", cx)
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "grid-menu"));
        window.click("menu-copy-headers", cx);
    });
    act(cx, window, |window, _| assert!(!shows(window, "grid-menu")));
    assert_eq!(
        clipboard(cx),
        "n\tv\tw\n1\t\t\"a\tb\"\n2\tx\t\"say \"\"hi\"\"\""
    );

    act(cx, window, |window, cx| {
        let tab = result_tab(window, "Result");
        let close = ElementId::from((
            "close-result",
            match tab {
                ElementId::NamedInteger(_, id) => id as usize,
                other => panic!("{other:?}"),
            },
        ));
        window.click(close, cx);
    });
    act(cx, window, |window, _| {
        assert!(result_tabs(window).is_empty());
        assert!(!shows(window, "result-grid"));
    });
}

#[gpui_kit::test]
async fn a_new_run_lets_the_last_rows_go_at_once(cx: &mut TestAppContext) {
    let file = sqlite_file("release.sqlite");
    let saved = store(&[("scratch", &format!("sqlite://{}", file.display()))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, "select 1 as a;", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "1 row").await;
    let mut rows = None;
    act(cx, window, |window, cx| {
        let main = main_window(window, cx);
        rows = main
            .read(cx)
            .active_query()
            .unwrap()
            .read(cx)
            .results()
            .shown_slot()
            .and_then(|slot| slot.run())
            .map(|run| Arc::downgrade(run.buffer()));
    });
    let rows = rows.expect("the rows of the first run");
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(
            window,
            "with recursive c(n) as (select 1 union all select n + 1 from c where n < 1000) \
             select n from c;",
            cx,
        );
        keys(window, &["cmd-enter"], cx);
        // Only the freeing thread may still hold them: a million rows take over 100 ms to free.
        assert!(
            rows.strong_count() <= 1,
            "the rows outlive their Result tab while the last frame shows it"
        );
    });
    settle(cx, window, "the rows freed", |_, _| {
        rows.strong_count() == 0
    })
    .await;
    label_starting(
        cx,
        window,
        "result-rows",
        "200 rows loaded · scroll for more",
    )
    .await;
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select 2;", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "1 row").await;
    act(cx, window, |window, cx| window.click("messages-tab", cx));
    act(cx, window, |window, _| {
        let lines = message_lines(window);
        let open = &lines[message_line(window, "with recursive")];
        assert!(open.contains(" 200 rows · closed · "), "{lines:?}");
    });
}

/// The rows of the shown Result tab, without keeping them.
fn shown_rows(window: &gpui_kit::Window, cx: &gpui_kit::App) -> Weak<qd_engine::ResultBuffer> {
    let main = main_window(window, cx);
    let main = main.read(cx);
    let tab = main.active_query().expect("a query tab").read(cx);
    let slot = tab.results().shown_slot().expect("a Result tab");
    Arc::downgrade(slot.run().expect("a run").buffer())
}

fn close_shown_result(window: &mut gpui_kit::Window, cx: &mut gpui_kit::App) {
    let close = match result_tab(window, "Result") {
        ElementId::NamedInteger(_, id) => ElementId::from(("close-result", id as usize)),
        other => panic!("{other:?}"),
    };
    window.click(close, cx);
}

/// × of a Result tab, read to the end or still open, and closing the editor tab: the rows are
/// freed, and not on the main thread (closing large results once held it for 180 ms).
#[gpui_kit::test]
async fn closing_results_frees_their_rows(cx: &mut TestAppContext) {
    let file = sqlite_file("free.sqlite");
    let saved = store(&[("scratch", &format!("sqlite://{}", file.display()))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));

    act(cx, window, |window, cx| {
        type_text(window, "select 1 as a;", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "1 row").await;
    let mut rows = Weak::new();
    act(cx, window, |window, cx| rows = shown_rows(window, cx));
    act(cx, window, |window, cx| {
        close_shown_result(window, cx);
        assert!(rows.strong_count() <= 1, "kept by the main thread");
    });
    settle(cx, window, "the done rows freed", |_, _| {
        rows.strong_count() == 0
    })
    .await;

    // Still open: the engine holds the rows until it closes the result.
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(
            window,
            "with recursive c(n) as (select 1 union all select n + 1 from c where n < 1000) \
             select n from c;",
            cx,
        );
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(
        cx,
        window,
        "result-rows",
        "200 rows loaded · scroll for more",
    )
    .await;
    act(cx, window, |window, cx| rows = shown_rows(window, cx));
    act(cx, window, close_shown_result);
    settle(cx, window, "the open rows freed", |_, _| {
        rows.strong_count() == 0
    })
    .await;

    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select 2 as b;", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "1 row").await;
    act(cx, window, |window, cx| rows = shown_rows(window, cx));
    act(cx, window, |window, cx| {
        keys(window, &["cmd-w"], cx);
        window.click("discard", cx);
    });
    settle(cx, window, "the rows of the closed tab freed", |_, _| {
        rows.strong_count() == 0
    })
    .await;
}

#[gpui_kit::test]
async fn run_again_replaces_only_its_tab(cx: &mut TestAppContext) {
    let file = sqlite_file("again.sqlite");
    let saved = store(&[("scratch", &format!("sqlite://{}", file.display()))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    let thousand = "with recursive c(n) as (select 1 union all select n + 1 from c where n < 1000) select n from c;";
    act(cx, window, |window, cx| {
        type_text(window, &[thousand; 3].join("\n"), cx);
        keys(window, &["cmd-shift-enter"], cx);
    });
    run_ended(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(result_tabs(window), ["Result 1", "Result 2", "Result 3"]);
        let tab = result_tab(window, "Result 1");
        window.click(tab, cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "result-message"),
            "Closed when statement 2 started. Showing the first 200 rows."
        );
        window.click("message-run-again", cx);
    });
    label_starting(
        cx,
        window,
        "result-rows",
        "200 rows loaded · scroll for more",
    )
    .await;
    run_ended(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(result_tabs(window), ["Result 1", "Result 2", "Result 3"]);
        let tab = result_tab(window, "Result 3");
        window.click(tab, cx);
    });
    label_starting(
        cx,
        window,
        "result-message",
        "Closed when statement 4 started. Showing the first 200 rows.",
    )
    .await;
    act(cx, window, |window, cx| window.click("messages-tab", cx));
    act(cx, window, |window, _| {
        let lines: Vec<String> = message_lines(window)
            .into_iter()
            .filter(|line| line.starts_with("with recursive"))
            .collect();
        assert_eq!(lines.len(), 4, "{lines:?}");
        for (line, wanted) in lines.iter().zip([
            " 200 rows · closed · Result 1 · ",
            " 200 rows · closed · Result 2 · ",
            " 200 rows · closed · Result 3 · ",
            " 200 rows loaded · Result 1 · ",
        ]) {
            assert!(line.contains(wanted), "{line:?} lacks {wanted:?}");
        }
    });
}

/// Needs the PostgreSQL of `docker/compose.yml`.
#[gpui_kit::test]
async fn postgres_runs_in_the_session_of_the_tab(cx: &mut TestAppContext) {
    let (config, password) = ConnectionConfig::from_url(&postgres_url()).unwrap();
    let saved = store(&[]);
    saved
        .store
        .add(
            "pg",
            &config,
            AddOptions::default(),
            password.as_ref(),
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
        type_text(
            window,
            "create temp table t(x int);\ninsert into t values (1), (2), (3);\nupdate t set x = x + 1 where x > 0;",
            cx,
        );
        keys(window, &["cmd-shift-enter"], cx);
    });
    summary_starting(cx, window, "3 of 3 statements ran").await;
    act(cx, window, |window, cx| {
        assert!(
            label(window, "status-connection").starts_with("pg PostgreSQL "),
            "{}",
            label(window, "status-connection")
        );
        assert_eq!(message_lines(window)[0], "Connected to pg.");
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(
        cx,
        window,
        "result-message",
        "UPDATE 3 · 3 rows affected in ",
    )
    .await;
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select x from t order by x;", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "3 rows").await;

    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(
            window,
            "select 1;\nselect o.total\n  from (select 1 as id) o;",
            cx,
        );
        keys(window, &["cmd-enter"], cx);
    });
    let text = label_starting(cx, window, "messages-notice", "ERROR").await;
    assert_eq!(
        text,
        "ERROR 42703: column o.total does not exist. Line 2, column 8."
    );
    act(cx, window, |window, cx| window.click("go-to-error", cx));
    assert_eq!(selected_text(cx, window), "o.total");
    act(cx, window, |window, cx| {
        keys(window, &[text_key("cmd-up")], cx);
        type_text(window, "-- the total\n", cx);
        window.click("go-to-error", cx);
    });
    assert_eq!(selected_text(cx, window), "o.total", "the underline moved");

    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select pg_sleep(30);", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-note", "Waiting for the first rows.").await;
    pause(cx).await;
    let pressed = Instant::now();
    act(cx, window, |window, cx| keys(window, &["cmd-."], cx));
    run_ended(cx, window).await;
    let took = pressed.elapsed();
    assert!(took < Duration::from_secs(1), "Cancel took {took:?}");
    act(cx, window, |window, _| {
        let text = label(window, "result-message");
        assert!(text.starts_with("Cancelled after "), "{text}");
    });

    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select pg_sleep(30);\nselect 1;", cx);
        keys(window, &["cmd-shift-enter"], cx);
    });
    label_starting(cx, window, "run-progress", "Running statement 1 of 2").await;
    pause(cx).await;
    act(cx, window, |window, cx| window.click("cancel", cx));
    run_ended(cx, window).await;
    act(cx, window, |window, cx| window.click("messages-tab", cx));
    act(cx, window, |window, _| {
        let lines = message_lines(window);
        let (statement, summary) = (&lines[lines.len() - 2], &lines[lines.len() - 1]);
        assert!(
            summary.starts_with("1 of 2 statements ran · cancelled · "),
            "{lines:?}"
        );
        assert!(
            statement.starts_with("select pg_sleep(30) Cancelled after "),
            "{lines:?}"
        );
    });

    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select pg_terminate_backend(pg_backend_pid());", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "messages-notice", "Connection lost: ").await;
    run_ended(cx, window).await;
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select 1;", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "1 row").await;
    act(cx, window, |window, cx| {
        window.click("messages-tab", cx);
        window.render_frame(cx);
        let lines = message_lines(window);
        assert_eq!(lines[lines.len() - 2], "Reconnected to pg.", "{lines:?}");
    });
}

/// Needs the MySQL of `docker/compose.yml`.
#[gpui_kit::test]
async fn a_call_gives_a_result_tab_per_set(cx: &mut TestAppContext) {
    let (config, password) = ConnectionConfig::from_url(&mysql_url()).unwrap();
    let saved = store(&[]);
    saved
        .store
        .add(
            "my",
            &config,
            AddOptions::default(),
            password.as_ref(),
            Prompt::Never,
        )
        .unwrap();
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    let name = format!("qd_desktop_call_{}", std::process::id());
    let digits = "(select 0 d union all select 1 union all select 2 union all select 3 \
                  union all select 4 union all select 5 union all select 6 union all select 7 \
                  union all select 8 union all select 9)";
    let steps = [
        format!("drop procedure if exists {name}"),
        format!(
            "create procedure {name}() begin \
             select 1 as a union all select 2; \
             select a.d * 1000 + b.d * 100 + c.d * 10 + e.d as n \
             from {digits} a cross join {digits} b cross join {digits} c cross join {digits} e; \
             select 'x' as b; end"
        ),
    ];
    for sql in &steps {
        act(cx, window, |window, cx| {
            keys(window, &["cmd-a"], cx);
            type_text(window, sql, cx);
            keys(window, &["cmd-a", "cmd-enter"], cx);
        });
        if sql.starts_with("drop") {
            run_anyway(cx, window).await;
        }
        run_ended(cx, window).await;
        act(cx, window, |window, _| {
            assert!(!shows(window, "messages-notice"), "{sql}");
        });
    }

    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, &format!("call {name}()"), cx);
        keys(window, &["cmd-enter"], cx);
    });
    run_ended(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(result_tabs(window), ["Result 1", "Result 2", "Result 3"]);
        assert_eq!(label(window, "result-rows"), "1 row");
        let tab = result_tab(window, "Result 2");
        window.click(tab, cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "result-message"),
            "Closed when result 3 started. Showing the first 200 rows. \
             Run Again runs the whole CALL again, including any changes it makes."
        );
        assert_eq!(label(window, "result-rows"), "200 rows · closed");
        let tab = result_tab(window, "Result 1");
        window.click(tab, cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "result-rows"), "2 rows");
        window.click("messages-tab", cx);
    });
    act(cx, window, |window, cx| {
        let lines = message_lines(window);
        let call: Vec<&String> = lines
            .iter()
            .filter(|line| line.starts_with("call "))
            .collect();
        assert_eq!(call.len(), 3, "{lines:?}");
        for (ix, line) in call.iter().enumerate() {
            assert!(line.contains(&format!(" · Result {} · ", ix + 1)), "{line}");
        }
        let tab = result_tab(window, "Result 2");
        window.click(tab, cx);
    });
    act(cx, window, |window, cx| {
        window.click("message-run-again", cx)
    });
    run_ended(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(result_tabs(window), ["Result 1", "Result 2", "Result 3"]);
        keys(window, &["cmd-a"], cx);
        type_text(window, &format!("drop procedure {name}"), cx);
        keys(window, &["cmd-enter"], cx);
    });
    run_anyway(cx, window).await;
    run_ended(cx, window).await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "messages-notice"));
        assert_eq!(result_tabs(window), ["Result"]);
    });
}

#[gpui_kit::test]
async fn a_new_connection_leaves_the_row_of_the_tab_selected(cx: &mut TestAppContext) {
    let file = sqlite_file("a.sqlite");
    let other = sqlite_file("b.sqlite");
    let saved = store(&[("a", &format!("sqlite://{}", file.display()))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        assert_eq!(groups(window), ["a", "No Connection"]);
        assert_eq!(tabs(window), ["Query 2"]);
        keys(window, &["cmd-n"], cx);
        pick_type(window, "type-sqlite", cx);
        fill(window, "field-name", "b", cx);
        fill(window, "field-file", &other.display().to_string(), cx);
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    settle(cx, window, "the new row", |window, _| {
        window.try_find(row(1)).is_some()
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, row(1)), "b");
        assert_eq!(window.find(row(0)).selected(), Some(true));
        assert_eq!(window.find(row(1)).selected(), Some(false));
        assert!(label(window, "status-connection").starts_with("a SQLite"));
    });
}

/// Rewrites `connections.toml` as somebody would by hand.
fn by_hand(saved: &Saved, change: impl FnOnce(String) -> String) {
    let path = saved.store.path();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, change(text)).unwrap();
}

fn two_connections() -> Saved {
    store(&[
        ("orders", "sqlite:///tmp/qd-desktop-orders.db"),
        ("shop", "sqlite:///tmp/qd-desktop-shop.db"),
    ])
}

const SHOW_FILE: &str = if cfg!(target_os = "linux") {
    "Show in Folder"
} else {
    "Show in Finder"
};

/// A `connections.toml` with a mistake says where it is instead of "No connections yet."; the file
/// stays as it is, and Retry lists the connections once it is right.
#[gpui_kit::test]
async fn a_connections_file_with_a_mistake_says_where(cx: &mut TestAppContext) {
    let saved = two_connections();
    let whole = std::fs::read_to_string(saved.store.path()).unwrap();
    by_hand(&saved, |text| text.replace("version = 1\n", ""));
    let broken = std::fs::read_to_string(saved.store.path()).unwrap();
    assert_ne!(broken, whole);
    let window = open(cx, &saved);
    let said = label_starting(cx, window, "connections-unreadable", "The saved").await;
    let (title, reason) = said.split_once('\n').unwrap();
    assert_eq!(title, "The saved connections cannot be read.");
    assert!(
        reason.starts_with("connections.toml, line ") && reason.ends_with(": `version` is missing"),
        "{reason}"
    );
    act(cx, window, |window, _| {
        assert_eq!(label(window, "connections-show-file"), SHOW_FILE);
        for made_there in [
            "new-connection",
            "new-connection-icon",
            "new-folder-icon",
            "first-run",
        ] {
            assert!(!shows(window, made_there), "{made_there}");
        }
        assert!(window.try_find(row(0)).is_none());
    });

    by_hand(&saved, |text| format!("version = 99\n{text}"));
    act(cx, window, |window, cx| {
        window.click("connections-retry", cx)
    });
    settle(cx, window, "the other reason", |window, _| {
        label(window, "connections-unreadable")
            .ends_with("connections.toml was written by a newer querydo. This one cannot read it.")
    })
    .await;

    std::fs::write(saved.store.path(), &whole).unwrap();
    act(cx, window, |window, cx| {
        window.click("connections-retry", cx)
    });
    settle(cx, window, "the rows", |window, _| {
        window.try_find(row(1)).is_some()
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, row(0)), "orders");
        assert!(!shows(window, "connections-unreadable"));
        assert!(shows(window, "new-connection-icon"));
    });
    assert_eq!(
        std::fs::read_to_string(saved.store.path()).unwrap(),
        whole,
        "the app only read it"
    );
}

/// A mistake made while the app is open hides the tree, not the connections of the open tabs.
#[gpui_kit::test]
async fn a_mistake_made_meanwhile_leaves_the_open_tabs(cx: &mut TestAppContext) {
    let path = sqlite_file("orders.db");
    let saved = store(&[("orders", &format!("sqlite://{}", path.display()))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    settle(cx, window, "the tab's group", |window, _| {
        open_group(window) == "orders"
    })
    .await;

    let whole = std::fs::read_to_string(saved.store.path()).unwrap();
    std::fs::write(saved.store.path(), "version = \n").unwrap();
    act(cx, window, |window, cx| {
        keys(window, &["cmd-n"], cx);
        window.render_frame(cx);
        window.press("escape", cx);
    });
    label_starting(cx, window, "connections-unreadable", "The saved").await;
    act(cx, window, |window, cx| {
        assert_eq!(open_group(window), "orders");
        assert!(!shows(window, "deleted-notice"));
        type_text(window, "select 41 + 1", cx);
        keys(window, &["cmd-enter"], cx);
    });
    run_ended(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, cell(0, 1)), "42");
    });

    std::fs::write(saved.store.path(), &whole).unwrap();
    act(cx, window, |window, cx| {
        window.click("connections-retry", cx)
    });
    settle(cx, window, "the row again", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
}

/// One entry with a mistake is named over the rest, which work.
#[gpui_kit::test]
async fn a_connection_with_a_mistake_is_named_over_the_others(cx: &mut TestAppContext) {
    let saved = two_connections();
    let whole = std::fs::read_to_string(saved.store.path()).unwrap();
    let at = whole.find("name = \"shop\"").unwrap();
    let kind = at + whole[at..].find("kind = ").unwrap();
    let broken = format!("{}kin = {}", &whole[..kind], &whole[kind + 7..]);
    std::fs::write(saved.store.path(), &broken).unwrap();
    let window = open(cx, &saved);
    let said = label_starting(cx, window, "connections-skipped", "1 connection").await;
    let (title, reason) = said.split_once('\n').unwrap();
    assert_eq!(title, "1 connection cannot be read.");
    assert!(
        reason.starts_with("connections.toml, line ")
            && reason.ends_with(": connection `shop`: `kind` is missing"),
        "{reason}"
    );
    act(cx, window, |window, _| {
        assert_eq!(label(window, row(0)), "orders");
        assert!(window.try_find(row(1)).is_none());
        assert_eq!(label(window, "connections-show-file"), SHOW_FILE);
        assert!(shows(window, "new-connection-icon"));
    });

    std::fs::write(
        saved.store.path(),
        format!("{broken}\n[[folders]]\nname = \"Acme\"\n"),
    )
    .unwrap();
    act(cx, window, |window, cx| {
        window.click("connections-retry", cx)
    });
    settle(cx, window, "both mistakes", |window, _| {
        let said = label(window, "connections-skipped");
        said.starts_with("2 entries cannot be read. The first:\nconnections.toml, line ")
            && said.contains("`shop`")
    })
    .await;

    std::fs::write(saved.store.path(), &whole).unwrap();
    act(cx, window, |window, cx| {
        window.click("connections-retry", cx)
    });
    settle(cx, window, "both rows", |window, _| {
        window.try_find(row(1)).is_some() && !shows(window, "connections-skipped")
    })
    .await;
}

/// Cancel while the server has the connection and says nothing closes it at once.
#[gpui_kit::test]
async fn cancel_closes_a_connection_on_its_way(cx: &mut TestAppContext) {
    use std::io::Read as _;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let (came, went) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (coming, going) = (came.clone(), went.clone());
    std::thread::spawn(move || {
        for client in silent.incoming() {
            let Ok(mut client) = client else { return };
            coming.fetch_add(1, Ordering::SeqCst);
            let going = going.clone();
            std::thread::spawn(move || {
                let mut heard = [0; 1024];
                while client.read(&mut heard).is_ok_and(|bytes| bytes > 0) {}
                going.fetch_add(1, Ordering::SeqCst);
            });
        }
    });
    let saved = store(&[("quiet", &format!("postgres://qd@127.0.0.1:{port}/qd_test"))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, "select 1", cx);
        keys(window, &["cmd-enter"], cx);
    });
    settle(cx, window, "a connection", |_, _| {
        came.load(Ordering::SeqCst) > 0
    })
    .await;
    pause(cx).await;
    assert_eq!(went.load(Ordering::SeqCst), 0, "it waits for the server");
    act(cx, window, |window, cx| window.click("cancel", cx));
    settle(cx, window, "every connection closed", |_, _| {
        went.load(Ordering::SeqCst) == came.load(Ordering::SeqCst)
    })
    .await;
}
