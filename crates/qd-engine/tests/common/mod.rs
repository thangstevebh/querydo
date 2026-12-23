#![allow(dead_code)]

pub mod meta;

use std::env;
use std::time::Duration;

use qd_core::{ConnectionConfig, Value};
use qd_engine::{Engine, RunState, Secrets, SessionHandle, SessionOptions, Settings};

/// Test-only defaults of `docker/compose.yml`.
const DEFAULT_URL: &str = "postgres://qd:qd_test@127.0.0.1:55432/qd_test";

pub async fn open(idle_close: Option<Duration>) -> SessionHandle {
    let url = env::var("QD_TEST_POSTGRES_URL").unwrap_or_else(|_| DEFAULT_URL.to_owned());
    let (config, secret) =
        ConnectionConfig::from_url(&url).expect("QD_TEST_POSTGRES_URL is not a valid URL");
    let engine = Engine::with_default_drivers(Settings::default());
    let options = SessionOptions {
        idle_close,
        ..engine.session_options()
    };
    engine
        .open(&config, &Secrets::database(secret.clone()), options)
        .await
        .unwrap_or_else(|error| {
            panic!(
                "cannot reach the test PostgreSQL ({error}); start it with \
                 `docker compose -f docker/compose.yml up -d --wait`"
            )
        })
}

/// Runs a query returning one integer and gives it back.
pub async fn int(session: &SessionHandle, sql: &str) -> i64 {
    let mut run = session.run(sql).await.unwrap();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Done, "{sql}");
    match run.buffer().rows(0..1).get(0).map(|row| &row[..]) {
        Some([Value::Int(n)]) => *n,
        other => panic!("{sql}: expected one Int, got {other:?}"),
    }
}
