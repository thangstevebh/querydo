//! Connection settings and opening the file.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use qd_core::{ConnectErrorKind, ConnectionConfig, Error, Result};
use rusqlite::{Connection, ErrorCode, OpenFlags};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    ReadWrite,
    Create,
    ReadOnly,
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub path: PathBuf,
    pub mode: Mode,
    pub foreign_keys: bool,
}

impl Settings {
    /// `mode` and `foreign_keys` are the only options. `read_only` opens the file read-only
    /// whatever `mode` says, so it never creates one.
    pub fn from_config(config: &ConnectionConfig) -> Result<Self> {
        let path = config.path.clone().ok_or_else(|| {
            Error::InvalidConfig("SQLite needs a file path, e.g. sqlite:///path/to/app.db".into())
        })?;
        let mut settings = Self {
            path,
            mode: Mode::ReadWrite,
            foreign_keys: false,
        };
        for (key, value) in &config.options {
            match key.as_str() {
                "mode" => {
                    settings.mode = match value.as_str() {
                        "rw" => Mode::ReadWrite,
                        "rwc" => Mode::Create,
                        "ro" => Mode::ReadOnly,
                        _ => return Err(invalid("SQLite option `mode` takes ro, rw or rwc")),
                    }
                }
                "foreign_keys" => {
                    settings.foreign_keys = match value.as_str() {
                        "on" => true,
                        "off" => false,
                        _ => return Err(invalid("SQLite option `foreign_keys` takes on or off")),
                    }
                }
                _ => return Err(invalid(&format!("unknown SQLite option `{key}`"))),
            }
        }
        if config.read_only {
            settings.mode = Mode::ReadOnly;
        }
        Ok(settings)
    }

    fn in_memory(&self) -> bool {
        self.path == Path::new(":memory:")
    }
}

fn invalid(message: &str) -> Error {
    Error::InvalidConfig(message.to_owned())
}

/// Opens the file without creating it unless `mode=rwc`, sets `foreign_keys`, and reads the
/// version, which also tells a database from any other file.
pub fn open(settings: &Settings) -> Result<(Connection, String)> {
    let flags = OpenFlags::SQLITE_OPEN_NO_MUTEX
        | match settings.mode {
            Mode::ReadWrite => OpenFlags::SQLITE_OPEN_READ_WRITE,
            Mode::Create => OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
            Mode::ReadOnly => OpenFlags::SQLITE_OPEN_READ_ONLY,
        };
    let connection = Connection::open_with_flags(as_written(&settings.path), flags)
        .map_err(|error| open_error(settings, error))?;
    let version = connection
        .query_row("select sqlite_version()", [], |row| row.get::<_, String>(0))
        .map_err(|error| open_error(settings, error))?;
    let pragma = if settings.foreign_keys {
        "PRAGMA foreign_keys = ON"
    } else {
        "PRAGMA foreign_keys = OFF"
    };
    connection
        .execute_batch(pragma)
        .map_err(|error| open_error(settings, error))?;
    Ok((connection, version))
}

/// The bundled SQLite is built with `SQLITE_USE_URI`, so it reads any name that starts with
/// `file:` as a URI even without the URI flag; `./` keeps such a path a plain file name.
fn as_written(path: &Path) -> Cow<'_, Path> {
    if path.as_os_str().as_encoded_bytes().starts_with(b"file:") {
        Cow::Owned(Path::new(".").join(path))
    } else {
        Cow::Borrowed(path)
    }
}

fn open_error(settings: &Settings, error: rusqlite::Error) -> Error {
    let code = error.sqlite_error_code();
    let path = settings.path.display();
    let message = if code == Some(ErrorCode::CannotOpen) && missing(settings) {
        format!("no SQLite database at {path}; add ?mode=rwc to create one")
    } else if code == Some(ErrorCode::NotADatabase) {
        format!("file is not a database: {path}")
    } else {
        crate::error::text(&error)
    };
    Error::Connect {
        kind: ConnectErrorKind::Other,
        message,
    }
}

/// The file is missing but its folder is there, so `mode=rwc` would create it.
fn missing(settings: &Settings) -> bool {
    if settings.mode == Mode::Create || settings.in_memory() || settings.path.exists() {
        return false;
    }
    match settings.path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.is_dir(),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(url: &str) -> Result<Settings> {
        let (config, _) = ConnectionConfig::from_url(url).unwrap();
        Settings::from_config(&config)
    }

    #[test]
    fn a_file_prefix_is_part_of_the_name() {
        for (path, opened) in [
            ("file:app.db", "./file:app.db"),
            ("file:app.db?mode=memory", "./file:app.db?mode=memory"),
            ("/tmp/file:app.db", "/tmp/file:app.db"),
            ("data/app.db", "data/app.db"),
            (":memory:", ":memory:"),
        ] {
            assert_eq!(as_written(Path::new(path)), Path::new(opened), "{path}");
        }
    }

    #[test]
    fn options() {
        let s = settings("sqlite:///tmp/a.db").unwrap();
        assert_eq!((s.mode, s.foreign_keys), (Mode::ReadWrite, false));
        let s = settings("sqlite:///tmp/a.db?mode=rwc&foreign_keys=on").unwrap();
        assert_eq!((s.mode, s.foreign_keys), (Mode::Create, true));
        assert_eq!(
            settings("sqlite:a.db?mode=ro").unwrap().mode,
            Mode::ReadOnly
        );

        let message = |url| match settings(url) {
            Err(Error::InvalidConfig(message)) => message,
            other => panic!("{url}: {other:?}"),
        };
        assert_eq!(
            message("sqlite:a.db?mode=memory"),
            "SQLite option `mode` takes ro, rw or rwc"
        );
        assert_eq!(
            message("sqlite:a.db?foreign_keys=1"),
            "SQLite option `foreign_keys` takes on or off"
        );
        assert_eq!(
            message("sqlite:a.db?journal_mode=wal"),
            "unknown SQLite option `journal_mode`"
        );
    }
}
