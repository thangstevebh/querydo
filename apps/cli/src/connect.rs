use std::env;
use std::fs::OpenOptions;
use std::io;

use qd_core::{
    ConnectErrorKind, ConnectionConfig, Database, DbKind, Error, HostPort, ReachedBy, Reads,
    ServerInfo, SshHop, SshRoute, SshStage, TlsConfig, TlsMode, TlsProblem, UrlRead,
};
use qd_engine::{
    DocumentsHandle, Engine, KnownHosts, Metadata, PointsHandle, Secrets, SessionHandle,
    SessionOptions, Settings,
};
use qd_store::{
    ConnectionStore, Folder, KEYCHAIN_WORD, PasswordStorage, Prompt, Safety, SavedConnection,
    SecretError, StoreError,
};
use secrecy::SecretString;

use crate::exit::{Exit, Failure};
use crate::ssh::{self, HOPS, Login, UnknownHost};

/// Read when the URL holds no password, and for `--conn` when no password is saved or the keychain
/// cannot be read.
const PASSWORD_VARIABLE: &str = "QD_PASSWORD";

/// Where `qd` connects to: `--url` with the SSH flags, or `--conn`.
#[derive(Clone, Copy)]
pub enum Target<'a> {
    Url {
        url: &'a str,
        ssh: Option<&'a SshRoute>,
    },
    Saved(&'a str),
}

impl<'a> Target<'a> {
    /// The SSH flags go with `--url` only: a saved connection keeps its own SSH settings.
    pub fn new(
        conn: Option<&'a str>,
        url: Option<&'a str>,
        ssh: Option<&'a SshRoute>,
    ) -> Result<Self, Failure> {
        match (conn, url, ssh) {
            (Some(name), _, Some(ssh)) => {
                let flag = match ssh {
                    SshRoute::Server(_) => "--ssh",
                    SshRoute::Alias(_) => "--ssh-config",
                };
                Err(Failure::new(
                    Exit::Usage,
                    format!(
                        "{flag} goes with --url; `{name}` keeps its own SSH settings, changed \
                         with `qd conn edit {name} {flag} …`"
                    ),
                ))
            }
            (Some(name), _, None) => Ok(Self::Saved(name)),
            (None, Some(url), ssh) => Ok(Self::Url { url, ssh }),
            (None, None, _) => unreachable!("clap requires --url or --conn"),
        }
    }
}

/// The connection `--url` or `--conn` names, and the secrets to try first.
pub struct Prepared {
    pub config: ConnectionConfig,
    /// Typed ones join them as the servers ask.
    pub secrets: Secrets,
    pub refused: Refused,
    /// Of the saved connection's environment; `--url` has none, so it asks.
    pub safety: Safety,
    /// What the question before dangerous statements names: the saved name, or the URL.
    pub place: String,
    /// The URL named no TLS mode and the host is not local, so TLS checks the certificate and the
    /// host name.
    pub tls_defaulted: bool,
}

/// Added to the error when the server turns down a secret read from the keychain.
#[derive(Debug, Default)]
pub struct Refused {
    pub database: Option<String>,
    /// In the order of [`HOPS`].
    pub ssh: [Option<String>; 2],
}

impl Prepared {
    /// A connection not saved yet: the secrets come from the URL and the environment.
    pub fn new(config: ConnectionConfig, in_url: Option<SecretString>) -> Self {
        let [ssh, ssh_jump] = HOPS.map(|hop| ssh::env_ssh_secret(config.ssh.as_ref(), hop));
        Self {
            place: config.to_url(),
            secrets: Secrets {
                database: in_url.or_else(env_password),
                ssh,
                ssh_jump,
            },
            refused: Refused::default(),
            safety: Safety::NO_ENVIRONMENT,
            tls_defaulted: false,
            config,
        }
    }
}

/// How `qd` runs the script, from its flags.
#[derive(Debug, Clone, Copy, Default)]
pub struct How {
    /// `--read-only`: on top of the saved connection's flag, never instead of it.
    pub read_only: bool,
    /// `--single-transaction`: the engine opens the transaction, `qd` ends it.
    pub single_transaction: bool,
}

pub struct Opened {
    pub session: SessionHandle,
    pub place: String,
}

/// Opens the session with the safety of the connection's environment. The environment's manual
/// commit is not followed: a transaction of `qd` ends with the process.
pub async fn open(engine: &Engine, mut prepared: Prepared, how: How) -> Result<Opened, Failure> {
    prepared.config.read_only |= how.read_only;
    let options = SessionOptions {
        manual_commit: how.single_transaction,
        ..session_options(&prepared)
    };
    let session = connect(engine, &mut prepared, options).await?;
    Ok(Opened {
        session,
        place: prepared.place,
    })
}

/// The options of a session of `qd`, with the safety of the connection's environment.
pub fn session_options(prepared: &Prepared) -> SessionOptions {
    SessionOptions {
        idle_close: prepared.safety.idle_close,
        confirm: prepared.safety.confirm,
        manual_commit: false,
        // No idle rollback here: that is for a tab left open. `qd` holds no transaction past its
        // own end, and rolling one back while a slow reader of the output holds `qd` would split
        // the script.
        idle_rollback: None,
    }
}

/// Opens the metadata connection of `qd schema`, with the secrets a session would use.
pub async fn open_metadata(
    engine: &Engine,
    target: Target<'_>,
    warn: impl Fn(&str),
) -> Result<(Metadata, ConnectionConfig), Failure> {
    let mut prepared = prepare(target, &warn).await?;
    let metadata = connect_metadata(engine, &mut prepared).await?;
    Ok((metadata, prepared.config))
}

/// Reads the target: the URL and the SSH flags, or the saved connection and its secrets.
pub async fn prepare(target: Target<'_>, warn: &impl Fn(&str)) -> Result<Prepared, Failure> {
    match target {
        Target::Url { url, ssh } => {
            let (mut config, in_url) = parse_url(url, warn)?;
            if let Some(ssh) = ssh {
                check_ssh(config.kind, true)?;
                config.ssh = Some(ssh.clone());
            }
            let place = config.to_url();
            let tls_defaulted = default_tls(&mut config);
            Ok(Prepared {
                place,
                tls_defaulted,
                ..Prepared::new(config, in_url)
            })
        }
        Target::Saved(name) => prepare_saved(name, warn).await,
    }
}

/// No login, SSH or TLS.
pub fn is_file(kind: Database) -> bool {
    kind.reach().reached_by == ReachedBy::File
}

/// The SQL database a command that sends statements works with. Asked before the keychain is: a
/// connection the command cannot use costs no password.
pub fn sql_kind(kind: Database) -> Result<DbKind, Failure> {
    kind.sql().ok_or_else(|| {
        Failure::new(
            Exit::Usage,
            format!(
                "{} takes no SQL; {} reads a collection, and -o writes it to a file",
                kind.name(),
                reading_command(kind.reads())
            ),
        )
    })
}

/// The command that reads what a database of this kind holds.
fn reading_command(reads: Reads) -> &'static str {
    match reads {
        Reads::Statements => "`qd -e SQL`",
        Reads::Points => "`qd points COLLECTION`",
        Reads::Documents => "`qd documents DATABASE.COLLECTION`",
    }
}

/// Refuses a database that the command for `wanted` does not read, before the keychain is asked.
pub fn check_reads(kind: Database, wanted: Reads) -> Result<(), Failure> {
    let reads = kind.reads();
    if reads == wanted {
        return Ok(());
    }
    let held = |reads| match reads {
        Reads::Statements => "tables",
        Reads::Points => "collections of points",
        Reads::Documents => "collections of documents",
    };
    Err(Failure::new(
        Exit::Usage,
        format!(
            "{} has {}, not {}; read one with {}",
            kind.products().join(" or "),
            held(reads),
            held(wanted),
            reading_command(reads)
        ),
    ))
}

pub fn not_supported(kind: Database) -> Failure {
    let products = kind.products();
    let are = if products.len() == 1 { "is" } else { "are" };
    Failure::new(
        Exit::Usage,
        format!(
            "{} {are} not supported in this build",
            products.join(" and ")
        ),
    )
}

/// What the database calls the secret it logs in with. It is kept and read where a password is,
/// `QD_PASSWORD` included.
pub fn secret_word(kind: Database) -> &'static str {
    match kind.reach().login {
        qd_core::Login::ApiKey => "API key",
        _ => "password",
    }
}

pub fn check_ssh(kind: Database, ssh: bool) -> Result<(), Failure> {
    if ssh && is_file(kind) {
        return Err(store_failure(StoreError::SshOnSqlite, ""));
    }
    Ok(())
}

/// The default for a connection new to querydo: TLS that checks the CA and the host name unless the
/// host is local. Returns whether it set a mode.
pub fn default_tls(config: &mut ConnectionConfig) -> bool {
    if is_file(config.kind) || config.tls.mode.is_some() {
        return false;
    }
    let more = config.set.more.iter().map(|server| Some(&*server.host));
    // One server elsewhere is enough: every server gets the same settings.
    let mode = [config.host.as_deref()]
        .into_iter()
        .chain(more)
        .map(TlsMode::default_for)
        .find(|mode| *mode != TlsMode::Disable);
    if mode.is_some() {
        config.tls.mode = mode;
    }
    mode.is_some()
}

/// The keychain comes first; `QD_PASSWORD`, `QD_SSH_PASSWORD` and `QD_SSH_JUMP_PASSWORD` cover a
/// connection with no saved secret, or a keychain that cannot be read here.
async fn prepare_saved(name: &str, warn: &impl Fn(&str)) -> Result<Prepared, Failure> {
    let store = store()?;
    let prompt = keychain_prompt();
    let name = name.to_owned();
    let (saved, safety, stored, stored_ssh) = blocking(move || {
        let saved = store.find(&name)?;
        let safety = store.list()?.safety_of(&saved);
        let stored = store.password(&saved, prompt);
        let stored_ssh = HOPS.map(|hop| ssh::read_saved(&store, &saved, hop, prompt));
        Ok::<_, StoreError>((saved, safety, stored, stored_ssh))
    })
    .await
    .map_err(|error| store_failure(error, "qd conn list"))?;
    let database = stored_secret(&saved, stored, warn);
    let mut refused = Refused {
        database: database.is_some().then(|| refused_hint(&saved)),
        ssh: [None, None],
    };
    let mut secrets = Secrets::database(database.or_else(env_password));
    for (index, (hop, stored)) in HOPS.into_iter().zip(stored_ssh).enumerate() {
        let secret = stored_ssh_secret(&saved, hop, stored, warn);
        if secret.is_some() {
            refused.ssh[index] = ssh::refused_hint(&saved, hop);
        }
        *ssh::secret_of(&mut secrets, hop) =
            secret.or_else(|| ssh::env_ssh_secret(saved.config.ssh.as_ref(), hop));
    }
    Ok(Prepared {
        secrets,
        refused,
        safety,
        place: saved.name,
        tls_defaulted: false,
        config: saved.config,
    })
}

/// The SQL database of `--url` or `--conn`, read as [`database_of`] reads it.
pub fn kind_of(target: Target<'_>, warn: impl Fn(&str)) -> Result<DbKind, Failure> {
    sql_kind(database_of(target, warn)?)
}

/// The database of `--url` or `--conn`, read as [`config_of`] reads it.
pub fn database_of(target: Target<'_>, warn: impl Fn(&str)) -> Result<Database, Failure> {
    config_of(target, warn).map(|config| config.kind)
}

/// What `--url` or `--conn` says, read without connecting and without the keychain.
pub fn config_of(target: Target<'_>, warn: impl Fn(&str)) -> Result<ConnectionConfig, Failure> {
    Ok(match target {
        Target::Url { url, .. } => parse_url(url, warn)?.0,
        Target::Saved(name) => {
            store()?
                .find(name)
                .map_err(|error| store_failure(error, "qd conn list"))?
                .config
        }
    })
}

/// The password read from the keychain, with a warning when it is missing or cannot be read; the
/// caller falls back to `QD_PASSWORD`.
pub fn stored_secret(
    saved: &SavedConnection,
    stored: Result<Option<SecretString>, SecretError>,
    warn: &impl Fn(&str),
) -> Option<SecretString> {
    let what = secret_word(saved.config.kind);
    read_secret(saved, saved.password, what, stored, warn)
}

/// The SSH password or passphrase read from the keychain, as [`stored_secret`] reads the
/// password; the caller falls back to the variable of the login.
pub fn stored_ssh_secret(
    saved: &SavedConnection,
    hop: SshHop,
    stored: Result<Option<SecretString>, SecretError>,
    warn: &impl Fn(&str),
) -> Option<SecretString> {
    let login = Login::of(saved.config.ssh.as_ref(), hop)?;
    let storage = ssh::storage(saved, hop);
    read_secret(saved, storage, login.secret_name(), stored, warn)
}

fn read_secret(
    saved: &SavedConnection,
    storage: PasswordStorage,
    what: &str,
    stored: Result<Option<SecretString>, SecretError>,
    warn: &impl Fn(&str),
) -> Option<SecretString> {
    match stored {
        Ok(Some(secret)) => Some(secret),
        Ok(None) if storage == PasswordStorage::Keychain => {
            warn(&format!(
                "the {what} of `{}` is missing from the {KEYCHAIN_WORD}",
                saved.name
            ));
            None
        }
        Ok(None) => None,
        Err(error) => {
            warn(&format!(
                "cannot read the {what} of `{}` from the {KEYCHAIN_WORD}: {error}",
                saved.name
            ));
            None
        }
    }
}

pub fn refused_hint(saved: &SavedConnection) -> String {
    format!(
        "hint: the {1} saved for `{0}` was refused; save a new one with \
         `qd conn edit {0} --password`",
        saved.name,
        secret_word(saved.config.kind)
    )
}

/// `read_url`, with a warning when the URL holds the password, and one for the options it leaves
/// out.
pub fn parse_url(
    url: &str,
    warn: impl Fn(&str),
) -> Result<(ConnectionConfig, Option<SecretString>), Failure> {
    let UrlRead {
        config,
        secret: in_url,
        ignored,
    } = ConnectionConfig::read_url(url)
        .map_err(|error| Failure::new(Exit::Usage, error.to_string()))?;
    if in_url.is_some() {
        warn(&format!(
            "the {} in --url ends up in shell history and in `ps`; \
             set QD_PASSWORD instead, or leave it out and type it when asked",
            secret_word(config.kind)
        ));
    }
    if !ignored.is_empty() {
        warn(&format!(
            "left out of --url, as qd only reads: {}",
            ignored.join(", ")
        ));
    }
    Ok((config, in_url))
}

pub fn env_password() -> Option<SecretString> {
    env_secret(PASSWORD_VARIABLE)
}

pub fn env_secret(variable: &str) -> Option<SecretString> {
    env::var(variable)
        .ok()
        .filter(|secret| !secret.is_empty())
        .map(SecretString::from)
}

/// Opens a session with `prepared.secrets`, asking on the terminal for what the servers want
/// and is missing; the secrets that worked stay in `prepared.secrets`.
pub async fn connect(
    engine: &Engine,
    prepared: &mut Prepared,
    options: SessionOptions,
) -> Result<SessionHandle, Failure> {
    with_secrets(engine, prepared, async |config, secrets| {
        engine.open(config, secrets, options.clone()).await
    })
    .await
}

/// Opens the metadata connection as [`connect`] opens a session.
pub async fn connect_metadata(
    engine: &Engine,
    prepared: &mut Prepared,
) -> Result<Metadata, Failure> {
    let metadata = engine.metadata(&prepared.config);
    with_secrets(engine, prepared, async |_, secrets| {
        metadata.connect(secrets).await
    })
    .await?;
    Ok(metadata)
}

/// Opens a database read through requests of its own as [`connect`] opens a session.
pub async fn connect_points(
    engine: &Engine,
    prepared: &mut Prepared,
) -> Result<PointsHandle, Failure> {
    with_secrets(engine, prepared, async |config, secrets| {
        engine.open_points(config, secrets).await
    })
    .await
}

/// Opens a document database as [`connect`] opens a session, and warns when its server is older
/// than those querydo is tested with.
pub async fn connect_documents(
    engine: &Engine,
    prepared: &mut Prepared,
) -> Result<DocumentsHandle, Failure> {
    let documents = with_secrets(engine, prepared, async |config, secrets| {
        engine.open_documents(config, secrets).await
    })
    .await?;
    if let Some(oldest) = documents.untested() {
        let server = documents.server();
        eprintln!(
            "warning: querydo is tested with {} {oldest} and newer, and this server is {}",
            server.product, server.version
        );
    }
    Ok(documents)
}

/// Opens the connection and closes it again, as `qd conn add` and `qd conn edit` try one.
pub async fn try_out(prepared: &mut Prepared) -> Result<ServerInfo, Failure> {
    let engine = engine();
    let server = match prepared.config.kind.reads() {
        Reads::Statements => {
            let options = engine.session_options();
            let session = connect(&engine, prepared, options).await?;
            let server = session.server().clone();
            let _ = session.close().await;
            server
        }
        Reads::Points => {
            let points = connect_points(&engine, prepared).await?;
            let server = points.server().clone();
            let _ = points.close().await;
            server
        }
        Reads::Documents => {
            let documents = connect_documents(&engine, prepared).await?;
            let server = documents.server().clone();
            let _ = documents.close().await;
            server
        }
    };
    Ok(server)
}

/// Runs `open`, then again after each thing the user settles on the terminal: the SSH servers not
/// seen before, the missing SSH secrets, a database that asks for a password. Each is asked once.
async fn with_secrets<T>(
    engine: &Engine,
    prepared: &mut Prepared,
    open: impl AsyncFn(&ConnectionConfig, &Secrets) -> Result<T, Error>,
) -> Result<T, Failure> {
    let kind = prepared.config.kind;
    if !engine.has_driver(kind) {
        return Err(not_supported(kind));
    }
    let (mut trusted, mut asked_ssh, mut asked_database) = (Vec::new(), [false; 2], false);
    loop {
        let error = match open(&prepared.config, &prepared.secrets).await {
            Ok(opened) => return Ok(opened),
            Err(error) => error,
        };
        match error {
            Error::HostKeyUnknown {
                host,
                port,
                through,
                key_type,
                fingerprint,
                key,
            } if !trusted.contains(&(host.clone(), port)) => {
                ssh::trust(UnknownHost {
                    host: &host,
                    port,
                    through: through.as_deref(),
                    key_type: &key_type,
                    fingerprint: &fingerprint,
                    key: &key,
                })
                .await?;
                trusted.push((host, port));
            }
            Error::SshSecretMissing { hop, secret }
                if !asked_ssh[ssh::index(hop)] && terminal_available() =>
            {
                *ssh::secret_of(&mut prepared.secrets, hop) = Some(ssh::ask_secret(&secret).await?);
                asked_ssh[ssh::index(hop)] = true;
            }
            error @ Error::SshSecretMissing { hop, .. } => {
                return Err(Failure::new(
                    Exit::Connect,
                    format!("{error}\n{}", ssh::missing_hint(hop)),
                ));
            }
            Error::Connect {
                kind: ConnectErrorKind::Auth,
                ..
            } if prepared.secrets.database.is_none()
                && !asked_database
                && !needs_user(&prepared.config)
                && terminal_available() =>
            {
                let typed = ask_password(prompt(&prepared.config)).await?;
                prepared.secrets.database = Some(typed);
                asked_database = true;
            }
            error => return Err(connect_failure(error, prepared, asked_database)),
        }
    }
}

/// A password alone does not log in: without a user this database has no one to take it for, while
/// the SQL databases have a user of their own to fall back to.
fn needs_user(config: &ConnectionConfig) -> bool {
    config.kind.reads() == Reads::Documents && config.user.is_none()
}

/// The error of a connection that failed, with the hint that fits it.
fn connect_failure(error: Error, prepared: &Prepared, typed: bool) -> Failure {
    let hint = match &error {
        Error::Unsupported(_) | Error::InvalidConfig(_) => {
            return Failure::new(Exit::Usage, error.to_string());
        }
        Error::Connect {
            kind: ConnectErrorKind::Auth,
            ..
        } if needs_user(&prepared.config) => Some(format!(
            "hint: the address names no user; write it as {}://USER@{}",
            prepared.config.kind.schemes()[0],
            place(&prepared.config)
        )),
        Error::Connect {
            kind: ConnectErrorKind::Auth,
            ..
        } if prepared.secrets.database.is_none() => {
            let word = secret_word(prepared.config.kind);
            let article = if word.starts_with('A') { "an" } else { "a" };
            Some(format!(
                "hint: the server asks for {article} {word}: set {PASSWORD_VARIABLE}, or run qd \
                 from a terminal to type it"
            ))
        }
        Error::Connect {
            kind: ConnectErrorKind::Auth,
            ..
        } if !typed => prepared.refused.database.clone(),
        Error::Ssh {
            stage: SshStage::Auth,
            hop,
            ..
        } => prepared.refused.ssh[ssh::index(*hop)].clone(),
        Error::Ssh { stage, hop, .. } => ssh::hint(prepared.config.ssh.as_ref(), *stage, *hop),
        Error::Tls { problem, .. } => tls_hint(prepared, *problem),
        _ => None,
    };
    let message = match hint {
        Some(hint) => format!("{error}\n{hint}"),
        None => error.to_string(),
    };
    Failure::new(Exit::Connect, message)
}

/// The way out of a TLS error, in the URL options of the database.
fn tls_hint(prepared: &Prepared, problem: TlsProblem) -> Option<String> {
    let kind = prepared.config.kind;
    let mode = |mode| {
        TlsConfig {
            mode: Some(mode),
            ..TlsConfig::default()
        }
        .url_options(kind)
    };
    let hint = match problem {
        TlsProblem::UnknownCa => {
            let ca_option = TlsConfig {
                ca_file: Some("FILE".into()),
                ..TlsConfig::default()
            }
            .url_options(kind);
            match &prepared.config.tls.ca_file {
                Some(file) => format!(
                    "hint: {} did not sign the server's certificate; give the CA file from the \
                     server's provider: {ca_option}",
                    file.display()
                ),
                None => format!(
                    "hint: {} does not trust the CA that signed the server's certificate; add \
                     the CA file from the server's provider to the URL: {ca_option}",
                    if cfg!(target_os = "linux") {
                        "the system"
                    } else {
                        "macOS"
                    }
                ),
            }
        }
        TlsProblem::WrongName if kind.reach().tls_modes.contains(&TlsMode::VerifyCa) => {
            format!(
                "hint: connect by the host name the certificate is for, or check the CA only: {}",
                mode(TlsMode::VerifyCa)
            )
        }
        TlsProblem::WrongName => "hint: connect by the host name the certificate is for".to_owned(),
        TlsProblem::NoTls => format!(
            "hint: {} connects without TLS; use it only on a network you trust",
            mode(TlsMode::Disable)
        ),
        TlsProblem::OldCertificate => format!(
            "hint: connect without checking the certificate ({}), or give the server a version 3 \
             certificate",
            mode(TlsMode::Require)
        ),
        TlsProblem::Other => return None,
    };
    if prepared.tls_defaulted {
        Some(format!(
            "hint: the URL names no TLS mode, so qd checks the certificate and the host name of \
             a server other than localhost\n{hint}"
        ))
    } else {
        Some(hint)
    }
}

pub fn terminal_available() -> bool {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .is_ok()
}

/// The macOS keychain dialog only when a person may be there to answer it; otherwise it would wait
/// forever.
pub fn keychain_prompt() -> Prompt {
    if terminal_available() {
        Prompt::Allowed
    } else {
        Prompt::Never
    }
}

/// The engine of a command: every driver of the build, and SSH host keys checked against
/// `~/.ssh/known_hosts` and querydo's own file.
pub fn engine() -> Engine {
    let engine = Engine::with_default_drivers(Settings::default());
    match ConnectionStore::open_default() {
        Ok(store) => engine.with_known_hosts(KnownHosts::new(store.known_hosts_path())),
        Err(_) => engine,
    }
}

/// The saved connections; the folder of querydesk moves to querydo's first.
pub fn store() -> Result<ConnectionStore, Failure> {
    qd_store::move_old_folders(&[Folder::Config]).map_err(|error| store_failure(error, ""))?;
    ConnectionStore::open_default().map_err(|error| store_failure(error, ""))
}

/// The error and exit code when a saved connection cannot be used. `list_hint` names the command
/// that shows what exists, for a name not found.
pub fn store_failure(error: StoreError, list_hint: &str) -> Failure {
    let exit = match &error {
        StoreError::Io { .. }
        | StoreError::Busy { .. }
        | StoreError::Secret(_)
        | StoreError::OnlyPasswordSaved { .. }
        | StoreError::WorkspaceInUse { .. }
        | StoreError::History { .. } => Exit::Failed,
        StoreError::NoConfigDir
        | StoreError::NoDataDir
        | StoreError::Invalid { .. }
        | StoreError::Newer { .. }
        | StoreError::NewerHistory { .. }
        | StoreError::InvalidName(_)
        | StoreError::NameTaken(_)
        | StoreError::NotFound(_)
        | StoreError::Unreadable { .. }
        | StoreError::InvalidEnvironmentName(_)
        | StoreError::InvalidLabel(_)
        | StoreError::InvalidTimeout
        | StoreError::EnvironmentNameTaken(_)
        | StoreError::EnvironmentIdTaken(_)
        | StoreError::EnvironmentNotFound(_)
        | StoreError::InvalidFolderName(_)
        | StoreError::FolderNameTaken { .. }
        | StoreError::FolderNotFound(_)
        | StoreError::FolderInsideItself(_)
        | StoreError::ConnectionNotFound(_)
        | StoreError::SshOnSqlite
        | StoreError::SshAlias(_)
        | StoreError::TwoJumpHosts
        | StoreError::TlsOnSqlite
        | StoreError::ClientCertWithoutKey
        | StoreError::TlsModeNotOffered { .. }
        | StoreError::NoClientCertificate(_)
        | StoreError::NoUserName(_)
        | StoreError::NotSaved(_)
        | StoreError::OneServer(_)
        | StoreError::DnsNamesServers
        | StoreError::DirectToOne
        | StoreError::NoLinks(_)
        | StoreError::NoDatabase(_)
        | StoreError::InvalidQueryName(_)
        | StoreError::QueryNotFound(_)
        | StoreError::QueryExists(_) => Exit::Usage,
    };
    let mut message = error.to_string();
    if matches!(error, StoreError::NotFound(_)) && !list_hint.is_empty() {
        message.push_str(&format!("; see `{list_hint}`"));
    }
    Failure::new(exit, message)
}

/// Runs store work, which may wait on the disk or on a keychain dialog, off the async threads.
pub async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(work)
        .await
        .expect("store work does not panic")
}

pub async fn ask_password(prompt: String) -> Result<SecretString, Failure> {
    let typed = blocking(move || rpassword::prompt_password(prompt)).await;
    match typed {
        Ok(password) => Ok(SecretString::from(password)),
        // rpassword turns Ctrl+C into this, after putting the terminal back as it was.
        Err(error) if error.kind() == io::ErrorKind::Interrupted => {
            Err(Failure::new(Exit::Interrupted, "cancelled"))
        }
        Err(error) => Err(Failure::new(
            Exit::Connect,
            format!("cannot read the password from the terminal: {error}"),
        )),
    }
}

pub fn prompt(config: &ConnectionConfig) -> String {
    format!("{} for {}: ", secret_word_first(config.kind), place(config))
}

/// [`secret_word`] where a sentence starts.
pub fn secret_word_first(kind: Database) -> String {
    let mut word = secret_word(kind).to_owned();
    word[..1].make_ascii_uppercase();
    word
}

/// `user@host:port`, as the password prompt names it; every server when there are several, and no
/// port when DNS names them.
pub fn place(config: &ConnectionConfig) -> String {
    let mut place = String::new();
    if let Some(user) = &config.user {
        place.push_str(user);
        place.push('@');
    }
    let host = config.host.as_deref().unwrap_or("localhost");
    place.push_str(host);
    if config.set.srv {
        return place;
    }
    let default_port = config.kind.reach().default_port;
    if let Some(port) = config.port.or(default_port) {
        place.push_str(&format!(":{port}"));
    }
    for server in &config.set.more {
        let server = HostPort {
            port: server.port.or(default_port),
            ..server.clone()
        };
        place.push_str(&format!(",{server}"));
    }
    place
}

#[cfg(test)]
mod tests {
    use qd_core::{SshAuth, SshConfig};
    use qd_engine::Settings;

    use super::*;

    #[test]
    fn the_prompt_names_user_host_and_port() {
        let (config, _) = ConnectionConfig::from_url("postgres://qd@127.0.0.1:55432/app").unwrap();
        assert_eq!(prompt(&config), "Password for qd@127.0.0.1:55432: ");
        let (config, _) = ConnectionConfig::from_url("postgres://db.internal/app").unwrap();
        assert_eq!(prompt(&config), "Password for db.internal:5432: ");
        let (config, _) = ConnectionConfig::from_url("qdrant://vectors.internal").unwrap();
        assert_eq!(prompt(&config), "API key for vectors.internal:6333: ");
        for (url, place) in [
            (
                "mongodb://app@db1,db2:27018,[::1]/shop",
                "app@db1:27017,db2:27018,[::1]:27017",
            ),
            (
                "mongodb+srv://app@c0.example.com/shop",
                "app@c0.example.com",
            ),
        ] {
            let (config, _) = ConnectionConfig::from_url(url).unwrap();
            assert_eq!(prompt(&config), format!("Password for {place}: "));
        }
    }

    #[tokio::test]
    async fn a_database_without_a_driver_in_this_build() {
        let engine = Engine::new(Vec::new(), Settings::default());
        for (url, message) in [
            (
                "mysql://qd@127.0.0.1/app",
                "MySQL and MariaDB are not supported in this build",
            ),
            (
                "postgres://qd@127.0.0.1/app",
                "PostgreSQL is not supported in this build",
            ),
            (
                "sqlite:///tmp/app.db",
                "SQLite is not supported in this build",
            ),
            (
                "sqlserver://qd@127.0.0.1/app",
                "SQL Server is not supported in this build",
            ),
            (
                "mongodb+srv://qd@cluster0.example.com/app",
                "MongoDB is not supported in this build",
            ),
        ] {
            let (config, _) = ConnectionConfig::from_url(url).unwrap();
            let options = engine.session_options();
            let mut prepared = Prepared::new(config, None);
            let Err(failure) = connect(&engine, &mut prepared, options).await else {
                panic!("{url}: connected without a driver");
            };
            assert_eq!(failure.exit, Exit::Usage, "{url}");
            assert_eq!(failure.message, message);
        }
    }

    #[test]
    fn tls_is_on_by_default_for_a_remote_host() {
        let tls_of = |url: &str| {
            let (mut config, _) = ConnectionConfig::from_url(url).unwrap();
            let defaulted = default_tls(&mut config);
            (defaulted, config.tls.mode)
        };
        for url in [
            "postgres://qd@127.0.0.1/app",
            "postgres://qd@localhost/app",
            "postgres://qd@[::1]/app",
            "postgres:///app",
            "mysql://qd@LOCALHOST/app",
            "sqlserver://qd@127.0.0.1/app",
            "sqlite:///tmp/app.db",
            "mongodb://localhost,127.0.0.1:27018/app",
        ] {
            assert_eq!(tls_of(url), (false, None), "{url}");
        }
        for url in [
            "postgres://qd@db.internal/app",
            "postgres://qd@10.0.3.12/app",
            "mysql://qd@db.example.com/shop",
            "sqlserver://qd@sql.example.com/app",
            "mongodb://localhost,db2.internal/app",
        ] {
            assert_eq!(tls_of(url), (true, Some(TlsMode::VerifyFull)), "{url}");
        }
        for (url, mode) in [
            (
                "postgres://qd@db.internal/app?sslmode=disable",
                TlsMode::Disable,
            ),
            (
                "postgres://qd@db.internal/app?sslmode=verify-ca",
                TlsMode::VerifyCa,
            ),
            (
                "mysql://qd@db.example.com/shop?ssl_mode=REQUIRED",
                TlsMode::Require,
            ),
            (
                "sqlserver://qd@sql.example.com/app?encrypt=false",
                TlsMode::Disable,
            ),
            (
                "postgres://qd@127.0.0.1/app?sslmode=require",
                TlsMode::Require,
            ),
        ] {
            assert_eq!(tls_of(url), (false, Some(mode)), "{url}");
        }
    }

    #[test]
    fn tls_hints_name_the_option_of_each_database() {
        let hint = |url: &str, problem, defaulted| {
            let (config, _) = ConnectionConfig::from_url(url).unwrap();
            let mut prepared = Prepared::new(config, None);
            prepared.tls_defaulted = defaulted;
            tls_hint(&prepared, problem)
        };
        let pg = "postgres://qd@db.internal/app";
        let mysql = "mysql://qd@db.internal/app";
        let sql_server = "sqlserver://qd@db.internal/app";
        for (url, problem, option) in [
            (pg, TlsProblem::UnknownCa, ": sslrootcert=FILE"),
            (mysql, TlsProblem::UnknownCa, ": ssl_ca=FILE"),
            (
                sql_server,
                TlsProblem::UnknownCa,
                ": trustServerCertificateCA=FILE",
            ),
            (pg, TlsProblem::WrongName, ": sslmode=verify-ca"),
            (mysql, TlsProblem::WrongName, ": ssl_mode=VERIFY_CA"),
            (sql_server, TlsProblem::WrongName, "the certificate is for"),
            (pg, TlsProblem::NoTls, "sslmode=disable connects"),
            (mysql, TlsProblem::NoTls, "ssl_mode=DISABLED connects"),
            (sql_server, TlsProblem::NoTls, "encrypt=false connects"),
            (pg, TlsProblem::OldCertificate, "(sslmode=require)"),
            (mysql, TlsProblem::OldCertificate, "(ssl_mode=REQUIRED)"),
            (
                sql_server,
                TlsProblem::OldCertificate,
                "(encrypt=true&trustServerCertificate=true)",
            ),
        ] {
            let hint = hint(url, problem, false).unwrap();
            assert!(hint.starts_with("hint: "), "{hint}");
            assert!(!hint.contains('\n'), "{hint}");
            assert!(hint.contains(option), "{url} {problem:?}: {hint}");
        }
        assert_eq!(hint(pg, TlsProblem::Other, true), None);
        let with_ca = hint(
            "postgres://qd@db.internal/app?sslmode=verify-full&sslrootcert=/c/ca.pem",
            TlsProblem::UnknownCa,
            false,
        )
        .unwrap();
        assert!(
            with_ca.starts_with("hint: /c/ca.pem did not sign the server's certificate"),
            "{with_ca}"
        );
        let defaulted = hint(pg, TlsProblem::UnknownCa, true).unwrap();
        let lines: Vec<&str> = defaulted.lines().collect();
        assert_eq!(lines.len(), 2, "{defaulted}");
        assert!(lines[0].contains("names no TLS mode"), "{defaulted}");
        assert!(lines[1].ends_with("sslrootcert=FILE"), "{defaulted}");
    }

    #[test]
    fn every_tls_hint() {
        let problems = [
            TlsProblem::UnknownCa,
            TlsProblem::WrongName,
            TlsProblem::NoTls,
            TlsProblem::OldCertificate,
            TlsProblem::Other,
        ];
        let mut said = String::new();
        for url in [
            "postgres://db/app",
            "mysql://db/app",
            "sqlserver://db/app",
            "mongodb://db/app",
        ] {
            for ca_file in [None, Some("/c/ca.pem".into())] {
                for problem in problems {
                    let (mut config, _) = ConnectionConfig::from_url(url).unwrap();
                    config.tls.ca_file.clone_from(&ca_file);
                    let prepared = Prepared::new(config, None);
                    let hint = tls_hint(&prepared, problem);
                    let hint = hint.map(|hint| hint.replace("the system", "macOS"));
                    said.push_str(&format!("{url} {ca_file:?} {problem:?}\n  {hint:?}\n"));
                }
            }
        }
        insta::assert_snapshot!(said);
    }

    #[test]
    fn ssh_on_a_saved_connection_is_a_usage_error() {
        let ssh = SshRoute::from(SshConfig {
            host: "b".into(),
            port: None,
            user: "u".into(),
            auth: SshAuth::Password,
            jump: None,
        });
        let Err(failure) = Target::new(Some("pg"), None, Some(&ssh)) else {
            panic!("--ssh with --conn was taken");
        };
        assert_eq!(failure.exit, Exit::Usage);
        assert!(
            failure.message.contains("`qd conn edit pg --ssh …`"),
            "{}",
            failure.message
        );
        assert!(matches!(
            Target::new(None, Some("postgres://h/db"), Some(&ssh)),
            Ok(Target::Url { ssh: Some(_), .. })
        ));
        let name = SshRoute::Alias("acme-db".into());
        let Err(failure) = Target::new(Some("pg"), None, Some(&name)) else {
            panic!("--ssh-config with --conn was taken");
        };
        assert!(
            failure.message.contains("`qd conn edit pg --ssh-config …`"),
            "{}",
            failure.message
        );
    }

    #[test]
    fn store_errors_map_to_exit_codes() {
        let code = |error| store_failure(error, "qd conn list").exit;
        assert_eq!(code(StoreError::NotFound("x".into())), Exit::Usage);
        assert_eq!(code(StoreError::NameTaken("x".into())), Exit::Usage);
        assert_eq!(
            code(StoreError::Newer {
                path: "f".into(),
                found: 2
            }),
            Exit::Usage
        );
        assert_eq!(code(StoreError::Busy { path: "f".into() }), Exit::Failed);
        let message = store_failure(StoreError::NotFound("pg".into()), "qd conn list").message;
        assert_eq!(
            message,
            "no saved connection named `pg`; see `qd conn list`"
        );
    }
}
