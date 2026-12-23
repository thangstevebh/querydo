//! The SSH sessions behind the engine's sessions: one per way to the servers, shared by every
//! database that goes there, closed with the last session or metadata connection.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use qd_core::{ConnectionConfig, Error, Result};
use qd_tunnel::{
    KnownHosts, Route, SshSecrets, SshSession, Target, Tunnel, TunnelOptions, WeakSession,
};
use secrecy::SecretString;

/// The secrets of one connection, as the shell read them from the keychain, the environment or a
/// prompt. The engine never keeps them: the database password goes to the driver, the SSH password
/// or passphrase to the tunnel.
#[derive(Clone, Default)]
pub struct Secrets {
    pub database: Option<SecretString>,
    /// The SSH password, or the passphrase of the key ([`qd_core::SshAuth`]).
    pub ssh: Option<SecretString>,
    /// The same for the jump host of the connection's fields.
    pub ssh_jump: Option<SecretString>,
}

impl Secrets {
    /// The database password only: a connection without SSH.
    pub fn database(secret: Option<SecretString>) -> Self {
        Self {
            database: secret,
            ..Self::default()
        }
    }
}

impl std::fmt::Debug for Secrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Secrets")
            .field("database", &self.database.as_ref().map(|_| "…"))
            .field("ssh", &self.ssh.as_ref().map(|_| "…"))
            .field("ssh_jump", &self.ssh_jump.as_ref().map(|_| "…"))
            .finish()
    }
}

type Slot = Arc<tokio::sync::Mutex<Option<WeakSession>>>;

pub(crate) struct Tunnels {
    known_hosts: KnownHosts,
    options: TunnelOptions,
    open: Mutex<HashMap<Route, Slot>>,
}

impl Tunnels {
    pub(crate) fn new(known_hosts: KnownHosts, options: TunnelOptions) -> Self {
        Self {
            known_hosts,
            options,
            open: Mutex::default(),
        }
    }

    pub(crate) fn options(&self) -> &TunnelOptions {
        &self.options
    }

    /// The config a driver connects with, and the tunnel it goes through: on the open SSH
    /// session of the same servers and logins, or on a new one.
    pub(crate) async fn route<'a>(
        &self,
        config: &'a ConnectionConfig,
        secrets: &Secrets,
    ) -> Result<(Cow<'a, ConnectionConfig>, Option<Tunnel>)> {
        self.route_on(config, secrets, true).await
    }

    /// On an SSH session of its own, which no other connection finds: what logs in is `secrets`
    /// and not the login of an earlier session.
    pub(crate) async fn route_alone<'a>(
        &self,
        config: &'a ConnectionConfig,
        secrets: &Secrets,
    ) -> Result<(Cow<'a, ConnectionConfig>, Option<Tunnel>)> {
        self.route_on(config, secrets, false).await
    }

    async fn route_on<'a>(
        &self,
        config: &'a ConnectionConfig,
        secrets: &Secrets,
        shared: bool,
    ) -> Result<(Cow<'a, ConnectionConfig>, Option<Tunnel>)> {
        let Some(ssh) = &config.ssh else {
            return Ok((Cow::Borrowed(config), None));
        };
        let port = match config.kind.reach().default_port {
            Some(default) => config.port.unwrap_or(default),
            None => {
                return Err(Error::InvalidConfig(format!(
                    "{} connections do not go through SSH",
                    config.kind.name()
                )));
            }
        };
        let target = Target {
            host: config.host.clone().unwrap_or_else(|| "localhost".into()),
            port,
        };
        let route = Route::resolve(ssh, &self.options).await?;
        let session = if shared {
            self.shared_session(route, secrets).await?
        } else {
            self.session(&route, secrets).await?
        };
        let tunnel = session.forward(&target)?;
        let mut routed = config.clone();
        routed.host = Some(tunnel.local_addr().ip().to_string());
        routed.port = Some(tunnel.local_addr().port());
        routed.ssh = None;
        // The certificate names the database host, not the tunnel's address.
        routed.tls.server_name = Some(config.host.clone().unwrap_or_else(|| "localhost".into()));
        Ok((Cow::Owned(routed), Some(tunnel)))
    }

    /// Two callers for the same route wait for one session rather than opening two.
    async fn shared_session(&self, route: Route, secrets: &Secrets) -> Result<SshSession> {
        let slot = {
            let mut open = self.open.lock().unwrap();
            open.retain(|_, slot| slot.try_lock().map_or(true, |weak| live(&weak).is_some()));
            Arc::clone(open.entry(route.clone()).or_default())
        };
        let mut slot = slot.lock().await;
        if let Some(session) = live(&slot) {
            return Ok(session);
        }
        let session = self.session(&route, secrets).await?;
        *slot = Some(session.downgrade());
        Ok(session)
    }

    async fn session(&self, route: &Route, secrets: &Secrets) -> Result<SshSession> {
        let secrets = SshSecrets {
            server: secrets.ssh.as_ref(),
            jump: secrets.ssh_jump.as_ref(),
        };
        SshSession::open(route, secrets, &self.known_hosts, &self.options).await
    }

    /// Shared SSH sessions open now, with a session or metadata connection on them.
    pub(crate) fn count(&self) -> usize {
        self.open
            .lock()
            .unwrap()
            .values()
            .filter(|slot| slot.try_lock().is_ok_and(|weak| live(&weak).is_some()))
            .count()
    }
}

fn live(slot: &Option<WeakSession>) -> Option<SshSession> {
    slot.as_ref().and_then(WeakSession::upgrade)
}

/// The driver saw a closed socket; the tunnel knows why the server closed it.
pub(crate) fn explain(tunnel: Option<&Tunnel>, error: Error) -> Error {
    match tunnel {
        Some(tunnel) => tunnel.take_refusal().unwrap_or(error),
        None => error,
    }
}
