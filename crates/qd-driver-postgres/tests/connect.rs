//! Connection settings and connect errors.

mod common;

use qd_core::{ConnectErrorKind, ConnectionConfig, Error, Value};
use qd_driver::Driver;
use qd_driver_postgres::PostgresDriver;
use secrecy::SecretString;

/// A password no server knows, to show it never leaks into an error.
const MARKER: &str = "qd-marker-pw-5d1c9e";

async fn connect_error(config: &ConnectionConfig, secret: Option<&SecretString>) -> Error {
    match PostgresDriver::new().connect(config, secret).await {
        Ok(_) => panic!("expected the connection to fail"),
        Err(error) => error,
    }
}

fn kind(error: &Error) -> ConnectErrorKind {
    match error {
        Error::Connect { kind, .. } => *kind,
        other => panic!("expected a connect error, got {other:?}"),
    }
}

#[tokio::test]
async fn reports_server_and_application_name() {
    let mut session = common::connect().await;
    assert_eq!(session.server().product, "PostgreSQL");
    assert!(
        session.server().version.starts_with("18"),
        "{}",
        session.server().version
    );
    let (_, rows) = common::run(session.as_mut(), "show application_name")
        .await
        .unwrap();
    assert_eq!(rows, [vec![Value::Text("querydo".into())]]);
    session.close().await.unwrap();
}

#[tokio::test]
async fn wrong_or_missing_password_is_auth() {
    let (config, _) = common::settings();
    let error = connect_error(&config, Some(&SecretString::from(MARKER))).await;
    assert_eq!(kind(&error), ConnectErrorKind::Auth, "{error}");
    assert!(!error.to_string().contains(MARKER));
    assert!(!format!("{error:?}").contains(MARKER));

    let error = connect_error(&config, None).await;
    assert_eq!(kind(&error), ConnectErrorKind::Auth, "{error}");
}

/// `localhost` is `127.0.0.1` and `::1`; the test server listens on the first only. The refused
/// `::1` used to hide the server's answer on `127.0.0.1`.
#[tokio::test]
async fn a_host_with_several_addresses_reports_what_the_server_said() {
    let (mut config, _) = common::settings();
    config.host = Some("localhost".into());
    let error = connect_error(&config, Some(&SecretString::from(MARKER))).await;
    assert_eq!(kind(&error), ConnectErrorKind::Auth, "{error}");

    let (mut config, secret) = common::settings();
    config.host = Some("localhost".into());
    let mut session = PostgresDriver::new()
        .connect(&config, secret.as_ref())
        .await
        .expect("one of the addresses answers");
    assert_eq!(common::int(session.as_mut(), "select 1").await, 1);
}

#[tokio::test]
async fn closed_port_is_network() {
    let (mut config, secret) = common::settings();
    config.host = Some("127.0.0.1".into());
    config.port = Some(1);
    let error = connect_error(&config, secret.as_ref()).await;
    assert_eq!(kind(&error), ConnectErrorKind::Network, "{error}");
}

#[tokio::test]
async fn unknown_database_is_other() {
    let (mut config, secret) = common::settings();
    config.database = Some("qd_driver_no_such_db".into());
    let error = connect_error(&config, secret.as_ref()).await;
    assert_eq!(kind(&error), ConnectErrorKind::Other, "{error}");
    assert!(error.to_string().contains("3D000"), "{error}");
}

#[tokio::test]
async fn options_it_cannot_honour_are_refused_before_connecting() {
    let (config, secret) = common::settings();
    let mut tls = config.clone();
    tls.options.insert("sslmode".into(), "require".into());
    assert!(matches!(
        connect_error(&tls, secret.as_ref()).await,
        Error::InvalidConfig(_)
    ));
    let mut unknown = config.clone();
    unknown
        .options
        .insert("target_session_attrs".into(), "read-write".into());
    assert!(matches!(
        connect_error(&unknown, secret.as_ref()).await,
        Error::InvalidConfig(_)
    ));
}

/// A role whose settings cut floats (`extra_float_digits = 0`, the default before PostgreSQL 12)
/// still reads every digit: the driver sets 3 once connected. A statement of the user's own changes
/// it for the rest of the session.
#[tokio::test]
async fn floats_keep_every_digit_whatever_the_role_says() {
    const ROLE: &str = "qd_short_floats";
    let mut admin = common::connect().await;
    for sql in [
        format!("drop role if exists {ROLE}"),
        format!("create role {ROLE} login password '{ROLE}'"),
        format!("alter role {ROLE} set extra_float_digits = 0"),
    ] {
        common::run(admin.as_mut(), &sql).await.unwrap();
    }
    let (mut config, _) = common::settings();
    config.user = Some(ROLE.to_owned());
    let mut session = PostgresDriver::new()
        .connect(&config, Some(&SecretString::from(ROLE)))
        .await
        .unwrap();
    let sql = "select 16777217::float4, 0.123456789::float4, 0.1::float8 * 3";
    let (_, rows) = common::run(session.as_mut(), sql).await.unwrap();
    assert_eq!(
        rows,
        [vec![
            Value::Float32(16_777_216.0),
            Value::Float32(0.123_456_79),
            Value::Float64(0.300_000_000_000_000_04),
        ]]
    );
    common::run(session.as_mut(), "set extra_float_digits = 0")
        .await
        .unwrap();
    let (_, rows) = common::run(session.as_mut(), sql).await.unwrap();
    assert_eq!(
        rows,
        [vec![
            Value::Float32(16_777_200.0),
            Value::Float32(0.123_457),
            Value::Float64(0.3),
        ]]
    );
    session.close().await.unwrap();
    common::run(admin.as_mut(), &format!("drop role {ROLE}"))
        .await
        .unwrap();
    admin.close().await.unwrap();
}
