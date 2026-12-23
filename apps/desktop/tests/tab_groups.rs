//! Tab groups: the tabs of a saved connection make a group on the tab bar, the open group shows its
//! tabs, the others a label with the number of their tabs. SQLite files in the temp directory.

use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, ScrollDelta, TestAppContext, Window, point, px};
use qd_core::ConnectionConfig;
use qd_desktop::workspace::Workspaces;
use qd_store::{AddOptions, Environment, Prompt, Tab, TabId, TabKind};

#[allow(dead_code)]
mod common;

use common::*;

fn sqlite_url(name: &str) -> String {
    format!("sqlite://{}", sqlite_file(name).display())
}

/// Connections on SQLite files, one per name; the sidebar lists them by name.
fn connections(names: &[&str]) -> Saved {
    let urls: Vec<(String, String)> = names
        .iter()
        .map(|name| (name.to_string(), sqlite_url(&format!("{name}.sqlite"))))
        .collect();
    let pairs: Vec<(&str, &str)> = urls
        .iter()
        .map(|(name, url)| (name.as_str(), url.as_str()))
        .collect();
    store(&pairs)
}

async fn window_with(cx: &mut TestAppContext, saved: &Saved, rows: usize) -> AnyWindowHandle {
    let window = open(cx, saved);
    settle(cx, window, "the rows", |window, _| {
        window.try_find(row(rows - 1)).is_some()
    })
    .await;
    window
}

/// New Query Tab on the connection of row `ix`, as a double click in the sidebar does. The
/// window hears of the click once the update ends.
fn new_tab_on(cx: &mut TestAppContext, window: AnyWindowHandle, ix: usize) {
    act(cx, window, |window, cx| window.double_click(row(ix), cx));
}

/// A single click on row `ix` of the sidebar.
fn press(cx: &mut TestAppContext, window: AnyWindowHandle, ix: usize) {
    act(cx, window, |window, cx| window.click(row(ix), cx));
}

fn front(window: &Window) -> String {
    label(window, tab(active_tab(window)))
}

fn count(window: &Window, group_ix: usize) -> Option<String> {
    window
        .try_find(("tab-group-count", group_ix))
        .and_then(|found| found.label().map(str::to_owned))
}

/// Chooses `item` in the menu of the label of group `ix`.
fn group_menu(window: &mut Window, ix: usize, item: &'static str, cx: &mut gpui_kit::App) {
    window.right_click(group(ix), cx);
    window.render_frame(cx);
    window.click(item, cx);
    window.render_frame(cx);
}

fn later(cx: &mut TestAppContext, seconds: f32) {
    cx.executor()
        .advance_clock(Duration::from_secs_f32(seconds));
}

#[gpui_kit::test]
async fn a_click_on_a_label_opens_its_group_at_the_tab_it_showed_last(cx: &mut TestAppContext) {
    let saved = connections(&["a", "b"]);
    let window = window_with(cx, &saved, 2).await;
    act(cx, window, |window, _| {
        assert_eq!(groups(window), ["No Connection"]);
        assert_eq!(tabs(window), ["Query 1"]);
    });
    new_tab_on(cx, window, 0);
    new_tab_on(cx, window, 0);
    act(cx, window, |window, cx| {
        assert_eq!(groups(window), ["a", "No Connection"]);
        assert_eq!(tabs(window), ["Query 2", "Query 3"]);
        assert_eq!(front(window), "Query 3");
        assert_eq!(count(window, 0), None, "the open group shows its tabs");
        assert_eq!(count(window, 1).as_deref(), Some("1"));
        window.click(tab(0), cx);
    });
    new_tab_on(cx, window, 1);
    act(cx, window, |window, cx| {
        assert_eq!(groups(window), ["a", "b", "No Connection"]);
        assert_eq!(open_group(window), "b");
        assert_eq!(tabs(window), ["Query 4"]);
        assert_eq!(count(window, 0).as_deref(), Some("2"));
        window.click(group(0), cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(open_group(window), "a");
        assert_eq!(tabs(window), ["Query 2", "Query 3"]);
        assert_eq!(front(window), "Query 2", "the tab a showed last");
        assert_eq!(count(window, 1).as_deref(), Some("1"));
        assert!(label(window, "status-connection").starts_with("a SQLite"));
        assert_eq!(window.find(row(0)).selected(), Some(true));
        window.click(group(0), cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(
            front(window),
            "Query 2",
            "a click on the open group does nothing"
        );
        assert_eq!(groups(window), ["a", "b", "No Connection"]);
    });
}

#[gpui_kit::test]
async fn a_new_tab_goes_to_the_end_of_the_open_group(cx: &mut TestAppContext) {
    let saved = connections(&["a", "b"]);
    let window = window_with(cx, &saved, 2).await;
    new_tab_on(cx, window, 0);
    new_tab_on(cx, window, 1);
    act(cx, window, |window, cx| {
        window.click(group(0), cx);
        keys(window, &["cmd-t"], cx);
        assert_eq!(tabs(window), ["Query 2", "Query 4"]);
        window.click("new-tab", cx);
        window.render_frame(cx);
        assert_eq!(tabs(window), ["Query 2", "Query 4", "Query 5"]);
        assert_eq!(front(window), "Query 5");
        assert_eq!(groups(window), ["a", "b", "No Connection"]);
        window.click(group(2), cx);
        keys(window, &["cmd-t"], cx);
        assert_eq!(tabs(window), ["Query 1", "Query 6"]);
        group_menu(window, 1, "group-new-tab", cx);
        assert_eq!(open_group(window), "b");
        assert_eq!(tabs(window), ["Query 3", "Query 7"]);
        assert_eq!(front(window), "Query 7");
    });
}

#[gpui_kit::test]
async fn a_new_connection_makes_a_group_before_no_connection(cx: &mut TestAppContext) {
    let saved = connections(&["b", "c"]);
    let window = window_with(cx, &saved, 2).await;
    new_tab_on(cx, window, 1);
    new_tab_on(cx, window, 0);
    act(cx, window, |window, _| {
        assert_eq!(
            groups(window),
            ["c", "b", "No Connection"],
            "in the order of their first tab, No Connection last"
        );
    });
}

#[gpui_kit::test]
async fn changing_the_connection_moves_the_tab_to_the_end_of_the_other_group(
    cx: &mut TestAppContext,
) {
    let saved = connections(&["a", "b"]);
    let window = window_with(cx, &saved, 2).await;
    new_tab_on(cx, window, 0);
    new_tab_on(cx, window, 0);
    new_tab_on(cx, window, 1);
    act(cx, window, |window, cx| {
        window.click(group(0), cx);
        window.click(tab(0), cx);
        assert_eq!(front(window), "Query 2");
        window.click("connection", cx);
        window.render_frame(cx);
        window.click(("pick", 1usize), cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(groups(window), ["a", "b", "No Connection"]);
        assert_eq!(open_group(window), "b");
        assert_eq!(tabs(window), ["Query 4", "Query 2"]);
        assert_eq!(front(window), "Query 2");
        assert_eq!(count(window, 0).as_deref(), Some("1"));
        window.click(group(2), cx);
        window.click("connection", cx);
        window.render_frame(cx);
        window.click(("pick", 0usize), cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(groups(window), ["a", "b"], "No Connection had one tab");
        assert_eq!(tabs(window), ["Query 3", "Query 1"]);
        assert_eq!(front(window), "Query 1");
    });
}

#[gpui_kit::test]
async fn closing_the_last_tab_of_a_group_shows_the_group_after_it_else_the_one_before(
    cx: &mut TestAppContext,
) {
    let saved = connections(&["a", "b", "c"]);
    let window = window_with(cx, &saved, 3).await;
    new_tab_on(cx, window, 0);
    new_tab_on(cx, window, 1);
    new_tab_on(cx, window, 2);
    act(cx, window, |window, cx| {
        window.click(group(1), cx);
        keys(window, &["cmd-w"], cx);
        assert_eq!(groups(window), ["a", "c", "No Connection"]);
        assert_eq!(open_group(window), "c", "the group after b");
        window.click(group(2), cx);
        keys(window, &["cmd-w"], cx);
        assert_eq!(groups(window), ["a", "c"]);
        assert_eq!(
            open_group(window),
            "c",
            "No Connection was last: the one before"
        );

        window.click(group(0), cx);
        keys(window, &["cmd-t", "cmd-1", "cmd-w"], cx);
        assert_eq!(tabs(window), ["Query 5"], "the next tab of the group");
        assert_eq!(open_group(window), "a");
    });
}

#[gpui_kit::test]
async fn next_tab_goes_from_the_last_tab_of_a_group_to_the_first_of_the_next(
    cx: &mut TestAppContext,
) {
    let saved = connections(&["a", "b"]);
    let window = window_with(cx, &saved, 2).await;
    new_tab_on(cx, window, 0);
    new_tab_on(cx, window, 0);
    new_tab_on(cx, window, 1);
    act(cx, window, |window, cx| {
        window.click(group(0), cx);
        assert_eq!(front(window), "Query 3");
        keys(window, &["ctrl-tab"], cx);
        assert_eq!(open_group(window), "b");
        assert_eq!(front(window), "Query 4");
        keys(window, &["cmd-shift-]"], cx);
        assert_eq!(open_group(window), "No Connection");
        assert_eq!(front(window), "Query 1");
        keys(window, &["ctrl-tab"], cx);
        assert_eq!(front(window), "Query 2", "from the last group to the first");
        keys(window, &["ctrl-shift-tab"], cx);
        assert_eq!(front(window), "Query 1");
        keys(window, &["cmd-shift-[", "ctrl-shift-tab"], cx);
        assert_eq!(open_group(window), "a");
        assert_eq!(front(window), "Query 3", "the last tab of the group before");
    });
}

#[gpui_kit::test]
async fn the_number_keys_count_in_the_open_group(cx: &mut TestAppContext) {
    let saved = connections(&["a", "b"]);
    let window = window_with(cx, &saved, 2).await;
    for _ in 0..3 {
        new_tab_on(cx, window, 0);
    }
    new_tab_on(cx, window, 1);
    act(cx, window, |window, cx| {
        window.click(group(0), cx);
        keys(window, &["cmd-1"], cx);
        assert_eq!(front(window), "Query 2");
        keys(window, &["cmd-3"], cx);
        assert_eq!(front(window), "Query 4");
        keys(window, &["cmd-4"], cx);
        assert_eq!(front(window), "Query 4", "a has three tabs");
        assert_eq!(open_group(window), "a");
        keys(window, &["cmd-1", "cmd-9"], cx);
        assert_eq!(front(window), "Query 4", "⌘9: the last tab of the group");
        window.click(group(1), cx);
        keys(window, &["cmd-1"], cx);
        assert_eq!(front(window), "Query 5");
        keys(window, &["cmd-2"], cx);
        assert_eq!(front(window), "Query 5");
        assert_eq!(open_group(window), "b");
    });
}

#[gpui_kit::test]
async fn close_group_closes_each_tab_and_stops_at_cancel(cx: &mut TestAppContext) {
    let saved = connections(&["a", "b"]);
    let window = window_with(cx, &saved, 2).await;
    new_tab_on(cx, window, 0);
    act(cx, window, |window, cx| type_text(window, "select 2;", cx));
    new_tab_on(cx, window, 0);
    new_tab_on(cx, window, 0);
    act(cx, window, |window, cx| type_text(window, "select 4;", cx));
    new_tab_on(cx, window, 1);
    act(cx, window, |window, cx| {
        assert_eq!(open_group(window), "b");
        group_menu(window, 0, "group-close", cx);
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "close-dialog"), "Query 2 has text");
        assert_eq!(open_group(window), "a");
        assert_eq!(front(window), "Query 2");
        window.within("close-dialog").click("cancel", cx);
    });
    act(cx, window, |window, cx| {
        assert!(!shows(window, "close-dialog"));
        assert_eq!(
            tabs(window),
            ["Query 2", "Query 3", "Query 4"],
            "Cancel keeps them"
        );
        group_menu(window, 0, "group-close", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(front(window), "Query 2");
        window.click("discard", cx);
    });
    act(cx, window, |window, cx| {
        assert!(
            shows(window, "close-dialog"),
            "Query 3 closed without asking, Query 4 asks"
        );
        assert_eq!(tabs(window), ["Query 4"]);
        window.click("discard", cx);
    });
    act(cx, window, |window, cx| {
        assert!(!shows(window, "close-dialog"));
        assert_eq!(groups(window), ["b", "No Connection"]);
        assert_eq!(open_group(window), "b", "the group after a");
        group_menu(window, 0, "group-close-others", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(groups(window), ["b"]);
        assert_eq!(tabs(window), ["Query 5"]);
        window.right_click(group(0), cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("group-close-others").disabled(),
            Some(true),
            "one group: no other to close"
        );
        window.click("group-close", cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(groups(window), ["No Connection"], "no tab left: a new one");
        assert_eq!(tabs(window), ["Query 1"]);
    });
}

#[gpui_kit::test]
async fn close_other_groups_from_a_closed_group_opens_it(cx: &mut TestAppContext) {
    let saved = connections(&["a", "b"]);
    let window = window_with(cx, &saved, 2).await;
    new_tab_on(cx, window, 0);
    new_tab_on(cx, window, 1);
    act(cx, window, |window, cx| {
        group_menu(window, 0, "group-close-others", cx)
    });
    act(cx, window, |window, _| {
        assert_eq!(groups(window), ["a"]);
        assert_eq!(tabs(window), ["Query 2"]);
        assert_eq!(front(window), "Query 2");
    });
}

#[gpui_kit::test]
async fn a_click_on_a_connection_in_the_sidebar_opens_its_group(cx: &mut TestAppContext) {
    let saved = connections(&["a", "b", "c"]);
    let window = window_with(cx, &saved, 3).await;
    new_tab_on(cx, window, 0);
    new_tab_on(cx, window, 1);
    act(cx, window, |window, _| assert_eq!(open_group(window), "b"));
    press(cx, window, 0);
    act(cx, window, |window, cx| {
        assert_eq!(open_group(window), "a");
        assert_eq!(front(window), "Query 2");
        keys(window, &["down"], cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(window.find(row(1)).selected(), Some(true));
        assert_eq!(open_group(window), "a", "the arrow keys only select");
    });
    press(cx, window, 2);
    act(cx, window, |window, cx| {
        assert_eq!(open_group(window), "a", "c has no tab");
        assert_eq!(window.find(row(2)).selected(), Some(true));
        window.click(("tree-toggle", 1usize), cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(
            open_group(window),
            "a",
            "the arrow opens the tree, not the group"
        );
    });
    let schema = ("tree-row", 2usize);
    settle(cx, window, "the schema of b", |window, _| {
        window
            .try_find(schema)
            .is_some_and(|found| found.label() == Some("main"))
    })
    .await;
    act(cx, window, |window, cx| window.click(schema, cx));
    act(cx, window, |window, _| {
        assert_eq!(
            open_group(window),
            "a",
            "a click on a schema leaves the group"
        );
    });
    press(cx, window, 1);
    act(cx, window, |window, _| assert_eq!(open_group(window), "b"));
}

#[gpui_kit::test]
async fn a_label_says_its_connection_and_its_tabs(cx: &mut TestAppContext) {
    let saved = connections(&["b"]);
    let (config, _) = ConnectionConfig::from_url(&sqlite_url("a.sqlite")).unwrap();
    saved
        .store
        .add(
            "a",
            &config,
            AddOptions {
                environment: Some(Environment::built_in()[0].id),
                ..AddOptions::default()
            },
            None,
            Prompt::Never,
        )
        .unwrap();
    let window = window_with(cx, &saved, 2).await;
    for _ in 0..7 {
        new_tab_on(cx, window, 0);
    }
    new_tab_on(cx, window, 1);
    act(cx, window, |window, cx| {
        assert_eq!(label(window, ("tab-group-color", 0usize)), "Red");
        assert_eq!(
            label(window, ("tab-group-color", 1usize)),
            "Gray",
            "no environment"
        );
        assert_eq!(label(window, ("tab-group-color", 2usize)), "Gray");
        window.hover(group(0), cx);
    });
    later(cx, 1.);
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, ("tab-group-tooltip", 0usize)),
            "a · SQLite · Production\n\
             7 tabs: Query 2, Query 3, Query 4, Query 5, Query 6 and 2 more"
        );
        window.hover(group(2), cx);
    });
    later(cx, 1.);
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, ("tab-group-tooltip", 2usize)),
            "No Connection\n1 tab: Query 1"
        );
    });
}

#[gpui_kit::test]
async fn a_deleted_connection_keeps_its_group_in_gray(cx: &mut TestAppContext) {
    let saved = connections(&["a"]);
    let window = window_with(cx, &saved, 1).await;
    new_tab_on(cx, window, 0);
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-delete", cx);
    });
    act(cx, window, |window, cx| window.click("confirm-delete", cx));
    settle(cx, window, "the notice", |window, _| {
        shows(window, "deleted-notice")
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(groups(window), ["a", "No Connection"]);
        assert_eq!(label(window, ("tab-group-color", 0usize)), "Gray");
        window.hover(group(0), cx);
    });
    later(cx, 1.);
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, ("tab-group-tooltip", 0usize)),
            "a · Deleted\n1 tab: Query 2"
        );
    });
}

#[gpui_kit::test]
async fn the_tabs_shrink_then_the_strip_scrolls_to_the_tab_in_front(cx: &mut TestAppContext) {
    let long = "a connection with a name longer than its label";
    let saved = connections(&[long, "b"]);
    let window = window_with(cx, &saved, 2).await;
    new_tab_on(cx, window, 0);
    act(cx, window, |window, _| {
        let fill = window.find(("tab-group-color", 0usize)).bounds().size.width;
        assert!(
            fill > px(150.) && fill <= px(160.5),
            "a long name is cut at 160 px: {fill:?}"
        );
    });
    for _ in 0..13 {
        new_tab_on(cx, window, 0);
    }
    new_tab_on(cx, window, 1);
    act(cx, window, |window, cx| {
        window.click(group(0), cx);
        window.render_frame(cx);
        let strip = window.find("tab-strip").bounds();
        for ix in 0..14 {
            let width = window.find(tab(ix)).bounds().size.width;
            assert!(width >= px(95.5), "tab {ix} is {width:?} wide");
            assert!(width < px(120.), "tab {ix} shrank: {width:?}");
        }
        let long_label = window.find(group(0)).bounds().size.width;
        assert!(
            long_label >= px(79.5) && long_label < px(100.),
            "a label gives up room to 80 px once the tabs are at 96: {long_label:?}"
        );
        let short_label = window.find(group(1)).bounds().size.width;
        assert!(
            short_label < px(79.5),
            "a short label keeps its own width: {short_label:?}"
        );

        let shown = |window: &Window, ix: usize| {
            let bounds = window.find(tab(ix)).bounds();
            bounds.left() >= strip.left() - px(0.5) && bounds.right() <= strip.right() + px(0.5)
        };
        assert_eq!(front(window), "Query 15");
        assert!(shown(window, 13), "the tab in front is in view");
        assert!(!shown(window, 0), "the strip is full");
        keys(window, &["cmd-1"], cx);
        window.render_frame(cx);
        assert!(shown(window, 0), "⌘1 scrolls to the first tab");
        keys(window, &["cmd-9"], cx);
        window.render_frame(cx);
        assert!(shown(window, 13), "⌘9 scrolls to the last");
        let before = window.find(tab(13)).bounds().left();
        window.scroll(
            "tab-strip",
            ScrollDelta::Pixels(point(px(0.), px(200.))),
            cx,
        );
        window.render_frame(cx);
        let after = window.find(tab(13)).bounds().left();
        assert!(
            after > before,
            "the wheel scrolls the strip sideways: {before:?} → {after:?}"
        );
    });
}

#[gpui_kit::test]
async fn an_old_workspace_comes_back_in_groups(cx: &mut TestAppContext) {
    let saved = connections(&["a", "b"]);
    let ids: Vec<_> = saved.list().into_iter().map(|saved| saved.id).collect();
    let mut workspaces = Workspaces::open(Some(empty_dir().join("workspace")));
    let keys_of = [Some(ids[0]), Some(ids[1]), None, Some(ids[0]), Some(ids[1])];
    let tabs_of: Vec<Tab> = keys_of
        .iter()
        .enumerate()
        .map(|(ix, connection)| {
            let mut record = Tab::new(
                TabId::new(),
                TabKind::Draft {
                    title: format!("Query {}", ix + 1),
                },
            );
            record.connection = *connection;
            record
        })
        .collect();
    workspaces.index.active = Some(tabs_of[3].id);
    workspaces.index.tabs = tabs_of;
    start(cx, &saved, Some(workspaces));
    let window = open_window(cx);
    settle(cx, window, "the rows", |window, _| {
        window.try_find(row(1)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(groups(window), ["a", "b", "No Connection"]);
        assert_eq!(open_group(window), "a");
        assert_eq!(tabs(window), ["Query 1", "Query 4"]);
        assert_eq!(front(window), "Query 4", "the tab in front comes back");
        window.click(group(1), cx);
        window.render_frame(cx);
        assert_eq!(tabs(window), ["Query 2", "Query 5"]);
        assert_eq!(
            front(window),
            "Query 2",
            "a group not shown since the start opens at its first tab"
        );
    });
}
