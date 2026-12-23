#![allow(dead_code)]

use std::env;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use futures_util::TryStreamExt;
use qd_core::ConnectionConfig;
use qd_engine::{Engine, RunState, Secrets, SessionHandle, Settings};

/// Test-only defaults of `docker/compose.yml`.
const DEFAULT_URL: &str = "postgres://qd:qd_test@127.0.0.1:55432/qd_test";

fn url() -> String {
    env::var("QD_TEST_POSTGRES_URL").unwrap_or_else(|_| DEFAULT_URL.to_owned())
}

pub async fn open() -> SessionHandle {
    let (config, secret) =
        ConnectionConfig::from_url(&url()).expect("QD_TEST_POSTGRES_URL is not a valid URL");
    let engine = Engine::with_default_drivers(Settings::default());
    engine
        .open(
            &config,
            &Secrets::database(secret.clone()),
            engine.session_options(),
        )
        .await
        .unwrap_or_else(|error| {
            panic!(
                "cannot reach the test PostgreSQL ({error}); start it with \
                 `docker compose -f docker/compose.yml up -d --wait`"
            )
        })
}

pub async fn run(session: &SessionHandle, sql: &str) {
    let mut run = session.run(sql).await.unwrap();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Done, "{sql}");
}

/// What PostgreSQL's own `COPY (…) TO STDOUT (FORMAT csv, HEADER)` writes for `sql`, from a
/// separate tokio-postgres connection that first runs `setup`.
pub async fn copy_csv(setup: &[&str], sql: &str) -> String {
    copy(setup, sql, "csv").await
}

/// The same with `FORMAT text`.
pub async fn copy_text(setup: &[&str], sql: &str) -> String {
    copy(setup, sql, "text").await
}

async fn copy(setup: &[&str], sql: &str, format: &str) -> String {
    let (client, connection) = tokio_postgres::connect(&url(), tokio_postgres::NoTls)
        .await
        .expect("connect for COPY");
    tokio::spawn(connection);
    for statement in setup {
        client.batch_execute(statement).await.expect(statement);
    }
    let stream = client
        .copy_out(&format!("copy ({sql}) to stdout (format {format}, header)"))
        .await
        .expect("COPY");
    let chunks: Vec<_> = stream.try_collect().await.expect("COPY data");
    String::from_utf8(chunks.concat()).expect("COPY is UTF-8")
}

/// A writer the test can read after the sink, which owns its copy, is gone.
#[derive(Clone, Default)]
pub struct Shared(Arc<Mutex<Vec<u8>>>);

impl Shared {
    pub fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).expect("UTF-8 output")
    }
}

impl Write for Shared {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
