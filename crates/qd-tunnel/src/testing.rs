//! The test SSH servers of `docker/compose.yml` for the tests of this crate, the drivers and the
//! engine: their addresses, keys and users, an SSH agent, and a TCP proxy that can drop or freeze
//! the connection to the first server.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use qd_core::{SshAuth, SshConfig};
use secrecy::SecretString;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};
use tokio::sync::watch;

use crate::{KnownHosts, Target, Tunnel, TunnelOptions};

/// Every user's password on the test server.
pub const PASSWORD: &str = "qd_test";
/// The second SSH server, as the first one sees it. No port on this computer leads to it.
pub const INNER: &str = "sshd-inner";
/// Every user's password there.
pub const INNER_PASSWORD: &str = "qd_test_inner";
/// Of the `*_passphrase` keys.
pub const PASSPHRASE: &str = "qd_test_passphrase";
/// Logs in by password or key and may forward.
pub const USER: &str = "qd";
/// May log in, may not forward (`AllowTcpForwarding no`).
pub const NO_FORWARD_USER: &str = "qd_noforward";
/// Logs in only by keyboard-interactive, with the password.
pub const KEYBOARD_USER: &str = "qd_kbd";

/// `QD_TEST_SSH_ADDR`, else `127.0.0.1:52222`.
pub fn server() -> (String, u16) {
    let addr = std::env::var("QD_TEST_SSH_ADDR").unwrap_or_else(|_| "127.0.0.1:52222".into());
    let (host, port) = addr
        .rsplit_once(':')
        .expect("QD_TEST_SSH_ADDR is host:port");
    (
        host.to_owned(),
        port.parse().expect("QD_TEST_SSH_ADDR port"),
    )
}

/// `QD_TEST_SSH_KEYS`, else `docker/sshd/keys` of the repository, where the container writes
/// its keys on the first start.
pub fn keys_dir() -> PathBuf {
    std::env::var_os("QD_TEST_SSH_KEYS")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../docker/sshd/keys")
                .canonicalize()
                .unwrap_or_else(|_| panic!("{}", START))
        })
}

const START: &str = "no keys of the test SSH server in docker/sshd/keys; start it with \
                     `docker compose -f docker/compose.yml up -d --wait sshd`";

pub fn key(name: &str) -> PathBuf {
    let path = keys_dir().join(name);
    assert!(path.exists(), "{START} ({} is missing)", path.display());
    path
}

/// The server's host key as a known_hosts line holds it.
pub fn host_key() -> String {
    public_key("ssh_host_ed25519_key.pub")
}

pub fn inner_host_key() -> String {
    public_key("ssh_host_inner_ed25519_key.pub")
}

fn public_key(name: &str) -> String {
    let text = std::fs::read_to_string(key(name)).expect("host key");
    text.split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn config(user: &str, auth: SshAuth) -> SshConfig {
    let (host, port) = server();
    SshConfig {
        host,
        port: Some(port),
        user: user.to_owned(),
        auth,
        jump: None,
    }
}

/// The second server, reached through `jump`.
pub fn inner(user: &str, auth: SshAuth, jump: SshConfig) -> SshConfig {
    SshConfig {
        host: INNER.to_owned(),
        port: None,
        user: user.to_owned(),
        auth,
        jump: Some(Box::new(jump)),
    }
}

pub fn password() -> SecretString {
    SecretString::from(PASSWORD)
}

pub fn passphrase() -> SecretString {
    SecretString::from(PASSPHRASE)
}

/// The databases of the compose file as the SSH server sees them.
pub fn postgres() -> Target {
    Target {
        host: "postgres".into(),
        port: 5432,
    }
}

pub fn mysql() -> Target {
    Target {
        host: "mysql".into(),
        port: 3306,
    }
}

pub fn mariadb() -> Target {
    Target {
        host: "mariadb".into(),
        port: 3306,
    }
}

pub fn sqlserver() -> Target {
    Target {
        host: "sqlserver".into(),
        port: 1433,
    }
}

/// Only a file in `dir` that trusts the server's key at `host:port`; never the user's own.
pub fn known_hosts_for(dir: &Path, host: &str, port: u16) -> KnownHosts {
    let known = KnownHosts::with_files(None, Some(dir.join("known_hosts")));
    known.trust(host, port, &host_key()).expect("trust");
    known
}

pub fn known_hosts(dir: &Path) -> KnownHosts {
    let (host, port) = server();
    known_hosts_for(dir, &host, port)
}

/// Trusts both servers.
pub fn known_hosts_of_both(dir: &Path) -> KnownHosts {
    let known = known_hosts(dir);
    known.trust(INNER, 22, &inner_host_key()).expect("trust");
    known
}

/// A tunnel as user `qd` with the password, to `target`, trusting the server in `dir`.
pub async fn tunnel(dir: &Path, target: Target) -> Tunnel {
    Tunnel::open(
        &config(USER, SshAuth::Password),
        target,
        Some(&password()),
        &known_hosts(dir),
    )
    .await
    .unwrap_or_else(|error| {
        panic!("cannot open a tunnel through the test SSH server ({error}); {START}")
    })
}

/// PostgreSQL answers an SSLRequest with one byte, `S` in the compose file (`ssl = on`): proof that
/// bytes went through the tunnel to the server and back.
pub async fn ask_postgres(addr: SocketAddr) -> std::io::Result<u8> {
    let mut stream = TcpStream::connect(addr).await?;
    stream
        .write_all(&[0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f])
        .await?;
    let mut answer = [0];
    stream.read_exact(&mut answer).await?;
    Ok(answer[0])
}

/// `ssh-agent` of the system, on a socket of its own: never the user's agent.
pub struct Agent {
    child: Child,
    socket: PathBuf,
    _dir: TempDir,
}

impl Agent {
    pub async fn start(keys: &[PathBuf]) -> Self {
        let dir = TempDir::new("agent");
        let socket = dir.path().join("agent.sock");
        let child = Command::new("ssh-agent")
            .arg("-D")
            .arg("-a")
            .arg(&socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("ssh-agent");
        let started = Instant::now();
        while !socket.exists() {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "ssh-agent did not start"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        for key in keys {
            let status = Command::new("ssh-add")
                .arg("-q")
                .arg(key)
                .env("SSH_AUTH_SOCK", &socket)
                .stdin(Stdio::null())
                .status()
                .await
                .expect("ssh-add");
            assert!(status.success(), "ssh-add {}", key.display());
        }
        Self {
            child,
            socket,
            _dir: dir,
        }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn options(&self) -> TunnelOptions {
        TunnelOptions {
            agent_socket: Some(self.socket.clone()),
            ..TunnelOptions::default()
        }
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

/// A folder of its own under the system's temporary folder, removed on drop.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(name: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "qd-tunnel-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("temp dir");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Stands between the tunnel and the SSH server, so a test can drop the network ([`cut`]) or
/// make it silent without closing anything ([`freeze`]), as a laptop going to sleep does.
///
/// [`cut`]: Proxy::cut
/// [`freeze`]: Proxy::freeze
pub struct Proxy {
    addr: SocketAddr,
    frozen: Arc<AtomicBool>,
    cuts: watch::Sender<u64>,
    accepted: Arc<AtomicU64>,
    open: Arc<AtomicU64>,
    accepting: tokio::task::JoinHandle<()>,
}

impl Proxy {
    pub async fn start(upstream: (String, u16)) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let frozen = Arc::new(AtomicBool::new(false));
        let (cuts, _) = watch::channel(0);
        let accepted = Arc::new(AtomicU64::new(0));
        let open = Arc::new(AtomicU64::new(0));
        let accepting = tokio::spawn({
            let frozen = Arc::clone(&frozen);
            let accepted = Arc::clone(&accepted);
            let open = Arc::clone(&open);
            let cuts = cuts.clone();
            async move {
                while let Ok((client, _)) = listener.accept().await {
                    accepted.fetch_add(1, Ordering::SeqCst);
                    let Ok(server) = TcpStream::connect((upstream.0.as_str(), upstream.1)).await
                    else {
                        continue;
                    };
                    let (frozen, cuts) = (Arc::clone(&frozen), cuts.subscribe());
                    let open = Arc::clone(&open);
                    open.fetch_add(1, Ordering::SeqCst);
                    tokio::spawn(async move {
                        pipe(client, server, frozen, cuts).await;
                        open.fetch_sub(1, Ordering::SeqCst);
                    });
                }
            }
        });
        Self {
            addr,
            frozen,
            cuts,
            accepted,
            open,
            accepting,
        }
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// The connections so far, which is the number of SSH sessions asked for.
    pub fn connections(&self) -> u64 {
        self.accepted.load(Ordering::SeqCst)
    }

    /// The connections that neither side has closed.
    pub fn open(&self) -> u64 {
        self.open.load(Ordering::SeqCst)
    }

    /// Bytes stop flowing both ways; both sockets stay open.
    pub fn freeze(&self) {
        self.frozen.store(true, Ordering::SeqCst);
    }

    pub fn thaw(&self) {
        self.frozen.store(false, Ordering::SeqCst);
    }

    /// Closes every connection through the proxy now; later ones go through.
    pub fn cut(&self) {
        self.cuts.send_modify(|cuts| *cuts += 1);
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.accepting.abort();
        self.cut();
    }
}

async fn pipe(
    client: TcpStream,
    server: TcpStream,
    frozen: Arc<AtomicBool>,
    mut cuts: watch::Receiver<u64>,
) {
    let (mut client_read, mut client_write) = client.into_split();
    let (mut server_read, mut server_write) = server.into_split();
    let up = copy(&mut client_read, &mut server_write, &frozen);
    let down = copy(&mut server_read, &mut client_write, &frozen);
    tokio::select! {
        _ = async { tokio::join!(up, down) } => {}
        _ = cuts.changed() => {}
    }
}

async fn copy(
    from: &mut tokio::net::tcp::OwnedReadHalf,
    to: &mut tokio::net::tcp::OwnedWriteHalf,
    frozen: &AtomicBool,
) {
    let mut buffer = vec![0; 16 * 1024];
    loop {
        let read = match from.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        if frozen.load(Ordering::SeqCst) {
            // Swallowed, as a network that went away without a word.
            continue;
        }
        if to.write_all(&buffer[..read]).await.is_err() {
            break;
        }
    }
    let _ = to.shutdown().await;
}
