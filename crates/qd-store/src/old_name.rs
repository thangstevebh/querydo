//! The app's first name, `querydesk`: its folder moves to `querydo`, and its passwords move to the
//! keychain service `querydo` one at a time, as each is needed.

use std::fs::{self, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use secrecy::SecretString;

use crate::StoreError;
use crate::secret::{Prompt, SecretError, SecretStore};

/// The folder of the app's files in each base folder, and the keychain service.
pub const NAME: &str = "querydo";
/// The app's name before it was querydo.
pub const OLD_NAME: &str = "querydesk";

/// The locks a running querydesk holds in its folder, by sub-folder.
const OLD_LOCKS: [(&str, &str); 2] = [("workspace", "workspace.lock"), ("queries", "queries.lock")];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Folder {
    /// `connections.toml` and the trusted host keys (`QD_CONFIG_DIR`).
    Config,
    /// The workspace, the queries, the history and the logs (`QD_DATA_DIR`).
    Data,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OldFolder {
    /// `<base>/querydesk` is now `<base>/querydo`.
    Moved(PathBuf),
    /// querydesk is running and holds `<base>/querydesk`: left in place, and used as it is
    /// until it moves.
    InUse(PathBuf),
    /// No old folder, or the new one is already there.
    Nothing,
}

/// The folder of the app's files under `base` (`~/Library/Application Support` on macOS): the
/// old one while it has not moved and there is no new one, so nothing makes a new folder
/// that would keep the old one from moving.
pub fn folder_in(base: &Path) -> PathBuf {
    let new = base.join(NAME);
    let old = base.join(OLD_NAME);
    if fs::symlink_metadata(&new).is_err() && old.is_dir() {
        old
    } else {
        new
    }
}

/// Moves the old folder to the new one in the base folder of each of `folders` whose variable
/// (`QD_CONFIG_DIR`, `QD_DATA_DIR`) is unset. Only the app's start and `qd`'s saved
/// connections call it: tests never come through either, so they never move the user's
/// folder. On macOS both kinds share one base folder.
pub fn move_old_folders(folders: &[Folder]) -> Result<Vec<OldFolder>, StoreError> {
    let Some(dirs) = directories::BaseDirs::new() else {
        return Ok(Vec::new());
    };
    let mut bases: Vec<PathBuf> = Vec::new();
    for folder in folders {
        let (variable, base) = match folder {
            Folder::Config => (crate::store::CONFIG_DIR_VARIABLE, dirs.config_dir()),
            Folder::Data => (crate::workspace::DATA_DIR_VARIABLE, dirs.data_dir()),
        };
        let set = std::env::var_os(variable).is_some_and(|value| !value.is_empty());
        if !set && !bases.iter().any(|known| known == base) {
            bases.push(base.to_owned());
        }
    }
    bases.iter().map(|base| move_old_folder(base)).collect()
}

/// Moves `<base>/querydesk` to `<base>/querydo` when only the old one is there and no running
/// querydesk holds it. A single rename on one disk: every file moves, or none. An old folder
/// that is a link to a folder elsewhere moves as the link.
pub fn move_old_folder(base: &Path) -> Result<OldFolder, StoreError> {
    let old = base.join(OLD_NAME);
    let new = base.join(NAME);
    if fs::symlink_metadata(&new).is_ok() || !old.is_dir() {
        return Ok(OldFolder::Nothing);
    }
    if held_by_old_app(&old)? {
        return Ok(OldFolder::InUse(old));
    }
    match fs::rename(&old, &new) {
        Ok(()) => Ok(OldFolder::Moved(new)),
        // Another process of the new app moved it first, or made the new folder meanwhile.
        Err(_) if !old.exists() || fs::symlink_metadata(&new).is_ok() => Ok(OldFolder::Nothing),
        Err(source) => Err(StoreError::Io { path: old, source }),
    }
}

/// A running querydesk holds the lock of its workspace and of its queries while it runs.
fn held_by_old_app(old: &Path) -> Result<bool, StoreError> {
    for (dir, name) in OLD_LOCKS {
        let path = old.join(dir).join(name);
        let lock = match OpenOptions::new().write(true).open(&path) {
            Ok(lock) => lock,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(source) => return Err(StoreError::Io { path, source }),
        };
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(true),
            Err(TryLockError::Error(source)) => return Err(StoreError::Io { path, source }),
        }
    }
    Ok(false)
}

/// Passwords under the new keychain service, taken from the old one the first time each is
/// read: copied to the new service, then deleted from the old. Saving or deleting a password
/// also removes the old item, so none is left behind.
pub struct WithOldSecrets {
    new: Arc<dyn SecretStore>,
    old: Arc<dyn SecretStore>,
}

impl WithOldSecrets {
    pub fn new(new: Arc<dyn SecretStore>, old: Arc<dyn SecretStore>) -> Self {
        Self { new, old }
    }
}

impl SecretStore for WithOldSecrets {
    fn get(&self, account: &str, prompt: Prompt) -> Result<Option<SecretString>, SecretError> {
        if let Some(secret) = self.new.get(account, prompt)? {
            return Ok(Some(secret));
        }
        let Some(secret) = self.old.get(account, prompt)? else {
            return Ok(None);
        };
        // The password was read, so it is used even when the copy fails; the next read tries
        // the copy again.
        if self.new.set(account, &secret, prompt).is_ok() {
            let _ = self.old.delete(account, Prompt::Never);
        }
        Ok(Some(secret))
    }

    fn set(&self, account: &str, secret: &SecretString, prompt: Prompt) -> Result<(), SecretError> {
        self.new.set(account, secret, prompt)?;
        let _ = self.old.delete(account, Prompt::Never);
        Ok(())
    }

    fn delete(&self, account: &str, prompt: Prompt) -> Result<(), SecretError> {
        self.new.delete(account, prompt)?;
        self.old.delete(account, prompt)
    }
}
