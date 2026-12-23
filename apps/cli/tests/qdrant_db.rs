//! `qd` on the Qdrant 1.20 of `docker/compose.yml`, over TLS that checks the CA and the host
//! name, on the collection the engine's tests read.

#[allow(dead_code)]
mod common;
#[allow(dead_code)]
#[path = "../../../crates/qd-engine/tests/common/qdrant.rs"]
mod qdrant;

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use common::{Ran, run};
use qd_engine::{Engine, Settings};
use qdrant::{NAME, POINTS, ensure, settings};
use secrecy::ExposeSecret;
use tokio::sync::OnceCell;

async fn ready() {
    static MADE: OnceCell<()> = OnceCell::const_new();
    MADE.get_or_init(async || {
        let engine = Engine::with_default_drivers(Settings::default());
        let (config, secrets) = settings();
        let handle = engine
            .open_points(&config, &secrets)
            .await
            .unwrap_or_else(|error| panic!("{error}; start Qdrant with docker compose"));
        ensure(&handle).await;
    })
    .await;
}

/// The key goes in `QD_PASSWORD`, and nothing is saved, so the login keychain is left alone.
fn qd(args: &[&str]) -> Ran {
    let (config, secrets) = settings();
    let key = secrets.database.expect("the test server has a key");
    let none = env::temp_dir().join(format!("qd-qdrant-db-test-{}-none", std::process::id()));
    run(Command::new(env!("CARGO_BIN_EXE_qd"))
        .args(args)
        .args(["--url", &config.to_url()])
        .env("QD_CONFIG_DIR", none)
        .env("QD_PASSWORD", key.expose_secret())
        .stdin(Stdio::null()))
}

fn ids(ran: &Ran) -> Vec<u64> {
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let lines = ran.stdout.lines().skip(1);
    lines
        .map(|line| line.split('\t').next().unwrap().parse().unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_has_a_line_for_every_point() {
    ready().await;
    let out: PathBuf =
        env::temp_dir().join(format!("qd-qdrant-db-test-{}.csv", std::process::id()));
    let ran = qd(&["points", NAME, "-o", out.to_str().unwrap()]);
    let text = fs::read_to_string(&out);
    let _ = fs::remove_file(&out);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let text = text.unwrap();
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("id,n,name,setup,other keys"));
    assert_eq!(lines.count() as u64, POINTS);
}

#[tokio::test(flavor = "multi_thread")]
async fn filters_sorts_and_finds_similar_points() {
    ready().await;
    let under = r#"{"must":[{"key":"n","range":{"lte":4}}]}"#;
    assert_eq!(ids(&qd(&["points", NAME, "--filter", under])), [1, 2, 3, 4]);
    let last = ["points", NAME, "--sort", "n", "--desc", "--limit", "3"];
    let ran = qd(&last);
    assert_eq!(ids(&ran), [POINTS, POINTS - 1, POINTS - 2]);
    assert!(!ran.stderr.contains("warning"), "{}", ran.stderr);
    let like = qd(&["points", NAME, "--like", "5", "--exact"]);
    let similar = ids(&like);
    assert_eq!(similar.len(), 20);
    assert!(!similar.contains(&5));
    assert!(like.stdout.starts_with("id\tscore\t"), "{}", like.stdout);

    let wrong = r#"{"musst":[]}"#;
    let ran = qd(&["points", NAME, "--filter", wrong]);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(ran.stderr.contains("musst"), "{}", ran.stderr);
    let missing = qd(&["points", "qd_test_nope"]);
    assert_eq!(missing.code, Some(1));
    assert!(
        missing.stderr.contains("doesn't exist"),
        "{}",
        missing.stderr
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn describes_the_collection() {
    ready().await;
    let list = qd(&["schema"]);
    assert_eq!(list.code, Some(0), "{}", list.stderr);
    assert!(
        list.stdout.lines().any(|name| name == NAME),
        "{}",
        list.stdout
    );
    let one = qd(&["schema", NAME]);
    assert_eq!(one.code, Some(0), "{}", one.stderr);
    assert_eq!(
        one.stdout,
        format!(
            "name\tsize\tdistance\tkind\n\\N\t4\tCosine\tdense\nkey\ttype\nn\tinteger\n\
             name\tvalue\nEstimated points\t{POINTS}\n"
        )
    );
}
