//! Folders of connections and Duplicate in the window: the tree with folders, New Folder and
//! Rename… in place, the three right-click menus, Delete Folder…, Move to Folder…, the filter, the
//! plug of a closed folder, the open folders in `workspace.json`, the Folder field, the toolbar's
//! picker and Duplicate. SQLite files in the temp directory; no server.

use std::sync::Arc;

use gpui_kit::test::{ElementSnapshot, TestWindowExt as _};
use gpui_kit::{AnyWindowHandle, App, ElementId, ScrollDelta, TestAppContext, Window, point, px};
use qd_core::{ConnectionConfig, SshAuth, SshConfig};
use qd_desktop::tree::NodeKey;
use qd_desktop::workspace::Workspaces;
use qd_store::{
    AddOptions, ConnectionStore, FolderChoice, FolderId, MemorySecrets, Prompt, SecretError,
    SecretStore,
};
use secrecy::SecretString;

#[allow(dead_code)]
mod common;

use common::folders::*;
use common::*;

/// The name field of a folder, when one is being named.
fn name_field(window: &Window, cx: &App) -> Option<ElementSnapshot> {
    (0..tree_rows(window, cx).len()).find_map(|ix| window.try_find(("tree-rename-input", ix)))
}

fn place_of_field(window: &Window, cx: &App) -> ElementId {
    (0..tree_rows(window, cx).len())
        .map(|ix| ElementId::from(("tree-rename-input", ix)))
        .find(|id| window.try_find(id.clone()).is_some())
        .expect("a name field")
}

/// Folders before connections, each by name, with the connections inside counted; `→` opens, `←`
/// closes or goes up, `Enter` and a double click open and close; an open empty folder says so.
#[gpui_kit::test]
async fn folders_stand_first_and_open_from_the_keys(cx: &mut TestAppContext) {
    let tree = acme();
    let window = opened(cx, &tree.saved).await;
    act(cx, window, |window, cx| {
        assert_eq!(
            outline(window, cx),
            ["+ Acme (4)", "+ Delta Foods (0)", "+ analytics : SQLite"]
        );
        let acme = at(window, &["Acme"], cx);
        assert_eq!(window.find(acme.clone()).label(), Some("Acme"));
        assert_eq!(window.find(acme.clone()).expanded(), Some(false));
        window.click(acme, cx);
        keys(window, &["right"], cx);
        assert_eq!(
            outline(window, cx),
            [
                "- Acme (4)",
                "  + Blog (1)",
                "  + Shop (2)",
                "  + crm-prod : SQLite",
                "+ Delta Foods (0)",
                "+ analytics : SQLite"
            ]
        );
        keys(window, &["right"], cx);
        assert_eq!(selected(window, cx), Some(NodeKey::Folder(tree.blog.id)));
        keys(window, &["left"], cx);
        assert_eq!(
            selected(window, cx),
            Some(NodeKey::Folder(tree.acme.id)),
            "← on a closed folder goes up"
        );
        keys(window, &["left"], cx);
        assert!(!is_open(window, cx, &["Acme"]));
        keys(window, &["enter"], cx);
        assert!(is_open(window, cx, &["Acme"]), "Enter opens");
        keys(window, &["enter"], cx);
        assert!(!is_open(window, cx, &["Acme"]), "and closes");

        let delta = at(window, &["Delta Foods"], cx);
        window.double_click(delta, cx);
        window.render_frame(cx);
        assert!(is_open(window, cx, &["Delta Foods"]));
        let below = ix_of(window, &["Delta Foods"], cx) + 1;
        assert_eq!(outline(window, cx)[below], "  No connections.");
        assert_eq!(
            window.find(("tree-row", below)).label(),
            Some("No connections.")
        );
    });
}

/// The open folders go to `workspace.json`, in the order of `connections.toml`.
#[gpui_kit::test]
async fn the_open_folders_are_kept_in_the_workspace(cx: &mut TestAppContext) {
    let tree = acme();
    let root = empty_dir();
    start(
        cx,
        &tree.saved,
        Some(Workspaces::open(Some(root.join("workspace")))),
    );
    let window = open_window(cx);
    shown(cx, window).await;
    act(cx, window, |window, cx| {
        open_node(window, &["Delta Foods"], cx);
        open_node(window, &["Acme"], cx);
        open_node(window, &["Acme", "Shop"], cx);
    });
    let file = root.join("workspace").join("workspace.json");
    let read = || {
        std::fs::read_to_string(&file)
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .map(|json| json["open_folders"].clone())
    };
    let expected = serde_json::json!([
        tree.acme.id.to_string(),
        tree.shop.id.to_string(),
        tree.delta.id.to_string()
    ]);
    file_says(cx, "three open folders", || {
        read() == Some(expected.clone())
    })
    .await;
    act(cx, window, |window, cx| {
        open_node(window, &["Acme"], cx);
    });
    let expected = serde_json::json!([tree.shop.id.to_string(), tree.delta.id.to_string()]);
    file_says(cx, "Acme closed, Shop kept open under it", || {
        read() == Some(expected.clone())
    })
    .await;
}

/// The folders `workspace.json` names open with the window; an id not in the file is dropped at the
/// next write; a closed folder's open folder stays hidden until it opens.
#[gpui_kit::test]
async fn the_window_opens_the_folders_the_workspace_names(cx: &mut TestAppContext) {
    let tree = acme();
    let root = empty_dir();
    let dir = root.join("workspace");
    std::fs::create_dir_all(&dir).unwrap();
    let gone = FolderId::new();
    std::fs::write(
        dir.join("workspace.json"),
        format!(
            r#"{{"version": 1, "open_folders": ["{}", "{gone}", "{}"], "later": {{"kept": true}}}}"#,
            tree.acme.id, tree.blog.id
        ),
    )
    .unwrap();
    start(cx, &tree.saved, Some(Workspaces::open(Some(dir.clone()))));
    let window = open_window(cx);
    shown(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(
            &outline(window, cx)[..4],
            [
                "- Acme (4)",
                "  - Blog (1)",
                "    + blog-dev : SQLite",
                "  + Shop (2)"
            ]
        );
        open_node(window, &["Delta Foods"], cx);
    });
    let file = dir.join("workspace.json");
    file_says(cx, "the gone folder dropped", || {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        text.contains(&tree.delta.id.to_string()) && !text.contains(&gone.to_string())
    })
    .await;
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(
        text.contains("\"later\""),
        "a key 0.6 does not know stays: {text}"
    );
}

/// New Folder goes in the folder of the row picked, or inside the folder picked; the name is typed
/// in place; a name the folder has, without regard to case, or one with `/`, keeps the field open
/// with why under it; `Esc` and an empty name drop the new folder.
#[gpui_kit::test]
async fn new_folder_is_named_in_place(cx: &mut TestAppContext) {
    let tree = acme();
    let window = opened(cx, &tree.saved).await;
    act(cx, window, |window, cx| {
        open_node(window, &["Acme"], cx);
        let crm = at(window, &["Acme", "crm-prod"], cx);
        window.click(crm, cx);
        window.click("new-folder-icon", cx);
        window.render_frame(cx);
        assert_eq!(
            outline(window, cx)[..5],
            [
                "- Acme (4)",
                "  + Blog (1)",
                "  + New Folder",
                "  + Shop (2)",
                "  + crm-prod : SQLite"
            ]
        );
        assert_eq!(name_field(window, cx).unwrap().focused(), Some(true));
        assert_eq!(
            selected(window, cx),
            Some(NodeKey::NewFolder(Some(tree.acme.id)))
        );
        type_text(window, "shop", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            outline(window, cx)[3],
            "  problem: Acme already has a folder named shop."
        );
        keys(window, &["enter"], cx);
        assert!(name_field(window, cx).is_some(), "the field stays open");
        keys(window, &["cmd-a"], cx);
        type_text(window, "Web/Old", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            outline(window, cx)[3],
            "  problem: A folder name cannot contain /."
        );
        keys(window, &["cmd-a"], cx);
        type_text(window, "  Web ", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(outline(window, cx)[3], "  + Shop (2)", "the reason goes");
        keys(window, &["enter"], cx);
    });
    let saved = &tree.saved;
    file_says(cx, "Web in Acme", || {
        folder_named(saved, "Web").is_some_and(|web| web.parent == Some(tree.acme.id))
    })
    .await;
    let web = folder_named(saved, "Web").unwrap();
    settle(cx, window, "Web picked", |window, cx| {
        selected(window, cx) == Some(NodeKey::Folder(web.id))
    })
    .await;
    act(cx, window, |window, cx| {
        assert!(name_field(window, cx).is_none());
        window.click("new-folder-icon", cx);
        window.render_frame(cx);
        assert!(
            is_open(window, cx, &["Acme", "Web"]),
            "inside the folder picked"
        );
        assert_eq!(selected(window, cx), Some(NodeKey::NewFolder(Some(web.id))));
        keys(window, &["escape"], cx);
        assert!(name_field(window, cx).is_none());
        assert_eq!(selected(window, cx), Some(NodeKey::Folder(web.id)));

        let analytics = at(window, &["analytics"], cx);
        window.click(analytics.clone(), cx);
        window.click("new-folder-icon", cx);
        window.render_frame(cx);
        assert_eq!(selected(window, cx), Some(NodeKey::NewFolder(None)));
        keys(window, &["escape"], cx);
        assert_eq!(
            window.find(analytics).selected(),
            Some(true),
            "the row picked before"
        );
        window.click("new-folder-icon", cx);
        window.render_frame(cx);
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, "   ", cx);
        keys(window, &["enter"], cx);
    });
    act(cx, window, |window, cx| {
        assert!(name_field(window, cx).is_none());
    });
    pause(cx).await;
    assert_eq!(folders_of(saved).len(), 5, "nothing typed, nothing saved");
}

/// A press on the space under the tree unpicks the row: New Folder and New Connection go to the
/// top, the tab stays; a row that only says something is not that space, and a name that cannot be
/// kept stays to be corrected.
#[gpui_kit::test]
async fn the_space_under_the_tree_unpicks_the_row(cx: &mut TestAppContext) {
    let tree = acme();
    let saved = &tree.saved;
    let window = opened(cx, saved).await;
    act(cx, window, |window, cx| {
        let analytics = at(window, &["analytics"], cx);
        window.double_click(analytics, cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["Query 2"]);
        open_node(window, &["Delta Foods"], cx);
        let delta = Some(NodeKey::Folder(tree.delta.id));
        assert_eq!(selected(window, cx), delta);
        let note = ix_of(window, &["Delta Foods"], cx) + 1;
        window.click(("tree-row", note), cx);
        window.render_frame(cx);
        assert_eq!(selected(window, cx), delta, "a press on No connections.");

        window.click("connections", cx);
        window.render_frame(cx);
        assert!(selected(window, cx).is_none());
        assert_eq!(tabs(window), ["Query 2"], "the tab stays");
        assert!(label(window, "status-connection").starts_with("analytics"));
        window.click("new-folder-icon", cx);
        window.render_frame(cx);
        assert_eq!(selected(window, cx), Some(NodeKey::NewFolder(None)));
        type_text(window, "acme", cx);
    });
    act(cx, window, |window, cx| window.click("connections", cx));
    act(cx, window, |window, cx| {
        assert_eq!(
            selected(window, cx),
            Some(NodeKey::NewFolder(None)),
            "the name cannot be kept: its row stays picked"
        );
        let field = place_of_field(window, cx);
        window.click(field, cx);
        keys(window, &["cmd-a"], cx);
        type_text(window, "Ops", cx);
        keys(window, &["enter"], cx);
    });
    file_says(cx, "Ops at the top", || {
        folder_named(saved, "Ops").is_some_and(|ops| ops.parent.is_none())
    })
    .await;
    settle(cx, window, "Ops picked", |window, cx| {
        selected(window, cx) == folder_named(saved, "Ops").map(|ops| NodeKey::Folder(ops.id))
    })
    .await;

    act(cx, window, |window, cx| {
        window.click("connections", cx);
        window.render_frame(cx);
        window.dispatch_action(Box::new(qd_desktop::NewFolder), cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            selected(window, cx),
            Some(NodeKey::NewFolder(None)),
            "from the File menu too"
        );
        keys(window, &["escape"], cx);
        let acme = at(window, &["Acme"], cx);
        window.click(acme, cx);
        window.click("connections", cx);
        window.render_frame(cx);
        keys(window, &["cmd-n"], cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(label(window, "field-folder"), "No Folder");
    });
}

/// A tree longer than the sidebar ends with a row's height of empty space, so there is always
/// somewhere to press.
#[gpui_kit::test]
async fn a_long_tree_ends_with_space_to_press(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let folder = saved.store.add_folder("Acme", None).unwrap();
    for n in 10..70 {
        add_in(&saved, &format!("db-{n}"), None);
    }
    let window = opened(cx, &saved).await;
    act(cx, window, |window, cx| {
        let acme = at(window, &["Acme"], cx);
        window.click(acme, cx);
        window.render_frame(cx);
        assert_eq!(selected(window, cx), Some(NodeKey::Folder(folder.id)));
        window.click("connections", cx);
        window.render_frame(cx);
        assert!(
            selected(window, cx).is_some_and(|key| key.connection().is_some()),
            "rows fill the sidebar: the press is on one"
        );

        let down = ScrollDelta::Pixels(point(px(0.), px(-10_000.)));
        window.scroll("connections", down, cx);
        window.render_frame(cx);
        let last = at(window, &["db-69"], cx);
        let row = window.find(last).bounds();
        let list = window.find("connections").bounds();
        let space = list.bottom() - row.bottom();
        assert!(space >= row.size.height, "{space:?} under the last row");
        let under = |y| point(list.size.width / 2., row.bottom() - list.top() + y);
        window.click_at("connections", under(px(-2.)), cx);
        window.render_frame(cx);
        assert!(selected(window, cx).is_some(), "the foot of the last row");
        window.click_at("connections", under(px(2.)), cx);
        window.render_frame(cx);
        assert!(selected(window, cx).is_none());
    });
}

/// New Folder again, from the button or the File menu, keeps the name typed so far; the new field
/// keeps its row picked when the first folder is saved, and `Esc` picks the row from before the
/// first.
#[gpui_kit::test]
async fn new_folder_again_keeps_the_name_typed(cx: &mut TestAppContext) {
    let tree = acme();
    let saved = &tree.saved;
    let window = opened(cx, saved).await;
    act(cx, window, |window, cx| {
        let analytics = at(window, &["analytics"], cx);
        window.click(analytics, cx);
        window.click("new-folder-icon", cx);
        window.render_frame(cx);
        type_text(window, "Ops", cx);
    });
    act(cx, window, |window, cx| window.click("new-folder-icon", cx));
    file_says(cx, "Ops", || folder_named(saved, "Ops").is_some()).await;
    settle(cx, window, "Ops on the tree", |window, cx| {
        find(window, cx, &["Ops"]).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(selected(window, cx), Some(NodeKey::NewFolder(None)));
        assert_eq!(name_field(window, cx).unwrap().focused(), Some(true));
        type_text(window, "Web", cx);
        window.dispatch_action(Box::new(qd_desktop::NewFolder), cx);
    });
    file_says(cx, "Web", || folder_named(saved, "Web").is_some()).await;
    settle(cx, window, "Web on the tree", |window, cx| {
        find(window, cx, &["Web"]).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(name_field(window, cx).unwrap().focused(), Some(true));
        type_text(window, "ops", cx);
        window.dispatch_action(Box::new(qd_desktop::NewFolder), cx);
    });
    act(cx, window, |window, cx| {
        assert!(
            outline(window, cx)
                .iter()
                .any(|row| row == "problem: There is already a folder named ops."),
            "a name that cannot be kept stays to be corrected"
        );
        keys(window, &["escape"], cx);
        assert!(name_field(window, cx).is_none());
        let analytics = at(window, &["analytics"], cx);
        assert_eq!(window.find(analytics).selected(), Some(true));
    });
    pause(cx).await;
    assert_eq!(folders_of(saved).len(), 6);
}

/// New Folder at the top takes the next free number.
#[gpui_kit::test]
async fn a_new_folder_takes_the_next_free_number(cx: &mut TestAppContext) {
    let saved = store(&[]);
    saved.store.add_folder("New Folder", None).unwrap();
    let window = opened(cx, &saved).await;
    act(cx, window, |window, cx| {
        window.click("new-folder-icon", cx);
        window.render_frame(cx);
        assert_eq!(outline(window, cx), ["+ New Folder (0)", "+ New Folder 2"]);
        keys(window, &["enter"], cx);
    });
    file_says(cx, "New Folder 2", || {
        folder_named(&saved, "New Folder 2").is_some()
    })
    .await;
}

/// Rename… edits the name in place, as for a query; an empty name keeps the old one, a name another
/// folder there has keeps the field open, `Esc` changes nothing.
#[gpui_kit::test]
async fn rename_edits_a_folder_in_place(cx: &mut TestAppContext) {
    let tree = acme();
    let saved = &tree.saved;
    let window = opened(cx, saved).await;
    act(cx, window, |window, cx| {
        let acme = at(window, &["Acme"], cx);
        window.right_click(acme, cx);
        window.render_frame(cx);
        window.click("menu-rename-folder", cx);
        window.render_frame(cx);
        assert_eq!(name_field(window, cx).unwrap().focused(), Some(true));
        type_text(window, "delta foods", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            outline(window, cx)[1],
            "problem: There is already a folder named delta foods."
        );
        keys(window, &["escape"], cx);
        assert!(name_field(window, cx).is_none());
        assert_eq!(outline(window, cx)[0], "+ Acme (4)");

        let acme = at(window, &["Acme"], cx);
        window.right_click(acme, cx);
        window.render_frame(cx);
        window.click("menu-rename-folder", cx);
        window.render_frame(cx);
        keys(window, &["cmd-a", "backspace", "enter"], cx);
    });
    act(cx, window, |window, cx| {
        assert!(name_field(window, cx).is_none());
    });
    pause(cx).await;
    assert!(
        folder_named(saved, "Acme").is_some(),
        "empty keeps the name"
    );
    act(cx, window, |window, cx| {
        let acme = at(window, &["Acme"], cx);
        window.right_click(acme, cx);
        window.render_frame(cx);
        window.click("menu-rename-folder", cx);
        window.render_frame(cx);
        type_text(window, "Acme Corp", cx);
        keys(window, &["enter"], cx);
    });
    file_says(cx, "Acme Corp", || {
        folder_named(saved, "Acme Corp").is_some_and(|folder| folder.id == tree.acme.id)
    })
    .await;
    settle(cx, window, "the row renamed", |window, cx| {
        outline(window, cx).first().map(String::as_str) == Some("+ Acme Corp (4)")
    })
    .await;
}

/// A connection's menu in three groups with Duplicate and Move to Folder…; a folder's; the space
/// under the tree's. New Connection… of a folder makes the connection in it.
#[gpui_kit::test]
async fn the_menus_of_a_connection_a_folder_and_the_space_under_the_tree(cx: &mut TestAppContext) {
    let tree = acme();
    let window = opened(cx, &tree.saved).await;
    act(cx, window, |window, cx| {
        let analytics = at(window, &["analytics"], cx);
        window.right_click(analytics, cx);
        window.render_frame(cx);
        assert_eq!(
            menu_items(window, MENU_IDS),
            [
                "menu-new-tab",
                "menu-refresh",
                "menu-test",
                "menu-disconnect",
                "menu-edit",
                "menu-duplicate",
                "menu-move-to-folder",
                "menu-delete"
            ]
        );
        keys(window, &["escape"], cx);

        let acme = at(window, &["Acme"], cx);
        window.right_click(acme, cx);
        window.render_frame(cx);
        assert_eq!(
            menu_items(window, MENU_IDS),
            [
                "menu-new-connection",
                "menu-new-folder",
                "menu-rename-folder",
                "menu-move-to-folder",
                "menu-delete-folder"
            ]
        );
        assert_eq!(
            window.find("menu-delete-folder").label(),
            Some("Delete Folder…")
        );
        keys(window, &["escape"], cx);

        window.right_click("connections", cx);
        window.render_frame(cx);
        assert_eq!(
            menu_items(window, MENU_IDS),
            ["menu-new-connection", "menu-new-folder"]
        );
        assert_eq!(
            selected(window, cx),
            Some(NodeKey::Folder(tree.acme.id)),
            "the row picked stays"
        );
        window.click("menu-new-folder", cx);
        window.render_frame(cx);
        assert_eq!(
            selected(window, cx),
            Some(NodeKey::NewFolder(None)),
            "under the tree, at the top"
        );
        keys(window, &["escape"], cx);

        let acme = at(window, &["Acme"], cx);
        window.right_click(acme, cx);
        window.render_frame(cx);
        window.click("menu-new-connection", cx);
    });
    act(cx, window, |window, _| {
        assert!(shows(window, "connection-dialog"));
        assert_eq!(label(window, "field-folder"), "Acme");
    });
}

/// What is inside goes up a level, a folder of a name already there getting a number; Cancel is the
/// button of `Enter`; an empty folder goes without asking.
#[gpui_kit::test]
async fn deleting_a_folder_moves_what_is_inside_up(cx: &mut TestAppContext) {
    let tree = acme();
    let saved = &tree.saved;
    saved.store.add_folder("Old", Some(tree.acme.id)).unwrap();
    let old = saved.store.add_folder("old", Some(tree.shop.id)).unwrap();
    let window = opened(cx, saved).await;
    act(cx, window, |window, cx| {
        open_node(window, &["Acme"], cx);
        let shop = at(window, &["Acme", "Shop"], cx);
        window.right_click(shop, cx);
        window.render_frame(cx);
        window.click("menu-delete-folder", cx);
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "delete-folder-dialog"));
        assert_eq!(label(window, "delete-folder-title"), "Delete Shop?");
        assert_eq!(
            label(window, "delete-folder-explanation"),
            "No connection is deleted. Its 2 connections and 1 folder move to Acme."
        );
        let renamed: Vec<String> = window
            .find_all("delete-folder-renamed")
            .iter()
            .map(|found| found.label().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(
            renamed,
            ["Acme already has a folder named old, so the one from Shop becomes old 2."]
        );
        opens_on(
            window,
            "delete-folder-dialog",
            "cancel",
            &["confirm-delete-folder"],
        );
        keys(window, &["enter"], cx);
    });
    act(cx, window, |window, cx| {
        assert!(!shows(window, "delete-folder-dialog"), "Enter is Cancel");
        let shop = at(window, &["Acme", "Shop"], cx);
        window.right_click(shop, cx);
        window.render_frame(cx);
        window.click("menu-delete-folder", cx);
    });
    act(cx, window, |window, cx| {
        window.click("confirm-delete-folder", cx)
    });
    file_says(cx, "Shop deleted", || folder_named(saved, "Shop").is_none()).await;
    for name in ["shop-dev", "shop-prod"] {
        assert_eq!(connection(saved, name).unwrap().folder, Some(tree.acme.id));
    }
    let renamed = folders_of(saved)
        .into_iter()
        .find(|folder| folder.id == old.id)
        .unwrap();
    assert_eq!(
        (renamed.name.as_str(), renamed.parent),
        ("old 2", Some(tree.acme.id))
    );
    settle(cx, window, "Acme picked", |window, cx| {
        selected(window, cx) == Some(NodeKey::Folder(tree.acme.id))
            && find(window, cx, &["Acme", "Shop"]).is_none()
    })
    .await;

    act(cx, window, |window, cx| {
        let delta = at(window, &["Delta Foods"], cx);
        window.right_click(delta, cx);
        window.render_frame(cx);
        window.click("menu-delete-folder", cx);
    });
    act(cx, window, |window, _| {
        assert!(!shows(window, "delete-folder-dialog"), "empty: no question");
    });
    file_says(cx, "Delta Foods deleted", || {
        folder_named(saved, "Delta Foods").is_none()
    })
    .await;
}

/// Move to Folder… starts on the folder the connection is in; the filter finds folders and keeps
/// the folders above them; ↑ ↓ choose; `Enter` moves, and the tree picks the connection in its
/// folder, opened.
#[gpui_kit::test]
async fn move_to_folder_moves_a_connection(cx: &mut TestAppContext) {
    let tree = acme();
    let saved = &tree.saved;
    let window = opened(cx, saved).await;
    act(cx, window, |window, cx| {
        open_node(window, &["Acme"], cx);
        open_node(window, &["Acme", "Shop"], cx);
        let dev = at(window, &["Acme", "Shop", "shop-dev"], cx);
        window.right_click(dev, cx);
        window.render_frame(cx);
        window.click("menu-move-to-folder", cx);
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "move-folder-dialog"));
        assert_eq!(label(window, "move-folder-title"), "Move shop-dev");
        assert_eq!(
            move_rows(window),
            ["No Folder", "Acme", "Blog", "* Shop", "Delta Foods"]
        );
        assert_eq!(window.find("move-folder-filter").focused(), Some(true));
        type_text(window, "BLO", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            move_rows(window),
            ["* Acme", "Blog"],
            "the choice stays shown"
        );
        keys(window, &["down"], cx);
        assert_eq!(move_rows(window), ["Acme", "* Blog"]);
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, "zz", cx);
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "move-folder-nothing"));
        assert!(label(window, "move-folder-nothing").contains("zz"));
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, "blog", cx);
    });
    act(cx, window, |window, cx| {
        keys(window, &["down", "enter"], cx);
    });
    file_says(cx, "shop-dev in Blog", || {
        connection(saved, "shop-dev").unwrap().folder == Some(tree.blog.id)
    })
    .await;
    settle(cx, window, "shop-dev picked in Blog", |window, cx| {
        is_open(window, cx, &["Acme", "Blog"])
            && find(window, cx, &["Acme", "Blog", "shop-dev"]).is_some()
            && !shows(window, "move-folder-dialog")
    })
    .await;

    // No Folder: to the top.
    act(cx, window, |window, cx| {
        let dev = at(window, &["Acme", "Blog", "shop-dev"], cx);
        window.right_click(dev, cx);
        window.render_frame(cx);
        window.click("menu-move-to-folder", cx);
    });
    act(cx, window, |window, cx| {
        keys(window, &["up", "up"], cx);
        assert_eq!(move_rows(window)[0], "* No Folder");
        window.click("move-folder-move", cx);
    });
    file_says(cx, "shop-dev at the top", || {
        connection(saved, "shop-dev").unwrap().folder.is_none()
    })
    .await;
}

/// A folder moves with what is in it; it cannot go into itself or a folder inside it; a folder of
/// its name where it would go stops the move; New Folder makes the folder to move to.
#[gpui_kit::test]
async fn move_to_folder_moves_a_folder(cx: &mut TestAppContext) {
    let tree = acme();
    let saved = &tree.saved;
    let inner = saved.store.add_folder("Old", Some(tree.shop.id)).unwrap();
    saved.store.add_folder("Shop", Some(tree.delta.id)).unwrap();
    let window = opened(cx, saved).await;
    act(cx, window, |window, cx| {
        open_node(window, &["Acme"], cx);
        let shop = at(window, &["Acme", "Shop"], cx);
        window.right_click(shop, cx);
        window.render_frame(cx);
        window.click("menu-move-to-folder", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "move-folder-title"), "Move Shop");
        assert_eq!(
            move_rows(window),
            ["No Folder", "* Acme", "Delta Foods"],
            "the folder it is in"
        );
        keys(window, &["right"], cx);
        assert_eq!(
            move_rows(window),
            ["No Folder", "* Acme", "Blog", "Shop", "Delta Foods"]
        );
        let shop = move_choice(window, "Shop");
        window.click(("move-folder-toggle", shop), cx);
        window.render_frame(cx);
        let old = move_choice(window, "Old");
        window.click(("move-folder-row", old), cx);
        window.render_frame(cx);
        assert_eq!(
            move_rows(window)[1],
            "* Acme",
            "Old, inside Shop, is not a choice"
        );
        let delta = move_choice(window, "Delta Foods");
        window.click(("move-folder-row", delta), cx);
        window.render_frame(cx);
        keys(window, &["enter"], cx);
        assert!(
            shows(window, "move-folder-dialog"),
            "Delta Foods has a Shop"
        );
        assert_eq!(
            label(window, "move-folder-message"),
            "Delta Foods already has a folder named Shop."
        );
        let blog = move_choice(window, "Blog");
        window.click(("move-folder-row", blog), cx);
        window.render_frame(cx);
        assert!(window.try_find("move-folder-message").is_none());
        window.click("move-folder-new", cx);
        window.render_frame(cx);
        assert_eq!(window.find("move-folder-name").focused(), Some(true));
        type_text(window, "Archive", cx);
        keys(window, &["enter"], cx);
    });
    file_says(cx, "Archive in Blog", || {
        folder_named(saved, "Archive").is_some_and(|folder| folder.parent == Some(tree.blog.id))
    })
    .await;
    settle(cx, window, "Archive chosen", |window, _| {
        move_rows(window).iter().any(|row| row == "* Archive")
    })
    .await;
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    let archive = folder_named(saved, "Archive").unwrap();
    file_says(cx, "Shop in Archive", || {
        folders_of(saved)
            .iter()
            .any(|folder| folder.id == tree.shop.id && folder.parent == Some(archive.id))
    })
    .await;
    assert_eq!(
        folders_of(saved)
            .into_iter()
            .find(|folder| folder.id == inner.id)
            .unwrap()
            .parent,
        Some(tree.shop.id),
        "what is inside goes with it"
    );
    settle(cx, window, "Shop picked in Archive", |window, cx| {
        selected(window, cx) == Some(NodeKey::Folder(tree.shop.id))
            && is_open(window, cx, &["Acme", "Blog", "Archive"])
    })
    .await;
}

/// The filter finds connections in closed folders, the folders above shown open without a count; a
/// folder's name shows the folder with what is in it; clearing the filter gives the tree back as it
/// was.
#[gpui_kit::test]
async fn the_filter_finds_what_closed_folders_hold(cx: &mut TestAppContext) {
    let tree = acme();
    let window = opened(cx, &tree.saved).await;
    act(cx, window, |window, cx| {
        window.click("filter-tree", cx);
        window.render_frame(cx);
        type_text(window, "prod", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            outline(window, cx),
            [
                "- Acme",
                "  - Shop",
                "    + shop-prod : SQLite",
                "  + crm-prod : SQLite"
            ]
        );
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, "shop", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            outline(window, cx),
            [
                "- Acme",
                "  - Shop",
                "    + shop-dev : SQLite",
                "    + shop-prod : SQLite"
            ]
        );
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, "acme", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            outline(window, cx),
            [
                "- Acme",
                "  + Blog (1)",
                "  + Shop (2)",
                "  + crm-prod : SQLite"
            ]
        );
        keys(window, &["escape"], cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            outline(window, cx),
            ["+ Acme (4)", "+ Delta Foods (0)", "+ analytics : SQLite"]
        );
    });
}

/// A closed folder with a connection in use inside carries the bar and the plug for it; the plug is
/// not a button.
#[gpui_kit::test]
async fn a_closed_folder_stands_for_the_connections_in_use_inside(cx: &mut TestAppContext) {
    let tree = acme();
    let window = opened(cx, &tree.saved).await;
    act(cx, window, |window, cx| {
        open_node(window, &["Acme"], cx);
        open_node(window, &["Acme", "Shop"], cx);
        open_node(window, &["Acme", "Shop", "shop-dev"], cx);
    });
    settle(cx, window, "shop-dev connected", |window, cx| {
        find(window, cx, &["Acme", "Shop", "shop-dev", "main"]).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        let shop = ix_of(window, &["Acme", "Shop"], cx);
        assert!(
            window.try_find(("folder-mark", shop)).is_none(),
            "open: no plug"
        );
        open_node(window, &["Acme", "Shop"], cx);
        let shop = ix_of(window, &["Acme", "Shop"], cx);
        assert_eq!(
            window.find(("folder-mark", shop)).label(),
            Some("1 connected: shop-dev")
        );
        assert!(window.try_find(("folder-bar", shop)).is_some());
        let blog = ix_of(window, &["Acme", "Blog"], cx);
        assert!(window.try_find(("folder-mark", blog)).is_none());
        open_node(window, &["Acme"], cx);
        assert_eq!(
            window.find(("folder-mark", 0usize)).label(),
            Some("1 connected: shop-dev")
        );
        window.click(("folder-mark", 0usize), cx);
        window.render_frame(cx);
        assert!(!shows(window, "disconnect-dialog"));
        assert!(
            !is_open(window, cx, &["Acme"]),
            "the click picks the row only"
        );
    });
}

/// New Connection goes in the folder of the row picked; the Folder field chooses another, by path;
/// Edit moves a connection out of its folder with No Folder.
#[gpui_kit::test]
async fn the_folder_field_puts_a_connection_in_a_folder(cx: &mut TestAppContext) {
    let tree = acme();
    let saved = &tree.saved;
    let window = opened(cx, saved).await;
    act(cx, window, |window, cx| {
        open_node(window, &["Acme"], cx);
        let crm = at(window, &["Acme", "crm-prod"], cx);
        window.click(crm, cx);
        keys(window, &["cmd-n"], cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "field-folder"), "Acme");
        window.click("field-folder", cx);
        window.render_frame(cx);
        let choices: Vec<String> = (0..4usize)
            .map(|ix| label(window, ("folder-choice", ix)))
            .collect();
        assert_eq!(
            choices,
            ["Acme", "Acme › Blog", "Acme › Shop", "Delta Foods"]
        );
        assert_eq!(
            window.find(("folder-choice", 0usize)).selected(),
            Some(true)
        );
        assert_eq!(window.find("folder-none").selected(), Some(false));
        window.click(("folder-choice", 2usize), cx);
        window.render_frame(cx);
        assert_eq!(label(window, "field-folder"), "Acme › Shop");
        pick_type(window, "type-sqlite", cx);
        fill(window, "field-name", "shop-qa", cx);
        let file = sqlite_file("shop-qa.sqlite");
        fill(window, "field-file", &file.display().to_string(), cx);
        window.click("save", cx);
    });
    file_says(cx, "shop-qa in Shop", || {
        connection(saved, "shop-qa").is_some_and(|saved| saved.folder == Some(tree.shop.id))
    })
    .await;
    settle(cx, window, "shop-qa shown", |window, cx| {
        !shows(window, "connection-dialog")
            && find(window, cx, &["Acme", "Shop", "shop-qa"]).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        let qa = at(window, &["Acme", "Shop", "shop-qa"], cx);
        window.right_click(qa, cx);
        window.render_frame(cx);
        window.click("menu-edit", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "field-folder"), "Acme › Shop");
        window.click("field-folder", cx);
        window.render_frame(cx);
        window.click("folder-none", cx);
        window.render_frame(cx);
        assert_eq!(label(window, "field-folder"), "No Folder");
        window.click("save", cx);
    });
    file_says(cx, "shop-qa at the top", || {
        connection(saved, "shop-qa").is_some_and(|saved| saved.folder.is_none())
    })
    .await;
}

/// The toolbar's picker says where a connection is rather than its type, and its filter finds
/// connections by their folders.
#[gpui_kit::test]
async fn the_picker_names_the_folders(cx: &mut TestAppContext) {
    let tree = acme();
    for n in 1..=9 {
        add_in(&tree.saved, &format!("zz-{n}"), None);
    }
    let window = opened(cx, &tree.saved).await;
    act(cx, window, |window, cx| {
        window.click("new-tab", cx);
        window.render_frame(cx);
        window.click("connection", cx);
        window.render_frame(cx);
        let described = |window: &Window, ix: usize| {
            window
                .find(("pick", ix))
                .description()
                .map(str::to_owned)
                .unwrap_or_default()
        };
        assert_eq!(label(window, ("pick", 0usize)), "analytics");
        assert_eq!(described(window, 0), "SQLite");
        assert_eq!(label(window, ("pick", 2usize)), "crm-prod");
        assert_eq!(described(window, 2), "Acme");
        assert_eq!(described(window, 3), "Acme › Shop");
        type_text(window, "shop", cx);
        let shown: Vec<usize> = (0..14usize)
            .filter(|ix| {
                window
                    .try_find(("pick", *ix))
                    .is_some_and(|found| found.visible())
            })
            .collect();
        assert_eq!(shown, [3, 4], "shop-dev and shop-prod");
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, "blog", cx);
        let shown: Vec<usize> = (0..14usize)
            .filter(|ix| {
                window
                    .try_find(("pick", *ix))
                    .is_some_and(|found| found.visible())
            })
            .collect();
        assert_eq!(shown, [1], "blog-dev, by its name");
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, "acme", cx);
        let shown: Vec<usize> = (0..14usize)
            .filter(|ix| {
                window
                    .try_find(("pick", *ix))
                    .is_some_and(|found| found.visible())
            })
            .collect();
        assert_eq!(shown, [1, 2, 3, 4], "every connection in Acme");
    });
}

/// A keychain that does not give secrets back, as when the user answers Deny.
struct Denying(MemorySecrets);

impl SecretStore for Denying {
    fn get(&self, _: &str, _: Prompt) -> Result<Option<SecretString>, SecretError> {
        Err(SecretError::Other("denied".into()))
    }

    fn set(&self, account: &str, secret: &SecretString, prompt: Prompt) -> Result<(), SecretError> {
        self.0.set(account, secret, prompt)
    }

    fn delete(&self, account: &str, prompt: Prompt) -> Result<(), SecretError> {
        self.0.delete(account, prompt)
    }
}

fn saved_on(secrets: Arc<dyn SecretStore>) -> Saved {
    Saved {
        store: Arc::new(ConnectionStore::new(empty_dir(), secrets)),
        secrets: Arc::new(MemorySecrets::default()),
    }
}

/// A PostgreSQL connection through SSH, with both secrets in the keychain; never opened.
fn add_with_secrets(saved: &Saved, folder: Option<FolderId>) {
    let (mut config, _) = ConnectionConfig::from_url("postgres://app@10.0.3.12/shop").unwrap();
    config.ssh = Some(
        SshConfig {
            host: "acme-db".into(),
            port: None,
            user: "deploy".into(),
            auth: SshAuth::Password,
            jump: None,
        }
        .into(),
    );
    let ssh = SecretString::from("ssh-secret".to_owned());
    saved
        .store
        .add(
            "shop-prod",
            &config,
            AddOptions {
                ssh_secret: Some(&ssh),
                folder: folder.map_or(FolderChoice::Top, FolderChoice::Id),
                ..AddOptions::default()
            },
            Some(&SecretString::from("db-secret".to_owned())),
            Prompt::Never,
        )
        .unwrap();
}

async fn duplicate(cx: &mut TestAppContext, window: AnyWindowHandle, path: &[&str]) {
    act(cx, window, |window, cx| {
        let row = at(window, path, cx);
        window.right_click(row, cx);
        window.render_frame(cx);
        window.click("menu-duplicate", cx);
    });
    settle(cx, window, "Edit Connection of the copy", |window, _| {
        shows(window, "connection-dialog")
    })
    .await;
}

/// The copy is saved next to the original, in its folder, picked in the tree; Edit Connection opens
/// on it with the name selected to type over.
#[gpui_kit::test]
async fn duplicate_saves_a_copy_and_edits_it(cx: &mut TestAppContext) {
    let tree = acme();
    let saved = &tree.saved;
    let window = opened(cx, saved).await;
    act(cx, window, |window, cx| {
        open_node(window, &["Acme"], cx);
        open_node(window, &["Acme", "Shop"], cx);
    });
    duplicate(cx, window, &["Acme", "Shop", "shop-dev"]).await;
    let copy = connection(saved, "shop-dev copy").expect("the copy is saved first");
    assert_eq!(copy.folder, Some(tree.shop.id));
    act(cx, window, |window, cx| {
        assert_eq!(window.find("field-name").focused(), Some(true));
        assert_eq!(label(window, "field-folder"), "Acme › Shop");
        assert!(window.try_find("ssh-tab-warning").is_none());
        type_text(window, "shop-qa", cx);
        window.click("save", cx);
    });
    file_says(cx, "the copy renamed", || {
        connection(saved, "shop-qa").is_some_and(|qa| qa.id == copy.id)
            && connection(saved, "shop-dev copy").is_none()
    })
    .await;
    settle(cx, window, "the copy picked", |window, cx| {
        !shows(window, "connection-dialog")
            && find(window, cx, &["Acme", "Shop", "shop-qa"]).is_some()
    })
    .await;
}

/// A secret the keychain no longer has, or would not give, is not copied; its field says why, and
/// the SSH tab carries a warning dot.
#[gpui_kit::test]
async fn a_copy_says_which_secret_it_lacks(cx: &mut TestAppContext) {
    let saved = store(&[]);
    add_with_secrets(&saved, None);
    for account in saved.secrets.accounts() {
        saved.secrets.delete(&account, Prompt::Never).unwrap();
    }
    let window = opened(cx, &saved).await;
    duplicate(cx, window, &["shop-prod"]).await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "field-password-hint"),
            format!(
                "The password of shop-prod was not copied: it is not in the {KEYCHAIN}. Enter it \
                 here."
            )
        );
        assert!(window.try_find("ssh-tab-warning").is_some());
        window.click("page-ssh", cx);
        window.render_frame(cx);
        assert_eq!(
            label(window, "field-ssh-password-hint"),
            format!(
                "The SSH password or passphrase of shop-prod was not copied: it is not in the \
                 {KEYCHAIN}. Enter it here."
            )
        );
    });
}

#[gpui_kit::test]
async fn a_copy_says_when_the_keychain_said_no(cx: &mut TestAppContext) {
    let saved = saved_on(Arc::new(Denying(MemorySecrets::default())));
    add_with_secrets(&saved, None);
    let window = opened(cx, &saved).await;
    duplicate(cx, window, &["shop-prod"]).await;
    act(cx, window, |window, _| {
        let who = if cfg!(target_os = "linux") {
            "The keyring"
        } else {
            "macOS"
        };
        assert_eq!(
            label(window, "field-password-hint"),
            format!(
                "The password of shop-prod was not copied: {who} did not let querydo read it. Enter it here."
            )
        );
    });
    assert!(connection(&saved, "shop-prod copy").is_some());
}
