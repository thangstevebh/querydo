//! A tree of connections in folders, and what its tests read from it.

use std::time::{Duration, Instant};

use gpui_kit::{AnyWindowHandle, App, ElementId, TestAppContext, Window};
use qd_core::ConnectionConfig;
use qd_desktop::tree::{Line, NodeKey, Note};
use qd_store::{AddOptions, ConnectionFolder, FolderChoice, FolderId, Prompt, SavedConnection};

use super::*;

pub fn sqlite_url(name: &str) -> String {
    format!("sqlite://{}", sqlite_file(name).display())
}

pub fn add_in(saved: &Saved, name: &str, folder: Option<FolderId>) -> SavedConnection {
    let (config, _) = ConnectionConfig::from_url(&sqlite_url(&format!("{name}.sqlite"))).unwrap();
    saved
        .store
        .add(
            name,
            &config,
            AddOptions {
                folder: folder.map_or(FolderChoice::Top, FolderChoice::Id),
                ..AddOptions::default()
            },
            None,
            Prompt::Never,
        )
        .unwrap()
}

/// Acme (Blog, Shop), Delta Foods, empty, and five connections.
pub struct Acme {
    pub saved: Saved,
    pub acme: ConnectionFolder,
    pub shop: ConnectionFolder,
    pub blog: ConnectionFolder,
    pub delta: ConnectionFolder,
}

pub fn acme() -> Acme {
    acme_in(store(&[]))
}

pub fn acme_in(saved: Saved) -> Acme {
    let acme = saved.store.add_folder("Acme", None).unwrap();
    let shop = saved.store.add_folder("Shop", Some(acme.id)).unwrap();
    let blog = saved.store.add_folder("Blog", Some(acme.id)).unwrap();
    let delta = saved.store.add_folder("Delta Foods", None).unwrap();
    add_in(&saved, "shop-dev", Some(shop.id));
    add_in(&saved, "shop-prod", Some(shop.id));
    add_in(&saved, "blog-dev", Some(blog.id));
    add_in(&saved, "crm-prod", Some(acme.id));
    add_in(&saved, "analytics", None);
    Acme {
        saved,
        acme,
        shop,
        blog,
        delta,
    }
}

pub fn folders_of(saved: &Saved) -> Vec<ConnectionFolder> {
    saved.store.list().unwrap().folders
}

pub fn folder_named(saved: &Saved, name: &str) -> Option<ConnectionFolder> {
    folders_of(saved)
        .into_iter()
        .find(|folder| folder.name == name)
}

pub fn connection(saved: &Saved, name: &str) -> Option<SavedConnection> {
    saved.list().into_iter().find(|saved| saved.name == name)
}

/// The tree as text: `-` open, `+` closed, the name, a count in brackets, a type after `:`.
pub fn outline(window: &Window, cx: &App) -> Vec<String> {
    tree_rows(window, cx)
        .iter()
        .map(|row| {
            let indent = "  ".repeat(row.depth);
            match &row.line {
                Line::Node {
                    name, note, open, ..
                } => {
                    let mark = match open {
                        Some(true) => "- ",
                        Some(false) => "+ ",
                        None => "",
                    };
                    let note = match note {
                        Note::Count(count) => format!(" ({count})"),
                        Note::Detail(detail) => format!(" : {detail}"),
                        _ => String::new(),
                    };
                    format!("{indent}{mark}{name}{note}")
                }
                Line::NoConnections => format!("{indent}No connections."),
                Line::Nothing(nothing) => format!("{indent}{}", nothing.text()),
                Line::Problem(text) => format!("{indent}problem: {text}"),
                Line::NoQueries => format!("{indent}No saved queries."),
                other => format!("{indent}{other:?}"),
            }
        })
        .collect()
}

pub async fn opened(cx: &mut TestAppContext, saved: &Saved) -> AnyWindowHandle {
    let window = open(cx, saved);
    shown(cx, window).await;
    window
}

pub async fn shown(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the tree", |window, cx| {
        !tree_rows(window, cx).is_empty()
    })
    .await;
}

/// The element of the tree row at `path`, scrolled into view.
pub fn at(window: &mut Window, path: &[&str], cx: &mut App) -> ElementId {
    let ix = place(window, cx, path);
    reveal(window, ix, cx)
}

pub fn ix_of(window: &Window, path: &[&str], cx: &App) -> usize {
    place(window, cx, path)
}

pub async fn file_says(cx: &mut TestAppContext, what: &str, done: impl Fn() -> bool) {
    cx.executor().allow_parking();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        pause(cx).await;
    }
}

/// The rows picked, from the top down.
pub fn picked(window: &Window, cx: &App) -> Vec<NodeKey> {
    let sidebar = main_window(window, cx).read(cx).sidebar().read(cx);
    let connections: Vec<_> = sidebar
        .connections()
        .into_iter()
        .flatten()
        .map(|saved| saved.id)
        .collect();
    tree_rows(window, cx)
        .iter()
        .enumerate()
        .filter(|(ix, shown)| {
            let id: ElementId = match &shown.key {
                _ if !shown.is_node() => return false,
                NodeKey::Connection(id) => {
                    row(connections.iter().position(|listed| listed == id).unwrap())
                }
                _ => ("tree-row", *ix).into(),
            };
            window
                .try_find(id)
                .is_some_and(|found| found.selected() == Some(true))
        })
        .map(|(_, shown)| shown.key.clone())
        .collect()
}

/// The row picked: at most one.
pub fn selected(window: &Window, cx: &App) -> Option<NodeKey> {
    let mut picked = picked(window, cx);
    assert!(picked.len() <= 1, "{picked:?}");
    picked.pop()
}

/// The ids among `ids` the open menu shows, from the top down.
pub fn menu_items(window: &Window, ids: &[&'static str]) -> Vec<&'static str> {
    let mut shown: Vec<(f32, &'static str)> = ids
        .iter()
        .filter_map(|id| {
            let found = window.try_find(*id)?;
            Some((f32::from(found.bounds().top()), *id))
        })
        .collect();
    shown.sort_by(|a, b| a.0.total_cmp(&b.0));
    shown.into_iter().map(|(_, id)| id).collect()
}

pub const MENU_IDS: &[&str] = &[
    "menu-new-tab",
    "menu-refresh",
    "menu-test",
    "menu-disconnect",
    "menu-edit",
    "menu-duplicate",
    "menu-move-to-folder",
    "menu-delete",
    "menu-new-connection",
    "menu-new-folder",
    "menu-rename-folder",
    "menu-delete-folder",
];

pub fn move_rows(window: &Window) -> Vec<String> {
    (0..40usize)
        .map_while(|ix| window.try_find(("move-folder-row", ix)))
        .map(|found| {
            let mark = if found.selected() == Some(true) {
                "* "
            } else {
                ""
            };
            format!("{mark}{}", found.label().unwrap_or_default())
        })
        .collect()
}

pub fn move_choice(window: &Window, name: &str) -> usize {
    (0..40usize)
        .find(|ix| {
            window
                .try_find(("move-folder-row", *ix))
                .is_some_and(|found| found.label() == Some(name))
        })
        .unwrap_or_else(|| panic!("no row {name}"))
}
