//! Connecting, refusals, the server's RSA key and the extra connection.

mod common;

use std::time::{Duration, Instant};

use common::{Server, connect_url, exec, int, run, try_connect};
use qd_core::{ConnectErrorKind, Error, Value};
use qd_driver::Session;

fn port(server: Server) -> u16 {
    common::parse(&server.url()).0.port.unwrap()
}

fn connect_failure(result: Result<Box<dyn Session>, Error>) -> (ConnectErrorKind, String) {
    match result {
        Err(Error::Connect { kind, message }) => (kind, message),
        Err(other) => panic!("expected a connect error, got {other:?}"),
        Ok(_) => panic!("expected a connect error, got a session"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_product_and_version() {
    for (server, product, version) in [
        (Server::MySql, "MySQL", "8.4"),
        (Server::MariaDb, "MariaDB", "11.8"),
    ] {
        let session = server.connect().await;
        assert_eq!(session.server().product, product);
        assert!(
            session.server().version.starts_with(version),
            "{}",
            session.server().version
        );
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn refusals() {
    for server in Server::ALL {
        let port = port(server);
        let (kind, message) = connect_failure(
            try_connect(&format!("mysql://qd:wrong-secret@127.0.0.1:{port}/qd_test")).await,
        );
        // MySQL answers a wrong password with a request for the full one.
        let expected = match server {
            Server::MySql | Server::MySql80 => ConnectErrorKind::Other,
            Server::MariaDb | Server::MariaDb1011 => ConnectErrorKind::Auth,
        };
        assert_eq!(kind, expected, "{message}");
        assert!(!message.contains("wrong-secret"), "{message}");
        let (kind, message) = connect_failure(
            try_connect(&format!(
                "mysql://qd:wrong-secret@127.0.0.1:{port}/qd_test?get_server_public_key=on"
            ))
            .await,
        );
        assert_eq!(kind, ConnectErrorKind::Auth, "{message}");

        // For a user that does not exist MySQL picks a plugin at random and keeps it until it
        // restarts: `caching_sha2_password` gives the wrong-password answer above, the others
        // `Auth`. With the server's key every plugin gives `Auth`.
        let (kind, message) =
            connect_failure(try_connect(&format!("mysql://qd_nobody:x@127.0.0.1:{port}")).await);
        let expected: &[ConnectErrorKind] = match server {
            Server::MySql | Server::MySql80 => &[ConnectErrorKind::Auth, ConnectErrorKind::Other],
            Server::MariaDb | Server::MariaDb1011 => &[ConnectErrorKind::Auth],
        };
        assert!(expected.contains(&kind), "{kind:?}: {message}");
        let (kind, message) = connect_failure(
            try_connect(&format!(
                "mysql://qd_nobody:x@127.0.0.1:{port}?get_server_public_key=on"
            ))
            .await,
        );
        assert_eq!(kind, ConnectErrorKind::Auth, "{message}");

        let (kind, message) = connect_failure(
            try_connect(&format!("mysql://qd:qd_test@127.0.0.1:{port}/qd_nope")).await,
        );
        assert_eq!(kind, ConnectErrorKind::Other, "{message}");
        assert!(message.contains("qd_nope"), "{message}");

        let unknown = try_connect(&format!(
            "mysql://qd:qd_test@127.0.0.1:{port}/qd_test?tls=on"
        ))
        .await;
        assert!(
            matches!(unknown, Err(Error::InvalidConfig(_))),
            "{:?}",
            unknown.err()
        );
    }
    let (kind, _) = connect_failure(try_connect("mysql://qd:qd_test@127.0.0.1:1/qd_test").await);
    assert_eq!(kind, ConnectErrorKind::Network);
}

/// A new `caching_sha2_password` user needs the full password once. Without TLS the driver refuses
/// to fetch the server's key unless told to; once the server caches the hash, later logins need no
/// key.
#[tokio::test(flavor = "multi_thread")]
async fn server_public_key_only_when_asked() {
    let server = Server::MySql;
    let port = port(server);
    let mut root = server.connect_root().await;
    exec(root.as_mut(), "drop user if exists qd_test_rsa").await;
    exec(
        root.as_mut(),
        "create user qd_test_rsa identified with caching_sha2_password by 'qd_rsa_pw'",
    )
    .await;
    let url = format!("mysql://qd_test_rsa:qd_rsa_pw@127.0.0.1:{port}");

    let (kind, message) = connect_failure(try_connect(&url).await);
    assert_eq!(kind, ConnectErrorKind::Other);
    assert!(message.contains("?get_server_public_key=on"), "{message}");
    let session = connect_url(&format!("{url}?get_server_public_key=on")).await;
    session.close().await.unwrap();
    let session = connect_url(&url).await;
    session.close().await.unwrap();

    exec(root.as_mut(), "drop user qd_test_rsa").await;
    root.close().await.unwrap();
}

/// The server closes an idle extra connection after `wait_timeout`; `cancel` opens a new one.
#[tokio::test(flavor = "multi_thread")]
async fn cancel_reopens_a_closed_extra_connection() {
    for server in Server::ALL {
        let user = format!("qd_test_aux_{}", server.name());
        let mut root = server.connect_root().await;
        exec(root.as_mut(), &format!("drop user if exists {user}")).await;
        exec(
            root.as_mut(),
            &format!("create user {user} identified by 'qd_aux_pw'"),
        )
        .await;
        let mut session = connect_url(&format!(
            "mysql://{user}:qd_aux_pw@127.0.0.1:{}?get_server_public_key=on",
            port(server)
        ))
        .await;
        let main = int(session.as_mut(), "select cast(connection_id() as signed)").await;
        let (_, others) = run(
            root.as_mut(),
            &format!(
                "select id from information_schema.processlist \
                 where user = '{user}' and id <> {main}"
            ),
        )
        .await
        .unwrap();
        assert_eq!(others.len(), 1, "one extra connection");
        for row in others {
            let id = match row.as_slice() {
                [Value::Int(id)] => id.to_string(),
                [Value::UInt(id)] => id.to_string(),
                other => panic!("{other:?}"),
            };
            exec(root.as_mut(), &format!("kill connection {id}")).await;
        }

        let canceller = session.canceller();
        let slow = async {
            let result = run(session.as_mut(), "select sleep(30)").await;
            (result, Instant::now())
        };
        let cancel = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let sent = Instant::now();
            canceller.cancel().await.unwrap();
            sent
        };
        let ((result, finished), sent) = tokio::join!(slow, cancel);
        assert!(
            matches!(result, Ok(_) | Err(Error::Cancelled)),
            "{result:?}"
        );
        assert!(finished - sent < Duration::from_secs(1));
        assert_eq!(int(session.as_mut(), "select 1").await, 1);
        session.close().await.unwrap();

        exec(root.as_mut(), &format!("drop user {user}")).await;
        root.close().await.unwrap();
    }
}
