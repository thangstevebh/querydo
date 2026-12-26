//! `qd` on MongoDB, against the fake server of the driver's tests, which records every command:
//! `qd` sends nothing but the reads the driver allows, whatever the command. `mongodb_db.rs` runs
//! on the real one.

#[allow(dead_code)]
mod common;
#[allow(dead_code)]
#[path = "../../../crates/qd-driver-mongodb/tests/common/fake.rs"]
mod fake;

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bson::oid::ObjectId;
use bson::{Bson, Document, doc};
use common::{Ran, answer, run};
use fake::{Fake, Login, Reply, Shop, fake, list, only_reads, refused, shop};
use qd_core::Database;
use qd_store::{ConnectionStore, LinkedKey, MemorySecrets, Prompt};
use serde_json::Value as Json;

const NO_SQL: &str = "error: MongoDB takes no SQL; `qd documents DATABASE.COLLECTION` reads a \
                      collection, and -o writes it to a file\n";
/// Nothing listens there, so an answer that names the port would mean `qd` tried.
const CLOSED: &str = "mongodb://127.0.0.1:1/shop";

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("qd-mongodb-test-{}-{name}", std::process::id()));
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
    let url = fake.url();
    let mut all = args.to_vec();
    all.extend(["--url", &url]);
    run(&mut qd(&dir.0, &all))
}

/// Without the time of the status line.
fn said(ran: &Ran) -> String {
    ran.stderr
        .lines()
        .map(|line| match line.split_once(", ") {
            Some((documents, _)) if line.starts_with('(') => format!("{documents})\n"),
            _ => format!("{line}\n"),
        })
        .collect()
}

fn sent(fake: &Fake, name: &str) -> Vec<Document> {
    let seen = fake.seen().into_iter();
    seen.filter(|seen| seen.name() == name)
        .map(|seen| seen.command)
        .collect()
}

/// Answers every `find` and `aggregate` with these documents.
async fn holding(documents: Vec<Document>) -> Fake {
    let mut shop = Shop::new(1);
    fake(move |seen| match seen.name() {
        "find" => list("shop.orders", documents.clone()),
        "aggregate" => list("shop.orders", documents.clone()),
        _ => shop.answer(seen),
    })
    .await
}

fn orders() -> Vec<Document> {
    let id = |n: u8| ObjectId::from_bytes([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, n]);
    vec![
        doc! { "_id": id(1), "n": 1, "address": { "city": "Hue" }, "coupon": Bson::Null },
        doc! { "_id": id(2), "n": 2_i64, "address": { "city": "Turin" }, "coupon": "WELCOME" },
        doc! { "_id": id(3), "n": 3, "note": "a\tb" },
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn every_command_sends_only_reads() {
    let dir = Dir::new("reads");
    let (fake, open) = shop(Shop::new(2_500)).await;
    let url = format!("{}/shop", fake.url());
    let (out, file) = (dir.path("out.jsonl"), dir.path("stages.js"));
    fs::write(&file, "[{$match: {n: 1}}, {$sort: {n: 1}}]").unwrap();
    let reads: &[&[&str]] = &[
        &["conn", "add", "shop", "--url", &url],
        &["conn", "edit", "shop", "--url", &url],
        &["conn", "duplicate", "shop", "copy"],
        &["conn", "list"],
        &["schema", "--conn", "shop"],
        &["schema", "--conn", "shop", "shop"],
        &["schema", "--conn", "shop", "shop.orders"],
        &["documents", "orders", "--conn", "shop"],
        &["documents", "orders", "--conn", "shop", "--format", "table"],
        &["documents", "orders", "--conn", "shop", "-o", &out],
        &["documents", "orders", "--conn", "shop", "--limit", "3"],
        &[
            "documents",
            "shop.orders",
            "--conn",
            "shop",
            "--filter",
            "{n: {$gt: 5}, 'at.city': /^H/i}",
            "--sort",
            "at.city",
            "--desc",
        ],
        &[
            "documents",
            "orders",
            "--conn",
            "shop",
            "--pipeline",
            "[{$group: {_id: '$n'}}]",
            "--limit",
            "7",
        ],
        &["documents", "orders", "--conn", "shop", "-f", &file],
    ];
    for args in reads {
        let ran = run(&mut qd(&dir.0, args));
        assert_eq!(ran.code, Some(0), "{args:?}: {}", ran.stderr);
    }
    let names = only_reads(&fake.seen());
    for name in [
        "hello",
        "listDatabases",
        "listCollections",
        "listIndexes",
        "find",
        "aggregate",
        "getMore",
        "count",
    ] {
        assert!(names.contains(name), "{name} in {names:?}");
    }
    assert_eq!(open.lock().unwrap().open_cursors(), 0);
    let filtered = &sent(&fake, "find")[4];
    assert_eq!(
        filtered.get_document("sort").unwrap(),
        &doc! { "at.city": -1 }
    );
    assert_eq!(
        filtered
            .get_document("filter")
            .unwrap()
            .get_document("n")
            .unwrap(),
        &doc! { "$gt": 5 }
    );
    let piped = &sent(&fake, "aggregate");
    let stages = piped.last().unwrap().get_array("pipeline").unwrap();
    assert_eq!(stages[0], doc! { "$match": { "n": 1 } }.into());

    let before = fake.seen().len();
    let (folder, csv) = (dir.path("out"), dir.path("rows.csv"));
    fs::write(&csv, "id\n1\n").unwrap();
    let no_sql: &[&[&str]] = &[
        &["--conn", "shop", "-e", "select 1"],
        &["--url", &url, "-e", "select 1"],
        &["--conn", "shop", "--single-transaction", "-e", "select 1"],
        &["check", "--conn", "shop", "-e", "select 1"],
        &["export", "--conn", "shop", "--table", "t", "--dir", &folder],
        &["import", "--conn", "shop", "--table", "t", &csv],
        &["copy", "--from", "shop", "--to", "copy", "--tables", "t"],
        &["format", "--conn", "shop", "-f", &csv],
    ];
    for args in no_sql {
        let ran = run(&mut qd(&dir.0, args));
        assert_eq!(ran.code, Some(2), "{args:?}: {}", ran.stderr);
        assert_eq!(ran.stderr, NO_SQL, "{args:?}");
        assert_eq!(ran.stdout, "", "{args:?}");
    }
    assert_eq!(fake.seen().len(), before, "SQL commands send nothing");
}

#[tokio::test(flavor = "multi_thread")]
async fn documents_in_every_format() {
    let dir = Dir::new("formats");
    let fake = holding(orders()).await;
    let read = |more: &[&str]| {
        let mut args = vec!["documents", "shop.orders"];
        args.extend(more);
        let ran = at(&fake, &dir, &args);
        assert_eq!(ran.code, Some(0), "{args:?}: {}", ran.stderr);
        ran
    };
    let tsv = read(&[]);
    assert_eq!(
        tsv.stdout,
        "_id\tn\taddress\tcoupon\tnote\tother keys\n\
         000000000000000000000001\t1\t{\"city\":\"Hue\"}\t\\N\t\t\n\
         000000000000000000000002\t2\t{\"city\":\"Turin\"}\tWELCOME\t\t\n\
         000000000000000000000003\t3\t\t\ta\\tb\t\n"
    );
    assert_eq!(said(&tsv), "(3 documents)\n");

    let chosen = ["--columns", "n, address.city,coupon,nowhere", "-q"];
    let csv = read(&[&chosen[..], &["--format", "csv", "--null", "NULL"]].concat());
    assert_eq!(
        csv.stdout,
        "n,address.city,coupon,nowhere\n1,Hue,NULL,\n2,Turin,WELCOME,\n3,,,\n"
    );
    assert_eq!(csv.stderr, "");
    let table = read(&[&chosen[..], &["--format", "table"]].concat());
    assert_eq!(
        table.stdout,
        " n | address.city | coupon  | nowhere \n\
         ---+--------------+---------+---------\n \
         1 | Hue          | NULL    | \n \
         2 | Turin        | WELCOME | \n \
         3 |              |         | \n"
    );

    let lines = read(&["--format", "jsonl"]);
    assert_eq!(
        lines.stdout.lines().next().unwrap(),
        r#"{"_id":{"$oid":"000000000000000000000001"},"n":1,"address":{"city":"Hue"},"coupon":null}"#
    );
    let json = read(&["--format", "json"]);
    let json: Json = serde_json::from_str(&json.stdout).unwrap();
    assert_eq!(json.as_array().unwrap().len(), 3);
    assert_eq!(json[2]["note"], "a\tb");
    assert!(json[2].get("coupon").is_none(), "a missing key stays out");

    let grouped = read(&["--pipeline", "[{$match: {}}]"]);
    assert_eq!(grouped.stdout, tsv.stdout);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_stages_make_has_no_column_for_the_indexes_of_the_collection() {
    let dir = Dir::new("stages");
    let fake = holding(vec![doc! { "_id": "paid", "orders": 3 }]).await;
    let group = "[{$group: {_id: '$status', orders: {$sum: 1}}}]";
    let ran = at(
        &fake,
        &dir,
        &["documents", "shop.orders", "--pipeline", group],
    );
    assert_eq!(ran.stdout, "_id\torders\tother keys\npaid\t3\t\n");
    let ran = at(&fake, &dir, &["documents", "shop.orders"]);
    assert_eq!(ran.stdout, "_id\torders\tn\tother keys\npaid\t3\t\t\n");
    assert_eq!(said(&ran), "(1 document)\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn files_hold_every_document() {
    let dir = Dir::new("files");
    let (fake, _) = shop(Shop::new(2_500)).await;
    let read = |more: &[&str]| {
        let mut args = vec!["documents", "shop.orders"];
        args.extend(more);
        at(&fake, &dir, &args)
    };
    let out = dir.path("all.csv");
    let ran = read(&["-o", &out]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(said(&ran), "(2500 documents)\n");
    let text = fs::read_to_string(&out).unwrap();
    let ids: Vec<u64> = text
        .lines()
        .skip(1)
        .map(|line| line.split(',').next().unwrap().parse().unwrap())
        .collect();
    assert_eq!(ids, (1..=2_500).collect::<Vec<u64>>());

    let zipped = dir.path("all.jsonl.gz");
    assert_eq!(read(&["-o", &zipped]).code, Some(0));
    assert_eq!(fs::read(&zipped).unwrap()[..2], [0x1f, 0x8b]);

    let parts = dir.path("part.jsonl");
    let split = ["-o", &parts, "--split-rows", "1000"];
    let ran = read(&split);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(ran.stderr.contains("3 files"), "{}", ran.stderr);
    let lines: Vec<usize> = ["part-001.jsonl", "part-002.jsonl", "part-003.jsonl"]
        .iter()
        .map(|name| fs::read_to_string(dir.path(name)).unwrap().lines().count())
        .collect();
    assert_eq!(lines, [1_000, 1_000, 500]);
    let before = fake.seen().len();
    let ran = read(&split);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(
        ran.stderr
            .contains("3 files are there already; nothing was read"),
        "{}",
        ran.stderr
    );
    assert_eq!(fake.seen().len(), before);
    assert_eq!(read(&[&split[..], &["--yes"]].concat()).code, Some(0));
}

/// A table goes through the documents some at a time, and none may be lost between two parts.
#[tokio::test(flavor = "multi_thread")]
async fn a_table_has_a_line_for_every_document() {
    let dir = Dir::new("table");
    let (fake, _) = shop(Shop::new(4_321)).await;
    let ran = at(
        &fake,
        &dir,
        &["documents", "shop.orders", "--format", "table"],
    );
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let ids: Vec<u64> = ran
        .stdout
        .lines()
        .skip(2)
        .map(|line| line.split('|').next().unwrap().trim().parse().unwrap())
        .collect();
    assert_eq!(ids, (1..=4_321).collect::<Vec<u64>>());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_that_fails_half_way_leaves_no_file() {
    let dir = Dir::new("half");
    let mut shop = Shop::new(2_500);
    let fake = fake(move |seen| match seen.name() {
        "getMore" => refused(8, "UnknownError", "disk on fire"),
        _ => shop.answer(seen),
    })
    .await;
    let out = dir.path("all.csv");
    fs::write(&out, "before\n").unwrap();
    let ran = at(&fake, &dir, &["documents", "shop.orders", "-o", &out]);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert_eq!(ran.stderr, "error: disk on fire (UnknownError)\n");
    assert_eq!(fs::read_to_string(&out).unwrap(), "before\n");
    assert_eq!(dir.names(), ["all.csv"]);
    let table = ["documents", "shop.orders", "--format", "table"];
    let ran = at(&fake, &dir, &table);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert_eq!(ran.stdout, "");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_text_that_cannot_be_read_is_shown_and_not_sent() {
    let dir = Dir::new("texts");
    let (fake, _) = shop(Shop::new(3)).await;
    const SHELL: &str = "hint: between double quotes the shell takes $gt and $match for variables \
                         of its own; put the text between single quotes: ";
    for (flag, text, said) in [
        (
            "--filter",
            "{status: 'paid'",
            "the `{` on line 1 is not closed; nothing was sent to the server\n\
             LINE 1: {status: 'paid'\n\
             \x20       ^\n"
                .to_owned(),
        ),
        (
            "--filter",
            "{total: {: 100}}",
            format!(
                "a key is missing here; nothing was sent to the server\n\
                 LINE 1: {{total: {{: 100}}}}\n\
                 \x20                ^\n\
                 {SHELL}--filter '…'\n"
            ),
        ),
        (
            "--pipeline",
            "[{: {total: 5}}]",
            format!(
                "a key is missing here; nothing was sent to the server\n\
                 LINE 1: [{{: {{total: 5}}}}]\n\
                 \x20         ^\n\
                 {SHELL}--pipeline '…'\n"
            ),
        ),
        (
            "--pipeline",
            "[\n  {$match: {n: 1}},\n\t{$out: 'x'},\n]",
            "$out writes to a collection, and querydo only reads from MongoDB; nothing was sent \
             to the server\n\
             LINE 3: \t{$out: 'x'},\n\
             \x20       \t ^\n"
                .to_owned(),
        ),
    ] {
        let ran = at(&fake, &dir, &["documents", "shop.orders", flag, text]);
        assert_eq!(ran.code, Some(2), "{text}: {}", ran.stderr);
        assert_eq!(ran.stderr, format!("error: {flag}: {said}"), "{text}");
        assert_eq!(ran.stdout, "");
    }
    assert!(fake.seen().is_empty(), "it did not even connect");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pipeline_comes_from_a_file_and_runs_to_a_stage() {
    let dir = Dir::new("file");
    let (fake, _) = shop(Shop::new(3)).await;
    let file = dir.path("stages.js");
    let text =
        "\u{feff}[\n  // paid ones\n  {$match: {n: 1}},\n  {$sort: {n: -1}},\n  {$grop: {}},\n]\n";
    fs::write(&file, text).unwrap();
    let read = |more: &[&str]| {
        let mut args = vec!["documents", "shop.orders"];
        args.extend(more);
        at(&fake, &dir, &args)
    };
    let ran = read(&["-f", &file]);
    assert_eq!(ran.code, Some(2));
    assert_eq!(
        ran.stderr,
        format!(
            "{file}:5: error: querydo does not know $grop (did you mean $group?); nothing was \
             sent to the server\nLINE 5:   {{$grop: {{}}}},\n           ^\n"
        )
    );
    let ran = read(&["-f", &file, "--to-stage", "2"]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let last = sent(&fake, "aggregate").pop().unwrap();
    assert_eq!(
        last.get_array("pipeline").unwrap()[..2],
        [
            doc! { "$match": { "n": 1 } }.into(),
            doc! { "$sort": { "n": -1 } }.into()
        ]
    );
    let ran = read(&["-f", &file, "--to-stage", "3"]);
    assert_eq!(ran.code, Some(2), "the third is the wrong one");
    let ran = read(&["--pipeline", "[{$match: {n: 1}}]", "--to-stage", "2"]);
    assert_eq!(ran.code, Some(2));
    assert_eq!(
        ran.stderr,
        "error: --to-stage asks for stage 2, and the pipeline has 1 stage\n"
    );

    let url = fake.url();
    let args = ["documents", "shop.orders", "--url", &url, "-f", "-"];
    let mut child = qd(&dir.0, &args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"[{$match: {n: 7}}").unwrap();
    drop(stdin);
    let ran = common::finish(child);
    assert_eq!(ran.code, Some(2));
    assert!(
        ran.stderr
            .starts_with("<stdin>:1: error: the `[` on line 1 is not closed"),
        "{}",
        ran.stderr
    );
    let ran = read(&["-f", &dir.path("nope.js")]);
    assert_eq!(ran.code, Some(2));
    assert!(ran.stderr.starts_with("error: cannot read "));
}

#[test]
fn flags_that_do_not_go_together() {
    let dir = Dir::new("flags");
    for (more, words) in [
        (
            &["--pipeline", "[]", "--filter", "{}"][..],
            "cannot be used with",
        ),
        (&["-f", "x.js", "--sort", "n"], "cannot be used with"),
        (&["-f", "x.js", "--pipeline", "[]"], "cannot be used with"),
        (&["--desc"], "--sort"),
        (&["--to-stage", "1"], "--to-stage needs --pipeline or -f"),
        (
            &["--to-stage", "0", "--pipeline", "[]"],
            "invalid value '0'",
        ),
        (&["--limit", "0"], "invalid value '0'"),
        (
            &["--columns", "n", "--format", "jsonl"],
            "--columns applies to --format table, tsv and csv only, not to --format jsonl",
        ),
        (&["--format", "insert"], "invalid value 'insert'"),
        (&["--gzip"], "--gzip needs -o FILE"),
        (
            &["--sort", "a..b"],
            "error: --sort has a key without a name: `a..b`\n",
        ),
        (
            &["--columns", "a,,b"],
            "error: --columns has a key without a name: ``\n",
        ),
    ] {
        let mut args = vec!["documents", "orders", "--url", CLOSED];
        args.extend(more);
        let ran = run(&mut qd(&dir.0, &args));
        assert_eq!(ran.code, Some(2), "{more:?}: {}", ran.stderr);
        assert!(ran.stderr.contains(words), "{more:?}: {}", ran.stderr);
        assert_eq!(ran.stdout, "");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_is_split_at_its_first_dot() {
    let dir = Dir::new("names");
    let (fake, _) = shop(Shop::new(1)).await;
    let with_database = format!("{}/shop", fake.url());
    let ran = run(&mut qd(
        &dir.0,
        &["documents", "orders", "--url", &with_database],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let find = sent(&fake, "find").pop().unwrap();
    assert_eq!(find.get_str("find").unwrap(), "orders");
    assert_eq!(find.get_str("$db").unwrap(), "shop");

    let ran = at(&fake, &dir, &["documents", "Zoo.a.b c"]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let find = sent(&fake, "find").pop().unwrap();
    assert_eq!(find.get_str("find").unwrap(), "a.b c");
    assert_eq!(find.get_str("$db").unwrap(), "Zoo");

    let before = fake.seen().len();
    for (name, said) in [
        (
            "orders",
            "`orders` is in which database? Write DATABASE.orders; the connection names none",
        ),
        (".orders", "`.orders` is not DATABASE.COLLECTION"),
        ("shop.", "`shop.` is not DATABASE.COLLECTION"),
        ("", "the collection has no name"),
    ] {
        let ran = at(&fake, &dir, &["documents", name]);
        assert_eq!(ran.code, Some(2), "{name}");
        assert_eq!(ran.stderr, format!("error: {said}\n"));
    }
    assert_eq!(fake.seen().len(), before);
}

/// The server answers a name it does not know as it answers an empty collection.
#[tokio::test(flavor = "multi_thread")]
async fn a_collection_that_is_not_there_is_no_empty_one() {
    let dir = Dir::new("missing");
    let mut shop = Shop::new(0);
    let fake = fake(move |seen| match (seen.name(), &seen.command) {
        ("listIndexes", command) if command.get_str("listIndexes").ok() == Some("ordres") => {
            refused(26, "NamespaceNotFound", "ns does not exist: shop.ordres")
        }
        ("listIndexes", command) if command.get_str("listIndexes").ok() == Some("paid") => {
            refused(166, "CommandNotSupportedOnView", "paid is a view")
        }
        ("listCollections", command) if command.get_str("$db").ok() == Some("nope") => {
            list("nope.$cmd.listCollections", Vec::new())
        }
        ("listCollections", _) => list(
            "shop.$cmd.listCollections",
            vec![
                doc! { "name": "orders", "type": "collection", "options": {} },
                doc! { "name": "paid", "type": "view", "options": { "viewOn": "orders" } },
            ],
        ),
        _ => shop.answer(seen),
    })
    .await;
    for args in [
        &["documents", "shop.ordres"][..],
        &["documents", "shop.ordres", "--pipeline", "[{$count: 'n'}]"],
        &["schema", "shop.ordres"],
    ] {
        let ran = at(&fake, &dir, args);
        assert_eq!(ran.code, Some(1), "{args:?}: {}", ran.stderr);
        assert_eq!(
            ran.stderr, "error: no collection shop.ordres; `qd schema shop` lists them\n",
            "{args:?}"
        );
        assert_eq!(ran.stdout, "");
    }
    for name in ["shop.orders", "shop.paid"] {
        let ran = at(&fake, &dir, &["documents", name]);
        assert_eq!(ran.code, Some(0), "{name}: {}", ran.stderr);
        assert_eq!(said(&ran), "(0 documents)\n", "{name}");
    }
    let ran = at(&fake, &dir, &["schema", "nope"]);
    assert_eq!(ran.code, Some(1));
    assert_eq!(ran.stderr, "error: no database nope\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_user_who_may_only_read_the_documents_does() {
    let dir = Dir::new("rights");
    let mut shop = Shop::new(2);
    let fake = fake(move |seen| match seen.name() {
        "listIndexes" | "listCollections" | "count" => {
            refused(13, "Unauthorized", "not authorized on shop")
        }
        _ => shop.answer(seen),
    })
    .await;
    let ran = at(&fake, &dir, &["documents", "shop.orders"]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "_id\tn\tother keys\n1\t1\t\n2\t2\t\n");
    let ran = at(&fake, &dir, &["schema", "shop.orders"]);
    assert_eq!(ran.code, Some(1));
    assert!(
        ran.stderr.contains("not authorized on shop"),
        "{}",
        ran.stderr
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_stops_a_read_and_leaves_no_file() {
    let dir = Dir::new("cancel");
    let mut shop = Shop::new(2_500);
    let fake = fake(move |seen| match seen.name() {
        "getMore" => Reply::Hang,
        _ => shop.answer(seen),
    })
    .await;
    let url = fake.url();
    let out = dir.path("all.csv");
    for args in [
        &["documents", "shop.orders", "--url", &url, "-o", &out][..],
        &[
            "documents",
            "shop.orders",
            "--url",
            &url,
            "--format",
            "table",
        ],
    ] {
        let before = sent(&fake, "getMore").len();
        let child = qd(&dir.0, args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while sent(&fake, "getMore").len() == before {
            assert!(Instant::now() < deadline, "the second batch is never asked");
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
    only_reads(&fake.seen());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_closed_pipe_ends_quietly() {
    let dir = Dir::new("pipe");
    let (fake, _) = shop(Shop::new(200_000)).await;
    let url = fake.url();
    let args = [
        "documents",
        "shop.orders",
        "--url",
        &url,
        "--format",
        "jsonl",
    ];
    let mut child = qd(&dir.0, &args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    assert_eq!(first, "{\"_id\":1,\"n\":1}\n");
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

/// Takes `ann` with `never-shown` only.
async fn locked() -> Fake {
    let mut data = Shop::new(3);
    data.login = Some(Login::new("ann", "never-shown"));
    shop(data).await.0
}

#[tokio::test(flavor = "multi_thread")]
async fn the_password_is_asked_for_and_never_shown() {
    let dir = Dir::new("password");
    let fake = locked().await;
    let place = format!("127.0.0.1:{}", fake.port);
    let url = format!("mongodb://ann@{place}");
    let read = ["documents", "shop.orders", "--url", &url];

    let ran = run(&mut qd(&dir.0, &read));
    assert_eq!(ran.code, Some(3));
    assert!(
        ran.stderr.ends_with(
            "hint: the server asks for a password: set QD_PASSWORD, or run qd from a terminal to \
             type it\n"
        ),
        "{}",
        ran.stderr
    );
    let ran = run(qd(&dir.0, &read).env("QD_PASSWORD", "never-shown"));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let ran = run(qd(&dir.0, &read).env("QD_PASSWORD", "wr0ng"));
    assert_eq!(ran.code, Some(3));
    assert!(
        ran.stderr.contains("did not accept this user and password"),
        "{}",
        ran.stderr
    );
    assert!(!ran.stderr.contains("wr0ng"), "{}", ran.stderr);

    let in_url = format!("mongodb://ann:never-shown@{place}");
    let ran = run(&mut qd(
        &dir.0,
        &["documents", "shop.orders", "--url", &in_url, "-q"],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        "warning: the password in --url ends up in shell history and in `ps`; set QD_PASSWORD \
         instead, or leave it out and type it when asked\n"
    );

    let asked = answer(
        on_a_terminal(&dir.0, &read),
        &format!("Password for ann@{place}: "),
        b"never-shown\n",
    );
    assert_eq!(asked.ran.code, Some(0), "{}", asked.ran.stderr);
    assert!(
        !asked.terminal.contains("never-shown"),
        "{}",
        asked.terminal
    );

    let ran = at(&fake, &dir, &["documents", "shop.orders"]);
    assert_eq!(ran.code, Some(3));
    assert_eq!(
        ran.stderr,
        format!(
            "error: authentication failed: this server needs a user and password\n\
             hint: the address names no user; write it as mongodb://USER@{place}\n"
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_older_than_the_tested_ones_is_read_with_a_warning() {
    let dir = Dir::new("old");
    let mut old = Shop::new(1);
    old.wire = 13;
    let (fake, _) = shop(old).await;
    const OLD: &str =
        "warning: querydo is tested with MongoDB 7.0 and newer, and this server is 5.0\n";
    let ran = at(&fake, &dir, &["documents", "shop.orders", "-q"]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stderr, OLD, "-q keeps warnings");
    let ran = at(&fake, &dir, &["conn", "add", "old"]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(ran.stderr.starts_with(OLD), "{}", ran.stderr);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_is_tried_saved_and_may_write_unless_told_otherwise() {
    let dir = Dir::new("conn");
    let (fake, _) = shop(Shop::new(3)).await;
    let url = format!("{}/shop", fake.url());
    let pasted = format!("{url}?retryWrites=true&w=majority");
    let ran = run(&mut qd(&dir.0, &["conn", "add", "shop", "--url", &pasted]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        format!(
            "warning: left out of --url, as qd only reads: retryWrites, w\n\
             Saved shop ({url}); no password saved.\n"
        )
    );
    assert!(only_reads(&fake.seen()).iter().all(|name| {
        // A command that needs a login, and the question about the version.
        ["hello", "listDatabases", "explain"].contains(&name.as_str())
    }));

    let ran = run(&mut qd(&dir.0, &["conn", "add", "gone", "--url", CLOSED]));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    let read_only = |change: &[&str]| {
        let ran = run(&mut qd(&dir.0, change));
        assert_eq!(ran.code, Some(0), "{change:?}: {}", ran.stderr);
        let list = run(&mut qd(&dir.0, &["conn", "list", "--format", "json"]));
        assert_eq!(list.stderr, "");
        let list: Json = serde_json::from_str(&list.stdout).unwrap();
        assert_eq!(list.as_array().unwrap().len(), 1);
        assert_eq!(list[0]["url"], url.as_str());
        let flag = list[0]["read_only"].as_str().unwrap() == "yes";
        assert_eq!(ran.stderr.contains("; read-only"), flag, "{}", ran.stderr);
        flag
    };
    let edit = ["conn", "edit", "shop"];
    assert!(!read_only(&[&edit[..], &["--env", "Production"]].concat()));
    assert!(read_only(&[&edit[..], &["--read-only"]].concat()));
    assert!(!read_only(&[&edit[..], &["--no-read-only"]].concat()));

    let production = |name: &str, flags: &[&str]| {
        let add = ["conn", "add", name, "--url", &url, "--env", "Production"];
        let ran = run(&mut qd(&dir.0, &[&add[..], flags].concat()));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        ran.stderr.contains("; environment Production; read-only.")
    };
    assert!(production("prod", &[]));
    assert!(!production("prod-writes", &["--no-read-only"]));
    only_reads(&fake.seen());
}

fn add_and_change(dir: &Dir, add: &[&str], url: &str) {
    let change = ["conn", "edit", "other", "--no-test", "--url", url];
    for args in [add, &change] {
        let ran = run(&mut qd(&dir.0, args));
        assert_eq!(ran.code, Some(0), "{args:?}: {}", ran.stderr);
    }
}

/// What a set of servers needs is kept as the address said it, and the questions name every one.
#[test]
fn connections_to_several_servers() {
    let dir = Dir::new("several");
    let add = |name: &str, url: &str| {
        let args = ["conn", "add", name, "--no-test", "--url", url];
        let ran = run(&mut qd(&dir.0, &args));
        assert_eq!(ran.code, Some(0), "{url}: {}", ran.stderr);
        ran.stderr
    };
    let set = "mongodb://app@db1.internal,db2.internal:27018/shop?replicaSet=rs0&tls=false";
    add("set", set);
    add("atlas", "mongodb+srv://app@cluster0.ab1cd.example.com/shop");
    add(
        "one",
        "mongodb://localhost:27020/?directConnection=true&tls=false",
    );
    // One server that is not this machine is enough to check certificates.
    let mixed = add("mixed", "mongodb://localhost,db2.internal");
    assert!(
        mixed.contains("mongodb://localhost,db2.internal?tls=true"),
        "{mixed}"
    );
    let local = add("local", "mongodb://localhost,127.0.0.1:27018");
    assert!(!local.contains("tls="), "{local}");

    // One that had no use for the read-only flag starts with that of its environment, and another
    // keeps its own.
    let store = ConnectionStore::new(&dir.0, Arc::new(MemorySecrets::default()));
    let saved = store.list().unwrap().connections;
    assert!(saved.iter().all(|saved| !saved.read_only), "{saved:?}");
    let points = "qdrant://localhost:6333";
    for (url, environment, read_only) in [
        (points, "Production", true),
        (points, "Staging", false),
        ("postgres://app@localhost/shop", "Staging", false),
    ] {
        let add = ["conn", "add", "other", "--no-test", "--url", url];
        add_and_change(&dir, &[&add[..], &["--env", environment]].concat(), set);
        let other = store.find("other").unwrap();
        assert_eq!(other.config.kind, Database::MongoDb, "{url}");
        assert_eq!(other.read_only, read_only, "{url} in {environment}");
        store.remove("other", Prompt::Never).unwrap();
    }

    let list = run(&mut qd(&dir.0, &["conn", "list", "--format", "csv"]));
    for part in [
        "\"mongodb://app@db1.internal,db2.internal:27018/shop?authSource=shop&replicaSet=rs0&tls=false\"",
        "mongodb+srv://app@cluster0.ab1cd.example.com/shop?tls=true",
        "mongodb://localhost:27020?directConnection=true&tls=false",
    ] {
        assert!(list.stdout.contains(part), "{part} in {}", list.stdout);
    }
    for (url, place) in [
        (set, "app@db1.internal:27017,db2.internal:27018"),
        (
            "mongodb+srv://app@cluster0.ab1cd.example.com/shop",
            "app@cluster0.ab1cd.example.com",
        ),
    ] {
        let args = ["conn", "add", "asked", "--no-test", "--url", url];
        let asked = answer(
            on_a_terminal(&dir.0, &args),
            &format!("Password for {place} (leave empty for none): "),
            b"\n",
        );
        assert_eq!(asked.ran.code, Some(0), "{}", asked.ran.stderr);
        let removed = run(&mut qd(&dir.0, &["conn", "remove", "asked"]));
        assert_eq!(removed.code, Some(0), "{}", removed.stderr);
    }
}

/// The app writes which key names a document of which collection; `qd` has no flag for it.
#[test]
fn links_stay_when_qd_changes_the_connection() {
    let dir = Dir::new("links");
    let add = ["conn", "add", "shop", "--no-test", "--url", CLOSED];
    assert_eq!(run(&mut qd(&dir.0, &add)).code, Some(0));
    let store = ConnectionStore::new(&dir.0, Arc::new(MemorySecrets::default()));
    let id = store.find("shop").unwrap().id;
    let key: LinkedKey = "shop.orders.customer_id".parse().unwrap();
    let customers = qd_core::CollectionName::new("shop", "customers");
    store.set_link(id, &key, Some(&customers)).unwrap();

    let moved = "mongodb://127.0.0.1:2/shop";
    for args in [
        &["conn", "edit", "shop", "--no-test", "--url", moved][..],
        &["conn", "rename", "shop", "orders"],
        &["conn", "duplicate", "orders", "copy"],
    ] {
        let ran = run(&mut qd(&dir.0, args));
        assert_eq!(ran.code, Some(0), "{args:?}: {}", ran.stderr);
    }
    for name in ["orders", "copy"] {
        let saved = store.find(name).unwrap();
        assert_eq!(saved.config.port, Some(2), "{name}");
        assert_eq!(saved.links.len(), 1, "{name}");
        assert_eq!(saved.links[0].to, customers, "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn schema_lists_databases_collections_and_indexes() {
    let dir = Dir::new("schema");
    let mut shop = Shop::new(5);
    let fake = fake(move |seen| match seen.name() {
        "listCollections" => list(
            "shop.$cmd.listCollections",
            vec![
                doc! { "name": "orders", "type": "collection", "options": { "capped": true } },
                doc! { "name": "paid", "type": "view", "options": { "viewOn": "orders" } },
                doc! { "name": "visits", "type": "timeseries", "options": {} },
                doc! { "name": "system.views", "type": "collection", "options": {} },
            ],
        ),
        "listIndexes" if seen.command.get_str("listIndexes").ok() == Some("paid") => {
            refused(166, "CommandNotSupportedOnView", "paid is a view")
        }
        "listIndexes" => list(
            "shop.orders",
            vec![
                doc! { "v": 2, "key": { "_id": 1 }, "name": "_id_" },
                doc! {
                    "v": 2, "key": { "address.city": 1, "at": -1 }, "name": "city", "unique": true,
                    "sparse": true, "hidden": true, "partialFilterExpression": { "n": 1 },
                },
                doc! { "v": 2, "key": { "at": 1 }, "name": "ttl", "expireAfterSeconds": 3600 },
                doc! {
                    "v": 2, "key": { "_fts": "text", "_ftsx": 1 }, "name": "words",
                    "weights": { "note": 1 },
                },
            ],
        ),
        _ => shop.answer(seen),
    })
    .await;
    let with_database = format!("{}/shop", fake.url());
    let ran = run(&mut qd(&dir.0, &["schema", "--url", &with_database]));
    assert_eq!(
        ran.stdout,
        "name\tdefault\nZoo\tfalse\nadmin\tfalse\nshop\ttrue\n"
    );
    let ran = at(&fake, &dir, &["schema", "shop"]);
    assert_eq!(
        ran.stdout,
        "name\tkind\tview_on\n\
         orders\tcollection\t\\N\n\
         paid\tview\torders\n\
         visits\ttime series\t\\N\n"
    );
    let ran = at(&fake, &dir, &["schema", "shop.orders"]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(
        ran.stdout,
        "name\tkeys\tunique\tsparse\tpartial\thidden\texpires_after_seconds\n\
         _id_\t{_id: 1}\ttrue\tfalse\tfalse\tfalse\t\\N\n\
         city\t{\"address.city\": 1, at: -1}\ttrue\ttrue\ttrue\ttrue\t\\N\n\
         ttl\t{at: 1}\tfalse\tfalse\tfalse\tfalse\t3600\n\
         words\t{note: \"text\"}\tfalse\tfalse\tfalse\tfalse\t\\N\n\
         name\tvalue\n\
         Kind\tcollection\n\
         Capped\tyes\n\
         Estimated documents\t5\n"
    );
    let ran = at(&fake, &dir, &["schema", "shop.paid"]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        ran.stdout
            .ends_with("name\tvalue\nKind\tview\nView on\torders\n"),
        "{}",
        ran.stdout
    );
    only_reads(&fake.seen());

    let before = fake.seen().len();
    for (args, said) in [
        (
            &["schema", "shop.orders", "--ddl"][..],
            "--ddl is for tables: a collection has no DDL",
        ),
        (
            &["schema", "shop", "--sizes"],
            "--sizes is for tables: qd does not read the size of a collection",
        ),
        (
            &["schema", "shop."],
            "cannot read the name \"shop.\": give DATABASE or DATABASE.COLLECTION",
        ),
    ] {
        let ran = at(&fake, &dir, args);
        assert_eq!(ran.code, Some(2), "{args:?}");
        assert_eq!(ran.stderr, format!("error: {said}\n"));
    }
    assert_eq!(fake.seen().len(), before);
}

/// A part that cannot be read leaves the others, and the exit code says so.
#[tokio::test(flavor = "multi_thread")]
async fn schema_prints_what_it_could_read() {
    let dir = Dir::new("part");
    let mut shop = Shop::new(5);
    let fake = fake(move |seen| match seen.name() {
        "listIndexes" => refused(13, "Unauthorized", "not authorized to list indexes"),
        _ => shop.answer(seen),
    })
    .await;
    let ran = at(&fake, &dir, &["schema", "shop.orders"]);
    assert_eq!(ran.code, Some(1));
    assert!(
        ran.stderr
            .starts_with("error: cannot read the indexes: not authorized"),
        "{}",
        ran.stderr
    );
    assert!(
        ran.stdout.ends_with("Estimated documents\t5\n"),
        "{}",
        ran.stdout
    );
}

#[test]
fn each_kind_of_database_has_its_command() {
    let dir = Dir::new("commands");
    for (command, url, said) in [
        (
            "points",
            CLOSED,
            "MongoDB has collections of documents, not collections of points; read one with `qd \
             documents DATABASE.COLLECTION`",
        ),
        (
            "documents",
            "qdrant://127.0.0.1:1",
            "Qdrant has collections of points, not collections of documents; read one with `qd \
             points COLLECTION`",
        ),
        (
            "documents",
            "mysql://qd@127.0.0.1:1/shop",
            "MySQL or MariaDB has tables, not collections of documents; read one with `qd -e SQL`",
        ),
    ] {
        let ran = run(&mut qd(&dir.0, &[command, "orders", "--url", url]));
        assert_eq!(ran.code, Some(2), "{command} {url}");
        assert_eq!(ran.stderr, format!("error: {said}\n"));
    }
}
