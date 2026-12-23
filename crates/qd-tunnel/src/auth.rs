//! Logging in to one SSH server: the way the connection's fields name, or the keys and the password
//! `ssh` would try for a name in `~/.ssh/config`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use qd_core::{Error, Result, SshAuth, SshHop, SshSecret, SshStage};
use russh::client::{AuthResult, Handle, KeyboardInteractiveAuthResponse};
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::AgentClient;
use russh::keys::{Algorithm, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey};
use russh::{MethodKind, MethodSet};
use secrecy::{ExposeSecret, SecretString};
use tokio::net::UnixStream;

use crate::known_hosts::io_text;
use crate::route::{ConfigAgent, ConfigLogin, Login, Place};
use crate::session::Client;
use crate::tunnel::{TunnelOptions, ssh_error};

type Agent = AgentClient<UnixStream>;

pub(crate) async fn log_in(
    handle: &mut Handle<Client>,
    place: Place<'_>,
    secret: Option<&SecretString>,
    options: &TunnelOptions,
) -> Result<()> {
    match &place.hop().login {
        Login::Fields(auth) => by_fields(handle, place, auth, secret, options).await,
        Login::Config(login) => by_config(handle, place, login, secret, options).await,
    }
}

async fn by_fields(
    handle: &mut Handle<Client>,
    place: Place<'_>,
    auth: &SshAuth,
    secret: Option<&SecretString>,
    options: &TunnelOptions,
) -> Result<()> {
    let user = &place.hop().user;
    let failed = |why: String| auth_error(place, place.login_failed(why));
    match auth {
        SshAuth::Password => {
            let Some(secret) = secret else {
                return Err(password_missing(place));
            };
            by_password(handle, user, secret).await.map_err(failed)
        }
        SshAuth::Key { path } => {
            let key = read_key(place, path, secret)?;
            match with_key(handle, user, key).await.map_err(failed)? {
                AuthResult::Success => Ok(()),
                AuthResult::Failure { .. } => Err(failed(format!(
                    "tried the key {}; the server did not accept it",
                    path.display()
                ))),
            }
        }
        SshAuth::Agent => {
            let socket = default_agent(options)
                .ok_or_else(|| failed("no SSH agent: SSH_AUTH_SOCK is not set".to_owned()))?;
            let (mut agent, keys) = agent_keys(&socket).await.map_err(failed)?;
            if keys.is_empty() {
                return Err(failed("the SSH agent has no keys".to_owned()));
            }
            for key in &keys {
                let result = with_agent(handle, user, key, &mut agent).await;
                if let Ok(AuthResult::Success) = result {
                    return Ok(());
                }
            }
            Err(failed(match keys.len() {
                1 => "tried the key of the SSH agent; the server did not accept it".to_owned(),
                n => format!("tried the {n} keys of the SSH agent; the server accepted none"),
            }))
        }
    }
}

/// The keys the file names come first, so a full agent does not use up the tries the server
/// allows; then the other keys of the agent, then the password. The password goes to the last
/// server only: those on the way belong to others as often as not.
async fn by_config(
    handle: &mut Handle<Client>,
    place: Place<'_>,
    login: &ConfigLogin,
    secret: Option<&SecretString>,
    options: &TunnelOptions,
) -> Result<()> {
    let user = &place.hop().user;
    let failed = |why: String| auth_error(place, place.login_failed(why));

    // Asking with no key at all tells which ways the server takes.
    let mut takes = match handle.authenticate_none(user.clone()).await {
        Ok(AuthResult::Success) => return Ok(()),
        Ok(AuthResult::Failure {
            remaining_methods, ..
        }) => remaining_methods,
        Err(err) => return Err(failed(err.to_string())),
    };

    let socket = match &login.agent {
        ConfigAgent::Default => default_agent(options),
        ConfigAgent::Socket(socket) => Some(socket.clone()),
        ConfigAgent::Off => None,
    };
    // As `ssh` does, an agent that does not answer is one without keys.
    let mut agent = None;
    let mut agent_holds = Vec::new();
    if let Some(socket) = socket
        && let Ok((client, keys)) = agent_keys(&socket).await
    {
        agent = Some(client);
        agent_holds = keys;
    }

    let mut tried = Tried::default();
    let mut locked: Option<Locked> = None;
    let mut opened_a_key = false;
    let mut keys: Vec<Try> = Vec::new();
    for file in &login.files {
        let Some(found) = KeyFile::read(file) else {
            continue;
        };
        let public = found.public();
        let in_agent = public.as_ref().and_then(|public| {
            agent_holds
                .iter()
                .position(|key| key.key_data() == public.key_data())
        });
        if let Some(index) = in_agent {
            keys.push(Try::Agent(agent_holds.remove(index), Some(file.clone())));
            continue;
        }
        match found {
            KeyFile::Public(_) => {}
            KeyFile::Open(key) => keys.push(Try::File(key, file.clone())),
            KeyFile::Locked { text, .. } => match secret {
                None => {
                    locked.get_or_insert(Locked::NoSecret(file.clone()));
                }
                Some(secret) => match unlock(&text, secret) {
                    Ok(key) => {
                        opened_a_key = true;
                        keys.push(Try::File(Box::new(key), file.clone()));
                    }
                    Err(_) => {
                        locked.get_or_insert(Locked::WrongSecret(file.clone()));
                    }
                },
            },
        }
    }
    if !login.only_files {
        keys.extend(agent_holds.into_iter().map(|key| Try::Agent(key, None)));
    }

    for key in keys {
        if !takes.contains(&MethodKind::PublicKey) {
            break;
        }
        let result = match key {
            Try::File(key, path) => {
                tried.files.push(path);
                with_key(handle, user, *key).await
            }
            Try::Agent(key, path) => {
                match path {
                    Some(path) => tried.files.push(path),
                    None => tried.agent += 1,
                }
                let agent = agent.as_mut().expect("its keys came from an agent");
                with_agent(handle, user, &key, agent).await
            }
        };
        match result {
            Ok(AuthResult::Success) => return Ok(()),
            Ok(AuthResult::Failure {
                remaining_methods, ..
            }) => takes = remaining_methods,
            // The agent would not sign with this key, such as one the user said no to.
            Err(_) => {}
        }
        // russh reports a server that hangs up as one that takes nothing more.
        if takes.is_empty() || handle.is_closed() {
            return Err(failed(format!(
                "the server closed the connection after {tried}; name the right key with \
                 IdentityFile, and set IdentitiesOnly yes"
            )));
        }
    }

    let takes_password =
        takes.contains(&MethodKind::Password) || takes.contains(&MethodKind::KeyboardInteractive);
    let last = place.which() == SshHop::Last;
    if takes_password && last {
        // What opened a key is a passphrase, and no server's business.
        if let Some(secret) = secret.filter(|_| !opened_a_key) {
            return by_password(handle, user, secret).await.map_err(|why| {
                if tried.is_empty() {
                    failed(why)
                } else {
                    failed(format!("{why}, nor {tried}"))
                }
            });
        }
    }
    match locked {
        Some(Locked::NoSecret(key)) => {
            return Err(Error::SshSecretMissing {
                hop: SshHop::Last,
                secret: SshSecret::Passphrase { key },
            });
        }
        Some(Locked::WrongSecret(key)) => return Err(wrong_passphrase(place, &key)),
        None => {}
    }
    if takes_password && last && secret.is_none() {
        return Err(password_missing(place));
    }
    let mut why = if tried.is_empty() {
        "no key to try: ~/.ssh/config names none that exists, and the SSH agent has none".to_owned()
    } else {
        format!("the server did not accept {tried}")
    };
    if takes_password && !last {
        why.push_str(
            "; a password goes to the last server only, so this one needs a key or an agent",
        );
    }
    Err(failed(why))
}

enum Try {
    File(Box<PrivateKey>, PathBuf),
    /// With the path when the file names it.
    Agent(PublicKey, Option<PathBuf>),
}

enum Locked {
    NoSecret(PathBuf),
    WrongSecret(PathBuf),
}

/// The keys tried, for the message when none was accepted.
#[derive(Default)]
struct Tried {
    files: Vec<PathBuf>,
    agent: usize,
}

impl Tried {
    fn is_empty(&self) -> bool {
        self.files.is_empty() && self.agent == 0
    }
}

impl std::fmt::Display for Tried {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, file) in self.files.iter().enumerate() {
            let start = if index == 0 { "the key " } else { ", " };
            write!(f, "{start}{}", file.display())?;
        }
        let and = if self.files.is_empty() { "" } else { " or " };
        match self.agent {
            0 => Ok(()),
            1 => write!(f, "{and}the key of the SSH agent"),
            n => write!(f, "{and}the {n} keys of the SSH agent"),
        }
    }
}

/// An `IdentityFile`: a private key, or only its public half, as when the private one lives in
/// an agent.
enum KeyFile {
    Open(Box<PrivateKey>),
    Locked {
        text: String,
        public: Option<PublicKey>,
    },
    Public(PublicKey),
}

impl KeyFile {
    fn read(path: &Path) -> Option<Self> {
        let path = qd_core::expand_home(path);
        let beside = || {
            let mut name = path.clone().into_os_string();
            name.push(".pub");
            let text = std::fs::read_to_string(name).ok()?;
            PublicKey::from_openssh(text.trim()).ok()
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return beside().map(Self::Public);
        };
        if let Ok(public) = PublicKey::from_openssh(text.trim()) {
            return Some(Self::Public(public));
        }
        match russh::keys::decode_secret_key(&text, None) {
            Ok(key) => Some(Self::Open(Box::new(key))),
            Err(russh::keys::Error::KeyIsEncrypted) => {
                let public = PrivateKey::from_openssh(&text)
                    .ok()
                    .map(|key| key.public_key().clone())
                    .or_else(beside);
                Some(Self::Locked { text, public })
            }
            Err(_) => beside().map(Self::Public),
        }
    }

    fn public(&self) -> Option<PublicKey> {
        match self {
            Self::Open(key) => Some(key.public_key().clone()),
            Self::Locked { public, .. } => public.clone(),
            Self::Public(key) => Some(key.clone()),
        }
    }
}

fn default_agent(options: &TunnelOptions) -> Option<PathBuf> {
    options.agent_socket.clone().or_else(|| {
        std::env::var_os("SSH_AUTH_SOCK")
            .filter(|socket| !socket.is_empty())
            .map(PathBuf::from)
    })
}

async fn agent_keys(socket: &Path) -> std::result::Result<(Agent, Vec<PublicKey>), String> {
    let mut agent = AgentClient::connect_uds(socket).await.map_err(|err| {
        format!(
            "cannot reach the SSH agent at {}: {}",
            socket.display(),
            agent_text(&err)
        )
    })?;
    let keys = agent
        .request_identities()
        .await
        .map_err(|err| format!("the SSH agent failed: {}", agent_text(&err)))?
        .into_iter()
        .filter_map(|identity| match identity {
            AgentIdentity::PublicKey { key, .. } => Some(key),
            AgentIdentity::Certificate { .. } => None,
        })
        .collect();
    Ok((agent, keys))
}

async fn with_key(
    handle: &mut Handle<Client>,
    user: &str,
    key: PrivateKey,
) -> std::result::Result<AuthResult, String> {
    let hash = rsa_hash(handle, &key.algorithm()).await?;
    let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
    handle
        .authenticate_publickey(user, key)
        .await
        .map_err(|err| err.to_string())
}

async fn with_agent(
    handle: &mut Handle<Client>,
    user: &str,
    key: &PublicKey,
    agent: &mut Agent,
) -> std::result::Result<AuthResult, String> {
    let hash = rsa_hash(handle, &key.algorithm()).await?;
    handle
        .authenticate_publickey_with(user, key.clone(), hash, agent)
        .await
        .map_err(|err| err.to_string())
}

async fn rsa_hash(
    handle: &Handle<Client>,
    algorithm: &Algorithm,
) -> std::result::Result<Option<HashAlg>, String> {
    match algorithm {
        Algorithm::Rsa { .. } => Ok(handle
            .best_supported_rsa_hash()
            .await
            .map_err(|err| err.to_string())?
            .flatten()),
        _ => Ok(None),
    }
}

async fn by_password(
    handle: &mut Handle<Client>,
    user: &str,
    secret: &SecretString,
) -> std::result::Result<(), String> {
    let result = handle
        .authenticate_password(user, secret.expose_secret())
        .await
        .map_err(|err| err.to_string())?;
    let remaining = match result {
        AuthResult::Success => return Ok(()),
        AuthResult::Failure {
            remaining_methods, ..
        } => remaining_methods,
    };
    if remaining.contains(&MethodKind::KeyboardInteractive) {
        return keyboard_interactive(handle, user, secret).await;
    }
    if remaining.contains(&MethodKind::Password) {
        return Err("the server did not accept the password".to_owned());
    }
    Err(format!(
        "the server does not take passwords (it takes: {})",
        method_names(&remaining)
    ))
}

/// The password as the answer to the server's one question; a server that asks more (a second
/// factor) is refused.
async fn keyboard_interactive(
    handle: &mut Handle<Client>,
    user: &str,
    secret: &SecretString,
) -> std::result::Result<(), String> {
    let mut answered = false;
    let mut response = handle
        .authenticate_keyboard_interactive_start(user, None)
        .await
        .map_err(|err| err.to_string())?;
    for _ in 0..8 {
        let prompts = match response {
            KeyboardInteractiveAuthResponse::Success => return Ok(()),
            KeyboardInteractiveAuthResponse::Failure { .. } if answered => {
                return Err("the server did not accept the password".to_owned());
            }
            KeyboardInteractiveAuthResponse::Failure { .. } => {
                return Err("the server refused keyboard-interactive login".to_owned());
            }
            KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => prompts,
        };
        let answers = match (prompts.len(), answered) {
            (0, _) => Vec::new(),
            (1, false) => {
                answered = true;
                vec![secret.expose_secret().to_owned()]
            }
            (1, true) => {
                return Err(
                    "the server asked a second question; two-step login is not supported"
                        .to_owned(),
                );
            }
            (n, _) => {
                return Err(format!(
                    "the server asked {n} questions at once; querydo answers one"
                ));
            }
        };
        response = handle
            .authenticate_keyboard_interactive_respond(answers)
            .await
            .map_err(|err| err.to_string())?;
    }
    Err("the server kept asking".to_owned())
}

/// Read when connecting and dropped after the login.
fn read_key(place: Place<'_>, path: &Path, secret: Option<&SecretString>) -> Result<PrivateKey> {
    let cannot_read = |why: String| {
        auth_error(
            place,
            format!("cannot read the key {}: {why}", path.display()),
        )
    };
    let text = std::fs::read_to_string(qd_core::expand_home(path))
        .map_err(|err| cannot_read(io_text(&err)))?;
    match russh::keys::decode_secret_key(&text, None) {
        Ok(key) => Ok(key),
        Err(russh::keys::Error::KeyIsEncrypted) => match secret {
            Some(secret) => unlock(&text, secret).map_err(|_| wrong_passphrase(place, path)),
            None => Err(Error::SshSecretMissing {
                hop: place.which(),
                secret: SshSecret::Passphrase {
                    key: path.to_owned(),
                },
            }),
        },
        Err(err) => Err(cannot_read(err.to_string())),
    }
}

fn unlock(
    text: &str,
    secret: &SecretString,
) -> std::result::Result<PrivateKey, russh::keys::Error> {
    russh::keys::decode_secret_key(text, Some(secret.expose_secret()))
}

fn wrong_passphrase(place: Place<'_>, key: &Path) -> Error {
    let key = key.display();
    auth_error(
        place,
        format!("cannot open the key {key}: the passphrase is wrong"),
    )
}

fn password_missing(place: Place<'_>) -> Error {
    Error::SshSecretMissing {
        hop: place.which(),
        secret: SshSecret::Password {
            user: place.hop().user.clone(),
            host: place.hop().host.clone(),
        },
    }
}

fn auth_error(place: Place<'_>, message: impl Into<String>) -> Error {
    ssh_error(SshStage::Auth, place.which(), message)
}

fn agent_text(err: &russh::keys::Error) -> String {
    match err {
        russh::keys::Error::IO(err) => io_text(err),
        err => err.to_string(),
    }
}

fn method_names(methods: &MethodSet) -> String {
    let names: Vec<&str> = methods.iter().map(|method| method.into()).collect();
    if names.is_empty() {
        "nothing".to_owned()
    } else {
        names.join(", ")
    }
}
