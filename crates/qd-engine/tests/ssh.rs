//! Sessions and metadata through the SSH servers of `docker/compose.yml`: one SSH session per way
//! to the servers, shared by the databases behind it and closed with the last user; refusals and
//! lost sessions reported as the app words them.

use std::time::{Duration, Instant};

use qd_core::{
    ConnectErrorKind, ConnectionConfig, Error, SshAuth, SshConfig, SshHop, SshRoute, SshStage,
    TlsConfig, TlsMode, TlsProblem, Value,
};
use qd_driver::tls::testing::cert;
use qd_engine::{Engine, RunState, Secrets, SessionHandle, SessionOptions, Settings};
use qd_tunnel::testing::{self, Proxy, TempDir};
use qd_tunnel::{KnownHosts, TunnelOptions};
use secrecy::SecretString;

/// The databases of the compose file, by the names the SSH server knows them by.
fn postgres_via(ssh: impl Into<SshRoute>) -> ConnectionConfig {
    let (mut config, _) =
        ConnectionConfig::from_url("postgres://qd@postgres:5432/qd_test").unwrap();
    config.ssh = Some(ssh.into());
    config
}

fn mysql_via(ssh: impl Into<SshRoute>) -> ConnectionConfig {
    let (mut config, _) = ConnectionConfig::from_url("mysql://qd@mysql:3306/qd_test").unwrap();
    config.ssh = Some(ssh.into());
    config
}

fn ssh() -> SshConfig {
    testing::config(testing::USER, SshAuth::Password)
}

fn secrets() -> Secrets {
    Secrets {
        database: Some(SecretString::from("qd_test")),
        ssh: Some(testing::password()),
        ssh_jump: None,
    }
}

fn engine(known: KnownHosts) -> Engine {
    Engine::with_default_drivers(Settings::default()).with_known_hosts(known)
}

async fn open(engine: &Engine, config: &ConnectionConfig) -> SessionHandle {
    engine
        .open(config, &secrets(), engine.session_options())
        .await
        .unwrap_or_else(|error| panic!("cannot open through the test SSH server: {error}"))
}

async fn int(session: &SessionHandle, sql: &str) -> i64 {
    let mut run = session.run(sql).await.unwrap();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Done, "{sql}");
    match run.buffer().rows(0..1).get(0).map(|row| &row[..]) {
        Some([Value::Int(n)]) => *n,
        other => panic!("{sql}: expected one Int, got {other:?}"),
    }
}

async fn failure(session: &SessionHandle, sql: &str) -> Error {
    let mut run = session.run(sql).await.unwrap();
    match run.finished().await.state {
        RunState::Failed(error) => error,
        other => panic!("{sql}: expected a failure, got {other:?}"),
    }
}

async fn eventually(what: &str, check: impl Fn() -> bool) {
    let started = Instant::now();
    while !check() {
        assert!(started.elapsed() < Duration::from_secs(5), "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn databases_behind_one_server_share_its_session() {
    let dir = TempDir::new("share");
    let engine = engine(testing::known_hosts(dir.path()));
    let config = postgres_via(ssh());
    let first = open(&engine, &config).await;
    assert_eq!(int(&first, "select 1").await, 1);
    assert_eq!(engine.open_ssh_sessions(), 1);

    let read_only = ConnectionConfig {
        read_only: true,
        ..config.clone()
    };
    let second = open(&engine, &read_only).await;
    assert_eq!(int(&second, "select 2").await, 2);
    let metadata = engine.metadata(&config);
    metadata.connect(&secrets()).await.unwrap();
    assert!(
        metadata
            .namespaces()
            .await
            .unwrap()
            .iter()
            .any(|ns| ns.name == "public")
    );
    assert_eq!(
        engine.open_ssh_sessions(),
        1,
        "one SSH session for all three"
    );

    let mysql = open(&engine, &mysql_via(ssh())).await;
    assert_eq!(int(&mysql, "select 3").await, 3);
    assert_eq!(
        engine.open_ssh_sessions(),
        1,
        "another database, the same SSH session"
    );

    let other_user = postgres_via(testing::config(
        testing::USER,
        SshAuth::Key {
            path: testing::key("id_ed25519"),
        },
    ));
    let by_key = open(&engine, &other_user).await;
    assert_eq!(int(&by_key, "select 4").await, 4);
    assert_eq!(
        engine.open_ssh_sessions(),
        2,
        "another login, another SSH session"
    );

    for session in [first, second, mysql, by_key] {
        session.close().await.unwrap();
    }
    // A session lets go of its tunnel just after `close` answers.
    eventually("the metadata connection keeps its own", || {
        engine.open_ssh_sessions() == 1
    })
    .await;
    drop(metadata);
    eventually("the last tunnel closes once nothing uses it", || {
        engine.open_ssh_sessions() == 0
    })
    .await;
}

/// OpenSSH's `MaxSessions 10` counts shells, not forwarded channels (`docker/sshd/sshd_config`).
#[tokio::test(flavor = "multi_thread")]
async fn twelve_sessions_go_through_one_ssh_session() {
    let dir = TempDir::new("twelve");
    let engine = engine(testing::known_hosts(dir.path()));
    let config = postgres_via(ssh());
    let mut sessions = Vec::new();
    for n in 0..12 {
        let session = open(&engine, &config).await;
        assert_eq!(int(&session, &format!("select {n}")).await, n);
        sessions.push(session);
    }
    for (n, session) in sessions.iter().enumerate() {
        assert_eq!(
            int(session, &format!("select {n} + 100")).await,
            n as i64 + 100
        );
    }
    assert_eq!(engine.open_ssh_sessions(), 1);
}

/// The certificates of the compose file name `postgres` and `mariadb`, the hosts the SSH server
/// reaches, and not the tunnel's `127.0.0.1`.
#[tokio::test(flavor = "multi_thread")]
async fn tls_through_the_tunnel_checks_the_database_host() {
    let dir = TempDir::new("tls");
    let engine = engine(testing::known_hosts(dir.path()));
    let full_check = TlsConfig {
        mode: Some(TlsMode::VerifyFull),
        ca_file: Some(cert("ca.pem")),
        ..TlsConfig::default()
    };
    for url in [
        "postgres://qd@postgres:5432/qd_test",
        "mysql://qd@mariadb:3306/qd_test",
    ] {
        let (mut config, _) = ConnectionConfig::from_url(url).unwrap();
        config.ssh = Some(ssh().into());
        config.tls = full_check.clone();
        let session = open(&engine, &config).await;
        let tls = session.server().tls.clone().expect(url);
        assert!(tls.verified, "{url}");
        assert_eq!(tls.version, "TLS 1.3", "{url}");
        assert_eq!(int(&session, "select 7").await, 7);
        assert_eq!(
            config.tls.server_name, None,
            "the saved settings stay as they are"
        );
        session.close().await.unwrap();

        config.host = Some("localhost".into());
        config.port = Some(if url.starts_with("postgres") {
            55432
        } else {
            53307
        });
        config.ssh = None;
        let session = open(&engine, &config).await;
        assert!(session.server().tls.as_ref().unwrap().verified, "{url}");
        session.close().await.unwrap();
    }

    let mut config = mysql_via(ssh());
    config.tls = full_check;
    let error = engine
        .open(&config, &secrets(), engine.session_options())
        .await
        .err()
        .expect("the certificate of the MySQL container names no host");
    assert!(
        matches!(
            error,
            Error::Tls {
                problem: TlsProblem::WrongName,
                ..
            }
        ),
        "{error:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_reaches_the_server_through_the_tunnel() {
    let dir = TempDir::new("cancel");
    let engine = engine(testing::known_hosts(dir.path()));
    for config in [postgres_via(ssh()), mysql_via(ssh())] {
        let session = open(&engine, &config).await;
        let sql = match config.kind.sql() {
            Some(qd_core::DbKind::Postgres) => "select pg_sleep(30)",
            _ => "select sleep(30)",
        };
        let mut run = session.run(sql).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let started = Instant::now();
        session.cancel().await.unwrap();
        let status = run.finished().await;
        assert_eq!(status.state, RunState::Cancelled, "{:?}", config.kind);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}: {:?}",
            config.kind,
            started.elapsed()
        );
        assert_eq!(int(&session, "select 7").await, 7, "the session goes on");
    }
}

async fn through_proxy(
    proxy: &Proxy,
    dir: &TempDir,
    options: TunnelOptions,
) -> (Engine, ConnectionConfig) {
    let known = testing::known_hosts_for(dir.path(), "127.0.0.1", proxy.port());
    let engine = Engine::with_default_drivers(Settings::default()).with_tunnels(known, options);
    let config = postgres_via(SshConfig {
        host: "127.0.0.1".into(),
        port: Some(proxy.port()),
        user: testing::USER.into(),
        auth: SshAuth::Password,
        jump: None,
    });
    (engine, config)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_tunnel_loses_its_sessions_and_the_next_open_makes_a_new_one() {
    let dir = TempDir::new("lost");
    let proxy = Proxy::start(testing::server()).await;
    let (engine, config) = through_proxy(&proxy, &dir, TunnelOptions::default()).await;
    let session = open(&engine, &config).await;
    assert_eq!(int(&session, "select 1").await, 1);
    let manual = engine
        .open(
            &config,
            &secrets(),
            SessionOptions {
                manual_commit: true,
                ..engine.session_options()
            },
        )
        .await
        .unwrap();
    assert_eq!(int(&manual, "select 1").await, 1);
    assert!(manual.transaction().borrow().is_open());

    proxy.cut();
    eventually("the tunnel notices", || engine.open_ssh_sessions() == 0).await;

    let error = failure(&session, "select 2").await;
    let Error::ConnectionLost { message } = &error else {
        panic!("expected a lost connection, got {error:?}");
    };
    assert!(
        message.starts_with("the SSH connection to 127.0.0.1 closed ("),
        "{message}"
    );
    assert_eq!(
        failure(&manual, "select 2").await,
        Error::TransactionLost { statements: 1 },
        "a transaction open on the lost tunnel is lost"
    );

    let again = open(&engine, &config).await;
    assert_eq!(int(&again, "select 3").await, 3);
    assert_eq!(engine.open_ssh_sessions(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_statement_waiting_on_a_silent_network_ends_with_the_keepalives() {
    let dir = TempDir::new("silent");
    let proxy = Proxy::start(testing::server()).await;
    let options = TunnelOptions {
        keepalive_interval: Duration::from_millis(200),
        keepalive_max: 3,
        ..TunnelOptions::default()
    };
    let (engine, config) = through_proxy(&proxy, &dir, options).await;
    let session = open(&engine, &config).await;
    assert_eq!(int(&session, "select 1").await, 1);

    proxy.freeze();
    let started = Instant::now();
    let error = failure(&session, "select 2").await;
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(
        error,
        Error::ConnectionLost {
            message: "the SSH connection to 127.0.0.1 closed (no reply to 3 keepalives)".into(),
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn refusals_name_the_ssh_server_or_the_database() {
    let dir = TempDir::new("refused");
    let engine = engine(testing::known_hosts(dir.path()));
    let no_forward = postgres_via(testing::config(testing::NO_FORWARD_USER, SshAuth::Password));
    let error = engine
        .open(&no_forward, &secrets(), engine.session_options())
        .await
        .err()
        .expect("an error");
    assert_eq!(
        error,
        Error::Ssh {
            stage: SshStage::Channel,
            hop: SshHop::Last,
            message: "127.0.0.1 refused to forward to postgres:5432: administratively prohibited"
                .into(),
        }
    );
    let metadata = engine.metadata(&no_forward);
    assert!(matches!(
        metadata.connect(&secrets()).await,
        Err(Error::Ssh {
            stage: SshStage::Channel,
            ..
        })
    ));

    let mut wrong_port = postgres_via(ssh());
    wrong_port.port = Some(5433);
    let error = engine
        .open(&wrong_port, &secrets(), engine.session_options())
        .await
        .err()
        .expect("an error");
    assert_eq!(
        error,
        Error::Connect {
            kind: ConnectErrorKind::Network,
            message: "connection refused by postgres:5433, through 127.0.0.1".into(),
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_host_key_comes_back_until_the_shell_trusts_it() {
    let dir = TempDir::new("trust");
    let known = KnownHosts::with_files(None, Some(dir.path().join("known_hosts")));
    let engine = engine(known.clone());
    let config = postgres_via(ssh());
    let error = engine
        .open(&config, &secrets(), engine.session_options())
        .await
        .err()
        .expect("an error");
    let Error::HostKeyUnknown {
        host, port, key, ..
    } = error
    else {
        panic!("expected an unknown host key, got {error:?}");
    };
    assert_eq!(engine.open_ssh_sessions(), 0);
    known.trust(&host, port, &key).unwrap();
    let session = open(&engine, &config).await;
    assert_eq!(int(&session, "select 1").await, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_errors_reach_the_shell_as_they_are() {
    let dir = TempDir::new("errors");
    let engine = engine(testing::known_hosts(dir.path()));
    let config = postgres_via(ssh());

    let no_secret = Secrets {
        database: Some(SecretString::from("qd_test")),
        ssh: None,
        ssh_jump: None,
    };
    let error = engine
        .open(&config, &no_secret, engine.session_options())
        .await
        .err()
        .expect("an error");
    assert!(matches!(error, Error::SshSecretMissing { .. }), "{error:?}");

    let wrong = Secrets {
        database: Some(SecretString::from("qd_test")),
        ssh: Some(SecretString::from("not-it")),
        ssh_jump: None,
    };
    let error = engine
        .open(&config, &wrong, engine.session_options())
        .await
        .err()
        .expect("an error");
    assert!(
        matches!(
            error,
            Error::Ssh {
                stage: SshStage::Auth,
                ..
            }
        ),
        "{error:?}"
    );

    let wrong_database = Secrets {
        database: Some(SecretString::from("not-it")),
        ssh: Some(testing::password()),
        ssh_jump: None,
    };
    let error = engine
        .open(&config, &wrong_database, engine.session_options())
        .await
        .err()
        .expect("an error");
    assert!(
        matches!(
            error,
            Error::Connect {
                kind: ConnectErrorKind::Auth,
                ..
            }
        ),
        "the database refuses its own password: {error:?}"
    );
    eventually("an SSH session with no database closes", || {
        engine.open_ssh_sessions() == 0
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite_never_goes_through_ssh() {
    let engine = Engine::with_default_drivers(Settings::default());
    let (mut config, _) = ConnectionConfig::from_url("sqlite::memory:").unwrap();
    config.ssh = Some(ssh().into());
    let error = engine
        .open(&config, &Secrets::default(), engine.session_options())
        .await
        .err()
        .expect("an error");
    assert_eq!(
        error,
        Error::InvalidConfig("SQLite connections do not go through SSH".into())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_logs_in_again_next_to_an_open_session() {
    let dir = TempDir::new("alone");
    let proxy = Proxy::start(testing::server()).await;
    let (engine, config) = through_proxy(&proxy, &dir, TunnelOptions::default()).await;
    let session = open(&engine, &config).await;
    let mut mysql = mysql_via(config.ssh.clone().unwrap());
    let other = open(&engine, &mysql).await;
    assert_eq!(proxy.connections(), 1, "two databases, one SSH session");

    let wrong = Secrets {
        ssh: Some(SecretString::from("not-it")),
        ..secrets()
    };
    mysql.database = Some("no_such_database".into());
    let options = || engine.session_options();
    for config in [&config, &mysql] {
        let error = engine
            .open_alone(config, &wrong, options())
            .await
            .err()
            .expect("the open session proves nothing about this password");
        assert!(
            matches!(
                error,
                Error::Ssh {
                    stage: SshStage::Auth,
                    ..
                }
            ),
            "{error:?}"
        );
    }
    assert_eq!(proxy.connections(), 3);

    let alone = engine
        .open_alone(&config, &secrets(), options())
        .await
        .expect("open alone");
    assert_eq!(int(&alone, "select 5").await, 5);
    assert_eq!(proxy.connections(), 4);
    assert_eq!(engine.open_ssh_sessions(), 1, "nothing else finds it");
    alone.close().await.unwrap();
    assert_eq!(int(&session, "select 1").await, 1);
    assert_eq!(int(&other, "select 2").await, 2);
    for session in [session, other] {
        session.close().await.unwrap();
    }
    eventually("every SSH session closes", || proxy.open() == 0).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn connections_opened_together_make_one_ssh_session() {
    let dir = TempDir::new("together");
    let proxy = Proxy::start(testing::server()).await;
    let (engine, postgres) = through_proxy(&proxy, &dir, TunnelOptions::default()).await;
    let mysql = mysql_via(postgres.ssh.clone().unwrap());
    let metadata = engine.metadata(&postgres);
    let secrets = secrets();
    let (one, two, three) = tokio::join!(
        open(&engine, &postgres),
        open(&engine, &mysql),
        metadata.connect(&secrets),
    );
    three.unwrap();
    assert_eq!(int(&one, "select 1").await, 1);
    assert_eq!(int(&two, "select 2").await, 2);
    assert_eq!(proxy.connections(), 1);
}

/// Dropped while the SSH server is silent, the first opening closes its connection, and the second,
/// which waited for the same SSH session, logs in by itself.
#[tokio::test(flavor = "multi_thread")]
async fn an_opening_given_up_leaves_the_way_to_the_next() {
    let dir = TempDir::new("given-up");
    let proxy = Proxy::start(testing::server()).await;
    let (engine, config) = through_proxy(&proxy, &dir, TunnelOptions::default()).await;
    let engine = std::sync::Arc::new(engine);
    proxy.freeze();
    let opening = || {
        let (engine, config) = (engine.clone(), config.clone());
        tokio::spawn(async move { open(&engine, &config).await })
    };
    let first = opening();
    eventually("the first asks for an SSH session", || {
        proxy.connections() == 1
    })
    .await;
    let second = opening();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(proxy.connections(), 1, "the second waits for the first");

    // What the first sent is lost, so it goes on waiting; the second has sent nothing yet.
    proxy.thaw();
    first.abort();
    assert!(first.await.is_err_and(|error| error.is_cancelled()));
    eventually("the second asks for its own", || proxy.connections() == 2).await;
    let session = second.await.unwrap();
    assert_eq!(int(&session, "select 1").await, 1);
    eventually("the connection given up is closed", || proxy.open() == 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_behind_two_ssh_servers() {
    let dir = TempDir::new("two-servers");
    let engine = engine(testing::known_hosts_of_both(dir.path()));
    let both = testing::inner(testing::USER, SshAuth::Password, ssh());
    let secrets = Secrets {
        ssh: Some(SecretString::from(testing::INNER_PASSWORD)),
        ssh_jump: Some(testing::password()),
        ..secrets()
    };
    for config in [postgres_via(both.clone()), mysql_via(both.clone())] {
        let session = engine
            .open(&config, &secrets, engine.session_options())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(int(&session, "select 1").await, 1);
        let metadata = engine.metadata(&config);
        metadata.connect(&secrets).await.unwrap();
        assert!(!metadata.namespaces().await.unwrap().is_empty());
        assert_eq!(engine.open_ssh_sessions(), 1);
    }

    let error = engine
        .open(
            &postgres_via(both),
            &self::secrets(),
            engine.session_options(),
        )
        .await
        .err();
    eventually("the sessions above are gone", || {
        engine.open_ssh_sessions() == 0
    })
    .await;
    assert!(
        matches!(
            error,
            None | Some(Error::SshSecretMissing {
                hop: SshHop::Jump,
                ..
            })
        ),
        "{error:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_in_the_ssh_config_opens_a_database() {
    let dir = TempDir::new("alias");
    let (host, port) = testing::server();
    let file = dir.path().join("config");
    std::fs::write(
        &file,
        format!(
            "Host acme-db other-name\n  HostName {host}\n  Port {port}\n  User qd\n  \
             IdentityFile {}\n  IdentityAgent none\n  UserKnownHostsFile none\n",
            testing::key("id_ed25519").display()
        ),
    )
    .unwrap();
    let options = TunnelOptions {
        config_file: Some(file),
        ..TunnelOptions::default()
    };
    let engine = Engine::with_default_drivers(Settings::default())
        .with_tunnels(testing::known_hosts(dir.path()), options);
    let secrets = Secrets::database(Some(SecretString::from("qd_test")));
    let open = async |config: ConnectionConfig| {
        engine
            .open(&config, &secrets, engine.session_options())
            .await
            .unwrap_or_else(|error| panic!("{error}"))
    };
    let postgres = open(postgres_via(SshRoute::Alias("acme-db".into()))).await;
    assert_eq!(int(&postgres, "select 1").await, 1);
    let mysql = open(mysql_via(SshRoute::Alias("other-name".into()))).await;
    assert_eq!(int(&mysql, "select 2").await, 2);
    assert_eq!(engine.open_ssh_sessions(), 1, "two names of one server");

    // The SSH tab reads the file the tunnels read.
    assert_eq!(
        engine.ssh_config_names(),
        Some(vec!["acme-db".to_owned(), "other-name".to_owned()])
    );
    let settings = engine.ssh_name_settings("acme-db").await.expect("settings");
    assert_eq!((settings.host, settings.port), (host, port));
    assert_eq!(settings.key_files, [testing::key("id_ed25519")]);

    let nowhere = postgres_via(SshRoute::Alias("-oProxyCommand=x".into()));
    let error = engine
        .open(&nowhere, &secrets, engine.session_options())
        .await
        .err()
        .expect("an error");
    assert!(
        matches!(
            error,
            Error::Ssh {
                stage: SshStage::Config,
                ..
            }
        ),
        "{error:?}"
    );
}
