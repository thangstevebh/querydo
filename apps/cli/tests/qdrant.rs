//! `qd` on Qdrant, against the fake server of the driver's tests, which records every request: `qd`
//! sends nothing but the eight reads the driver allows, whatever the command. `qdrant_db.rs` runs
//! on the real one.

#[allow(dead_code)]
mod common;
#[allow(dead_code)]
#[path = "../../../crates/qd-driver-qdrant/tests/common/fake.rs"]
mod fake;

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::{Ran, answer, run};
use fake::{Data, Fake, Reply, Seen, VERSION, assert_only_reads, fake, refused};
use serde_json::{Value as Json, json};

const NO_SQL: &str = "error: Qdrant takes no SQL; `qd points COLLECTION` reads a collection, and \
                      -o writes it to a file\n";

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("qd-qdrant-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).display().to_string()
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `qd` with its connections in `dir`, no `QD_PASSWORD` and no terminal, so it never asks and
/// never reaches the login keychain.
fn qd(dir: &Path, args: &[&str]) -> Command {
    let mut command = on_a_terminal(dir, args);
    // SAFETY: setsid is async-signal-safe and touches nothing shared with the parent.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    command
}

/// As [`qd`], for [`answer`], which gives it a terminal.
fn on_a_terminal(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
    command
        .args(args)
        .env("QD_CONFIG_DIR", dir)
        .env("QD_DATA_DIR", dir.join("data"))
        .env_remove("QD_PASSWORD")
        .stdin(Stdio::null());
    command
}

fn at(fake: &Fake, dir: &Dir, args: &[&str]) -> Ran {
    let url = format!("qdrant://127.0.0.1:{}", fake.port);
    let mut all = args.to_vec();
    all.extend(["--url", &url]);
    run(&mut qd(&dir.0, &all))
}

/// Without the time of the status line.
fn said(ran: &Ran) -> String {
    ran.stderr
        .lines()
        .map(|line| match line.split_once(", ") {
            Some((points, _)) if line.starts_with('(') => format!("{points})\n"),
            _ => format!("{line}\n"),
        })
        .collect()
}

fn bodies(fake: &Fake, end: &str) -> Vec<Json> {
    let seen = fake.seen();
    let sent = seen.iter().filter(|request| request.path.ends_with(end));
    sent.map(Seen::json).collect()
}

async fn with_vectors(vectors: Json) -> Fake {
    let mut data = Data::new(5);
    data.vectors = vectors;
    fake(data).await
}

#[tokio::test(flavor = "multi_thread")]
async fn every_command_sends_only_reads() {
    let dir = Dir::new("reads");
    let fake = fake(Data::new(2_500)).await;
    let url = format!("qdrant://127.0.0.1:{}", fake.port);
    let out = dir.path("out.csv");
    let reads: &[&[&str]] = &[
        &["conn", "add", "vectors", "--url", &url],
        &["conn", "edit", "vectors", "--url", &url],
        &["conn", "list"],
        &["schema", "--conn", "vectors"],
        &["schema", "--conn", "vectors", "a b#"],
        &["points", "a b#", "--conn", "vectors"],
        &["points", "a b#", "--conn", "vectors", "--format", "table"],
        &[
            "points",
            "a b#",
            "--conn",
            "vectors",
            "--vectors",
            "-o",
            &out,
        ],
        &["points", "a b#", "--conn", "vectors", "--limit", "3"],
        &["points", "a b#", "--conn", "vectors", "--sort", "rank"],
        &[
            "points", "a b#", "--conn", "vectors", "--sort", "rank", "--desc",
        ],
        &[
            "points", "a b#", "--conn", "vectors", "--like", "1", "--exact",
        ],
        &[
            "points",
            "a b#",
            "--conn",
            "vectors",
            "--filter",
            r#"{"must":[],"limit":1}"#,
        ],
    ];
    for args in reads {
        let ran = run(&mut qd(&dir.0, args));
        assert_eq!(ran.code, Some(0), "{args:?}: {}", ran.stderr);
    }
    let seen = fake.seen();
    assert_only_reads(&seen);
    for path in [
        "/",
        "/collections",
        "/collections/a%20b%23",
        "/collections/a%20b%23/points/scroll",
        "/collections/a%20b%23/points/count",
        "/collections/a%20b%23/points/query",
    ] {
        assert!(seen.iter().any(|request| request.path == path), "{path}");
    }
    let written = bodies(&fake, "/scroll")
        .into_iter()
        .find(|body| body["filter"]["limit"] == 1)
        .expect("the written filter went out");
    assert_eq!(written["filter"], json!({ "must": [], "limit": 1 }));
    assert_eq!(written["limit"], 200);

    let folder = dir.path("out");
    let csv = dir.path("rows.csv");
    fs::write(&csv, "id\n1\n").unwrap();
    let no_sql: &[&[&str]] = &[
        &["--conn", "vectors", "-e", "select 1"],
        &["--url", &url, "-e", "select 1"],
        &[
            "--conn",
            "vectors",
            "--single-transaction",
            "-e",
            "select 1",
        ],
        &[
            "--conn", "vectors", "-e", "select 1", "--format", "insert", "--table", "t",
        ],
        &["check", "--conn", "vectors", "-e", "select 1"],
        &[
            "export", "--conn", "vectors", "--table", "t", "--dir", &folder,
        ],
        &["import", "--conn", "vectors", "--table", "t", &csv],
        &[
            "copy", "--from", "vectors", "--to", "vectors", "--tables", "t",
        ],
        &["format", "--conn", "vectors", "-f", &csv],
    ];
    for args in no_sql {
        let ran = run(&mut qd(&dir.0, args));
        assert_eq!(ran.code, Some(2), "{args:?}: {}", ran.stderr);
        assert_eq!(ran.stderr, NO_SQL, "{args:?}");
        assert_eq!(ran.stdout, "", "{args:?}");
    }
    let production = ["conn", "edit", "vectors", "--env", "Production"];
    assert_eq!(run(&mut qd(&dir.0, &production)).code, Some(0));
    let copy = [
        "copy", "--from", "vectors", "--to", "vectors", "--tables", "t",
    ];
    assert_eq!(run(&mut qd(&dir.0, &copy)).stderr, NO_SQL);
    assert_eq!(fake.seen().len(), seen.len(), "SQL commands send nothing");
}

#[tokio::test(flavor = "multi_thread")]
async fn points_in_every_format() {
    let dir = Dir::new("formats");
    let fake = fake(Data::new(3)).await;
    let tsv = at(&fake, &dir, &["points", "products"]);
    assert_eq!(
        tsv.stdout,
        "id\tn\tname\trank\tother keys\n\
         1\t1\tp1\t\\N\t\\N\n\
         2\t2\tp2\t0\t\\N\n\
         3\t3\tp3\t\\N\t\\N\n"
    );
    assert_eq!(said(&tsv), "(3 points)\n");
    let csv = at(
        &fake,
        &dir,
        &[
            "points",
            "products",
            "--format",
            "csv",
            "--bom",
            "--delimiter",
            ";",
            "--null",
            "-",
            "--limit",
            "2",
            "-q",
        ],
    );
    assert_eq!(
        csv.stdout,
        "\u{feff}id;n;name;rank;other keys\n1;1;p1;-;-\n2;2;p2;0;-\n"
    );
    assert_eq!(csv.stderr, "");
    let table = at(&fake, &dir, &["points", "products", "--format", "table"]);
    assert_eq!(table.stdout.lines().count(), 5, "{}", table.stdout);
    assert!(table.stdout.contains("NULL"), "{}", table.stdout);
    assert_eq!(said(&table), "(3 points)\n");
    let json = at(&fake, &dir, &["points", "products", "--format", "json"]);
    let json: Json = serde_json::from_str(&json.stdout).unwrap();
    assert_eq!(json[1]["name"], "p2");
    assert_eq!(json[1]["rank"], 0);
    let lines = at(
        &fake,
        &dir,
        &["points", "products", "--format", "jsonl", "--vectors"],
    );
    assert_eq!(lines.stdout.lines().count(), 3);
    assert!(lines.stdout.contains("\"vector\""), "{}", lines.stdout);
    assert!(
        bodies(&fake, "/scroll")
            .iter()
            .any(|body| body["with_vector"] == true)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_holds_every_point() {
    let dir = Dir::new("files");
    let fake = fake(Data::new(2_500)).await;
    let out = dir.path("all.csv");
    let ran = at(&fake, &dir, &["points", "products", "-o", &out]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(said(&ran), "(2500 points)\n");
    let text = fs::read_to_string(&out).unwrap();
    assert_eq!(text.lines().count(), 2_501);
    let ids: Vec<u64> = text
        .lines()
        .skip(1)
        .map(|line| line.split(',').next().unwrap().parse().unwrap())
        .collect();
    assert_eq!(ids, (1..=2_500).collect::<Vec<u64>>());

    let parts = dir.path("part.jsonl");
    let split = ["points", "products", "-o", &parts, "--split-rows", "1000"];
    let ran = at(&fake, &dir, &split);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(ran.stderr.contains("3 files"), "{}", ran.stderr);
    let lines: Vec<usize> = ["part-001.jsonl", "part-002.jsonl", "part-003.jsonl"]
        .iter()
        .map(|name| fs::read_to_string(dir.path(name)).unwrap().lines().count())
        .collect();
    assert_eq!(lines, [1_000, 1_000, 500]);

    let sent = fake.seen().len();
    let ran = at(&fake, &dir, &split);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(
        ran.stderr
            .contains("3 files are there already; nothing was read")
    );
    assert_eq!(fake.seen().len(), sent);
    let mut replaced = split.to_vec();
    replaced.push("--yes");
    assert_eq!(at(&fake, &dir, &replaced).code, Some(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_that_fails_half_way_leaves_no_file() {
    let dir = Dir::new("half");
    let data = Data::new(2_500);
    let fake = Fake::start(move |seen| {
        if seen.json()["offset"].is_null() {
            data.answer(seen)
        } else {
            refused(500, "Service internal error: disk on fire")
        }
    })
    .await;
    let out = dir.path("all.csv");
    fs::write(&out, "before\n").unwrap();
    let ran = at(&fake, &dir, &["points", "products", "-o", &out]);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(ran.stderr.contains("disk on fire"), "{}", ran.stderr);
    assert_eq!(fs::read_to_string(&out).unwrap(), "before\n");
    assert_eq!(dir.names(), ["all.csv"]);

    let table = ["points", "products", "--format", "table"];
    let ran = at(&fake, &dir, &table);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert_eq!(ran.stdout, "");
}

#[tokio::test(flavor = "multi_thread")]
async fn sorting_says_how_many_points_it_leaves_out() {
    let dir = Dir::new("sort");
    let fake = fake(Data::new(2_500)).await;
    for format in ["tsv", "table"] {
        let sorted = ["points", "products", "--sort", "rank", "--format", format];
        let ran = at(&fake, &dir, &sorted);
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert_eq!(
            said(&ran),
            "(1250 points)\n\
             warning: 1250 points have no value to sort by in `rank` and are left out\n"
        );
    }
    let first = [
        "points", "products", "--sort", "rank", "--desc", "--limit", "1", "-q",
    ];
    let ran = at(&fake, &dir, &first);
    assert_eq!(ran.stdout.lines().nth(1), Some("2000\t2000\tp2000\t2\t\\N"));
    assert!(
        ran.stderr.starts_with("warning: 1250 points"),
        "-q keeps warnings"
    );

    let sent = bodies(&fake, "/scroll").len();
    let ran = at(&fake, &dir, &["points", "products", "--sort", "name"]);
    assert_eq!(ran.code, Some(2));
    assert_eq!(
        ran.stderr,
        "error: cannot sort by `name`: it takes an integer, float or datetime index\n\
         hint: `products` sorts by rank\n"
    );
    assert_eq!(bodies(&fake, "/scroll").len(), sent);

    let every = Data::new(10);
    let every = Data {
        rank: |id| Some(id),
        ..every
    };
    let fake = self::fake(every).await;
    let ran = at(&fake, &dir, &["points", "products", "--sort", "rank"]);
    assert_eq!(said(&ran), "(10 points)\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn similar_points_come_with_their_scores() {
    let dir = Dir::new("like");
    let fake = fake(Data::new(5)).await;
    let ran = at(&fake, &dir, &["points", "products", "--like", "1"]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let rows: Vec<&str> = ran.stdout.lines().collect();
    assert_eq!(rows[0], "id\tscore\tn\tname\trank\tother keys");
    assert_eq!(rows[1], "2\t0.9\t2\tp2\t0\t\\N");
    let sent = &bodies(&fake, "/query")[0];
    assert_eq!(sent["query"], 1);
    assert_eq!(sent["limit"], 20);
    assert!(sent["using"].is_null(), "{sent}");

    let named = with_vectors(json!({ "image": { "size": 3, "distance": "Dot" } })).await;
    let exact = [
        "points", "products", "--like", "1", "--exact", "--limit", "7",
    ];
    assert_eq!(at(&named, &dir, &exact).code, Some(0));
    let sent = &bodies(&named, "/query")[0];
    assert_eq!(sent["using"], "image", "the only vector, by its name");
    assert_eq!(sent["params"]["exact"], true);
    assert_eq!(sent["limit"], 7);

    let several = with_vectors(json!({
        "image": { "size": 3, "distance": "Dot" },
        "title": { "size": 2, "distance": "Cosine" }
    }))
    .await;
    let ran = at(&several, &dir, &["points", "products", "--like", "1"]);
    assert_eq!(ran.code, Some(2));
    assert_eq!(
        ran.stderr,
        "error: `products` has several vectors; choose one with --vector: image, title\n"
    );
    assert!(bodies(&several, "/query").is_empty());
    let title = ["points", "products", "--like", "1", "--vector", "title"];
    assert_eq!(at(&several, &dir, &title).code, Some(0));
    assert_eq!(bodies(&several, "/query")[0]["using"], "title");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_filter_that_is_no_object_is_not_sent() {
    let dir = Dir::new("filter");
    let data = Data::new(5);
    let fake = Fake::start(move |seen| {
        if seen.body.contains("musst") {
            refused(400, "Format error in JSON body: unknown field `musst`")
        } else {
            data.answer(seen)
        }
    })
    .await;
    for (filter, said) in [
        ("[]", "is not a JSON object; nothing was sent to the server"),
        ("{\"must\":", "is not valid JSON: "),
    ] {
        let ran = at(&fake, &dir, &["points", "products", "--filter", filter]);
        assert_eq!(ran.code, Some(2), "{}", ran.stderr);
        assert!(ran.stderr.contains(said), "{}", ran.stderr);
    }
    assert!(bodies(&fake, "/scroll").is_empty());
    let refused = ["points", "products", "--filter", r#"{"musst":[]}"#];
    let ran = at(&fake, &dir, &refused);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(
        ran.stderr.contains("unknown field `musst`"),
        "{}",
        ran.stderr
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_stops_a_read_and_leaves_no_file() {
    let dir = Dir::new("cancel");
    let data = Data::new(2_500);
    let fake = Fake::start(move |seen| {
        if seen.json()["offset"].is_null() {
            data.answer(seen)
        } else {
            Reply::Hang
        }
    })
    .await;
    let url = format!("qdrant://127.0.0.1:{}", fake.port);
    let out = dir.path("all.csv");
    for args in [
        &["points", "products", "--url", &url, "-o", &out][..],
        &["points", "products", "--url", &url, "--format", "table"],
    ] {
        let before = bodies(&fake, "/scroll").len();
        let child = qd(&dir.0, args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while bodies(&fake, "/scroll").len() < before + 2 {
            assert!(Instant::now() < deadline, "the second page is never asked");
            std::thread::sleep(Duration::from_millis(10));
        }
        let asked = Instant::now();
        // SAFETY: a signal to a child this test owns.
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
        let ran = common::finish(child);
        assert_eq!(ran.code, Some(130), "{}", ran.stderr);
        assert!(asked.elapsed() < Duration::from_secs(5));
        assert_eq!(ran.stderr, "cancelled\n");
        assert_eq!(ran.stdout, "");
        assert!(dir.names().is_empty(), "{:?}", dir.names());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_closed_pipe_ends_quietly() {
    let dir = Dir::new("pipe");
    let mut data = Data::new(20_000);
    data.padding = 500;
    let fake = fake(data).await;
    let url = format!("qdrant://127.0.0.1:{}", fake.port);
    let mut child = qd(
        &dir.0,
        &["points", "products", "--url", &url, "--format", "csv"],
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    let mut first = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    assert!(first.starts_with("id,"), "{first}");
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(141), "{stderr}");
    assert_eq!(stderr, "");
}

/// Answers as a server that takes `k3y-never-shown` only.
async fn locked() -> Fake {
    let data = Data::new(3);
    Fake::start(
        move |seen| match seen.headers.get("api-key").map(String::as_str) {
            _ if seen.path == "/" => Reply::Json(200, VERSION.into()),
            Some("k3y-never-shown") => data.answer(seen),
            Some(_) => Reply::Json(401, "Invalid API key or JWT".into()),
            None => Reply::Json(
                401,
                "Must provide an API key or an Authorization token".into(),
            ),
        },
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_api_key_goes_where_a_password_does() {
    let dir = Dir::new("key");
    let fake = locked().await;
    let place = format!("127.0.0.1:{}", fake.port);
    let url = format!("qdrant://{place}");
    let points = ["points", "products", "--url", &url];

    let ran = run(&mut qd(&dir.0, &points));
    assert_eq!(ran.code, Some(3));
    assert_eq!(
        ran.stderr,
        "error: authentication failed: this server needs an API key\n\
         hint: the server asks for an API key: set QD_PASSWORD, or run qd from a terminal to \
         type it\n"
    );
    let ran = run(qd(&dir.0, &points).env("QD_PASSWORD", "k3y-never-shown"));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let ran = run(qd(&dir.0, &points).env("QD_PASSWORD", "wr0ng"));
    assert_eq!(ran.code, Some(3));
    assert!(
        ran.stderr.contains("Qdrant did not accept the API key"),
        "{}",
        ran.stderr
    );
    assert!(!ran.stderr.contains("wr0ng"), "{}", ran.stderr);

    let in_url = format!("qdrant://:k3y-never-shown@{place}");
    let ran = run(&mut qd(
        &dir.0,
        &["points", "products", "--url", &in_url, "-q"],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        "warning: the API key in --url ends up in shell history and in `ps`; set QD_PASSWORD \
         instead, or leave it out and type it when asked\n"
    );

    let asked = answer(
        on_a_terminal(&dir.0, &points),
        &format!("API key for {place}: "),
        b"k3y-never-shown\n",
    );
    assert_eq!(asked.ran.code, Some(0), "{}", asked.ran.stderr);
    assert!(!asked.terminal.contains("k3y"), "{}", asked.terminal);

    let unsaved = ["conn", "add", "vectors", "--url", &url, "--no-test"];
    let asked = answer(
        on_a_terminal(&dir.0, &unsaved),
        &format!("API key for {place} (leave empty for none): "),
        b"\n",
    );
    assert_eq!(asked.ran.code, Some(0), "{}", asked.ran.stderr);
    assert_eq!(
        asked.ran.stderr,
        format!("Saved vectors ({url}); no API key saved; read-only.\n")
    );
    let ran = run(&mut qd(&dir.0, &["conn", "edit", "vectors", "--password"]));
    assert_eq!(ran.code, Some(2));
    assert_eq!(
        ran.stderr,
        "error: --password needs a terminal to type the new API key, or QD_PASSWORD\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_is_tried_saved_and_only_reads() {
    let dir = Dir::new("conn");
    let fake = fake(Data::new(3)).await;
    let url = format!("qdrant://127.0.0.1:{}", fake.port);
    let ran = run(&mut qd(&dir.0, &["conn", "add", "vectors", "--url", &url]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        format!("Saved vectors ({url}); no API key saved; read-only.\n")
    );
    let paths: Vec<String> = fake.seen().into_iter().map(|seen| seen.path).collect();
    assert_eq!(paths, ["/", "/collections"]);

    let closed = "qdrant://127.0.0.1:1";
    let ran = run(&mut qd(&dir.0, &["conn", "add", "gone", "--url", closed]));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    let ran = run(&mut qd(
        &dir.0,
        &["conn", "edit", "vectors", "--url", closed],
    ));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    let refused = "error: qd only reads Qdrant, so --no-read-only does not apply\n";
    for args in [
        &["conn", "add", "more", "--url", &url, "--no-read-only"][..],
        &["conn", "edit", "vectors", "--no-read-only"],
    ] {
        let ran = run(&mut qd(&dir.0, args));
        assert_eq!(ran.code, Some(2), "{args:?}");
        assert_eq!(ran.stderr, refused, "{args:?}");
    }
    let lite = ["conn", "add", "lite", "--url", "sqlite::memory:"];
    assert_eq!(run(&mut qd(&dir.0, &lite)).code, Some(0));

    let list = run(&mut qd(&dir.0, &["conn", "list", "--format", "json"]));
    let list: Json = serde_json::from_str(&list.stdout).unwrap();
    let shown: Vec<(&str, &str, &str)> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let text = |key: &str| row[key].as_str().unwrap();
            (text("name"), text("url"), text("read_only"))
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("vectors", url.as_str(), "yes"),
            ("lite", "sqlite::memory:", "")
        ]
    );

    let ran = run(&mut qd(&dir.0, &["conn", "rename", "vectors", "points"]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let ran = run(&mut qd(&dir.0, &["conn", "remove", "points"]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let file = fs::read_to_string(dir.path("connections.toml")).unwrap();
    assert!(!file.contains("qdrant"), "{file}");
    assert!(file.contains("name = \"lite\""), "{file}");
}

#[test]
fn points_are_not_read_from_tables() {
    let dir = Dir::new("tables");
    let url = "postgres://qd@127.0.0.1:1/shop";
    let ran = run(&mut qd(&dir.0, &["points", "orders", "--url", url]));
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        "error: PostgreSQL has tables, not collections of points; read one with `qd -e SQL`\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn schema_lists_collections_and_describes_one() {
    let dir = Dir::new("schema");
    let mut data = Data::new(5);
    data.vectors = json!({
        "image": { "size": 3, "distance": "Dot" },
        "words": { "size": 2, "distance": "Cosine", "multivector_config": { "comparator": "max_sim" } }
    });
    data.max_limit = Some(50);
    let fake = fake(data).await;
    let ran = at(&fake, &dir, &["schema"]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "name\na b#\nproducts\nz\n");
    let ran = at(&fake, &dir, &["schema", "a b#"]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(
        ran.stdout,
        "name\tsize\tdistance\tkind\n\
         image\t3\tDot\tdense\n\
         words\t2\tCosine\tmulti\n\
         key\ttype\n\
         rank\tinteger\n\
         name\tvalue\n\
         Estimated points\t5\n\
         Most points per request\t50\n"
    );
    assert!(
        fake.seen()
            .iter()
            .any(|seen| seen.path == "/collections/a%20b%23")
    );

    let unnamed = with_vectors(json!({ "size": 4, "distance": "Cosine" })).await;
    let ran = at(&unnamed, &dir, &["schema", "products", "--format", "json"]);
    assert!(ran.stdout.contains("null"), "{}", ran.stdout);

    let sent = fake.seen().len();
    for (flag, why) in [
        ("--ddl", "a collection has no DDL"),
        ("--sizes", "a collection does not tell its size on disk"),
    ] {
        let ran = at(&fake, &dir, &["schema", "products", flag]);
        assert_eq!(ran.code, Some(2));
        assert_eq!(ran.stderr, format!("error: {flag} is for tables: {why}\n"));
    }
    assert_eq!(fake.seen().len(), sent);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_collection_that_is_not_there() {
    let dir = Dir::new("missing");
    let data = Data::new(5);
    let fake = Fake::start(move |seen| {
        if seen.path == "/collections/nope.x" {
            refused(404, "Not found: Collection `nope.x` doesn't exist!")
        } else {
            data.answer(seen)
        }
    })
    .await;
    for args in [["points", "nope.x"], ["schema", "nope.x"]] {
        let ran = at(&fake, &dir, &args);
        assert_eq!(ran.code, Some(1), "{args:?}: {}", ran.stderr);
        assert!(
            ran.stderr
                .contains("Not found: Collection `nope.x` doesn't exist!"),
            "{args:?}: {}",
            ran.stderr
        );
        assert_eq!(ran.stdout, "");
    }
}
