//! An SSH session through every server of a route: the session with each server runs on a channel
//! of the one in front. Every database behind the last server shares it.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use qd_core::{Error, Result, SshHop, SshStage};
use russh::client::{self, Handle};
use russh::keys::{Algorithm, PublicKey, PublicKeyOrCertificate};
use russh::{ChannelId, ChannelOpenFailure, Disconnect, Preferred};
use secrecy::SecretString;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader, ReadBuf};
use tokio::net::TcpStream;
use tokio::process::{Child, ChildStderr, Command};
use tokio::sync::watch;

use crate::auth;
use crate::known_hosts::{HostKeyStatus, KnownHosts, fingerprint, io_text, key_type, same_type};
use crate::route::{Login, Place, Route};
use crate::ssh_config::detached;
use crate::tunnel::{self, Target, Tunnel, TunnelOptions, ssh_error};

/// How long the session of a server behind another waits to hear that the one in front ended,
/// which is then the reason to give.
const OUTER_WAIT: Duration = Duration::from_millis(500);
/// How long a `ProxyCommand` has to say why, once its stream ended.
const COMMAND_WAIT: Duration = Duration::from_millis(500);

/// The secrets of one connection, used for the login only.
#[derive(Debug, Clone, Copy, Default)]
pub struct SshSecrets<'a> {
    /// Of the server that forwards to the database. For a name in `~/.ssh/config`, the
    /// passphrase of whichever of its keys has one, or the password of the last server.
    pub server: Option<&'a SecretString>,
    pub jump: Option<&'a SecretString>,
}

/// Open while a clone of it, or a [`Tunnel`] on it, lives.
#[derive(Clone)]
pub struct SshSession {
    inner: Arc<Inner>,
}

struct Inner {
    /// Of the last server.
    handle: Arc<Handle<Client>>,
    host: String,
    life: Arc<Life>,
    refusals: Arc<Refusals>,
    tunnels: Mutex<HashMap<Target, Weak<tunnel::Inner>>>,
    shutdown: watch::Sender<bool>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
    }
}

#[derive(Clone)]
pub struct WeakSession(Weak<Inner>);

impl WeakSession {
    /// The session while something keeps it open and no server of the route ended it.
    pub fn upgrade(&self) -> Option<SshSession> {
        let inner = self.0.upgrade()?;
        inner
            .life
            .closed()
            .is_none()
            .then_some(SshSession { inner })
    }
}

impl SshSession {
    /// For each server in turn: reaches it, checks its host key, logs in.
    pub async fn open(
        route: &Route,
        secrets: SshSecrets<'_>,
        known_hosts: &KnownHosts,
        options: &TunnelOptions,
    ) -> Result<Self> {
        let mut opened = Opened::default();
        for index in 0..route.hops.len() {
            let place = route.place(index);
            if let Err(error) = opened
                .add(place, route, secrets, known_hosts, options)
                .await
            {
                opened.close().await;
                return Err(error);
            }
        }
        let last = opened.hops.last().expect("a route has a server");
        let (shutdown, stop) = watch::channel(false);
        let inner = Inner {
            handle: Arc::clone(&last.handle),
            host: last.life.host.clone(),
            life: Arc::clone(&last.life),
            refusals: Arc::clone(&last.refusals),
            tunnels: Mutex::default(),
            shutdown,
        };
        tokio::spawn(opened.keep(stop));
        Ok(Self {
            inner: Arc::new(inner),
        })
    }

    /// A local port for `target`: the one already open for it on this session, or a new one.
    pub fn forward(&self, target: &Target) -> Result<Tunnel> {
        let mut tunnels = self.inner.tunnels.lock().expect("tunnels");
        if let Some(inner) = tunnels.get(target).and_then(Weak::upgrade) {
            return Ok(Tunnel { inner });
        }
        let tunnel = Tunnel::listen(self.clone(), target.clone())?;
        tunnels.retain(|_, tunnel| tunnel.strong_count() > 0);
        tunnels.insert(target.clone(), Arc::downgrade(&tunnel.inner));
        Ok(tunnel)
    }

    /// A handle that does not keep the session open, for a list of open sessions.
    pub fn downgrade(&self) -> WeakSession {
        WeakSession(Arc::downgrade(&self.inner))
    }

    pub(crate) fn host(&self) -> &str {
        &self.inner.host
    }

    pub(crate) fn handle(&self) -> &Arc<Handle<Client>> {
        &self.inner.handle
    }

    pub(crate) fn life(&self) -> &Arc<Life> {
        &self.inner.life
    }

    pub(crate) fn refusals(&self) -> &Arc<Refusals> {
        &self.inner.refusals
    }
}

impl fmt::Debug for SshSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SshSession")
            .field("host", &self.inner.host)
            .finish_non_exhaustive()
    }
}

/// The sessions of a route as they open, first server first.
#[derive(Default)]
struct Opened {
    hops: Vec<OpenHop>,
    command: Option<Child>,
}

struct OpenHop {
    handle: Arc<Handle<Client>>,
    life: Arc<Life>,
    refusals: Arc<Refusals>,
}

impl Opened {
    async fn add(
        &mut self,
        place: Place<'_>,
        route: &Route,
        secrets: SshSecrets<'_>,
        known_hosts: &KnownHosts,
        options: &TunnelOptions,
    ) -> Result<()> {
        let hop = place.hop();
        let files = match &hop.known_hosts {
            Some(files) => &known_hosts.with_user_files(files),
            None => known_hosts,
        };
        let life = Arc::new(Life {
            host: hop.host.clone(),
            closed: watch::channel(None).0,
            outer: self.hops.last().map(|hop| Arc::clone(&hop.life)),
        });
        let refusals = Arc::new(Refusals::default());
        let verdict = Arc::new(Mutex::new(None));
        let (key_host, key_port) = hop.key_place();
        // One more for each server in front: when the network goes silent, the first server
        // runs out of keepalives first and is the one named.
        let keepalive_max = options.keepalive_max + self.hops.len();
        let handler = Client {
            key_host: key_host.to_owned(),
            key_port,
            known_hosts: files.clone(),
            verdict: Arc::clone(&verdict),
            life: Arc::clone(&life),
            refusals: Arc::clone(&refusals),
            keepalive_max,
        };
        let config = Arc::new(client::Config {
            keepalive_interval: Some(options.keepalive_interval),
            keepalive_max,
            inactivity_timeout: None,
            nodelay: true,
            preferred: Preferred {
                key: Cow::Owned(host_key_order(&files.known_types(key_host, key_port))),
                ..Preferred::default()
            },
            ..client::Config::default()
        });

        let mut stderr = None;
        let connecting = async {
            let stream = Way(match (self.hops.last(), &route.command) {
                (Some(front), _) => Box::new(through(front, place).await?),
                (None, Some(command)) => {
                    let (child, stream, errors) = run(place, command)?;
                    self.command = Some(child);
                    stderr = Some(errors);
                    Box::new(stream)
                }
                (None, None) => Box::new(dial(place).await?),
            });
            client::connect_stream(config, stream, handler)
                .await
                .map_err(|err| match verdict.lock().expect("verdict").take() {
                    Some(verdict) => verdict.into_error(place),
                    None => connect_error(place, handshake_text(&err)),
                })
        };
        let connected = tokio::time::timeout(options.connect_timeout, connecting).await;
        let mut handle = match connected {
            Ok(Ok(handle)) => handle,
            Ok(Err(error)) => return Err(command_error(error, place, stderr).await),
            Err(_) => {
                return Err(connect_error(
                    place,
                    format!("timed out after {} s", options.connect_timeout.as_secs()),
                ));
            }
        };
        if let Some(stderr) = stderr {
            // Read on, or a command that writes much stops when the pipe is full.
            tokio::spawn(last_line(stderr));
        }
        let secret = match (&hop.login, place.which()) {
            (Login::Fields(_), SshHop::Jump) => secrets.jump,
            _ => secrets.server,
        };
        let login = auth::log_in(&mut handle, place, secret, options).await;
        self.hops.push(OpenHop {
            handle: Arc::new(handle),
            life,
            refusals,
        });
        login
    }

    /// Until the last clone of the session is dropped, or a server ends it.
    async fn keep(self, mut stop: watch::Receiver<bool>) {
        let life = Arc::clone(&self.hops.last().expect("opened").life);
        tokio::select! {
            _ = stop.wait_for(|stop| *stop) => {}
            _ = life.over() => {}
        }
        self.close().await;
    }

    async fn close(mut self) {
        for hop in self.hops.iter().rev() {
            let _ = hop
                .handle
                .disconnect(Disconnect::ByApplication, "", "en")
                .await;
            hop.life.close(Closed {
                host: hop.life.host.clone(),
                reason: "closed by querydo".to_owned(),
            });
        }
        if let Some(command) = &mut self.command {
            let _ = command.start_kill();
            let _ = command.wait().await;
        }
    }
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// The way to a server, closing without an error: russh shuts its stream down before it tells
/// the handler that the session is over, and tells nothing when that fails, as it does on a
/// channel of a session that is gone.
struct Way(Box<dyn Stream>);

impl AsyncRead for Way {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for Way {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx).map(|_| Ok(()))
    }
}

async fn dial(place: Place<'_>) -> Result<TcpStream> {
    let hop = place.hop();
    let addresses = tokio::net::lookup_host((hop.host.as_str(), hop.port))
        .await
        .map_err(|err| {
            let message = format!("cannot resolve {}: {}", hop.host, io_text(&err));
            ssh_error(SshStage::Connect, place.which(), message)
        })?;
    let mut last = None;
    for address in addresses {
        match TcpStream::connect(address).await {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Err(err) => last = Some(err),
        }
    }
    let why = last.map_or_else(|| "no address".to_owned(), |err| io_text(&err));
    Err(connect_error(place, why))
}

/// A channel of the server in front to the next one.
async fn through(front: &OpenHop, place: Place<'_>) -> Result<impl Stream + use<>> {
    let hop = place.hop();
    let opened = front
        .handle
        .channel_open_direct_tcpip(hop.host.clone(), hop.port.into(), "127.0.0.1", 0)
        .await;
    match opened {
        Ok(channel) => Ok(channel.into_stream()),
        Err(russh::Error::ChannelOpenFailure(reason)) => {
            let words = front.refusals.take(&reason).await;
            Err(match reason {
                ChannelOpenFailure::ConnectFailed => {
                    let why = tunnel::connect_failed(&words);
                    let why = if why.is_empty() { "no reply" } else { &why };
                    connect_error(place, why)
                }
                reason => ssh_error(
                    SshStage::Channel,
                    SshHop::Jump,
                    format!(
                        "{} refused to forward to {}: {}",
                        front.life.host,
                        hop.address(),
                        tunnel::refused(&reason, &words)
                    ),
                ),
            })
        }
        Err(err) => Err(connect_error(place, handshake_text(&err))),
    }
}

type CommandStream = tokio::io::Join<tokio::process::ChildStdout, tokio::process::ChildStdin>;

/// `exec` as OpenSSH runs it, so that ending the shell ends the command.
fn run(place: Place<'_>, command: &str) -> Result<(Child, CommandStream, ChildStderr)> {
    let mut shell = Command::new("/bin/sh");
    shell
        .arg("-c")
        .arg(format!("exec {command}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = detached(&mut shell)
        .spawn()
        .map_err(|err| connect_error(place, format!("ProxyCommand: {}", io_text(&err))))?;
    let stream = tokio::io::join(
        child.stdout.take().expect("piped"),
        child.stdin.take().expect("piped"),
    );
    let stderr = child.stderr.take().expect("piped");
    Ok((child, stream, stderr))
}

/// A failed handshake over a `ProxyCommand` says what the command wrote, such as that it was
/// not found.
async fn command_error(error: Error, place: Place<'_>, stderr: Option<ChildStderr>) -> Error {
    let Some(stderr) = stderr else {
        return error;
    };
    if !matches!(
        error,
        Error::Ssh {
            stage: SshStage::Connect,
            ..
        }
    ) {
        return error;
    }
    match tokio::time::timeout(COMMAND_WAIT, last_line(stderr)).await {
        Ok(Some(line)) => connect_error(place, format!("ProxyCommand: {line}")),
        _ => error,
    }
}

/// The last line with text on it, cut to a length fit for a message.
async fn last_line(stderr: ChildStderr) -> Option<String> {
    let mut lines = BufReader::new(stderr).split(b'\n');
    let mut last = None;
    while let Ok(Some(line)) = lines.next_segment().await {
        let line = String::from_utf8_lossy(&line);
        let line = line.trim();
        if !line.is_empty() {
            last = Some(line.chars().take(300).collect());
        }
    }
    last
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Closed {
    /// The server whose session ended first.
    pub host: String,
    pub reason: String,
}

/// Whether the session with one server is over, and why.
pub(crate) struct Life {
    host: String,
    closed: watch::Sender<Option<Closed>>,
    /// The session this one runs on: when that ends, so does this one.
    outer: Option<Arc<Life>>,
}

impl Life {
    fn close(&self, why: Closed) {
        self.closed.send_if_modified(|closed| {
            let first = closed.is_none();
            if first {
                *closed = Some(why);
            }
            first
        });
    }

    async fn end(&self, reason: String) {
        let outer = match &self.outer {
            Some(outer) => tokio::time::timeout(OUTER_WAIT, outer.over()).await.ok(),
            None => None,
        };
        self.close(outer.unwrap_or_else(|| Closed {
            host: self.host.clone(),
            reason,
        }));
    }

    pub async fn over(&self) -> Closed {
        let mut closed = self.closed.subscribe();
        match closed.wait_for(Option::is_some).await.as_deref() {
            Ok(Some(closed)) => closed.clone(),
            _ => unreachable!("`self` holds the sender, and the wait is for a value"),
        }
    }

    pub fn closed(&self) -> Option<Closed> {
        self.closed.borrow().clone()
    }
}

/// The channels a server would not open, with its words. russh gives the reason to the task
/// that asked and the words to the handler, without saying which channel they are about; they
/// are matched by reason and order.
#[derive(Default)]
pub(crate) struct Refusals {
    words: Mutex<VecDeque<(Instant, ChannelOpenFailure, String)>>,
    count: watch::Sender<u64>,
}

impl Refusals {
    const WAIT: Duration = Duration::from_millis(200);

    fn record(&self, reason: ChannelOpenFailure, words: &str) {
        let mut all = self.words.lock().expect("refusals");
        all.push_back((Instant::now(), reason, words.to_owned()));
        drop(all);
        self.count.send_modify(|count| *count += 1);
    }

    /// The words that came with `reason`, or will in a moment; empty when none do.
    pub async fn take(&self, reason: &ChannelOpenFailure) -> String {
        let mut count = self.count.subscribe();
        let words = async {
            loop {
                if let Some(words) = self.pop(reason) {
                    return words;
                }
                let _ = count.changed().await;
            }
        };
        tokio::time::timeout(Self::WAIT, words)
            .await
            .unwrap_or_default()
    }

    fn pop(&self, reason: &ChannelOpenFailure) -> Option<String> {
        let mut all = self.words.lock().expect("refusals");
        // Nobody waits longer for them.
        all.retain(|(at, ..)| at.elapsed() < Self::WAIT * 2);
        let index = all.iter().position(|(_, of, _)| of == reason)?;
        all.remove(index).map(|(_, _, words)| words)
    }
}

/// What the host key check decided when it refused the key, read once the handshake fails.
enum Verdict {
    Unknown {
        key: PublicKey,
    },
    Changed {
        key: PublicKey,
        file: PathBuf,
        line: usize,
        revoked: bool,
    },
    Certificate,
    Failed(Error),
}

impl Verdict {
    fn into_error(self, place: Place<'_>) -> Error {
        let (host, port) = place.hop().key_place();
        let host = host.to_owned();
        match self {
            Self::Unknown { key } => Error::HostKeyUnknown {
                host,
                port,
                through: place.through().map(Into::into),
                key_type: key_type(&key),
                fingerprint: fingerprint(&key),
                key: key
                    .to_openssh()
                    .map(|text| text.split(' ').take(2).collect::<Vec<_>>().join(" "))
                    .unwrap_or_default()
                    .into(),
            },
            Self::Changed {
                key,
                file,
                line,
                revoked,
            } => Error::HostKeyChanged {
                host,
                port,
                key_type: key_type(&key),
                fingerprint: fingerprint(&key),
                file,
                line,
                revoked,
            },
            Self::Certificate => ssh_error(
                SshStage::HostKey,
                place.which(),
                format!("{host}:{port} offered a host certificate, which querydo does not check"),
            ),
            Self::Failed(Error::Ssh { stage, message, .. }) => {
                ssh_error(stage, place.which(), message)
            }
            Self::Failed(error) => error,
        }
    }
}

pub(crate) struct Client {
    key_host: String,
    key_port: u16,
    known_hosts: KnownHosts,
    verdict: Arc<Mutex<Option<Verdict>>>,
    life: Arc<Life>,
    refusals: Arc<Refusals>,
    keepalive_max: usize,
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_key: &PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        let key = match server_key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key,
            PublicKeyOrCertificate::Certificate(_) => {
                *self.verdict.lock().expect("verdict") = Some(Verdict::Certificate);
                return Ok(false);
            }
        };
        let verdict = match self.known_hosts.check(&self.key_host, self.key_port, key) {
            Ok(HostKeyStatus::Known) => return Ok(true),
            Ok(HostKeyStatus::Unknown) => Verdict::Unknown { key: key.clone() },
            Ok(HostKeyStatus::Changed { file, line }) => Verdict::Changed {
                key: key.clone(),
                file,
                line,
                revoked: false,
            },
            Ok(HostKeyStatus::Revoked { file, line }) => Verdict::Changed {
                key: key.clone(),
                file,
                line,
                revoked: true,
            },
            Err(error) => Verdict::Failed(error),
        };
        *self.verdict.lock().expect("verdict") = Some(verdict);
        Ok(false)
    }

    async fn channel_open_failure(
        &mut self,
        _channel: ChannelId,
        reason: ChannelOpenFailure,
        description: &str,
        _language: &str,
        _session: &mut client::Session,
    ) -> std::result::Result<(), Self::Error> {
        self.refusals.record(reason, description);
        Ok(())
    }

    async fn disconnected(
        &mut self,
        reason: client::DisconnectReason<Self::Error>,
    ) -> std::result::Result<(), Self::Error> {
        let why = match &reason {
            client::DisconnectReason::ReceivedDisconnect(info) if info.message.is_empty() => {
                "closed by the server".to_owned()
            }
            client::DisconnectReason::ReceivedDisconnect(info) => {
                format!("closed by the server: {}", info.message)
            }
            client::DisconnectReason::Error(russh::Error::KeepaliveTimeout) => {
                format!("no reply to {} keepalives", self.keepalive_max)
            }
            client::DisconnectReason::Error(russh::Error::IO(err)) => io_text(err),
            client::DisconnectReason::Error(err) => err.to_string(),
        };
        self.life.end(why).await;
        match reason {
            client::DisconnectReason::ReceivedDisconnect(_) => Ok(()),
            client::DisconnectReason::Error(err) => Err(err),
        }
    }
}

/// Puts the key types the known_hosts files list for the host first, keeping the default
/// order otherwise.
fn host_key_order(known: &[Algorithm]) -> Vec<Algorithm> {
    let mut order = Preferred::default().key.into_owned();
    order.sort_by_key(|algorithm| {
        !known
            .iter()
            .any(|k| same_type(k.clone(), algorithm.clone()))
    });
    order
}

fn connect_error(place: Place<'_>, why: impl fmt::Display) -> Error {
    ssh_error(SshStage::Connect, place.which(), place.cannot_reach(why))
}

fn handshake_text(err: &russh::Error) -> String {
    match err {
        // A `ProxyCommand` that ends before querydo writes its first line gives a broken pipe,
        // one that ends just after gives the end of its output: the same end either way.
        russh::Error::IO(err) if err.kind() == io::ErrorKind::BrokenPipe => {
            "the server closed the connection".to_owned()
        }
        russh::Error::IO(err) => io_text(err),
        russh::Error::Disconnect => "the server closed the connection".to_owned(),
        russh::Error::NoCommonAlgo { kind, ours, theirs } => format!(
            "no {kind:?} algorithm in common (querydo offers {}; the server offers {})",
            ours.join(", "),
            theirs.join(", ")
        ),
        err => err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_that_ends_before_the_first_write_closed_the_connection() {
        let ended = russh::Error::IO(io::Error::from_raw_os_error(libc::EPIPE));
        assert_eq!(handshake_text(&ended), "the server closed the connection");
        assert_eq!(
            handshake_text(&ended),
            handshake_text(&russh::Error::Disconnect)
        );
    }

    #[test]
    fn known_key_types_go_first() {
        let order = host_key_order(&[Algorithm::Rsa { hash: None }]);
        assert!(matches!(order[0], Algorithm::Rsa { .. }));
        let rest: Vec<_> = order
            .iter()
            .skip_while(|algorithm| matches!(algorithm, Algorithm::Rsa { .. }))
            .collect();
        assert!(
            rest.iter()
                .all(|algorithm| !matches!(algorithm, Algorithm::Rsa { .. }))
        );
        assert_eq!(host_key_order(&[]), Preferred::default().key.into_owned());
    }

    /// The features of `russh` in Cargo.toml decide these lists: without this test, a new version
    /// could drop what an older server needs, or offer more, and nothing would say so.
    #[test]
    fn the_algorithms_offered_to_a_server() {
        fn names<T: AsRef<str>>(list: &[T]) -> Vec<&str> {
            list.iter().map(AsRef::as_ref).collect()
        }

        let offered = Preferred::default();
        assert_eq!(
            names(&offered.kex),
            [
                "mlkem768x25519-sha256",
                "curve25519-sha256",
                "curve25519-sha256@libssh.org",
                "diffie-hellman-group-exchange-sha256",
                "diffie-hellman-group18-sha512",
                "diffie-hellman-group17-sha512",
                "diffie-hellman-group16-sha512",
                "diffie-hellman-group15-sha512",
                "diffie-hellman-group14-sha256",
                "ext-info-c",
                "ext-info-s",
                "kex-strict-c-v00@openssh.com",
                "kex-strict-s-v00@openssh.com",
            ]
        );
        assert_eq!(
            names(&offered.cipher),
            [
                "chacha20-poly1305@openssh.com",
                "aes256-gcm@openssh.com",
                "aes256-ctr",
                "aes192-ctr",
                "aes128-ctr",
            ]
        );
        assert_eq!(
            names(&offered.mac),
            [
                "hmac-sha2-512-etm@openssh.com",
                "hmac-sha2-256-etm@openssh.com",
                "hmac-sha2-512",
                "hmac-sha2-256",
            ]
        );
        assert_eq!(names(&offered.compression), ["none"]);
        assert_eq!(
            names(&offered.key),
            [
                "ssh-ed25519",
                "ecdsa-sha2-nistp256",
                "ecdsa-sha2-nistp384",
                "ecdsa-sha2-nistp521",
                "rsa-sha2-512",
                "rsa-sha2-256",
                "ssh-rsa",
            ]
        );
    }
}
