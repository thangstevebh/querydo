use std::io;
use std::path::PathBuf;

use qd_core::{Database, TlsMode};

use crate::environment::EnvironmentId;
use crate::file::{FORMAT_VERSION, Skipped, TWO_JUMPS};
use crate::folder::FolderId;
use crate::history::HISTORY_VERSION;
use crate::keychain::KEYCHAIN_WORD;
use crate::queries::QueryId;
use crate::secret::SecretError;
use crate::store::ConnectionId;

/// No variant quotes a value read from `connections.toml`: a user may have typed a password
/// into it by mistake. Keys, line numbers and connection names are quoted. History errors
/// never quote a statement.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("cannot tell where to keep connections.toml: set QD_CONFIG_DIR")]
    NoConfigDir,
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{}:{line}:{column}: {message}", path.display())]
    Invalid {
        path: PathBuf,
        line: usize,
        column: usize,
        message: String,
    },
    #[error(
        "{} was written by a newer querydo (format version {found}; this one reads version {FORMAT_VERSION})",
        path.display()
    )]
    Newer { path: PathBuf, found: i64 },
    #[error("{} is being changed by another program; try again", path.display())]
    Busy { path: PathBuf },
    #[error("the connection name {0}")]
    InvalidName(&'static str),
    #[error("the environment name {0}")]
    InvalidEnvironmentName(&'static str),
    #[error("the environment label {0}")]
    InvalidLabel(&'static str),
    #[error("an environment timeout must be a whole number of seconds, at least one")]
    InvalidTimeout,
    #[error("an environment named `{0}` already exists")]
    EnvironmentNameTaken(String),
    #[error("an environment with id {0} already exists")]
    EnvironmentIdTaken(EnvironmentId),
    #[error("no environment with id {0}")]
    EnvironmentNotFound(EnvironmentId),
    #[error("the folder name {0}")]
    InvalidFolderName(&'static str),
    #[error("{} a folder named `{name}`", folder_place(parent.as_deref()))]
    FolderNameTaken {
        /// The folder it would be in; `None` at the top.
        parent: Option<String>,
        name: String,
    },
    #[error("no folder with id {0}")]
    FolderNotFound(FolderId),
    #[error("the folder `{0}` cannot move into itself or a folder inside it")]
    FolderInsideItself(String),
    #[error("no saved connection with id {0}")]
    ConnectionNotFound(ConnectionId),
    #[error("SQLite connections do not go through SSH")]
    SshOnSqlite,
    #[error("{0}")]
    SshAlias(&'static str),
    #[error("{TWO_JUMPS}")]
    TwoJumpHosts,
    #[error("SQLite connections do not use TLS")]
    TlsOnSqlite,
    #[error("a client certificate and its key go together")]
    ClientCertWithoutKey,
    #[error(
        "{} connections do not offer TLS mode `{}`; use {}",
        kind.name(),
        mode.as_str(),
        modes(*kind)
    )]
    TlsModeNotOffered { kind: Database, mode: TlsMode },
    #[error("{} connections do not show a client certificate", .0.name())]
    NoClientCertificate(Database),
    #[error("{} connections have no user name: the API key is kept where a password is", .0.name())]
    NoUserName(Database),
    /// See `ConnectionStore::without`.
    #[error("{} connections cannot be saved by this version", .0.name())]
    NotSaved(Database),
    #[error("{} connections name one server", .0.name())]
    OneServer(Database),
    #[error("a name that DNS turns into the servers (srv) goes with no port and no other server")]
    DnsNamesServers,
    #[error("a direct connection goes to one server, by its host and port")]
    DirectToOne,
    #[error("{} connections keep no links between collections", .0.name())]
    NoLinks(Database),
    #[error("{} connections name no database", .0.name())]
    NoDatabase(Database),
    #[error("a connection named `{0}` already exists")]
    NameTaken(String),
    #[error("no saved connection named `{0}`")]
    NotFound(String),
    #[error("{}: {skipped}", path.display())]
    Unreadable { path: PathBuf, skipped: Skipped },
    #[error("{KEYCHAIN_WORD}: {0}")]
    Secret(#[from] SecretError),
    #[error(
        "{}: {source}; the new password is already in the {KEYCHAIN_WORD}, but the other changes were not saved",
        path.display()
    )]
    OnlyPasswordSaved { path: PathBuf, source: io::Error },
    #[error("cannot tell where to keep the workspace: set QD_DATA_DIR")]
    NoDataDir,
    /// The workspace folder or the query folder.
    #[error("{} is in use by another running querydo", path.display())]
    WorkspaceInUse { path: PathBuf },
    #[error("the query name {0}")]
    InvalidQueryName(&'static str),
    #[error("no saved query with id {0}")]
    QueryNotFound(QueryId),
    #[error("a saved query with id {0} already exists")]
    QueryExists(QueryId),
    #[error(
        "{} was written by a newer querydo (history version {found}; this one reads version {HISTORY_VERSION})",
        path.display()
    )]
    NewerHistory { path: PathBuf, found: i64 },
    #[error("{}: {message}", path.display())]
    History { path: PathBuf, message: String },
}

fn folder_place(parent: Option<&str>) -> String {
    match parent {
        Some(parent) => format!("the folder `{parent}` already has"),
        None => "the top level already has".to_owned(),
    }
}

/// `"disable"`, `"require"` or `"verify-full"`.
fn modes(kind: Database) -> String {
    let names: Vec<String> = kind
        .reach()
        .tls_modes
        .iter()
        .map(|mode| format!("\"{}\"", mode.as_str()))
        .collect();
    match names.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
        None => "no TLS".to_owned(),
    }
}
