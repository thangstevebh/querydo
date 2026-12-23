//! Folders of connections as the app names and shows them: the name typed in the tree, what is
//! wrong with it, the name New Folder starts with, a folder's path, and what deleting one says.

use std::collections::HashSet;

use qd_store::{
    ConnectionFolder, ConnectionId, ConnectionStore, FolderId, FolderRemoval, MAX_NAME_CHARS,
    StoreError,
};
use rust_i18n::t;

use crate::tree::NodeKey;

/// The name field stops here, as the store's rule for names does.
pub fn fits(typed: &str) -> bool {
    typed.chars().count() <= MAX_NAME_CHARS
}

/// The name typed, with control characters as spaces and no spaces at the ends; `None` when
/// nothing is left.
pub fn clean(typed: &str) -> Option<String> {
    let spaced: String = typed
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let name = spaced.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// What the line under the field says about `name` for a folder in `parent`; `None` when the store
/// takes it. `except` is the folder being renamed, which may keep its own name.
pub fn problem(
    name: &str,
    parent: Option<FolderId>,
    except: Option<FolderId>,
    folders: &[ConnectionFolder],
) -> Option<String> {
    if name.contains('/') {
        return Some(t!("folder.slash").into_owned());
    }
    if name.starts_with('-') {
        return Some(t!("folder.dash").into_owned());
    }
    let taken = folders.iter().any(|folder| {
        folder.parent == parent && Some(folder.id) != except && same_name(&folder.name, name)
    });
    if !taken {
        return None;
    }
    let parent_name = parent.and_then(|parent| folders.iter().find(|folder| folder.id == parent));
    Some(match parent_name {
        Some(parent) => t!("folder.taken", parent = parent.name, name = name).into_owned(),
        None => t!("folder.taken_top", name = name).into_owned(),
    })
}

/// New Folder, or New Folder 2 and on when `parent` has one.
pub fn new_name(parent: Option<FolderId>, folders: &[ConnectionFolder]) -> String {
    let taken = |name: &str| {
        folders
            .iter()
            .any(|folder| folder.parent == parent && same_name(&folder.name, name))
    };
    (1..)
        .map(|number| match number {
            1 => t!("folder.new").into_owned(),
            number => t!("folder.new_numbered", number = number).into_owned(),
        })
        .find(|name| !taken(name))
        .expect("numbers do not run out")
}

/// `id` and the folders around it, from the top down; empty when there is no such folder.
pub fn path(folders: &[ConnectionFolder], id: FolderId) -> Vec<&ConnectionFolder> {
    let mut path = Vec::new();
    let mut seen = HashSet::new();
    let mut at = Some(id);
    while let Some(id) = at {
        if !seen.insert(id) {
            break;
        }
        let Some(folder) = folders.iter().find(|folder| folder.id == id) else {
            break;
        };
        path.push(folder);
        at = folder.parent;
    }
    path.reverse();
    path
}

/// Where the tree places what is in `folder` (`None`: the top) among all the connections: the
/// folders of a folder come before its connections, by name without regard to case. Sorting
/// connections already in the order of their names by it gives the order of the tree.
pub fn place(
    folders: &[ConnectionFolder],
    folder: Option<FolderId>,
) -> Vec<(bool, String, Option<FolderId>)> {
    let around = folder.map_or_else(Vec::new, |id| path(folders, id));
    around
        .into_iter()
        .map(|folder| (false, folder.name.to_lowercase(), Some(folder.id)))
        .chain([(true, String::new(), None)])
        .collect()
}

/// `Acme › Shop`, as the picker and the Folder field write a folder.
pub fn path_text(folders: &[ConnectionFolder], id: FolderId) -> String {
    path(folders, id)
        .iter()
        .map(|folder| folder.name.as_str())
        .collect::<Vec<_>>()
        .join(" › ")
}

/// The folders `ids` and those inside them: where they cannot move to.
pub fn with_inside(folders: &[ConnectionFolder], ids: &[FolderId]) -> HashSet<FolderId> {
    folders
        .iter()
        .filter(|folder| {
            path(folders, folder.id)
                .iter()
                .any(|around| ids.contains(&around.id))
        })
        .map(|folder| folder.id)
        .collect()
}

/// Rows of the tree to move, each with the folder it goes to; `None` is the top level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Moves {
    Connections(Vec<(ConnectionId, Option<FolderId>)>),
    Folder(FolderId, Option<FolderId>),
}

impl Moves {
    /// One write: all of them move, or none. Gives the moves that undo these.
    pub fn write(&self, store: &ConnectionStore) -> Result<Self, StoreError> {
        Ok(match self {
            Self::Connections(moves) => Self::Connections(store.move_connections(moves)?),
            Self::Folder(id, parent) => Self::Folder(*id, store.move_folder(*id, *parent)?),
        })
    }

    pub fn keys(&self) -> Vec<NodeKey> {
        match self {
            Self::Connections(moves) => moves
                .iter()
                .map(|(id, _)| NodeKey::Connection(*id))
                .collect(),
            Self::Folder(id, _) => vec![NodeKey::Folder(*id)],
        }
    }
}

/// Why rows did not move, without the ids the store's words have: the reader never sees those.
pub fn move_error(error: &StoreError) -> String {
    match error {
        StoreError::FolderNotFound(_) => t!("move_folder.folder_gone").into_owned(),
        StoreError::ConnectionNotFound(_) => t!("move_folder.connection_gone").into_owned(),
        error => error.to_string(),
    }
}

/// The explanation of Delete Folder…: what moves where, and each folder that gets a number on the
/// way.
pub fn removal_text(
    removal: &FolderRemoval,
    folders: &[ConnectionFolder],
) -> (String, Vec<String>) {
    let parent = removal
        .removed
        .parent
        .and_then(|parent| folders.iter().find(|folder| folder.id == parent));
    let connections = removal.connections.len();
    let folders = removal.folders.len();
    let what = match (connections, folders) {
        (0, folders) => count(folders, "folder.one_folder", "folder.folders"),
        (connections, 0) => count(connections, "folder.one_connection", "folder.connections"),
        (connections, folders) => t!(
            "folder.and",
            first = count(connections, "folder.one_connection", "folder.connections"),
            second = count(folders, "folder.one_folder", "folder.folders")
        )
        .into_owned(),
    };
    let one = connections + folders == 1;
    let explanation = match (parent, one) {
        (Some(parent), true) => t!("delete_folder.moves_to", what = what, place = parent.name),
        (Some(parent), false) => t!("delete_folder.move_to", what = what, place = parent.name),
        (None, true) => t!("delete_folder.moves_to_top", what = what),
        (None, false) => t!("delete_folder.move_to_top", what = what),
    }
    .into_owned();
    let renamed = removal
        .folders
        .iter()
        .filter_map(|moved| {
            let new_name = moved.new_name.as_ref()?;
            Some(
                match parent {
                    Some(parent) => t!(
                        "delete_folder.renamed",
                        parent = parent.name,
                        name = moved.name,
                        folder = removal.removed.name,
                        new_name = new_name
                    ),
                    None => t!(
                        "delete_folder.renamed_top",
                        name = moved.name,
                        folder = removal.removed.name,
                        new_name = new_name
                    ),
                }
                .into_owned(),
            )
        })
        .collect();
    (explanation, renamed)
}

/// The tooltip of a closed folder's plug: `1 connected: shop-dev`; past three names, a count of the
/// rest.
pub fn connected_text(names: &[&str]) -> String {
    let listed = if names.len() > 3 {
        format!(
            "{} {}",
            names[..2].join(", "),
            t!("folder.more", count = names.len() - 2)
        )
    } else {
        names.join(", ")
    };
    t!("folder.connected", count = names.len(), names = listed).into_owned()
}

/// Nothing inside, not even an empty folder: Delete Folder… does not ask.
pub fn is_empty(removal: &FolderRemoval) -> bool {
    removal.connections.is_empty() && removal.folders.is_empty()
}

fn count(count: usize, one: &str, many: &str) -> String {
    match count {
        1 => t!(one).into_owned(),
        count => t!(many, count = count).into_owned(),
    }
}

/// As the store compares names: `Shop` and `shop` are one folder.
fn same_name(a: &str, b: &str) -> bool {
    a == b || a.to_lowercase() == b.to_lowercase()
}

#[cfg(test)]
mod tests {
    use qd_store::MovedFolder;

    use super::*;

    fn folder(name: &str, parent: Option<FolderId>) -> ConnectionFolder {
        ConnectionFolder {
            id: FolderId::new(),
            name: name.to_owned(),
            parent,
        }
    }

    #[test]
    fn a_typed_name_is_cleaned() {
        assert_eq!(clean("  Shop  ").as_deref(), Some("Shop"));
        assert_eq!(clean("Old\tProjects").as_deref(), Some("Old Projects"));
        assert_eq!(clean(" \n "), None);
        assert_eq!(clean(""), None);
        assert!(fits(&"a".repeat(64)));
        assert!(!fits(&"a".repeat(65)));
        assert!(fits(&"ø".repeat(64)), "characters, not bytes");
    }

    /// Folders before connections at every level, each by name; a folder that is gone leaves its
    /// connections at the top.
    #[test]
    fn places_follow_the_tree() {
        let acme = folder("acme", None);
        let shop = folder("Shop", Some(acme.id));
        let blog = folder("blog", Some(acme.id));
        let delta = folder("Delta", None);
        let gone = FolderId::new();
        let folders = vec![delta.clone(), shop.clone(), acme.clone(), blog.clone()];
        let mut connections = [
            ("a top", None),
            ("b in acme", Some(acme.id)),
            ("c in delta", Some(delta.id)),
            ("d in shop", Some(shop.id)),
            ("e in blog", Some(blog.id)),
            ("f in shop", Some(shop.id)),
            ("g of a gone folder", Some(gone)),
        ];
        connections.sort_by_cached_key(|(_, at)| place(&folders, *at));
        let names: Vec<_> = connections.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names,
            [
                "e in blog",
                "d in shop",
                "f in shop",
                "b in acme",
                "c in delta",
                "a top",
                "g of a gone folder"
            ]
        );
    }

    /// A name the folder has, without regard to case; `/`; a leading `-`. The folder being renamed
    /// keeps its own name, and another folder's name elsewhere is free.
    #[test]
    fn what_is_wrong_with_a_name() {
        let acme = folder("Acme", None);
        let shop = folder("Shop", Some(acme.id));
        let top_shop = folder("Shop", None);
        let folders = vec![acme.clone(), shop.clone(), top_shop.clone()];
        assert_eq!(
            problem("shop", Some(acme.id), None, &folders).as_deref(),
            Some("Acme already has a folder named shop.")
        );
        assert_eq!(
            problem("SHOP", None, None, &folders).as_deref(),
            Some("There is already a folder named SHOP.")
        );
        assert_eq!(
            problem("Shop", Some(acme.id), Some(shop.id), &folders),
            None
        );
        assert_eq!(problem("Blog", Some(acme.id), None, &folders), None);
        assert_eq!(problem("Shop", Some(shop.id), None, &folders), None);
        assert_eq!(
            problem("Acme/Shop", None, None, &folders).as_deref(),
            Some("A folder name cannot contain /.")
        );
        assert_eq!(
            problem("-old", None, None, &folders).as_deref(),
            Some("A folder name cannot start with -.")
        );
    }

    #[test]
    fn new_folder_takes_the_first_free_number() {
        let acme = folder("Acme", None);
        let mut folders = vec![acme.clone()];
        assert_eq!(new_name(None, &folders), "New Folder");
        folders.push(folder("new folder", None));
        assert_eq!(new_name(None, &folders), "New Folder 2");
        assert_eq!(new_name(Some(acme.id), &folders), "New Folder");
        folders.push(folder("New Folder 2", None));
        assert_eq!(new_name(None, &folders), "New Folder 3");
    }

    /// What moves and where, one or many, at the top or into the parent, and the folder that gets a
    /// number.
    #[test]
    fn deleting_a_folder_says_what_moves() {
        let acme = folder("Acme", None);
        let shop = folder("Shop", Some(acme.id));
        let old = folder("Old", Some(shop.id));
        let folders = vec![acme.clone(), shop.clone(), old.clone()];
        let removal =
            |removed: &ConnectionFolder, connections: usize, folders: Vec<MovedFolder>| {
                FolderRemoval {
                    removed: removed.clone(),
                    connections: (0..connections).map(|_| ConnectionId::new()).collect(),
                    folders,
                }
            };
        let moved = |new_name: Option<&str>| MovedFolder {
            id: old.id,
            name: "Old".into(),
            new_name: new_name.map(str::to_owned),
        };
        let (text, renamed) =
            removal_text(&removal(&shop, 3, vec![moved(Some("Old 2"))]), &folders);
        assert_eq!(
            text,
            "No connection is deleted. Its 3 connections and 1 folder move to Acme."
        );
        assert_eq!(
            renamed,
            ["Acme already has a folder named Old, so the one from Shop becomes Old 2."]
        );
        let (text, renamed) = removal_text(&removal(&shop, 1, Vec::new()), &folders);
        assert_eq!(
            text,
            "No connection is deleted. Its 1 connection moves to Acme."
        );
        assert!(renamed.is_empty());
        let (text, _) = removal_text(&removal(&acme, 0, vec![moved(None), moved(None)]), &folders);
        assert_eq!(
            text,
            "No connection is deleted. Its 2 folders move to the top level."
        );
        let (_, renamed) = removal_text(&removal(&acme, 0, vec![moved(Some("Old 2"))]), &folders);
        assert_eq!(
            renamed,
            [
                "There is already a folder named Old at the top level, so the one from Acme becomes Old 2."
            ]
        );
        assert!(is_empty(&removal(&old, 0, Vec::new())));
        assert!(!is_empty(&removal(&old, 1, Vec::new())));
    }

    #[test]
    fn a_closed_folder_names_what_is_in_use() {
        assert_eq!(connected_text(&["shop-dev"]), "1 connected: shop-dev");
        assert_eq!(connected_text(&["a", "b", "c"]), "3 connected: a, b, c");
        assert_eq!(
            connected_text(&["a", "b", "c", "d", "e"]),
            "5 connected: a, b and 3 more"
        );
    }

    #[test]
    fn a_path_runs_from_the_top() {
        let acme = folder("Acme", None);
        let shop = folder("Shop", Some(acme.id));
        let mut folders = vec![shop.clone(), acme.clone()];
        assert_eq!(path_text(&folders, shop.id), "Acme › Shop");
        assert_eq!(path_text(&folders, acme.id), "Acme");
        assert_eq!(path_text(&folders, FolderId::new()), "");
        // A loop of parents, which the store never writes, still ends.
        folders[1].parent = Some(shop.id);
        assert_eq!(path_text(&folders, shop.id), "Acme › Shop");
    }

    /// A folder does not move into itself or a folder inside it.
    #[test]
    fn a_folder_cannot_go_inside_itself() {
        let acme = folder("Acme", None);
        let shop = folder("Shop", Some(acme.id));
        let old = folder("Old", Some(shop.id));
        let blog = folder("Blog", Some(acme.id));
        let folders = vec![acme.clone(), shop.clone(), old.clone(), blog.clone()];
        let inside = with_inside(&folders, &[shop.id]);
        assert_eq!(inside, HashSet::from([shop.id, old.id]));
        assert!(with_inside(&folders, &[]).is_empty());
    }

    /// What is gone is said in words, with no id; anything else keeps the store's words.
    #[test]
    fn why_rows_did_not_move() {
        assert_eq!(
            move_error(&StoreError::FolderNotFound(FolderId::new())),
            "the folder is no longer there."
        );
        assert_eq!(
            move_error(&StoreError::ConnectionNotFound(ConnectionId::new())),
            "a connection is no longer there."
        );
        let taken = StoreError::FolderNameTaken {
            parent: Some("Acme".into()),
            name: "Shop".into(),
        };
        assert_eq!(move_error(&taken), taken.to_string());
    }
}
