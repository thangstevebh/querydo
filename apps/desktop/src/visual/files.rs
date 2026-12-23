//! The canvases the app keeps: one file per connection, read when a table tab first shows Visual,
//! written off the main thread. A file that cannot be read is left as it is, and nothing is kept on
//! that connection until it can.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::{App, Global, SharedString, Task};
use qd_store::{Canvas, Canvases, ConnectionId, StoreError, VisualStore};
use rust_i18n::t;

use crate::workspace::{self, Newest, Workspaces};

/// Why the canvases of a connection are not kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// Another querydo holds the folder.
    InUse,
    Broken {
        file: String,
        line: usize,
        column: usize,
    },
    Newer {
        file: String,
    },
    Other(String),
}

impl Trouble {
    fn of(error: &StoreError) -> Self {
        let name = |path: &std::path::Path| {
            let file = path.file_name().unwrap_or(path.as_os_str());
            format!("visual/{}", file.to_string_lossy())
        };
        match error {
            StoreError::WorkspaceInUse { .. } => Self::InUse,
            StoreError::Invalid {
                path, line, column, ..
            } => Self::Broken {
                file: name(path),
                line: *line,
                column: *column,
            },
            StoreError::Newer { path, .. } => Self::Newer { file: name(path) },
            other => Self::Other(other.to_string()),
        }
    }

    /// The line over the canvas; `name` is the connection's.
    pub fn text(&self, name: &str) -> SharedString {
        match self {
            Self::InUse => t!("visual.trouble.in_use"),
            Self::Broken { file, line, column } => t!(
                "visual.trouble.broken",
                name = name,
                file = file,
                line = line,
                column = column
            ),
            Self::Newer { file } => t!("visual.trouble.newer", name = name, file = file),
            Self::Other(reason) => t!("visual.trouble.other", name = name, reason = reason),
        }
        .into()
    }
}

#[derive(Default)]
struct File {
    canvases: Canvases,
    trouble: Option<Trouble>,
    newest: Newest,
    write: Option<Task<()>>,
    /// Changed since the last write was asked for.
    unwritten: bool,
}

#[derive(Default)]
pub struct CanvasFiles {
    files: HashMap<ConnectionId, File>,
    /// Connections deleted while the app runs: a canvas still open writes nothing back.
    deleted: HashSet<ConnectionId>,
}

impl Global for CanvasFiles {}

fn store(cx: &App) -> Result<Arc<VisualStore>, Option<Trouble>> {
    let Some(workspaces) = cx.try_global::<Workspaces>() else {
        return Err(None);
    };
    match &workspaces.visual {
        Some(store) => Ok(store.clone()),
        None => Err(workspaces.visual_trouble.clone()),
    }
}

/// The trouble of a folder that did not open.
pub fn trouble_of(error: &StoreError) -> Trouble {
    Trouble::of(error)
}

impl CanvasFiles {
    /// Reads the file of `connection` when it has not been, or could not be. The canvases drawn
    /// meanwhile, of tables the file has none for, join those read.
    pub fn read(connection: ConnectionId, cx: &mut App) -> Task<()> {
        let files = cx.default_global::<Self>();
        if files
            .files
            .get(&connection)
            .is_some_and(|file| file.trouble.is_none())
        {
            return Task::ready(());
        }
        let store = match store(cx) {
            Ok(store) => store,
            Err(trouble) => {
                let file = File {
                    trouble,
                    ..File::default()
                };
                let files = cx.default_global::<Self>();
                files.files.entry(connection).or_insert(file);
                return Task::ready(());
            }
        };
        let reading = cx
            .background_executor()
            .spawn(async move { store.load(connection) });
        cx.spawn(async move |cx| {
            let read = reading.await;
            cx.update(|cx| Self::was_read(connection, read, cx));
        })
    }

    fn was_read(connection: ConnectionId, read: Result<Canvases, StoreError>, cx: &mut App) {
        let files = cx.default_global::<Self>();
        if files.deleted.contains(&connection) {
            return;
        }
        let file = files.files.entry(connection).or_default();
        match read {
            Ok(canvases) => {
                let drawn = std::mem::replace(&mut file.canvases, canvases);
                file.trouble = None;
                for canvas in drawn.canvases {
                    let (namespace, table) = (&canvas.namespace, &canvas.table);
                    if file.canvases.get(namespace, table).is_none()
                        && !file.canvases.is_unread(namespace, table)
                    {
                        file.canvases.set(canvas);
                        file.unwritten = true;
                    }
                }
                Self::write(connection, cx);
            }
            Err(error) => {
                tracing::warn!("the canvases of {connection} cannot be read: {error}");
                file.trouble = Some(Trouble::of(&error));
            }
        }
    }

    pub fn canvas(
        connection: ConnectionId,
        namespace: &str,
        table: &str,
        cx: &App,
    ) -> Option<Canvas> {
        let files = cx.try_global::<Self>()?;
        let file = files.files.get(&connection)?;
        file.canvases.get(namespace, table).cloned()
    }

    /// Why a change of this canvas is not kept; `None` too when the window keeps nothing at all.
    pub fn trouble(
        connection: ConnectionId,
        namespace: &str,
        table: &str,
        cx: &App,
    ) -> Option<Trouble> {
        let files = cx.try_global::<Self>()?;
        let file = files.files.get(&connection)?;
        if file.canvases.is_unread(namespace, table) {
            return Some(Trouble::Newer {
                file: format!("visual/{connection}.json"),
            });
        }
        file.trouble.clone()
    }

    /// The canvas as it is now, written after the write before it. While the file cannot be
    /// read the canvas is kept for as long as the app runs, and the file is tried again.
    pub fn put(connection: ConnectionId, canvas: Canvas, cx: &mut App) {
        let files = cx.default_global::<Self>();
        if files.deleted.contains(&connection) {
            return;
        }
        let file = files.files.entry(connection).or_default();
        if file.canvases.is_unread(&canvas.namespace, &canvas.table) {
            return;
        }
        if file.canvases.get(&canvas.namespace, &canvas.table) == Some(&canvas) {
            return;
        }
        file.canvases.set(canvas);
        if file.trouble.is_some() {
            Self::read(connection, cx).detach();
            return;
        }
        file.unwritten = true;
        Self::write(connection, cx);
    }

    fn write(connection: ConnectionId, cx: &mut App) {
        let Ok(store) = store(cx) else {
            return;
        };
        let files = cx.default_global::<Self>();
        let Some(file) = files.files.get_mut(&connection) else {
            return;
        };
        if !std::mem::take(&mut file.unwritten) {
            return;
        }
        let (canvases, stamp) = (file.canvases.clone(), file.newest.stamp());
        let previous = file.write.take();
        let writing = cx.background_executor().spawn(async move {
            if let Some(previous) = previous {
                previous.await;
            }
            stamp.write(|| store.save(connection, &canvases))
        });
        let write = cx.spawn(async move |cx| {
            if let Err(error) = writing.await {
                tracing::error!("cannot write the canvases of {connection}: {error}");
                cx.update(|cx| {
                    let files = cx.default_global::<Self>();
                    if let Some(file) = files.files.get_mut(&connection) {
                        file.trouble = Some(Trouble::of(&error));
                    }
                });
            }
        });
        if let Some(file) = cx.default_global::<Self>().files.get_mut(&connection) {
            file.write = Some(write);
        }
    }

    /// The app is going away: a write still queued is made now.
    pub fn flush(cx: &mut App) {
        let Ok(store) = store(cx) else {
            return;
        };
        if !cx.has_global::<Self>() {
            return;
        }
        for (connection, file) in &mut cx.global_mut::<Self>().files {
            if file.write.is_none() || file.trouble.is_some() {
                continue;
            }
            let written = file
                .newest
                .stamp()
                .write(|| store.save(*connection, &file.canvases));
            if let Err(error) = written {
                tracing::error!("cannot write the canvases of {connection}: {error}");
            }
        }
    }

    /// The connection was deleted: its file goes after the writes under way.
    pub fn forget(connection: ConnectionId, cx: &mut App) {
        let files = cx.default_global::<Self>();
        files.deleted.insert(connection);
        let previous = files.files.remove(&connection).and_then(|file| file.write);
        let Ok(store) = store(cx) else {
            return;
        };
        workspace::write(
            previous,
            "the deletion of the canvases of a connection",
            move || store.forget(connection).map(drop),
            cx,
        )
        .detach();
    }
}
