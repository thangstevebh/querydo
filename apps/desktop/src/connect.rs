//! Trying a connection: Test Connection and Save in the connection dialog, and Test Connection in
//! the sidebar menu. An SSH server not seen before is asked about, and the connection tried again
//! once it is trusted.

use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::{App, SharedString, Task};
use qd_core::{ConnectErrorKind, ConnectionConfig, Error, ReachedBy, Reads, ServerInfo};
use qd_engine::{
    CopyCheck, CopyError, CopySide, CopySummary, CopyWay, DocumentsHandle, Engine, KnownHosts,
    Metadata, MoreConnections, PointsHandle, Secrets, SessionHandle, SessionOptions, Side,
    TabMemory, TablesCopy, TablesExport, TablesSummary,
};
use qd_export::TableFiles;
use qd_store::{ConnectionStore, MySqlProduct, Prompt, Safety, SavedConnection, SecretError};
use rust_i18n::t;
use secrecy::SecretString;
use tokio::runtime::Handle;
use tokio::task::AbortHandle;

use crate::bridge::EngineBridge;
use crate::host_key::{HostKeyQuestions, UnknownKey};
use crate::sidebar::Connections;

/// One secret of a try.
pub enum Secret {
    None,
    Typed(SecretString),
    /// Read from the keychain first; macOS may ask whether querydo may read it.
    Saved,
}

/// The database password, and the SSH password or the passphrase of the key, of the server and of
/// the jump host in front of it.
pub struct Credentials {
    saved: Option<Box<SavedConnection>>,
    database: Secret,
    ssh: Secret,
    ssh_jump: Secret,
}

impl Credentials {
    pub fn none() -> Self {
        Self {
            saved: None,
            database: Secret::None,
            ssh: Secret::None,
            ssh_jump: Secret::None,
        }
    }

    /// What is kept for `saved`, as its tabs and its tree connect.
    pub fn saved(saved: &SavedConnection) -> Self {
        Self::new(Some(saved), Secret::Saved, Secret::Saved)
    }

    /// [`Secret::Saved`] reads what is kept for `saved`, and nothing without it. The jump
    /// host's secret is the saved one when the server's is.
    pub fn new(saved: Option<&SavedConnection>, database: Secret, ssh: Secret) -> Self {
        let ssh_jump = match ssh {
            Secret::Saved => Secret::Saved,
            Secret::None | Secret::Typed(_) => Secret::None,
        };
        Self {
            saved: saved.map(|saved| Box::new(saved.clone())),
            database,
            ssh,
            ssh_jump,
        }
    }

    /// The jump host's secret, as the connection dialog has it.
    pub fn with_jump(self, ssh_jump: Secret) -> Self {
        Self { ssh_jump, ..self }
    }
}

/// Why a connection did not open.
#[derive(Clone, Debug)]
pub struct Failure {
    /// Without a sentence around it, as [`reason`] gives it.
    pub reason: SharedString,
    /// `None` when nothing was tried, as when the keychain could not be read.
    pub error: Option<Box<Error>>,
}

impl Failure {
    fn stopped() -> Self {
        Self {
            reason: t!("connection.engine_stopped").into(),
            error: None,
        }
    }

    /// `name`: the saved connection whose SSH secret was looked for.
    fn of(error: Error, name: Option<&str>) -> Self {
        let text = match (&error, name) {
            (Error::SshSecretMissing { .. }, Some(name)) => t!(
                "connection.ssh_secret_not_saved",
                error = error,
                name = name
            )
            .to_string(),
            (
                Error::HostKeyChanged {
                    host,
                    port,
                    file,
                    line,
                    revoked,
                    ..
                },
                _,
            ) => {
                let place = place(host, *port);
                let file = home_as_tilde(file);
                if *revoked {
                    t!(
                        "connection.key_revoked",
                        place = place,
                        line = line,
                        file = file
                    )
                } else {
                    t!(
                        "connection.key_changed",
                        place = place,
                        line = line,
                        file = file
                    )
                }
                .to_string()
            }
            _ => error.to_string(),
        };
        Self {
            reason: reason(text),
            error: Some(Box::new(error)),
        }
    }
}

/// Why a read of a database without SQL found no connection, as [`whole`] words it.
pub fn whole_reason(error: &Error) -> SharedString {
    whole(Failure::of(error.clone(), None)).reason
}

/// What the driver of a database without SQL says is a whole sentence, with no words of the server
/// to keep apart.
fn whole(failure: Failure) -> Failure {
    let reason = match failure.error.as_deref() {
        Some(Error::Connect {
            kind: ConnectErrorKind::Auth | ConnectErrorKind::Other,
            message,
        }) => reason(sentences(message)),
        Some(Error::Connect { message, .. }) if message.starts_with("DNS ") => {
            reason(sentences(message))
        }
        Some(Error::PrimaryUnreachable { primary, .. }) => {
            t!("connection.primary_unreachable", primary = primary).into()
        }
        _ => failure.reason,
    };
    Failure { reason, ..failure }
}

/// Why settings were refused before connecting, as sentences with their full stop.
pub fn whole_sentence(error: &Error) -> SharedString {
    let text = match error {
        Error::InvalidConfig(message) => message.clone(),
        _ => error.to_string(),
    };
    let mut said = String::new();
    push_sentence(&mut said, &sentences(&text));
    format!("{}.", reason(said)).into()
}

/// `this server runs Qdrant 1.9.7; querydo needs 1.10 or newer` as two sentences.
fn sentences(message: &str) -> String {
    let mut parts = message.split("; ");
    let mut text = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        text.push_str(". ");
        push_sentence(&mut text, part);
    }
    text
}

/// The app's name starts a sentence in lower case.
fn push_sentence(text: &mut String, sentence: &str) {
    let mut letters = sentence.chars();
    match letters.next() {
        Some(first) if !sentence.starts_with("querydo") => {
            text.extend(first.to_uppercase());
            text.push_str(letters.as_str());
        }
        _ => text.push_str(sentence),
    }
}

pub struct Connected {
    /// As the server named itself.
    pub product: Option<MySqlProduct>,
    /// "Connected to PostgreSQL 18.1 in 23 ms."
    pub message: SharedString,
    /// That querydo is not tested with a server this old.
    pub warning: Option<SharedString>,
}

/// Opens a session, asks the server who it is, and closes the session. The SSH login is tried again
/// even while another connection is logged in there.
pub fn try_connection(
    config: ConnectionConfig,
    credentials: Credentials,
    cx: &App,
) -> Task<Result<Connected, Failure>> {
    let runtime = cx.global::<EngineBridge>().runtime();
    let options = cx.global::<EngineBridge>().engine().session_options();
    let through = config.ssh.as_ref().map(|ssh| ssh.host().to_owned());
    if config.kind.reads() != Reads::Statements {
        let opening = open_reader_on(config, credentials, SshSession::Own, cx);
        return cx.background_executor().spawn(async move {
            let (reader, elapsed) = opening.await?;
            let server = reader.server().clone();
            let warning = reader.untested().map(|oldest| untested(&server, oldest));
            let _ = runtime.spawn(async move { reader.close().await }).await;
            Ok(Connected {
                warning,
                ..connected(&server, elapsed, through.as_deref())
            })
        });
    }
    let opening = open_session_on(config, credentials, None, options, SshSession::Own, cx);
    cx.background_executor().spawn(async move {
        let (session, elapsed) = opening.await?;
        let server = session.server().clone();
        let _ = runtime.spawn(session.close()).await;
        Ok(connected(&server, elapsed, through.as_deref()))
    })
}

/// What a tab's session of a connection runs with: the safety of its environment. The tab can pick
/// another commit mode.
pub fn session_options(safety: &Safety) -> SessionOptions {
    SessionOptions {
        idle_close: safety.idle_close,
        confirm: safety.confirm,
        manual_commit: safety.manual_commit,
        idle_rollback: safety.idle_rollback,
    }
}

/// Opens a session on the engine's runtime, with the time it took. Once the session is open, the
/// secrets also open `share`, the metadata connection of the same saved connection, so the keychain
/// is read once for both.
pub fn open_session(
    config: ConnectionConfig,
    credentials: Credentials,
    share: Option<Metadata>,
    options: SessionOptions,
    cx: &App,
) -> Task<Result<(SessionHandle, Duration), Failure>> {
    open_session_on(config, credentials, share, options, SshSession::Shared, cx)
}

#[derive(Clone, Copy)]
enum SshSession {
    Shared,
    Own,
}

fn open_session_on(
    config: ConnectionConfig,
    credentials: Credentials,
    share: Option<Metadata>,
    options: SessionOptions,
    ssh: SshSession,
    cx: &App,
) -> Task<Result<(SessionHandle, Duration), Failure>> {
    let bridge = cx.global::<EngineBridge>();
    let runtime = bridge.runtime();
    let engine = bridge.engine().clone();
    let store = cx.try_global::<Connections>().map(|c| c.0.clone());
    let trust = Trust::of(cx);
    cx.background_executor().spawn(async move {
        let (secrets, name) = read_secrets(credentials, store.as_deref())?;
        let (config, secrets) = (Arc::new(config), Arc::new(secrets));
        opening(runtime, trust, name, move || {
            let (engine, config, secrets) = (engine.clone(), config.clone(), secrets.clone());
            let (share, options) = (share.clone(), options.clone());
            async move {
                let started = Instant::now();
                let session = match ssh {
                    SshSession::Shared => engine.open(&config, &secrets, options).await?,
                    SshSession::Own => engine.open_alone(&config, &secrets, options).await?,
                };
                let elapsed = started.elapsed();
                if let Some(metadata) = share.filter(|metadata| !metadata.is_connected()) {
                    tokio::spawn(async move {
                        if let Err(error) = metadata.connect(&secrets).await {
                            tracing::warn!("the metadata connection did not open: {error}");
                        }
                    });
                }
                Ok((session, elapsed))
            }
        })
        .await
    })
}

/// A read that failed for want of its connection: the next one starts with a new connection.
pub fn is_lost(error: &Error) -> bool {
    matches!(
        error,
        Error::ConnectionLost { .. } | Error::Connect { .. } | Error::Ssh { .. }
    )
}

/// A connection to a database without SQL, read through requests of its own.
#[derive(Clone)]
pub enum Reader {
    Points(PointsHandle),
    Documents(DocumentsHandle),
}

impl From<PointsHandle> for Reader {
    fn from(points: PointsHandle) -> Self {
        Self::Points(points)
    }
}

impl From<DocumentsHandle> for Reader {
    fn from(documents: DocumentsHandle) -> Self {
        Self::Documents(documents)
    }
}

impl Reader {
    pub fn server(&self) -> &ServerInfo {
        match self {
            Self::Points(points) => points.server(),
            Self::Documents(documents) => documents.server(),
        }
    }

    /// The oldest release querydo is tested with, when this server is older.
    fn untested(&self) -> Option<&'static str> {
        match self {
            Self::Points(_) => None,
            Self::Documents(documents) => documents.untested(),
        }
    }

    async fn close(self) {
        let _ = match self {
            Self::Points(points) => points.close().await,
            Self::Documents(documents) => documents.close().await,
        };
    }

    /// Drops the request under way first, since the connection closes only after it.
    pub async fn stop(self) {
        let _ = match &self {
            Self::Points(points) => points.cancel().await,
            Self::Documents(documents) => documents.cancel().await,
        };
        self.close().await
    }
}

/// Closes connections whose tab or branch is gone, without waiting for them.
pub fn close_readers(readers: impl IntoIterator<Item = impl Into<Reader>>, cx: &App) {
    for reader in readers {
        let reader: Reader = reader.into();
        drop(cx.global::<EngineBridge>().spawn(reader.stop()));
    }
}

/// A connection for reading on its way, and how long it takes.
pub type Opening<H = PointsHandle> = Task<Result<(H, Duration), Failure>>;

/// Opens a connection of a tab to a database that keeps points, with the time it took.
pub fn open_points(saved: &SavedConnection, cx: &App) -> Opening {
    let credentials = Credentials::saved(saved);
    open_on(
        saved.config.clone(),
        credentials,
        cx,
        |engine, config, secrets| async move { engine.open_points(&config, &secrets).await },
    )
}

/// The same for a database that keeps documents. What it reads counts toward `memory`, with the
/// other connection of the tab.
pub fn open_documents(
    saved: &SavedConnection,
    memory: TabMemory,
    cx: &App,
) -> Opening<DocumentsHandle> {
    let credentials = Credentials::saved(saved);
    open_on(
        saved.config.clone(),
        credentials,
        cx,
        move |engine, config, secrets| {
            let memory = memory.clone();
            async move { engine.open_documents_in(&config, &secrets, memory).await }
        },
    )
}

/// The same for the tree, whatever the database keeps.
pub fn open_reader(saved: &SavedConnection, cx: &App) -> Opening<Reader> {
    let credentials = Credentials::saved(saved);
    open_reader_on(saved.config.clone(), credentials, SshSession::Shared, cx)
}

fn open_reader_on(
    config: ConnectionConfig,
    credentials: Credentials,
    ssh: SshSession,
    cx: &App,
) -> Opening<Reader> {
    open_on(
        config,
        credentials,
        cx,
        move |engine, config, secrets| async move {
            Ok(match (config.kind.reads(), ssh) {
                (Reads::Documents, SshSession::Shared) => {
                    engine.open_documents(&config, &secrets).await?.into()
                }
                (Reads::Documents, SshSession::Own) => {
                    engine.open_documents_alone(&config, &secrets).await?.into()
                }
                (Reads::Points | Reads::Statements, SshSession::Shared) => {
                    engine.open_points(&config, &secrets).await?.into()
                }
                (Reads::Points | Reads::Statements, SshSession::Own) => {
                    engine.open_points_alone(&config, &secrets).await?.into()
                }
            })
        },
    )
}

fn open_on<H, F>(
    config: ConnectionConfig,
    credentials: Credentials,
    cx: &App,
    open: impl Fn(Arc<Engine>, Arc<ConnectionConfig>, Arc<Secrets>) -> F + Send + Sync + 'static,
) -> Opening<H>
where
    H: Send + 'static,
    F: Future<Output = Result<H, Error>> + Send + 'static,
{
    let bridge = cx.global::<EngineBridge>();
    let runtime = bridge.runtime();
    let engine = bridge.engine().clone();
    let store = cx.try_global::<Connections>().map(|c| c.0.clone());
    let trust = Trust::of(cx);
    cx.background_executor().spawn(async move {
        let (secrets, name) = read_secrets(credentials, store.as_deref())?;
        let (config, secrets) = (Arc::new(config), Arc::new(secrets));
        opening(runtime, trust, name, move || {
            let reading = open(engine.clone(), config.clone(), secrets.clone());
            async move {
                let started = Instant::now();
                Ok((reading.await?, started.elapsed()))
            }
        })
        .await
        .map_err(whole)
    })
}

/// Tables of an export read at once, each on a connection of its own.
const EXPORT_CONNECTIONS: usize = 4;

/// Exports the tables of `export` from `saved`, on connections only it uses.
pub fn export_tables(
    saved: &SavedConnection,
    export: TablesExport,
    outputs: Arc<TableFiles>,
    cx: &App,
) -> Task<Result<TablesSummary, Failure>> {
    let bridge = cx.global::<EngineBridge>();
    let runtime = bridge.runtime();
    let engine = bridge.engine().clone();
    // A connection with no table left waits for the others.
    let options = SessionOptions {
        idle_close: None,
        ..engine.session_options()
    };
    let store = cx.try_global::<Connections>().map(|c| c.0.clone());
    let trust = Trust::of(cx);
    let (config, credentials) = (saved.config.clone(), Credentials::saved(saved));
    cx.background_executor().spawn(async move {
        let (secrets, name) = read_secrets(credentials, store.as_deref())?;
        let (config, secrets) = (Arc::new(config), Arc::new(secrets));
        let session = opening(runtime.clone(), trust, name, || {
            let (engine, config, secrets) = (engine.clone(), config.clone(), secrets.clone());
            let options = options.clone();
            async move { engine.open(&config, &secrets, options).await }
        })
        .await?;
        let exporting = runtime.spawn(async move {
            let more = MoreConnections {
                config: &config,
                secrets: &secrets,
                options: &options,
                total: EXPORT_CONNECTIONS,
            };
            let more = (!in_memory(&config)).then_some(more);
            let summary = engine.export_tables(&export, &session, more, outputs).await;
            let _ = session.close().await;
            summary
        });
        exporting.await.map_err(|_| Failure::stopped())
    })
}

/// Why the check of Copy Tables found nothing to copy: the connection it is about, when it is about
/// one, and the words, without a sentence around them.
#[derive(Clone, Debug)]
pub struct CheckFailure {
    pub side: Option<Side>,
    /// The connection did not open, rather than a read failing.
    pub connect: bool,
    pub reason: SharedString,
}

/// The check of Copy Tables, on connections of its own. Each side's secrets are read as a tab's
/// first run reads them, and an SSH server not seen before is asked about.
pub fn check_copy(
    from: (&SavedConnection, String),
    to: (&SavedConnection, String),
    refused: Option<String>,
    cx: &App,
) -> Task<Result<CopyCheck, CheckFailure>> {
    let bridge = cx.global::<EngineBridge>();
    let (runtime, engine) = (bridge.runtime(), bridge.engine().clone());
    let store = cx.try_global::<Connections>().map(|c| c.0.clone());
    let trust = Trust::of(cx);
    let same = from.0.id == to.0.id;
    let (from_config, to_config) = (
        Arc::new(from.0.config.clone()),
        Arc::new(to.0.config.clone()),
    );
    let (from_credentials, to_credentials) = (Credentials::saved(from.0), Credentials::saved(to.0));
    let (namespace, into) = (Arc::new(from.1), Arc::new(to.1));
    cx.background_executor().spawn(async move {
        let failed = |side, failure: Failure| CheckFailure {
            side: Some(side),
            connect: true,
            reason: failure.reason,
        };
        let (from_secrets, from_name) = read_secrets(from_credentials, store.as_deref())
            .map_err(|failure| failed(Side::From, failure))?;
        let (to_secrets, to_name) = match same {
            true => (from_secrets.clone(), from_name.clone()),
            false => read_secrets(to_credentials, store.as_deref())
                .map_err(|failure| failed(Side::To, failure))?,
        };
        let secrets = Arc::new((from_secrets, to_secrets));
        let refused = Arc::new(refused);
        let mut asked = false;
        loop {
            let (engine, secrets, refused) = (engine.clone(), secrets.clone(), refused.clone());
            let (from_config, to_config) = (from_config.clone(), to_config.clone());
            let (namespace, into) = (namespace.clone(), into.clone());
            let checked = runtime
                .spawn(async move {
                    let way = CopyWay {
                        from: CopySide {
                            config: &from_config,
                            secrets: &secrets.0,
                            namespace: &namespace,
                        },
                        to: CopySide {
                            config: &to_config,
                            secrets: &secrets.1,
                            namespace: &into,
                        },
                        refused: refused.as_deref(),
                    };
                    engine.check_copy(way).await
                })
                .await;
            let error = match checked {
                Ok(Ok(check)) => return Ok(check),
                Ok(Err(error)) => error,
                Err(_) => {
                    return Err(CheckFailure {
                        side: None,
                        connect: false,
                        reason: Failure::stopped().reason,
                    });
                }
            };
            let CopyError::Connect { side, error } = error else {
                return Err(CheckFailure {
                    side: error.side(),
                    connect: false,
                    reason: reason(error.to_string()),
                });
            };
            if !asked
                && trust
                    .ask(&error)
                    .await
                    .map_err(|failure| failed(side, failure))?
            {
                asked = true;
                continue;
            }
            let name = match side {
                Side::From => from_name.as_deref(),
                Side::To => to_name.as_deref(),
            };
            return Err(failed(side, Failure::of(error, name)));
        }
    })
}

/// Runs the copy the check planned: the check read the secrets and trusted the servers.
/// `None` when the engine stopped.
pub fn copy_tables(copy: TablesCopy, cx: &App) -> Task<Option<CopySummary>> {
    let bridge = cx.global::<EngineBridge>();
    let (runtime, engine) = (bridge.runtime(), bridge.engine().clone());
    cx.background_executor().spawn(async move {
        runtime
            .spawn(async move { engine.copy_tables(&copy).await })
            .await
            .ok()
    })
}

/// An SQLite database in memory: every connection has its own.
pub fn in_memory(config: &ConnectionConfig) -> bool {
    config.kind.reach().reached_by == ReachedBy::File
        && config.path.as_deref() == Some(Path::new(":memory:"))
}

/// Opens the metadata connection of `saved` unless it is open, reading the secrets from the
/// keychain first, as a tab's first run does.
pub fn connect_metadata(
    saved: SavedConnection,
    metadata: Metadata,
    cx: &App,
) -> Task<Result<(), Failure>> {
    let runtime = cx.global::<EngineBridge>().runtime();
    let store = cx.try_global::<Connections>().map(|c| c.0.clone());
    let trust = Trust::of(cx);
    cx.background_executor().spawn(async move {
        if metadata.is_connected() {
            return Ok(());
        }
        let (secrets, name) = read_secrets(Credentials::saved(&saved), store.as_deref())?;
        let secrets = Arc::new(secrets);
        opening(runtime, trust, name, move || {
            let (metadata, secrets) = (metadata.clone(), secrets.clone());
            async move { metadata.connect(&secrets).await }
        })
        .await
    })
}

/// Runs `open` on the engine's runtime, and once more after the user trusts an SSH server not
/// seen before. `name`: as for [`Failure::of`].
async fn opening<T, F, Fut>(
    runtime: Handle,
    trust: Trust,
    name: Option<String>,
    mut open: F,
) -> Result<T, Failure>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, Error>> + Send + 'static,
    T: Send + 'static,
{
    // One question for each SSH server on the way.
    let mut asked = Vec::new();
    loop {
        let running = runtime.spawn(open());
        let _stop = StopOnDrop(running.abort_handle());
        let error = match running.await {
            Ok(Ok(opened)) => return Ok(opened),
            Ok(Err(error)) => error,
            Err(_) => return Err(Failure::stopped()),
        };
        let server = match &error {
            Error::HostKeyUnknown { host, port, .. } => Some((host.clone(), *port)),
            _ => None,
        };
        if let Some(server) = server
            && !asked.contains(&server)
            && trust.ask(&error).await?
        {
            asked.push(server);
            continue;
        }
        return Err(Failure::of(error, name.as_deref()));
    }
}

/// Dropping a `JoinHandle` leaves its task running: a connection given up would stay until the
/// server answers it, or for good.
struct StopOnDrop(AbortHandle);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The question about a new host key, and where a trusted key goes.
#[derive(Clone)]
struct Trust {
    questions: Option<HostKeyQuestions>,
    known_hosts: Option<KnownHosts>,
}

impl Trust {
    fn of(cx: &App) -> Self {
        Self {
            questions: cx.try_global::<HostKeyQuestions>().cloned(),
            known_hosts: cx.global::<EngineBridge>().known_hosts().cloned(),
        }
    }

    /// `Ok(true)`: the key is saved, connect again. `Ok(false)`: not a key to ask about, or
    /// nobody to ask.
    async fn ask(&self, error: &Error) -> Result<bool, Failure> {
        let (
            Some(questions),
            Some(known_hosts),
            Error::HostKeyUnknown {
                host,
                port,
                through,
                key_type,
                fingerprint,
                key,
            },
        ) = (&self.questions, &self.known_hosts, error)
        else {
            return Ok(false);
        };
        let unknown = UnknownKey {
            host: host.clone(),
            port: *port,
            through: through.as_deref().map(str::to_owned),
            key_type: key_type.clone(),
            fingerprint: fingerprint.clone(),
            key: key.to_string(),
        };
        match questions.ask(unknown).await {
            None => Ok(false),
            Some(false) => Err(Failure {
                reason: t!("connection.key_not_trusted").into(),
                error: Some(Box::new(error.clone())),
            }),
            Some(true) => match known_hosts.trust(host, *port, key) {
                Ok(()) => Ok(true),
                Err(error) => Err(Failure::of(error, None)),
            },
        }
    }
}

/// On a background thread: macOS may hold it while it asks about the keychain. The name is the
/// saved connection's when its SSH secret was looked for.
fn read_secrets(
    credentials: Credentials,
    store: Option<&ConnectionStore>,
) -> Result<(Secrets, Option<String>), Failure> {
    type Read =
        fn(&ConnectionStore, &SavedConnection, Prompt) -> Result<Option<SecretString>, SecretError>;
    let Credentials {
        saved,
        database,
        ssh,
        ssh_jump,
    } = credentials;
    let saved = saved.as_deref();
    let read = |secret: Secret, read: Read, unreadable: fn(&SecretError) -> String| match secret {
        Secret::None => Ok(None),
        Secret::Typed(secret) => Ok(Some(secret)),
        Secret::Saved => match (store, saved) {
            (Some(store), Some(saved)) => {
                read(store, saved, Prompt::Allowed).map_err(|error| Failure {
                    reason: reason(unreadable(&error)),
                    error: None,
                })
            }
            _ => Ok(None),
        },
    };
    let name = match (&ssh, &ssh_jump, saved) {
        (Secret::Saved, _, Some(saved)) | (_, Secret::Saved, Some(saved)) => {
            Some(saved.name.clone())
        }
        _ => None,
    };
    let unreadable =
        |error: &SecretError| t!("connection.ssh_secret_unreadable", error = error).to_string();
    let secrets = Secrets {
        database: read(database, ConnectionStore::password, |error| {
            t!("connection.password_unreadable", error = error).to_string()
        })?,
        ssh: read(ssh, ConnectionStore::ssh_secret, unreadable)?,
        ssh_jump: read(ssh_jump, ConnectionStore::ssh_jump_secret, unreadable)?,
    };
    Ok((secrets, name))
}

fn connected(server: &ServerInfo, elapsed: Duration, through: Option<&str>) -> Connected {
    let (product, version, ms) = (
        &server.product,
        short_version(&server.version),
        elapsed.as_millis(),
    );
    let mut message = match through {
        None => t!(
            "connection.connected",
            product = product,
            version = version,
            ms = ms
        ),
        Some(ssh) => t!(
            "connection.connected_through",
            product = product,
            version = version,
            ssh = ssh,
            ms = ms
        ),
    }
    .to_string();
    if let Some(tls) = &server.tls {
        let tls = if tls.verified {
            t!("connection.tls_verified", version = tls.version)
        } else {
            t!("connection.tls_not_checked", version = tls.version)
        };
        message = format!("{message} {tls}");
    }
    Connected {
        product: MySqlProduct::from_server(server),
        message: message.into(),
        warning: None,
    }
}

/// `oldest`: the oldest release querydo is tested with, newer than `server`.
pub fn untested(server: &ServerInfo, oldest: &str) -> SharedString {
    let release: Vec<&str> = short_version(&server.version).split('.').take(2).collect();
    t!(
        "connection.untested",
        product = server.product,
        oldest = oldest,
        version = release.join(".")
    )
    .into()
}

/// `host:port`, with an IPv6 address in brackets.
pub fn place(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Where a server without databases of its own is, for the status bar.
pub fn place_of(config: &ConnectionConfig) -> String {
    let host = config.host.as_deref().unwrap_or_default();
    match config.port.or(config.kind.reach().default_port) {
        Some(port) => place(host, port),
        None => host.to_owned(),
    }
}

/// `~/.ssh/known_hosts`, as people write it.
pub fn home_as_tilde(path: &Path) -> String {
    match std::env::home_dir().and_then(|home| path.strip_prefix(home).ok().map(Path::to_owned)) {
        Some(rest) if !rest.as_os_str().is_empty() => format!("~/{}", rest.display()),
        _ => path.display().to_string(),
    }
}

/// The messages put the reason inside a sentence with its own full stop.
pub fn reason(text: impl AsRef<str>) -> SharedString {
    text.as_ref().trim().trim_end_matches('.').to_owned().into()
}

/// `11.8.3-MariaDB-ubu2404` and `18.1 (Debian 18.1-1.pgdg13+1)` name a build; people know the
/// number.
pub fn short_version(version: &str) -> &str {
    let end = version
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(version.len());
    match version[..end].trim_end_matches('.') {
        "" => version,
        number => number,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use qd_core::{SshHop, SshSecret, TlsInfo};

    use super::*;

    #[test]
    fn the_version_is_the_number() {
        for (reported, shown) in [
            ("11.8.3-MariaDB-ubu2404", "11.8.3"),
            ("18.1 (Debian 18.1-1.pgdg13+1)", "18.1"),
            ("8.4.7", "8.4.7"),
            ("3.50.4", "3.50.4"),
            ("devel", "devel"),
            ("", ""),
        ] {
            assert_eq!(short_version(reported), shown);
        }
    }

    #[test]
    fn the_message_names_the_server() {
        let server = ServerInfo {
            product: "MariaDB".to_owned(),
            version: "11.8.3-MariaDB-ubu2404".to_owned(),
            tls: None,
        };
        let connected = connected(&server, Duration::from_millis(23), None);
        assert_eq!(connected.product, Some(MySqlProduct::MariaDb));
        assert_eq!(connected.message, "Connected to MariaDB 11.8.3 in 23 ms.");
        assert_eq!(
            reason("authentication failed: no password.\n"),
            "authentication failed: no password"
        );
    }

    #[test]
    fn the_words_of_a_driver_without_sql_stand_alone() {
        let said = |kind, message: &str| {
            let error = Error::Connect {
                kind,
                message: message.to_owned(),
            };
            let reason = whole(Failure::of(error, None)).reason;
            t!("connection.not_connected", reason = reason).into_owned()
        };
        use ConnectErrorKind::{Auth, Network, Other};
        for (kind, message, shown) in [
            (
                Auth,
                "Qdrant did not accept the API key",
                "Could not connect: Qdrant did not accept the API key.",
            ),
            (
                Auth,
                "this server needs an API key",
                "Could not connect: this server needs an API key.",
            ),
            (
                Other,
                "the server does not speak plain HTTP on this port; it may need TLS",
                "Could not connect: the server does not speak plain HTTP on this port. It may need \
                 TLS.",
            ),
            (
                Other,
                "6334 is the gRPC port of Qdrant; querydo uses the HTTP port, usually 6333",
                "Could not connect: 6334 is the gRPC port of Qdrant. querydo uses the HTTP port, \
                 usually 6333.",
            ),
            (
                Other,
                "this server runs Qdrant 1.9.7; querydo needs 1.10 or newer",
                "Could not connect: this server runs Qdrant 1.9.7. querydo needs 1.10 or newer.",
            ),
            (
                Network,
                "connection refused",
                "Could not connect: network error: connection refused.",
            ),
        ] {
            assert_eq!(said(kind, message), shown);
        }
        assert_eq!(sentences(""), "");
        assert_eq!(sentences("a; "), "a. ");
    }

    /// Through which SSH server, and whether the certificate was checked.
    #[test]
    fn the_message_names_the_ssh_server_and_the_tls() {
        let server = |verified| ServerInfo {
            product: "PostgreSQL".to_owned(),
            version: "18.7".to_owned(),
            tls: Some(TlsInfo {
                version: "TLS 1.3".to_owned(),
                cipher: "TLS13_AES_256_GCM_SHA384".to_owned(),
                verified,
            }),
        };
        let elapsed = Duration::from_millis(184);
        assert_eq!(
            connected(&server(true), elapsed, Some("bastion.example.com")).message,
            "Connected to PostgreSQL 18.7 through bastion.example.com in 184 ms. TLS 1.3, \
             certificate verified."
        );
        assert_eq!(
            connected(&server(false), elapsed, None).message,
            "Connected to PostgreSQL 18.7 in 184 ms. TLS 1.3, certificate not checked."
        );
    }

    #[test]
    fn reasons_of_ssh_errors() {
        let missing = Error::SshSecretMissing {
            hop: SshHop::Last,
            secret: SshSecret::Passphrase {
                key: PathBuf::from("~/.ssh/id_ed25519"),
            },
        };
        assert_eq!(
            Failure::of(missing.clone(), Some("orders-prod")).reason,
            "ssh: the key ~/.ssh/id_ed25519 needs a passphrase, and none is saved for orders-prod"
        );
        assert_eq!(
            Failure::of(missing, None).reason,
            "ssh: the key ~/.ssh/id_ed25519 needs a passphrase"
        );

        let home = std::env::home_dir().unwrap();
        let changed = |revoked, file: PathBuf| Error::HostKeyChanged {
            host: "bastion.example.com".into(),
            port: 22,
            key_type: "ED25519".into(),
            fingerprint: "SHA256:x".into(),
            file,
            line: 14,
            revoked,
        };
        assert_eq!(
            Failure::of(changed(false, home.join(".ssh/known_hosts")), None).reason,
            "ssh: the key of bastion.example.com:22 changed. The saved key is on line 14 of \
             ~/.ssh/known_hosts"
        );
        assert_eq!(
            Failure::of(changed(true, PathBuf::from("/etc/ssh/known_hosts")), None).reason,
            "ssh: the key of bastion.example.com:22 is revoked on line 14 of /etc/ssh/known_hosts"
        );
        assert_eq!(place("::1", 2222), "[::1]:2222");
        assert_eq!(home_as_tilde(&home), home.display().to_string());
    }

    #[test]
    fn a_warning_names_the_release_and_not_the_build() {
        let server = |version: &str| ServerInfo {
            product: "MongoDB".into(),
            version: version.into(),
            tls: None,
        };
        for (version, short) in [("6.0.28", "6.0"), ("6.0", "6.0"), ("5.0.33-rc1", "5.0")] {
            assert_eq!(
                untested(&server(version), "7.0"),
                format!(
                    "querydo is tested with MongoDB 7.0 and newer. Reading from {short} should \
                     work, but it is not in the tests."
                )
            );
        }
    }

    #[test]
    fn the_words_of_a_driver_without_sql_are_whole_sentences() {
        let said = |error: Error| whole_reason(&error).to_string();
        let connect = |kind, message: &str| Error::Connect {
            kind,
            message: message.into(),
        };
        assert_eq!(
            said(connect(
                ConnectErrorKind::Network,
                "DNS has no servers for db.example.com; check the host name"
            )),
            "DNS has no servers for db.example.com. Check the host name"
        );
        assert_eq!(
            said(connect(
                ConnectErrorKind::Network,
                "cannot reach db1:27017: refused"
            )),
            "network error: cannot reach db1:27017: refused"
        );
        assert_eq!(
            said(Error::PrimaryUnreachable {
                primary: "db2.internal:27017".into(),
                reason: "no address found".into(),
            }),
            "the server named db2.internal:27017 as the primary, and that address cannot be \
             reached from here"
        );
        assert_eq!(
            whole_sentence(&Error::InvalidConfig(
                "option `tls` takes true or false".into()
            )),
            "Option `tls` takes true or false."
        );
    }
}
