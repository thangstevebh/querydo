//! Two SSH servers of `docker/compose.yml` in a row, and the databases behind one session. The
//! second server has no port on this computer.

use std::time::{Duration, Instant};

use qd_core::{ConnectErrorKind, Error, SshAuth, SshConfig, SshHop, SshRoute, SshSecret, SshStage};
use qd_tunnel::testing::{self, INNER, Proxy, TempDir};
use qd_tunnel::{KnownHosts, Route, SshSecrets, SshSession, Target, TunnelOptions};
use secrecy::SecretString;
use tokio::net::TcpStream;

fn key_auth(name: &str) -> SshAuth {
    SshAuth::Key {
        path: testing::key(name),
    }
}

fn two(server: SshAuth, jump: SshAuth) -> SshConfig {
    testing::inner(testing::USER, server, testing::config(testing::USER, jump))
}

/// Secrets in the order of the fields: the server's, the jump host's.
async fn open_with(
    config: &SshConfig,
    secrets: (Option<&str>, Option<&str>),
    known: &KnownHosts,
    options: &TunnelOptions,
) -> Result<SshSession, Error> {
    let server = secrets.0.map(SecretString::from);
    let jump = secrets.1.map(SecretString::from);
    let secrets = SshSecrets {
        server: server.as_ref(),
        jump: jump.as_ref(),
    };
    let route = Route::resolve(&SshRoute::Server(config.clone()), options).await?;
    SshSession::open(&route, secrets, known, options).await
}

async fn open(
    config: &SshConfig,
    server: Option<&str>,
    jump: Option<&str>,
) -> Result<SshSession, Error> {
    let dir = TempDir::new("jump");
    let known = testing::known_hosts_of_both(dir.path());
    open_with(config, (server, jump), &known, &TunnelOptions::default()).await
}

async fn assert_forwards(session: &SshSession) {
    let tunnel = session.forward(&testing::postgres()).expect("forward");
    assert_eq!(
        testing::ask_postgres(tunnel.local_addr())
            .await
            .expect("through"),
        b'S'
    );
}

fn ssh_error(error: Error) -> (SshStage, SshHop, String) {
    match error {
        Error::Ssh {
            stage,
            hop,
            message,
        } => (stage, hop, message),
        other => panic!("expected an SSH error, got {other:?}"),
    }
}

async fn through_proxy(proxy: &Proxy, options: &TunnelOptions) -> SshSession {
    let dir = TempDir::new("jump-proxy");
    let known = testing::known_hosts_for(dir.path(), "127.0.0.1", proxy.port());
    known
        .trust(INNER, 22, &testing::inner_host_key())
        .expect("trust");
    let mut config = two(SshAuth::Password, SshAuth::Password);
    let jump = config.jump.as_mut().expect("jump");
    jump.host = "127.0.0.1".into();
    jump.port = Some(proxy.port());
    open_with(
        &config,
        (Some(testing::INNER_PASSWORD), Some(testing::PASSWORD)),
        &known,
        options,
    )
    .await
    .expect("open")
}

#[tokio::test(flavor = "multi_thread")]
async fn each_server_gets_its_own_login() {
    let by_password = two(SshAuth::Password, SshAuth::Password);
    let session = open(
        &by_password,
        Some(testing::INNER_PASSWORD),
        Some(testing::PASSWORD),
    )
    .await
    .expect("two passwords");
    assert_forwards(&session).await;

    let key_first = two(SshAuth::Password, key_auth("id_ed25519_passphrase"));
    let session = open(
        &key_first,
        Some(testing::INNER_PASSWORD),
        Some(testing::PASSPHRASE),
    )
    .await
    .expect("a key, then a password");
    assert_forwards(&session).await;

    let key_last = two(key_auth("id_rsa_passphrase"), SshAuth::Password);
    let session = open(
        &key_last,
        Some(testing::PASSPHRASE),
        Some(testing::PASSWORD),
    )
    .await
    .expect("a password, then a key");
    assert_forwards(&session).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_password_names_the_server_that_refused_it() {
    let config = two(SshAuth::Password, SshAuth::Password);
    let (inner, outer) = (testing::INNER_PASSWORD, testing::PASSWORD);

    // Swapped: neither server may be given the other's.
    let error = open(&config, Some(outer), Some(inner)).await.unwrap_err();
    assert_eq!(
        ssh_error(error),
        (
            SshStage::Auth,
            SshHop::Jump,
            "login failed for qd@127.0.0.1, the jump host: the server did not accept the password"
                .to_owned()
        )
    );
    let error = open(&config, Some(outer), Some(outer)).await.unwrap_err();
    assert_eq!(
        ssh_error(error),
        (
            SshStage::Auth,
            SshHop::Last,
            "login failed for qd@sshd-inner, reached through 127.0.0.1: the server did not \
             accept the password"
                .to_owned()
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_secret_says_whose_it_is() {
    let config = two(SshAuth::Password, key_auth("id_ed25519_passphrase"));
    assert_eq!(
        open(&config, Some(testing::INNER_PASSWORD), None)
            .await
            .unwrap_err(),
        Error::SshSecretMissing {
            hop: SshHop::Jump,
            secret: SshSecret::Passphrase {
                key: testing::key("id_ed25519_passphrase"),
            },
        }
    );
    assert_eq!(
        open(&config, None, Some(testing::PASSPHRASE))
            .await
            .unwrap_err(),
        Error::SshSecretMissing {
            hop: SshHop::Last,
            secret: SshSecret::Password {
                user: "qd".into(),
                host: INNER.into(),
            },
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_key_of_the_second_server_is_asked_about_too() {
    let dir = TempDir::new("jump-unknown");
    let known = testing::known_hosts(dir.path());
    let config = two(key_auth("id_ed25519"), key_auth("id_ed25519"));
    let options = TunnelOptions::default();

    let error = open_with(&config, (None, None), &known, &options)
        .await
        .unwrap_err();
    let Error::HostKeyUnknown {
        host,
        port,
        through,
        key,
        ..
    } = error
    else {
        panic!("expected an unknown host key, got {error:?}");
    };
    assert_eq!((host.as_str(), port), (INNER, 22));
    assert_eq!(through.as_deref(), Some("127.0.0.1"));
    assert_eq!(*key, testing::inner_host_key());

    known.trust(&host, port, &key).expect("trust");
    let session = open_with(&config, (None, None), &known, &options)
        .await
        .expect("trusted");
    assert_forwards(&session).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_key_of_the_second_server_is_refused() {
    let dir = TempDir::new("jump-changed");
    let known = testing::known_hosts(dir.path());
    known
        .trust(INNER, 22, &testing::host_key())
        .expect("another key");
    let config = two(key_auth("id_ed25519"), key_auth("id_ed25519"));
    let error = open_with(&config, (None, None), &known, &TunnelOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::HostKeyChanged { host, port: 22, revoked: false, .. } if host == INNER),
        "{error:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_cannot_be_reached_is_named_with_the_way_to_it() {
    let mut config = two(key_auth("id_ed25519"), key_auth("id_ed25519"));
    config.host = "nowhere.invalid".into();
    let (stage, hop, message) = ssh_error(open(&config, None, None).await.unwrap_err());
    assert_eq!((stage, hop), (SshStage::Connect, SshHop::Last));
    assert!(
        message.starts_with("cannot reach nowhere.invalid:22 through 127.0.0.1: "),
        "{message}"
    );

    config.host = "postgres".into();
    config.port = Some(2222);
    assert_eq!(
        ssh_error(open(&config, None, None).await.unwrap_err()),
        (
            SshStage::Connect,
            SshHop::Last,
            "cannot reach postgres:2222 through 127.0.0.1: connection refused".to_owned()
        )
    );

    let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = closed.local_addr().expect("addr").port();
    drop(closed);
    let mut config = two(key_auth("id_ed25519"), key_auth("id_ed25519"));
    let jump = config.jump.as_mut().expect("jump");
    jump.host = "127.0.0.1".into();
    jump.port = Some(port);
    let (stage, hop, message) = ssh_error(open(&config, None, None).await.unwrap_err());
    assert_eq!((stage, hop), (SshStage::Connect, SshHop::Jump));
    assert!(
        message.eq_ignore_ascii_case(&format!(
            "cannot reach the jump host 127.0.0.1:{port}: connection refused"
        )),
        "{message}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_jump_host_that_does_not_forward_is_the_one_named() {
    let mut config = two(key_auth("id_ed25519"), key_auth("id_ed25519"));
    config.jump.as_mut().expect("jump").user = testing::NO_FORWARD_USER.into();
    assert_eq!(
        ssh_error(open(&config, None, None).await.unwrap_err()),
        (
            SshStage::Channel,
            SshHop::Jump,
            "127.0.0.1 refused to forward to sshd-inner:22: administratively prohibited".to_owned()
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn something_else_than_ssh_behind_the_jump_host() {
    let mut config = two(key_auth("id_ed25519"), key_auth("id_ed25519"));
    config.host = "postgres".into();
    config.port = Some(5432);
    let options = TunnelOptions {
        connect_timeout: Duration::from_secs(3),
        ..TunnelOptions::default()
    };
    let dir = TempDir::new("jump-not-ssh");
    let known = testing::known_hosts_of_both(dir.path());
    let error = open_with(&config, (None, None), &known, &options)
        .await
        .unwrap_err();
    let (stage, hop, message) = ssh_error(error);
    assert_eq!((stage, hop), (SshStage::Connect, SshHop::Last));
    assert!(
        message.starts_with("cannot reach postgres:5432 through 127.0.0.1: "),
        "{message}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_the_last_server_cannot_reach_names_that_server() {
    let config = two(key_auth("id_ed25519"), key_auth("id_ed25519"));
    let session = open(&config, None, None).await.expect("open");
    let tunnel = session
        .forward(&Target {
            host: "postgres".into(),
            port: 1,
        })
        .expect("forward");
    let _ = testing::ask_postgres(tunnel.local_addr()).await;
    assert_eq!(
        tunnel.take_refusal(),
        Some(Error::Connect {
            kind: ConnectErrorKind::Network,
            message: "connection refused by postgres:1, through sshd-inner".into(),
        })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn when_the_first_server_goes_both_are_gone_and_it_is_the_one_named() {
    let proxy = Proxy::start(testing::server()).await;
    let session = through_proxy(&proxy, &TunnelOptions::default()).await;
    let tunnel = session.forward(&testing::postgres()).expect("forward");
    let watch = tunnel.watch();
    assert_forwards(&session).await;
    assert!(!watch.is_closed());

    proxy.cut();
    tokio::time::timeout(Duration::from_secs(5), tunnel.closed())
        .await
        .expect("closed");
    let message = watch.lost_message().expect("a reason");
    assert!(
        message.starts_with("the SSH connection to 127.0.0.1 closed ("),
        "{message}"
    );
    assert!(session.downgrade().upgrade().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_network_gone_silent_names_the_first_server() {
    let options = TunnelOptions {
        keepalive_interval: Duration::from_millis(300),
        keepalive_max: 2,
        ..TunnelOptions::default()
    };
    let proxy = Proxy::start(testing::server()).await;
    let session = through_proxy(&proxy, &options).await;
    let tunnel = session.forward(&testing::postgres()).expect("forward");
    proxy.freeze();
    tokio::time::timeout(Duration::from_secs(10), tunnel.closed())
        .await
        .expect("closed");
    assert_eq!(
        tunnel.watch().lost_message().as_deref(),
        Some("the SSH connection to 127.0.0.1 closed (no reply to 2 keepalives)")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn three_databases_share_one_session() {
    let proxy = Proxy::start(testing::server()).await;
    let session = through_proxy(&proxy, &TunnelOptions::default()).await;
    let postgres = session.forward(&testing::postgres()).expect("postgres");
    let mysql = session.forward(&testing::mysql()).expect("mysql");
    let mariadb = session.forward(&testing::mariadb()).expect("mariadb");
    let again = session
        .forward(&testing::postgres())
        .expect("postgres again");
    assert_eq!(postgres.local_addr(), again.local_addr());
    assert_ne!(postgres.local_addr(), mysql.local_addr());
    assert_ne!(mysql.local_addr(), mariadb.local_addr());
    assert_eq!(proxy.connections(), 1);

    // A database that goes does not take the others with it.
    let gone = mysql.local_addr();
    drop(mysql);
    assert_port_closes(gone).await;
    assert_forwards(&session).await;

    // The session lives as long as one of its databases is in use, without a handle on it.
    let weak = session.downgrade();
    drop(session);
    assert!(weak.upgrade().is_some());
    drop((postgres, again));
    assert!(weak.upgrade().is_some());
    let last = mariadb.local_addr();
    let watch = mariadb.watch();
    drop(mariadb);
    assert!(weak.upgrade().is_none());
    assert_port_closes(last).await;
    let started = Instant::now();
    while !watch.is_closed() {
        assert!(started.elapsed() < Duration::from_secs(5), "still open");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn assert_port_closes(addr: std::net::SocketAddr) {
    let started = Instant::now();
    while TcpStream::connect(addr).await.is_ok() {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{addr} still listens"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_stays_with_the_database_it_is_about() {
    let config = two(key_auth("id_ed25519"), key_auth("id_ed25519"));
    let session = open(&config, None, None).await.expect("open");
    let closed = |port| Target {
        host: "postgres".into(),
        port,
    };
    let (one, two) = (
        session.forward(&closed(1)).expect("one"),
        session.forward(&closed(2)).expect("two"),
    );
    let well = session.forward(&testing::postgres()).expect("well");
    let (_, _, answer) = tokio::join!(
        testing::ask_postgres(one.local_addr()),
        testing::ask_postgres(two.local_addr()),
        testing::ask_postgres(well.local_addr()),
    );
    assert_eq!(answer.expect("through"), b'S');
    for (tunnel, port) in [(&one, 1), (&two, 2)] {
        let message = tunnel.take_refusal().expect("a refusal").to_string();
        assert!(
            message.contains(&format!("by postgres:{port}, through")),
            "{message}"
        );
        assert_eq!(tunnel.take_refusal(), None);
    }
    assert_eq!(well.take_refusal(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_login_at_the_second_server_leaves_no_session_at_the_first() {
    let proxy = Proxy::start(testing::server()).await;
    let dir = TempDir::new("jump-left");
    let known = testing::known_hosts_for(dir.path(), "127.0.0.1", proxy.port());
    known
        .trust(INNER, 22, &testing::inner_host_key())
        .expect("trust");
    let mut config = two(SshAuth::Password, key_auth("id_ed25519"));
    let jump = config.jump.as_mut().expect("jump");
    jump.host = "127.0.0.1".into();
    jump.port = Some(proxy.port());
    let error = open_with(
        &config,
        (Some("not-it"), None),
        &known,
        &TunnelOptions::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(ssh_error(error).1, SshHop::Last);
    let started = Instant::now();
    while proxy.open() > 0 {
        assert!(started.elapsed() < Duration::from_secs(5), "still open");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// At whatever point the user cancels: on the way to the first server, between the two, or in
/// the login to the second.
#[tokio::test(flavor = "multi_thread")]
async fn giving_up_while_connecting_leaves_no_session() {
    let proxy = Proxy::start(testing::server()).await;
    let options = TunnelOptions::default();
    let mut given_up = 0;
    for delay in (0..15).map(|step| Duration::from_millis(step * 12)) {
        let opening = through_proxy(&proxy, &options);
        if tokio::time::timeout(delay, opening).await.is_err() {
            given_up += 1;
        }
    }
    assert!(given_up > 3, "{given_up}");
    let started = Instant::now();
    while proxy.open() > 0 {
        assert!(started.elapsed() < Duration::from_secs(5), "still open");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
