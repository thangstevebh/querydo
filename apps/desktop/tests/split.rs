//! The splitter between the editor and the results, Hide Results and Maximize Results, and the
//! layout kept in `workspace.json`.

use std::fs;
use std::path::Path;
use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, ElementId, Focusable as _, Pixels, TestAppContext,
    Window, WindowBounds, WindowOptions, point, px, size,
};
use qd_desktop::menu_row::{self, InWindow};
use qd_desktop::window::MainWindow;
use qd_desktop::workspace::Workspaces;

#[allow(dead_code)]
mod common;

use common::*;

/// Three lines of code at 13 px (20 each) and the editor's margin of 8 above and below.
const EDITOR_MIN: f32 = 76.;

fn bounds(window: &Window, id: &'static str) -> Bounds<Pixels> {
    window.find(id).bounds()
}

fn height(window: &Window, id: &'static str) -> f32 {
    f32::from(bounds(window, id).size.height)
}

fn present(window: &Window, id: &'static str) -> bool {
    window.try_find(id).is_some()
}

fn editor(window: &Window) -> f32 {
    height(window, "editor-area")
}

fn results(window: &Window) -> f32 {
    height(window, "results")
}

/// The line between the editor and the results is the top border of the results, right under
/// the editor, and the splitter is 6 px around it.
fn assert_line_under_the_editor(window: &Window) {
    let editor = bounds(window, "editor-area");
    let results = bounds(window, "results");
    let grab = bounds(window, "editor-splitter");
    assert_eq!(results.top(), editor.bottom());
    assert_eq!(grab.size.height, px(6.));
    assert_eq!(grab.top(), editor.bottom() - px(2.));
    assert_eq!(grab.size.width, results.size.width);
}

fn grab(window: &Window) -> gpui_kit::Point<Pixels> {
    bounds(window, "editor-splitter").center()
}

fn drag_by(window: &mut Window, by: f32, cx: &mut gpui_kit::App) {
    let from = grab(window);
    window.drag(from, point(from.x, from.y + px(by)), cx);
}

fn open_sized(cx: &mut TestAppContext, width: f32, height: f32) -> AnyWindowHandle {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: Default::default(),
            size: size(px(width), px(height)),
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

fn later(cx: &mut TestAppContext, seconds: f32) {
    cx.executor()
        .advance_clock(Duration::from_secs_f32(seconds));
}

/// The pointer comes from elsewhere, as a hand would.
fn tooltip(cx: &mut TestAppContext, window: AnyWindowHandle, over: &'static str) -> String {
    act(cx, window, |window, cx| window.hover(tab(0), cx));
    later(cx, 1.);
    act(cx, window, |window, cx| window.hover(over, cx));
    later(cx, 1.);
    let mut said = String::new();
    let tip: ElementId = format!("{over}-tooltip").into();
    act(cx, window, |window, _| said = label(window, tip));
    said
}

fn editor_has_focus(window: &Window, cx: &gpui_kit::App) -> bool {
    main_window(window, cx)
        .read(cx)
        .active_editor(cx)
        .expect("the tab has an editor")
        .focus_handle(cx)
        .is_focused(window)
}

/// A SQLite tab whose result has two rows.
async fn grid(cx: &mut TestAppContext, name: &str) -> AnyWindowHandle {
    let file = sqlite_file(name);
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

/// The editor grows or shrinks by as much as the pointer moved; it stops at three lines of code,
/// and the results at 140. A double click goes back to 268.
#[gpui_kit::test]
async fn the_splitter_moves_the_line_between_the_editor_and_the_results(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    let mut total = 0.;
    act(cx, window, |window, cx| {
        assert_eq!(editor(window), 268.);
        assert_line_under_the_editor(window);
        total = editor(window) + results(window);
        drag_by(window, 100., cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(editor(window), 368.);
        assert_eq!(editor(window) + results(window), total);
        assert_line_under_the_editor(window);
        drag_by(window, -30.5, cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(editor(window), 337.5);
        drag_by(window, -1000., cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(editor(window), EDITOR_MIN);
        assert_line_under_the_editor(window);
        drag_by(window, 2000., cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(results(window), 140.);
        assert_eq!(editor(window), total - 140.);
        assert_line_under_the_editor(window);
        // Dragged past the end, it moves back as soon as the pointer does.
        drag_by(window, -10., cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(results(window), 150.);
        window.double_click("editor-splitter", cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(editor(window), 268.);
        assert_line_under_the_editor(window);
    });
}

/// Three lines of code follow the size of Settings: at 16 a line is 23.
#[gpui_kit::test]
async fn the_editor_keeps_three_lines_at_any_code_size(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    cx.update(|cx| {
        qd_desktop::settings::change(cx, |settings| settings.size = 16).unwrap();
        qd_desktop::theme::apply(cx);
    });
    act(cx, window, |window, cx| drag_by(window, -1000., cx));
    act(cx, window, |window, cx| {
        assert_eq!(editor(window), 3. * 23. + 16.);
        assert_line_under_the_editor(window);
        drag_by(window, 10., cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(editor(window), 3. * 23. + 26.)
    });
}

/// The editor keeps its height and the results take what the window gains or loses, down to
/// 140; then the editor is lower, and back at its height when the window is tall again. The menu
/// row of Linux takes its room from both the same way.
#[gpui_kit::test]
async fn the_window_size_goes_to_the_results_first(cx: &mut TestAppContext) {
    start(cx, &store(&[]), None);
    for row in [0., menu_row::HEIGHT] {
        cx.update(|cx| cx.set_global(InWindow(row > 0.)));
        let window = open_sized(cx, 720., 420.);
        act(cx, window, |window, _| {
            assert_eq!(results(window), 140.);
            assert_eq!(editor(window), 174. - row);
            assert_line_under_the_editor(window);
        });
        cx.simulate_window_resize(window, size(px(1200.), px(760.)));
        act(cx, window, |window, _| {
            assert_eq!(editor(window), 268.);
            assert_eq!(results(window), 760. - 420. + 174. + 140. - 268. - row);
        });
        cx.simulate_window_resize(window, size(px(1200.), px(900.)));
        act(cx, window, |window, _| assert_eq!(editor(window), 268.));
        // The splitter at the bottom of a low window still drags only as far as 140 allows.
        cx.simulate_window_resize(window, size(px(900.), px(500.)));
        act(cx, window, |window, cx| {
            assert_eq!(results(window), 140.);
            assert_eq!(editor(window), 254. - row);
            assert_line_under_the_editor(window);
            drag_by(window, 50., cx);
        });
        act(cx, window, |window, _| {
            assert_eq!(editor(window), 254. - row)
        });
        cx.simulate_window_resize(window, size(px(900.), px(700.)));
        act(cx, window, |window, _| {
            assert_eq!(editor(window), 254. - row)
        });
    }
}

/// ⌘J hides the results down to their bar and shows them again; ⇧⌘J gives them the whole area
/// and gives it back. Either goes to the other one's state, and back to the height dragged.
#[gpui_kit::test]
async fn the_keys_hide_and_maximize_the_results(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    let mut total = 0.;
    act(cx, window, |window, cx| {
        total = editor(window) + results(window);
        drag_by(window, 40., cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(editor(window), 308.);
        assert_eq!(label(window, "hide-results"), "Hide Results");
        assert_eq!(label(window, "maximize-results"), "Maximize Results");
        keys(window, &["cmd-j"], cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(results(window), 32.);
        assert_eq!(editor(window), total - 32.);
        assert!(!present(window, "editor-splitter"));
        assert_eq!(label(window, "hide-results"), "Show Results");
        assert!(shows(window, "messages-tab"), "the bar keeps its tabs");
        keys(window, &["cmd-j"], cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(editor(window), 308.);
        assert_eq!(label(window, "hide-results"), "Hide Results");
        keys(window, &["cmd-shift-j"], cx);
    });
    act(cx, window, |window, cx| {
        assert!(!present(window, "editor-area"));
        assert!(!present(window, "editor-splitter"));
        assert_eq!(
            bounds(window, "results").top(),
            window.find(tab(0)).bounds().top() + px(32.)
        );
        assert_eq!(results(window), total);
        assert_eq!(label(window, "maximize-results"), "Restore Results");
        keys(window, &["cmd-j"], cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(results(window), 32.);
        assert_eq!(label(window, "maximize-results"), "Maximize Results");
        assert_eq!(label(window, "hide-results"), "Show Results");
        keys(window, &["cmd-shift-j"], cx);
    });
    act(cx, window, |window, cx| {
        assert!(!present(window, "editor-area"));
        keys(window, &["cmd-shift-j"], cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(editor(window), 308.);
        assert_line_under_the_editor(window);
    });
}

/// The two buttons do what the keys do, and their tooltips say how to go back.
#[gpui_kit::test]
async fn the_buttons_hide_and_maximize_the_results(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    assert_eq!(
        tooltip(cx, window, "hide-results"),
        format!("Hide Results {}", shown_key("cmd-j"))
    );
    assert_eq!(
        tooltip(cx, window, "maximize-results"),
        format!("Maximize Results {}", shown_key("shift-cmd-j"))
    );
    act(cx, window, |window, cx| window.click("hide-results", cx));
    act(cx, window, |window, _| assert_eq!(results(window), 32.));
    assert_eq!(
        tooltip(cx, window, "hide-results"),
        format!("Show Results {}", shown_key("cmd-j"))
    );
    act(cx, window, |window, cx| window.click("hide-results", cx));
    act(cx, window, |window, cx| {
        assert_eq!(editor(window), 268.);
        window.click("maximize-results", cx);
    });
    act(cx, window, |window, _| {
        assert!(!present(window, "editor-area"));
    });
    assert_eq!(
        tooltip(cx, window, "maximize-results"),
        format!("Restore Results {}", shown_key("shift-cmd-j"))
    );
    act(cx, window, |window, cx| window.click("hide-results", cx));
    act(cx, window, |window, cx| {
        assert_eq!(results(window), 32.);
        window.click("maximize-results", cx);
    });
    act(cx, window, |window, cx| {
        assert!(!present(window, "editor-area"));
        window.click("maximize-results", cx);
    });
    act(cx, window, |window, _| assert_eq!(editor(window), 268.));
}

/// Out of sight, the editor gives the focus to the results: typing does not change hidden text,
/// its suggestions close, and ⇧⌘J still brings it back. Hiding the results gives their focus to
/// the editor. A click on a tab of the results leaves the focus in the editor, as before.
#[gpui_kit::test]
async fn the_focus_leaves_what_goes_out_of_sight(cx: &mut TestAppContext) {
    let window = grid(cx, "split-focus.sqlite").await;
    let mut text = String::new();
    act(cx, window, |window, cx| window.click("messages-tab", cx));
    act(cx, window, |window, cx| {
        assert!(editor_has_focus(window, cx));
        let tab = result_tab_ids(window)[0].clone();
        window.click(tab, cx);
    });
    act(cx, window, |window, cx| {
        assert!(editor_has_focus(window, cx));
        window.click("result-bar", cx);
    });
    act(cx, window, |window, cx| {
        assert!(editor_has_focus(window, cx));
        type_text(window, " sel", cx);
        text = editor_text(window, cx);
        keys(window, &["cmd-i"], cx);
    });
    suggests(cx, window, "SELECT").await;
    act(cx, window, |window, cx| keys(window, &["cmd-shift-j"], cx));
    act(cx, window, |window, _| {
        assert!(!shows(window, "suggest-menu"));
        assert!(suggestions(window).is_empty());
    });
    act(cx, window, |window, cx| {
        assert!(!editor_has_focus(window, cx));
        type_text(window, "x", cx);
        keys(window, &["cmd-shift-j"], cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(editor_text(window, cx), text);
        assert_eq!(editor(window), 268.);
        window.click(cell(0, 1), cx);
    });
    act(cx, window, |window, cx| {
        assert!(!editor_has_focus(window, cx));
        keys(window, &["cmd-j"], cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(results(window), 32.);
        assert!(editor_has_focus(window, cx));
        type_text(window, " ", cx);
        assert_eq!(editor_text(window, cx), format!("{text} "));
    });
}

/// Hidden results show again when a statement starts to run, or when a tab of their bar is
/// clicked. Results that take the whole area stay so through a run.
#[gpui_kit::test]
async fn a_run_shows_hidden_results(cx: &mut TestAppContext) {
    let window = grid(cx, "split-run.sqlite").await;
    act(cx, window, |window, cx| keys(window, &["cmd-j"], cx));
    act(cx, window, |window, cx| {
        assert_eq!(results(window), 32.);
        keys(window, &["cmd-enter"], cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(editor(window), 268.);
        assert!(results(window) > 140.);
    });
    label_starting(cx, window, "result-rows", "2 rows").await;

    act(cx, window, |window, cx| {
        keys(window, &["cmd-shift-enter"], cx)
    });
    act(cx, window, |window, _| assert!(results(window) > 32.));
    label_starting(cx, window, "result-rows", "2 rows").await;

    act(cx, window, |window, cx| keys(window, &["cmd-j"], cx));
    act(cx, window, |window, cx| window.click("messages-tab", cx));
    act(cx, window, |window, cx| {
        assert_eq!(editor(window), 268.);
        assert_eq!(window.find("messages-tab").selected(), Some(true));
        keys(window, &["cmd-j"], cx);
    });
    act(cx, window, |window, cx| {
        let tab = result_tab_ids(window)[0].clone();
        window.click(tab, cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(editor(window), 268.);
        assert!(shows(window, "result-rows"));
        keys(window, &["cmd-shift-j"], cx);
    });
    act(cx, window, |window, cx| {
        assert!(!present(window, "editor-area"));
        window.click("run", cx);
    });
    act(cx, window, |window, _| {
        assert!(!present(window, "editor-area"), "a run keeps it whole");
    });
    label_starting(cx, window, "result-rows", "2 rows").await;
    act(cx, window, |window, _| {
        assert!(!present(window, "editor-area"));
    });
}

fn layout_in(root: &Path) -> serde_json::Value {
    let text = fs::read_to_string(root.join("workspace").join("workspace.json")).unwrap();
    let index: serde_json::Value = serde_json::from_str(&text).unwrap();
    index["layout"].clone()
}

fn reopen(cx: &mut TestAppContext, window: AnyWindowHandle, root: &Path) -> AnyWindowHandle {
    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        cx.set_global(Workspaces::open(Some(root.join("workspace"))));
    });
    open_window(cx)
}

/// One layout for the whole window: changing tabs leaves the line where it is, and quitting keeps
/// it, with the sidebar's width. Nothing moved, nothing is written.
#[gpui_kit::test]
async fn the_layout_is_kept_for_every_tab_and_after_quitting(cx: &mut TestAppContext) {
    let root = empty_dir();
    start(
        cx,
        &store(&[]),
        Some(Workspaces::open(Some(root.join("workspace")))),
    );
    let window = open_window(cx);
    act(cx, window, |window, cx| keys(window, &["cmd-t"], cx));
    let window = reopen(cx, window, &root);
    assert_eq!(layout_in(&root), serde_json::Value::Null);

    act(cx, window, |window, cx| {
        drag_by(window, -60., cx);
        let grab = bounds(window, "sidebar-splitter").center();
        window.drag(grab, point(grab.x + px(52.), grab.y), cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(editor(window), 208.);
        keys(window, &["cmd-1"], cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(active_tab(window), 0);
        assert_eq!(editor(window), 208., "the line stays when the tab changes");
        keys(window, &["cmd-j"], cx);
    });
    cx.run_until_parked();
    assert_eq!(
        layout_in(&root),
        serde_json::json!({
            "editor_height": 208.0,
            "results": "hidden",
            "sidebar_width": 300.0,
            "value_panel": false,
            "value_panel_width": 340.0,
            "pipeline_height": 126.0
        })
    );

    let window = reopen(cx, window, &root);
    act(cx, window, |window, cx| {
        assert_eq!(f32::from(bounds(window, "sidebar").size.width), 300.);
        assert_eq!(results(window), 32.);
        keys(window, &["cmd-j"], cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(editor(window), 208.);
        keys(window, &["cmd-shift-j"], cx);
    });
    let window = reopen(cx, window, &root);
    act(cx, window, |window, cx| {
        assert!(!present(window, "editor-area"));
        assert!(
            !editor_has_focus(window, cx),
            "the hidden editor does not take keys"
        );
        keys(window, &["cmd-shift-j"], cx);
    });
    act(cx, window, |window, _| assert_eq!(editor(window), 208.));
}

/// A value of `layout` the app cannot read, or one out of bounds, takes its default alone; the
/// other values and the tabs stay.
#[gpui_kit::test]
async fn a_broken_layout_takes_the_defaults(cx: &mut TestAppContext) {
    let root = empty_dir();
    let dir = root.join("workspace");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("workspace.json"),
        r#"{"version": 1,
            "layout": {"editor_height": "tall", "results": "sideways", "sidebar_width": 9000},
            "tabs": [{"id": "5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10", "kind": "draft", "title": "Kept"}]}"#,
    )
    .unwrap();
    start(cx, &store(&[]), Some(Workspaces::open(Some(dir.clone()))));
    let window = open_window(cx);
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["Kept"]);
        assert_eq!(editor(window), 268.);
        assert_line_under_the_editor(window);
        assert_eq!(f32::from(bounds(window, "sidebar").size.width), 480.);
    });
    act(cx, window, |window, _| window.remove_window());
    cx.run_until_parked();

    fs::write(
        dir.join("workspace.json"),
        r#"{"version": 1, "layout": {"editor_height": -5, "results": "maximized", "sidebar_width": 0}}"#,
    )
    .unwrap();
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        cx.set_global(Workspaces::open(Some(dir.clone())));
    });
    let window = open_window(cx);
    act(cx, window, |window, cx| {
        assert!(!present(window, "editor-area"));
        assert_eq!(f32::from(bounds(window, "sidebar").size.width), 248.);
        keys(window, &["cmd-shift-j"], cx);
    });
    act(cx, window, |window, _| assert_eq!(editor(window), 268.));

    fs::write(
        dir.join("workspace.json"),
        r#"{"version": 1, "layout": [1, 2]}"#,
    )
    .unwrap();
    let window = reopen(cx, window, &root);
    act(cx, window, |window, _| {
        assert_eq!(editor(window), 268.);
        assert_eq!(f32::from(bounds(window, "sidebar").size.width), 248.);
    });
}
