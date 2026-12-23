//! Tunnels through the SSH server of `docker/compose.yml`: every way to log in, every host key
//! case, channels the server refuses, and the ways a tunnel ends.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use qd_core::{ConnectErrorKind, Error, SshAuth, SshHop, SshSecret, SshStage};
use qd_tunnel::testing::{self, Agent, Proxy, TempDir};
use qd_tunnel::{HostKeyStatus, KnownHosts, PublicKey, Target, Tunnel, TunnelOptions};
use secrecy::SecretString;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn open(auth: SshAuth, user: &str, secret: Option<&str>) -> Result<Tunnel, Error> {
    let dir = TempDir::new("open");
    let secret = secret.map(SecretString::from);
    Tunnel::open(
        &testing::config(user, auth),
        testing::postgres(),
        secret.as_ref(),
        &testing::known_hosts(dir.path()),
    )
    .await
}

fn key_auth(name: &str) -> SshAuth {
    SshAuth::Key {
        path: testing::key(name),
    }
}

async fn assert_forwards(tunnel: &Tunnel) {
    assert_eq!(
        testing::ask_postgres(tunnel.local_addr())
            .await
            .expect("through"),
        b'S'
    );
}

fn auth_message(error: Error) -> String {
    match error {
        Error::Ssh {
            stage: SshStage::Auth,
            message,
            ..
        } => message,
        other => panic!("expected an SSH login error, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn password_login_forwards_to_the_database() {
    let tunnel = open(SshAuth::Password, testing::USER, Some(testing::PASSWORD))
        .await
        .expect("open");
    assert!(tunnel.local_addr().ip().is_loopback());
    assert_ne!(tunnel.local_addr().port(), 0);
    assert_forwards(&tunnel).await;
    assert_forwards(&tunnel).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn keyboard_interactive_answers_the_password() {
    let tunnel = open(
        SshAuth::Password,
        testing::KEYBOARD_USER,
        Some(testing::PASSWORD),
    )
    .await
    .expect("open");
    assert_forwards(&tunnel).await;

    let error = open(SshAuth::Password, testing::KEYBOARD_USER, Some("not-it"))
        .await
        .unwrap_err();
    assert_eq!(
        auth_message(error),
        "login failed for qd_kbd@127.0.0.1: the server did not accept the password"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_password_is_refused_without_echoing_it() {
    let error = open(SshAuth::Password, testing::USER, Some("wrong-secret-4711"))
        .await
        .unwrap_err();
    let text = error.to_string();
    assert!(!text.contains("wrong-secret-4711"), "{text}");
    assert_eq!(
        auth_message(error),
        "login failed for qd@127.0.0.1: the server did not accept the password"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_password_is_asked_for() {
    let error = open(SshAuth::Password, testing::USER, None)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        Error::SshSecretMissing {
            hop: SshHop::Last,
            secret: SshSecret::Password {
                user: "qd".into(),
                host: "127.0.0.1".into(),
            },
        }
    );
    assert_eq!(
        error.to_string(),
        "ssh: the login to qd@127.0.0.1 needs a password"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_without_a_passphrase_log_in() {
    for name in [
        "id_ed25519",
        "id_rsa",
        "id_rsa_pem",
        "id_ecdsa",
        "id_ecdsa_short",
    ] {
        let tunnel = open(key_auth(name), testing::USER, None)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_forwards(&tunnel).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_with_a_passphrase_log_in_with_it() {
    for name in [
        "id_ed25519_passphrase",
        "id_rsa_passphrase",
        "id_ecdsa_passphrase",
        "id_ecdsa_short_passphrase",
    ] {
        let tunnel = open(key_auth(name), testing::USER, Some(testing::PASSPHRASE))
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_forwards(&tunnel).await;

        let error = open(key_auth(name), testing::USER, None).await.unwrap_err();
        assert_eq!(
            error,
            Error::SshSecretMissing {
                hop: SshHop::Last,
                secret: SshSecret::Passphrase {
                    key: testing::key(name),
                },
            },
            "{name}"
        );

        let error = open(key_auth(name), testing::USER, Some("not-it"))
            .await
            .unwrap_err();
        assert!(
            auth_message(error).ends_with("the passphrase is wrong"),
            "{name}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_the_server_does_not_know_is_refused() {
    let error = open(key_auth("id_ed25519_refused"), testing::USER, None)
        .await
        .unwrap_err();
    assert_eq!(
        auth_message(error),
        format!(
            "login failed for qd@127.0.0.1: tried the key {}; the server did not accept it",
            testing::key("id_ed25519_refused").display()
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_file_that_cannot_be_read_says_so() {
    let dir = TempDir::new("badkey");
    let missing = dir.path().join("id_missing");
    let error = open(
        SshAuth::Key {
            path: missing.clone(),
        },
        testing::USER,
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(
        auth_message(error),
        format!(
            "cannot read the key {}: no such file or directory",
            missing.display()
        )
    );

    let garbage = dir.path().join("id_garbage");
    std::fs::write(&garbage, "not a key\n").unwrap();
    let error = open(SshAuth::Key { path: garbage }, testing::USER, None)
        .await
        .unwrap_err();
    assert!(auth_message(error).starts_with("cannot read the key "));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_may_not_take_passwords() {
    // qd_kbd logs in by keyboard-interactive only; a key login is refused outright.
    let error = open(key_auth("id_ed25519"), testing::KEYBOARD_USER, None)
        .await
        .unwrap_err();
    assert!(
        auth_message(error).contains("the server did not accept it"),
        "a key the user does not have"
    );
}

async fn open_with(options: &TunnelOptions, auth: SshAuth) -> Result<Tunnel, Error> {
    let dir = TempDir::new("open-with");
    Tunnel::open_with(
        &testing::config(testing::USER, auth),
        testing::postgres(),
        None,
        &testing::known_hosts(dir.path()),
        options,
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_keys_log_in() {
    let agent = Agent::start(&[testing::key("id_ed25519_refused"), testing::key("id_rsa")]).await;
    let tunnel = open_with(&agent.options(), SshAuth::Agent)
        .await
        .expect("open");
    assert_forwards(&tunnel).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_failures_say_what_was_tried() {
    let empty = Agent::start(&[]).await;
    let error = open_with(&empty.options(), SshAuth::Agent)
        .await
        .unwrap_err();
    assert_eq!(
        auth_message(error),
        "login failed for qd@127.0.0.1: the SSH agent has no keys"
    );

    let refused = Agent::start(&[testing::key("id_ed25519_refused")]).await;
    let error = open_with(&refused.options(), SshAuth::Agent)
        .await
        .unwrap_err();
    assert_eq!(
        auth_message(error),
        "login failed for qd@127.0.0.1: tried the key of the SSH agent; the server did not \
         accept it"
    );

    let dir = TempDir::new("noagent");
    let gone = TunnelOptions {
        agent_socket: Some(dir.path().join("none.sock")),
        ..TunnelOptions::default()
    };
    let error = open_with(&gone, SshAuth::Agent).await.unwrap_err();
    assert!(
        auth_message(error).contains("cannot reach the SSH agent at "),
        "a socket that does not exist"
    );
}

fn server_key() -> PublicKey {
    PublicKey::from_openssh(&testing::host_key()).unwrap()
}

/// A key the server does not have, of the same type as its host key.
const OTHER_ED25519: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIN+Wjn4+4Fcvl2JlKpggT+wCRxpSvtqqpVrQrKN1/A22";

fn server_name() -> String {
    let (host, port) = testing::server();
    format!("[{host}]:{port}")
}

async fn open_checked(known: &KnownHosts) -> Result<Tunnel, Error> {
    Tunnel::open(
        &testing::config(testing::USER, SshAuth::Password),
        testing::postgres(),
        Some(&testing::password()),
        known,
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_host_key_is_reported_then_trusted() {
    let dir = TempDir::new("unknown");
    let own = dir.path().join("querydo").join("known_hosts");
    let known =
        KnownHosts::with_files(Some(dir.path().join("user_known_hosts")), Some(own.clone()));

    let error = open_checked(&known).await.unwrap_err();
    let Error::HostKeyUnknown {
        host,
        port,
        key_type,
        fingerprint,
        key,
        through: None,
    } = error.clone()
    else {
        panic!("expected an unknown host key, got {error:?}");
    };
    let (server_host, server_port) = testing::server();
    assert_eq!((host.as_str(), port), (server_host.as_str(), server_port));
    assert_eq!(key_type, "ED25519");
    assert_eq!(*key, testing::host_key());
    assert_eq!(fingerprint, qd_tunnel::fingerprint(&server_key()));
    let keygen = std::process::Command::new("ssh-keygen")
        .arg("-l")
        .arg("-f")
        .arg(testing::key("ssh_host_ed25519_key.pub"))
        .output()
        .expect("ssh-keygen");
    assert!(
        String::from_utf8_lossy(&keygen.stdout).contains(&fingerprint),
        "the fingerprint ssh-keygen prints"
    );
    assert!(error.to_string().contains(&fingerprint));
    assert!(
        !own.exists(),
        "nothing is written before the user trusts the key"
    );

    known.trust(&host, port, &key).expect("trust");
    known
        .trust(&host, port, &key)
        .expect("trusting twice changes nothing");
    let text = std::fs::read_to_string(&own).unwrap();
    assert_eq!(text, format!("{} {key}\n", server_name()));
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&own), 0o600);
    assert_eq!(mode(own.parent().unwrap()), 0o700);
    assert!(
        !dir.path().join("user_known_hosts").exists(),
        "the user's own file is never written"
    );

    let tunnel = open_checked(&known).await.expect("open once trusted");
    assert_forwards(&tunnel).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_in_the_users_file_is_known() {
    let dir = TempDir::new("userfile");
    let user = dir.path().join("known_hosts");
    std::fs::write(
        &user,
        format!(
            "# comment\n\nother.example.com {OTHER_ED25519}\n{} {}\n",
            server_name(),
            testing::host_key()
        ),
    )
    .unwrap();
    let own = dir.path().join("own_known_hosts");
    let known = KnownHosts::with_files(Some(user), Some(own.clone()));
    assert_eq!(
        known.check(&testing::server().0, testing::server().1, &server_key()),
        Ok(HostKeyStatus::Known)
    );
    let tunnel = open_checked(&known).await.expect("open");
    assert_forwards(&tunnel).await;
    assert!(!own.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_key_is_refused_with_its_file_and_line() {
    let dir = TempDir::new("changed");
    let user = dir.path().join("known_hosts");
    std::fs::write(
        &user,
        format!(
            "# comment\nother.example.com {}\n{} {OTHER_ED25519}\n",
            testing::host_key(),
            server_name()
        ),
    )
    .unwrap();
    let known = KnownHosts::with_files(Some(user.clone()), Some(dir.path().join("own")));
    let error = open_checked(&known).await.unwrap_err();
    let (host, port) = testing::server();
    assert_eq!(
        error,
        Error::HostKeyChanged {
            host: host.clone(),
            port,
            key_type: "ED25519".into(),
            fingerprint: qd_tunnel::fingerprint(&server_key()),
            file: user.clone(),
            line: 3,
            revoked: false,
        }
    );
    assert_eq!(
        error.to_string(),
        format!(
            "ssh: the key of {host}:{port} changed; the saved key is on line 3 of {}. If the new \
             key is expected, delete that line and connect again",
            user.display()
        )
    );
    let refused = known.trust(&host, port, &testing::host_key()).unwrap_err();
    assert!(
        refused.to_string().contains("does not replace it"),
        "{refused}"
    );
    assert!(!dir.path().join("own").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_key_is_refused_even_when_listed() {
    let dir = TempDir::new("revoked");
    let user = dir.path().join("known_hosts");
    std::fs::write(
        &user,
        format!(
            "{name} {key}\n@revoked * {key}\n",
            name = server_name(),
            key = testing::host_key()
        ),
    )
    .unwrap();
    let known = KnownHosts::with_files(Some(user.clone()), None);
    let error = open_checked(&known).await.unwrap_err();
    assert!(
        matches!(
            &error,
            Error::HostKeyChanged { file, line: 2, revoked: true, .. } if *file == user
        ),
        "{error:?}"
    );
    assert!(error.to_string().contains("is revoked on line 2"));
}

#[tokio::test(flavor = "multi_thread")]
async fn hashed_lines_are_read() {
    let dir = TempDir::new("hashed");
    let user = dir.path().join("known_hosts");
    std::fs::write(
        &user,
        format!("{} {}\n", server_name(), testing::host_key()),
    )
    .unwrap();
    let status = std::process::Command::new("ssh-keygen")
        .arg("-H")
        .arg("-f")
        .arg(&user)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("ssh-keygen -H");
    assert!(status.success());
    let text = std::fs::read_to_string(&user).unwrap();
    assert!(text.starts_with("|1|"), "{text}");
    assert!(!text.contains("127.0.0.1"));

    let tunnel = open_checked(&KnownHosts::with_files(Some(user), None))
        .await
        .expect("open");
    assert_forwards(&tunnel).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_known_by_another_key_type_is_unknown_not_changed() {
    let dir = TempDir::new("othertype");
    let user = dir.path().join("known_hosts");
    let rsa = std::fs::read_to_string(testing::key("id_rsa.pub")).unwrap();
    std::fs::write(&user, format!("{} {rsa}", server_name())).unwrap();
    let error = open_checked(&KnownHosts::with_files(Some(user), None))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::HostKeyUnknown { .. }), "{error:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_known_hosts_file_that_cannot_be_read_stops_the_login() {
    let dir = TempDir::new("unreadable");
    let user = dir.path().join("known_hosts");
    std::fs::write(&user, "").unwrap();
    std::fs::set_permissions(&user, std::fs::Permissions::from_mode(0o000)).unwrap();
    let error = open_checked(&KnownHosts::with_files(Some(user.clone()), None))
        .await
        .unwrap_err();
    std::fs::set_permissions(&user, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        error,
        Error::Ssh {
            stage: SshStage::HostKey,
            hop: SshHop::Last,
            message: format!("cannot read {}: permission denied", user.display()),
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_will_not_forward_is_named() {
    let tunnel = open(
        SshAuth::Password,
        testing::NO_FORWARD_USER,
        Some(testing::PASSWORD),
    )
    .await
    .expect("the login works");
    let answer = testing::ask_postgres(tunnel.local_addr()).await;
    assert!(answer.is_err(), "the connection is closed: {answer:?}");
    assert_eq!(
        tunnel.take_refusal(),
        Some(Error::Ssh {
            stage: SshStage::Channel,
            hop: SshHop::Last,
            message: "127.0.0.1 refused to forward to postgres:5432: administratively prohibited"
                .into(),
        })
    );
    assert_eq!(tunnel.take_refusal(), None, "taken once");
}

async fn tunnel_to(target: Target) -> (Tunnel, TempDir) {
    let dir = TempDir::new("target");
    let tunnel = testing::tunnel(dir.path(), target).await;
    (tunnel, dir)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_the_server_cannot_reach_is_named() {
    let (tunnel, _dir) = tunnel_to(Target {
        host: "postgres".into(),
        port: 5433,
    })
    .await;
    assert!(testing::ask_postgres(tunnel.local_addr()).await.is_err());
    assert_eq!(
        tunnel.take_refusal(),
        Some(Error::Connect {
            kind: ConnectErrorKind::Network,
            message: "connection refused by postgres:5433, through 127.0.0.1".into(),
        })
    );

    let (tunnel, _dir) = tunnel_to(Target {
        host: "nowhere.invalid".into(),
        port: 5432,
    })
    .await;
    assert!(testing::ask_postgres(tunnel.local_addr()).await.is_err());
    let refusal = tunnel.take_refusal().expect("a refusal");
    let Error::Connect {
        kind: ConnectErrorKind::Network,
        message,
    } = &refusal
    else {
        panic!("{refusal:?}");
    };
    assert!(
        message.starts_with("cannot reach nowhere.invalid:5432 through 127.0.0.1"),
        "{message}"
    );
}

/// OpenSSH's `MaxSessions` counts shells, not forwarded channels: the server allows 10, and
/// 12 connections stay open at once through one tunnel.
#[tokio::test(flavor = "multi_thread")]
async fn twelve_connections_share_one_tunnel() {
    let (tunnel, _dir) = tunnel_to(testing::postgres()).await;
    let mut open = Vec::new();
    for _ in 0..12 {
        let mut stream = TcpStream::connect(tunnel.local_addr()).await.unwrap();
        stream
            .write_all(&[0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f])
            .await
            .unwrap();
        let mut answer = [0];
        stream.read_exact(&mut answer).await.unwrap();
        assert_eq!(answer[0], b'S');
        open.push(stream);
    }
    assert_eq!(open.len(), 12);
    assert_forwards(&tunnel).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_server_is_named() {
    let dir = TempDir::new("unreachable");
    let known = testing::known_hosts(dir.path());
    let config = |host: &str, port: u16| qd_core::SshConfig {
        host: host.into(),
        port: Some(port),
        user: "qd".into(),
        auth: SshAuth::Password,
        jump: None,
    };
    // Nothing listens on port 1; a port freed by this test could be taken by another one.
    let port = 1;
    let error = Tunnel::open(
        &config("127.0.0.1", port),
        testing::postgres(),
        Some(&testing::password()),
        &known,
    )
    .await
    .unwrap_err();
    assert_eq!(
        error,
        Error::Ssh {
            stage: SshStage::Connect,
            hop: SshHop::Last,
            message: format!("cannot reach 127.0.0.1:{port}: connection refused"),
        }
    );
    assert_eq!(
        error.to_string(),
        format!("ssh: cannot reach 127.0.0.1:{port}: connection refused")
    );

    let error = Tunnel::open(
        &config("nowhere.invalid", 22),
        testing::postgres(),
        Some(&testing::password()),
        &known,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&error, Error::Ssh { stage: SshStage::Connect, message, .. } if message.starts_with("cannot resolve nowhere.invalid: ")),
        "{error:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_silent_server_times_out() {
    let dir = TempDir::new("silent");
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    let held = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = silent.accept().await {
            held.push(socket);
        }
    });
    let started = Instant::now();
    let error = Tunnel::open_with(
        &qd_core::SshConfig {
            host: "127.0.0.1".into(),
            port: Some(port),
            user: "qd".into(),
            auth: SshAuth::Password,
            jump: None,
        },
        testing::postgres(),
        Some(&testing::password()),
        &testing::known_hosts(dir.path()),
        &TunnelOptions {
            connect_timeout: Duration::from_secs(1),
            ..TunnelOptions::default()
        },
    )
    .await
    .unwrap_err();
    held.abort();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(
        error,
        Error::Ssh {
            stage: SshStage::Connect,
            hop: SshHop::Last,
            message: format!("cannot reach 127.0.0.1:{port}: timed out after 1 s"),
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_is_not_ssh_fails_to_connect() {
    let dir = TempDir::new("notssh");
    let error = Tunnel::open_with(
        &qd_core::SshConfig {
            host: "127.0.0.1".into(),
            port: Some(55432),
            user: "qd".into(),
            auth: SshAuth::Password,
            jump: None,
        },
        testing::postgres(),
        Some(&testing::password()),
        &testing::known_hosts(dir.path()),
        &TunnelOptions {
            connect_timeout: Duration::from_secs(5),
            ..TunnelOptions::default()
        },
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&error, Error::Ssh { stage: SshStage::Connect, message, .. } if message.starts_with("cannot reach 127.0.0.1:55432: ")),
        "{error:?}"
    );
}

async fn through_proxy(proxy: &Proxy, options: &TunnelOptions) -> (Tunnel, TempDir) {
    let dir = TempDir::new("proxy");
    let known = testing::known_hosts_for(dir.path(), "127.0.0.1", proxy.port());
    let tunnel = Tunnel::open_with(
        &qd_core::SshConfig {
            host: "127.0.0.1".into(),
            port: Some(proxy.port()),
            user: testing::USER.into(),
            auth: SshAuth::Password,
            jump: None,
        },
        testing::postgres(),
        Some(&testing::password()),
        &known,
        options,
    )
    .await
    .expect("open through the proxy");
    (tunnel, dir)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_network_closes_the_tunnel() {
    let proxy = Proxy::start(testing::server()).await;
    let (tunnel, _dir) = through_proxy(&proxy, &TunnelOptions::default()).await;
    assert_forwards(&tunnel).await;
    let watch = tunnel.watch();
    assert!(!watch.is_closed());

    proxy.cut();
    tokio::time::timeout(Duration::from_secs(5), tunnel.closed())
        .await
        .expect("closed soon after the network dropped");
    assert!(watch.is_closed());
    let message = watch.lost_message().expect("a reason");
    assert!(
        message.starts_with("the SSH connection to 127.0.0.1 closed ("),
        "{message}"
    );
    assert!(testing::ask_postgres(tunnel.local_addr()).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn unanswered_keepalives_close_the_tunnel() {
    let proxy = Proxy::start(testing::server()).await;
    let options = TunnelOptions {
        keepalive_interval: Duration::from_millis(200),
        keepalive_max: 3,
        ..TunnelOptions::default()
    };
    let (tunnel, _dir) = through_proxy(&proxy, &options).await;
    assert_forwards(&tunnel).await;

    let started = Instant::now();
    proxy.freeze();
    tokio::time::timeout(Duration::from_secs(10), tunnel.closed())
        .await
        .expect("closed after the keepalives went unanswered");
    assert!(started.elapsed() >= Duration::from_millis(600));
    assert_eq!(
        tunnel.watch().lost_message().as_deref(),
        Some("the SSH connection to 127.0.0.1 closed (no reply to 3 keepalives)")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn keepalives_keep_an_idle_tunnel_open() {
    let proxy = Proxy::start(testing::server()).await;
    let options = TunnelOptions {
        keepalive_interval: Duration::from_millis(100),
        keepalive_max: 2,
        ..TunnelOptions::default()
    };
    let (tunnel, _dir) = through_proxy(&proxy, &options).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!tunnel.watch().is_closed());
    assert_forwards(&tunnel).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_last_clone_closes_the_port() {
    let (tunnel, _dir) = tunnel_to(testing::postgres()).await;
    let addr = tunnel.local_addr();
    let watch = tunnel.watch();
    let clone = tunnel.clone();
    drop(tunnel);
    assert_eq!(
        testing::ask_postgres(addr).await.expect("a clone keeps it"),
        b'S'
    );

    let mut held = TcpStream::connect(addr).await.unwrap();
    drop(clone);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !watch.is_closed() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("closed without waiting");
    assert_eq!(watch.close_reason().as_deref(), Some("closed by querydo"));
    assert!(
        TcpStream::connect(addr).await.is_err(),
        "the port is closed"
    );
    let mut rest = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(5), held.read_to_end(&mut rest)).await;
    assert!(
        matches!(read, Ok(Ok(0)) | Ok(Err(_))),
        "an open connection ends with the tunnel: {read:?}"
    );
}
