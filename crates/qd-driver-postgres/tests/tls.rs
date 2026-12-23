//! TLS against the PostgreSQL of `docker/compose.yml`, which has `ssl = on` with a certificate of
//! the test CA for `localhost` and `postgres`. The shared driver suite runs again over TLS at the
//! end.

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::{int, run, settings};
use qd_core::{ConnectionConfig, Error, TlsConfig, TlsMode, TlsProblem, Value};
use qd_driver::tls::testing::cert;
use qd_driver::{Driver, Session};
use qd_driver_postgres::PostgresDriver;
use secrecy::SecretString;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The user of `docker/tls/pg_hba.conf` that logs in by client certificate only.
const CERT_USER: &str = "qd_cert";

fn config(host: &str, mode: TlsMode, ca: Option<&str>) -> (ConnectionConfig, Option<SecretString>) {
    let (mut config, secret) = settings();
    config.host = Some(host.into());
    config.tls = TlsConfig {
        mode: Some(mode),
        ca_file: ca.map(cert),
        ..TlsConfig::default()
    };
    (config, secret)
}

async fn open(
    (config, secret): &(ConnectionConfig, Option<SecretString>),
) -> Result<Box<dyn Session>, Error> {
    PostgresDriver::new().connect(config, secret.as_ref()).await
}

async fn ssl_in_use(session: &mut dyn Session) -> bool {
    let (_, rows) = run(
        session,
        "select ssl from pg_stat_ssl where pid = pg_backend_pid()",
    )
    .await
    .unwrap();
    rows == [vec![Value::Bool(true)]]
}

fn tls_problem(error: Error) -> (TlsProblem, String) {
    match error {
        Error::Tls { problem, message } => (problem, message),
        other => panic!("expected a TLS error, got {other:?}"),
    }
}

#[tokio::test]
async fn every_mode_connects_as_it_says() {
    let cases = [
        (TlsMode::Disable, None, false, false),
        (TlsMode::Prefer, None, true, false),
        (TlsMode::Require, None, true, false),
        (TlsMode::VerifyCa, Some("ca.pem"), true, true),
        (TlsMode::VerifyFull, Some("ca.pem"), true, true),
    ];
    for (mode, ca, encrypted, verified) in cases {
        let mut session = open(&config("localhost", mode, ca))
            .await
            .unwrap_or_else(|error| panic!("{mode:?}: {error}"));
        assert_eq!(ssl_in_use(session.as_mut()).await, encrypted, "{mode:?}");
        let tls = session.server().tls.clone();
        assert_eq!(tls.is_some(), encrypted, "{mode:?}");
        if let Some(tls) = tls {
            assert_eq!(tls.version, "TLS 1.3", "{mode:?}");
            assert!(tls.cipher.starts_with("TLS13_"), "{}", tls.cipher);
            assert_eq!(tls.verified, verified, "{mode:?}");
        }
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_connection_without_a_mode_goes_without_tls() {
    let (config, secret) = settings();
    assert_eq!(config.tls.mode, None);
    let mut session = open(&(config, secret)).await.unwrap();
    assert!(!ssl_in_use(session.as_mut()).await);
    assert_eq!(session.server().tls, None);
}

#[tokio::test]
async fn the_full_check_wants_the_name_on_the_certificate() {
    let error = open(&config("127.0.0.1", TlsMode::VerifyFull, Some("ca.pem")))
        .await
        .err()
        .expect("127.0.0.1 is not on the certificate");
    let (problem, message) = tls_problem(error);
    assert_eq!(problem, TlsProblem::WrongName);
    assert!(
        message
            .starts_with("invalid peer certificate: certificate not valid for name \"127.0.0.1\""),
        "{message}"
    );
    assert!(message.contains("localhost"), "{message}");

    let mut session = open(&config("127.0.0.1", TlsMode::VerifyCa, Some("ca.pem")))
        .await
        .expect("the CA check leaves the name alone");
    assert!(ssl_in_use(session.as_mut()).await);
}

#[tokio::test]
async fn a_certificate_from_an_unknown_ca_is_refused() {
    for (mode, ca) in [
        (TlsMode::VerifyFull, Some("other-ca.pem")),
        (TlsMode::VerifyCa, Some("other-ca.pem")),
        (TlsMode::VerifyFull, None),
        (TlsMode::VerifyCa, None),
    ] {
        let error = open(&config("localhost", mode, ca))
            .await
            .err()
            .unwrap_or_else(|| panic!("{mode:?} {ca:?} connected"));
        assert_eq!(
            tls_problem(error),
            (
                TlsProblem::UnknownCa,
                "invalid peer certificate: UnknownIssuer".into()
            ),
            "{mode:?} {ca:?}"
        );
    }
    let mut session = open(&config("localhost", TlsMode::Require, Some("other-ca.pem")))
        .await
        .expect("require checks nothing");
    assert!(ssl_in_use(session.as_mut()).await);
}

#[tokio::test]
async fn files_that_cannot_be_read_fail_before_connecting() {
    let (mut config, secret) = config("localhost", TlsMode::VerifyFull, None);
    config.tls.ca_file = Some(PathBuf::from("/nowhere/ca.pem"));
    let error = open(&(config, secret)).await.err().unwrap();
    assert_eq!(
        error.to_string(),
        "TLS: cannot read the CA file /nowhere/ca.pem: no such file or directory"
    );
}

#[tokio::test]
async fn scram_binds_to_the_tls_channel() {
    let (mut tls, secret) = config("localhost", TlsMode::VerifyFull, Some("ca.pem"));
    tls.options
        .insert("channel_binding".into(), "require".into());
    let mut session = open(&(tls.clone(), secret.clone()))
        .await
        .expect("SCRAM-SHA-256-PLUS over TLS");
    assert_eq!(int(session.as_mut(), "select 1").await, 1);

    let mut plain = tls;
    plain.tls = TlsConfig::default();
    let error = open(&(plain, secret))
        .await
        .err()
        .expect("no channel to bind");
    assert!(error.to_string().contains("channel binding"), "{error}");
}

async fn create_cert_user() {
    let mut admin = common::connect().await;
    run(
        admin.as_mut(),
        &format!(
            "do $$ begin if not exists (select from pg_roles where rolname = '{CERT_USER}') \
             then create role {CERT_USER} login; end if; end $$"
        ),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_client_certificate_logs_in_where_the_server_asks_for_one() {
    create_cert_user().await;
    let (mut config, _) = config("localhost", TlsMode::VerifyFull, Some("ca.pem"));
    config.user = Some(CERT_USER.into());
    config.tls.client_cert = Some(cert("client.pem"));
    config.tls.client_key = Some(cert("client.key"));
    let mut session = open(&(config.clone(), None))
        .await
        .expect("the certificate is the login");
    let (_, rows) = run(session.as_mut(), "select current_user::text")
        .await
        .unwrap();
    assert_eq!(rows, [vec![Value::Text(CERT_USER.into())]]);

    config.tls.client_cert = None;
    config.tls.client_key = None;
    let error = open(&(config.clone(), None))
        .await
        .err()
        .expect("no certificate");
    assert!(
        error.to_string().contains("certificate"),
        "the server names what is missing: {error}"
    );

    config.tls = TlsConfig::default();
    let error = open(&(config, None))
        .await
        .err()
        .expect("pg_hba rejects it");
    assert!(error.to_string().contains("pg_hba.conf"), "{error}");
}

#[tokio::test]
async fn cancel_goes_over_tls_too() {
    let (config, secret) = config("localhost", TlsMode::VerifyFull, Some("ca.pem"));
    let mut session = open(&(config, secret)).await.unwrap();
    let canceller = session.canceller();
    let cancel = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let sent = Instant::now();
        canceller.cancel().await.unwrap();
        sent
    });
    let error = run(session.as_mut(), "select pg_sleep(30)")
        .await
        .unwrap_err();
    let sent = cancel.await.unwrap();
    assert_eq!(error, Error::Cancelled);
    assert!(
        sent.elapsed() < Duration::from_secs(1),
        "{:?}",
        sent.elapsed()
    );
    assert_eq!(int(session.as_mut(), "select 2").await, 2);
}

#[tokio::test]
async fn through_ssh_the_name_checked_is_the_database_host() {
    let dir = qd_tunnel::testing::TempDir::new("postgres-tls");
    let tunnel = qd_tunnel::testing::tunnel(dir.path(), qd_tunnel::testing::postgres()).await;
    let (mut config, secret) = config("localhost", TlsMode::VerifyFull, Some("ca.pem"));
    config.host = Some(tunnel.local_addr().ip().to_string());
    config.port = Some(tunnel.local_addr().port());
    config.tls.server_name = Some("postgres".into());
    let mut session = open(&(config.clone(), secret.clone()))
        .await
        .expect("the certificate is for `postgres`");
    assert!(ssl_in_use(session.as_mut()).await);

    config.tls.server_name = None;
    let error = open(&(config, secret)).await.err().expect("127.0.0.1");
    assert_eq!(tls_problem(error).0, TlsProblem::WrongName);
}

/// Answers the TLS request with `N`, as a server without TLS does, then refuses the login with
/// a message only a client that went on without TLS reads.
async fn server_without_tls() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = [0; 8];
                if socket.read_exact(&mut request).await.is_err() {
                    return;
                }
                socket.write_all(b"N").await.unwrap();
                let mut length = [0; 4];
                if socket.read_exact(&mut length).await.is_err() {
                    return;
                }
                let mut startup = vec![0; u32::from_be_bytes(length) as usize - 4];
                socket.read_exact(&mut startup).await.unwrap();
                let fields = b"SFATAL\0C28000\0Mplain login refused by the test server\0\0";
                let mut message = vec![b'E'];
                message.extend((fields.len() as u32 + 4).to_be_bytes());
                message.extend(fields);
                socket.write_all(&message).await.unwrap();
            });
        }
    });
    port
}

#[tokio::test]
async fn a_server_without_tls() {
    let port = server_without_tls().await;
    let (mut config, secret) = config("localhost", TlsMode::Prefer, None);
    config.host = Some("127.0.0.1".into());
    config.port = Some(port);
    let error = open(&(config.clone(), secret.clone())).await.err().unwrap();
    assert!(
        error
            .to_string()
            .contains("plain login refused by the test server"),
        "prefer goes on without TLS: {error}"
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
    use super::common::PostgresTarget;

    qd_driver::conformance_tests!(PostgresTarget::with_tls());
}
