//! Click targets: everything clickable at least 24 × 24, buttons of the toolbar and of dialogs 28
//! high.

use std::time::Duration;

use gpui_kit::test::{TestAppContextExt as _, TestWindowExt as _};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, ElementId, Pixels, TestAppContext, Window,
    WindowBounds, WindowOptions, px, size,
};
use qd_core::ConnectionConfig;
use qd_desktop::tree::{Line, Row};
use qd_desktop::window::MainWindow;
use qd_store::{AddOptions, Environment, EnvironmentColor, EnvironmentId, Prompt, Safety};

#[allow(dead_code)]
mod common;

use common::*;

fn size_of(window: &Window, id: impl Into<ElementId>) -> (f32, f32) {
    let bounds = window.find(id).bounds();
    (f32::from(bounds.size.width), f32::from(bounds.size.height))
}

fn inside(outer: Bounds<Pixels>, inner: Bounds<Pixels>) -> bool {
    outer.contains(&inner.origin) && outer.contains(&inner.bottom_right())
}

#[gpui_kit::test]
async fn toolbar_and_tab_buttons_are_big_enough(cx: &mut TestAppContext) {
    let saved = store(&[("scratch", "sqlite:///tmp/qd-desktop-scratch.db")]);
    let window = open(cx, &saved);
    cx.wait_for(window, Duration::from_secs(5), |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    cx.update_window(window, |_, window, cx| {
        window.click("new-tab", cx);
        window.render_frame(cx);
        let toolbar: [ElementId; 6] = [
            "toggle-sidebar".into(),
            "connection".into(),
            "run".into(),
            "run-script".into(),
            "cancel".into(),
            "history".into(),
        ];
        for id in toolbar {
            let (width, height) = size_of(window, id.clone());
            assert_eq!(height, 28., "{id:?} is {width} x {height}");
            assert!(width >= 28., "{id:?} is {width} x {height}");
        }
        for id in [ElementId::from(("close-tab", 0usize)), "new-tab".into()] {
            assert_eq!(size_of(window, id.clone()), (24., 24.), "{id:?}");
        }
        // The tab's close button sits inside the 32 px bar.
        let bar = window.find(tab(0)).bounds();
        let close = window.find(("close-tab", 0usize)).bounds();
        assert!(bar.contains(&close.origin) && bar.contains(&close.bottom_right()));
    })
    .unwrap();
}

/// The connection picker keeps 280 × 28 whatever the tab's connection, so Run does not move. A long
/// name is cut; the environment and the lock stay whole.
#[gpui_kit::test]
async fn the_connection_picker_keeps_its_width(cx: &mut TestAppContext) {
    let saved = store(&[("db", "sqlite:///tmp/qd-desktop-scratch.db")]);
    let environment = Environment {
        id: EnvironmentId::new(),
        name: "Replica".into(),
        label: "REPLICA".into(),
        color: EnvironmentColor::Red,
        read_only: false,
        safety: Safety::NO_ENVIRONMENT,
    };
    saved.store.add_environment(&environment).unwrap();
    let (config, _) = ConnectionConfig::from_url("sqlite:///tmp/qd-desktop-keep.db").unwrap();
    let long = "reporting replica of the orders database in the second region";
    saved
        .store
        .add(
            long,
            &config,
            AddOptions {
                environment: Some(environment.id),
                read_only: true,
                ..AddOptions::default()
            },
            None,
            Prompt::Never,
        )
        .unwrap();
    let window = open(cx, &saved);
    cx.wait_for(window, Duration::from_secs(5), |window, _| {
        window.try_find(row(1)).is_some()
    })
    .await;
    cx.update_window(window, |_, window, cx| {
        let picker = |window: &Window| window.find("connection").bounds();
        let run_x = |window: &Window| f32::from(window.find("run").bounds().origin.x);
        assert_eq!(size_of(window, "connection"), (280., 28.), "no connection");
        let start = run_x(window);
        for name in ["db", long] {
            window.click("connection", cx);
            window.render_frame(cx);
            let list = window.find("connection-picker").bounds();
            assert_eq!(
                f32::from(list.size.width),
                280.,
                "the list lines up with the button"
            );
            assert_eq!(list.origin.x, picker(window).origin.x);
            let ix = (0..2usize)
                .find(|&ix| label(window, ("pick", ix)) == name)
                .unwrap();
            window.click(("pick", ix), cx);
            window.render_frame(cx);
            assert_eq!(label(window, "connection"), name);
            assert_eq!(size_of(window, "connection"), (280., 28.), "{name}");
            assert_eq!(run_x(window), start, "Run moved with {name}");
        }
        for id in ["toolbar-environment", "toolbar-read-only"] {
            let part = window.find(id).bounds();
            assert!(inside(picker(window), part), "{id} is cut");
            assert!(f32::from(part.size.width) >= 16., "{id} shrank");
        }
    })
    .unwrap();
}

fn open_at(cx: &mut TestAppContext, saved: &Saved, width: f32) -> AnyWindowHandle {
    start(cx, saved, None);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: Default::default(),
            size: size(px(width), px(600.)),
        })),
        ..Default::default()
    };
    cx.update(|cx| {
        gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| MainWindow::new(window, cx))
        })
    })
    .unwrap()
    .0
}

/// Below about 790 px the toolbar takes its room from the picker, so History and Cancel stay whole
/// in the narrowest window (720, `window_min_size`). On Linux the run buttons have their keys in
/// tooltips and the toolbar fits as it is.
#[gpui_kit::test]
async fn the_toolbar_fits_the_narrowest_window(cx: &mut TestAppContext) {
    let saved = store(&[("db", "sqlite:///tmp/qd-desktop-scratch.db")]);
    let window = open_at(cx, &saved, 720.);
    cx.wait_for(window, Duration::from_secs(5), |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let right = |window: &Window, id: &'static str| {
            let bounds = window.find(id).bounds();
            f32::from(bounds.origin.x + bounds.size.width)
        };
        let history = window.find("history").bounds();
        assert!(
            right(window, "history") <= 720.,
            "History is out of the window"
        );
        assert!(
            right(window, "cancel") + 8. <= f32::from(history.origin.x),
            "Cancel runs into History"
        );
        let (width, height) = size_of(window, "connection");
        if cfg!(target_os = "linux") {
            assert_eq!(
                width, 280.,
                "without key caps on Run, the picker needs no room"
            );
        } else {
            assert!((160. ..280.).contains(&width), "the picker is {width}");
        }
        assert_eq!(height, 28.);
    })
    .unwrap();
}

#[gpui_kit::test]
async fn the_picker_is_280_once_the_toolbar_has_room(cx: &mut TestAppContext) {
    let saved = store(&[("db", "sqlite:///tmp/qd-desktop-scratch.db")]);
    let window = open_at(cx, &saved, 800.);
    cx.wait_for(window, Duration::from_secs(5), |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(size_of(window, "connection"), (280., 28.));
    })
    .unwrap();
}

fn tree_rows(window: &Window, cx: &gpui_kit::App) -> Vec<Row> {
    main_window(window, cx)
        .read(cx)
        .sidebar()
        .read(cx)
        .rows()
        .to_vec()
}

/// The index of the first node row at `depth`.
fn node_at(rows: &[Row], depth: usize) -> usize {
    rows.iter()
        .position(|row| row.depth == depth && row.is_node())
        .unwrap_or_else(|| panic!("no node at depth {depth}"))
}

/// The sidebar's head buttons and the tree's arrows are 24 × 24 with 16 px icons, and each level of
/// the tree is 16 px further in.
#[gpui_kit::test]
async fn the_sidebar_head_and_the_tree_arrows_are_24(cx: &mut TestAppContext) {
    let path = sqlite_file("sizes-tree.db");
    build(
        &format!("sqlite://{}", path.display()),
        "create table if not exists orders (id integer primary key, amount numeric);",
    );
    let saved = store(&[("shop", &format!("sqlite://{}", path.display()))]);
    let window = open(cx, &saved);
    cx.wait_for(window, Duration::from_secs(5), |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    cx.update_window(window, |_, window, cx| {
        assert_eq!(size_of(window, "filter-tree"), (24., 24.));
        assert_eq!(size_of(window, "new-connection-icon"), (24., 24.));
        assert_eq!(size_of(window, ("tree-toggle", 0usize)), (24., 24.));
        assert_eq!(size_of(window, ("node-icon", 0usize)), (16., 16.));
        window.click(("tree-toggle", 0usize), cx);
        window.render_frame(cx);
    })
    .unwrap();
    settle(cx, window, "a table", |window, cx| {
        tree_rows(window, cx)
            .iter()
            .any(|row| row.depth == 2 && row.is_node())
    })
    .await;
    cx.update_window(window, |_, window, cx| {
        let rows = tree_rows(window, cx);
        let x = |window: &Window, ix: usize| {
            f32::from(window.find(("node-icon", ix)).bounds().origin.x)
        };
        let (top, first, second) = (0, node_at(&rows, 1), node_at(&rows, 2));
        assert_eq!(x(window, first) - x(window, top), 16.);
        assert_eq!(x(window, second) - x(window, first), 16.);
        assert_eq!(size_of(window, ("tree-toggle", first)), (24., 24.));
        assert_eq!(size_of(window, ("tree-row", first)).1, 24.);
    })
    .unwrap();
}

/// The Retry and Edit buttons under a connection that failed are 24 high.
#[gpui_kit::test]
async fn the_buttons_of_a_failed_node_are_24_high(cx: &mut TestAppContext) {
    let saved = store(&[("gone", "postgres://qd@127.0.0.1:1/qd")]);
    let window = open(cx, &saved);
    cx.wait_for(window, Duration::from_secs(5), |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    cx.update_window(window, |_, window, cx| {
        window.click(("tree-toggle", 0usize), cx);
        window.render_frame(cx);
    })
    .unwrap();
    settle(cx, window, "the error", |window, cx| {
        tree_rows(window, cx)
            .iter()
            .any(|row| matches!(row.line, Line::Error { .. }))
    })
    .await;
    cx.update_window(window, |_, window, cx| {
        let ix = tree_rows(window, cx)
            .iter()
            .position(|row| matches!(row.line, Line::Error { .. }))
            .unwrap();
        for id in [
            ElementId::from(("tree-retry", ix)),
            ("tree-edit", ix).into(),
        ] {
            let (width, height) = size_of(window, id.clone());
            assert_eq!(height, 24., "{id:?} is {width} x {height}");
        }
    })
    .unwrap();
}

/// The sidebar with no connection: New Connection is a 28 px button. The filter field is 24.
#[gpui_kit::test]
async fn the_sidebar_buttons_and_filter_have_the_foundation_sizes(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let window = open(cx, &saved);
    cx.wait_for(window, Duration::from_secs(5), |window, _| {
        window.try_find("new-connection").is_some()
    })
    .await;
    cx.update_window(window, |_, window, _| {
        assert_eq!(size_of(window, "new-connection").1, 28.);
    })
    .unwrap();

    let saved = store(&[("shop", "sqlite:///tmp/qd-desktop-scratch.db")]);
    let window = open(cx, &saved);
    cx.wait_for(window, Duration::from_secs(5), |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    cx.update_window(window, |_, window, cx| {
        window.click("filter-tree", cx);
        window.render_frame(cx);
        // The field and the 6 px under it.
        assert_eq!(size_of(window, "tree-filter").1, 24. + 6.);
        assert_eq!(size_of(window, "tree-filter-input").1, 24.);
    })
    .unwrap();
}

/// Fields and pickers are 28 high, as the buttons beside them, and line up with them.
#[gpui_kit::test]
async fn fields_and_pickers_line_up_with_the_buttons_beside_them(cx: &mut TestAppContext) {
    fn one_row(window: &Window, ids: &[&'static str]) {
        let top = window.find(ids[0]).bounds().origin.y;
        for id in ids {
            let bounds = window.find(*id).bounds();
            assert_eq!(f32::from(bounds.size.height), 28., "{id}");
            assert_eq!(bounds.origin.y, top, "{id} lines up with {}", ids[0]);
        }
    }
    let window = open(cx, &store(&[]));
    act(cx, window, |window, cx| keys(window, &["cmd-n"], cx));
    act(cx, window, |window, cx| {
        one_row(window, &["field-host", "field-port"]);
        one_row(window, &["field-environment", "manage-environments"]);
        for id in [
            "field-name",
            "field-database",
            "field-user",
            "field-password",
        ] {
            assert_eq!(size_of(window, id).1, 28., "{id}");
        }
        keys(window, &["escape"], cx);
    });
    act(cx, window, |window, cx| keys(window, &["cmd-y"], cx));
    act(cx, window, |window, _| {
        one_row(
            window,
            &[
                "history-search",
                "history-connection",
                "history-period",
                "history-kind",
            ],
        );
    });
}

/// The environment's badge in the toolbar is 18 high, with 11 px capitals.
#[gpui_kit::test]
async fn the_environment_badge_is_18_high(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let environment = Environment {
        id: EnvironmentId::new(),
        name: "Replica".into(),
        label: "REPLICA".into(),
        color: EnvironmentColor::Red,
        read_only: false,
        safety: Safety::NO_ENVIRONMENT,
    };
    saved.store.add_environment(&environment).unwrap();
    let (config, _) = ConnectionConfig::from_url("sqlite:///tmp/qd-desktop-keep.db").unwrap();
    saved
        .store
        .add(
            "keep",
            &config,
            AddOptions {
                environment: Some(environment.id),
                ..AddOptions::default()
            },
            None,
            Prompt::Never,
        )
        .unwrap();
    let window = open(cx, &saved);
    cx.wait_for(window, Duration::from_secs(5), |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    cx.update_window(window, |_, window, cx| {
        window.click("connection", cx);
        window.render_frame(cx);
        window.click(("pick", 0usize), cx);
        window.render_frame(cx);
        assert_eq!(size_of(window, "toolbar-environment").1, 18.);
    })
    .unwrap();
}

/// The mark at the end of a connection's row is 24 × 24, 8 px in from the row's right edge, the
/// last thing in the row.
#[gpui_kit::test]
async fn the_connection_mark_is_24(cx: &mut TestAppContext) {
    let saved = store(&[
        ("shop", "sqlite:///tmp/qd-desktop-scratch.db"),
        ("stock", "sqlite:///tmp/qd-desktop-keep.db"),
    ]);
    let window = open(cx, &saved);
    cx.wait_for(window, Duration::from_secs(5), |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    cx.update_window(window, |_, window, _| {
        for ix in [0usize, 1] {
            assert_eq!(size_of(window, ("connection-mark", ix)), (24., 24.));
            let line = window.find(row(ix)).bounds();
            let mark = window.find(("connection-mark", ix)).bounds();
            assert_eq!((mark.top(), mark.bottom()), (line.top(), line.bottom()));
            assert_eq!(f32::from(line.right() - mark.right()), 8.);
        }
    })
    .unwrap();
}

fn close_result(window: &Window) -> ElementId {
    (0..64usize)
        .map(|id| ElementId::from(("close-result", id)))
        .find(|id| window.try_find(id.clone()).is_some())
        .expect("a Result tab with ×")
}

/// A window on SQLite file `name` with `t(x)`, in an environment with manual commit, its tab
/// on the connection, `sql` run and ended.
async fn ran(cx: &mut TestAppContext, name: &str, sql: &str, keystroke: &str) -> AnyWindowHandle {
    let saved = store(&[]);
    let desk = Environment {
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
    };
    saved.store.add_environment(&desk).unwrap();
    let url = format!("sqlite://{}", sqlite_file(name).display());
    build(
        &url,
        "create table t(x int); insert into t values (1), (2);",
    );
    let (config, password) = ConnectionConfig::from_url(&url).unwrap();
    saved
        .store
        .add(
            "shop",
            &config,
            AddOptions {
                environment: Some(desk.id),
                ..AddOptions::default()
            },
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
        window.click("editor-area", cx);
        type_text(window, sql, cx);
        keys(window, &[keystroke], cx);
    });
    run_ended(cx, window).await;
    window
}

/// The line under the grid and the status bar are 28 high and hold 24 px buttons: Export…, the
/// commit mode, Rollback and Commit; × of a Result tab is 24 × 24, and so are Hide Results and
/// Maximize Results at the end of the bar of 32. Only a Result tab has the line under it.
#[gpui_kit::test]
async fn the_result_footer_and_the_status_bar_hold_24_px_buttons(cx: &mut TestAppContext) {
    let window = ran(cx, "sizes-results.sqlite", "select x from t;", "cmd-enter").await;
    settle(cx, window, "the transaction bar", |window, _| {
        window.try_find("status-commit").is_some()
    })
    .await;
    cx.update_window(window, |_, window, _| {
        assert_eq!(size_of(window, close_result(window)), (24., 24.));
        assert_eq!(size_of(window, "result-footer").1, 28.);
        assert_eq!(size_of(window, "footer-export").1, 24.);
        assert_eq!(size_of(window, "result-bar").1, 32.);
        let bar = window.find("result-bar").bounds();
        for id in ["hide-results", "maximize-results"] {
            assert_eq!(size_of(window, id), (24., 24.), "{id}");
            assert!(inside(bar, window.find(id).bounds()), "{id}");
        }
        assert_eq!(size_of(window, "status-bar").1, 28.);
        for id in ["status-mode", "status-rollback", "status-commit"] {
            assert_eq!(size_of(window, id).1, 24., "{id}");
        }
        let footer = window.find("result-footer").bounds();
        let export = window.find("footer-export").bounds();
        assert!(inside(footer, export));
        let bar = window.find("status-bar").bounds();
        for id in ["status-mode", "status-rollback", "status-commit"] {
            assert!(inside(bar, window.find(id).bounds()), "{id}");
        }
    })
    .unwrap();
    act(cx, window, |window, cx| window.click("messages-tab", cx));
    cx.update_window(window, |_, window, _| {
        // The tabs fill the 32 px bar over its line.
        assert_eq!(size_of(window, "messages-tab").1, 31.);
        assert!(window.try_find("result-footer").is_none());
        assert_eq!(size_of(window, "status-bar").1, 28.);
    })
    .unwrap();
}

/// A script's summary is the last line of the log, since Messages has no line under it. The log
/// scrolls to its end, so the summary stays in view after many runs.
#[gpui_kit::test]
async fn a_script_ends_its_log_with_the_summary(cx: &mut TestAppContext) {
    let window = ran(
        cx,
        "sizes-messages.sqlite",
        "insert into t values (3);\nupdate t set x = x + 1;",
        "cmd-shift-enter",
    )
    .await;
    for _ in 0..5 {
        act(cx, window, |window, cx| {
            keys(window, &["cmd-shift-enter"], cx)
        });
        run_ended(cx, window).await;
    }
    act(cx, window, |window, cx| window.click("messages-tab", cx));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        assert!(window.try_find("result-footer").is_none());
        let lines = message_lines(window);
        let last = lines.len() - 1;
        assert!(
            lines[last].starts_with("2 of 2 statements ran · "),
            "{lines:?}"
        );
        assert!(window.find(("message-line", last)).visible());
        assert!(
            !window.find(("message-line", 0usize)).visible(),
            "{lines:?}"
        );
    })
    .unwrap();
}

/// On the dark theme a dialog is a step lighter than the window (`chrome`), its footer `side`, over
/// 50 % black; the light theme keeps `bg`, `panel` and a light scrim. Dialog buttons are 28 high.
#[gpui_kit::test]
async fn dialogs_are_lighter_than_the_window_on_the_dark_theme(cx: &mut TestAppContext) {
    use gpui_kit::component::{Theme, ThemeMode};
    use qd_desktop::dialog;
    use qd_desktop::theme::{DARK, LIGHT};

    let saved = store(&[("keep", "sqlite:///tmp/qd-desktop-keep.db")]);
    let window = open(cx, &saved);
    cx.update(|cx| {
        Theme::change(ThemeMode::Dark, None, cx);
        assert_eq!(dialog::background(cx), DARK.chrome);
        assert_eq!(dialog::footer_background(cx), DARK.side);
        assert_eq!(dialog::scrim(cx), 0x00000080);
        Theme::change(ThemeMode::Light, None, cx);
        assert_eq!(dialog::background(cx), LIGHT.bg);
        assert_eq!(dialog::footer_background(cx), LIGHT.panel);
        assert_eq!(dialog::scrim(cx), 0x00000024);
    });
    settle(cx, window, "the rows", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.click("menu-delete", cx);
    });
    cx.update_window(window, |_, window, _| {
        for id in ["cancel", "confirm-delete"] {
            assert_eq!(
                f32::from(window.within("delete-dialog").find(id).bounds().size.height),
                28.,
                "{id}"
            );
        }
    })
    .unwrap();
}

/// The tabs of the connection dialog are 30 high inside it; the buttons of the SSH and TLS tabs,
/// the mode field and each mode of its menu are at least 24 × 24. The switch and Log in with keep
/// the sizes of the switch and the segmented control, as Read-only and Type do.
#[gpui_kit::test]
async fn the_ssh_and_tls_tabs_hold_big_enough_targets(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        window.render_frame(cx);
        let dialog = window.find("connection-dialog").bounds();
        for id in ["page-general", "page-ssh", "page-tls"] {
            let (width, height) = size_of(window, id);
            assert_eq!(height, 30., "{id} is {width} x {height}");
            assert!(width >= 24., "{id} is {width} x {height}");
            assert!(inside(dialog, window.find(id).bounds()), "{id}");
        }
        let at_least_24 = |window: &Window, ids: &[ElementId]| {
            for id in ids {
                let (width, height) = size_of(window, id.clone());
                assert!(
                    width >= 24. && height >= 24.,
                    "{id:?} is {width} x {height}"
                );
            }
        };
        window.click("page-ssh", cx);
        window.render_frame(cx);
        window.click("field-ssh", cx);
        window.render_frame(cx);
        at_least_24(window, &["choose-key-file".into()]);
        window.click("page-tls", cx);
        window.render_frame(cx);
        at_least_24(
            window,
            &[
                "field-tls-mode".into(),
                "choose-ca-file".into(),
                "choose-client-cert".into(),
                "choose-client-key".into(),
            ],
        );
        window.click("field-tls-mode", cx);
        window.render_frame(cx);
        let modes: Vec<ElementId> = (0..5_usize).map(|ix| ("tls-mode", ix).into()).collect();
        at_least_24(window, &modes);
    });
}

/// The question before a new SSH server is 580 wide, with 28 px buttons.
#[gpui_kit::test]
async fn the_host_key_question_has_dialog_buttons(cx: &mut TestAppContext) {
    use qd_desktop::host_key::{HostKeyQuestions, TrustRequest, UnknownKey};

    let window = open(cx, &store(&[]));
    let (reply, _answer) = tokio::sync::oneshot::channel();
    cx.update(|cx| {
        let key = UnknownKey {
            host: "bastion.example.com".to_owned(),
            port: 22,
            through: None,
            key_type: "ED25519".to_owned(),
            fingerprint: "SHA256:uNiVztksCsDhcc0u9e8BujQXVUpKZIDTMczCvj3tD2s".to_owned(),
            key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl"
                .to_owned(),
        };
        cx.global::<HostKeyQuestions>()
            .0
            .send(TrustRequest { key, reply })
            .unwrap();
    });
    settle(cx, window, "the question", |window, _| {
        shows(window, "host-key-dialog")
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(size_of(window, "host-key-dialog").0, 580.);
        let dialog = window.within("host-key-dialog");
        for id in ["trust-host", "cancel"] {
            let bounds = dialog.find(id).bounds();
            let (width, height) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            assert_eq!(height, 28., "{id} is {width} x {height}");
        }
        let dialog = window.find("host-key-dialog").bounds();
        assert!(inside(dialog, window.find("host-key-fingerprint").bounds()));
    });
}

/// The line of a value has room for the tail of `g` and `p`: 1.25 of the 13 px text, in a picker
/// that keeps its height.
#[gpui_kit::test]
async fn a_picker_shows_its_value_whole(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        window.render_frame(cx);
        let (_, height) = size_of(window, "field-type");
        assert_eq!(height, 28.);
        let value = window.find("field-type-value").bounds();
        assert!(f32::from(value.size.height) >= 16., "{value:?}");
        assert!(inside(window.find("field-type").bounds(), value));
    });
}
