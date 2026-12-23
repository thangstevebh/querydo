//! Folders of connections.

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::StoreError;
use crate::name::{name_problem, same_name, with_suffix};
use crate::store::ConnectionId;

/// Fixed for the life of a folder: connections and folders inside name it by `id`, so a rename
/// is one change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FolderId(Uuid);

impl FolderId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for FolderId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for FolderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.hyphenated().fmt(f)
    }
}

impl FromStr for FolderId {
    type Err = uuid::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(text).map(Self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionFolder {
    pub id: FolderId,
    pub name: String,
    /// `None` at the top: also when the file names a parent it does not have, or parents that
    /// make a loop.
    pub parent: Option<FolderId>,
}

/// Where [`crate::ConnectionStore::add`] and `update` put a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FolderChoice<'a> {
    /// In no folder.
    #[default]
    Top,
    /// Must be a folder in the file.
    Id(FolderId),
    /// Names from the top, such as `Acme/Shop`, without regard to case. Folders that are not
    /// there yet are made in the write that saves the connection, so a connection that is not
    /// saved leaves none behind.
    Path(&'a str),
}

/// What [`crate::ConnectionStore::remove_folder`] does, also told beforehand by
/// [`crate::Listing::folder_removal`]. No connection is deleted: what is directly inside moves to
/// the parent of the folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderRemoval {
    pub removed: ConnectionFolder,
    /// In file order.
    pub connections: Vec<ConnectionId>,
    /// In file order.
    pub folders: Vec<MovedFolder>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedFolder {
    pub id: FolderId,
    pub name: String,
    /// Its name from now on, when the parent already has a folder named `name`.
    pub new_name: Option<String>,
}

/// The rules of a connection name, and no `/`, which parts the names of a path.
pub fn check_folder_name(name: &str) -> Result<(), StoreError> {
    let problem = name_problem(name).or_else(|| name.contains('/').then_some("must not hold `/`"));
    problem.map_or(Ok(()), |problem| {
        Err(StoreError::InvalidFolderName(problem))
    })
}

/// A path for [`FolderChoice::Path`].
pub fn check_folder_path(path: &str) -> Result<(), StoreError> {
    path.split('/').try_for_each(check_folder_name)
}

/// Is `id` on a loop of parents? A folder that only hangs below a loop is not.
pub(crate) fn on_loop(id: FolderId, parents: &HashMap<FolderId, Option<FolderId>>) -> bool {
    let mut at = id;
    for _ in 0..parents.len() {
        match parents.get(&at).copied().flatten() {
            Some(parent) if parent == id => return true,
            Some(parent) => at = parent,
            None => return false,
        }
    }
    false
}

/// `id` and the folders around it, from the top down; empty when there is no such folder.
pub(crate) fn path(folders: &[ConnectionFolder], id: FolderId) -> Vec<&ConnectionFolder> {
    let mut path = Vec::new();
    let mut at = Some(id);
    while let Some(folder) = at.and_then(|id| folders.iter().find(|folder| folder.id == id)) {
        path.push(folder);
        at = folder.parent;
    }
    path.reverse();
    path
}

pub(crate) fn name_taken(
    folders: &[ConnectionFolder],
    parent: Option<FolderId>,
    name: &str,
    except: Option<FolderId>,
) -> bool {
    folders.iter().any(|folder| {
        folder.parent == parent && Some(folder.id) != except && same_name(&folder.name, name)
    })
}

/// `None` when there is no folder `id`.
pub(crate) fn removal(
    folders: &[ConnectionFolder],
    connections: impl Iterator<Item = (ConnectionId, Option<FolderId>)>,
    id: FolderId,
) -> Option<FolderRemoval> {
    let removed = folders.iter().find(|folder| folder.id == id)?.clone();
    let mut there: Vec<&str> = folders
        .iter()
        .filter(|folder| folder.parent == removed.parent && folder.id != id)
        .map(|folder| folder.name.as_str())
        .collect();
    let inside: Vec<&ConnectionFolder> = folders
        .iter()
        .filter(|folder| folder.parent == Some(id))
        .collect();
    let mut given: Vec<String> = Vec::new();
    let mut moved = Vec::new();
    for folder in &inside {
        let mut new_name = None;
        if there.iter().any(|name| same_name(name, &folder.name)) {
            // A name one of the others brings along is not free either, or that one would have
            // to change in turn.
            let taken = |name: &str| {
                there.iter().any(|other| same_name(other, name))
                    || inside.iter().any(|other| same_name(&other.name, name))
                    || given.iter().any(|other| same_name(other, name))
            };
            let free = (2..)
                .map(|number| with_suffix(&folder.name, &format!(" {number}")))
                .find(|name| !taken(name))
                .expect("numbers do not run out");
            given.push(free.clone());
            new_name = Some(free);
        } else {
            there.push(&folder.name);
        }
        moved.push(MovedFolder {
            id: folder.id,
            name: folder.name.clone(),
            new_name,
        });
    }
    Some(FolderRemoval {
        removed,
        connections: connections
            .filter(|(_, folder)| *folder == Some(id))
            .map(|(connection, _)| connection)
            .collect(),
        folders: moved,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str, parent: Option<FolderId>) -> ConnectionFolder {
        ConnectionFolder {
            id: FolderId::new(),
            name: name.to_owned(),
            parent,
        }
    }

    #[test]
    fn folder_names_follow_connection_names_and_hold_no_slash() {
        for name in ["Acme", "Káva hořká 1", "a.b", &"x".repeat(64)] {
            assert!(check_folder_name(name).is_ok(), "{name}");
        }
        let problem = |name: &str| check_folder_name(name).unwrap_err().to_string();
        assert_eq!(problem(""), "the folder name must not be empty");
        assert_eq!(problem("a/b"), "the folder name must not hold `/`");
        assert!(problem(" a").contains("space"));
        assert!(problem("-a").contains("`-`"));
        assert!(problem(&"x".repeat(65)).contains("64"));
    }

    #[test]
    fn a_path_is_names_between_slashes() {
        for path in ["Acme", "Acme/Shop", "a/b/c/d/e"] {
            assert!(check_folder_path(path).is_ok(), "{path}");
        }
        for path in ["", "/", "/Acme", "Acme/", "Acme//Shop", "Acme / Shop"] {
            assert!(check_folder_path(path).is_err(), "{path}");
        }
    }

    #[test]
    fn only_the_folders_of_a_loop_are_on_it() {
        let [a, b, below, alone, itself] = [(); 5].map(|()| FolderId::new());
        let parents = HashMap::from([
            (a, Some(b)),
            (b, Some(a)),
            (below, Some(a)),
            (alone, None),
            (itself, Some(itself)),
        ]);
        assert!(on_loop(a, &parents) && on_loop(b, &parents) && on_loop(itself, &parents));
        assert!(!on_loop(below, &parents) && !on_loop(alone, &parents));
    }

    #[test]
    fn a_path_runs_from_the_top() {
        let acme = folder("Acme", None);
        let shop = folder("Shop", Some(acme.id));
        let folders = [shop.clone(), acme.clone()];
        assert_eq!(path(&folders, shop.id), [&acme, &shop]);
        assert!(path(&folders, FolderId::new()).is_empty());
    }

    fn new_names(folders: &[ConnectionFolder], id: FolderId) -> Vec<(String, Option<String>)> {
        removal(folders, std::iter::empty(), id)
            .unwrap()
            .folders
            .into_iter()
            .map(|folder| (folder.name, folder.new_name))
            .collect()
    }

    #[test]
    fn a_moved_folder_takes_the_first_free_number() {
        let shop = folder("Shop", None);
        let folders = [
            folder("old", None),
            shop.clone(),
            folder("Old", Some(shop.id)),
            folder("Old 2", Some(shop.id)),
            folder("New", Some(shop.id)),
        ];
        assert_eq!(
            new_names(&folders, shop.id),
            [
                ("Old".to_owned(), Some("Old 3".to_owned())),
                ("Old 2".to_owned(), None),
                ("New".to_owned(), None),
            ]
        );
    }

    #[test]
    fn the_name_of_the_removed_folder_is_free() {
        let shop = folder("Shop", None);
        let folders = [shop.clone(), folder("shop", Some(shop.id))];
        assert_eq!(new_names(&folders, shop.id), [("shop".to_owned(), None)]);
    }

    #[test]
    fn a_number_fits_in_the_longest_name() {
        let long = "x".repeat(64);
        let shop = folder("Shop", None);
        let folders = [
            folder(&long, None),
            shop.clone(),
            folder(&long, Some(shop.id)),
        ];
        let expected = format!("{} 2", "x".repeat(62));
        assert_eq!(new_names(&folders, shop.id), [(long, Some(expected))]);
    }

    #[test]
    fn two_moved_folders_with_one_name_part_ways() {
        let shop = folder("Shop", None);
        let folders = [
            folder("Old", None),
            shop.clone(),
            folder("Old", Some(shop.id)),
            folder("OLD", Some(shop.id)),
        ];
        assert_eq!(
            new_names(&folders, shop.id),
            [
                ("Old".to_owned(), Some("Old 2".to_owned())),
                ("OLD".to_owned(), Some("OLD 3".to_owned())),
            ]
        );
    }
}
