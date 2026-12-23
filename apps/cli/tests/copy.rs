//! `qd copy` with the real binary, between saved connections to the PostgreSQL of
//! `docker/compose.yml` and SQLite files. Runs have no terminal (`setsid`), and no password is
//! saved, so nothing reaches the keychain: `QD_PASSWORD` gives it.

#[allow(dead_code)]
mod common;

use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use common::{Ran, run};
use percent_encoding::percent_decode_str;

/// A folder of its own, removed on drop: the SQLite files and `QD_CONFIG_DIR`.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = env::temp_dir().join(format!(
            "qd-copy-test-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    /// An empty SQLite file, as a URL.
    fn sqlite(&self, name: &str) -> String {
        let path = self.0.join(name);
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        format!("sqlite://{}", path.display())
    }

    /// `qd` with `args` and no terminal.
    fn qd(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
        command
            .args(args)
            .env("QD_CONFIG_DIR", &self.0)
            .env("QD_PASSWORD", password())
            .stdin(Stdio::null());
        // SAFETY: setsid is async-signal-safe and touches nothing shared with the parent.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        command
    }

    fn add(&self, name: &str, url: &str, flags: &[&str]) {
        let mut args = vec!["conn", "add", name, "--url", url, "--no-test"];
        args.extend_from_slice(flags);
        // With QD_PASSWORD, `conn add` saves it in the login keychain.
        let ran = run(self.qd(&args).env_remove("QD_PASSWORD"));
        assert_eq!(ran.code, Some(0), "{name}: {}", ran.stderr);
    }

    /// Runs `sql` on `url` and returns the CSV it printed; `--yes` so drops do not ask.
    fn sql(&self, url: &str, sql: &str) -> String {
        let args = ["--url", url, "-q", "--yes", "--format", "csv", "-e", sql];
        let ran = run(&mut self.qd(&args));
        assert_eq!(ran.code, Some(0), "{sql}: {}", ran.stderr);
        ran.stdout
    }

    fn copy(&self, args: &[&str]) -> Ran {
        let mut all = vec!["copy"];
        all.extend_from_slice(args);
        run(&mut self.qd(&all))
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Schemas made empty on the test PostgreSQL, and dropped when the test ends, failed or not: the
/// tree of the desktop's window tests lists every schema.
struct Schemas {
    config: PathBuf,
    url: String,
    names: Vec<String>,
}

impl Schemas {
    fn new(dir: &Dir, url: &str, names: &[&String]) -> Self {
        for name in names {
            dir.sql(url, &format!("drop schema if exists {name} cascade"));
            dir.sql(url, &format!("create schema {name}"));
        }
        Self {
            config: dir.0.clone(),
            url: url.to_owned(),
            names: names.iter().map(|name| (*name).clone()).collect(),
        }
    }
}

impl Drop for Schemas {
    fn drop(&mut self) {
        for name in &self.names {
            let drop = format!("drop schema if exists {name} cascade");
            let _ = Command::new(env!("CARGO_BIN_EXE_qd"))
                .args(["--url", &self.url, "-q", "--yes", "-e", &drop])
                .env("QD_CONFIG_DIR", &self.config)
                .env("QD_PASSWORD", password())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// The test PostgreSQL without its password.
fn postgres() -> String {
    let mut url = url::Url::parse(&postgres_url()).expect("the test URL is not a URL");
    url.set_password(None).unwrap();
    url.to_string()
}

fn password() -> String {
    let url = url::Url::parse(&postgres_url()).expect("the test URL is not a URL");
    percent_decode_str(url.password().unwrap_or(""))
        .decode_utf8()
        .unwrap()
        .into_owned()
}

fn postgres_url() -> String {
    env::var("QD_TEST_POSTGRES_URL")
        .unwrap_or_else(|_| "postgres://qd:qd_test@127.0.0.1:55432/qd_test".to_owned())
}

/// A schema no other test run uses.
fn name(what: &str) -> String {
    format!("qd_cli_copy_{what}_{}", std::process::id())
}

/// `12 ms` and `1.2 s` as `T`.
fn without_time(line: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for word in line.split(' ') {
        let unit = word.trim_end_matches([',', '.']);
        let number = out.last().is_some_and(|last| last.parse::<f64>().is_ok());
        if number && matches!(unit, "ms" | "s") {
            out.pop();
            out.push(format!("T{}", &word[unit.len()..]));
        } else {
            out.push(word.to_owned());
        }
    }
    out.join(" ")
}

fn lines(ran: &Ran) -> Vec<String> {
    ran.stderr.lines().map(without_time).collect()
}

/// A target tables are never copied into, and two kinds of database, are refused before any
/// password is asked for or any server is reached: every URL here has a closed port, where a
/// connection would end with code 3.
#[test]
fn refused_before_anything_is_reached() {
    let dir = Dir::new("refused");
    let closed = postgres().replace(":55432", ":1");
    dir.add("from", &closed, &[]);
    dir.add("prod", &closed, &["--env", "production"]);
    dir.add(
        "prod_rw",
        &closed,
        &["--env", "production", "--no-read-only"],
    );
    dir.add("ro", &closed, &["--env", "staging", "--read-only"]);
    dir.add("lite", &dir.sqlite("lite.db"), &[]);
    let refused = |to: &str| {
        let ran = dir.copy(&["--from", "from", "--to", to, "--tables", "t"]);
        assert_eq!(ran.code, Some(2), "{to}: {}", ran.stderr);
        ran.stderr
    };
    for to in ["prod", "prod_rw"] {
        assert_eq!(
            refused(to),
            format!(
                "error: tables are never copied into {to}, a connection in Production; to copy \
                 into it, give it another environment first (qd conn edit)\n"
            )
        );
    }
    assert_eq!(
        refused("ro"),
        "error: tables are never copied into ro: it is read-only\n"
    );
    assert_eq!(
        refused("lite"),
        "error: from is PostgreSQL and lite is SQLite: tables are copied only between \
         connections of the same kind of database\n"
    );
    assert!(refused("nope").contains("nope"));

    let ran = dir.copy(&["--from", "from", "--to", "lite"]);
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert!(ran.stderr.contains("--tables"), "{}", ran.stderr);
    let ran = dir.copy(&[
        "--from", "from", "--to", "lite", "--tables", "t", "--schema", "s",
    ]);
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
}

/// A whole schema into another schema of the same server, through two saved connections; a
/// second copy finds every table with rows and copies nothing.
#[test]
fn a_schema_into_another() {
    let dir = Dir::new("schema");
    let (from, into, alone) = (name("from"), name("into"), name("alone"));
    let url = postgres();
    dir.add("one", &url, &[]);
    dir.add("two", &url, &[]);
    let _schemas = Schemas::new(&dir, &url, &[&from, &into, &alone]);
    for sql in [
        "create table {s}.parent (id serial primary key, name text not null)",
        "create table {s}.child (id int primary key, \
         parent_id int not null constraint child_parent references {s}.parent (id), \
         said varchar(30))",
        "create view {s}.both_names as select p.name, c.said from {s}.parent p \
         join {s}.child c on c.parent_id = p.id",
        "insert into {s}.parent (name) values ('An'), ('Bình'), ('O''Neil')",
        "insert into {s}.child values (1, 1, 'xin chào'), (2, 1, null), (3, 3, 'it''s, \"me\"')",
    ] {
        dir.sql(&url, &sql.replace("{s}", &from));
    }

    let ran = dir.copy(&[
        "--from",
        "one",
        "--to",
        "two",
        "--schema",
        &from,
        "--into-schema",
        &into,
    ]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let mut said = lines(&ran);
    let last = said.pop().unwrap();
    said.sort();
    assert_eq!(
        said,
        [
            format!("{from}.child: 3 rows, T, new table"),
            format!("{from}.parent: 3 rows, T, new table"),
        ]
    );
    assert_eq!(
        last,
        format!("Copied 2 tables from one to two, into {into} in T.")
    );
    for select in [
        "select * from {s}.parent order by id",
        "select * from {s}.child order by id",
    ] {
        assert_eq!(
            dir.sql(&url, &select.replace("{s}", &into)),
            dir.sql(&url, &select.replace("{s}", &from)),
            "{select}"
        );
    }
    assert_eq!(
        dir.sql(
            &url,
            &format!(
                "select count(*) from pg_catalog.pg_constraint where conname = 'child_parent' \
                 and connamespace = '{into}'::regnamespace"
            )
        ),
        "count\n1\n"
    );
    assert_eq!(
        dir.sql(
            &url,
            &format!("select count(*) from pg_catalog.pg_views where schemaname = '{into}'")
        ),
        "count\n0\n"
    );

    let ran = dir.copy(&[
        "--from",
        "one",
        "--to",
        "two",
        "--schema",
        &from,
        "--into-schema",
        &into,
        "-q",
    ]);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    let has_rows = |table: &str| {
        format!(
            "error: {from}.{table}: not copied: it has rows in two, and querydo copies only into \
             tables that are new or empty; delete its rows there or drop it first"
        )
    };
    assert_eq!(
        lines(&ran),
        [
            has_rows("child"),
            has_rows("parent"),
            "error: nothing was copied".to_owned()
        ]
    );

    // A child without its parent: the key is told once, before the copy.
    let child = format!("{from}.child");
    let ran = dir.copy(&[
        "--from",
        "one",
        "--to",
        "two",
        "--tables",
        &child,
        "--into-schema",
        &alone,
    ]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(
        lines(&ran),
        [
            format!(
                "warning: {from}.child will have no foreign key child_parent: parent is not in \
                 two and is not copied"
            ),
            format!("{from}.child: 3 rows, T, new table"),
            format!("Copied 1 table from one to two, into {alone} in T."),
        ]
    );
}

/// What a copy names is looked up before the check: the same schema, a schema the target does
/// not have, a view, tables of two schemas.
#[test]
fn what_cannot_be_copied_is_said_before_the_check() {
    let dir = Dir::new("names");
    let (one, other) = (name("one"), name("other"));
    let url = postgres();
    dir.add("pg", &url, &[]);
    dir.add("pg2", &url, &[]);
    let _schemas = Schemas::new(&dir, &url, &[&one, &other]);
    for schema in [&one, &other] {
        dir.sql(&url, &format!("create table {schema}.t (id int)"));
    }
    dir.sql(&url, &format!("create view {one}.v as select 1 as id"));
    let failed = |args: &[&str], code: i32| {
        let ran = dir.copy(args);
        assert_eq!(ran.code, Some(code), "{args:?}: {}", ran.stderr);
        ran.stderr
    };

    assert_eq!(
        failed(&["--from", "pg", "--to", "pg", "--schema", &one], 2),
        "error: the tables would be copied onto themselves; give --into-schema another schema \
         of pg\n"
    );
    assert_eq!(
        failed(
            &[
                "--from",
                "pg",
                "--to",
                "pg2",
                "--tables",
                &format!("{one}.t")
            ],
            2
        ),
        "error: the tables would be copied onto themselves: pg and pg2 reach the same database; \
         give --into-schema another schema of pg2\n"
    );
    assert_eq!(
        failed(
            &[
                "--from",
                "pg",
                "--to",
                "pg2",
                "--schema",
                &one,
                "--into-schema",
                "qd_cli_copy_nowhere"
            ],
            1
        ),
        "error: pg2 has no schema qd_cli_copy_nowhere, and querydo does not make one\n"
    );
    assert_eq!(
        failed(
            &[
                "--from",
                "pg",
                "--to",
                "pg2",
                "--tables",
                &format!("{one}.v"),
                "--into-schema",
                &other
            ],
            2
        ),
        format!("error: {one}.v is not a table; only tables are copied\n")
    );
    assert_eq!(
        failed(
            &[
                "--from",
                "pg",
                "--to",
                "pg2",
                "--tables",
                &format!("{one}.t"),
                &format!("{other}.t"),
            ],
            2
        ),
        "error: the tables of one copy come from one schema\n"
    );
}

/// Between two SQLite files: a table with rows at the target is left out and named, an empty one
/// takes the columns both have, a new one is made; the run ends with code 1.
#[test]
fn a_table_with_rows_is_left_and_the_others_copied() {
    let dir = Dir::new("left");
    let (from, to) = (dir.sqlite("from.db"), dir.sqlite("to.db"));
    dir.add("src", &from, &[]);
    dir.add("dst", &to, &[]);
    for sql in [
        "create table kept (id integer primary key, note text)",
        "insert into kept values (1, 'a'), (2, 'b')",
        "create table filled (id integer primary key, a text, b text)",
        "insert into filled values (1, 'x', 'y')",
        "create table fresh (id integer primary key, body blob)",
        "insert into fresh values (1, x'00ff'), (2, null)",
    ] {
        dir.sql(&from, sql);
    }
    for sql in [
        "create table kept (id integer primary key, note text)",
        "insert into kept values (9, 'there')",
        "create table filled (id integer primary key, a text, c text default 'none')",
    ] {
        dir.sql(&to, sql);
    }
    let ran = dir.copy(&[
        "--from", "src", "--to", "dst", "--tables", "kept", "filled", "fresh",
    ]);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert_eq!(
        lines(&ran),
        [
            "error: main.kept: not copied: it has rows in dst, and querydo copies only into \
             tables that are new or empty; delete its rows there or drop it first",
            "warning: main.filled has other columns in dst: b is not in dst, so its values stay \
             behind; c is only there and takes its default",
            "main.filled: 1 row, T",
            "main.fresh: 2 rows, T, new table",
            "Copied 2 of 3 tables from src to dst in T.",
        ]
    );
    assert_eq!(dir.sql(&to, "select * from filled"), "id,a,c\n1,x,none\n");
    assert_eq!(
        dir.sql(
            &to,
            "select id, hex(body) as body, body is null as missing from fresh order by id"
        ),
        "id,body,missing\n1,00FF,0\n2,\"\",1\n"
    );
    assert_eq!(dir.sql(&to, "select * from kept"), "id,note\n9,there\n");
}

/// Ctrl+C once the first table is in (tables go in the order of their names): that table stays, the one being copied is not left half
/// made, and the run ends with code 130.
#[test]
fn ctrl_c_keeps_the_tables_done() {
    let dir = Dir::new("cancel");
    let (from, to) = (dir.sqlite("from.db"), dir.sqlite("to.db"));
    dir.add("src", &from, &[]);
    dir.add("dst", &to, &[]);
    dir.sql(&from, "create table early (id integer primary key)");
    dir.sql(&from, "insert into early values (1), (2), (3)");
    dir.sql(
        &from,
        "create table late (id integer primary key, body text)",
    );
    dir.sql(
        &from,
        "with recursive n (i) as (select 1 union all select i + 1 from n where i < 1000000) \
         insert into late select i, hex(zeroblob(50)) from n",
    );
    let mut child = dir
        .qd(&[
            "copy", "--from", "src", "--to", "dst", "--tables", "late", "early",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (send, lines) = mpsc::channel();
    let stderr = child.stderr.take().unwrap();
    let reader = thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            let _ = send.send(line.unwrap());
        }
    });
    let first = lines.recv_timeout(Duration::from_secs(60)).unwrap();
    assert_eq!(without_time(&first), "main.early: 3 rows, T, new table");
    let sent = Instant::now();
    // SAFETY: kill only sends a signal to the child this test started.
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    let status = child.wait().unwrap();
    reader.join().unwrap();
    let rest: Vec<String> = lines.try_iter().collect();
    assert_eq!(status.code(), Some(130), "{rest:?}");
    assert!(sent.elapsed() < Duration::from_secs(10));
    assert_eq!(rest, ["Copy cancelled; 1 of 2 tables copied."]);
    assert_eq!(
        dir.sql(
            &to,
            "select name from sqlite_master where type = 'table' order by name"
        ),
        "name\nearly\n"
    );
}
