//! Several connections picked at once, and dragging them or a folder in the tree: `⌘` and `⇧`
//! clicks, what is left of the menus for a group, the drop and its Undo, the folder that opens
//! under the pointer, the tree that scrolls at its edges. SQLite files in the temp directory; no
//! server.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    Action, AnyWindowHandle, App, CursorStyle, ElementId, InputEvent as _, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, OwnedMenuItem, Pixels, Point, ScrollDelta,
    ScrollEvent, TestAppContext, Window, point, px,
};
use qd_desktop::tree::NodeKey;
use qd_desktop::{
    DeleteConnection, DisconnectConnection, DuplicateConnection, EditConnection, MoveToFolder,
    RefreshConnection, TestConnection,
};
use qd_store::{ConnectionId, FolderId};

#[allow(dead_code)]
mod common;

use common::folders::*;
use common::*;

const BLOG_DEV: &[&str] = &["Acme", "Blog", "blog-dev"];
const SHOP_DEV: &[&str] = &["Acme", "Shop", "shop-dev"];
const SHOP_PROD: &[&str] = &["Acme", "Shop", "shop-prod"];
const CRM: &[&str] = &["Acme", "crm-prod"];
const ANALYTICS: &[&str] = &["analytics"];
const ALL: &[&[&str]] = &[BLOG_DEV, SHOP_DEV, SHOP_PROD, CRM, ANALYTICS];

/// The tree with every folder open:
///
/// ```text
/// Acme > Blog > blog-dev
///        Shop > shop-dev, shop-prod
///        crm-prod
/// Delta Foods > No connections.
/// analytics
/// ```
async fn all_open(cx: &mut TestAppContext, tree: &Acme) -> AnyWindowHandle {
    let window = opened(cx, &tree.saved).await;
    act(cx, window, |window, cx| {
        open_node(window, &["Delta Foods"], cx);
        open_node(window, &["Acme"], cx);
        open_node(window, &["Acme", "Blog"], cx);
        open_node(window, &["Acme", "Shop"], cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(outline(window, cx).len(), 10, "{:?}", outline(window, cx));
    });
    window
}

/// The same, with more rows than the window holds.
async fn all_open_long(cx: &mut TestAppContext, tree: &Acme) -> AnyWindowHandle {
    let window = opened(cx, &tree.saved).await;
    act(cx, window, |window, cx| {
        open_node(window, &["Acme"], cx);
        open_node(window, &["Acme", "Blog"], cx);
        open_node(window, &["Acme", "Shop"], cx);
    });
    window
}

fn id_of(tree: &Acme, path: &[&str]) -> ConnectionId {
    connection(&tree.saved, path.last().unwrap()).unwrap().id
}

fn key_of(tree: &Acme, path: &[&str]) -> NodeKey {
    NodeKey::Connection(id_of(tree, path))
}

fn keys_of(tree: &Acme, paths: &[&[&str]]) -> Vec<NodeKey> {
    paths.iter().map(|path| key_of(tree, path)).collect()
}

fn folder_of(tree: &Acme, path: &[&str]) -> Option<FolderId> {
    connection(&tree.saved, path.last().unwrap())
        .unwrap()
        .folder
}

fn places(tree: &Acme) -> Vec<Option<FolderId>> {
    ALL.iter().map(|path| folder_of(tree, path)).collect()
}

fn file(tree: &Acme) -> (PathBuf, Vec<u8>) {
    let path = tree.saved.store.path().to_owned();
    let text = std::fs::read(&path).unwrap();
    (path, text)
}

fn cmd() -> Modifiers {
    one_more()
}

fn shift() -> Modifiers {
    Modifiers {
        shift: true,
        ..Modifiers::default()
    }
}

fn click_with(window: &mut Window, path: &[&str], modifiers: Modifiers, cx: &mut App) {
    let id = at(window, path, cx);
    window.click_with_modifiers(id, modifiers, cx);
    window.render_frame(cx);
}

fn pick(window: &mut Window, paths: &[&[&str]], cx: &mut App) {
    click_with(window, paths[0], Modifiers::default(), cx);
    for path in &paths[1..] {
        click_with(window, path, cmd(), cx);
    }
}

/// The middle of the row at `path`.
fn middle(window: &mut Window, path: &[&str], cx: &mut App) -> Point<Pixels> {
    let id = at(window, path, cx);
    window.find(id).bounds().center()
}

fn middle_of(window: &Window, id: impl Into<ElementId>) -> Point<Pixels> {
    window.find(id).bounds().center()
}

/// The space under the last row.
fn under(window: &Window) -> Point<Pixels> {
    let tree = window.find("connections").bounds();
    point(tree.center().x, tree.bottom() - px(40.))
}

fn down_with(window: &mut Window, at: Point<Pixels>, modifiers: Modifiers, cx: &mut App) {
    window.dispatch_event(
        MouseMoveEvent {
            position: at,
            pressed_button: None,
            modifiers,
        }
        .to_platform_input(),
        cx,
    );
    window.render_frame(cx);
    window.dispatch_event(
        MouseDownEvent {
            button: MouseButton::Left,
            position: at,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }
        .to_platform_input(),
        cx,
    );
    window.render_frame(cx);
}

fn down(window: &mut Window, at: Point<Pixels>, cx: &mut App) {
    down_with(window, at, Modifiers::default(), cx)
}

/// One move of the pointer with the button down.
fn hold_to(window: &mut Window, at: Point<Pixels>, cx: &mut App) {
    window.dispatch_event(
        MouseMoveEvent {
            position: at,
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        }
        .to_platform_input(),
        cx,
    );
    window.render_frame(cx);
}

fn up(window: &mut Window, at: Point<Pixels>, cx: &mut App) {
    window.dispatch_event(
        MouseUpEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::default(),
            click_count: 1,
        }
        .to_platform_input(),
        cx,
    );
    window.render_frame(cx);
}

/// The button down on the row at `from`, and the pointer at `to`.
fn drag(window: &mut Window, from: &[&str], to: Point<Pixels>, cx: &mut App) {
    let start = middle(window, from, cx);
    down(window, start, cx);
    hold_to(window, start + point(px(5.), px(0.)), cx);
    hold_to(window, start + (to - start) / 2., cx);
    hold_to(window, to, cx);
}

fn drop_on(window: &mut Window, from: &[&str], to: &[&str], cx: &mut App) {
    let to = middle(window, to, cx);
    drag(window, from, to, cx);
    up(window, to, cx);
}

/// What follows the pointer.
fn dragged(window: &Window) -> Option<String> {
    Some(window.try_find("tree-drag")?.label()?.to_owned())
}

/// The folder with the outline: its name, or `"top"`.
fn receives(window: &Window, cx: &App) -> Option<String> {
    let rows = outline(window, cx);
    let marked: Vec<String> = rows
        .iter()
        .enumerate()
        .filter(|(ix, _)| window.try_find(("tree-receives", *ix)).is_some())
        .map(|(_, row)| row.trim().to_owned())
        .chain(
            window
                .try_find("tree-receives-top")
                .map(|_| "top".to_owned()),
        )
        .collect();
    assert!(marked.len() <= 1, "{marked:?}");
    marked.into_iter().next()
}

fn toast(window: &Window) -> Option<String> {
    Some(window.try_find("toast")?.label()?.to_owned())
}

async fn toast_says(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    settle(cx, window, text, |window, _| {
        toast(window).as_deref() == Some(text)
    })
    .await;
}

fn undo(cx: &mut TestAppContext, window: AnyWindowHandle) {
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "toast-action"), "Undo");
        window.click("toast-action", cx);
    });
}

/// Long enough for a write nobody should have made.
async fn nothing_happens(cx: &mut TestAppContext, window: AnyWindowHandle) {
    pause(cx).await;
    act(cx, window, |window, _| assert_eq!(toast(window), None));
}

/// `⌘` adds a connection or takes it out, and opens no tab; a plain click leaves one row; a press
/// under the tree none.
#[gpui_kit::test]
async fn cmd_click_picks_one_more_connection(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    act(cx, window, |window, cx| {
        click_with(window, SHOP_DEV, Modifiers::default(), cx)
    });
    let mut before = Vec::new();
    act(cx, window, |window, cx| {
        assert_eq!(picked(window, cx), keys_of(&tree, &[SHOP_DEV]));
        before = groups(window);
        click_with(window, CRM, cmd(), cx);
        click_with(window, BLOG_DEV, cmd(), cx);
        assert_eq!(
            picked(window, cx),
            keys_of(&tree, &[BLOG_DEV, SHOP_DEV, CRM])
        );
        click_with(window, SHOP_DEV, cmd(), cx);
        assert_eq!(picked(window, cx), keys_of(&tree, &[BLOG_DEV, CRM]));
    });
    act(cx, window, |window, cx| {
        assert_eq!(groups(window), before, "⌘ opens no tab");
        assert_eq!(picked(window, cx), keys_of(&tree, &[BLOG_DEV, CRM]));
        click_with(window, BLOG_DEV, Modifiers::default(), cx);
        assert_eq!(picked(window, cx), keys_of(&tree, &[BLOG_DEV]));
        click_with(window, BLOG_DEV, cmd(), cx);
        assert_eq!(picked(window, cx), [], "⌘ takes the last one out");
    });
    act(cx, window, |window, cx| {
        pick(window, &[SHOP_DEV, CRM], cx);
        let space = under(window);
        down(window, space, cx);
        up(window, space, cx);
        assert_eq!(picked(window, cx), []);
    });
}

/// `⇧` picks from the row picked first to this one, either way; the folders between are passed
/// over.
#[gpui_kit::test]
async fn shift_click_picks_a_range_of_connections(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    act(cx, window, |window, cx| {
        click_with(window, SHOP_PROD, Modifiers::default(), cx);
        click_with(window, ANALYTICS, shift(), cx);
        assert_eq!(
            picked(window, cx),
            keys_of(&tree, &[SHOP_PROD, CRM, ANALYTICS]),
            "Delta Foods is not picked"
        );
        click_with(window, BLOG_DEV, shift(), cx);
        assert_eq!(
            picked(window, cx),
            keys_of(&tree, &[BLOG_DEV, SHOP_DEV, SHOP_PROD])
        );
        click_with(window, ANALYTICS, cmd(), cx);
        assert_eq!(picked(window, cx).len(), 4);
    });
}

/// Folders are not picked together with anything: `⌘` and `⇧` on one are a plain click.
#[gpui_kit::test]
async fn a_folder_is_picked_alone(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    act(cx, window, |window, cx| {
        for modifiers in [cmd(), shift()] {
            pick(window, &[SHOP_DEV, CRM], cx);
            click_with(window, &["Acme", "Blog"], modifiers, cx);
            assert_eq!(picked(window, cx), [NodeKey::Folder(tree.blog.id)]);
            click_with(window, CRM, modifiers, cx);
            assert_eq!(picked(window, cx), keys_of(&tree, &[CRM]), "starts over");
        }
    });
}

/// What acts on one row does nothing on a group; the arrows go from its last row to one row.
#[gpui_kit::test]
async fn the_keys_of_one_row_leave_a_group_alone(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    act(cx, window, |window, cx| {
        pick(window, &[SHOP_DEV, SHOP_PROD], cx)
    });
    let (mut rows, mut tabs) = (Vec::new(), Vec::new());
    act(cx, window, |window, cx| {
        rows = outline(window, cx);
        tabs = groups(window);
        for key in ["enter", "right", "left", "cmd-r", "cmd-c"] {
            keys(window, &[key], cx);
            assert_eq!(
                picked(window, cx),
                keys_of(&tree, &[SHOP_DEV, SHOP_PROD]),
                "{key}"
            );
        }
    });
    act(cx, window, |window, cx| {
        assert_eq!(outline(window, cx), rows);
        assert_eq!(groups(window), tabs, "Enter opens no tab");
        assert_eq!(toast(window), None, "nothing is copied");
        keys(window, &["down"], cx);
        assert_eq!(picked(window, cx), keys_of(&tree, &[CRM]));
    });
}

/// A group holds only rows that show: a folder that closes takes its connections out.
#[gpui_kit::test]
async fn rows_that_hide_leave_the_group(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    act(cx, window, |window, cx| {
        pick(window, &[SHOP_DEV, CRM, ANALYTICS], cx);
        keys(window, &["cmd-f"], cx);
        type_text(window, "-prod", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(picked(window, cx), keys_of(&tree, &[CRM]));
        keys(window, &["escape"], cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(picked(window, cx), keys_of(&tree, &[CRM]));
    });
}

const ACTIONS: &[&dyn Action] = &[
    &TestConnection,
    &RefreshConnection,
    &DisconnectConnection,
    &EditConnection,
    &DuplicateConnection,
    &DeleteConnection,
];

/// The first line of the menu bar's Connection menu.
fn connection_menu(cx: &mut TestAppContext) -> String {
    cx.update(|cx| {
        let menus = cx.get_menus().unwrap();
        let menu = menus.iter().find(|menu| menu.name == "Connection").unwrap();
        match &menu.items[0] {
            OwnedMenuItem::Action { name, .. } => name.clone(),
            _ => panic!("no name"),
        }
    })
}

/// The Connection menu and the right-click menu say `3 connections`, and only Move to Folder… is
/// on. With the focus in the editor the menu is the tab's connection again.
#[gpui_kit::test]
async fn the_menus_of_a_group_only_move_it(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    act(cx, window, |window, cx| {
        pick(window, &[SHOP_DEV, CRM, ANALYTICS], cx)
    });
    act(cx, window, |window, cx| {
        window.render_frame(cx);
        assert!(window.is_action_available(&MoveToFolder, cx));
        for action in ACTIONS {
            assert!(
                !window.is_action_available(*action, cx),
                "{} is on",
                action.name()
            );
        }
    });
    assert_eq!(connection_menu(cx), "3 connections");
    act(cx, window, |window, cx| {
        let crm = at(window, CRM, cx);
        window.right_click(crm, cx);
        window.render_frame(cx);
        assert_eq!(
            picked(window, cx),
            keys_of(&tree, &[SHOP_DEV, CRM, ANALYTICS])
        );
        assert_eq!(label(window, "menu-group"), "3 connections");
        let shown = menu_items(window, MENU_IDS);
        assert_eq!(shown.len(), 8, "{shown:?}");
        assert!(
            window.find("menu-group").bounds().top() < window.find(shown[0]).bounds().top(),
            "the number heads the menu"
        );
        for id in shown {
            assert_eq!(
                window.find(id).disabled() == Some(true),
                id != "menu-move-to-folder",
                "{id}"
            );
        }
        window.click("menu-delete", cx);
        window.render_frame(cx);
        assert!(!shows(window, "delete-dialog"));
        keys(window, &["escape"], cx);
        let blog = at(window, BLOG_DEV, cx);
        window.right_click(blog, cx);
        window.render_frame(cx);
        assert_eq!(
            picked(window, cx),
            keys_of(&tree, &[BLOG_DEV]),
            "a row outside the group is picked alone"
        );
        assert!(window.try_find("menu-group").is_none());
        assert_ne!(window.find("menu-edit").disabled(), Some(true));
    });
}

/// Move to Folder… takes the whole group, from either menu, and picks it where it went.
#[gpui_kit::test]
async fn move_to_folder_moves_a_group(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    act(cx, window, |window, cx| {
        pick(window, &[SHOP_DEV, CRM, ANALYTICS], cx);
        let crm = at(window, CRM, cx);
        window.right_click(crm, cx);
        window.render_frame(cx);
        window.click("menu-move-to-folder", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "move-folder-title"), "Move 3 connections");
        keys(window, &["escape"], cx);
    });
    act(cx, window, |window, cx| {
        assert!(!shows(window, "move-folder-dialog"));
        assert_eq!(picked(window, cx).len(), 3);
        // A dialog gives the focus to the editor; the menu bar asks for the tree's.
        pick(window, &[SHOP_DEV, CRM, ANALYTICS], cx);
        window.dispatch_action(Box::new(MoveToFolder), cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "move-folder-title"), "Move 3 connections");
        let delta = move_choice(window, "Delta Foods");
        window.click(("move-folder-row", delta), cx);
        keys(window, &["enter"], cx);
    });
    file_says(cx, "three connections in Delta Foods", || {
        let delta = Some(tree.delta.id);
        places(&tree) == [Some(tree.blog.id), delta, Some(tree.shop.id), delta, delta]
    })
    .await;
    settle(
        cx,
        window,
        "the group picked in Delta Foods",
        |window, cx| {
            find(window, cx, &["Delta Foods", "analytics"]).is_some()
                && picked(window, cx).len() == 3
        },
    )
    .await;
}

/// Up to 4 px a press is a click, and nothing shows; from 4 px it is a drag, and no click.
#[gpui_kit::test]
async fn a_drag_starts_after_4_px(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    for path in [SHOP_DEV, ANALYTICS] {
        act(cx, window, |window, cx| {
            let row = at(window, path, cx);
            window.double_click(row, cx);
        });
    }
    for far in [0., 1., 2., 2.5, 3., 3.9] {
        act(cx, window, |window, cx| {
            click_with(window, ANALYTICS, Modifiers::default(), cx)
        });
        act(cx, window, |window, cx| {
            assert_eq!(open_group(window), "analytics");
            let start = middle(window, SHOP_DEV, cx);
            let end = start + point(px(far), px(0.));
            down(window, start, cx);
            hold_to(window, end, cx);
            assert_eq!(dragged(window), None, "{far}");
            assert_eq!(receives(window, cx), None, "{far}");
            up(window, end, cx);
        });
        act(cx, window, |window, cx| {
            assert_eq!(picked(window, cx), keys_of(&tree, &[SHOP_DEV]), "{far}");
            assert_eq!(open_group(window), "shop-dev", "{far}: the click's tab");
        });
    }
    act(cx, window, |window, cx| {
        click_with(window, ANALYTICS, Modifiers::default(), cx)
    });
    act(cx, window, |window, cx| {
        let start = middle(window, SHOP_DEV, cx);
        let end = start + point(px(4.), px(0.));
        down(window, start, cx);
        hold_to(window, end, cx);
        hold_to(window, end, cx);
        assert_eq!(dragged(window).as_deref(), Some("shop-dev"));
        up(window, end, cx);
        assert_eq!(dragged(window), None);
    });
    act(cx, window, |window, _| {
        assert_eq!(open_group(window), "analytics", "a drag opens no tab")
    });
    nothing_happens(cx, window).await;
}

/// A press whose hand shook keeps its `⌘`, and its second click.
#[gpui_kit::test]
async fn a_press_that_shook_is_still_the_press_it_was(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    act(cx, window, |window, cx| {
        click_with(window, ANALYTICS, Modifiers::default(), cx);
        let start = middle(window, SHOP_DEV, cx);
        let end = start + point(px(3.), px(0.));
        down_with(window, start, cmd(), cx);
        hold_to(window, end, cx);
        up(window, end, cx);
        assert_eq!(picked(window, cx), keys_of(&tree, &[SHOP_DEV, ANALYTICS]));
        // On the edge of two rows the press was on one and the release on the other.
        let shop = at(window, SHOP_PROD, cx);
        let edge = window.find(shop).bounds();
        let start = point(edge.center().x, edge.bottom() - px(1.));
        let end = start + point(px(0.), px(3.));
        down(window, start, cx);
        hold_to(window, end, cx);
        up(window, end, cx);
        assert_eq!(
            picked(window, cx),
            keys_of(&tree, &[SHOP_DEV, ANALYTICS]),
            "as GPUI's click"
        );
    });
    let mut before = 0;
    act(cx, window, |window, cx| {
        before = tabs(window).len();
        let folder = middle(window, &["Delta Foods"], cx);
        let end = folder + point(px(3.), px(0.));
        for count in 1..=2 {
            window.dispatch_event(
                MouseDownEvent {
                    button: MouseButton::Left,
                    position: folder,
                    modifiers: Modifiers::default(),
                    click_count: count,
                    first_mouse: false,
                }
                .to_platform_input(),
                cx,
            );
            window.render_frame(cx);
            hold_to(window, end, cx);
            up(window, end, cx);
        }
        assert!(!is_open(window, cx, &["Delta Foods"]), "a double click");
    });
}

/// A drop on a folder moves the connection in one write; the folder has the outline while the
/// pointer is on it; the moved row is picked there, and Undo of the toast takes it back.
#[gpui_kit::test]
async fn a_drop_on_a_folder_moves_the_connection(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    let before = places(&tree);
    act(cx, window, |window, cx| {
        click_with(window, SHOP_DEV, Modifiers::default(), cx);
        let blog = middle(window, &["Acme", "Blog"], cx);
        drag(window, ANALYTICS, blog, cx);
        assert_eq!(dragged(window).as_deref(), Some("analytics"));
        assert_eq!(receives(window, cx).as_deref(), Some("- Blog (1)"));
        assert_eq!(cx.active_drag_cursor_style(), Some(CursorStyle::Arrow));
        assert_eq!(
            picked(window, cx),
            keys_of(&tree, &[ANALYTICS]),
            "the row dragged is picked"
        );
        let label = window.find("tree-drag").bounds();
        assert!(label.left() > blog.x && label.top() > blog.y, "beside it");
        up(window, blog, cx);
        assert_eq!(dragged(window), None);
        assert_eq!(receives(window, cx), None);
    });
    toast_says(cx, window, "Moved analytics to Acme › Blog.").await;
    assert_eq!(folder_of(&tree, ANALYTICS), Some(tree.blog.id));
    settle(cx, window, "analytics in Blog, picked", |window, cx| {
        find(window, cx, &["Acme", "Blog", "analytics"]).is_some()
            && picked(window, cx) == [key_of(&tree, ANALYTICS)]
    })
    .await;
    undo(cx, window);
    settle(cx, window, "analytics at the top", |window, cx| {
        outline(window, cx).contains(&"+ analytics : SQLite".to_owned())
            && picked(window, cx) == [key_of(&tree, ANALYTICS)]
            && toast(window).is_none()
    })
    .await;
    assert_eq!(places(&tree), before);
}

/// The toast with Undo stays 8 seconds, so there is time to read it and press.
#[gpui_kit::test]
async fn the_toast_with_undo_stays_8_seconds(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    act(cx, window, |window, cx| {
        let blog = middle(window, &["Acme", "Blog"], cx);
        drag(window, ANALYTICS, blog, cx);
        up(window, blog, cx);
    });
    toast_says(cx, window, "Moved analytics to Acme › Blog.").await;
    later(cx, 6.);
    act(cx, window, |window, _| {
        assert!(toast(window).is_some(), "still there after 6 seconds")
    });
    later(cx, 2.5);
    act(cx, window, |window, _| assert_eq!(toast(window), None));
}

fn later(cx: &mut TestAppContext, seconds: f32) {
    cx.executor()
        .advance_clock(Duration::from_secs_f32(seconds));
}

/// The group goes together, from wherever each is; Undo takes each back to its own folder. One that
/// is in the folder already stays, and is not counted.
#[gpui_kit::test]
async fn a_group_moves_together_and_back(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    let before = places(&tree);
    act(cx, window, |window, cx| {
        pick(window, &[BLOG_DEV, CRM, ANALYTICS], cx);
        let shop = middle(window, &["Acme", "Shop"], cx);
        drag(window, CRM, shop, cx);
        assert_eq!(dragged(window).as_deref(), Some("3 connections"));
        assert_eq!(picked(window, cx).len(), 3);
        up(window, shop, cx);
    });
    toast_says(cx, window, "Moved 3 connections to Acme › Shop.").await;
    assert_eq!(places(&tree), [Some(tree.shop.id); 5]);
    settle(cx, window, "the three picked in Shop", |window, cx| {
        find(window, cx, &["Acme", "Shop", "crm-prod"]).is_some() && picked(window, cx).len() == 3
    })
    .await;
    undo(cx, window);
    file_says(cx, "each back in its own folder", || {
        places(&tree) == before
    })
    .await;
    settle(
        cx,
        window,
        "the three picked where they were",
        |window, cx| {
            find(window, cx, CRM).is_some()
                && picked(window, cx) == keys_of(&tree, &[BLOG_DEV, CRM, ANALYTICS])
        },
    )
    .await;
    act(cx, window, |window, cx| {
        pick(window, &[SHOP_DEV, CRM, ANALYTICS], cx);
        drop_on(window, CRM, &["Acme", "Shop"], cx);
    });
    toast_says(cx, window, "Moved 2 connections to Acme › Shop.").await;
}

/// As in the Finder, a row outside the group goes alone.
#[gpui_kit::test]
async fn a_row_outside_the_group_goes_alone(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    act(cx, window, |window, cx| {
        pick(window, &[SHOP_DEV, SHOP_PROD], cx);
        let delta = middle(window, &["Delta Foods"], cx);
        drag(window, ANALYTICS, delta, cx);
        assert_eq!(dragged(window).as_deref(), Some("analytics"));
        assert_eq!(picked(window, cx), keys_of(&tree, &[ANALYTICS]));
        up(window, delta, cx);
    });
    toast_says(cx, window, "Moved analytics to Delta Foods.").await;
    assert_eq!(
        places(&tree),
        [
            Some(tree.blog.id),
            Some(tree.shop.id),
            Some(tree.shop.id),
            Some(tree.acme.id),
            Some(tree.delta.id)
        ]
    );
}

/// A connection, what is open under it and the line of an empty folder stand for the folder they
/// are in; a connection outside every folder and the space under the tree for the top.
#[gpui_kit::test]
async fn a_drop_on_any_row_goes_to_its_folder(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    act(cx, window, |window, cx| open_node(window, SHOP_DEV, cx));
    settle(cx, window, "shop-dev open", |window, cx| {
        find(window, cx, &["Acme", "Shop", "shop-dev", "main"]).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        let main = middle(window, &["Acme", "Shop", "shop-dev", "main"], cx);
        let shop_prod = middle(window, SHOP_PROD, cx);
        let crm = middle(window, CRM, cx);
        let empty = ix_of(window, &["Delta Foods"], cx) + 1;
        assert_eq!(outline(window, cx)[empty], "  No connections.");
        let empty = middle_of(window, ("tree-row", empty));
        let analytics = middle(window, ANALYTICS, cx);
        let space = under(window);
        drag(window, BLOG_DEV, main, cx);
        assert_eq!(receives(window, cx).as_deref(), Some("- Shop (2)"));
        for (place, marked) in [
            (shop_prod, "- Shop (2)"),
            (crm, "- Acme (4)"),
            (empty, "- Delta Foods (0)"),
            (analytics, "top"),
            (space, "top"),
        ] {
            hold_to(window, place, cx);
            assert_eq!(receives(window, cx).as_deref(), Some(marked));
        }
        up(window, space, cx);
    });
    toast_says(cx, window, "Moved blog-dev to the top level.").await;
    assert_eq!(folder_of(&tree, BLOG_DEV), None);
    act(cx, window, |window, cx| {
        drop_on(window, ANALYTICS, &["Acme", "Shop", "shop-dev", "main"], cx)
    });
    toast_says(cx, window, "Moved analytics to Acme › Shop.").await;
}

/// A folder goes with what is inside, and Undo takes it back.
#[gpui_kit::test]
async fn a_folder_moves_with_what_is_inside(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    let before = places(&tree);
    act(cx, window, |window, cx| {
        let delta = middle(window, &["Delta Foods"], cx);
        drag(window, &["Acme", "Shop"], delta, cx);
        assert_eq!(dragged(window).as_deref(), Some("Shop"));
        assert_eq!(picked(window, cx), [NodeKey::Folder(tree.shop.id)]);
        up(window, delta, cx);
    });
    toast_says(cx, window, "Moved Shop to Delta Foods.").await;
    let shop = || folder_named(&tree.saved, "Shop").unwrap().parent;
    assert_eq!(shop(), Some(tree.delta.id));
    assert_eq!(places(&tree), before, "its connections stay in it");
    settle(cx, window, "Shop in Delta Foods, picked", |window, cx| {
        find(window, cx, &["Delta Foods", "Shop", "shop-dev"]).is_some()
            && picked(window, cx) == [NodeKey::Folder(tree.shop.id)]
    })
    .await;
    undo(cx, window);
    file_says(cx, "Shop back in Acme", || shop() == Some(tree.acme.id)).await;
    settle(cx, window, "Shop in Acme, picked", |window, cx| {
        find(window, cx, &["Acme", "Shop"]).is_some()
            && picked(window, cx) == [NodeKey::Folder(tree.shop.id)]
    })
    .await;
    act(cx, window, |window, cx| {
        let space = under(window);
        drag(window, &["Acme", "Shop"], space, cx);
        assert_eq!(receives(window, cx).as_deref(), Some("top"));
        up(window, space, cx);
    });
    toast_says(cx, window, "Moved Shop to the top level.").await;
    assert_eq!(shop(), None);
}

/// Not into itself nor a folder inside it: no outline, the cursor says no, and a release there does
/// nothing.
#[gpui_kit::test]
async fn a_folder_does_not_go_inside_itself(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    let before = file(&tree);
    for inside in [
        &["Acme"][..],
        &["Acme", "Shop"],
        &["Acme", "Shop", "shop-dev"],
        CRM,
    ] {
        act(cx, window, |window, cx| {
            let delta = middle(window, &["Delta Foods"], cx);
            let inside = middle(window, inside, cx);
            drag(window, &["Acme"], delta, cx);
            assert_eq!(receives(window, cx).as_deref(), Some("- Delta Foods (0)"));
            hold_to(window, inside, cx);
            assert_eq!(receives(window, cx), None);
            assert_eq!(
                cx.active_drag_cursor_style(),
                Some(CursorStyle::OperationNotAllowed)
            );
            assert_eq!(dragged(window).as_deref(), Some("Acme"));
            hold_to(window, delta, cx);
            assert_eq!(cx.active_drag_cursor_style(), Some(CursorStyle::Arrow));
            hold_to(window, inside, cx);
            up(window, inside, cx);
        });
        nothing_happens(cx, window).await;
        assert_eq!(file(&tree), before);
    }
}

/// The place has a folder of that name: nothing moves, and the toast says why.
#[gpui_kit::test]
async fn a_folder_does_not_go_where_its_name_is_taken(cx: &mut TestAppContext) {
    let tree = acme();
    tree.saved
        .store
        .add_folder("shop", Some(tree.delta.id))
        .unwrap();
    let window = opened(cx, &tree.saved).await;
    act(cx, window, |window, cx| open_node(window, &["Acme"], cx));
    let before = file(&tree);
    act(cx, window, |window, cx| {
        drop_on(window, &["Acme", "Shop"], &["Delta Foods"], cx)
    });
    toast_says(cx, window, "Delta Foods already has a folder named Shop.").await;
    pause(cx).await;
    assert_eq!(file(&tree), before);
    act(cx, window, |window, _| {
        assert!(window.try_find("toast-action").is_none(), "nothing to undo")
    });
}

/// The place the rows are in: no outline, no write, no toast.
#[gpui_kit::test]
async fn a_drop_where_the_rows_are_does_nothing(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    let before = file(&tree);
    let drags: &[(&[&[&str]], &[&str])] = &[
        (&[SHOP_DEV], &["Acme", "Shop"]),
        (&[SHOP_DEV], SHOP_PROD),
        (&[SHOP_DEV, SHOP_PROD], SHOP_DEV),
        (&[ANALYTICS], ANALYTICS),
    ];
    for (rows, to) in drags {
        act(cx, window, |window, cx| {
            pick(window, rows, cx);
            let to = middle(window, to, cx);
            drag(window, rows[0], to, cx);
            hold_to(window, to + point(px(8.), px(0.)), cx);
            assert!(dragged(window).is_some());
            assert_eq!(receives(window, cx), None, "{rows:?}");
            assert_eq!(cx.active_drag_cursor_style(), Some(CursorStyle::Arrow));
            up(window, to, cx);
        });
        nothing_happens(cx, window).await;
    }
    act(cx, window, |window, cx| {
        let space = under(window);
        drag(window, &["Delta Foods"], space, cx);
        assert_eq!(receives(window, cx), None);
        up(window, space, cx);
        drop_on(window, &["Acme", "Shop"], CRM, cx);
    });
    nothing_happens(cx, window).await;
    assert_eq!(file(&tree), before);
}

/// `Esc` drops the drag, and the release after it is neither a drop nor a click.
#[gpui_kit::test]
async fn esc_drops_the_drag(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    let before = file(&tree);
    let mut tabs = Vec::new();
    act(cx, window, |window, cx| {
        tabs = groups(window);
        let blog = middle(window, &["Acme", "Blog"], cx);
        let shop = middle(window, &["Acme", "Shop"], cx);
        drag(window, ANALYTICS, blog, cx);
        keys(window, &["escape"], cx);
        assert_eq!(dragged(window), None);
        assert_eq!(receives(window, cx), None);
        assert!(!cx.has_active_drag());
        hold_to(window, shop, cx);
        assert_eq!(dragged(window), None, "the same press starts no other drag");
        up(window, shop, cx);
    });
    nothing_happens(cx, window).await;
    assert_eq!(file(&tree), before);
    act(cx, window, |window, cx| {
        assert_eq!(groups(window), tabs);
        assert_eq!(picked(window, cx), keys_of(&tree, &[ANALYTICS]));
        drop_on(window, ANALYTICS, &["Acme", "Blog"], cx);
    });
    toast_says(cx, window, "Moved analytics to Acme › Blog.").await;
}

/// `Esc` is the drag's wherever the focus is: in the filter `⌘F` opened on the way, it closes the
/// filter only once the drag is over.
#[gpui_kit::test]
async fn esc_of_the_drag_closes_nothing_else(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    act(cx, window, |window, cx| {
        let blog = middle(window, &["Acme", "Blog"], cx);
        drag(window, ANALYTICS, blog, cx);
        keys(window, &["cmd-f"], cx);
        assert_eq!(window.find("tree-filter-input").focused(), Some(true));
        assert!(dragged(window).is_some());
        keys(window, &["escape"], cx);
        assert_eq!(dragged(window), None);
        assert!(shows(window, "tree-filter"), "the filter stays open");
        up(window, blog, cx);
        keys(window, &["escape"], cx);
        assert!(!shows(window, "tree-filter"), "Esc is the filter's again");
    });
}

/// Outside the tree there is no place to drop on; the next press starts clean.
#[gpui_kit::test]
async fn a_release_outside_the_tree_does_nothing(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    let before = file(&tree);
    for outside in ["editor-pane", "new-folder-icon"] {
        act(cx, window, |window, cx| {
            let out = middle_of(window, outside);
            let blog = middle(window, &["Acme", "Blog"], cx);
            drag(window, ANALYTICS, blog, cx);
            hold_to(window, out, cx);
            assert_eq!(dragged(window).as_deref(), Some("analytics"));
            assert_eq!(receives(window, cx), None, "{outside}");
            up(window, out, cx);
            assert_eq!(dragged(window), None);
        });
        nothing_happens(cx, window).await;
        act(cx, window, |window, cx| {
            assert!(name_fields(window, cx) == 0, "no click on {outside}");
            let blog = middle(window, &["Acme", "Blog"], cx);
            hold_to(window, blog, cx);
            assert_eq!(dragged(window), None);
        });
    }
    assert_eq!(file(&tree), before);
}

fn name_fields(window: &Window, cx: &App) -> usize {
    (0..tree_rows(window, cx).len())
        .filter(|ix| window.try_find(("tree-rename-input", *ix)).is_some())
        .count()
}

fn wait(cx: &mut TestAppContext, millis: u64) {
    cx.executor().advance_clock(Duration::from_millis(millis));
    cx.run_until_parked();
}

/// The pointer resting 0.6 s on a closed folder opens it, and the drag goes on inside.
#[gpui_kit::test]
async fn resting_on_a_closed_folder_opens_it(cx: &mut TestAppContext) {
    let tree = acme();
    let window = opened(cx, &tree.saved).await;
    act(cx, window, |window, cx| {
        let folder = middle(window, &["Acme"], cx);
        drag(window, ANALYTICS, folder, cx);
        assert_eq!(receives(window, cx).as_deref(), Some("+ Acme (4)"));
    });
    wait(cx, 500);
    act(cx, window, |window, cx| {
        assert!(!is_open(window, cx, &["Acme"]), "not yet");
        // Moving on the same folder is resting on it.
        let folder = middle(window, &["Acme"], cx);
        hold_to(window, folder + point(px(10.), px(2.)), cx);
    });
    wait(cx, 110);
    act(cx, window, |window, cx| {
        assert!(is_open(window, cx, &["Acme"]));
        let shop = middle(window, &["Acme", "Shop"], cx);
        hold_to(window, shop, cx);
        assert_eq!(receives(window, cx).as_deref(), Some("+ Shop (2)"));
    });
    wait(cx, 500);
    act(cx, window, |window, cx| {
        let blog = middle(window, &["Acme", "Blog"], cx);
        hold_to(window, blog, cx);
    });
    wait(cx, 500);
    act(cx, window, |window, cx| {
        assert!(
            !is_open(window, cx, &["Acme", "Shop"]),
            "the pointer left it"
        );
        assert!(
            !is_open(window, cx, &["Acme", "Blog"]),
            "its time starts over"
        );
        let blog = middle(window, &["Acme", "Blog"], cx);
        up(window, blog, cx);
    });
    toast_says(cx, window, "Moved analytics to Acme › Blog.").await;
    settle(cx, window, "Blog open for the moved row", |window, cx| {
        find(window, cx, &["Acme", "Blog", "analytics"]).is_some()
    })
    .await;
}

/// A folder the drag cannot go into does not open, nor one the drag left with `Esc`.
#[gpui_kit::test]
async fn a_folder_does_not_open_without_a_drag_for_it(cx: &mut TestAppContext) {
    let tree = acme();
    let window = opened(cx, &tree.saved).await;
    act(cx, window, |window, cx| {
        let acme = middle(window, &["Acme"], cx);
        drag(window, &["Acme"], acme + point(px(20.), px(3.)), cx);
        assert_eq!(dragged(window).as_deref(), Some("Acme"));
    });
    wait(cx, 1000);
    act(cx, window, |window, cx| {
        assert!(!is_open(window, cx, &["Acme"]), "the folder dragged");
        keys(window, &["escape"], cx);
        let acme = middle(window, &["Acme"], cx);
        up(window, acme, cx);
        drag(window, ANALYTICS, acme, cx);
        keys(window, &["escape"], cx);
    });
    wait(cx, 1000);
    act(cx, window, |window, cx| {
        assert!(!is_open(window, cx, &["Acme"]), "after Esc");
    });
}

/// Near the bottom or the top edge the tree scrolls by itself, until the pointer leaves the edge,
/// the end is reached or the drag is over.
#[gpui_kit::test]
async fn the_tree_scrolls_at_its_edges(cx: &mut TestAppContext) {
    let tree = acme();
    for ix in 0..80 {
        add_in(&tree.saved, &format!("server-{ix:02}"), None);
    }
    let window = opened(cx, &tree.saved).await;
    let first = |window: &Window| window.try_find(row(0)).map(|found| found.bounds().top());
    let (mut start, mut low, mut high) = (None, Point::default(), Point::default());
    act(cx, window, |window, cx| {
        let tree = window.find("connections").bounds();
        low = point(tree.center().x, tree.bottom() - px(10.));
        high = point(tree.center().x, tree.top() + px(10.));
        start = first(window);
        assert!(start.is_some());
        drag(window, ANALYTICS, low, cx);
        assert_eq!(first(window), start, "not before a tick");
    });
    wait(cx, 20);
    let mut after = None;
    act(cx, window, |window, _| {
        after = first(window);
        assert!(after < start, "{after:?} {start:?}");
    });
    act(cx, window, |window, cx| {
        let tree = window.find("connections").bounds();
        hold_to(window, tree.center(), cx);
        after = first(window);
    });
    wait(cx, 200);
    act(cx, window, |window, cx| {
        assert_eq!(first(window), after, "away from the edge it stands still");
        hold_to(window, low, cx);
    });
    for _ in 0..600 {
        wait(cx, 16);
    }
    act(cx, window, |window, cx| {
        let last = window.find(row(82)).bounds();
        let space = window.find("connections").bounds().bottom() - last.bottom();
        assert_eq!(
            space,
            px(32.),
            "to the space under the last row, no further"
        );
        assert_eq!(receives(window, cx), None, "analytics is at the top level");
        hold_to(window, high, cx);
    });
    for _ in 0..600 {
        wait(cx, 16);
    }
    act(cx, window, |window, cx| {
        let top = window.find(("tree-row", 0usize)).bounds().top();
        assert_eq!(
            top,
            window.find("connections").bounds().top(),
            "all the way up"
        );
        // Acme, which the pointer rests on there, has opened.
        after = first(window);
        hold_to(window, low, cx);
        keys(window, &["escape"], cx);
    });
    wait(cx, 200);
    act(cx, window, |window, _| {
        assert_eq!(first(window), after, "Esc stops it");
    });
}

/// The place under a still pointer follows the rows that scroll by.
#[gpui_kit::test]
async fn the_place_follows_the_tree_as_it_scrolls(cx: &mut TestAppContext) {
    let tree = acme_in(store(&[]));
    for ix in 0..60 {
        add_in(&tree.saved, &format!("server-{ix:02}"), Some(tree.acme.id));
    }
    let window = opened(cx, &tree.saved).await;
    act(cx, window, |window, cx| open_node(window, &["Acme"], cx));
    act(cx, window, |window, cx| {
        let bounds = window.find("connections").bounds();
        let low = point(bounds.center().x, bounds.bottom() - px(4.));
        drag(window, &["Acme", "server-00"], low, cx);
        assert_eq!(receives(window, cx), None, "still in Acme");
    });
    for _ in 0..400 {
        wait(cx, 16);
    }
    let mut low = Point::default();
    act(cx, window, |window, cx| {
        assert_eq!(receives(window, cx).as_deref(), Some("top"));
        low = window.mouse_position();
        up(window, low, cx);
    });
    toast_says(cx, window, "Moved server-00 to the top level.").await;
    assert_eq!(connection(&tree.saved, "server-00").unwrap().folder, None);
}

/// The wheel works during a drag, and the place under the still pointer follows.
#[gpui_kit::test]
async fn the_wheel_scrolls_under_a_drag(cx: &mut TestAppContext) {
    let tree = acme();
    for ix in 0..60 {
        add_in(&tree.saved, &format!("server-{ix:02}"), None);
    }
    let window = all_open_long(cx, &tree).await;
    act(cx, window, |window, cx| {
        let blog = middle(window, BLOG_DEV, cx);
        drag(window, ANALYTICS, blog, cx);
        assert_eq!(receives(window, cx).as_deref(), Some("- Blog (1)"));
        window.dispatch_event(
            ScrollEvent {
                position: blog,
                delta: ScrollDelta::Pixels(point(px(0.), px(-24.))),
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(receives(window, cx).as_deref(), Some("- Shop (2)"));
        assert_eq!(dragged(window).as_deref(), Some("analytics"));
        up(window, blog, cx);
    });
    toast_says(cx, window, "Moved analytics to Acme › Shop.").await;
}

/// Undo with the old folder gone changes nothing and says why.
#[gpui_kit::test]
async fn undo_with_the_old_folder_gone_says_so(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    act(cx, window, |window, cx| {
        pick(window, &[BLOG_DEV, ANALYTICS], cx);
        drop_on(window, ANALYTICS, &["Delta Foods"], cx);
    });
    toast_says(cx, window, "Moved 2 connections to Delta Foods.").await;
    tree.saved.store.remove_folder(tree.blog.id).unwrap();
    let before = file(&tree);
    undo(cx, window);
    toast_says(
        cx,
        window,
        "Could not undo the move: the folder is no longer there.",
    )
    .await;
    assert_eq!(
        file(&tree),
        before,
        "not even analytics, whose place is there"
    );
    settle(cx, window, "the tree as the file is", |window, cx| {
        find(window, cx, &["Acme", "Blog"]).is_none()
    })
    .await;
}

/// The file changed under the window, by `qd` or by hand: the drop says why it did nothing, and
/// the tree shows the file again.
#[gpui_kit::test]
async fn a_drop_on_a_folder_that_went_says_so(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    tree.saved.store.remove_folder(tree.delta.id).unwrap();
    let before = file(&tree);
    act(cx, window, |window, cx| {
        drop_on(window, ANALYTICS, &["Delta Foods"], cx)
    });
    toast_says(cx, window, "Could not move: the folder is no longer there.").await;
    assert_eq!(file(&tree), before);
    settle(cx, window, "Delta Foods gone", |window, cx| {
        find(window, cx, &["Delta Foods"]).is_none()
    })
    .await;
    tree.saved
        .store
        .remove("shop-dev", qd_store::Prompt::Never)
        .unwrap();
    act(cx, window, |window, cx| {
        pick(window, &[SHOP_DEV, ANALYTICS], cx);
        drop_on(window, ANALYTICS, &["Acme", "Blog"], cx);
    });
    toast_says(
        cx,
        window,
        "Could not move: a connection is no longer there.",
    )
    .await;
    assert_eq!(folder_of(&tree, ANALYTICS), None, "none of them moves");
}

/// The arrow of a row is a button of its own, and a row whose name is typed is a field: neither
/// starts a drag.
#[gpui_kit::test]
async fn buttons_and_fields_of_a_row_do_not_drag_it(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    act(cx, window, |window, cx| {
        let shop = ix_of(window, &["Acme", "Shop"], cx);
        let arrow = middle_of(window, ("tree-toggle", shop));
        down(window, arrow, cx);
        hold_to(window, arrow + point(px(3.), px(0.)), cx);
        up(window, arrow + point(px(3.), px(0.)), cx);
        assert!(
            !is_open(window, cx, &["Acme", "Shop"]),
            "a click that shook"
        );
        let delta = middle(window, &["Delta Foods"], cx);
        down(window, arrow, cx);
        hold_to(window, arrow + point(px(5.), px(0.)), cx);
        hold_to(window, delta, cx);
        assert_eq!(dragged(window), None);
        up(window, delta, cx);
        assert!(!is_open(window, cx, &["Acme", "Shop"]));
        window.click("new-folder-icon", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(name_fields(window, cx), 1);
        let naming = (0..40usize)
            .find(|ix| window.try_find(("tree-rename-input", *ix)).is_some())
            .unwrap();
        let field = middle_of(window, ("tree-rename-input", naming));
        let delta = middle(window, &["Delta Foods"], cx);
        down(window, field, cx);
        hold_to(window, field + point(px(6.), px(0.)), cx);
        hold_to(window, delta, cx);
        assert_eq!(dragged(window), None);
        up(window, delta, cx);
        assert_eq!(name_fields(window, cx), 1, "selecting in the field");
    });
}

/// In a filtered tree the rows found drag as well.
#[gpui_kit::test]
async fn a_filtered_tree_drags_too(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    act(cx, window, |window, cx| {
        keys(window, &["cmd-f"], cx);
        type_text(window, "dev", cx);
    });
    act(cx, window, |window, cx| {
        drop_on(window, SHOP_DEV, BLOG_DEV, cx);
    });
    toast_says(cx, window, "Moved shop-dev to Acme › Blog.").await;
    settle(cx, window, "shop-dev found in Blog", |window, cx| {
        find(window, cx, &["Acme", "Blog", "shop-dev"]).is_some()
            && picked(window, cx) == [key_of(&tree, SHOP_DEV)]
    })
    .await;
}

/// The tab that comes to the front picks its connection's row, unless the group holds it.
#[gpui_kit::test]
async fn a_tab_to_the_front_picks_its_connection(cx: &mut TestAppContext) {
    let tree = acme();
    let window = all_open(cx, &tree).await;
    act(cx, window, |window, cx| {
        let crm = at(window, CRM, cx);
        window.double_click(crm, cx);
    });
    act(cx, window, |window, cx| {
        let blog = at(window, BLOG_DEV, cx);
        window.double_click(blog, cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(open_group(window), "blog-dev");
        pick(window, &[CRM, ANALYTICS], cx);
    });
    act(cx, window, |window, cx| {
        pick(window, &[CRM, ANALYTICS], cx);
        window.render_frame(cx);
        assert_eq!(picked(window, cx), keys_of(&tree, &[CRM, ANALYTICS]));
        keys(window, &["cmd-t"], cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(open_group(window), "crm-prod");
        assert_eq!(
            picked(window, cx),
            keys_of(&tree, &[CRM, ANALYTICS]),
            "a new tab of a connection of the group"
        );
        let blog = groups(window)
            .iter()
            .position(|name| name == "blog-dev")
            .unwrap();
        window.click(group(blog), cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(open_group(window), "blog-dev");
        assert_eq!(picked(window, cx), keys_of(&tree, &[BLOG_DEV]));
    });
}
