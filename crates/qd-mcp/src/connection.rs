//! One connection the user named: opened when first used, closed when idle, its password read once.
//! Every error here is a text for the agent to pass on: who has to do what, and never a question
//! for the password.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use qd_core::{ConnectErrorKind, Database, DbKind, Error, Login, Reads, SshStage};
use qd_engine::{Engine, Metadata, MetadataOptions, PointsHandle, Secrets};
use qd_store::{
    ConnectionId, ConnectionStore, KEYCHAIN_NAME, KEYCHAIN_WORD, PasswordStorage, Prompt,
    SavedConnection, SecretError, StoreError,
};
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::time::{sleep, timeout};

use crate::documents::Documents;
use crate::text::{one_line, one_line_of, shell_word};

/// A connection nobody asks for this long is closed.
pub const IDLE_CLOSE: Duration = Duration::from_secs(10 * 60);
/// How long a call waits for the user to answer the keychain; the read goes on after it.
pub const KEYCHAIN_WAIT: Duration = Duration::from_secs(5);
/// Structure older than this is read again: the agent may have changed it with another tool.
pub const MAX_AGE: Duration = Duration::from_secs(30);

pub struct Connection {
    /// As the user gave it; the saved name may differ in case.
    given: String,
    engine: Arc<Engine>,
    store: Arc<ConnectionStore>,
    /// Of the saved connection, once it was read.
    database: Mutex<Option<Database>>,
    reading: Mutex<Option<Reading>>,
    open: tokio::sync::Mutex<Option<Link>>,
    uses: Mutex<Uses>,
}

/// The secrets of one saved connection, read or being read. Kept until the server stops, so a
/// connection opens again without the keychain, and so a user who said no is not asked again.
struct Reading {
    of: (ConnectionId, [PasswordStorage; 3]),
    answer: watch::Receiver<Option<Result<Secrets, SecretError>>>,
}

#[derive(Default)]
struct Uses {
    now: usize,
    ever: u64,
}

#[derive(Clone)]
pub enum Link {
    Sql { kind: DbKind, metadata: Metadata },
    Points(PointsHandle),
    Documents(Documents),
}

impl Link {
    /// A lost metadata connection stays lost; the other drivers connect again by themselves.
    fn is_live(&self) -> bool {
        match self {
            Self::Sql { metadata, .. } => metadata.is_connected(),
            Self::Points(_) | Self::Documents(_) => true,
        }
    }

    async fn close(self) {
        let _ = match self {
            Self::Sql { metadata, .. } => metadata.close().await,
            Self::Points(handle) => handle.close().await,
            Self::Documents(documents) => documents.handle.close().await,
        };
    }
}

/// A connection in use: it is not idle as long as one of these lives.
pub struct Used {
    connection: Arc<Connection>,
}

impl Used {
    fn start(connection: &Arc<Connection>) -> Self {
        let mut uses = connection.uses.lock().unwrap();
        uses.now += 1;
        uses.ever += 1;
        Self {
            connection: Arc::clone(connection),
        }
    }
}

impl Drop for Used {
    fn drop(&mut self) {
        let last = {
            let mut uses = self.connection.uses.lock().unwrap();
            uses.now -= 1;
            (uses.now == 0).then_some(uses.ever)
        };
        if let (Some(last), Ok(runtime)) = (last, Handle::try_current()) {
            let connection = Arc::downgrade(&self.connection);
            runtime.spawn(async move {
                sleep(IDLE_CLOSE).await;
                if let Some(connection) = connection.upgrade() {
                    connection.close_unused_since(last).await;
                }
            });
        }
    }
}

impl Connection {
    pub fn new(given: String, engine: Arc<Engine>, store: Arc<ConnectionStore>) -> Self {
        Self {
            given,
            engine,
            store,
            database: Mutex::default(),
            reading: Mutex::default(),
            open: tokio::sync::Mutex::default(),
            uses: Mutex::default(),
        }
    }

    pub fn given(&self) -> &str {
        &self.given
    }

    /// `None` until the saved connection was read once.
    pub fn database(&self) -> Option<Database> {
        *self.database.lock().unwrap()
    }

    /// The saved connection as the file has it now, and the name of its environment. Read each
    /// time: the user may be mending it. Never opens it, nor the keychain.
    pub async fn saved(&self) -> Result<(SavedConnection, Option<String>), String> {
        let (store, given) = (Arc::clone(&self.store), self.given.clone());
        let read = tokio::task::spawn_blocking(move || {
            let saved = store.find(&given)?;
            let listing = store.list()?;
            let environment = listing.environment_of(&saved);
            let environment = environment.map(|environment| environment.name.clone());
            Ok::<_, StoreError>((saved, environment))
        });
        let read = read.await.expect("the store does not panic");
        let (saved, environment) = read.map_err(|error| match error {
            StoreError::NotFound(_) => format!(
                "querydo has no saved connection named `{0}`. Ask the user to check the --conn \
                 names of this MCP server.",
                one_line(&self.given)
            ),
            error => one_line_of(&error.to_string(), 600),
        })?;
        *self.database.lock().unwrap() = Some(saved.config.kind);
        Ok((saved, environment))
    }

    /// The open connection, or a new one.
    pub async fn link(self: &Arc<Self>) -> Result<(Link, Used), String> {
        // Before the lock below, so that the idle close sees this use or this use sees it.
        let used = Used::start(self);
        if let Some(link) = self.live().await {
            return Ok((link, used));
        }
        let (saved, _) = self.saved().await?;
        if !self.engine.has_driver(saved.config.kind) {
            return Err(format!(
                "this build of querydo has no driver for {}",
                saved.config.kind.name()
            ));
        }
        // Not under the lock: calls that wait for the user wait together.
        let secrets = self.secrets(&saved).await?;
        let mut open = self.open.lock().await;
        if let Some(link) = open.as_ref().filter(|link| link.is_live()) {
            return Ok((link.clone(), used));
        }
        let link = self.connect(&saved, &secrets).await.map_err(|error| {
            if may_be_the_secret(&error) {
                self.forget_secrets();
            }
            explained(&error, &saved, &secrets)
        })?;
        *open = Some(link.clone());
        Ok((link, used))
    }

    async fn live(&self) -> Option<Link> {
        let open = self.open.lock().await;
        open.as_ref().filter(|link| link.is_live()).cloned()
    }

    async fn connect(&self, saved: &SavedConnection, secrets: &Secrets) -> Result<Link, Error> {
        let database = saved.config.kind;
        let Some(kind) = database.sql() else {
            if database.reads() == Reads::Documents {
                return Ok(Link::Documents(Documents {
                    handle: self.engine.open_documents(&saved.config, secrets).await?,
                    default: saved.config.database.clone(),
                    own: database.own_databases(),
                }));
            }
            let points = self.engine.open_points(&saved.config, secrets).await?;
            return Ok(Link::Points(points));
        };
        let options = MetadataOptions {
            max_age: Some(MAX_AGE),
            cancel_unwanted: true,
        };
        let metadata = self.engine.metadata_with(&saved.config, options);
        metadata.connect(secrets).await?;
        Ok(Link::Sql { kind, metadata })
    }

    /// From the keychain only: a password in the environment would sit in the client's
    /// configuration, and one for every connection is wrong.
    async fn secrets(&self, saved: &SavedConnection) -> Result<Secrets, String> {
        let kept = [saved.password, saved.ssh_secret, saved.ssh_jump_secret];
        if kept == [PasswordStorage::None; 3] {
            return Ok(Secrets::default());
        }
        let mut answer = self.reading(saved, kept);
        let read = match timeout(KEYCHAIN_WAIT, answer.wait_for(Option::is_some)).await {
            Ok(Ok(read)) => read.clone(),
            Ok(Err(_)) => None,
            Err(_) => {
                return Err(format!(
                    "The {KEYCHAIN_NAME} is asking the user whether querydo may read the {} of \
                     `{}`. Ask the user to choose Always Allow in that dialog, then call again.",
                    secret_word(saved.config.kind),
                    saved.name
                ));
            }
        };
        let secrets = match read {
            Some(Ok(secrets)) => secrets,
            Some(Err(error)) => {
                return Err(format!(
                    "querydo may not read the {} of `{}` from the {KEYCHAIN_WORD}: {}. It does \
                     not ask again until this MCP server restarts. Ask the user to restart it \
                     and to choose Always Allow.",
                    secret_word(saved.config.kind),
                    saved.name,
                    one_line(&error.to_string())
                ));
            }
            None => return Err(format!("reading the {KEYCHAIN_WORD} failed; call again")),
        };
        let found = [&secrets.database, &secrets.ssh, &secrets.ssh_jump];
        let missing = |(kept, found): (PasswordStorage, &Option<_>)| {
            kept == PasswordStorage::Keychain && found.is_none()
        };
        if kept.into_iter().zip(found).any(missing) {
            self.forget_secrets();
        }
        Ok(secrets)
    }

    /// The read under way or done, or a new one. On a thread of its own: it waits as long as
    /// the user does, and must hold neither a call nor the end of the runtime.
    fn reading(
        &self,
        saved: &SavedConnection,
        kept: [PasswordStorage; 3],
    ) -> watch::Receiver<Option<Result<Secrets, SecretError>>> {
        let of = (saved.id, kept);
        let mut reading = self.reading.lock().unwrap();
        if let Some(reading) = reading.as_ref().filter(|reading| reading.of == of) {
            return reading.answer.clone();
        }
        let (reply, answer) = watch::channel(None);
        let (store, saved) = (Arc::clone(&self.store), saved.clone());
        std::thread::spawn(move || {
            let read = || {
                Ok(Secrets {
                    database: store.password(&saved, Prompt::Allowed)?,
                    ssh: store.ssh_secret(&saved, Prompt::Allowed)?,
                    ssh_jump: store.ssh_jump_secret(&saved, Prompt::Allowed)?,
                })
            };
            let _ = reply.send(Some(read()));
        });
        *reading = Some(Reading {
            of,
            answer: answer.clone(),
        });
        answer
    }

    /// The next call reads the keychain again: the user may have saved another password.
    fn forget_secrets(&self) {
        *self.reading.lock().unwrap() = None;
    }

    async fn close_unused_since(&self, last: u64) {
        let mut open = self.open.lock().await;
        if self.uses.lock().unwrap().ever == last
            && let Some(link) = open.take()
        {
            link.close().await;
        }
    }

    pub async fn close(&self) {
        let link = self.open.lock().await.take();
        if let Some(link) = link {
            link.close().await;
        }
    }
}

/// The next call may find a better secret in the keychain. MySQL does not always say that the
/// password is wrong, so only a server out of reach leaves no doubt.
fn may_be_the_secret(error: &Error) -> bool {
    matches!(
        error,
        Error::Connect {
            kind: ConnectErrorKind::Auth | ConnectErrorKind::Other,
            ..
        } | Error::Ssh {
            stage: SshStage::Auth,
            ..
        }
    )
}

fn secret_word(database: Database) -> &'static str {
    match database.reach().login {
        Login::ApiKey => "API key",
        _ => "password",
    }
}

fn explained(error: &Error, saved: &SavedConnection, secrets: &Secrets) -> String {
    let (name, word) = (&saved.name, secret_word(saved.config.kind));
    let save = format!(
        "in the querydo app, or with `qd conn edit {} --password`. Never ask for it in this \
         conversation.",
        shell_word(name)
    );
    let hint = match error {
        Error::Connect {
            kind: ConnectErrorKind::Auth,
            ..
        } => Some(if secrets.database.is_some() {
            format!("The server refused the saved {word}. Ask the user to save a new one {save}")
        } else if saved.password == PasswordStorage::Keychain {
            format!(
                "The {word} of `{name}` is missing from the {KEYCHAIN_WORD}. Ask the user to save \
                 it again {save}"
            )
        } else {
            format!("`{name}` has no saved {word}. Ask the user to save one {save}")
        }),
        Error::HostKeyUnknown { .. } => Some(format!(
            "querydo does not trust a new SSH host by itself. Ask the user to open `{name}` once \
             in the querydo app, or to run `qd schema --conn {}` in a terminal, and to check the \
             fingerprint there.",
            shell_word(name)
        )),
        Error::SshSecretMissing { .. }
        | Error::Ssh {
            stage: SshStage::Auth,
            ..
        } => Some(
            "Ask the user to check the SSH login of the connection in the querydo app. Never ask \
             for a password in this conversation."
                .to_owned(),
        ),
        _ => None,
    };
    let message = one_line_of(&error.to_string(), 600);
    let sentence = format!("cannot open `{name}`: {message}");
    match hint {
        Some(hint) => format!("{sentence}\n{hint}"),
        None => sentence,
    }
}
