//! Saved connections: `connections.toml` and the passwords in the macOS Keychain; the desktop app's
//! open tabs, in the workspace folder; its query history, in `history.sqlite`; environments and the
//! read-only flag of a connection, in `connections.toml`; the choices of the last export, in
//! `workspace.json`; the folders of connections, in `connections.toml`; the queries the app keeps,
//! in the query folder; the canvases of the Visual tab, one file per connection in the visual
//! folder.
//!
//! Every call blocks, on the disk and on the keychain; the keychain may wait until the user
//! answers a macOS dialog. Call the store from a blocking thread, not from async or UI code.

mod environment;
mod error;
mod file;
mod folder;
mod history;
mod keychain;
mod links;
mod name;
mod old_name;
mod private;
mod queries;
mod secret;
mod store;
mod visual;
mod workspace;

pub use environment::{
    Environment, EnvironmentColor, EnvironmentId, MAX_LABEL_CHARS, NotCopiedInto, Safety,
    check_environment_name, check_label,
};
pub use error::StoreError;
pub use file::{Skipped, SkippedKind};
pub use folder::{
    ConnectionFolder, FolderChoice, FolderId, FolderRemoval, MovedFolder, check_folder_name,
    check_folder_path,
};
pub use history::{
    BulkWrite, Cursor, DocumentsAsked, DocumentsRead, DocumentsWrite, Entry, EntryId, EntryKind,
    HISTORY_KEEP, HISTORY_PAGE, HISTORY_VERSION, HistoryConnection, HistoryQuery, HistoryStore,
    IndexWrite, MAX_SAVED_SQL_BYTES, NewEntry, Omitted, PointsRead, Status,
};
pub use keychain::{KEYCHAIN_NAME, KEYCHAIN_WORD, Keychain, SERVICE};
pub use links::{Link, LinkedKey};
pub use name::{MAX_NAME_CHARS, check_name};
pub use old_name::{
    Folder, NAME, OLD_NAME, OldFolder, WithOldSecrets, folder_in, move_old_folder, move_old_folders,
};
pub use queries::{
    MAX_QUERY_NAME_CHARS, QUERIES_VERSION, QueryId, QueryStore, SavedQuery, check_query_name,
};
#[cfg(feature = "testing")]
pub use secret::MemorySecrets;
pub use secret::{Prompt, SecretError, SecretStore};
pub use store::{
    AddOptions, ConnectionId, ConnectionStore, Duplicated, EnvironmentRemoval, Listing,
    MissingSecret, MySqlProduct, PasswordStorage, PasswordUpdate, Removal, SavedConnection,
    SecretKind, Update, Updated,
};
pub use visual::{BoxPlace, Canvas, CanvasLayout, Canvases, VISUAL_VERSION, View, VisualStore};
pub use workspace::{
    ChartView, CollectionOrder, CollectionPage, CollectionTab, CopyTarget, DocumentSort,
    DocumentsPage, DocumentsTab, DotSize, ExportChoices, ExportFormat, FileStamp, GraphChoices,
    GraphLabel, Layout, MapChoices, PropertiesPart, ResultsState, Tab, TabId, TabKind, TablePage,
    WORKSPACE_VERSION, Workspace, WorkspaceIndex, data_dir,
};
