//! Environments and the read-only flag in the window: the Environments dialog, the Environment and
//! Read-only fields of the connection dialog, the marks in the sidebar, toolbar, tabs and status
//! bar, and what a session takes from them. SQLite files in the temp directory; one test needs the
//! PostgreSQL of `docker/compose.yml`.

use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Action as _, TestAppContext, px};
use qd_core::ConnectionConfig;
use qd_desktop::ShowSettings;
use qd_store::{
    AddOptions, Environment, EnvironmentColor, EnvironmentId, Prompt, Safety, SavedConnection,
};

#[allow(dead_code)]
mod common;

use common::*;

fn production() -> EnvironmentId {
    Environment::built_in()[0].id
}

fn staging() -> EnvironmentId {
    Environment::built_in()[1].id
}

fn sqlite_url(name: &str) -> String {
    format!("sqlite://{}", sqlite_file(name).display())
}

/// Adds a connection with an environment and the read-only flag.
fn add(saved: &Saved, name: &str, url: &str, environment: Option<EnvironmentId>, read_only: bool) {
    let (config, _) = ConnectionConfig::from_url(url).unwrap();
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
}

fn environments(saved: &Saved) -> Vec<Environment> {
    saved.store.list().unwrap().environments
}

fn connection(saved: &Saved, name: &str) -> SavedConnection {
    saved
        .list()
        .into_iter()
        .find(|saved| saved.name == name)
        .unwrap()
}

/// Settings… of the app menu, then its Environments page.
async fn open_environments(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle) {
    act(cx, window, |window, cx| {
        window.dispatch_action(ShowSettings.boxed_clone(), cx)
    });
    act(cx, window, |window, cx| {
        window.click(("settings-page", 3usize), cx)
    });
    settle(cx, window, "the environments", |window, _| {
        window.try_find(("environment", 0usize)).is_some()
    })
    .await;
}

async fn file_says(
    cx: &mut TestAppContext,
    saved: &Saved,
    what: &str,
    done: impl Fn(&Saved) -> bool,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !done(saved) {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        pause(cx).await;
    }
}

fn environment_row(ix: usize) -> (&'static str, usize) {
    ("environment", ix)
}

#[gpui_kit::test]
async fn the_environments_page_writes_each_change(cx: &mut TestAppContext) {
    let saved = store(&[]);
    add(
        &saved,
        "shop",
        &sqlite_url("shop.sqlite"),
        Some(staging()),
        false,
    );
    let window = open(cx, &saved);
    open_environments(cx, window).await;
    act(cx, window, |window, cx| {
        let rows: Vec<_> = (0..3)
            .map(|ix| label(window, environment_row(ix)))
            .collect();
        assert_eq!(rows, ["Production", "Staging", "Development"]);
        assert!(window.try_find(environment_row(3)).is_none());
        let counts: Vec<_> = (0..3)
            .map(|ix| {
                window
                    .find(environment_row(ix))
                    .description()
                    .map(str::to_owned)
            })
            .collect();
        assert_eq!(
            counts,
            [Some("0".into()), Some("1".into()), Some("0".into())]
        );
        assert_eq!(window.find(environment_row(0)).selected(), Some(true));
        assert_eq!(window.find("safety-manual-commit").checked(), Some(true));
        window.click(environment_row(1), cx);
        window.render_frame(cx);
        assert_eq!(window.find(environment_row(1)).selected(), Some(true));
        assert_eq!(window.find("safety-confirm").checked(), Some(true));
        assert_eq!(window.find("safety-read-only").checked(), Some(false));
        assert_eq!(window.find("safety-manual-commit").checked(), Some(false));
        assert_eq!(label(window, "timeout-close"), "15 min");
        assert_eq!(label(window, "timeout-rollback"), "15 min");
        assert_eq!(
            window.find(("environment-color", 2usize)).selected(),
            Some(true)
        );
        window.click("safety-manual-commit", cx);
        window.click(("environment-color", 5usize), cx);
    });
    file_says(cx, &saved, "manual commit and blue", |saved| {
        let staging = &environments(saved)[1];
        staging.safety.manual_commit && staging.color == EnvironmentColor::Blue
    })
    .await;

    act(cx, window, |window, cx| {
        window.click("timeout-close", cx);
        window.render_frame(cx);
        assert!(shows(window, "timeout-menu"));
        let checked: Vec<_> = (0..7usize)
            .map(|ix| window.find(("timeout-option", ix)).selected() == Some(true))
            .collect();
        assert_eq!(checked, [false, false, false, true, false, false, false]);
        assert_eq!(label(window, ("timeout-option", 6usize)), "Never");
        window.click(("timeout-option", 6usize), cx);
        window.render_frame(cx);
        assert!(!shows(window, "timeout-menu"));
        assert_eq!(label(window, "timeout-close"), "Never");
    });
    file_says(cx, &saved, "Never", |saved| {
        environments(saved)[1].safety.idle_close.is_none()
    })
    .await;
    let text = std::fs::read_to_string(saved.store.path()).unwrap();
    assert!(text.contains("idle_close = \"never\""), "{text}");
    assert!(text.contains("idle_rollback = \"15m\""), "{text}");

    // Leaving a field writes it too; the test window sends no blur, so Done (`Enter`) and a
    // click on a row stand for it.
    act(cx, window, |window, cx| {
        fill(window, "environment-label", "TOOLONG99", cx);
        keys(window, &["enter"], cx);
    });
    act(cx, window, |window, cx| {
        assert!(
            shows(window, "settings-dialog"),
            "Done waits for a good label"
        );
        assert_eq!(
            label(window, "environment-label-problem"),
            "The environment label must be at most 8 characters long."
        );
        window.click(environment_row(0), cx);
        window.render_frame(cx);
        assert_eq!(
            window.find(environment_row(1)).selected(),
            Some(true),
            "it stays"
        );
    });
    pause(cx).await;
    assert_eq!(environments(&saved)[1].label, "Stage");

    // The reason goes while typing: if it went on the press that leaves the field, Done would
    // move up under the pointer before the release.
    act(cx, window, |window, cx| {
        fill(window, "environment-label", "QA", cx)
    });
    act(cx, window, |window, cx| {
        assert!(window.try_find("environment-label-problem").is_none());
        window.click(environment_row(1), cx);
    });
    file_says(cx, &saved, "the label QA", |saved| {
        environments(saved)[1].label == "QA"
    })
    .await;
    act(cx, window, |window, cx| {
        fill(window, "environment-name", "production", cx);
        window.click("settings-done", cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "environment-name-problem"),
            "An environment named `production` already exists."
        );
    });
    act(cx, window, |window, cx| {
        assert!(
            shows(window, "settings-dialog"),
            "Done waits for a good name"
        );
        fill(window, "environment-name", "Productio", cx);
    });
    act(cx, window, |window, cx| {
        assert!(window.try_find("environment-name-problem").is_none());
        fill(window, "environment-name", "production", cx);
    });
    act(cx, window, |window, cx| {
        assert!(
            window.try_find("environment-name-problem").is_none(),
            "typing does not bring a reason back; leaving the field does"
        );
        keys(window, &["escape"], cx);
    });
    act(cx, window, |window, _| {
        assert!(!shows(window, "settings-dialog"));
    });
    pause(cx).await;
    let names: Vec<_> = environments(&saved).into_iter().map(|e| e.name).collect();
    assert_eq!(names, ["Production", "Staging", "Development"]);
}

#[gpui_kit::test]
async fn plus_adds_and_minus_deletes_an_unused_environment(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let window = open(cx, &saved);
    open_environments(cx, window).await;
    act(cx, window, |window, _| {
        for (id, text) in [("add-environment", "Add"), ("remove-environment", "Remove")] {
            let found = window.find(id);
            assert_eq!(
                found.label(),
                Some(text),
                "the button says what it does (15)"
            );
            assert_eq!(f32::from(found.bounds().size.height), 24.);
            assert!(f32::from(found.bounds().size.width) > 24.);
        }
    });
    act(cx, window, |window, cx| window.click("add-environment", cx));
    file_says(cx, &saved, "a fourth environment", |saved| {
        environments(saved).len() == 4
    })
    .await;
    let added = environments(&saved).remove(3);
    assert_eq!(added.name, "New Environment");
    assert_eq!(added.label, "New");
    assert_eq!(added.color, EnvironmentColor::Gray);
    assert!(!added.read_only);
    assert_eq!(added.safety, Safety::NO_ENVIRONMENT);
    act(cx, window, |window, cx| {
        assert_eq!(label(window, environment_row(3)), "New Environment");
        assert_eq!(window.find(environment_row(3)).selected(), Some(true));
        assert_eq!(label(window, "timeout-close"), "2 min");
        assert_eq!(label(window, "timeout-rollback"), "5 min");
        window.click("add-environment", cx);
    });
    file_says(cx, &saved, "a fifth environment", |saved| {
        environments(saved).len() == 5
    })
    .await;
    assert_eq!(environments(&saved)[4].name, "New Environment 2");

    act(cx, window, |window, cx| {
        window.click("remove-environment", cx)
    });
    act(cx, window, |window, _| {
        assert!(
            !shows(window, "delete-environment-dialog"),
            "unused: no question"
        );
        assert_eq!(window.find(environment_row(3)).selected(), Some(true));
        assert!(window.try_find(environment_row(4)).is_none());
    });
    file_says(cx, &saved, "four environments", |saved| {
        environments(saved).len() == 4
    })
    .await;
    assert_eq!(environments(&saved)[3].name, "New Environment");
}

#[gpui_kit::test]
async fn a_timeout_written_by_hand_shows_as_it_reads(cx: &mut TestAppContext) {
    let saved = store(&[]);
    saved
        .store
        .add_environment(&Environment {
            id: EnvironmentId::new(),
            name: "UAT".into(),
            label: "UAT".into(),
            color: EnvironmentColor::Purple,
            read_only: false,
            safety: Safety {
                idle_close: Some(Duration::from_secs(420)),
                idle_rollback: Some(Duration::from_secs(90)),
                ..Safety::NO_ENVIRONMENT
            },
        })
        .unwrap();
    let window = open(cx, &saved);
    open_environments(cx, window).await;
    act(cx, window, |window, cx| {
        window.click(environment_row(3), cx);
        window.render_frame(cx);
        assert_eq!(label(window, "timeout-close"), "7 min");
        assert_eq!(label(window, "timeout-rollback"), "90 sec");
        window.click("timeout-close", cx);
        window.render_frame(cx);
        assert!((0..7usize).all(|ix| window.find(("timeout-option", ix)).selected() != Some(true)));
    });
}

#[gpui_kit::test]
async fn deleting_an_environment_in_use_asks_first(cx: &mut TestAppContext) {
    let saved = store(&[]);
    add(
        &saved,
        "orders",
        &sqlite_url("orders.sqlite"),
        Some(production()),
        true,
    );
    add(
        &saved,
        "billing",
        &sqlite_url("billing.sqlite"),
        Some(production()),
        false,
    );
    let window = open(cx, &saved);
    settle(cx, window, "the rows", |window, _| {
        window.try_find(row(1)).is_some()
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, ("node-icon", 1usize)), "Red");
    });
    open_environments(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(window.find(environment_row(0)).description(), Some("2"));
        window.click("remove-environment", cx);
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "delete-environment-dialog"));
        assert_eq!(
            label(window, "delete-environment-explanation"),
            "2 connections use it: orders, billing. They keep their Read-only setting but lose \
             the label and color. querydo still asks before dangerous statements on them."
        );
        opens_on(
            window,
            "delete-environment-dialog",
            "delete-environment-cancel",
            &["delete-environment-confirm"],
        );
        assert!(!has_title_icon(window, "delete-environment-dialog"));
        assert!(!has_title_icon(window, "settings-dialog"));
        window.press("tab", cx);
        assert_eq!(
            window
                .within("delete-environment-dialog")
                .find("delete-environment-confirm")
                .focused(),
            Some(true),
            "Tab stays in the question"
        );
        window.press("tab", cx);
        keys(window, &["enter"], cx);
    });
    act(cx, window, |window, cx| {
        assert!(
            !shows(window, "delete-environment-dialog"),
            "Enter is Cancel"
        );
        assert!(shows(window, "settings-dialog"));
        window.click("remove-environment", cx);
        window.render_frame(cx);
        window.click("delete-environment-confirm", cx);
    });
    file_says(cx, &saved, "Production gone", |saved| {
        environments(saved).len() == 2
    })
    .await;
    let orders = connection(&saved, "orders");
    assert_eq!(orders.environment, None);
    assert!(orders.read_only, "the flag stays");
    assert_eq!(connection(&saved, "billing").environment, None);
    act(cx, window, |window, cx| {
        assert_eq!(label(window, environment_row(0)), "Staging");
        keys(window, &["escape"], cx);
    });
    settle(cx, window, "the colors to go", |window, _| {
        !shows(window, "settings-dialog") && label(window, ("node-icon", 1usize)).is_empty()
    })
    .await;
    act(cx, window, |window, _| {
        assert!(window.try_find(("read-only", 1usize)).is_some());
        assert!(window.try_find(("read-only", 0usize)).is_none());
    });
}

#[gpui_kit::test]
async fn the_connection_dialog_sets_the_environment_and_read_only(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let file = sqlite_file("new.sqlite");
    let window = open(cx, &saved);
    settle(cx, window, "the first-run button", |window, _| {
        shows(window, "new-connection")
    })
    .await;
    act(cx, window, |window, cx| window.click("new-connection", cx));
    act(cx, window, |window, cx| {
        pick_type(window, "type-sqlite", cx);
        fill(window, "field-name", "new", cx);
        fill(window, "field-file", &file.display().to_string(), cx);
        assert_eq!(label(window, "field-environment"), "None");
        assert_eq!(window.find("field-read-only").checked(), Some(false));
        window.click("field-environment", cx);
        window.render_frame(cx);
        assert!(shows(window, "environment-menu"));
        assert_eq!(window.find("environment-none").selected(), Some(true));
        let choices: Vec<_> = (0..3usize)
            .map(|ix| label(window, ("environment-choice", ix)))
            .collect();
        assert_eq!(choices, ["Production", "Staging", "Development"]);
        assert_eq!(label(window, "environment-manage"), "Manage Environments…");
        window.click(("environment-choice", 0usize), cx);
        window.render_frame(cx);
        assert!(!shows(window, "environment-menu"));
        assert_eq!(label(window, "field-environment"), "Production");
        assert_eq!(
            window.find("field-read-only").checked(),
            Some(true),
            "Production's default"
        );
        window.click("field-read-only", cx);
        window.render_frame(cx);
        assert_eq!(window.find("field-read-only").checked(), Some(false));
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    let new = connection(&saved, "new");
    assert_eq!(new.environment, Some(production()));
    assert!(!new.read_only);

    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-edit", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "field-environment"), "Production");
        assert_eq!(window.find("field-read-only").checked(), Some(false));
        window.click("field-environment", cx);
        window.render_frame(cx);
        window.click(("environment-choice", 1usize), cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("field-read-only").checked(),
            Some(false),
            "Staging's default"
        );
        window.click("field-read-only", cx);
        window.click("field-environment", cx);
        window.render_frame(cx);
        window.click("environment-none", cx);
        window.render_frame(cx);
        assert_eq!(label(window, "field-environment"), "None");
        assert_eq!(
            window.find("field-read-only").checked(),
            Some(true),
            "None keeps it"
        );
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    let new = connection(&saved, "new");
    assert_eq!(new.environment, None);
    assert!(new.read_only);
}

/// The Read-only switch starts at the left of its column, as the fields above it do; its hint under
/// it must not pull it to the middle.
#[gpui_kit::test]
async fn the_read_only_switch_lines_up_with_the_fields(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    settle(cx, window, "the first-run button", |window, _| {
        shows(window, "new-connection")
    })
    .await;
    act(cx, window, |window, cx| window.click("new-connection", cx));
    act(cx, window, |window, _| {
        let left = window.find("field-name").bounds().origin.x;
        let switch = window.find("field-read-only").bounds();
        assert_eq!(
            (switch.origin.x, switch.size.width),
            (left, px(30.)),
            "as wide as its track, from the left of the column"
        );
        assert_eq!(window.find("field-environment").bounds().origin.x, left);
    });
}

#[gpui_kit::test]
async fn manage_opens_the_environments_over_the_connection_dialog(cx: &mut TestAppContext) {
    let saved = store(&[]);
    add(
        &saved,
        "orders",
        &sqlite_url("orders.sqlite"),
        Some(staging()),
        false,
    );
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-edit", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "field-environment"), "Staging");
        window.click("manage-environments", cx);
    });
    settle(cx, window, "the environments", |window, _| {
        window.try_find(environment_row(1)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        assert!(shows(window, "connection-dialog"), "it stays under");
        assert!(
            window.try_find("settings-about").is_none(),
            "no About row in Settings"
        );
        assert_eq!(
            window.find(environment_row(1)).selected(),
            Some(true),
            "on Staging"
        );
        window.click("remove-environment", cx);
        window.render_frame(cx);
        window.click("delete-environment-confirm", cx);
    });
    file_says(cx, &saved, "Staging gone", |saved| {
        environments(saved).len() == 2
    })
    .await;
    act(cx, window, |window, cx| window.click("settings-done", cx));
    act(cx, window, |window, cx| {
        assert!(!shows(window, "settings-dialog"));
        assert!(shows(window, "connection-dialog"));
        assert_eq!(label(window, "field-environment"), "None");
        window.click("field-environment", cx);
        window.render_frame(cx);
        let choices: Vec<_> = (0..2usize)
            .map(|ix| label(window, ("environment-choice", ix)))
            .collect();
        assert_eq!(choices, ["Production", "Development"]);
        window.click("environment-manage", cx);
    });
    settle(cx, window, "the environments again", |window, _| {
        shows(window, "settings-dialog")
    })
    .await;
    act(cx, window, |window, cx| {
        keys(window, &["escape"], cx);
    });
    act(cx, window, |window, cx| {
        assert!(!shows(window, "settings-dialog"));
        assert!(
            shows(window, "connection-dialog"),
            "Esc closes only the top dialog"
        );
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    assert_eq!(connection(&saved, "orders").environment, None);
}

#[gpui_kit::test]
async fn the_window_marks_the_environment_and_the_read_only_flag(cx: &mut TestAppContext) {
    let saved = store(&[]);
    add(
        &saved,
        "orders",
        &sqlite_url("orders.sqlite"),
        Some(production()),
        true,
    );
    add(
        &saved,
        "scratch",
        &sqlite_url("scratch.sqlite"),
        None,
        false,
    );
    let window = open(cx, &saved);
    settle(cx, window, "the rows", |window, _| {
        window.try_find(row(1)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, row(0)), "orders");
        assert_eq!(label(window, ("node-icon", 0usize)), "Red");
        assert!(window.try_find(("read-only", 0usize)).is_some());
        assert_eq!(label(window, ("node-icon", 1usize)), "");
        assert!(window.try_find(("read-only", 1usize)).is_none());
        window.double_click(row(0), cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(groups(window), ["orders", "No Connection"]);
        assert_eq!(label(window, ("tab-group-color", 0usize)), "Red");
        assert_eq!(label(window, "toolbar-environment"), "Prod");
        assert!(shows(window, "toolbar-read-only"));
        assert_eq!(label(window, "status-environment"), "Red");
        assert_eq!(label(window, "status-read-only"), "Read-only");
        window.double_click(row(1), cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(groups(window), ["orders", "scratch", "No Connection"]);
        assert_eq!(open_group(window), "scratch");
        assert_eq!(
            label(window, ("tab-group-color", 1usize)),
            "Gray",
            "no environment: a gray label"
        );
        assert_eq!(label(window, ("tab-group-color", 0usize)), "Red");
        assert!(window.try_find("toolbar-environment").is_none());
        assert!(window.try_find("toolbar-read-only").is_none());
        assert!(window.try_find("status-environment").is_none());
        assert!(window.try_find("status-read-only").is_none());
    });
}

#[gpui_kit::test]
async fn saving_a_connection_closes_the_sessions_of_its_tabs(cx: &mut TestAppContext) {
    let saved = store(&[("shop", &sqlite_url("shop.sqlite"))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, "create table t(x int);", cx);
        keys(window, &["cmd-enter"], cx);
    });
    run_ended(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "status-session"), "Connected");
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-edit", cx);
    });
    act(cx, window, |window, cx| {
        window.click("field-read-only", cx);
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    settle(cx, window, "the session to close", |window, _| {
        label(window, "status-session") == "Not connected"
    })
    .await;
    act(cx, window, |window, cx| {
        window.click("messages-tab", cx);
        window.render_frame(cx);
        let lines = message_lines(window);
        assert_eq!(
            lines.last().map(String::as_str),
            Some("Settings of shop changed. The next run opens a new session."),
            "{lines:?}"
        );
        keys(window, &["cmd-a"], cx);
        type_text(window, "insert into t values (1);", cx);
        keys(window, &["cmd-enter"], cx);
    });
    run_ended(cx, window).await;
    act(cx, window, |window, cx| {
        window.click("messages-tab", cx);
        window.render_frame(cx);
        let lines = message_lines(window);
        let connected = message_line(window, "Connected to shop.");
        assert_eq!(
            lines[connected..],
            [
                "Connected to shop. The session is read-only.",
                "insert into t values (1) Not run"
            ]
        );
        assert!(
            label(window, "messages-notice")
                .starts_with("Read-only connection: querydo runs only statements that read."),
            "{}",
            label(window, "messages-notice")
        );
        assert_eq!(label(window, "status-read-only"), "Read-only");
    });
}

#[gpui_kit::test]
async fn a_running_tab_closes_its_session_when_the_run_ends(cx: &mut TestAppContext) {
    let (saved, _, _) = saved_with_password("pg", &postgres_url());
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, "select pg_sleep(3);", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "status-session", "Connected").await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-edit", cx);
    });
    act(cx, window, |window, cx| {
        window.click("field-read-only", cx);
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    act(cx, window, |window, _| {
        assert_eq!(window.find("run").disabled(), Some(true), "still running");
        assert_eq!(label(window, "status-session"), "Connected");
    });
    run_ended(cx, window).await;
    settle(cx, window, "the session to close", |window, _| {
        label(window, "status-session") == "Not connected"
    })
    .await;
    assert!(connection(&saved, "pg").read_only);
}

#[gpui_kit::test]
async fn a_session_takes_the_safety_of_its_environment(cx: &mut TestAppContext) {
    let url = sqlite_url("big.sqlite");
    build(
        &url,
        "create table t(x integer);
         with recursive n(x) as (select 1 union all select x + 1 from n where x < 5000)
         insert into t select x from n;",
    );
    let quick = Environment {
        id: EnvironmentId::new(),
        name: "Quick".into(),
        label: "Quick".into(),
        color: EnvironmentColor::Teal,
        read_only: false,
        safety: Safety {
            confirm: true,
            manual_commit: true,
            idle_close: Some(Duration::from_secs(1)),
            idle_rollback: Some(Duration::from_secs(3600)),
        },
    };
    let saved = store(&[]);
    saved.store.add_environment(&quick).unwrap();
    add(&saved, "big", &url, Some(quick.id), false);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, "select * from t;", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "200 rows").await;
    let text = label_starting(cx, window, "result-message", "Closed after").await;
    assert_eq!(
        text,
        "Closed after 1 second without scrolling, so the server can free the query. The 200 \
         loaded rows stay here."
    );

    // The environment asks before a dangerous statement, and its tabs commit by hand: nothing is
    // kept until Commit.
    act(cx, window, |window, _| {
        assert_eq!(label(window, "status-mode"), "Manual commit")
    });
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "create table u(x int);\ndelete from t;", cx);
        keys(window, &["cmd-shift-enter"], cx);
    });
    run_anyway(cx, window).await;
    summary_starting(cx, window, "2 of 2 statements ran").await;
    run_ended(cx, window).await;
    label_starting(
        cx,
        window,
        "status-transaction",
        "Transaction open · 3 statements",
    )
    .await;
    act(cx, window, |window, cx| window.click("status-commit", cx));
    label_starting(cx, window, "status-transaction", "No open transaction").await;
    build(&url, "insert into u values (1);");
}
