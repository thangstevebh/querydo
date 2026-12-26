//! What the sidebar says of a `connections.toml` with a mistake, in the whole file or in some of its
//! entries. The app leaves the file as it is.

use std::path::Path;

use gpui_kit::SharedString;
use qd_store::{Listing, SkippedKind, StoreError};
use rust_i18n::t;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Trouble {
    pub title: SharedString,
    pub reason: SharedString,
}

fn name(path: &Path) -> String {
    let file = path.file_name().unwrap_or(path.as_os_str());
    file.to_string_lossy().into_owned()
}

impl Trouble {
    pub fn of_file(error: &StoreError) -> Self {
        let reason = match error {
            StoreError::Invalid {
                path,
                line,
                column,
                message,
            } => t!(
                "connection.unreadable.broken",
                file = name(path),
                line = line,
                column = column,
                reason = message
            )
            .into(),
            StoreError::Newer { path, .. } => {
                t!("connection.unreadable.newer", file = name(path)).into()
            }
            other => other.to_string().into(),
        };
        Self {
            title: t!("connection.unreadable.title").into(),
            reason,
        }
    }

    /// `None` when every entry could be read.
    pub fn of_entries(path: &Path, listing: &Listing) -> Option<Self> {
        let mut skipped: Vec<_> = listing
            .skipped
            .iter()
            .chain(&listing.skipped_environments)
            .chain(&listing.skipped_folders)
            .collect();
        skipped.sort_by_key(|entry| entry.line);
        let first = skipped.first()?;
        let connections = skipped
            .iter()
            .all(|entry| entry.kind == SkippedKind::Connection);
        let title = match (skipped.len(), connections) {
            (1, true) => t!("connection.unreadable.skipped_one"),
            (count, true) => t!("connection.unreadable.skipped_some", count = count),
            (1, false) => t!("connection.unreadable.entry_one"),
            (count, false) => t!("connection.unreadable.entries_some", count = count),
        };
        Some(Self {
            title: title.into(),
            reason: t!(
                "connection.unreadable.where",
                file = name(path),
                entry = first.to_string()
            )
            .into(),
        })
    }
}
