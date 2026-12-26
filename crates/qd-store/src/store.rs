use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use qd_core::{
    CollectionName, ConnectionConfig, Database, DbKind, Login, ServerInfo, SshRoute,
    check_ssh_alias,
};
use secrecy::SecretString;
use uuid::Uuid;

use crate::StoreError;
use crate::environment::{Environment, EnvironmentId, NotCopiedInto, Safety, check_environment};
use crate::file::{
    self, Entry, EnvironmentEntry, FileError, FolderEntry, Parsed, Skipped, check_servers, has_tls,
    offered,
};
use crate::folder::{self, ConnectionFolder, FolderChoice, FolderId, FolderRemoval};
use crate::keychain::Keychain;
use crate::links::{Link, LinkedKey};
use crate::name::{check_name, copy_name, same_name};
use crate::old_name::{OLD_NAME, WithOldSecrets, folder_in};
use crate::private::{create_dir, write_file};
use crate::secret::{Prompt, SecretError, SecretStore};

const FILE_NAME: &str = "connections.toml";
/// Host keys the user trusted in querydo, beside `connections.toml`.
const KNOWN_HOSTS_NAME: &str = "known_hosts";
const LOCK_NAME: &str = "connections.toml.lock";
const LOCK_WAIT: Duration = Duration::from_secs(5);
/// Read by [`ConnectionStore::default_dir`]: tests, and two sets of connections kept apart.
pub(crate) const CONFIG_DIR_VARIABLE: &str = "QD_CONFIG_DIR";

/// Fixed for the life of a connection: renaming keeps it, so the keychain item does not move.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct ConnectionId(Uuid);

impl ConnectionId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    /// The keychain account of this connection's password.
    pub fn password_account(&self) -> String {
        format!("{self}:password")
    }

    /// The keychain account of the SSH password, or of the passphrase of the SSH key.
    pub fn ssh_account(&self) -> String {
        format!("{self}:ssh")
    }

    /// The keychain account of the jump host's password, or of the passphrase of its key.
    pub fn ssh_jump_account(&self) -> String {
        format!("{self}:ssh-jump")
    }

    fn account(&self, secret: SecretKind) -> String {
        match secret {
            SecretKind::Password => self.password_account(),
            SecretKind::Ssh => self.ssh_account(),
            SecretKind::SshJump => self.ssh_jump_account(),
        }
    }
}

impl Default for ConnectionId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for ConnectionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.hyphenated().fmt(f)
    }
}

impl FromStr for ConnectionId {
    type Err = uuid::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(text).map(Self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordStorage {
    None,
    Keychain,
}

/// MySQL and MariaDB share [`DbKind::MySql`] and one driver, and only the server can tell them
/// apart; a saved connection keeps which one it was for, so the app can name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MySqlProduct {
    MySql,
    MariaDb,
}

impl MySqlProduct {
    /// As the server named itself when connecting; `None` for PostgreSQL and SQLite.
    pub fn from_server(server: &ServerInfo) -> Option<Self> {
        Self::from_name(&server.product)
    }

    /// Of the scheme of a URL that says which server it is: `mysql://` serves for MariaDB too.
    pub fn from_scheme(scheme: &str) -> Option<Self> {
        scheme
            .eq_ignore_ascii_case("mariadb")
            .then_some(Self::MariaDb)
    }

    /// Of a [`name`](Self::name), as `DbKind::products` lists them too.
    pub fn from_name(name: &str) -> Option<Self> {
        [Self::MySql, Self::MariaDb]
            .into_iter()
            .find(|product| product.name() == name)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::MySql => "MySQL",
            Self::MariaDb => "MariaDB",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedConnection {
    pub id: ConnectionId,
    pub name: String,
    pub config: ConnectionConfig,
    /// `None` when not known, and always for PostgreSQL and SQLite.
    pub product: Option<MySqlProduct>,
    pub password: PasswordStorage,
    /// The SSH password or passphrase; always `None` without `config.ssh`.
    pub ssh_secret: PasswordStorage,
    /// The same for the jump host; always `None` without one.
    pub ssh_jump_secret: PasswordStorage,
    /// May name an environment the file no longer has: [`Listing::environment_of`] then
    /// gives `None`.
    pub environment: Option<EnvironmentId>,
    /// Sessions refuse writes. Read back into `config.read_only` too, so a session opened with
    /// `config` is read-only; the store never writes from `config.read_only`.
    pub read_only: bool,
    /// `None` at the top, also when the file names a folder it does not have.
    pub folder: Option<FolderId>,
    /// Always empty but for MongoDB; [`ConnectionStore::set_link`] changes them.
    pub links: Vec<Link>,
}

#[derive(Debug, Clone, Default)]
pub struct Listing {
    /// In file order.
    pub connections: Vec<SavedConnection>,
    /// Connections that cannot be read.
    pub skipped: Vec<Skipped>,
    /// In file order; the built-in ones when the file has no `environments`.
    pub environments: Vec<Environment>,
    pub skipped_environments: Vec<Skipped>,
    /// In file order.
    pub folders: Vec<ConnectionFolder>,
    pub skipped_folders: Vec<Skipped>,
}

impl Listing {
    pub fn environment(&self, id: EnvironmentId) -> Option<&Environment> {
        self.environments
            .iter()
            .find(|environment| environment.id == id)
    }

    /// `None` without an environment, and when the one it names is gone or unreadable.
    pub fn environment_of(&self, saved: &SavedConnection) -> Option<&Environment> {
        saved.environment.and_then(|id| self.environment(id))
    }

    /// What a session of `saved` runs with.
    pub fn safety_of(&self, saved: &SavedConnection) -> Safety {
        Safety::of(self.environment_of(saved))
    }

    /// Why tables are never copied into `saved`; `None` when they may be.
    pub fn copy_refusal(&self, saved: &SavedConnection) -> Option<NotCopiedInto> {
        NotCopiedInto::of(self.environment_of(saved), saved.read_only)
    }

    pub fn folder(&self, id: FolderId) -> Option<&ConnectionFolder> {
        self.folders.iter().find(|folder| folder.id == id)
    }

    /// `id` and the folders around it, from the top down; empty when there is no such folder.
    pub fn folder_path(&self, id: FolderId) -> Vec<&ConnectionFolder> {
        folder::path(&self.folders, id)
    }

    /// What [`ConnectionStore::remove_folder`] would do, to say before asking; `None` when there
    /// is no such folder.
    pub fn folder_removal(&self, id: FolderId) -> Option<FolderRemoval> {
        let connections = self
            .connections
            .iter()
            .map(|saved| (saved.id, saved.folder));
        folder::removal(&self.folders, connections, id)
    }
}

/// The parts of a new connection [`ConnectionStore::add`] takes besides its name, config and
/// password.
#[derive(Debug, Clone, Copy, Default)]
pub struct AddOptions<'a> {
    /// Dropped unless the connection is MySQL.
    pub product: Option<MySqlProduct>,
    /// Must be an environment in the file.
    pub environment: Option<EnvironmentId>,
    pub read_only: bool,
    /// The SSH password or passphrase to keep in the keychain; dropped without `config.ssh`.
    pub ssh_secret: Option<&'a SecretString>,
    /// The same for the jump host; dropped without one.
    pub ssh_jump_secret: Option<&'a SecretString>,
    pub folder: FolderChoice<'a>,
}

/// What [`ConnectionStore::update`] changes; `None` and [`PasswordUpdate::Keep`] leave a part
/// as it is.
#[derive(Debug, Clone, Copy, Default)]
pub struct Update<'a> {
    pub name: Option<&'a str>,
    /// Its `read_only` is not read: `read_only` below changes the flag.
    pub config: Option<&'a ConnectionConfig>,
    /// `Some(None)` forgets the product. Dropped when the connection is not MySQL afterwards.
    pub product: Option<Option<MySqlProduct>>,
    pub password: PasswordUpdate<'a>,
    /// `Some(None)` takes the connection off its environment; `Some(Some(id))` must name an
    /// environment in the file.
    pub environment: Option<Option<EnvironmentId>>,
    pub read_only: Option<bool>,
    /// Taken off whatever it says when the connection has no `ssh` afterwards.
    pub ssh_secret: PasswordUpdate<'a>,
    /// Taken off whatever it says when the connection has no jump host afterwards.
    pub ssh_jump_secret: PasswordUpdate<'a>,
    pub folder: Option<FolderChoice<'a>>,
}

#[derive(Debug, Clone, Copy, Default)]
pub enum PasswordUpdate<'a> {
    #[default]
    Keep,
    Set(&'a SecretString),
    Remove,
}

#[derive(Debug)]
pub struct Updated {
    pub saved: SavedConnection,
    /// The password or an SSH secret was taken off the connection, but its keychain item
    /// could not be deleted.
    pub secret_left: Option<SecretError>,
}

#[derive(Debug)]
pub struct Removal {
    pub removed: SavedConnection,
    /// The connection left the file, but its password or an SSH secret could not be deleted
    /// from the keychain.
    pub secret_left: Option<SecretError>,
}

#[derive(Debug)]
pub struct Duplicated {
    pub saved: SavedConnection,
    /// Secrets of the original the copy does not have; the copy is saved without them.
    pub missing: Vec<MissingSecret>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingSecret {
    pub secret: SecretKind,
    /// Why the keychain did not give it, such as a dialog answered with Deny; `None` when the
    /// item is gone.
    pub error: Option<SecretError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretKind {
    Password,
    /// The SSH password or passphrase.
    Ssh,
    /// The jump host's password or passphrase.
    SshJump,
}

impl SecretKind {
    const ALL: [Self; 3] = [Self::Password, Self::Ssh, Self::SshJump];
}

impl SavedConnection {
    fn storage(&self, secret: SecretKind) -> PasswordStorage {
        match secret {
            SecretKind::Password => self.password,
            SecretKind::Ssh => self.ssh_secret,
            SecretKind::SshJump => self.ssh_jump_secret,
        }
    }

    fn keep(&mut self, secret: SecretKind, storage: PasswordStorage) {
        match secret {
            SecretKind::Password => self.password = storage,
            SecretKind::Ssh => self.ssh_secret = storage,
            SecretKind::SshJump => self.ssh_jump_secret = storage,
        }
    }
}

#[derive(Debug)]
pub struct EnvironmentRemoval {
    pub removed: Environment,
    /// The connections that were on it, in file order; they have no environment now.
    pub detached: Vec<ConnectionId>,
}

/// `connections.toml` in one directory, with the passwords in a [`SecretStore`].
pub struct ConnectionStore {
    dir: PathBuf,
    secrets: Arc<dyn SecretStore>,
    left_out: Option<Database>,
}

impl ConnectionStore {
    /// `QD_CONFIG_DIR`, else `<config_dir>/querydo` (`~/Library/Application Support/querydo` on
    /// macOS), or the old `querydesk` folder until it moves.
    pub fn default_dir() -> Result<PathBuf, StoreError> {
        if let Some(dir) = std::env::var_os(CONFIG_DIR_VARIABLE).filter(|dir| !dir.is_empty()) {
            return Ok(PathBuf::from(dir));
        }
        directories::BaseDirs::new()
            .map(|dirs| folder_in(dirs.config_dir()))
            .ok_or(StoreError::NoConfigDir)
    }

    /// The default directory, with passwords in the system's keychain; a password still under the
    /// old service moves to the new one when it is read.
    pub fn open_default() -> Result<Self, StoreError> {
        let secrets = WithOldSecrets::new(
            Arc::new(Keychain::new()),
            Arc::new(Keychain::with_service(OLD_NAME)),
        );
        Ok(Self::new(Self::default_dir()?, Arc::new(secrets)))
    }

    /// Touches nothing until the first call.
    pub fn new(dir: impl Into<PathBuf>, secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            dir: dir.into(),
            secrets,
            left_out: None,
        }
    }

    /// For a shell that has nothing to show of `kind`: its connections are listed among the
    /// skipped ones and stay in the file as they are, and none is saved.
    #[must_use]
    pub fn without(mut self, kind: Database) -> Self {
        self.left_out = Some(kind);
        self
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(FILE_NAME)
    }

    /// querydo's own known_hosts file, for `qd_tunnel::KnownHosts::new`.
    pub fn known_hosts_path(&self) -> PathBuf {
        self.dir.join(KNOWN_HOSTS_NAME)
    }

    /// Never reads the keychain.
    pub fn list(&self) -> Result<Listing, StoreError> {
        let parsed = self.read()?;
        let mut listing = Listing::default();
        for entry in parsed.entries {
            match entry {
                Entry::Saved(saved) => listing.connections.push(*saved),
                Entry::Skipped(skipped) => listing.skipped.push(skipped),
            }
        }
        for entry in parsed.environments {
            match entry {
                EnvironmentEntry::Saved(environment) => listing.environments.push(environment),
                EnvironmentEntry::Skipped(skipped) => listing.skipped_environments.push(skipped),
            }
        }
        for entry in parsed.folders {
            match entry {
                FolderEntry::Saved(folder) => listing.folders.push(folder),
                FolderEntry::Skipped(skipped) => listing.skipped_folders.push(skipped),
            }
        }
        Ok(listing)
    }

    /// Never reads the keychain.
    pub fn environments(&self) -> Result<Vec<Environment>, StoreError> {
        Ok(self.list()?.environments)
    }

    /// Never reads the keychain.
    pub fn find(&self, name: &str) -> Result<SavedConnection, StoreError> {
        let listing = self.list()?;
        if let Some(saved) = listing
            .connections
            .into_iter()
            .find(|saved| same_name(&saved.name, name))
        {
            return Ok(saved);
        }
        match listing
            .skipped
            .into_iter()
            .find(|skipped| skipped.name.as_deref().is_some_and(|n| same_name(n, name)))
        {
            Some(skipped) => Err(StoreError::Unreadable {
                path: self.path(),
                skipped,
            }),
            None => Err(StoreError::NotFound(name.to_owned())),
        }
    }

    /// Saves the password and the SSH secrets in the keychain first and the file second, so the
    /// file never names a secret the keychain does not have. A relative SQLite path becomes
    /// absolute.
    pub fn add(
        &self,
        name: &str,
        config: &ConnectionConfig,
        options: AddOptions<'_>,
        password: Option<&SecretString>,
        prompt: Prompt,
    ) -> Result<SavedConnection, StoreError> {
        check_name(name)?;
        let mut config = self.checked(config)?;
        config.read_only = options.read_only;
        let _lock = self.lock()?;
        let mut parsed = self.read()?;
        if parsed.name_taken(name) {
            return Err(StoreError::NameTaken(name.to_owned()));
        }
        if let Some(id) = options.environment
            && parsed.environment(id).is_none()
        {
            return Err(StoreError::EnvironmentNotFound(id));
        }
        let folder = parsed.choose_folder(options.folder)?;
        let product = options.product.filter(|_| config.kind == DbKind::MySql);
        let ssh_secret = options.ssh_secret.filter(|_| config.ssh.is_some());
        let ssh_jump_secret = options.ssh_jump_secret.filter(|_| has_jump(&config));
        let saved = SavedConnection {
            id: ConnectionId::new(),
            name: name.to_owned(),
            config,
            product,
            password: kept(password),
            ssh_secret: kept(ssh_secret),
            ssh_jump_secret: kept(ssh_jump_secret),
            environment: options.environment,
            read_only: options.read_only,
            folder,
            links: Vec::new(),
        };
        parsed.add(&saved);
        let secrets = [password, ssh_secret, ssh_jump_secret];
        self.write_new(&parsed, &saved.id, secrets, prompt)?;
        Ok(saved)
    }

    /// Changes the connection named `name` and keeps its `id`, so the keychain item, tabs and
    /// history that name the connection by `id` stay with it. A new password goes to the
    /// keychain before the file, as in [`ConnectionStore::add`]; a password taken off leaves
    /// the file first, as in [`ConnectionStore::remove`]. SQLite keeps no password: a
    /// connection that is SQLite after the change loses its password, whatever `password`
    /// says.
    pub fn update(
        &self,
        name: &str,
        update: Update<'_>,
        prompt: Prompt,
    ) -> Result<Updated, StoreError> {
        if let Some(new_name) = update.name {
            check_name(new_name)?;
        }
        let config = update
            .config
            .map(|config| self.checked(config))
            .transpose()?;
        let lock = self.lock()?;
        let mut parsed = self.read()?;
        let Some(index) = parsed.position(name) else {
            drop(lock);
            return Err(self
                .find(name)
                .err()
                .unwrap_or_else(|| StoreError::NotFound(name.to_owned())));
        };
        let Entry::Saved(old) = &parsed.entries[index] else {
            unreachable!("position found a saved connection");
        };
        let old = SavedConnection::clone(old);
        if let Some(new_name) = update.name
            && parsed.name_taken_by_another(new_name, index)
        {
            return Err(StoreError::NameTaken(new_name.to_owned()));
        }
        if let Some(Some(id)) = update.environment
            && parsed.environment(id).is_none()
        {
            return Err(StoreError::EnvironmentNotFound(id));
        }
        let folder = match update.folder {
            Some(choice) => Some(parsed.choose_folder(choice)?),
            None => None,
        };

        let mut saved = old.clone();
        if let Some(new_name) = update.name {
            saved.name = new_name.to_owned();
        }
        if let Some(config) = config {
            saved.config = config;
        }
        if let Some(product) = update.product {
            saved.product = product;
        }
        if saved.config.kind != DbKind::MySql {
            saved.product = None;
        }
        if saved.config.kind != Database::MongoDb {
            saved.links.clear();
        }
        if let Some(environment) = update.environment {
            saved.environment = environment;
        }
        if let Some(read_only) = update.read_only {
            saved.read_only = read_only;
        }
        if let Some(folder) = folder {
            saved.folder = folder;
        }
        saved.config.read_only = saved.read_only;
        let password = if saved.config.kind == DbKind::Sqlite {
            PasswordUpdate::Remove
        } else {
            update.password
        };
        let ssh_secret = if saved.config.ssh.is_none() {
            PasswordUpdate::Remove
        } else {
            update.ssh_secret
        };
        let ssh_jump_secret = if has_jump(&saved.config) {
            update.ssh_jump_secret
        } else {
            PasswordUpdate::Remove
        };
        let updates = [
            (SecretKind::Password, password),
            (SecretKind::Ssh, ssh_secret),
            (SecretKind::SshJump, ssh_jump_secret),
        ];
        // The secrets this update added, to take back when a later part fails.
        let take_back = |updates: &[(SecretKind, PasswordUpdate<'_>)]| {
            let mut overwrote = false;
            for (secret, update) in updates {
                if let PasswordUpdate::Set(_) = update {
                    if old.storage(*secret) == PasswordStorage::None {
                        let _ = self.secrets.delete(&old.id.account(*secret), prompt);
                    } else {
                        overwrote = true;
                    }
                }
            }
            overwrote
        };
        for (index, (secret, update)) in updates.iter().enumerate() {
            match update {
                PasswordUpdate::Keep => {}
                PasswordUpdate::Set(value) => {
                    let account = old.id.account(*secret);
                    if let Err(error) = self.secrets.set(&account, value, prompt) {
                        take_back(&updates[..index]);
                        return Err(error.into());
                    }
                    saved.keep(*secret, PasswordStorage::Keychain);
                }
                PasswordUpdate::Remove => saved.keep(*secret, PasswordStorage::None),
            }
        }
        parsed.replace(index, &saved);
        if let Some(folder) = folder {
            parsed.set_folder(index, folder);
        }
        if let Err(error) = self.write(&parsed.doc.to_string()) {
            if take_back(&updates)
                && let StoreError::Io { path, source } = error
            {
                // The old secret cannot be put back without reading it, which may bring up a
                // keychain dialog.
                return Err(StoreError::OnlyPasswordSaved { path, source });
            }
            return Err(error);
        }
        drop(lock);
        let mut secret_left = None;
        for (secret, update) in updates {
            if let (PasswordUpdate::Remove, PasswordStorage::Keychain) =
                (update, old.storage(secret))
                && let Err(error) = self.secrets.delete(&old.id.account(secret), prompt)
            {
                secret_left.get_or_insert(error);
            }
        }
        Ok(Updated { saved, secret_left })
    }

    /// Takes the connection out of the file, then deletes its password; a password that
    /// stays behind is reported in [`Removal::secret_left`].
    pub fn remove(&self, name: &str, prompt: Prompt) -> Result<Removal, StoreError> {
        let removed = {
            let lock = self.lock()?;
            let mut parsed = self.read()?;
            let Some(removed) = parsed.remove(name) else {
                drop(lock);
                return Err(self
                    .find(name)
                    .err()
                    .unwrap_or_else(|| StoreError::NotFound(name.to_owned())));
            };
            self.write(&parsed.doc.to_string())?;
            removed
        };
        let mut secret_left = None;
        for secret in SecretKind::ALL {
            if removed.storage(secret) == PasswordStorage::Keychain
                && let Err(error) = self.secrets.delete(&removed.id.account(secret), prompt)
            {
                secret_left.get_or_insert(error);
            }
        }
        Ok(Removal {
            removed,
            secret_left,
        })
    }

    /// Copies the connection named `name` right after it in the file, with its environment,
    /// read-only flag, SSH, TLS and folder, and its secrets to keychain items of its own. Without
    /// `new_name` the copy is `<name> copy`, or the first free `<name> copy 2`. A secret that
    /// cannot be read is in [`Duplicated::missing`]; one that cannot be written saves nothing, as
    /// in [`ConnectionStore::add`].
    pub fn duplicate(
        &self,
        name: &str,
        new_name: Option<&str>,
        prompt: Prompt,
    ) -> Result<Duplicated, StoreError> {
        if let Some(new_name) = new_name {
            check_name(new_name)?;
        }
        let original = self.find(name)?;
        // Read before the lock: macOS may ask, and the file must not wait for the answer.
        let mut missing = Vec::new();
        let [password, ssh_secret, ssh_jump_secret] = SecretKind::ALL.map(|secret| {
            let (found, error) = match self.secret(&original, secret, prompt) {
                Ok(found) => (found, None),
                Err(error) => (None, Some(error)),
            };
            if original.storage(secret) == PasswordStorage::Keychain && found.is_none() {
                missing.push(MissingSecret { secret, error });
            }
            found
        });

        let _lock = self.lock()?;
        let mut parsed = self.read()?;
        let index = parsed
            .position_of(original.id)
            .ok_or_else(|| StoreError::NotFound(name.to_owned()))?;
        let Entry::Saved(original) = &parsed.entries[index] else {
            unreachable!("position_of found a saved connection");
        };
        let new_name = match new_name {
            Some(new_name) if parsed.name_taken(new_name) => {
                return Err(StoreError::NameTaken(new_name.to_owned()));
            }
            Some(new_name) => new_name.to_owned(),
            None => copy_name(&original.name, |name| parsed.name_taken(name)),
        };
        let ssh_secret = ssh_secret.filter(|_| original.config.ssh.is_some());
        let ssh_jump_secret = ssh_jump_secret.filter(|_| has_jump(&original.config));
        let secrets = [&password, &ssh_secret, &ssh_jump_secret].map(Option::as_ref);
        let saved = SavedConnection {
            id: ConnectionId::new(),
            name: new_name,
            password: kept(secrets[0]),
            ssh_secret: kept(secrets[1]),
            ssh_jump_secret: kept(secrets[2]),
            ..SavedConnection::clone(original)
        };
        parsed.add_copy(index, &saved);

        self.write_new(&parsed, &saved.id, secrets, prompt)?;
        Ok(Duplicated { saved, missing })
    }

    /// The secrets of a new connection first, in the order of [`SecretKind::ALL`], then the
    /// file; a failure takes back the secrets already written.
    fn write_new(
        &self,
        parsed: &Parsed,
        id: &ConnectionId,
        secrets: [Option<&SecretString>; 3],
        prompt: Prompt,
    ) -> Result<(), StoreError> {
        let mut written = Vec::new();
        let mut write = || {
            for (kind, secret) in SecretKind::ALL.into_iter().zip(secrets) {
                if let Some(secret) = secret {
                    let account = id.account(kind);
                    self.secrets.set(&account, secret, prompt)?;
                    written.push(account);
                }
            }
            self.write(&parsed.doc.to_string())
        };
        let result = write();
        if result.is_err() {
            for account in &written {
                let _ = self.secrets.delete(account, prompt);
            }
        }
        result
    }

    /// The name must be free in `parent`; `None` is the top.
    pub fn add_folder(
        &self,
        name: &str,
        parent: Option<FolderId>,
    ) -> Result<ConnectionFolder, StoreError> {
        self.change(|parsed| parsed.add_folder(name, parent))
    }

    /// Connections and folders inside stay in it.
    pub fn rename_folder(&self, id: FolderId, name: &str) -> Result<ConnectionFolder, StoreError> {
        self.change(|parsed| parsed.rename_folder(id, name))
    }

    /// Moves the folder and all in it into `parent`, or to the top. Refused when `parent` is the
    /// folder itself or inside it, and when `parent` already has a folder of its name. Gives the
    /// folder it was in, to move it back.
    pub fn move_folder(
        &self,
        id: FolderId,
        parent: Option<FolderId>,
    ) -> Result<Option<FolderId>, StoreError> {
        self.change(|parsed| parsed.move_folder(id, parent))
    }

    /// Takes the folder out and puts what is directly inside into its parent, in one write; a
    /// folder whose name the parent already has gets a number.
    pub fn remove_folder(&self, id: FolderId) -> Result<FolderRemoval, StoreError> {
        self.change(|parsed| {
            parsed
                .remove_folder(id)
                .ok_or(StoreError::FolderNotFound(id))
        })
    }

    /// Moves each connection to the folder beside it, or to the top, in one write; a connection
    /// or a folder that is not there fails the whole move. Gives where each one was: the `moves`
    /// that undo these.
    pub fn move_connections(
        &self,
        moves: &[(ConnectionId, Option<FolderId>)],
    ) -> Result<Vec<(ConnectionId, Option<FolderId>)>, StoreError> {
        self.change(|parsed| parsed.move_connections(moves))
    }

    /// Says that the value at `key` is the `_id` of a document in `to`; `None` forgets it. Gives
    /// the connection as it is afterwards.
    pub fn set_link(
        &self,
        id: ConnectionId,
        key: &LinkedKey,
        to: Option<&CollectionName>,
    ) -> Result<SavedConnection, StoreError> {
        self.change(|parsed| parsed.set_link(id, key, to))
    }

    /// Reads the file, changes it and writes it back under the lock; an error writes nothing.
    fn change<T>(
        &self,
        change: impl FnOnce(&mut Parsed) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let _lock = self.lock()?;
        let mut parsed = self.read()?;
        let changed = change(&mut parsed)?;
        self.write(&parsed.doc.to_string())?;
        Ok(changed)
    }

    /// The name must not be taken, unreadable environments included.
    pub fn add_environment(&self, environment: &Environment) -> Result<(), StoreError> {
        check_environment(environment)?;
        let _lock = self.lock()?;
        let mut parsed = self.read()?;
        if parsed.environment_name_taken(&environment.name, None) {
            return Err(StoreError::EnvironmentNameTaken(environment.name.clone()));
        }
        if parsed.environment(environment.id).is_some() {
            return Err(StoreError::EnvironmentIdTaken(environment.id));
        }
        parsed.add_environment(environment);
        self.write(&parsed.doc.to_string())
    }

    /// Writes `environment` over the one with its `id`, in place. Sessions already open keep
    /// the old settings.
    pub fn update_environment(&self, environment: &Environment) -> Result<(), StoreError> {
        check_environment(environment)?;
        let _lock = self.lock()?;
        let mut parsed = self.read()?;
        let index = parsed
            .environment_position(environment.id)
            .ok_or(StoreError::EnvironmentNotFound(environment.id))?;
        if parsed.environment_name_taken(&environment.name, Some(index)) {
            return Err(StoreError::EnvironmentNameTaken(environment.name.clone()));
        }
        parsed.replace_environment(index, environment);
        self.write(&parsed.doc.to_string())
    }

    /// Takes the environment out and every connection off it, in one write.
    pub fn remove_environment(&self, id: EnvironmentId) -> Result<EnvironmentRemoval, StoreError> {
        let _lock = self.lock()?;
        let mut parsed = self.read()?;
        let index = parsed
            .environment_position(id)
            .ok_or(StoreError::EnvironmentNotFound(id))?;
        let removed = parsed.remove_environment(index);
        let detached = parsed.detach(id);
        self.write(&parsed.doc.to_string())?;
        Ok(EnvironmentRemoval { removed, detached })
    }

    /// `Ok(None)` when the connection keeps no password, or its keychain item is gone.
    pub fn password(
        &self,
        saved: &SavedConnection,
        prompt: Prompt,
    ) -> Result<Option<SecretString>, SecretError> {
        self.secret(saved, SecretKind::Password, prompt)
    }

    /// The SSH password or passphrase; `Ok(None)` when none is kept, or its keychain item is
    /// gone.
    pub fn ssh_secret(
        &self,
        saved: &SavedConnection,
        prompt: Prompt,
    ) -> Result<Option<SecretString>, SecretError> {
        self.secret(saved, SecretKind::Ssh, prompt)
    }

    /// As [`ssh_secret`](Self::ssh_secret), for the jump host.
    pub fn ssh_jump_secret(
        &self,
        saved: &SavedConnection,
        prompt: Prompt,
    ) -> Result<Option<SecretString>, SecretError> {
        self.secret(saved, SecretKind::SshJump, prompt)
    }

    fn secret(
        &self,
        saved: &SavedConnection,
        secret: SecretKind,
        prompt: Prompt,
    ) -> Result<Option<SecretString>, SecretError> {
        match saved.storage(secret) {
            PasswordStorage::None => Ok(None),
            PasswordStorage::Keychain => self.secrets.get(&saved.id.account(secret), prompt),
        }
    }

    fn read(&self) -> Result<Parsed, StoreError> {
        let path = self.path();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(source) => return Err(StoreError::Io { path, source }),
        };
        file::parse(&text, self.left_out).map_err(|error| match error {
            FileError::Invalid {
                line,
                column,
                message,
            } => StoreError::Invalid {
                path,
                line,
                column,
                message,
            },
            FileError::Newer(found) => StoreError::Newer { path, found },
        })
    }

    /// Held while a change reads the file again, edits it and writes it back, so the CLI and
    /// the desktop app never undo each other's change. Released when the file is dropped.
    fn lock(&self) -> Result<File, StoreError> {
        create_dir(&self.dir)?;
        let path = self.dir.join(LOCK_NAME);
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
        let start = Instant::now();
        loop {
            match lock.try_lock() {
                Ok(()) => return Ok(lock),
                Err(TryLockError::WouldBlock) if start.elapsed() < LOCK_WAIT => {
                    sleep(Duration::from_millis(20));
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(StoreError::Busy { path: self.path() });
                }
                Err(TryLockError::Error(source)) => return Err(StoreError::Io { path, source }),
            }
        }
    }

    fn checked(&self, config: &ConnectionConfig) -> Result<ConnectionConfig, StoreError> {
        if self.left_out == Some(config.kind) {
            return Err(StoreError::NotSaved(config.kind));
        }
        checked(config)
    }

    /// A reader without the lock sees the old file or the new one, never half of one.
    fn write(&self, text: &str) -> Result<(), StoreError> {
        write_file(&self.path(), text)
    }
}

fn kept(secret: Option<&SecretString>) -> PasswordStorage {
    match secret {
        Some(_) => PasswordStorage::Keychain,
        None => PasswordStorage::None,
    }
}

fn has_jump(config: &ConnectionConfig) -> bool {
    config
        .ssh
        .as_ref()
        .and_then(SshRoute::server)
        .is_some_and(|server| server.jump.is_some())
}

/// A relative SQLite path would mean another file from another working directory; `:memory:` is not
/// a path. SQLite has no SSH or TLS, a relative SQLite path becomes absolute, and what the file
/// could not read back is refused, such as a TLS mode the database's driver does not offer. The TLS
/// name to check is the engine's, never saved.
fn checked(config: &ConnectionConfig) -> Result<ConnectionConfig, StoreError> {
    if config.kind == DbKind::Sqlite && config.ssh.is_some() {
        return Err(StoreError::SshOnSqlite);
    }
    match &config.ssh {
        Some(SshRoute::Alias(name)) => check_ssh_alias(name).map_err(StoreError::SshAlias)?,
        Some(SshRoute::Server(server))
            if server.jump.as_ref().is_some_and(|jump| jump.jump.is_some()) =>
        {
            return Err(StoreError::TwoJumpHosts);
        }
        _ => {}
    }
    if config.kind == DbKind::Sqlite && has_tls(&config.tls) {
        return Err(StoreError::TlsOnSqlite);
    }
    if config.tls.client_cert.is_some() != config.tls.client_key.is_some() {
        return Err(StoreError::ClientCertWithoutKey);
    }
    offered(config.kind, &config.tls)?;
    let reach = config.kind.reach();
    check_servers(config)?;
    if config.user.is_some() && reach.login == Login::ApiKey {
        return Err(StoreError::NoUserName(config.kind));
    }
    if config.database.is_some() && !reach.names_database {
        return Err(StoreError::NoDatabase(config.kind));
    }
    let mut config = config.clone();
    config.tls.server_name = None;
    if !config.set.more.is_empty() {
        config.host.get_or_insert_with(|| "localhost".to_owned());
    }
    if config.kind == DbKind::Sqlite
        && let Some(path) = &config.path
        && path.is_relative()
        && path != Path::new(":memory:")
    {
        config.path = Some(std::path::absolute(path).map_err(|source| StoreError::Io {
            path: path.clone(),
            source,
        })?);
    }
    Ok(config)
}
