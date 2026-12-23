//! A local port for one database behind an SSH session, as `ssh -L`.

use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qd_core::{ConnectErrorKind, Error, Result, SshConfig, SshHop, SshStage};
use russh::ChannelOpenFailure;
use russh::client::Handle;
use secrecy::SecretString;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::known_hosts::{KnownHosts, io_text};
use crate::route::Route;
use crate::session::{Client, Life, Refusals, SshSecrets, SshSession};

/// Where the SSH server forwards each connection: the database as seen from that server.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Target {
    pub host: String,
    pub port: u16,
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.host.contains(':') {
            write!(f, "[{}]:{}", self.host, self.port)
        } else {
            write!(f, "{}:{}", self.host, self.port)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelOptions {
    /// For the name lookup, the connection and the SSH handshake of one server together.
    pub connect_timeout: Duration,
    /// A keepalive goes out after this long without a packet from the server.
    pub keepalive_interval: Duration,
    /// Unanswered keepalives before the session counts as lost.
    pub keepalive_max: usize,
    /// The agent for [`SshAuth::Agent`](qd_core::SshAuth::Agent) and for a name in
    /// `~/.ssh/config` that sets no other; `None` reads `SSH_AUTH_SOCK`.
    pub agent_socket: Option<PathBuf>,
    /// Read in place of `~/.ssh/config` and the system's file; `None` reads `QD_SSH_CONFIG`.
    pub config_file: Option<PathBuf>,
    /// The `ssh` to ask about a name; `None` is the system's.
    pub ssh_command: Option<PathBuf>,
}

impl Default for TunnelOptions {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(15),
            keepalive_interval: Duration::from_secs(15),
            keepalive_max: 3,
            agent_socket: None,
            config_file: None,
            ssh_command: None,
        }
    }
}

/// An open tunnel: connections to [`local_addr`](Self::local_addr) reach the target through
/// the SSH session, each over a channel of its own. Clones share it; when the last one is
/// dropped the port closes, and so does the session if nothing else uses it, without waiting.
#[derive(Clone)]
pub struct Tunnel {
    pub(crate) inner: Arc<Inner>,
}

pub(crate) struct Inner {
    local_addr: SocketAddr,
    target: Target,
    session: SshSession,
    /// The last channel the server would not open, with its words.
    refused: Arc<Mutex<Option<(ChannelOpenFailure, String)>>>,
    shutdown: watch::Sender<bool>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
    }
}

/// Whether a tunnel is still open, without keeping it open.
#[derive(Clone)]
pub struct TunnelWatch {
    life: Arc<Life>,
}

impl Tunnel {
    pub async fn open(
        config: &SshConfig,
        target: Target,
        secret: Option<&SecretString>,
        known_hosts: &KnownHosts,
    ) -> Result<Self> {
        Self::open_with(
            config,
            target,
            secret,
            known_hosts,
            &TunnelOptions::default(),
        )
        .await
    }

    /// One tunnel on an SSH session of its own.
    pub async fn open_with(
        config: &SshConfig,
        target: Target,
        secret: Option<&SecretString>,
        known_hosts: &KnownHosts,
        options: &TunnelOptions,
    ) -> Result<Self> {
        let secrets = SshSecrets {
            server: secret,
            jump: None,
        };
        SshSession::open(&Route::of(config), secrets, known_hosts, options)
            .await?
            .forward(&target)
    }

    /// Listens on `127.0.0.1` at a port the system picks.
    pub(crate) fn listen(session: SshSession, target: Target) -> Result<Self> {
        let cannot_listen = |err: std::io::Error| {
            channel_error(format!("cannot listen on 127.0.0.1: {}", io_text(&err)))
        };
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(cannot_listen)?;
        listener.set_nonblocking(true).map_err(cannot_listen)?;
        let listener = TcpListener::from_std(listener).map_err(cannot_listen)?;
        let local_addr = listener.local_addr().map_err(cannot_listen)?;
        let (shutdown, stop) = watch::channel(false);
        let refused = Arc::new(Mutex::new(None));
        // Not the session itself: that would keep it open after the last tunnel is dropped.
        let way = Way {
            handle: Arc::clone(session.handle()),
            life: Arc::clone(session.life()),
            refusals: Arc::clone(session.refusals()),
            refused: Arc::clone(&refused),
            target: target.clone(),
        };
        tokio::spawn(serve(listener, way, stop));
        Ok(Self {
            inner: Arc::new(Inner {
                local_addr,
                target,
                session,
                refused,
                shutdown,
            }),
        })
    }

    /// `127.0.0.1` and the port the system picked.
    pub fn local_addr(&self) -> SocketAddr {
        self.inner.local_addr
    }

    pub fn target(&self) -> &Target {
        &self.inner.target
    }

    /// Completes when the SSH session is over: a server closed it, the network dropped it,
    /// or keepalives went unanswered. Connections through the tunnel are gone by then.
    pub async fn closed(&self) {
        self.inner.session.life().over().await;
    }

    pub fn watch(&self) -> TunnelWatch {
        TunnelWatch {
            life: Arc::clone(self.inner.session.life()),
        }
    }

    /// Takes the reason the server gave for the last channel it would not open, as the error a
    /// driver should have reported for its connection: the driver sees only a closed socket.
    pub fn take_refusal(&self) -> Option<Error> {
        let (reason, words) = self.inner.refused.lock().expect("refusal").take()?;
        Some(refusal(
            self.inner.session.host(),
            &self.inner.target,
            reason,
            &words,
        ))
    }
}

impl fmt::Debug for Tunnel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tunnel")
            .field("local_addr", &self.inner.local_addr)
            .field("ssh_host", &self.inner.session.host())
            .field("target", &self.inner.target)
            .finish()
    }
}

impl TunnelWatch {
    pub fn is_closed(&self) -> bool {
        self.life.closed().is_some()
    }

    /// Why the SSH session ended, as the end of "the SSH connection to … closed (…)".
    pub fn close_reason(&self) -> Option<String> {
        self.life.closed().map(|closed| closed.reason)
    }

    /// The message of [`Error::ConnectionLost`] for a connection that went with the tunnel.
    pub fn lost_message(&self) -> Option<String> {
        let closed = self.life.closed()?;
        Some(format!(
            "the SSH connection to {} closed ({})",
            closed.host, closed.reason
        ))
    }
}

/// What the connections through one tunnel need of its session.
#[derive(Clone)]
struct Way {
    handle: Arc<Handle<Client>>,
    life: Arc<Life>,
    refusals: Arc<Refusals>,
    refused: Arc<Mutex<Option<(ChannelOpenFailure, String)>>>,
    target: Target,
}

async fn serve(listener: TcpListener, way: Way, mut stop: watch::Receiver<bool>) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            _ = stop.wait_for(|stop| *stop) => break,
            _ = way.life.over() => break,
            accepted = listener.accept() => match accepted {
                Ok((socket, peer)) => {
                    connections.spawn(forward(socket, peer, way.clone()));
                }
                Err(err) => tracing::warn!("ssh tunnel: accept failed: {err}"),
            },
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    }
}

async fn forward(mut socket: TcpStream, peer: SocketAddr, way: Way) {
    let _ = socket.set_nodelay(true);
    let target = &way.target;
    let opened = way
        .handle
        .channel_open_direct_tcpip(
            target.host.clone(),
            u32::from(target.port),
            peer.ip().to_string(),
            u32::from(peer.port()),
        )
        .await;
    match opened {
        Ok(channel) => {
            let mut stream = channel.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut socket, &mut stream).await;
        }
        // The socket closes only once the engine can tell the driver's error why.
        Err(russh::Error::ChannelOpenFailure(reason)) => {
            let words = way.refusals.take(&reason).await;
            *way.refused.lock().expect("refusal") = Some((reason, words));
        }
        Err(err) => tracing::warn!("ssh tunnel: cannot open a channel to {target}: {err}"),
    }
}

fn refusal(ssh_host: &str, target: &Target, reason: ChannelOpenFailure, words: &str) -> Error {
    match reason {
        // The server reached for the target and failed: a database address that is wrong as seen
        // from the SSH server.
        ChannelOpenFailure::ConnectFailed => {
            let why = connect_failed(words);
            let message = if why == "connection refused" {
                format!("connection refused by {target}, through {ssh_host}")
            } else if why.is_empty() {
                format!("cannot reach {target} through {ssh_host}")
            } else {
                format!("cannot reach {target} through {ssh_host}: {why}")
            };
            Error::Connect {
                kind: ConnectErrorKind::Network,
                message,
            }
        }
        reason => channel_error(format!(
            "{ssh_host} refused to forward to {target}: {}",
            refused(&reason, words)
        )),
    }
}

/// The words of a server that could not reach an address, as the end of a message.
pub(crate) fn connect_failed(words: &str) -> String {
    words
        .strip_prefix("connect failed: ")
        .unwrap_or(words)
        .to_ascii_lowercase()
}

pub(crate) fn refused<'a>(reason: &ChannelOpenFailure, words: &'a str) -> &'a str {
    match reason {
        ChannelOpenFailure::AdministrativelyProhibited => "administratively prohibited",
        ChannelOpenFailure::ResourceShortage => "resource shortage",
        ChannelOpenFailure::UnknownChannelType => "unknown channel type",
        _ => words,
    }
}

pub(crate) fn ssh_error(stage: SshStage, hop: SshHop, message: impl Into<String>) -> Error {
    Error::Ssh {
        stage,
        hop,
        message: message.into(),
    }
}

fn channel_error(message: impl Into<String>) -> Error {
    ssh_error(SshStage::Channel, SshHop::Last, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_name_the_target_and_the_server() {
        let target = Target {
            host: "10.0.3.12".into(),
            port: 5432,
        };
        assert_eq!(
            refusal(
                "bastion.example.com",
                &target,
                ChannelOpenFailure::AdministrativelyProhibited,
                "open failed"
            )
            .to_string(),
            "ssh: bastion.example.com refused to forward to 10.0.3.12:5432: administratively \
             prohibited"
        );
        assert_eq!(
            refusal(
                "bastion.example.com",
                &target,
                ChannelOpenFailure::ConnectFailed,
                "Connection refused"
            ),
            Error::Connect {
                kind: ConnectErrorKind::Network,
                message: "connection refused by 10.0.3.12:5432, through bastion.example.com".into(),
            }
        );
        assert_eq!(
            refusal(
                "bastion.example.com",
                &target,
                ChannelOpenFailure::ConnectFailed,
                "Name does not resolve"
            ),
            Error::Connect {
                kind: ConnectErrorKind::Network,
                message: "cannot reach 10.0.3.12:5432 through bastion.example.com: name does \
                          not resolve"
                    .into(),
            }
        );
        let v6 = Target {
            host: "fd00::5".into(),
            port: 5432,
        };
        assert_eq!(v6.to_string(), "[fd00::5]:5432");
    }
}
