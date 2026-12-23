//! TLS against the SQL Server of `docker/compose.yml`, which serves a certificate of the test CA
//! for `localhost` and `sqlserver` and does not force TLS. The shared driver suite runs again over
//! TLS at the end.

mod common;

use std::time::{Duration, Instant};

use common::{SLOW_QUERY, Server, connect_with, int, run};
use qd_core::{ConnectErrorKind, ConnectionConfig, Error, TlsConfig, TlsMode, TlsProblem, Value};
use qd_driver::tls::testing::cert;
use qd_driver::{Driver, Session};
use qd_driver_sqlserver::SqlServerDriver;
use secrecy::SecretString;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

type Settings = (ConnectionConfig, Option<SecretString>);

fn config(host: &str, mode: TlsMode, ca: Option<&str>) -> Settings {
    let (mut config, secret) = Server::SqlServer2022.settings();
    config.host = Some(host.into());
    config.tls = TlsConfig {
        mode: Some(mode),
        ca_file: ca.map(cert),
        ..TlsConfig::default()
    };
    (config, secret)
}

async fn open((config, secret): &Settings) -> Result<Box<dyn Session>, Error> {
    SqlServerDriver::new()
        .connect(config, secret.as_ref())
        .await
}

/// Whether the server encrypts the session's connection after the login.
async fn encrypted(session: &mut dyn Session) -> bool {
    let (_, rows) = run(
        session,
        "select encrypt_option from sys.dm_exec_connections where session_id = @@spid",
    )
    .await
    .unwrap();
    match rows.as_slice() {
        [row] => match row.as_slice() {
            [Value::Text(option)] if option == "TRUE" => true,
            [Value::Text(option)] if option == "FALSE" => false,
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
    for (mode, ca, tls, verified) in [
        (TlsMode::Disable, None, false, false),
        (TlsMode::Require, None, true, false),
        (TlsMode::VerifyFull, Some("ca.pem"), true, true),
    ] {
        let what = format!("{mode:?}");
        let mut session = open(&config("localhost", mode, ca))
            .await
            .unwrap_or_else(|error| panic!("{what}: {error}"));
        assert_eq!(encrypted(session.as_mut()).await, tls, "{what}");
        let info = session.server().tls.clone();
        assert_eq!(info.is_some(), tls, "{what}");
        if let Some(info) = info {
            assert!(
                info.version.starts_with("TLS 1."),
                "{what}: {}",
                info.version
            );
            assert!(info.cipher.starts_with("TLS_"), "{what}: {}", info.cipher);
            assert_eq!(info.verified, verified, "{what}");
        }
        session.close().await.unwrap();
    }
}

/// Microsoft's clients with `encrypt=false` do the same: the server has a certificate, so the
/// login goes encrypted with no check of it, then the session goes on in plain text.
#[tokio::test(flavor = "multi_thread")]
async fn a_connection_without_a_mode_encrypts_only_the_login() {
    let (plain, secret) = Server::SqlServer2022.settings();
    assert_eq!(plain.tls.mode, None);
    let mut session = connect_with(&plain, secret.as_ref()).await;
    assert!(!encrypted(session.as_mut()).await);
    assert_eq!(session.server().tls, None);
    session.close().await.unwrap();

    let mut session = open(&config("127.0.0.1", TlsMode::Disable, Some("other-ca.pem")))
        .await
        .expect("the login's certificate is not checked");
    assert!(!encrypted(session.as_mut()).await);
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn modes_sql_server_lacks_are_refused_before_connecting() {
    for mode in [TlsMode::Prefer, TlsMode::VerifyCa] {
        let mut settings = config("localhost", mode, Some("ca.pem"));
        settings.0.port = Some(1);
        match open(&settings).await.err() {
            Some(Error::InvalidConfig(message)) => {
                assert!(message.contains(mode.as_str()), "{message}")
            }
            other => panic!("{mode:?}: {other:?}"),
        }
    }
    let mut settings = config("localhost", TlsMode::VerifyFull, Some("ca.pem"));
    settings.0.tls.client_cert = Some(cert("client.pem"));
    settings.0.tls.client_key = Some(cert("client.key"));
    assert!(matches!(
        open(&settings).await.err(),
        Some(Error::InvalidConfig(_))
    ));
}

#[tokio::test(flavor = "multi_thread")]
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

    let mut settings = config("127.0.0.1", TlsMode::VerifyFull, Some("ca.pem"));
    settings.0.tls.server_name = Some("sqlserver".into());
    let mut session = open(&settings)
        .await
        .expect("the name to check is given apart from the address");
    assert!(encrypted(session.as_mut()).await);
    assert!(session.server().tls.as_ref().unwrap().verified);
    session.close().await.unwrap();

    let mut session = open(&config("127.0.0.1", TlsMode::Require, Some("ca.pem")))
        .await
        .expect("require checks no name");
    assert!(encrypted(session.as_mut()).await);
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_from_an_unknown_ca_is_refused() {
    for ca in [Some("other-ca.pem"), None] {
        let error = open(&config("localhost", TlsMode::VerifyFull, ca))
            .await
            .err()
            .unwrap_or_else(|| panic!("{ca:?} connected"));
        assert_eq!(
            tls_problem(error),
            (
                TlsProblem::UnknownCa,
                "invalid peer certificate: UnknownIssuer".into()
            ),
            "{ca:?}"
        );
    }
    let mut session = open(&config("localhost", TlsMode::Require, Some("other-ca.pem")))
        .await
        .expect("require checks nothing");
    assert!(encrypted(session.as_mut()).await);
    session.close().await.unwrap();
}

/// The cancel is an Attention on the session's own connection, so it goes over TLS with the
/// rest; the session reads on afterwards, still encrypted.
#[tokio::test(flavor = "multi_thread")]
async fn cancel_goes_over_tls_too() {
    let mut session = open(&config("localhost", TlsMode::VerifyFull, Some("ca.pem")))
        .await
        .unwrap();
    let canceller = session.canceller();
    let slow = async {
        let result = run(session.as_mut(), SLOW_QUERY).await;
        (result, Instant::now())
    };
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let sent = Instant::now();
        canceller.cancel().await.expect("Attention over TLS");
        sent
    };
    let ((result, finished), sent) = tokio::join!(slow, cancel);
    assert_eq!(result.err(), Some(Error::Cancelled));
    assert!(
        finished - sent < Duration::from_secs(1),
        "{:?}",
        finished - sent
    );
    assert_eq!(int(session.as_mut(), "select 2").await, 2);
    assert!(encrypted(session.as_mut()).await);
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn through_ssh_the_name_checked_is_the_database_host() {
    let dir = qd_tunnel::testing::TempDir::new("sqlserver-tls");
    let tunnel = qd_tunnel::testing::tunnel(dir.path(), qd_tunnel::testing::sqlserver()).await;
    let (mut config, secret) = config("localhost", TlsMode::VerifyFull, Some("ca.pem"));
    config.host = Some(tunnel.local_addr().ip().to_string());
    config.port = Some(tunnel.local_addr().port());
    config.tls.server_name = Some("sqlserver".into());
    let mut session = open(&(config.clone(), secret.clone()))
        .await
        .expect("the certificate is for `sqlserver`");
    assert!(encrypted(session.as_mut()).await);
    session.close().await.unwrap();

    config.tls.server_name = None;
    let error = open(&(config, secret)).await.err().expect("127.0.0.1");
    assert_eq!(tls_problem(error).0, TlsProblem::WrongName);
}

/// Answers the pre-login as a server without TLS does (`ENCRYPT_NOT_SUP`), then refuses the
/// login with a message only a client that went on in plain text reads.
async fn server_without_tls() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let Some(0x12) = read_packet(&mut socket).await else {
                    return;
                };
                socket.write_all(&packet(&prelogin())).await.unwrap();
                // A LOGIN7 in plain text; a TLS handshake would come as another pre-login.
                let Some(0x10) = read_packet(&mut socket).await else {
                    return;
                };
                let mut reply = error_token(18_456, "plain login refused by the test server");
                reply.extend(done_with_error());
                let _ = socket.write_all(&packet(&reply)).await;
            });
        }
    });
    port
}

/// The packet's type, once the whole packet is read.
async fn read_packet(socket: &mut TcpStream) -> Option<u8> {
    let mut header = [0; 8];
    socket.read_exact(&mut header).await.ok()?;
    let length = usize::from(u16::from_be_bytes([header[2], header[3]]));
    let mut body = vec![0; length.checked_sub(8)?];
    socket.read_exact(&mut body).await.ok()?;
    Some(header[0])
}

/// One tabular-result packet, the last of its message.
fn packet(payload: &[u8]) -> Vec<u8> {
    let length = u16::try_from(payload.len() + 8).unwrap();
    let mut packet = vec![0x04, 0x01];
    packet.extend(length.to_be_bytes());
    packet.extend([0, 0, 1, 0]);
    packet.extend(payload);
    packet
}

fn prelogin() -> Vec<u8> {
    let mut payload = vec![0x00, 0, 11, 0, 6, 0x01, 0, 17, 0, 1, 0xff];
    payload.extend([16, 0, 0x10, 0x00, 0, 0]);
    payload.push(0x02);
    payload
}

fn error_token(number: u32, message: &str) -> Vec<u8> {
    let mut body = number.to_le_bytes().to_vec();
    body.extend([1, 14]);
    let text: Vec<u16> = message.encode_utf16().collect();
    body.extend(u16::try_from(text.len()).unwrap().to_le_bytes());
    body.extend(text.iter().flat_map(|unit| unit.to_le_bytes()));
    body.extend([0, 0]);
    body.extend(1_u32.to_le_bytes());
    let mut token = vec![0xaa];
    token.extend(u16::try_from(body.len()).unwrap().to_le_bytes());
    token.extend(body);
    token
}

fn done_with_error() -> Vec<u8> {
    let mut token = vec![0xfd];
    token.extend(2_u16.to_le_bytes());
    token.extend(0_u16.to_le_bytes());
    token.extend(0_u64.to_le_bytes());
    token
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_tls() {
    let port = server_without_tls().await;
    let (mut config, secret) = config("127.0.0.1", TlsMode::Disable, None);
    config.port = Some(port);
    let error = open(&(config.clone(), secret.clone())).await.err().unwrap();
    assert_eq!(
        error,
        Error::Connect {
            kind: ConnectErrorKind::Auth,
            message: "plain login refused by the test server (18456)".into()
        },
        "disable goes on in plain text"
    );
    for mode in [TlsMode::Require, TlsMode::VerifyFull] {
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
    use crate::common::{Server, SqlServerTarget};

    qd_driver::conformance_tests!(SqlServerTarget::with_tls(Server::SqlServer2022));
}
