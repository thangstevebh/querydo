//! The menu row of Linux, turned on in a window on macOS: the top row with the seven menus, the
//! toolbar under it, menus opened by a press, by Alt and a letter and by F10, items greyed out
//! where the place the menu was opened from does not take their command, and the row usable over a
//! dialog. Keys and labels are this system's; the Linux words of the list are tested in `menu_bar`.

use gpui_kit::component::input::{Redo, SelectAll, Undo};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    Action as _, AnyWindowHandle, App, Capslock, ElementId, Focusable as _, KeyBinding, Modifiers,
    ModifiersChangedEvent, PlatformInput, TestAppContext, Window, point, px,
};
use qd_desktop::ShowHistory;
use qd_desktop::menu_row::InWindow;

#[allow(dead_code)]
mod common;

use common::*;

const NAMES: [&str; 7] = [
    "File",
    "Edit",
    "View",
    "Query",
    "Connection",
    "Window",
    "Help",
];

fn name(at: usize) -> ElementId {
    ("menu-name", at).into()
}

/// The id of an item of the open menu: its command's name.
fn item(action: &'static str) -> ElementId {
    action.into()
}

fn open_row(cx: &mut TestAppContext, saved: &Saved) -> AnyWindowHandle {
    start(cx, saved, None);
    cx.update(|cx| {
        cx.set_global(InWindow(true));
        cx.bind_keys(qd_desktop::linux_keys());
    });
    open_window(cx)
}

fn editor_focused(window: &Window, cx: &App) -> bool {
    main_window(window, cx)
        .read(cx)
        .active_editor(cx)
        .expect("the tab has an editor")
        .focus_handle(cx)
        .contains_focused(window, cx)
}

fn focus_editor(window: &mut Window, cx: &mut App) {
    let editor = main_window(window, cx)
        .read(cx)
        .active_editor(cx)
        .expect("the tab has an editor");
    editor.update(cx, |editor, cx| editor.focus(window, cx));
    window.render_frame(cx);
}

fn menu_open(window: &Window) -> bool {
    shows(window, "menu-row-menu")
}

fn off(window: &Window, action: &'static str) -> bool {
    window.find(item(action)).disabled() == Some(true)
}

fn modifiers(window: &mut Window, modifiers: Modifiers, cx: &mut App) {
    window.dispatch_event(
        PlatformInput::ModifiersChanged(ModifiersChangedEvent {
            modifiers,
            capslock: Capslock::default(),
        }),
        cx,
    );
    window.render_frame(cx);
}

/// The menus are the top row, 28 high, from the left; the toolbar is under it, as high as before.
#[gpui_kit::test]
async fn the_row_is_on_top_and_the_toolbar_under_it(cx: &mut TestAppContext) {
    let window = open_row(cx, &store(&[]));
    act(cx, window, |window, _| {
        let names: Vec<String> = (0..NAMES.len()).map(|at| label(window, name(at))).collect();
        assert_eq!(names, NAMES);
        assert_eq!(window.find("title-bar").bounds().size.height, px(28.));
        for (at, text) in NAMES.iter().enumerate() {
            let bounds = window.find(name(at)).bounds();
            assert_eq!(bounds.top(), px(0.), "{text} is in the top row");
            assert_eq!(bounds.size.height, px(27.), "the row less its line");
        }
        assert_eq!(window.find(name(0)).bounds().left(), px(6.));
        let toolbar = window.find("toolbar").bounds();
        assert_eq!(toolbar.top(), px(28.));
        assert_eq!(toolbar.size.height, px(46.));
        let history = window.find("history").bounds();
        assert!(
            history.top() > px(28.),
            "History is in the toolbar, under the row"
        );
    });
}

/// macOS keeps its own menu bar: no row, and the toolbar is the title bar.
#[cfg(target_os = "macos")]
#[gpui_kit::test]
async fn macos_draws_no_row(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    act(cx, window, |window, _| {
        assert!(window.try_find(name(0)).is_none());
        assert!(window.try_find("toolbar").is_none());
        assert!(window.find("history").bounds().top() < px(46.));
    });
}

/// A press opens a menu right under its name, 250 wide; with the editor focused, the row items of
/// Edit are greyed out. The pointer on another name opens that menu; a press on the open one closes
/// it and gives the focus back.
#[gpui_kit::test]
async fn a_press_opens_the_menu_under_its_name(cx: &mut TestAppContext) {
    let window = open_row(cx, &store(&[]));
    act(cx, window, |window, cx| {
        focus_editor(window, cx);
        window.click(name(1), cx);
        window.render_frame(cx);
        assert!(menu_open(window));
        assert_eq!(window.find(name(1)).selected(), Some(true));
        let menu = window.find("menu-row-menu").bounds();
        assert_eq!(menu.top(), px(28.));
        assert_eq!(menu.left(), window.find(name(1)).bounds().left());
        assert_eq!(menu.size.width, px(250.));
        assert_eq!(label(window, item("querydo::ShowSettings")), "Settings…");
        for action in [
            "querydo::AddRow",
            "querydo::DuplicateRow",
            "querydo::DeleteRow",
        ] {
            assert!(off(window, action), "{action} is on in the editor");
        }
        for action in [
            "querydo::FormatSql",
            "querydo::Find",
            "querydo::ShowSettings",
        ] {
            assert!(!off(window, action), "{action} is greyed out in the editor");
        }

        window.hover(name(3), cx);
        window.render_frame(cx);
        assert!(window.try_find(item("querydo::FormatSql")).is_none());
        assert_eq!(label(window, item("querydo::RunScript")), "Run Script");

        window.click(name(3), cx);
        window.render_frame(cx);
        assert!(!menu_open(window));
        assert!(
            editor_focused(window, cx),
            "the focus is back in the editor"
        );
    });
}

/// Alt and a letter open that menu, ← → go round the row, Esc closes it and gives the focus back;
/// F10 opens File and closes it again; Enter runs the item picked first.
#[gpui_kit::test]
async fn keys_open_move_and_close_the_menus(cx: &mut TestAppContext) {
    let window = open_row(cx, &store(&[]));
    act(cx, window, |window, cx| {
        focus_editor(window, cx);
        keys(window, &["alt-q"], cx);
        assert!(menu_open(window));
        assert_eq!(window.find(name(3)).selected(), Some(true));
        keys(window, &["right"], cx);
        assert_eq!(window.find(name(4)).selected(), Some(true));
        keys(window, &["left", "left"], cx);
        assert_eq!(window.find(name(2)).selected(), Some(true));
        assert!(window.try_find(item("querydo::ShowHistory")).is_some());
        keys(window, &["left", "left", "left"], cx);
        assert_eq!(window.find(name(6)).selected(), Some(true), "round the row");
        keys(window, &["escape"], cx);
        assert!(!menu_open(window));
        assert!(editor_focused(window, cx));

        keys(window, &["f10"], cx);
        assert_eq!(window.find(name(0)).selected(), Some(true));
        keys(window, &["f10"], cx);
        assert!(!menu_open(window));
        assert!(editor_focused(window, cx));

        assert_eq!(tabs(window).len(), 1);
        keys(window, &["alt-f", "enter"], cx);
        assert!(!menu_open(window));
    });
    act(cx, window, |window, _| {
        assert_eq!(tabs(window).len(), 2, "New Query Tab ran");
    });
}

/// Holding Alt alone underlines the letters; Alt with Shift, as Format SQL, does not.
#[gpui_kit::test]
async fn alt_underlines_the_letters(cx: &mut TestAppContext) {
    let window = open_row(cx, &store(&[]));
    act(cx, window, |window, cx| {
        focus_editor(window, cx);
        let underlined = |window: &Window, cx: &App| {
            main_window(window, cx)
                .read(cx)
                .menu_row()
                .read(cx)
                .underlined()
        };
        modifiers(window, Modifiers::alt(), cx);
        assert!(underlined(window, cx));
        modifiers(window, Modifiers::default(), cx);
        assert!(!underlined(window, cx));
        modifiers(
            window,
            Modifiers {
                alt: true,
                shift: true,
                ..Modifiers::default()
            },
            cx,
        );
        assert!(!underlined(window, cx));
    });
}

/// The Connection menu acts on the row picked in the tree it was opened from, although the open
/// menu holds the focus, and its items run there.
#[gpui_kit::test]
async fn the_connection_menu_acts_where_it_was_opened(cx: &mut TestAppContext) {
    let keep = sqlite_file("row-keep.sqlite");
    let scratch = sqlite_file("row-scratch.sqlite");
    let saved = store(&[
        ("keep", &format!("sqlite://{}", keep.display())),
        ("scratch", &format!("sqlite://{}", scratch.display())),
    ]);
    let window = open_row(cx, &saved);
    settle(cx, window, "the rows", |window, _| {
        window.try_find(row(1)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        window.click(row(1), cx);
        window.render_frame(cx);
        window.click(name(4), cx);
        window.render_frame(cx);
        assert_eq!(label(window, item("querydo::ConnectionName")), "scratch");
        assert!(off(window, "querydo::ConnectionName"));
        assert!(!off(window, "querydo::TestConnection"));
        assert!(!off(window, "querydo::EditConnection"));
        assert!(
            off(window, "querydo::DisconnectConnection"),
            "not connected"
        );
        window.click(item("querydo::TestConnection"), cx);
        window.render_frame(cx);
        assert!(!menu_open(window));
    });
    label_starting(cx, window, "status-message", "scratch: ").await;
}

/// About querydo is at the foot of Help. Over a dialog the row still opens its menus, as macOS's
/// menu bar does: what the dialog does not take is greyed out, and Esc closes the menu, not the
/// dialog.
#[gpui_kit::test]
async fn about_is_in_help_and_the_row_stays_over_a_dialog(cx: &mut TestAppContext) {
    let window = open_row(cx, &store(&[]));
    act(cx, window, |window, cx| {
        window.click(name(6), cx);
        window.render_frame(cx);
        assert_eq!(label(window, item("querydo::ShowAbout")), "About querydo");
        window.click(item("querydo::ShowAbout"), cx);
    });
    settle(cx, window, "About", |window, _| {
        shows(window, "about-dialog")
    })
    .await;
    act(cx, window, |window, cx| {
        window.click(name(0), cx);
        window.render_frame(cx);
        assert!(menu_open(window));
        assert!(off(window, "querydo::NewTab"));
        assert!(!off(window, "querydo::Quit"));
        keys(window, &["escape"], cx);
        assert!(!menu_open(window));
        assert!(shows(window, "about-dialog"), "Esc closed the menu only");
        window.click(name(5), cx);
        window.render_frame(cx);
        assert_eq!(label(window, item("querydo::Zoom")), "Maximize");
        assert!(!off(window, "querydo::Minimize"));
    });
}

/// The text commands of Edit go to the editor the menu was opened from, and Alt and a letter
/// type nothing into it.
#[gpui_kit::test]
async fn the_edit_menu_acts_on_the_editor(cx: &mut TestAppContext) {
    let window = open_row(cx, &store(&[]));
    act(cx, window, |window, cx| {
        focus_editor(window, cx);
        type_text(window, "select 1", cx);
        keys(window, &["alt-e"], cx);
        assert!(menu_open(window));
        window.click(item(SelectAll.name()), cx);
    });
    assert_eq!(selected_text(cx, window), "select 1");
    act(cx, window, |window, cx| {
        keys(window, &["backspace"], cx);
        assert_eq!(editor_text(window, cx), "");
        window.click(name(1), cx);
        window.click(item(Undo.name()), cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(editor_text(window, cx), "select 1");
        window.click(name(1), cx);
        window.click(item(Redo.name()), cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(editor_text(window, cx), "")
    });
}

/// A press on a name that slips a little opens the menu and does not move the window, which the
/// test platform would panic at.
#[gpui_kit::test]
async fn a_press_on_a_name_does_not_move_the_window(cx: &mut TestAppContext) {
    let window = open_row(cx, &store(&[]));
    act(cx, window, |window, cx| {
        let at = window.find(name(0)).bounds().center();
        window.drag(at, at + point(px(6.), px(0.)), cx);
        window.render_frame(cx);
        assert!(menu_open(window));
    });
}

/// The empty spots of the toolbar under the row still move the window. The test platform does not
/// move one: it panics.
#[gpui_kit::test]
#[should_panic(expected = "not implemented")]
async fn the_toolbar_still_moves_the_window(cx: &mut TestAppContext) {
    let window = open_row(cx, &store(&[]));
    act(cx, window, |window, cx| {
        let cancel = window.find("cancel").bounds();
        let at = point(cancel.right() + px(40.), cancel.center().y);
        window.drag(at, at + point(px(6.), px(0.)), cx);
    });
}

/// Redo is `Ctrl+Shift+Z` in the editor, as the Edit menu writes it, and `Ctrl+Y` is History
/// there too, as the View menu writes it. The components bind `Ctrl+Y` to Redo in their fields on
/// Linux, before the app's keys; macOS gets the two bindings here, in that order.
#[gpui_kit::test]
async fn the_editor_takes_the_keys_the_menus_write(cx: &mut TestAppContext) {
    let window = open_row(cx, &store(&[]));
    if cfg!(target_os = "macos") {
        cx.update(|cx| {
            cx.bind_keys([
                KeyBinding::new("ctrl-y", Redo, Some("Input")),
                KeyBinding::new("ctrl-z", Undo, Some("Input")),
                KeyBinding::new("ctrl-y", ShowHistory, None),
            ])
        });
    }
    act(cx, window, |window, cx| {
        focus_editor(window, cx);
        type_text(window, "select 1", cx);
        keys(window, &["ctrl-z"], cx);
        assert_eq!(editor_text(window, cx), "");
        keys(window, &["ctrl-shift-z"], cx);
        assert_eq!(editor_text(window, cx), "select 1", "Redo");
        keys(window, &["ctrl-z", "ctrl-y"], cx);
        assert_eq!(editor_text(window, cx), "", "Ctrl+Y does not redo");
    });
    act(cx, window, |window, _| {
        assert!(shows(window, "history-dialog"));
    });
}
