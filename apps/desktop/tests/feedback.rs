//! What tells what is going on: toasts, the tooltips of the buttons with only an icon, the splitter
//! by the sidebar.

use std::time::{Duration, Instant};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, ElementId, Modifiers, TestAppContext, Window, point, px};

#[allow(dead_code)]
mod common;

use common::*;

/// A SQLite tab whose result has two rows.
async fn grid(cx: &mut TestAppContext) -> AnyWindowHandle {
    let file = sqlite_file("toast.sqlite");
    let saved = store(&[("scratch", &format!("sqlite://{}", file.display()))]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, "select 1 as a, 2 as b union all select 3, 4;", cx);
        keys(window, &["cmd-enter"], cx);
    });
    label_starting(cx, window, "result-rows", "2 rows").await;
    window
}

fn later(cx: &mut TestAppContext, seconds: f32) {
    cx.executor()
        .advance_clock(Duration::from_secs_f32(seconds));
}

fn toast(window: &Window) -> Option<String> {
    window
        .try_find("toast")
        .filter(|found| found.visible())
        .map(|found| found.label().unwrap_or_default().to_owned())
}

/// Waits in real time for the engine, as `settle` does, for a toast that starts with `start`.
async fn toast_starting(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str) -> String {
    cx.executor().allow_parking();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let mut shown = None;
        let mut log = Vec::new();
        act(cx, window, |window, _| {
            shown = toast(window);
            log = message_lines(window);
        });
        if let Some(text) = shown.as_ref().filter(|text| text.starts_with(start)) {
            return text.clone();
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for a toast {start:?}: {shown:?}, Messages {log:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
        cx.executor().timer(Duration::from_millis(10)).await;
    }
}

/// Ok goes after 4 seconds from when it shows, and stays while the pointer is over it. The
/// words follow what Copy took; a new toast takes the place of the last.
#[gpui_kit::test]
async fn a_copy_in_the_grid_says_so_and_goes_after_4_seconds(cx: &mut TestAppContext) {
    let window = grid(cx).await;
    act(cx, window, |window, cx| window.click(cell(0, 1), cx));
    act(cx, window, |window, cx| keys(window, &["cmd-c"], cx));
    act(cx, window, |window, _| {
        assert_eq!(toast(window).as_deref(), Some("Copied 1 cell."));
    });
    later(cx, 3.);
    act(cx, window, |window, _| assert!(toast(window).is_some()));
    later(cx, 1.5);
    act(cx, window, |window, _| assert_eq!(toast(window), None));

    act(cx, window, |window, cx| keys(window, &["cmd-c"], cx));
    act(cx, window, |window, cx| window.hover("toast", cx));
    later(cx, 6.);
    act(cx, window, |window, _| {
        assert!(toast(window).is_some(), "held while the pointer is over it")
    });
    act(cx, window, |window, cx| window.hover("new-tab", cx));
    later(cx, 3.);
    act(cx, window, |window, _| {
        assert!(toast(window).is_some(), "4 seconds again from leaving")
    });
    later(cx, 1.5);
    act(cx, window, |window, _| assert_eq!(toast(window), None));

    act(cx, window, |window, cx| window.click(cell(0, 0), cx));
    act(cx, window, |window, cx| keys(window, &["cmd-c"], cx));
    act(cx, window, |window, _| {
        assert_eq!(toast(window).as_deref(), Some("Copied 1 row."));
    });
    act(cx, window, |window, cx| {
        window.click_with_modifiers(cell(1, 0), Modifiers::shift(), cx)
    });
    act(cx, window, |window, cx| keys(window, &["cmd-c"], cx));
    act(cx, window, |window, _| {
        assert_eq!(toast(window).as_deref(), Some("Copied 2 rows."));
        assert_eq!(window.find_all("toast").len(), 1, "one at a time");
    });
    act(cx, window, |window, cx| window.click("toast-close", cx));
    act(cx, window, |window, _| assert_eq!(toast(window), None));
}

/// While a dialog is open, a toast from elsewhere waits; it shows once the dialog closes.
#[gpui_kit::test]
async fn a_toast_waits_while_a_dialog_is_open(cx: &mut TestAppContext) {
    let window = grid(cx).await;
    act(cx, window, |window, cx| window.click(cell(0, 1), cx));
    act(cx, window, |window, cx| keys(window, &["cmd-c"], cx));
    act(cx, window, |window, cx| {
        assert!(toast(window).is_some());
        keys(window, &["cmd-y"], cx);
    });
    act(cx, window, |window, _| {
        assert!(shows(window, "history-dialog"));
        assert_eq!(toast(window), None, "it waits under History");
    });
    act(cx, window, |window, cx| keys(window, &["escape"], cx));
    act(cx, window, |window, _| {
        assert!(!shows(window, "history-dialog"));
        assert_eq!(toast(window).as_deref(), Some("Copied 1 cell."));
    });
}

/// A run that ends in a tab that is not shown says so, with Show Tab; an error stays until
/// closed. One that ends while a dialog is open waits for the dialog to close.
#[gpui_kit::test]
async fn a_run_that_ends_in_a_tab_not_shown_says_so(cx: &mut TestAppContext) {
    let (saved, _, _) = saved_with_password("pg", &postgres_url());
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    // A double click opens Query 2 on the connection, in its group before the draft the window
    // opened with.
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, "select pg_sleep(0.5), 1 as n;", cx);
        keys(window, &["cmd-enter"], cx);
    });
    act(cx, window, |window, cx| keys(window, &["cmd-t"], cx));
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["Query 2", "Query 3"]);
        assert_eq!(active_tab(window), 1);
    });
    let finished = toast_starting(cx, window, "Query 2 finished in ").await;
    assert!(finished.ends_with(": 1 row."), "{finished}");
    act(cx, window, |window, cx| window.click("toast-action", cx));
    act(cx, window, |window, _| {
        assert_eq!(active_tab(window), 0, "Show Tab");
        assert_eq!(toast(window), None);
    });

    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select 1 / 0 from pg_sleep(0.5);", cx);
        keys(window, &["cmd-enter"], cx);
    });
    act(cx, window, |window, cx| keys(window, &["cmd-2"], cx));
    let failed = toast_starting(cx, window, "Query 2 failed: ").await;
    assert!(failed.contains("division by zero"), "{failed}");
    later(cx, 10.);
    act(cx, window, |window, _| {
        assert!(toast(window).is_some(), "an error stays");
    });
    act(cx, window, |window, cx| window.click("toast-close", cx));
    act(cx, window, |window, _| assert_eq!(toast(window), None));

    // The run ends under History: the toast waits for it.
    act(cx, window, |window, cx| keys(window, &["cmd-1"], cx));
    let mut query = None;
    act(cx, window, |window, cx| {
        query = main_window(window, cx).read(cx).active_query().cloned();
        keys(window, &["cmd-a"], cx);
        type_text(window, "select pg_sleep(0.5), 2 as n;", cx);
        keys(window, &["cmd-enter"], cx);
    });
    let query = query.expect("Query 2");
    act(cx, window, |window, cx| {
        keys(window, &["cmd-2", "cmd-y"], cx)
    });
    act(cx, window, |window, _| {
        assert!(shows(window, "history-dialog"))
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        pause(cx).await;
        if !cx.update(|cx| query.read(cx).is_running()) {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for the run");
    }
    act(cx, window, |window, _| {
        assert_eq!(toast(window), None, "it waits under History");
    });
    act(cx, window, |window, cx| keys(window, &["escape"], cx));
    act(cx, window, |window, _| {
        let shown = toast(window).unwrap_or_default();
        assert!(shown.starts_with("Query 2 finished in "), "{shown}");
    });
}

fn tooltip(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    over: ElementId,
    tip: ElementId,
) -> String {
    act(cx, window, |window, cx| window.hover(over, cx));
    later(cx, 1.);
    let mut said = String::new();
    act(cx, window, |window, _| said = label(window, tip));
    said
}

/// Every button with only an icon says its name, and its keys when it has some.
#[gpui_kit::test]
async fn the_buttons_with_only_an_icon_have_a_tooltip(cx: &mut TestAppContext) {
    let window = open(
        cx,
        &store(&[("scratch", "sqlite:///tmp/qd-desktop-scratch.db")]),
    );
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    let tips: [(&str, &str, String); 5] = [
        (
            "toggle-sidebar",
            "toggle-sidebar-tooltip",
            "Hide Sidebar".to_owned(),
        ),
        (
            "history",
            "history-tooltip",
            format!("History {}", shown_key("cmd-y")),
        ),
        (
            "new-tab",
            "new-tab-tooltip",
            format!("New Query Tab {}", shown_key("cmd-t")),
        ),
        (
            "filter-tree",
            "filter-tree-tooltip",
            format!("Filter {}", shown_key("cmd-f")),
        ),
        (
            "new-connection-icon",
            "new-connection-tooltip",
            format!("New Connection {}", shown_key("cmd-n")),
        ),
    ];
    for (button, tip, says) in tips {
        assert_eq!(
            tooltip(cx, window, button.into(), tip.into()),
            says,
            "{button}"
        );
    }
    assert_eq!(
        tooltip(
            cx,
            window,
            ("close-tab", 0usize).into(),
            ("close-tab-tooltip", 0usize).into()
        ),
        format!("Close Tab {}", shown_key("cmd-w"))
    );
    act(cx, window, |window, cx| keys(window, &["cmd-t"], cx));
    assert_eq!(
        tooltip(
            cx,
            window,
            ("close-tab", 0usize).into(),
            ("close-tab-tooltip", 0usize).into()
        ),
        "Close Tab",
        "⌘W closes the tab in front, not this one"
    );
}

/// Run, Run Script and Cancel carry their keys on the button on macOS; on Linux, where the keys
/// read in words, in a tooltip with the name.
#[gpui_kit::test]
async fn the_run_buttons_show_their_keys(cx: &mut TestAppContext) {
    let window = open(
        cx,
        &store(&[("scratch", "sqlite:///tmp/qd-desktop-scratch.db")]),
    );
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    let buttons = [
        ("run", "Run", "cmd-enter"),
        ("run-script", "Run Script", "cmd-shift-enter"),
        ("cancel", "Cancel", "cmd-."),
    ];
    for (button, name, key) in buttons {
        let tip = ElementId::Name(format!("{button}-tooltip").into());
        if cfg!(target_os = "linux") {
            assert_eq!(
                tooltip(cx, window, button.into(), tip),
                format!("{name} {}", shown_key(key)),
                "{button}"
            );
        } else {
            act(cx, window, |window, _| {
                assert!(
                    window
                        .try_find(ElementId::Name(format!("{button}-tip").into()))
                        .is_none(),
                    "{button} has its key on the button"
                );
            });
        }
    }
}

/// The splitter by the sidebar drags it wider or narrower, between 180 and 480.
#[gpui_kit::test]
async fn the_splitter_resizes_the_sidebar(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    let width = |window: &Window| f32::from(window.find("sidebar").bounds().size.width);
    let mut start = 0.;
    act(cx, window, |window, cx| {
        start = width(window);
        let grab = window.find("sidebar-splitter").bounds().center();
        assert_eq!(
            f32::from(window.find("sidebar-splitter").bounds().size.width),
            6.
        );
        window.drag(grab, point(grab.x + px(100.), grab.y), cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(width(window), start + 100.);
        let grab = window.find("sidebar-splitter").bounds().center();
        window.drag(grab, point(px(20.), grab.y), cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(width(window), 180.);
        let grab = window.find("sidebar-splitter").bounds().center();
        window.drag(grab, point(px(2000.), grab.y), cx);
    });
    act(cx, window, |window, _| assert_eq!(width(window), 480.));
}
