//! The format of `connections.toml`.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;

use qd_core::{
    CollectionName, ConnectionConfig, Database, DbKind, HostPort, Login, ServerSet, SshAuth,
    SshConfig, SshRoute, TlsConfig, TlsMode, check_ssh_alias,
};
use toml_edit::{Array, ArrayOfTables, Document, DocumentMut, Item, Table, TableLike, Value};

use crate::environment::{
    Environment, EnvironmentColor, EnvironmentId, Safety, check_environment_name, check_label,
    format_timeout, parse_timeout,
};
use crate::error::StoreError;
use crate::folder::{
    self, ConnectionFolder, FolderChoice, FolderId, FolderRemoval, check_folder_name,
    check_folder_path,
};
use crate::links::{Link, LinkedKey, collection_named};
use crate::name::{check_name, same_name};
use crate::store::{ConnectionId, MySqlProduct, PasswordStorage, SavedConnection};

pub const FORMAT_VERSION: i64 = 1;

#[cfg(not(target_os = "linux"))]
const NEW_FILE: &str = "\
# querydo connections. Passwords are not stored here: they are in the macOS Keychain, under
# the service \"querydo\" and the account \"<id>:password\" (\"<id>:ssh\" for SSH,
# \"<id>:ssh-jump\" for a jump host). Do not change an id.
version = 1
";

/// The attributes of the item, as `secret-tool lookup service querydo username <id>:password` takes
/// them.
#[cfg(target_os = "linux")]
const NEW_FILE: &str = "\
# querydo connections. Passwords are not stored here: they are in the keyring, under
# the service \"querydo\" and the username \"<id>:password\" (\"<id>:ssh\" for SSH,
# \"<id>:ssh-jump\" for a jump host). Do not change an id.
version = 1
";

/// A `[[connections]]`, `[[environments]]` or `[[folders]]` table that cannot be used. It stays
/// in the file untouched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub kind: SkippedKind,
    pub line: usize,
    pub name: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkippedKind {
    Connection,
    Environment,
    Folder,
}

impl fmt::Display for Skipped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: ", self.line)?;
        if let Some(name) = &self.name {
            let kind = match self.kind {
                SkippedKind::Connection => "connection",
                SkippedKind::Environment => "environment",
                SkippedKind::Folder => "folder",
            };
            write!(f, "{kind} `{name}`: ")?;
        }
        f.write_str(&self.reason)
    }
}

pub enum Entry {
    Saved(Box<SavedConnection>),
    Skipped(Skipped),
}

pub enum EnvironmentEntry {
    Saved(Environment),
    Skipped(Skipped),
}

pub enum FolderEntry {
    Saved(ConnectionFolder),
    Skipped(Skipped),
}

/// What a reader got from the file, and the document to edit and write back. `entries`,
/// `environments` and `folders` are in file order, so an index is also the index of the table.
///
/// The folder of a connection and the parent of a folder are where the app shows them: at the
/// top when the file names a folder it does not have. The file then keeps the key until that
/// connection or folder moves, so a folder repaired by hand gets its connections back.
pub struct Parsed {
    pub doc: DocumentMut,
    pub entries: Vec<Entry>,
    pub environments: Vec<EnvironmentEntry>,
    pub folders: Vec<FolderEntry>,
}

impl Parsed {
    /// Every name in the file, unreadable connections included, so a new one cannot take it.
    pub fn name_taken(&self, name: &str) -> bool {
        self.name_taken_by_another(name, usize::MAX)
    }

    /// As [`Parsed::name_taken`], leaving out the entry at `index`, which may keep its own name.
    pub fn name_taken_by_another(&self, name: &str, index: usize) -> bool {
        self.entries.iter().enumerate().any(|(at, entry)| {
            let taken = match entry {
                Entry::Saved(saved) => Some(saved.name.as_str()),
                Entry::Skipped(skipped) => skipped.name.as_deref(),
            };
            at != index && taken.is_some_and(|taken| same_name(taken, name))
        })
    }

    /// The index of the readable connection named `name`.
    pub fn position(&self, name: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| matches!(entry, Entry::Saved(saved) if same_name(&saved.name, name)))
    }

    pub fn add(&mut self, saved: &SavedConnection) {
        let connections = self
            .doc
            .entry("connections")
            .or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()));
        connections
            .as_array_of_tables_mut()
            .expect("parse checked that `connections` is an array of tables")
            .push(table(saved));
    }

    /// Puts a copy of the table at `index` right after it, then writes `copy` over that: keys this
    /// version does not know and comments go along.
    pub fn add_copy(&mut self, index: usize, copy: &SavedConnection) {
        let connections = self.doc["connections"]
            .as_array_of_tables_mut()
            .expect("an entry came from `connections`");
        let mut table = connections
            .get(index)
            .expect("an entry came from `connections`")
            .clone();
        // Tables are written by position, and the copy has the positions of the original:
        // `[connections.ssh]` of both would follow the second header.
        if let Some(last) = last_position(&table) {
            put_at(&mut table, last);
        }
        let above = table.decor().prefix().and_then(|prefix| prefix.as_str());
        if let Some(above) = above
            && !above.starts_with('\n')
        {
            let above = format!("\n{above}");
            table.decor_mut().set_prefix(above);
        }
        write_fields(&mut table, copy);
        connections.insert(index + 1, table);
        self.entries
            .insert(index + 1, Entry::Saved(Box::new(copy.clone())));
    }

    /// Removes the readable connection named `name`; `None` when there is none.
    pub fn remove(&mut self, name: &str) -> Option<SavedConnection> {
        let index = self.position(name)?;
        let Entry::Saved(saved) = self.entries.remove(index) else {
            unreachable!("position matched a saved connection");
        };
        self.doc["connections"]
            .as_array_of_tables_mut()
            .expect("an entry came from `connections`")
            .remove(index);
        Some(*saved)
    }

    /// Writes `saved` over the readable connection at `index`, in place: a key whose value does
    /// not change keeps its comment, and keys this version does not know stay.
    pub fn replace(&mut self, index: usize, saved: &SavedConnection) {
        write_fields(self.connection_table(index), saved);
        self.entries[index] = Entry::Saved(Box::new(saved.clone()));
    }

    fn connection_table(&mut self, index: usize) -> &mut Table {
        self.doc["connections"]
            .as_array_of_tables_mut()
            .and_then(|connections| connections.get_mut(index))
            .expect("an entry came from `connections`")
    }

    pub fn environment(&self, id: EnvironmentId) -> Option<&Environment> {
        self.environments.iter().find_map(|entry| match entry {
            EnvironmentEntry::Saved(environment) if environment.id == id => Some(environment),
            _ => None,
        })
    }

    /// The index of the readable environment `id`.
    pub fn environment_position(&self, id: EnvironmentId) -> Option<usize> {
        self.environments.iter().position(
            |entry| matches!(entry, EnvironmentEntry::Saved(environment) if environment.id == id),
        )
    }

    /// Every environment name in the file, unreadable environments included, leaving out the
    /// one at `index`.
    pub fn environment_name_taken(&self, name: &str, index: Option<usize>) -> bool {
        self.environments.iter().enumerate().any(|(at, entry)| {
            let taken = match entry {
                EnvironmentEntry::Saved(environment) => Some(environment.name.as_str()),
                EnvironmentEntry::Skipped(skipped) => skipped.name.as_deref(),
            };
            Some(at) != index && taken.is_some_and(|taken| same_name(taken, name))
        })
    }

    pub fn add_environment(&mut self, environment: &Environment) {
        if !matches!(self.doc.get("environments"), Some(Item::ArrayOfTables(_))) {
            self.doc
                .insert("environments", Item::ArrayOfTables(ArrayOfTables::new()));
        }
        self.environment_tables()
            .push(environment_table(environment));
        self.environments
            .push(EnvironmentEntry::Saved(environment.clone()));
    }

    pub fn replace_environment(&mut self, index: usize, environment: &Environment) {
        let table = self
            .environment_tables()
            .get_mut(index)
            .expect("an entry came from `environments`");
        write_environment(table, environment);
        self.environments[index] = EnvironmentEntry::Saved(environment.clone());
    }

    /// The last one out leaves `environments = []`: without the key, a reader would bring
    /// back the built-in environments.
    pub fn remove_environment(&mut self, index: usize) -> Environment {
        let EnvironmentEntry::Saved(removed) = self.environments.remove(index) else {
            unreachable!("removing a readable environment");
        };
        let tables = self.environment_tables();
        tables.remove(index);
        if tables.is_empty() {
            self.doc
                .insert("environments", Item::Value(Value::Array(Array::new())));
        }
        removed
    }

    /// Takes `environment` off every readable connection on it; an unreadable connection
    /// stays untouched, and its `environment` then names nothing.
    pub fn detach(&mut self, environment: EnvironmentId) -> Vec<ConnectionId> {
        let on_it: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| match entry {
                Entry::Saved(saved) if saved.environment == Some(environment) => Some(index),
                _ => None,
            })
            .collect();
        let mut detached = Vec::new();
        for index in on_it {
            self.connection_table(index).remove("environment");
            if let Entry::Saved(saved) = &mut self.entries[index] {
                saved.environment = None;
                detached.push(saved.id);
            }
        }
        detached
    }

    /// The index of the readable connection `id`.
    pub fn position_of(&self, id: ConnectionId) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| matches!(entry, Entry::Saved(saved) if saved.id == id))
    }

    pub fn saved_folders(&self) -> Vec<ConnectionFolder> {
        self.folders
            .iter()
            .filter_map(|entry| match entry {
                FolderEntry::Saved(folder) => Some(folder.clone()),
                FolderEntry::Skipped(_) => None,
            })
            .collect()
    }

    pub fn folder(&self, id: FolderId) -> Option<&ConnectionFolder> {
        self.folders.iter().find_map(|entry| match entry {
            FolderEntry::Saved(folder) if folder.id == id => Some(folder),
            _ => None,
        })
    }

    fn check_folder(&self, id: Option<FolderId>) -> Result<(), StoreError> {
        match id {
            Some(id) if self.folder(id).is_none() => Err(StoreError::FolderNotFound(id)),
            _ => Ok(()),
        }
    }

    /// Unreadable folders are left out: nothing looks a folder up by its name alone, so a name
    /// taken twice harms nothing.
    fn check_folder_free(
        &self,
        parent: Option<FolderId>,
        name: &str,
        except: Option<FolderId>,
    ) -> Result<(), StoreError> {
        if folder::name_taken(&self.saved_folders(), parent, name, except) {
            return Err(StoreError::FolderNameTaken {
                parent: parent.and_then(|id| Some(self.folder(id)?.name.clone())),
                name: name.to_owned(),
            });
        }
        Ok(())
    }

    /// The folder `choice` names, made when it is a path that is not there yet.
    pub fn choose_folder(&mut self, choice: FolderChoice) -> Result<Option<FolderId>, StoreError> {
        match choice {
            FolderChoice::Top => Ok(None),
            FolderChoice::Id(id) => {
                self.check_folder(Some(id))?;
                Ok(Some(id))
            }
            FolderChoice::Path(path) => {
                check_folder_path(path)?;
                let mut at = None;
                for name in path.split('/') {
                    let there = self
                        .saved_folders()
                        .into_iter()
                        .find(|folder| folder.parent == at && same_name(&folder.name, name));
                    at = Some(match there {
                        Some(folder) => folder.id,
                        None => self.add_folder(name, at)?.id,
                    });
                }
                Ok(at)
            }
        }
    }

    pub fn add_folder(
        &mut self,
        name: &str,
        parent: Option<FolderId>,
    ) -> Result<ConnectionFolder, StoreError> {
        check_folder_name(name)?;
        self.check_folder(parent)?;
        self.check_folder_free(parent, name, None)?;
        let folder = ConnectionFolder {
            id: FolderId::new(),
            name: name.to_owned(),
            parent,
        };
        let mut table = Table::new();
        set(&mut table, "id", Some(Value::from(folder.id.to_string())));
        set(&mut table, "name", Some(Value::from(name)));
        write_folder(&mut table, "parent", parent);
        if !matches!(self.doc.get("folders"), Some(Item::ArrayOfTables(_))) {
            // The first one goes above the connections; the others follow it.
            table.set_position(Some(-1));
            self.doc
                .insert("folders", Item::ArrayOfTables(ArrayOfTables::new()));
        }
        self.folder_tables().push(table);
        self.folders.push(FolderEntry::Saved(folder.clone()));
        Ok(folder)
    }

    pub fn rename_folder(
        &mut self,
        id: FolderId,
        name: &str,
    ) -> Result<ConnectionFolder, StoreError> {
        check_folder_name(name)?;
        let folder = self.folder(id).ok_or(StoreError::FolderNotFound(id))?;
        self.check_folder_free(folder.parent, name, Some(id))?;
        let folder = ConnectionFolder {
            name: name.to_owned(),
            ..folder.clone()
        };
        self.write_folder_name(id, name);
        Ok(folder)
    }

    /// Gives the folder it was in.
    pub fn move_folder(
        &mut self,
        id: FolderId,
        parent: Option<FolderId>,
    ) -> Result<Option<FolderId>, StoreError> {
        let folder = self
            .folder(id)
            .ok_or(StoreError::FolderNotFound(id))?
            .clone();
        self.check_folder(parent)?;
        let folders = self.saved_folders();
        if parent.is_some_and(|parent| {
            folder::path(&folders, parent)
                .iter()
                .any(|around| around.id == id)
        }) {
            return Err(StoreError::FolderInsideItself(folder.name));
        }
        self.check_folder_free(parent, &folder.name, Some(id))?;
        self.break_loops();
        self.write_folder_parent(id, parent);
        Ok(folder.parent)
    }

    /// `None` when there is no folder `id`. Unreadable connections in it stay untouched, as in
    /// [`Parsed::detach`].
    pub fn remove_folder(&mut self, id: FolderId) -> Option<FolderRemoval> {
        let removal = folder::removal(&self.saved_folders(), self.in_folders(), id)?;
        let parent = removal.removed.parent;
        for connection in &removal.connections {
            let index = self
                .position_of(*connection)
                .expect("a connection of the file");
            self.set_folder(index, parent);
        }
        for moved in &removal.folders {
            self.write_folder_parent(moved.id, parent);
            if let Some(name) = &moved.new_name {
                self.write_folder_name(moved.id, name);
            }
        }
        let index = self.folder_position(id);
        self.folder_tables().remove(index);
        self.folders.remove(index);
        Some(removal)
    }

    /// Gives the folder each connection was in, in the order of `moves`.
    pub fn move_connections(
        &mut self,
        moves: &[(ConnectionId, Option<FolderId>)],
    ) -> Result<Vec<(ConnectionId, Option<FolderId>)>, StoreError> {
        let mut before = Vec::with_capacity(moves.len());
        for (id, folder) in moves {
            self.check_folder(*folder)?;
            let index = self
                .position_of(*id)
                .ok_or(StoreError::ConnectionNotFound(*id))?;
            let Entry::Saved(saved) = &self.entries[index] else {
                unreachable!("position_of found a saved connection");
            };
            before.push((*id, saved.folder));
            self.set_folder(index, *folder);
        }
        Ok(before)
    }

    /// Writes the folder of the readable connection at `index`; [`Parsed::replace`] leaves that
    /// key alone.
    pub fn set_folder(&mut self, index: usize, folder: Option<FolderId>) {
        write_folder(self.connection_table(index), "folder", folder);
        if let Entry::Saved(saved) = &mut self.entries[index] {
            saved.folder = folder;
        }
    }

    /// The connection as it is afterwards.
    pub fn set_link(
        &mut self,
        id: ConnectionId,
        key: &LinkedKey,
        to: Option<&CollectionName>,
    ) -> Result<SavedConnection, StoreError> {
        let index = self
            .position_of(id)
            .ok_or(StoreError::ConnectionNotFound(id))?;
        if let Entry::Saved(saved) = &self.entries[index]
            && saved.config.kind != Database::MongoDb
        {
            return Err(StoreError::NoLinks(saved.config.kind));
        }
        let table = self.connection_table(index);
        write_link(table, key, to);
        let links = read_links(table);
        let Entry::Saved(saved) = &mut self.entries[index] else {
            unreachable!("position_of found a saved connection");
        };
        saved.links = links;
        Ok(SavedConnection::clone(saved))
    }

    fn in_folders(&self) -> impl Iterator<Item = (ConnectionId, Option<FolderId>)> {
        self.entries.iter().filter_map(|entry| match entry {
            Entry::Saved(saved) => Some((saved.id, saved.folder)),
            Entry::Skipped(_) => None,
        })
    }

    /// Folders on a loop of parents stand at the top, and the file still names the parents.
    /// Once one of them moves the others would move along, so the file then says what the app
    /// showed.
    fn break_loops(&mut self) {
        for folder in self.saved_folders() {
            if folder.parent.is_some() {
                continue;
            }
            let table = self.folder_table(folder.id);
            let named = table
                .get("parent")
                .and_then(Item::as_str)
                .and_then(|id| id.parse().ok());
            if named.is_some_and(|parent| self.folder(parent).is_some()) {
                self.write_folder_parent(folder.id, None);
            }
        }
    }

    fn write_folder_name(&mut self, id: FolderId, name: &str) {
        let table = self.folder_table(id);
        set(table, "name", Some(Value::from(name)));
        self.change_folder(id, |folder| folder.name = name.to_owned());
    }

    fn write_folder_parent(&mut self, id: FolderId, parent: Option<FolderId>) {
        write_folder(self.folder_table(id), "parent", parent);
        self.change_folder(id, |folder| folder.parent = parent);
    }

    fn change_folder(&mut self, id: FolderId, change: impl FnOnce(&mut ConnectionFolder)) {
        let index = self.folder_position(id);
        if let FolderEntry::Saved(folder) = &mut self.folders[index] {
            change(folder);
        }
    }

    fn folder_position(&self, id: FolderId) -> usize {
        self.folders
            .iter()
            .position(|entry| matches!(entry, FolderEntry::Saved(folder) if folder.id == id))
            .expect("a folder of the file")
    }

    fn folder_table(&mut self, id: FolderId) -> &mut Table {
        let index = self.folder_position(id);
        self.folder_tables()
            .get_mut(index)
            .expect("an entry came from `folders`")
    }

    fn folder_tables(&mut self) -> &mut ArrayOfTables {
        self.doc["folders"]
            .as_array_of_tables_mut()
            .expect("`folders` holds the tables")
    }

    fn environment_tables(&mut self) -> &mut ArrayOfTables {
        self.doc["environments"]
            .as_array_of_tables_mut()
            .expect("`environments` holds the tables")
    }
}

/// Where in the file a problem is, without quoting the file: the line may hold a password.
#[derive(Debug)]
pub enum FileError {
    Invalid {
        line: usize,
        column: usize,
        message: String,
    },
    Newer(i64),
}

/// `left_out`: see `ConnectionStore::without`.
pub fn parse(text: &str, left_out: Option<Database>) -> Result<Parsed, FileError> {
    let doc = Document::parse(text.to_owned()).map_err(|error| {
        let (line, column) = position(text, error.span().map_or(0, |span| span.start));
        FileError::Invalid {
            line,
            column,
            message: error.message().to_owned(),
        }
    })?;
    let root = doc.as_table();
    if root.is_empty() {
        // Comments alone stay above the version line.
        let doc = if text.trim().is_empty() {
            NEW_FILE.to_owned()
        } else if text.ends_with('\n') {
            format!("{text}version = {FORMAT_VERSION}\n")
        } else {
            format!("{text}\nversion = {FORMAT_VERSION}\n")
        };
        let mut doc = doc.parse().expect("comments and a version line parse");
        let environments = seed(&mut doc);
        return Ok(Parsed {
            doc,
            entries: Vec::new(),
            environments,
            folders: Vec::new(),
        });
    }
    let invalid = |item: Option<&Item>, message: &str| {
        let (line, column) = position(text, item.and_then(Item::span).map_or(0, |s| s.start));
        FileError::Invalid {
            line,
            column,
            message: message.to_owned(),
        }
    };
    let line_of = |table: &Table| position(text, table.span().map_or(0, |span| span.start)).0;
    let version = root.get("version");
    match version.map(|item| item.as_integer()) {
        None => return Err(invalid(None, "`version` is missing")),
        Some(None) => return Err(invalid(version, "`version` must be a whole number")),
        Some(Some(found)) if found > FORMAT_VERSION => return Err(FileError::Newer(found)),
        Some(Some(found)) if found < 1 => return Err(invalid(version, "`version` is unknown")),
        Some(Some(_)) => {}
    }

    let mut entries: Vec<Entry> = Vec::new();
    match root.get("connections") {
        None => {}
        Some(Item::ArrayOfTables(connections)) => {
            for table in connections.iter() {
                let line = line_of(table);
                let name = table.get("name").and_then(Item::as_str).map(str::to_owned);
                let skip = |reason: String| {
                    Entry::Skipped(Skipped {
                        kind: SkippedKind::Connection,
                        line,
                        name: name.clone(),
                        reason,
                    })
                };
                let entry = match read(table, left_out) {
                    Err(reason) => skip(reason),
                    Ok(saved) if earlier(&entries, |s| same_name(&s.name, &saved.name)) => {
                        skip("an earlier connection has this name".to_owned())
                    }
                    Ok(saved) if earlier(&entries, |s| s.id == saved.id) => {
                        skip("an earlier connection has this id".to_owned())
                    }
                    Ok(saved) => Entry::Saved(Box::new(saved)),
                };
                entries.push(entry);
            }
        }
        item @ Some(_) => {
            return Err(invalid(
                item,
                "`connections` must be written as [[connections]] tables",
            ));
        }
    }

    let mut environments: Vec<EnvironmentEntry> = Vec::new();
    let mut seeded = false;
    match root.get("environments") {
        None => seeded = true,
        Some(Item::ArrayOfTables(tables)) => {
            for table in tables.iter() {
                let skip = |reason: String| {
                    EnvironmentEntry::Skipped(Skipped {
                        kind: SkippedKind::Environment,
                        line: line_of(table),
                        name: table.get("name").and_then(Item::as_str).map(str::to_owned),
                        reason,
                    })
                };
                let saved = |same: &dyn Fn(&Environment) -> bool| {
                    environments.iter().any(|entry| {
                        matches!(entry, EnvironmentEntry::Saved(environment) if same(environment))
                    })
                };
                let entry = match read_environment(table) {
                    Err(reason) => skip(reason),
                    Ok(found) if saved(&|e| same_name(&e.name, &found.name)) => {
                        skip("an earlier environment has this name".to_owned())
                    }
                    Ok(found) if saved(&|e| e.id == found.id) => {
                        skip("an earlier environment has this id".to_owned())
                    }
                    Ok(found) => EnvironmentEntry::Saved(found),
                };
                environments.push(entry);
            }
        }
        Some(Item::Value(Value::Array(array))) if array.is_empty() => {}
        item @ Some(_) => {
            return Err(invalid(
                item,
                "`environments` must be written as [[environments]] tables, or as `environments = []`",
            ));
        }
    }

    let mut folders: Vec<FolderEntry> = Vec::new();
    match root.get("folders") {
        None => {}
        Some(Item::ArrayOfTables(tables)) => {
            for table in tables.iter() {
                let skip = |reason: String| {
                    FolderEntry::Skipped(Skipped {
                        kind: SkippedKind::Folder,
                        line: line_of(table),
                        name: table.get("name").and_then(Item::as_str).map(str::to_owned),
                        reason,
                    })
                };
                let entry = match read_folder(table) {
                    Err(reason) => skip(reason),
                    Ok(found)
                        if folders.iter().any(
                            |entry| matches!(entry, FolderEntry::Saved(f) if f.id == found.id),
                        ) =>
                    {
                        skip("an earlier folder has this id".to_owned())
                    }
                    Ok(found) => FolderEntry::Saved(found),
                };
                folders.push(entry);
            }
        }
        Some(Item::Value(Value::Array(array))) if array.is_empty() => {}
        item @ Some(_) => {
            return Err(invalid(
                item,
                "`folders` must be written as [[folders]] tables",
            ));
        }
    }
    show_lost_at_the_top(&mut folders, &mut entries);

    let mut doc = doc.into_mut();
    if seeded {
        environments = seed(&mut doc);
    }
    Ok(Parsed {
        doc,
        entries,
        environments,
        folders,
    })
}

/// See [`Parsed`]: a folder that is not there counts as none, and so do parents that make a
/// loop.
fn show_lost_at_the_top(folders: &mut [FolderEntry], entries: &mut [Entry]) {
    let parents: HashMap<FolderId, Option<FolderId>> = folders
        .iter()
        .filter_map(|entry| match entry {
            FolderEntry::Saved(folder) => Some((folder.id, folder.parent)),
            FolderEntry::Skipped(_) => None,
        })
        .collect();
    let known = |id: &FolderId| parents.contains_key(id);
    for entry in folders {
        if let FolderEntry::Saved(folder) = entry {
            let lost = folder::on_loop(folder.id, &parents);
            folder.parent = folder.parent.filter(known).filter(|_| !lost);
        }
    }
    for entry in entries {
        if let Entry::Saved(saved) = entry {
            saved.folder = saved.folder.filter(known);
        }
    }
}

/// A file of an old version has no `environments`: it reads as the built-in environments, and the
/// next write puts them in the file, above the connections.
fn seed(doc: &mut DocumentMut) -> Vec<EnvironmentEntry> {
    let built_in = Environment::built_in();
    let mut tables = ArrayOfTables::new();
    for environment in &built_in {
        let mut table = environment_table(environment);
        table.set_position(Some(-1));
        tables.push(table);
    }
    doc.insert("environments", Item::ArrayOfTables(tables));
    built_in.into_iter().map(EnvironmentEntry::Saved).collect()
}

fn earlier(entries: &[Entry], same: impl Fn(&SavedConnection) -> bool) -> bool {
    entries
        .iter()
        .any(|entry| matches!(entry, Entry::Saved(saved) if same(saved)))
}

fn read(table: &Table, left_out: Option<Database>) -> Result<SavedConnection, String> {
    let id = text(table, "id")?
        .ok_or("`id` is missing")?
        .parse::<ConnectionId>()
        .map_err(|_| "`id` is not a UUID")?;
    let name = text(table, "name")?.ok_or("`name` is missing")?;
    check_name(name).map_err(|error| error.to_string())?;
    let kind = text(table, "kind")?.ok_or("`kind` is missing")?;
    let kind = database_named(kind)
        .filter(|kind| Some(*kind) != left_out)
        .ok_or_else(|| format!("kind `{kind}` is not supported by this version"))?;
    let product = match text(table, "product")? {
        None => None,
        Some("mysql") => Some(MySqlProduct::MySql),
        Some("mariadb") => Some(MySqlProduct::MariaDb),
        Some(other) => {
            return Err(format!(
                "product `{other}` is not supported by this version"
            ));
        }
    };
    let product = product.filter(|_| kind == DbKind::MySql);
    let mut config = ConnectionConfig::new(kind);
    if kind == DbKind::Sqlite {
        config.path = Some(PathBuf::from(
            text(table, "path")?.ok_or("`path` is missing")?,
        ));
    } else {
        config.host = text(table, "host")?.map(str::to_owned);
        config.database = text(table, "database")?.map(str::to_owned);
        config.user = text(table, "user")?.map(str::to_owned);
        let reach = kind.reach();
        if config.user.is_some() && reach.login == Login::ApiKey {
            return Err(format!("{} has no user name; remove `user`", kind.name()));
        }
        if config.database.is_some() && !reach.names_database {
            return Err(format!(
                "{} names no database; remove `database`",
                kind.name()
            ));
        }
        config.port = match table.get("port") {
            None => None,
            Some(item) => Some(
                item.as_integer()
                    .and_then(|port| u16::try_from(port).ok())
                    .filter(|port| *port > 0)
                    .ok_or("`port` must be a number from 1 to 65535")?,
            ),
        };
        if reach.server_set {
            read_servers(table, &mut config)?;
        }
    }
    let password = match table.get("password") {
        None => PasswordStorage::None,
        Some(item) if item.as_str() == Some("keychain") => PasswordStorage::Keychain,
        Some(_) => {
            return Err(
                "`password` must be \"keychain\" or left out: passwords are not kept in this file"
                    .to_owned(),
            );
        }
    };
    let environment = match text(table, "environment")? {
        None => None,
        Some(id) => Some(
            id.parse::<EnvironmentId>()
                .map_err(|_| "`environment` is not a UUID")?,
        ),
    };
    // Connections to MongoDB were saved without the key when nothing could write there.
    let read_only = flag(table, "read_only")?.unwrap_or(kind == Database::MongoDb);
    config.read_only = read_only;
    let mut ssh_secret = PasswordStorage::None;
    let mut ssh_jump_secret = PasswordStorage::None;
    if let Some(item) = table.get("ssh") {
        if kind == DbKind::Sqlite {
            return Err("SQLite connections do not go through SSH; remove `ssh`".to_owned());
        }
        let ssh = item.as_table_like().ok_or("`ssh` must be a table")?;
        ssh_secret = read_ssh_secret(ssh, "ssh")?;
        if let Some(jump) = ssh.get("jump").and_then(Item::as_table_like) {
            ssh_jump_secret = read_ssh_secret(jump, "ssh.jump")?;
        }
        config.ssh = Some(read_ssh(ssh)?);
    }
    if let Some(item) = table.get("tls") {
        if kind == DbKind::Sqlite {
            return Err("SQLite connections do not use TLS; remove `tls`".to_owned());
        }
        let tls = item.as_table_like().ok_or("`tls` must be a table")?;
        config.tls = read_tls(tls)?;
        offered(kind, &config.tls).map_err(|error| error.to_string())?;
    }
    if let Some(options) = table.get("options") {
        let options = options.as_table_like().ok_or("`options` must be a table")?;
        for (key, item) in options.iter() {
            if key.to_ascii_lowercase().contains("password") {
                return Err(format!(
                    "option `{key}` holds a secret; secrets are not kept in this file"
                ));
            }
            let value = item
                .as_str()
                .ok_or_else(|| format!("option `{key}` must be text"))?;
            config.options.insert(key.to_owned(), value.to_owned());
        }
    }
    Ok(SavedConnection {
        id,
        name: name.to_owned(),
        config,
        product,
        password,
        ssh_secret,
        ssh_jump_secret,
        environment,
        read_only,
        folder: folder_key(table, "folder"),
        links: match kind {
            Database::MongoDb => read_links(table),
            _ => Vec::new(),
        },
    })
}

/// `hosts` when there are several servers, `host` and `port` for one.
fn read_servers(table: &Table, config: &mut ConnectionConfig) -> Result<(), String> {
    let name = |key| text(table, key).map(|name| name.filter(|name| !name.is_empty()));
    config.set = ServerSet {
        srv: flag(table, "srv")?.unwrap_or(false),
        more: Vec::new(),
        direct: flag(table, "direct")?.unwrap_or(false),
        name: name("replica_set")?.map(str::to_owned),
        auth_database: name("auth_database")?.map(str::to_owned),
    };
    if let Some(item) = table.get("hosts") {
        if config.host.is_some() || config.port.is_some() {
            return Err("`hosts` goes without `host` and `port`".to_owned());
        }
        let servers = item.as_array().and_then(|servers| {
            let each = servers.iter().map(|server| server.as_str()?.parse().ok());
            each.collect::<Option<Vec<HostPort>>>()
        });
        let mut servers = servers.unwrap_or_default().into_iter();
        let first = servers
            .next()
            .ok_or("`hosts` must be a list of servers, each \"host\" or \"host:port\"")?;
        config.host = Some(first.host);
        config.port = first.port;
        config.set.more = servers.collect();
    }
    check_servers(config).map_err(|error| error.to_string())
}

/// What an address says of its servers must hold for a connection made another way too.
pub(crate) fn check_servers(config: &ConnectionConfig) -> Result<(), StoreError> {
    let set = &config.set;
    if !config.kind.reach().server_set {
        return match *set == ServerSet::default() {
            true => Ok(()),
            false => Err(StoreError::OneServer(config.kind)),
        };
    }
    let alone = config.port.is_none() && set.more.is_empty();
    if set.srv && (config.host.is_none() || !alone) {
        return Err(StoreError::DnsNamesServers);
    }
    if set.direct && (set.srv || !set.more.is_empty()) {
        return Err(StoreError::DirectToOne);
    }
    Ok(())
}

/// A link that cannot be read counts as none and stays in the file: it is no reason to lose the
/// connection.
fn read_links(table: &Table) -> Vec<Link> {
    let links = table.get("links").and_then(Item::as_table_like);
    let links = links.into_iter().flat_map(TableLike::iter);
    let mut read: Vec<Link> = Vec::new();
    for (key, to) in links {
        if let Ok(key) = key.parse::<LinkedKey>()
            && let Some(to) = to.as_str().and_then(collection_named)
            && read.iter().all(|link| link.key != key)
        {
            read.push(Link { key, to });
        }
    }
    read
}

/// A value that is not an `id` counts as none: where a connection is shown is no reason to lose
/// it.
fn folder_key(table: &Table, key: &str) -> Option<FolderId> {
    table.get(key)?.as_str()?.parse().ok()
}

fn read_folder(table: &Table) -> Result<ConnectionFolder, String> {
    let id = text(table, "id")?
        .ok_or("`id` is missing")?
        .parse::<FolderId>()
        .map_err(|_| "`id` is not a UUID")?;
    let name = text(table, "name")?.ok_or("`name` is missing")?;
    check_folder_name(name).map_err(|error| error.to_string())?;
    Ok(ConnectionFolder {
        id,
        name: name.to_owned(),
        parent: folder_key(table, "parent"),
    })
}

pub(crate) const TWO_JUMPS: &str =
    "a connection goes through one jump host; a longer chain goes in ~/.ssh/config";

/// `[connections.ssh]`: `config` alone, or the fields of a server with `jump` in front.
fn read_ssh(table: &dyn TableLike) -> Result<SshRoute, String> {
    let Some(config) = table.get("config") else {
        let mut server = read_server(table, "ssh")?;
        if let Some(jump) = table.get("jump") {
            let jump = jump.as_table_like().ok_or("`ssh.jump` must be a table")?;
            if jump.contains_key("jump") || jump.contains_key("config") {
                return Err(TWO_JUMPS.to_owned());
            }
            server.jump = Some(Box::new(read_server(jump, "ssh.jump")?));
        }
        return Ok(SshRoute::Server(server));
    };
    let name = config.as_str().ok_or("`ssh.config` must be text")?;
    check_ssh_alias(name).map_err(|why| format!("`ssh.config`: {why}"))?;
    for key in ["host", "port", "user", "auth", "key", "jump"] {
        if table.contains_key(key) {
            return Err(format!(
                "`ssh.config` goes alone: take out `ssh.{key}`, or `ssh.config`"
            ));
        }
    }
    Ok(SshRoute::Alias(name.to_owned()))
}

fn read_ssh_secret(table: &dyn TableLike, place: &str) -> Result<PasswordStorage, String> {
    match table.get("secret") {
        None => Ok(PasswordStorage::None),
        Some(item) if item.as_str() == Some("keychain") => Ok(PasswordStorage::Keychain),
        Some(_) => Err(format!(
            "`{place}.secret` must be \"keychain\" or left out: secrets are not kept in this file"
        )),
    }
}

fn read_server(table: &dyn TableLike, place: &str) -> Result<SshConfig, String> {
    let text = |key: &str| match table.get(key) {
        None => Ok(None),
        Some(item) => item
            .as_str()
            .map(Some)
            .ok_or_else(|| format!("`{place}.{key}` must be text")),
    };
    let missing = |key: &str| format!("`{place}.{key}` is missing");
    let host = text("host")?.ok_or_else(|| missing("host"))?;
    let user = text("user")?.ok_or_else(|| missing("user"))?;
    let port = match table.get("port") {
        None => None,
        Some(item) => Some(
            item.as_integer()
                .and_then(|port| u16::try_from(port).ok())
                .filter(|port| *port > 0)
                .ok_or_else(|| format!("`{place}.port` must be a number from 1 to 65535"))?,
        ),
    };
    let auth = match text("auth")?.ok_or_else(|| missing("auth"))? {
        "password" => SshAuth::Password,
        "key" => SshAuth::Key {
            path: PathBuf::from(
                text("key")?.ok_or_else(|| format!("{} for auth \"key\"", missing("key")))?,
            ),
        },
        "agent" => SshAuth::Agent,
        other => {
            return Err(format!(
                "`{place}.auth` `{other}` is not supported; use \"password\", \"key\" or \"agent\""
            ));
        }
    };
    Ok(SshConfig {
        host: host.to_owned(),
        port,
        user: user.to_owned(),
        auth,
        jump: None,
    })
}

/// `[connections.tls]`. Without `mode` the connection goes without TLS, as one saved by an old
/// version.
fn read_tls(table: &dyn TableLike) -> Result<TlsConfig, String> {
    let text = |key: &str| {
        table
            .get(key)
            .map(|item| item.as_str())
            .map(|value| value.ok_or_else(|| format!("`tls.{key}` must be text")))
            .transpose()
    };
    let mode = match text("mode")? {
        None => None,
        Some(name) => Some(TlsMode::from_name(name).ok_or_else(|| {
            format!(
                "`tls.mode` `{name}` is not supported; use \"disable\", \"prefer\", \"require\", \
                 \"verify-ca\" or \"verify-full\""
            )
        })?),
    };
    let path = |key: &str| text(key).map(|value| value.map(PathBuf::from));
    let tls = TlsConfig {
        mode,
        ca_file: path("ca")?,
        client_cert: path("cert")?,
        client_key: path("key")?,
        server_name: None,
    };
    if tls.client_cert.is_some() != tls.client_key.is_some() {
        return Err("`tls.cert` and `tls.key` go together".to_owned());
    }
    Ok(tls)
}

/// Only `id`, `name`, `label` and `color` must be there; a key left out takes the value of a
/// connection without an environment. A key that is there must be right.
fn read_environment(table: &Table) -> Result<Environment, String> {
    let id = text(table, "id")?
        .ok_or("`id` is missing")?
        .parse::<EnvironmentId>()
        .map_err(|_| "`id` is not a UUID")?;
    let name = text(table, "name")?.ok_or("`name` is missing")?;
    check_environment_name(name).map_err(|error| error.to_string())?;
    let label = text(table, "label")?.ok_or("`label` is missing")?;
    check_label(label).map_err(|error| error.to_string())?;
    let color = text(table, "color")?.ok_or("`color` is missing")?;
    let color = EnvironmentColor::from_name(color).ok_or_else(|| {
        let names: Vec<&str> = EnvironmentColor::ALL.iter().map(|c| c.name()).collect();
        format!("`color` must be one of {}", names.join(", "))
    })?;
    let default = Safety::NO_ENVIRONMENT;
    let timeout = |key: &str| -> Result<Option<std::time::Duration>, String> {
        match text(table, key)? {
            None => Ok(if key == "idle_close" {
                default.idle_close
            } else {
                default.idle_rollback
            }),
            Some(value) => parse_timeout(value).ok_or_else(|| {
                format!("`{key}` must be a time such as \"30s\", \"5m\", \"1h\", or \"never\"")
            }),
        }
    };
    Ok(Environment {
        id,
        name: name.to_owned(),
        label: label.to_owned(),
        color,
        read_only: flag(table, "read_only")?.unwrap_or(false),
        safety: Safety {
            confirm: flag(table, "confirm")?.unwrap_or(default.confirm),
            manual_commit: flag(table, "manual_commit")?.unwrap_or(default.manual_commit),
            idle_close: timeout("idle_close")?,
            idle_rollback: timeout("idle_rollback")?,
        },
    })
}

fn flag(table: &Table, key: &str) -> Result<Option<bool>, String> {
    match table.get(key) {
        None => Ok(None),
        Some(item) => item
            .as_bool()
            .map(Some)
            .ok_or_else(|| format!("`{key}` must be true or false")),
    }
}

fn text<'a>(table: &'a Table, key: &str) -> Result<Option<&'a str>, String> {
    match table.get(key) {
        None => Ok(None),
        Some(item) => item
            .as_str()
            .map(Some)
            .ok_or_else(|| format!("`{key}` must be text")),
    }
}

fn table(saved: &SavedConnection) -> Table {
    let mut table = Table::new();
    write_fields(&mut table, saved);
    write_folder(&mut table, "folder", saved.folder);
    table
}

fn write_folder(table: &mut Table, key: &str, folder: Option<FolderId>) {
    set(table, key, folder.map(|id| Value::from(id.to_string())));
}

/// The last place in the document of `table` and the tables in it.
fn last_position(table: &Table) -> Option<isize> {
    let inside = table.iter().filter_map(|(_, item)| match item {
        Item::Table(table) => last_position(table),
        Item::ArrayOfTables(tables) => tables.iter().filter_map(last_position).max(),
        _ => None,
    });
    inside.chain(table.position()).max()
}

/// Tables with one position are written in the order they have in the document.
fn put_at(table: &mut Table, position: isize) {
    table.set_position(Some(position));
    for (_, item) in table.iter_mut() {
        match item {
            Item::Table(table) => put_at(table, position),
            Item::ArrayOfTables(tables) => {
                for table in tables.iter_mut() {
                    put_at(table, position);
                }
            }
            _ => {}
        }
    }
}

/// The `kind` of a connection in the file, and the database of a history entry.
pub(crate) fn kind_name(kind: Database) -> &'static str {
    match kind {
        Database::Sql(DbKind::Postgres) => "postgres",
        Database::Sql(DbKind::MySql) => "mysql",
        Database::Sql(DbKind::Sqlite) => "sqlite",
        Database::Sql(DbKind::SqlServer) => "sqlserver",
        Database::Qdrant => "qdrant",
        Database::MongoDb => "mongodb",
    }
}

pub(crate) fn database_named(name: &str) -> Option<Database> {
    Database::ALL
        .into_iter()
        .find(|database| kind_name(*database) == name)
}

fn write_fields(table: &mut Table, saved: &SavedConnection) {
    let config = &saved.config;
    let text = |text: &str| Some(Value::from(text));
    set(table, "id", text(&saved.id.to_string()));
    set(table, "name", text(&saved.name));
    set(table, "kind", text(kind_name(config.kind)));
    let product = saved.product.map(|product| match product {
        MySqlProduct::MySql => "mysql",
        MySqlProduct::MariaDb => "mariadb",
    });
    set(table, "product", product.and_then(text));
    set(table, "host", config.host.as_deref().and_then(text));
    set(
        table,
        "port",
        config.port.map(|port| Value::from(i64::from(port))),
    );
    write_servers(table, config);
    set(table, "database", config.database.as_deref().and_then(text));
    set(table, "user", config.user.as_deref().and_then(text));
    let auth_database = config.set.auth_database.as_deref();
    set(table, "auth_database", auth_database.and_then(text));
    let path = config.path.as_ref().map(|path| path.to_string_lossy());
    set(table, "path", path.as_deref().and_then(text));
    let password = (saved.password == PasswordStorage::Keychain).then_some("keychain");
    set(table, "password", password.and_then(text));
    set(
        table,
        "environment",
        saved
            .environment
            .map(|environment| Value::from(environment.to_string())),
    );
    match config.kind {
        Database::MongoDb => set(table, "read_only", Some(Value::from(saved.read_only))),
        _ => set_flag(table, "read_only", saved.read_only),
    }

    let ssh_secrets = [saved.ssh_secret, saved.ssh_jump_secret];
    write_ssh(table, config.ssh.as_ref(), ssh_secrets);
    write_tls(table, &config.tls);
    if config.kind == Database::MongoDb {
        for link in &saved.links {
            write_link(table, &link.key, Some(&link.to));
        }
    } else {
        table.remove("links");
    }

    if config.options.is_empty() {
        table.remove("options");
        return;
    }
    if !table.get("options").is_some_and(Item::is_table_like) {
        table.insert("options", Item::Table(Table::new()));
    }
    let options = table["options"]
        .as_table_like_mut()
        .expect("`options` was just made a table");
    let gone: Vec<String> = options
        .iter()
        .map(|(key, _)| key.to_owned())
        .filter(|key| !config.options.contains_key(key))
        .collect();
    for key in gone {
        options.remove(&key);
    }
    for (key, option) in &config.options {
        set(options, key, text(option));
    }
}

/// Over `host` and `port`, which name one server.
fn write_servers(table: &mut Table, config: &ConnectionConfig) {
    let several = (!config.set.more.is_empty()).then(|| {
        let first = config.host.clone().map(|host| HostPort {
            host,
            port: config.port,
        });
        let servers = first.iter().chain(&config.set.more);
        Value::from_iter(servers.map(HostPort::to_string))
    });
    if several.is_some() {
        table.remove("host");
        table.remove("port");
    }
    set(table, "hosts", several);
    set_flag(table, "srv", config.set.srv);
    set_flag(table, "direct", config.set.direct);
    let name = config.set.name.as_deref().map(Value::from);
    set(table, "replica_set", name);
}

/// `None` takes the link out. The same key written another way, as `'shop."orders".customer_id'`,
/// goes with it.
fn write_link(table: &mut Table, key: &LinkedKey, to: Option<&CollectionName>) {
    let name = key.to_string();
    if let Some(links) = table.get_mut("links").and_then(Item::as_table_like_mut) {
        let same = |other: &str| other.parse().as_ref() == Ok(key);
        let others: Vec<String> = links
            .iter()
            .map(|(other, _)| other.to_owned())
            .filter(|other| *other != name && same(other))
            .collect();
        for other in others {
            links.remove(&other);
        }
        if to.is_none() {
            links.remove(&name);
            if links.is_empty() {
                table.remove("links");
            }
        }
    }
    if let Some(to) = to {
        let to = Value::from(to.to_string());
        set(table_in(table, "links"), &name, Some(to));
    }
}

fn write_ssh(
    table: &mut Table,
    ssh: Option<&SshRoute>,
    [secret, jump_secret]: [PasswordStorage; 2],
) {
    let Some(ssh) = ssh else {
        table.remove("ssh");
        return;
    };
    let out = table_in(table, "ssh");
    match ssh {
        SshRoute::Alias(name) => {
            for key in ["host", "port", "user", "auth", "key", "jump"] {
                out.remove(key);
            }
            set(out, "config", Some(Value::from(name)));
        }
        SshRoute::Server(server) => {
            out.remove("config");
            write_server(out, server);
        }
    }
    write_ssh_secret(out, secret);
    match ssh.server().and_then(|server| server.jump.as_ref()) {
        Some(jump) => {
            let out = table_in(out, "jump");
            write_server(out, jump);
            write_ssh_secret(out, jump_secret);
        }
        None => {
            out.remove("jump");
        }
    }
}

/// The table at `key`, made when there is none.
fn table_in<'a>(table: &'a mut dyn TableLike, key: &str) -> &'a mut dyn TableLike {
    if !table.get(key).is_some_and(Item::is_table_like) {
        table.insert(key, Item::Table(Table::new()));
    }
    table
        .get_mut(key)
        .and_then(Item::as_table_like_mut)
        .expect("just made a table")
}

fn write_ssh_secret(out: &mut dyn TableLike, secret: PasswordStorage) {
    let secret = (secret == PasswordStorage::Keychain).then(|| Value::from("keychain"));
    set(out, "secret", secret);
}

fn write_server(out: &mut dyn TableLike, ssh: &SshConfig) {
    let text = |text: &str| Some(Value::from(text));
    set(out, "host", text(&ssh.host));
    set(
        out,
        "port",
        ssh.port.map(|port| Value::from(i64::from(port))),
    );
    set(out, "user", text(&ssh.user));
    let (auth, key) = match &ssh.auth {
        SshAuth::Password => ("password", None),
        SshAuth::Key { path } => ("key", Some(path.to_string_lossy())),
        SshAuth::Agent => ("agent", None),
    };
    set(out, "auth", text(auth));
    set(out, "key", key.as_deref().and_then(text));
}

/// What a connection keeps of its TLS settings: the name to check is the engine's. What the
/// database's driver cannot do: SQL Server has three modes and no client certificate.
pub(crate) fn offered(kind: Database, tls: &TlsConfig) -> Result<(), StoreError> {
    let can = kind.reach();
    if let Some(mode) = tls.mode
        && !can.tls_modes.contains(&mode)
    {
        return Err(StoreError::TlsModeNotOffered { kind, mode });
    }
    if !can.client_certificate && (tls.client_cert.is_some() || tls.client_key.is_some()) {
        return Err(StoreError::NoClientCertificate(kind));
    }
    Ok(())
}

pub(crate) fn has_tls(tls: &TlsConfig) -> bool {
    tls.mode.is_some()
        || tls.ca_file.is_some()
        || tls.client_cert.is_some()
        || tls.client_key.is_some()
}

fn write_tls(table: &mut Table, tls: &TlsConfig) {
    if !has_tls(tls) {
        table.remove("tls");
        return;
    }
    if !table.get("tls").is_some_and(Item::is_table_like) {
        table.insert("tls", Item::Table(Table::new()));
    }
    let out = table["tls"]
        .as_table_like_mut()
        .expect("`tls` was just made a table");
    let path = |path: &Option<PathBuf>| {
        path.as_ref()
            .map(|path| Value::from(path.to_string_lossy().as_ref()))
    };
    set(out, "mode", tls.mode.map(|mode| Value::from(mode.as_str())));
    set(out, "ca", path(&tls.ca_file));
    set(out, "cert", path(&tls.client_cert));
    set(out, "key", path(&tls.client_key));
}

fn environment_table(environment: &Environment) -> Table {
    let mut table = Table::new();
    write_environment(&mut table, environment);
    table
}

fn write_environment(table: &mut Table, environment: &Environment) {
    let safety = &environment.safety;
    let text = |text: &str| Some(Value::from(text));
    set(table, "id", text(&environment.id.to_string()));
    set(table, "name", text(&environment.name));
    set(table, "label", text(&environment.label));
    set(table, "color", text(environment.color.name()));
    set(table, "confirm", Some(Value::from(safety.confirm)));
    set(table, "read_only", Some(Value::from(environment.read_only)));
    set(
        table,
        "manual_commit",
        Some(Value::from(safety.manual_commit)),
    );
    for (key, timeout) in [
        ("idle_close", safety.idle_close),
        ("idle_rollback", safety.idle_rollback),
    ] {
        // `"05m"` typed by hand stays while it still means five minutes.
        let same = table
            .get(key)
            .and_then(Item::as_str)
            .and_then(parse_timeout)
            == Some(timeout);
        if !same {
            set(table, key, text(&format_timeout(timeout)));
        }
    }
}

/// Leaves a value that does not change as it is, comment and layout included.
fn set(table: &mut dyn TableLike, key: &str, new: Option<Value>) {
    let Some(new) = new else {
        table.remove(key);
        return;
    };
    match table.get_mut(key).and_then(Item::as_value_mut) {
        Some(old) if same_value(old, &new) => {}
        Some(old) => {
            let decor = old.decor().clone();
            *old = new;
            *old.decor_mut() = decor;
        }
        None => {
            table.insert(key, Item::Value(new));
        }
    }
}

/// A key set to `false` by hand stays; this version leaves it out.
fn set_flag(table: &mut dyn TableLike, key: &str, on: bool) {
    if on || table.get(key).and_then(Item::as_bool) != Some(false) {
        set(table, key, on.then(|| Value::from(true)));
    }
}

fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::String(a), Value::String(b)) => a.value() == b.value(),
        (Value::Integer(a), Value::Integer(b)) => a.value() == b.value(),
        (Value::Boolean(a), Value::Boolean(b)) => a.value() == b.value(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_value(a, b))
        }
        _ => false,
    }
}

/// 1-based line and column (in characters) of a byte offset.
fn position(text: &str, offset: usize) -> (usize, usize) {
    let before = &text[..offset.min(text.len())];
    let line = before.matches('\n').count() + 1;
    let column = before[before.rfind('\n').map_or(0, |i| i + 1)..]
        .chars()
        .count()
        + 1;
    (line, column)
}
