//! TLS against the MySQL and MariaDB of `docker/compose.yml`, which serve certificates of the test
//! CA: MariaDB's for `localhost` and `mariadb`, MySQL's for no host. The shared driver suite runs
//! again over TLS at the end.

mod common;

use std::time::{Duration, Instant};

use common::{Server, connect_with, exec, int, run};
use mysql_async::consts::CapabilityFlags;
use qd_core::{ConnectErrorKind, ConnectionConfig, Error, TlsConfig, TlsMode, TlsProblem, Value};
use qd_driver::tls::testing::cert;
use qd_driver::{Driver, Session};
use qd_driver_mysql::MySqlDriver;
use secrecy::SecretString;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

type Settings = (ConnectionConfig, Option<SecretString>);

fn config(server: Server, host: &str, mode: TlsMode, ca: Option<&str>) -> Settings {
    let (mut config, secret) = server.settings();
    config.host = Some(host.into());
    config.tls = TlsConfig {
        mode: Some(mode),
        ca_file: ca.map(cert),
        ..TlsConfig::default()
    };
    (config, secret)
}

async fn open((config, secret): &Settings) -> Result<Box<dyn Session>, Error> {
    MySqlDriver::new().connect(config, secret.as_ref()).await
}

/// `Ssl_version` as the server sees the session's connection; empty without TLS.
async fn ssl_version(session: &mut dyn Session) -> String {
    let (_, rows) = run(session, "show session status like 'Ssl_version'")
        .await
        .unwrap();
    match rows.as_slice() {
        [row] => match row.as_slice() {
            [_, Value::Text(version)] => version.clone(),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

fn tls_problem(error: Error) -> (TlsProblem, String) {
    match error {
        Error::Tls { problem, message } => (problem, message),
        other => panic!("expected a TLS error, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_mode_connects_as_it_says() {
    for server in Server::ALL {
        let mut cases = vec![
            (TlsMode::Disable, None, false, false),
            (TlsMode::Prefer, None, true, false),
            (TlsMode::Require, None, true, false),
            (TlsMode::VerifyCa, Some("ca.pem"), true, true),
        ];
        if server.is_mariadb() {
            cases.push((TlsMode::VerifyFull, Some("ca.pem"), true, true));
        }
        for (mode, ca, encrypted, verified) in cases {
            let what = format!("{} {mode:?}", server.name());
            let mut session = open(&config(server, "localhost", mode, ca))
                .await
                .unwrap_or_else(|error| panic!("{what}: {error}"));
            let version = ssl_version(session.as_mut()).await;
            assert_eq!(!version.is_empty(), encrypted, "{what}");
            let tls = session.server().tls.clone();
            assert_eq!(tls.is_some(), encrypted, "{what}");
            if let Some(tls) = tls {
                assert_eq!(version, "TLSv1.3", "{what}");
                assert_eq!(tls.version, "TLS 1.3", "{what}");
                assert!(tls.cipher.starts_with("TLS_"), "{what}: {}", tls.cipher);
                assert_eq!(tls.verified, verified, "{what}");
            }
            session.close().await.unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_without_a_mode_goes_without_tls() {
    for server in Server::ALL {
        let (config, secret) = server.settings();
        assert_eq!(config.tls.mode, None);
        let mut session = connect_with(&config, secret.as_ref()).await;
        assert_eq!(ssl_version(session.as_mut()).await, "", "{}", server.name());
        assert_eq!(session.server().tls, None);
        session.close().await.unwrap();
    }
}

/// MySQL's certificate names no host, so only the CA check takes it: the case of the `mysqld` that
/// makes its own certificate, which the patched `mysql_async` lets through.
#[tokio::test(flavor = "multi_thread")]
async fn the_full_check_wants_the_name_on_the_certificate() {
    for (server, host) in [(Server::MySql, "localhost"), (Server::MariaDb, "127.0.0.1")] {
        let what = server.name();
        let error = open(&config(server, host, TlsMode::VerifyFull, Some("ca.pem")))
            .await
            .err()
            .unwrap_or_else(|| panic!("{what}: {host} is not on the certificate"));
        let (problem, message) = tls_problem(error);
        assert_eq!(problem, TlsProblem::WrongName, "{what}");
        assert!(
            message.starts_with(&format!(
                "invalid peer certificate: certificate not valid for name \"{host}\""
            )),
            "{what}: {message}"
        );

        let mut session = open(&config(server, host, TlsMode::VerifyCa, Some("ca.pem")))
            .await
            .unwrap_or_else(|error| panic!("{what}: the CA check leaves the name alone: {error}"));
        assert_eq!(ssl_version(session.as_mut()).await, "TLSv1.3", "{what}");
        assert!(session.server().tls.as_ref().unwrap().verified);
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_from_an_unknown_ca_is_refused() {
    for server in Server::ALL {
        for (mode, ca) in [
            (TlsMode::VerifyFull, Some("other-ca.pem")),
            (TlsMode::VerifyCa, Some("other-ca.pem")),
            (TlsMode::VerifyFull, None),
            (TlsMode::VerifyCa, None),
        ] {
            let what = format!("{} {mode:?} {ca:?}", server.name());
            let error = open(&config(server, "localhost", mode, ca))
                .await
                .err()
                .unwrap_or_else(|| panic!("{what} connected"));
            assert_eq!(
                tls_problem(error),
                (
                    TlsProblem::UnknownCa,
                    "invalid peer certificate: UnknownIssuer".into()
                ),
                "{what}"
            );
        }
        let mut session = open(&config(
            server,
            "localhost",
            TlsMode::Require,
            Some("other-ca.pem"),
        ))
        .await
        .expect("require checks nothing");
        assert_eq!(ssl_version(session.as_mut()).await, "TLSv1.3");
        session.close().await.unwrap();
    }
}

/// A user made afresh by `root`, dropped first if a run before left it.
async fn create_user(server: Server, user: &str, password: &str, require: &str) {
    let mut root = server.connect_root().await;
    exec(root.as_mut(), &format!("drop user if exists '{user}'@'%'")).await;
    exec(
        root.as_mut(),
        &format!("create user '{user}'@'%' identified by '{password}' require {require}"),
    )
    .await;
    root.close().await.unwrap();
}

async fn drop_user(server: Server, user: &str) {
    let mut root = server.connect_root().await;
    exec(root.as_mut(), &format!("drop user '{user}'@'%'")).await;
    root.close().await.unwrap();
}

fn as_user(server: Server, user: &str, password: &str, mode: TlsMode) -> Settings {
    let (mut config, _) = config(server, "localhost", mode, Some("ca.pem"));
    config.user = Some(user.into());
    config.database = None;
    (config, Some(SecretString::from(password)))
}

/// Over TLS the driver sends a new `caching_sha2_password` user's full password as it is, with no
/// need for the server's key.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_user_logs_in_over_tls_without_the_servers_key() {
    let server = Server::MySql;
    let (user, password) = ("qd_test_tls_sha2", "qd_tls_sha2_pw");
    create_user(server, user, password, "none").await;
    let mut root = server.connect_root().await;
    let (_, rows) = run(
        root.as_mut(),
        &format!("select plugin from mysql.user where user = '{user}'"),
    )
    .await
    .unwrap();
    assert_eq!(rows, [vec![Value::Text("caching_sha2_password".into())]]);
    root.close().await.unwrap();

    let settings = as_user(server, user, password, TlsMode::VerifyCa);
    assert!(!settings.0.options.contains_key("get_server_public_key"));
    let mut session = open(&settings)
        .await
        .expect("the full password goes over TLS");
    assert_eq!(int(session.as_mut(), "select 1").await, 1);
    session.close().await.unwrap();
    drop_user(server, user).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_certificate_logs_in_where_the_server_asks_for_one() {
    for server in Server::ALL {
        let what = server.name();
        let (user, password) = ("qd_cert", "qd_cert_pw");
        create_user(server, user, password, "x509").await;
        let (mut config, secret) = as_user(server, user, password, TlsMode::VerifyCa);
        config.tls.client_cert = Some(cert("client.pem"));
        config.tls.client_key = Some(cert("client.key"));
        let mut session = open(&(config.clone(), secret.clone()))
            .await
            .unwrap_or_else(|error| panic!("{what}: {error}"));
        let (_, rows) = run(session.as_mut(), "select current_user()")
            .await
            .unwrap();
        assert_eq!(rows, [vec![Value::Text(format!("{user}@%"))]], "{what}");
        session.close().await.unwrap();

        config.tls.client_cert = None;
        config.tls.client_key = None;
        let error = open(&(config.clone(), secret.clone()))
            .await
            .err()
            .unwrap_or_else(|| panic!("{what}: no certificate"));
        assert!(
            matches!(
                error,
                Error::Connect {
                    kind: ConnectErrorKind::Auth,
                    ..
                }
            ),
            "{what}: {error:?}"
        );
        drop_user(server, user).await;
    }
}

/// The user may connect over TLS only, so `KILL QUERY` reaching the server shows the extra
/// connection goes over TLS too.
#[tokio::test(flavor = "multi_thread")]
async fn cancel_goes_over_tls_too() {
    for server in Server::ALL {
        let what = server.name();
        let (user, password) = ("qd_test_tls_only", "qd_tls_only_pw");
        create_user(server, user, password, "ssl").await;
        let settings = as_user(server, user, password, TlsMode::VerifyCa);
        let mut plain = settings.clone();
        plain.0.tls = TlsConfig::default();
        let error = open(&plain).await.err().expect("the user needs TLS");
        assert!(matches!(error, Error::Connect { .. }), "{what}: {error:?}");

        let mut session = open(&settings).await.unwrap();
        let canceller = session.canceller();
        let slow = async {
            let result = run(session.as_mut(), "select sleep(30)").await;
            (result, Instant::now())
        };
        let cancel = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let sent = Instant::now();
            canceller.cancel().await.expect("KILL QUERY over TLS");
            sent
        };
        let ((result, finished), sent) = tokio::join!(slow, cancel);
        // `SLEEP` stopped by `KILL QUERY` returns 1 rather than an error.
        match result {
            Ok((_, rows)) => assert_eq!(rows, [vec![Value::Int(1)]], "{what}"),
            Err(error) => assert_eq!(error, Error::Cancelled, "{what}"),
        }
        assert!(
            finished - sent < Duration::from_secs(1),
            "{what}: {:?}",
            finished - sent
        );
        assert_eq!(int(session.as_mut(), "select 2").await, 2);
        session.close().await.unwrap();
        drop_user(server, user).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn through_ssh_the_name_checked_is_the_database_host() {
    let dir = qd_tunnel::testing::TempDir::new("mysql-tls");
    let tunnel = qd_tunnel::testing::tunnel(dir.path(), qd_tunnel::testing::mariadb()).await;
    let (mut config, secret) = config(
        Server::MariaDb,
        "localhost",
        TlsMode::VerifyFull,
        Some("ca.pem"),
    );
    config.host = Some(tunnel.local_addr().ip().to_string());
    config.port = Some(tunnel.local_addr().port());
    config.tls.server_name = Some("mariadb".into());
    let mut session = open(&(config.clone(), secret.clone()))
        .await
        .expect("the certificate is for `mariadb`");
    assert_eq!(ssl_version(session.as_mut()).await, "TLSv1.3");
    session.close().await.unwrap();

    config.tls.server_name = None;
    let error = open(&(config, secret)).await.err().expect("127.0.0.1");
    assert_eq!(tls_problem(error).0, TlsProblem::WrongName);
}

/// Greets without `CLIENT_SSL`, as a server without TLS does, then refuses the login with a
/// message only a client that went on without TLS reads.
async fn server_without_tls() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                socket.write_all(&packet(0, &greeting())).await.unwrap();
                let mut header = [0; 4];
                if socket.read_exact(&mut header).await.is_err() {
                    return;
                }
                let length = u32::from_le_bytes([header[0], header[1], header[2], 0]);
                let mut login = vec![0; length as usize];
                if socket.read_exact(&mut login).await.is_err() {
                    return;
                }
                let mut refusal = vec![0xff];
                refusal.extend(1045_u16.to_le_bytes());
                refusal.extend(b"#28000plain login refused by the test server");
                let _ = socket.write_all(&packet(header[3] + 1, &refusal)).await;
            });
        }
    });
    port
}

fn packet(sequence: u8, payload: &[u8]) -> Vec<u8> {
    let mut packet = u32::try_from(payload.len()).unwrap().to_le_bytes()[..3].to_vec();
    packet.push(sequence);
    packet.extend(payload);
    packet
}

/// Protocol 10 greeting.
fn greeting() -> Vec<u8> {
    let capabilities = (CapabilityFlags::CLIENT_LONG_PASSWORD
        | CapabilityFlags::CLIENT_LONG_FLAG
        | CapabilityFlags::CLIENT_CONNECT_WITH_DB
        | CapabilityFlags::CLIENT_PROTOCOL_41
        | CapabilityFlags::CLIENT_TRANSACTIONS
        | CapabilityFlags::CLIENT_SECURE_CONNECTION
        | CapabilityFlags::CLIENT_PLUGIN_AUTH)
        .bits();
    let mut payload = vec![10];
    payload.extend(b"8.4.0-no-tls\0");
    payload.extend(7_u32.to_le_bytes());
    payload.extend(b"abcdefgh\0");
    payload.extend((capabilities as u16).to_le_bytes());
    payload.push(45);
    payload.extend(2_u16.to_le_bytes());
    payload.extend(((capabilities >> 16) as u16).to_le_bytes());
    payload.push(21);
    payload.extend([0; 10]);
    payload.extend(b"ijklmnopqrst\0");
    payload.extend(b"mysql_native_password\0");
    payload
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_tls() {
    let port = server_without_tls().await;
    let (mut config, secret) = config(Server::MySql, "127.0.0.1", TlsMode::Prefer, None);
    config.port = Some(port);
    let error = open(&(config.clone(), secret.clone())).await.err().unwrap();
    assert_eq!(
        error,
        Error::Connect {
            kind: ConnectErrorKind::Auth,
            message: "plain login refused by the test server (1045)".into()
        },
        "prefer goes on without TLS"
    );
    for mode in [TlsMode::Require, TlsMode::VerifyCa, TlsMode::VerifyFull] {
        config.tls.mode = Some(mode);
        config.tls.ca_file = Some(cert("ca.pem"));
        let error = open(&(config.clone(), secret.clone())).await.err().unwrap();
        assert_eq!(
            error.to_string(),
            "TLS: the server does not accept TLS connections",
            "{mode:?}"
        );
        assert_eq!(tls_problem(error).0, TlsProblem::NoTls);
    }
}

mod over_tls {
    mod mysql {
        use crate::common::{MySqlTarget, Server};

        qd_driver::conformance_tests!(MySqlTarget::with_tls(Server::MySql));
    }

    mod mariadb {
        use crate::common::{MySqlTarget, Server};

        qd_driver::conformance_tests!(MySqlTarget::with_tls(Server::MariaDb));
    }
}
