//! The Qdrant 1.20 of `docker/compose.yml` and the collection the tests of the engine and of `qd`
//! (`apps/cli/tests/qdrant_db.rs`) read. Only the setup writes: neither has a request that does.

use std::env;

use qd_core::{ConnectionConfig, PointId, TlsMode};
use qd_engine::{PointsHandle, Secrets};
use secrecy::ExposeSecret;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub const NAME: &str = "qd_test_engine";
pub const POINTS: u64 = 10_000;
/// On point 1, so a collection left by an older setup is made again.
const SETUP: &str = "engine v1";

pub fn url() -> String {
    env::var("QD_TEST_QDRANT_URL").unwrap_or_else(|_| {
        let ca = qd_driver::tls::testing::cert("ca.pem");
        format!(
            "qdrant://:qd_test@localhost:56333?sslmode=verify-full&sslrootcert={}",
            percent(&ca.to_string_lossy())
        )
    })
}

fn percent(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

pub fn settings() -> (ConnectionConfig, Secrets) {
    let (config, secret) = ConnectionConfig::from_url(&url()).expect("a test URL");
    (config, Secrets::database(secret))
}

/// Makes the collection again unless it is there as this setup makes it.
pub async fn ensure(handle: &PointsHandle) {
    if let Ok(info) = handle.collection(NAME).await
        && info.points == Some(POINTS)
        && let Ok(Some(one)) = handle.point(NAME, PointId::Number(1), false).await
        && one.payload.contains(SETUP)
    {
        return;
    }
    let path = format!("/collections/{NAME}");
    admin("DELETE", &path, "").await;
    ok(
        "PUT",
        &path,
        r#"{"vectors":{"size":4,"distance":"Cosine"}}"#.into(),
    )
    .await;
    ok(
        "PUT",
        &format!("{path}/index?wait=true"),
        r#"{"field_name":"n","field_schema":"integer"}"#.into(),
    )
    .await;
    let ids: Vec<u64> = (1..=POINTS).collect();
    for batch in ids.chunks(1_000) {
        let points: Vec<String> = batch
            .iter()
            .map(|n| {
                let setup = if *n == 1 {
                    format!(r#","setup":"{SETUP}""#)
                } else {
                    String::new()
                };
                format!(
                    r#"{{"id":{n},"vector":[{},{},{},1],"payload":{{"n":{n},"name":"point {n} word{}"{setup}}}}}"#,
                    n % 7 + 1,
                    n % 5 + 1,
                    n % 3 + 1,
                    n % 300,
                )
            })
            .collect();
        let body = format!(r#"{{"points":[{}]}}"#, points.join(","));
        ok("PUT", &format!("{path}/points?wait=true"), body).await;
    }
}

pub async fn ok(method: &str, path: &str, body: String) {
    let (status, answer) = admin(method, path, &body).await;
    assert!(status < 300, "{method} {path}: {status} {answer}");
}

/// A request of the setup, which writes: HTTP/1.1 by hand, one connection each, as the engine
/// has no HTTP client of its own.
pub async fn admin(method: &str, path: &str, body: &str) -> (u16, String) {
    let (config, secrets) = settings();
    let host = config.host.clone().unwrap_or_else(|| "localhost".into());
    let port = config.port.unwrap_or(6333);
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nhost: {host}:{port}\r\ncontent-type: application/json\r\n\
         content-length: {}\r\nconnection: close\r\n",
        body.len()
    );
    if let Some(key) = &secrets.database {
        request.push_str(&format!("api-key: {}\r\n", key.expose_secret()));
    }
    request.push_str("\r\n");
    request.push_str(body);
    let tcp = TcpStream::connect((host.as_str(), port)).await.unwrap();
    let mut answer = Vec::new();
    if config.tls.mode() == TlsMode::Disable {
        exchange(tcp, &request, &mut answer).await;
    } else {
        let client = qd_driver::tls::client_config(&config.tls).unwrap().unwrap();
        let name = qd_driver::tls::server_name(&config).unwrap();
        let tls = tokio_rustls::TlsConnector::from(client)
            .connect(name, tcp)
            .await
            .unwrap();
        exchange(tls, &request, &mut answer).await;
    }
    let answer = String::from_utf8_lossy(&answer).into_owned();
    let status = answer
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("{method} {path}: not HTTP: {answer}"));
    (status, answer)
}

async fn exchange(
    mut io: impl AsyncReadExt + AsyncWriteExt + Unpin,
    request: &str,
    answer: &mut Vec<u8>,
) {
    io.write_all(request.as_bytes()).await.unwrap();
    // A server that closes without TLS close_notify ends the read with an error; the answer
    // is whole by then.
    let _ = io.read_to_end(answer).await;
}
