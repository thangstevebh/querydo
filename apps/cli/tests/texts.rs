//! What `qd` says about each kind of database before it reaches one, word for word: names, flags
//! and what a file does not take. Moving code must not change it. Every server URL has a closed
//! port.

#[allow(dead_code)]
mod common;

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use common::{Ran, run};

const SERVERS: [(&str, &str); 4] = [
    ("pg", "postgres://qd@127.0.0.1:1/shop"),
    ("my", "mysql://qd@127.0.0.1:1/shop"),
    ("ma", "mariadb://qd@127.0.0.1:1/shop"),
    ("ms", "sqlserver://qd@127.0.0.1:1/shop"),
];

struct Runs {
    dir: PathBuf,
    said: String,
}

impl Runs {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("qd-texts-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self {
            dir,
            said: String::new(),
        }
    }

    fn path(&self, name: &str) -> String {
        self.dir.join(name).display().to_string()
    }

    /// The kinds of [`SERVERS`], then a SQLite file.
    fn urls(&self) -> Vec<(&'static str, String)> {
        let mut urls: Vec<_> = SERVERS.map(|(name, url)| (name, url.to_owned())).to_vec();
        urls.push((
            "lite",
            format!("sqlite://{}?mode=rwc", self.path("lite.db")),
        ));
        urls
    }

    fn qd(&self, args: &[&str]) -> Ran {
        run(Command::new(env!("CARGO_BIN_EXE_qd"))
            .args(args)
            .env("QD_CONFIG_DIR", self.dir.join("config"))
            .env("QD_DATA_DIR", self.dir.join("data"))
            .env_remove("QD_PASSWORD")
            .env_remove("QD_SSH_PASSWORD")
            .stdin(Stdio::null()))
    }

    fn say(&mut self, args: &[&str]) {
        let ran = self.qd(args);
        assert_ne!(ran.code, Some(3), "{args:?} went to a server");
        let code = ran.code.expect("an exit code");
        writeln!(self.said, "$ qd {}", args.join(" ")).unwrap();
        self.said.push_str(&ran.stdout);
        self.said.push_str(&ran.stderr);
        writeln!(self.said, "exit {code}\n").unwrap();
    }

    fn said(&self) -> String {
        let file = fs::read_to_string(self.dir.join("config/connections.toml"));
        let ids = file.unwrap_or_default();
        let ids = ids
            .lines()
            .filter_map(|line| line.strip_prefix("id = \"")?.strip_suffix('"'));
        let said = self.said.replace(&self.dir.display().to_string(), "DIR");
        let said = ids.fold(said, |said, id| said.replace(id, "ID"));
        said.lines()
            .map(|line| match line.split_once(", written by qd at ") {
                Some((before, _)) => format!("{before}, written by qd at TIME\n"),
                None => format!("{line}\n"),
            })
            .collect()
    }
}

impl Drop for Runs {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn names_that_cannot_be_read() {
    let mut runs = Runs::new("names");
    let out = runs.path("out");
    for (_, url) in runs.urls() {
        runs.say(&["schema", "--url", &url, "a b"]);
        runs.say(&["export", "--url", &url, "--table", "a b", "--dir", &out]);
        runs.say(&["export", "--url", &url, "--schema", "a.b", "--dir", &out]);
        runs.say(&["import", "--url", &url, "--table", "a b", "rows.csv"]);
    }
    insta::assert_snapshot!(runs.said());
}

#[test]
fn copies_between_kinds() {
    let mut runs = Runs::new("copies");
    for (name, url) in runs.urls() {
        let ran = runs.qd(&["conn", "add", name, "--url", &url, "--no-test"]);
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    }
    for pair in [
        ["pg", "my"],
        ["ma", "lite"],
        ["lite", "ms"],
        ["ms", "pg"],
        ["my", "ms"],
    ] {
        runs.say(&["copy", "--from", pair[0], "--to", pair[1], "--tables", "t"]);
    }
    for name in ["pg", "my", "ma", "ms", "lite"] {
        runs.say(&["copy", "--from", name, "--to", name, "--schema", "a.b"]);
        runs.say(&["copy", "--from", name, "--to", name, "--tables", "a b"]);
    }
    insta::assert_snapshot!(runs.said());
}

#[test]
fn a_file_takes_no_login_and_no_ssh() {
    let mut runs = Runs::new("file");
    let (out, csv) = (runs.path("out"), runs.path("rows.csv"));
    fs::write(&csv, "n\n1\n").unwrap();
    let url = format!("sqlite://{}?mode=rwc", runs.path("lite.db"));
    runs.say(&["-q", "--url", &url, "-e", "create table t (n integer)"]);
    let ssh = ["--ssh", "me@127.0.0.1:1", "--ssh-agent"];
    for args in [
        &["--url", &url, "-e", "select 1"][..],
        &["check", "--url", &url, "-e", "select 1"],
        &["schema", "--url", &url],
        &["export", "--url", &url, "--table", "t", "--dir", &out],
        &["import", "--url", &url, "--table", "t", &csv],
        &["conn", "add", "far", "--url", &url, "--no-test"],
    ] {
        let mut args = args.to_vec();
        args.extend(ssh);
        runs.say(&args);
    }
    runs.say(&["conn", "add", "lite", "--url", &url]);
    runs.say(&["conn", "add", "again", "--url", &url, "--no-test"]);
    runs.say(&["conn", "edit", "lite", "--password"]);
    let mut args = vec!["conn", "edit", "lite"];
    args.extend(ssh);
    runs.say(&args);
    runs.say(&["copy", "--from", "lite", "--to", "lite", "--tables", "t"]);
    runs.say(&["copy", "--from", "lite", "--to", "again", "--tables", "t"]);
    runs.say(&["copy", "--from", "lite", "--to", "lite", "--schema", "nope"]);
    runs.say(&[
        "-q",
        "--url",
        &url,
        "--format",
        "insert",
        "--table",
        "T",
        "-e",
        "select * from t",
    ]);
    runs.say(&["conn", "list", "--format", "tsv"]);
    insta::assert_snapshot!(runs.said());
}

#[test]
fn the_dialects_of_format() {
    let mut runs = Runs::new("format");
    runs.say(&["format", "--help"]);
    runs.say(&["format", "-h"]);
    runs.say(&["format"]);
    for dialect in ["oracle", "postgresql", "mssql", "Postgres", "mariad", ""] {
        runs.say(&["format", "--dialect", dialect]);
    }
    fs::write(
        runs.dir.join("a.sql"),
        "select `a`, [b], \"c\" from t -- x\n",
    )
    .unwrap();
    let file = runs.path("a.sql");
    for dialect in ["postgres", "mysql", "mariadb", "sqlite", "sqlserver"] {
        runs.say(&["format", "--dialect", dialect, "-f", &file]);
    }
    insta::assert_snapshot!(runs.said());
}
