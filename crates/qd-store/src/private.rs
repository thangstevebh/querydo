//! Folders and files only the user can read: they may hold names of servers, SQL and values
//! typed into it, never passwords.

use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::StoreError;

/// Creates `dir` and any missing parent with mode `0700`.
pub fn create_dir(dir: &Path) -> Result<(), StoreError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|source| StoreError::Io {
            path: dir.to_owned(),
            source,
        })
}

/// Writes `path` with mode `0600` through a temporary file and a rename, so a reader sees the
/// old file or the new one, never half of one, and a crash midway leaves the old one.
pub fn write_file(path: &Path, contents: impl AsRef<[u8]>) -> Result<(), StoreError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .expect("a file path")
        .to_string_lossy()
        .into_owned();
    let temp = path.with_file_name(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let written = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(contents.as_ref())?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written.map_err(|source| StoreError::Io {
        path: path.to_owned(),
        source,
    })
}

/// Locks `<dir>/<name>` without waiting, for as long as the returned file lives, so a second
/// app gets [`StoreError::WorkspaceInUse`] instead of writing over the first one's files.
pub fn hold_lock(dir: &Path, name: &str) -> Result<File, StoreError> {
    let path = dir.join(name);
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&path)
        .map_err(|source| StoreError::Io {
            path: path.clone(),
            source,
        })?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => Err(StoreError::WorkspaceInUse {
            path: dir.to_owned(),
        }),
        Err(TryLockError::Error(source)) => Err(StoreError::Io { path, source }),
    }
}

/// Reads a JSON file with a top-level `version`; `None` when there is no file. A newer
/// `version` is refused before the rest is read, so a newer layout is never misread.
pub fn read_json<T: DeserializeOwned>(path: &Path, version: i64) -> Result<Option<T>, StoreError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(StoreError::Io {
                path: path.to_owned(),
                source,
            });
        }
    };
    let invalid = |line: usize, column: usize, message: &str| StoreError::Invalid {
        path: path.to_owned(),
        line,
        column,
        message: message.to_owned(),
    };
    let from_json = |error: serde_json::Error| {
        let message = error.to_string();
        let message = message
            .rsplit_once(" at line ")
            .map_or(message.as_str(), |(message, _)| message);
        invalid(error.line(), error.column(), message)
    };
    let head: Map<String, Value> = serde_json::from_str(&text).map_err(from_json)?;
    match head.get("version").map(Value::as_i64) {
        None => return Err(invalid(1, 1, "`version` is missing")),
        Some(None) => return Err(invalid(1, 1, "`version` must be a whole number")),
        Some(Some(found)) if found > version => {
            return Err(StoreError::Newer {
                path: path.to_owned(),
                found,
            });
        }
        Some(Some(found)) if found < 1 => return Err(invalid(1, 1, "`version` is unknown")),
        Some(Some(_)) => {}
    }
    serde_json::from_str(&text).map(Some).map_err(from_json)
}
