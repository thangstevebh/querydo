//! `qd` on the MongoDB 9.0 of `docker/compose.yml`, over TLS that checks the CA and the host name,
//! directly and through the SSH server.

#[allow(dead_code)]
mod common;
#[allow(dead_code)]
#[path = "../../../crates/qd-driver-mongodb/tests/common/server.rs"]
mod server;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use bson::{Bson, Document, doc};
use common::{Ran, run};
use serde_json::Value as Json;
use server::{DATABASE, PASSWORD, Server};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("qd-mongodb-db-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).display().to_string()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The password goes in `QD_PASSWORD`, and nothing is saved, so the login keychain is left alone.
fn qd(dir: &Dir, user: &str, args: &[&str]) -> Ran {
    let url = Server::Main.config(user).to_url();
    let mut all = args.to_vec();
    all.extend(["--url", &url]);
    alone(dir, &all)
}

fn alone(dir: &Dir, args: &[&str]) -> Ran {
    run(Command::new(env!("CARGO_BIN_EXE_qd"))
        .args(args)
        .env("QD_CONFIG_DIR", &dir.0)
        .env("QD_DATA_DIR", dir.0.join("data"))
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", PASSWORD)
        .stdin(Stdio::null()))
}

fn done(ran: Ran) -> String {
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    ran.stdout
}

/// `{_id, n, city, at: {level}, coupon}`: the coupon is `null` for one in three and missing for
/// another.
fn numbered(count: i32) -> Vec<Document> {
    let document = |n: i32| {
        let mut document = doc! {
            "_id": n, "n": i64::from(n), "city": if n % 2 == 0 { "Hue" } else { "Turin" },
            "at": { "level": n % 10 },
        };
        match n % 3 {
            0 => document.insert("coupon", Bson::Null),
            1 => document.insert("coupon", "WELCOME"),
            _ => None,
        };
        document
    };
    (1..=count).map(document).collect()
}

/// A collection of these tests, made again.
async fn made(name: &str, count: i32) -> String {
    let mut admin = Server::Main.admin("qd").await;
    admin.fill(name, numbered(count)).await;
    let index = doc! { "key": { "at.level": -1 }, "name": "level" };
    admin.index(name, index).await;
    format!("{DATABASE}.{name}")
}

async fn dropped(name: &str) {
    Server::Main.admin("qd").await.drop(name).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn filters_sorts_and_runs_pipelines() {
    let dir = Dir::new("read");
    let name = "qd_cli_read";
    let orders = made(name, 9_000).await;
    let read = |more: &[&str]| {
        let mut args = vec!["documents", orders.as_str(), "-q"];
        args.extend(more);
        done(qd(&dir, "qd", &args))
    };
    let some = [
        "--filter",
        "{n: {$lte: 4}}",
        "--sort",
        "_id",
        "--columns",
        "n,at.level,coupon",
    ];
    assert_eq!(
        read(&some),
        "n\tat.level\tcoupon\n1\t1\tWELCOME\n2\t2\t\n3\t3\t\\N\n4\t4\tWELCOME\n"
    );
    let last = [
        "--sort",
        "n",
        "--desc",
        "--limit",
        "2",
        "--columns",
        "_id",
        "--no-header",
    ];
    assert_eq!(read(&last), "9000\n8999\n");
    let count = |filter: &str| {
        let ran = read(&["--filter", filter, "--columns", "_id", "--no-header"]);
        ran.lines().count()
    };
    assert_eq!(count("{coupon: {$exists: false}}"), 3_000);
    assert_eq!(count("{coupon: null}"), 6_000);
    assert_eq!(count("{city: /^hu/i, 'at.level': 4}"), 900);
    assert_eq!(count("{}"), 9_000);

    let stages = "[{$match: {n: {$gt: 0}}},\n {$group: {_id: '$city', n: {$sum: 1}}},\n \
                  {$sort: {_id: 1}}]";
    assert_eq!(
        read(&["--pipeline", stages, "--columns", "_id,n"]),
        "_id\tn\nHue\t4500\nTurin\t4500\n"
    );
    let first = read(&["--pipeline", stages, "--to-stage", "1", "--format", "jsonl"]);
    assert_eq!(first.lines().count(), 9_000);

    let wrong = ["documents", &orders, "--filter", "{n: {$gtt: 1}}"];
    let ran = qd(&dir, "qd", &wrong);
    assert_eq!(ran.code, Some(1));
    assert_eq!(ran.stderr, "error: unknown operator: $gtt (BadValue)\n");
    dropped(name).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn files_and_tables_hold_every_document() {
    let dir = Dir::new("files");
    let name = "qd_cli_files";
    let orders = made(name, 12_345).await;
    let out = dir.path("all.jsonl");
    done(qd(&dir, "qd_read", &["documents", &orders, "-o", &out]));
    let text = fs::read_to_string(&out).unwrap();
    let mut ids: Vec<i64> = text
        .lines()
        .map(|line| serde_json::from_str::<Json>(line).unwrap()["_id"].as_i64())
        .map(Option::unwrap)
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, (1..=12_345).collect::<Vec<i64>>());

    let table = ["documents", &orders, "--format", "table"];
    let table = done(qd(&dir, "qd_read", &table));
    assert_eq!(table.lines().count(), 12_345 + 2);
    dropped(name).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn through_ssh_as_directly() {
    let dir = Dir::new("ssh");
    let keys = env::var_os("QD_TEST_SSH_KEYS")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docker/sshd/keys"));
    let key = fs::read_to_string(keys.join("ssh_host_ed25519_key.pub"));
    let key = key.expect("start the test SSH server: docker compose -f docker/compose.yml up -d");
    let addr = env::var("QD_TEST_SSH_ADDR").unwrap_or_else(|_| "127.0.0.1:52222".into());
    let (host, port) = addr.rsplit_once(':').unwrap();
    fs::write(dir.0.join("known_hosts"), format!("[{host}]:{port} {key}")).unwrap();

    let name = "qd_cli_ssh";
    let orders = made(name, 3_000).await;
    let filter = ["documents", &orders, "--filter", "{n: {$lte: 1500}}"];
    let direct = done(qd(&dir, "qd", &filter));
    // By the name the SSH server knows it by, which its certificate has too.
    let ca = server::cert("ca.pem");
    let url = format!(
        "mongodb://qd@mongodb:27017/?tls=true&tlsCAFile={}",
        ca.display()
    );
    let ssh = format!("qd@{addr}");
    let mut args = filter.to_vec();
    args.extend(["--url", &url, "--ssh", &ssh]);
    assert_eq!(done(alone(&dir, &args)), direct);
    assert_eq!(direct.lines().count(), 1_501);
    dropped(name).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn describes_what_is_there() {
    let dir = Dir::new("schema");
    let name = "qd_cli_schema";
    let orders = made(name, 40).await;
    let mut admin = Server::Main.admin("qd").await;
    admin.drop("qd_cli_view").await;
    let view = doc! {
        "create": "qd_cli_view", "viewOn": name, "pipeline": [{ "$match": { "city": "Hue" } }],
    };
    admin.run(DATABASE, view).await;

    let databases = done(qd(&dir, "qd_read", &["schema"]));
    assert!(databases.contains("\nqd_test\tfalse\n"), "{databases}");
    let collections = done(qd(&dir, "qd_read", &["schema", DATABASE]));
    for line in [
        "\nqd_cli_schema\tcollection\t\\N\n",
        "\nqd_cli_view\tview\tqd_cli_schema\n",
    ] {
        assert!(collections.contains(line), "{collections}");
    }
    assert_eq!(
        done(qd(&dir, "qd_read", &["schema", &orders])),
        "name\tkeys\tunique\tsparse\tpartial\thidden\texpires_after_seconds\n\
         _id_\t{_id: 1}\ttrue\tfalse\tfalse\tfalse\t\\N\n\
         level\t{\"at.level\": -1}\tfalse\tfalse\tfalse\tfalse\t\\N\n\
         name\tvalue\nKind\tcollection\nEstimated documents\t40\n"
    );
    let view = format!("{DATABASE}.qd_cli_view");
    let read = done(qd(
        &dir,
        "qd_read",
        &["documents", &view, "--format", "jsonl"],
    ));
    assert_eq!(read.lines().count(), 20);
    let missing = qd(&dir, "qd_read", &["documents", "qd_test.qd_cli_nope"]);
    assert_eq!(missing.code, Some(1));
    assert_eq!(
        missing.stderr,
        "error: no collection qd_test.qd_cli_nope; `qd schema qd_test` lists them\n"
    );
    admin.drop("qd_cli_view").await;
    admin.drop(name).await;
}
