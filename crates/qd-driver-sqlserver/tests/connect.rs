//! Connecting and the refusals of the test SQL Server.

mod common;

use std::time::{Duration, Instant};

use common::{Server, connect_with, exec, int, parse, run, try_connect};
use qd_core::{ConnectErrorKind, ConnectionConfig, Error, Value};
use qd_driver::Session;
use secrecy::SecretString;
use tokio::net::TcpListener;

fn connect_failure(result: Result<Box<dyn Session>, Error>) -> (ConnectErrorKind, String) {
    match result {
        Err(Error::Connect { kind, message }) => (kind, message),
        Err(other) => panic!("expected a connect error, got {other:?}"),
        Ok(_) => panic!("expected a connect error, got a session"),
    }
}

fn settings(url: &str) -> (ConnectionConfig, Option<SecretString>) {
    parse(url)
}

async fn attempt(url: &str) -> Result<Box<dyn Session>, Error> {
    let (config, secret) = settings(url);
    try_connect(&config, secret.as_ref()).await
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_product_version_and_name() {
    let mut session = Server::SqlServer2022.connect().await;
    assert_eq!(session.server().product, "SQL Server");
    let version = session.server().version.clone();
    assert!(version.starts_with("16.0."), "{version}");
    assert_eq!(session.server().tls, None);
    let (_, rows) = run(
        session.as_mut(),
        "select app_name(), db_name(), suser_name()",
    )
    .await
    .unwrap();
    assert_eq!(
        rows,
        [vec![
            Value::Text("querydo".into()),
            Value::Text("qd_test".into()),
            Value::Text("qd".into()),
        ]]
    );
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn refusals() {
    let (kind, message) =
        connect_failure(attempt("sqlserver://qd:wrong-secret@127.0.0.1:51433/qd_test").await);
    assert_eq!(kind, ConnectErrorKind::Auth, "{message}");
    assert!(message.contains("(18456)"), "{message}");
    assert!(!message.contains("wrong-secret"), "{message}");

    let (kind, message) =
        connect_failure(attempt("sqlserver://qd_nobody:x@127.0.0.1:51433/qd_test").await);
    assert_eq!(kind, ConnectErrorKind::Auth, "{message}");

    let (_, message) =
        connect_failure(attempt("sqlserver://qd:qd_test@127.0.0.1:51433/qd_nope").await);
    assert!(message.contains("qd_nope"), "{message}");

    let (kind, _) = connect_failure(attempt("sqlserver://qd:qd_test@127.0.0.1:1/qd_test").await);
    assert_eq!(kind, ConnectErrorKind::Network);

    for url in [
        "sqlserver://qd:qd_test@127.0.0.1:51433/qd_test?packet_size=4096",
        "sqlserver://127.0.0.1:51433/qd_test",
        "sqlserver://qd:qd_test@127.0.0.1:51433/qd_test?connect_timeout=0",
    ] {
        assert!(
            matches!(attempt(url).await, Err(Error::InvalidConfig(_))),
            "{url}"
        );
    }
}

/// A URL in the words of Microsoft's .NET client: `encrypt`, `trustServerCertificate`,
/// `trustServerCertificateCA`, any letter case.
#[tokio::test(flavor = "multi_thread")]
async fn urls_take_the_dotnet_tls_words() {
    let base = "sqlserver://qd:qd_test@localhost:51433/qd_test";
    let ca = qd_driver::tls::testing::cert("ca.pem");
    for (query, encrypted, verified) in [
        ("encrypt=false", false, false),
        ("Encrypt=True&TrustServerCertificate=true", true, false),
        (
            &format!("encrypt=true&trustServerCertificateCA={}", ca.display()),
            true,
            true,
        ),
    ] {
        let mut session = attempt(&format!("{base}?{query}"))
            .await
            .unwrap_or_else(|error| panic!("{query}: {error}"));
        let tls = session.server().tls.clone();
        assert_eq!(tls.is_some(), encrypted, "{query}");
        assert_eq!(tls.is_some_and(|tls| tls.verified), verified, "{query}");
        assert_eq!(int(session.as_mut(), "select 1").await, 1);
        session.close().await.unwrap();
    }
    match attempt(&format!("{base}?encrypt=true")).await {
        Err(Error::Tls { problem, .. }) => {
            assert_eq!(problem, qd_core::TlsProblem::UnknownCa)
        }
        other => panic!("the test CA is not among the system's: {:?}", other.err()),
    }
    assert!(matches!(
        ConnectionConfig::from_url(&format!("{base}?trustServerCertificate=true")),
        Err(Error::InvalidConfig(_))
    ));
}

/// The server answers the TCP connection and then nothing: the attempt stops at the timeout.
#[tokio::test(flavor = "multi_thread")]
async fn a_silent_server_times_out() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let held = tokio::spawn(async move {
        let mut sockets = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            sockets.push(socket);
        }
    });
    let started = Instant::now();
    let (kind, message) = connect_failure(
        attempt(&format!(
            "sqlserver://qd:qd_test@127.0.0.1:{port}/qd_test?connect_timeout=1"
        ))
        .await,
    );
    let took = started.elapsed();
    assert_eq!(kind, ConnectErrorKind::Network, "{message}");
    assert_eq!(message, "no answer from the server within 1 s");
    assert!(
        took >= Duration::from_secs(1) && took < Duration::from_secs(3),
        "{took:?}"
    );
    held.abort();
}

/// The server closes the connection before the pre-login answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_hangs_up() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            drop(socket);
        }
    });
    let (kind, message) =
        connect_failure(attempt(&format!("sqlserver://qd:qd_test@127.0.0.1:{port}/qd_test")).await);
    assert!(
        matches!(kind, ConnectErrorKind::Network | ConnectErrorKind::Other),
        "{kind:?}: {message}"
    );
}

/// The password goes to the server as it is, never through a connection string where `;`, `{` or
/// `=` would mean something.
#[tokio::test(flavor = "multi_thread")]
async fn a_password_with_connection_string_characters() {
    let password = "p;a's{s}=ẅ\"1";
    let mut admin = Server::SqlServer2022.connect().await;
    let drop = "if suser_id(N'qd_test_pw') is not null drop login qd_test_pw";
    exec(admin.as_mut(), drop).await;
    exec(
        admin.as_mut(),
        &format!(
            "create login qd_test_pw with password = {}, check_policy = off, \
             default_database = qd_test",
            qd_sql::quote_literal(password, qd_core::DbKind::SqlServer)
        ),
    )
    .await;
    let (mut config, _) = Server::SqlServer2022.settings();
    config.user = Some("qd_test_pw".into());
    // The login has no user in `qd_test`; every login may open `master`.
    config.database = Some("master".into());
    let mut session = connect_with(&config, Some(&SecretString::from(password))).await;
    let (_, rows) = run(session.as_mut(), "select suser_name()").await.unwrap();
    assert_eq!(rows, [vec![Value::Text("qd_test_pw".into())]]);
    session.close().await.unwrap();

    let (kind, _) =
        connect_failure(try_connect(&config, Some(&SecretString::from("p;a's{s}=ẅ\"2"))).await);
    assert_eq!(kind, ConnectErrorKind::Auth);
    exec(admin.as_mut(), drop).await;
    admin.close().await.unwrap();
}

/// After `close` the server holds no session for it.
#[tokio::test(flavor = "multi_thread")]
async fn close_ends_the_server_session() {
    let mut session = Server::SqlServer2022.connect().await;
    let spid = int(session.as_mut(), "select cast(@@spid as int)").await;
    session.close().await.unwrap();
    let mut admin = Server::SqlServer2022.connect().await;
    let sql = format!(
        "select count(*) from sys.dm_exec_sessions where session_id = {spid} \
         and program_name = N'querydo' and login_time < dateadd(second, -1, sysdatetime())"
    );
    let mut left = 1;
    for _ in 0..20 {
        left = int(admin.as_mut(), &sql).await;
        if left == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(left, 0, "session {spid} still open");
    admin.close().await.unwrap();
}
