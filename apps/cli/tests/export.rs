//! `qd export`, and `--gzip` and `--split-rows` for `-o`, with the real binary against the servers
//! of `docker/compose.yml` and a SQLite file. Runs have no terminal (`setsid`) unless a question is
//! answered.

mod common;

use std::env;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use common::{Ran, answer, finish, run};
use percent_encoding::percent_decode_str;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Database {
    Postgres,
    MySql,
    MariaDb,
    Sqlite,
    SqlServer,
}

const DATABASES: [Database; 5] = [
    Database::Postgres,
    Database::MySql,
    Database::MariaDb,
    Database::Sqlite,
    Database::SqlServer,
];

/// A folder of its own, removed on drop: the SQLite file, the output, `QD_CONFIG_DIR`.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = env::temp_dir().join(format!(
            "qd-export-test-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).display().to_string()
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.0.join(name)).unwrap()
    }

    /// What is in the folder `name`, temporary files too.
    fn list(&self, name: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.0.join(name))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn gunzip(&self, name: &str) -> String {
        let output = Command::new("gunzip")
            .args(["-c", &self.path(name)])
            .output()
            .unwrap();
        assert!(output.status.success(), "{name}");
        String::from_utf8(output.stdout).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Database {
    /// The URL without its password, and the password.
    fn url_and_password(self, dir: &Dir) -> (String, String) {
        let (variable, default) = match self {
            Self::Postgres => (
                "QD_TEST_POSTGRES_URL",
                "postgres://qd:qd_test@127.0.0.1:55432/qd_test",
            ),
            Self::MySql => (
                "QD_TEST_MYSQL_URL",
                "mysql://qd:qd_test@127.0.0.1:53306/qd_test",
            ),
            Self::MariaDb => (
                "QD_TEST_MARIADB_URL",
                "mysql://qd:qd_test@127.0.0.1:53307/qd_test",
            ),
            Self::SqlServer => (
                "QD_TEST_SQLSERVER_URL",
                "sqlserver://qd:qd_test@127.0.0.1:51433/qd_test",
            ),
            Self::Sqlite => {
                let path = dir.0.join("app.db");
                // An empty file is an empty SQLite database.
                fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .unwrap();
                return (format!("sqlite://{}", path.display()), String::new());
            }
        };
        let url = env::var(variable).unwrap_or_else(|_| default.to_owned());
        let mut parsed = url::Url::parse(&url).expect("the test URL is not a URL");
        let password = percent_decode_str(parsed.password().unwrap_or(""))
            .decode_utf8()
            .unwrap()
            .into_owned();
        parsed.set_password(None).unwrap();
        (parsed.to_string(), password)
    }

    fn run(self, dir: &Dir, args: &[&str]) -> Ran {
        let (url, password) = self.url_and_password(dir);
        let mut all = vec!["--url", &url];
        all.extend_from_slice(args);
        run(qd(dir, &all).env("QD_PASSWORD", password))
    }

    /// Runs `sql` and returns the CSV it printed; `--yes` so drops do not ask.
    fn sql(self, dir: &Dir, sql: &str) -> String {
        let ran = self.run(dir, &["-q", "--yes", "--format", "csv", "-e", sql]);
        assert_eq!(ran.code, Some(0), "{self:?}: {sql}: {}", ran.stderr);
        ran.stdout
    }

    fn namespace(self) -> &'static str {
        match self {
            Self::Postgres => "public",
            Self::MySql | Self::MariaDb => "qd_test",
            Self::Sqlite => "main",
            Self::SqlServer => "dbo",
        }
    }
}

/// `qd` with `args` and no terminal.
fn qd(dir: &Dir, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
    command
        .args(args)
        .env("QD_CONFIG_DIR", &dir.0)
        .env_remove("QD_PASSWORD")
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

/// A table or view no other test run uses.
fn name(what: &str) -> String {
    format!("qd_cli_exp_{what}_{}", std::process::id())
}

impl Database {
    /// `qd export args` into the folder `out`.
    fn export(self, dir: &Dir, args: &[&str]) -> Ran {
        run(&mut self.exporting(dir, args))
    }

    fn exporting(self, dir: &Dir, args: &[&str]) -> Command {
        let (url, password) = self.url_and_password(dir);
        let out = dir.path("out");
        let mut all = vec!["export", "--url", &url, "--dir", &out];
        all.extend_from_slice(args);
        let mut command = qd(dir, &all);
        command.env("QD_PASSWORD", password);
        command
    }

    /// `rows` rows of every kind a file has to quote.
    fn create(self, dir: &Dir, table: &str, rows: usize) {
        let (text, prefix) = match self {
            Self::SqlServer => ("nvarchar(60)", "N"),
            _ => ("varchar(60)", ""),
        };
        self.sql(
            dir,
            &format!("create table {table} (id int not null primary key, note {text})"),
        );
        for first in (1..=rows).step_by(500) {
            let values: Vec<String> = (first..=rows.min(first + 499))
                .map(|id| match id % 4 {
                    0 => format!("({id}, null)"),
                    1 => format!("({id}, {prefix}'it''s \"Ánh\", {id}')"),
                    2 => format!("({id}, '')"),
                    _ => format!("({id}, 'two\nlines')"),
                })
                .collect();
            self.sql(
                dir,
                &format!("insert into {table} values {}", values.join(", ")),
            );
        }
    }

    /// A view whose rows the server cannot compute.
    fn create_broken_view(self, dir: &Dir, view: &str) {
        let select = match self {
            Self::Postgres | Self::SqlServer => "select 1 / (n - 1) as a from (select 1 as n) t",
            Self::MySql | Self::MariaDb => "select (select 1 as a union all select 2) as a",
            Self::Sqlite => "select abs(-9223372036854775808) as a",
        };
        self.sql(dir, &format!("create view {view} as {select}"));
    }

    /// A view that takes longer than any test waits.
    fn create_slow_view(self, dir: &Dir, view: &str) {
        let select = match self {
            Self::Postgres => "select 1 as a from pg_sleep(600)".to_owned(),
            Self::MySql | Self::MariaDb => "select sleep(600) as a".to_owned(),
            Self::Sqlite => "with recursive t(n) as (select 1 union all select n + 1 from t) \
                             select n from t where n < 0"
                .to_owned(),
            Self::SqlServer => {
                let all = "sys.all_columns";
                format!(
                    "select count_big(*) as a from {all} a cross join {all} b cross join {all} c \
                     where a.name + b.name + c.name = 'x'"
                )
            }
        };
        self.sql(dir, &format!("create view {view} as {select}"));
    }

    fn drop(self, dir: &Dir, what: &str, names: &[&str]) {
        for name in names {
            self.sql(dir, &format!("drop {what} if exists {name}"));
        }
    }
}

/// Each file holds what `-o` writes for the same table, in every format, compressed too.
#[test]
fn every_format_is_what_one_export_writes() {
    for database in DATABASES {
        let dir = Dir::new("formats");
        let (one, other) = (name("one"), name("other"));
        database.create(&dir, &one, 1_203);
        database.create(&dir, &other, 0);
        let of = |table: &str| format!("{}.{table}", database.namespace());
        for (format, extension) in [
            ("csv", "csv"),
            ("tsv", "tsv"),
            ("json", "json"),
            ("jsonl", "jsonl"),
            ("insert", "sql"),
        ] {
            let ran = database.export(
                &dir,
                &["--table", &one, &of(&other), "--format", format, "--gzip"],
            );
            assert_eq!(ran.code, Some(0), "{database:?} {format}: {}", ran.stderr);
            assert!(ran.stdout.is_empty());
            for table in [&one, &other] {
                let alone = dir.path("alone");
                let select = format!("select * from {table}");
                let mut args = vec!["-q", "--format", format, "-e", &select, "-o", &alone];
                let of = of(table);
                if format == "insert" {
                    args.extend(["--table", &of]);
                }
                let ran = database.run(&dir, &args);
                assert_eq!(ran.code, Some(0), "{database:?} {format}: {}", ran.stderr);
                let file = dir.gunzip(&format!("out/{table}.{extension}.gz"));
                let (mut file, mut alone) = (file.as_str(), dir.read("alone"));
                if format == "insert" {
                    // The minute in the first line may have passed.
                    let rest = |text: &str| text.split_once('\n').unwrap().1.to_owned();
                    file = file.split_once('\n').unwrap().1;
                    alone = rest(&alone);
                }
                assert!(file == alone, "{database:?} {format} {table}");
            }
        }
        assert_eq!(dir.list("out").len(), 10);
        database.drop(&dir, "table", &[&one, &other]);
    }
}

#[test]
fn the_lines_say_what_went_where() {
    let dir = Dir::new("lines");
    let database = Database::Sqlite;
    database.create(&dir, "one", 1);
    database.create(&dir, "many", 5);
    let ran = database.export(&dir, &["--table", "one", "many", "--jobs", "1"]);
    let lines: Vec<String> = ran.stderr.lines().map(without_time).collect();
    assert_eq!(
        lines,
        [
            "main.one: 1 row, 1 KB, T, in one.csv",
            "main.many: 5 rows, 1 KB, T, in many.csv",
            &format!("Exported 2 tables to {} in T.", dir.path("out")),
        ]
    );
    let again = ["--table", "many", "--split-rows", "2", "--format", "jsonl"];
    let ran = database.export(&dir, &again);
    assert_eq!(
        without_time(ran.stderr.lines().next().unwrap()),
        "main.many: 5 rows, 1 KB, T, in 3 files, many-001.jsonl to many-003.jsonl"
    );
    let ran = database.export(&dir, &["--table", "one", "-q", "--yes"]);
    assert_eq!((ran.code, ran.stderr.as_str()), (Some(0), ""));
}

/// `12 ms` and `1.2 s` as `T`.
fn without_time(line: &str) -> String {
    let words: Vec<&str> = line.split(' ').collect();
    let mut out: Vec<String> = Vec::new();
    for word in words {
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

/// A schema of its own where the test account may make one; the others share theirs with every
/// test that runs now.
#[test]
fn a_schema_gives_its_tables_and_not_its_views() {
    for database in [Database::Postgres, Database::SqlServer, Database::Sqlite] {
        let dir = Dir::new("schema");
        let schema = match database {
            Database::Sqlite => "main".to_owned(),
            _ => name("schema"),
        };
        if database != Database::Sqlite {
            database.sql(&dir, &format!("create schema {schema}"));
        }
        let (a, b) = (format!("{schema}.a"), format!("{schema}.b"));
        let view = format!("{schema}.v");
        database.create(&dir, &a, 3);
        database.create(&dir, &b, 4);
        database.sql(&dir, &format!("create view {view} as select 1 as n"));
        let ran = database.export(&dir, &["--schema", &schema]);
        assert_eq!(ran.code, Some(0), "{database:?}: {}", ran.stderr);
        assert_eq!(dir.list("out"), ["a.csv", "b.csv"], "{database:?}");
        let ran = database.export(&dir, &["--table", &view]);
        assert_eq!(ran.code, Some(0), "{database:?}: {}", ran.stderr);
        assert_eq!(dir.read("out/v.csv"), "n\n1\n");

        database.drop(&dir, "view", &[&view]);
        database.drop(&dir, "table", &[&a, &b]);
        let ran = database.export(&dir, &["--schema", &schema]);
        assert_eq!(ran.code, Some(1), "{database:?}");
        assert!(
            ran.stderr
                .ends_with("has no tables; nothing was exported\n"),
            "{}",
            ran.stderr
        );
        if database != Database::Sqlite {
            database.sql(&dir, &format!("drop schema {schema}"));
        }
        let ran = database.export(&dir, &["--schema", "qd_nowhere"]);
        assert_eq!(ran.code, Some(1), "{database:?}: {}", ran.stderr);
        assert!(ran.stderr.starts_with("error: no "), "{}", ran.stderr);
    }
}

#[test]
fn names_that_meet_in_one_folder() {
    let dir = Dir::new("names");
    let database = Database::Postgres;
    let schema = name("meet");
    database.sql(&dir, &format!("create schema {schema}"));
    for table in [
        "orders",
        "\"Orders\"",
        "\"a/b\"",
        "\"../up\"",
        "\".dot\"",
        "\"a b\"",
    ] {
        database.sql(
            &dir,
            &format!("create table {schema}.{table} as select 1 as n"),
        );
    }
    let ran = database.export(&dir, &["--schema", &schema]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let mut expected = ["_dot.csv", "_._up.csv", "a b.csv", "a_b.csv"]
        .map(str::to_owned)
        .to_vec();
    let listed = dir.list("out");
    for name in ["orders.csv", "Orders 2.csv"] {
        if listed.contains(&name.to_owned()) {
            expected.push(name.to_owned());
        }
    }
    // Which comes first is the order the server sorts them in.
    for name in ["Orders.csv", "orders 2.csv"] {
        if listed.contains(&name.to_owned()) {
            expected.push(name.to_owned());
        }
    }
    expected.sort();
    assert_eq!(listed, expected);
    assert_eq!(listed.len(), 6);

    // The same table twice is once, and tables of two schemas carry their schema.
    let table = name("public");
    database.sql(&dir, &format!("create table {table} as select 1 as n"));
    let (one, again) = (format!("{schema}.orders"), format!("public.{table}"));
    let ran = database.export(&dir, &["--table", &one, &table, &again, "--format", "json"]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let mut json = dir.list("out");
    json.retain(|name| name.ends_with(".json"));
    let mut expected = [
        format!("{schema}.orders.json"),
        format!("public.{table}.json"),
    ];
    expected.sort();
    assert_eq!(json, expected);
    database.sql(
        &dir,
        &format!("drop table {table}; drop schema {schema} cascade"),
    );
}

#[test]
fn another_case_finds_the_table_where_the_server_would() {
    for database in [Database::MySql, Database::Sqlite, Database::SqlServer] {
        let dir = Dir::new("case");
        let table = name("case");
        database.create(&dir, &table, 1);
        let ran = database.export(&dir, &["--table", &table.to_uppercase()]);
        assert_eq!(ran.code, Some(0), "{database:?}: {}", ran.stderr);
        assert_eq!(dir.list("out"), [format!("{table}.csv")]);
        database.drop(&dir, "table", &[&table]);
    }
}

#[test]
fn one_table_that_fails_lets_the_others_go_on() {
    for database in DATABASES {
        let dir = Dir::new("fails");
        let (a, b, view) = (name("fa"), name("fb"), name("broken"));
        database.create(&dir, &a, 3);
        database.create(&dir, &b, 3);
        database.create_broken_view(&dir, &view);
        fs::create_dir(dir.0.join("out")).unwrap();
        fs::write(dir.0.join(format!("out/{view}.csv")), "old").unwrap();
        let ran = database.export(&dir, &["--table", &a, &view, &b, "--yes"]);
        assert_eq!(ran.code, Some(1), "{database:?}: {}", ran.stderr);
        let shown = format!("{}.{view}", database.namespace());
        assert!(
            ran.stderr.contains(&format!("error: {shown}: ")),
            "{database:?}: {}",
            ran.stderr
        );
        assert!(
            ran.stderr.contains("Exported 2 of 3 tables to "),
            "{database:?}: {}",
            ran.stderr
        );
        let mut names = [&a, &b, &view].map(|name| format!("{name}.csv"));
        names.sort();
        assert_eq!(dir.list("out"), names, "{database:?}");
        assert_eq!(dir.read(&format!("out/{view}.csv")), "old");
        assert_eq!(
            dir.read(&format!("out/{a}.csv")),
            dir.read(&format!("out/{b}.csv"))
        );
        database.drop(&dir, "view", &[&view]);
        database.drop(&dir, "table", &[&a, &b]);
    }
}

#[test]
fn a_table_no_insert_can_write_fails_alone() {
    let dir = Dir::new("refused");
    let database = Database::SqlServer;
    let (table, view) = (name("plain"), name("only"));
    database.create(&dir, &table, 2);
    // Nothing but a column the server computes.
    database.sql(&dir, &format!("create table {view} (v rowversion)"));
    database.sql(&dir, &format!("insert into {view} default values"));
    let ran = database.export(&dir, &["--table", &view, &table, "--format", "insert"]);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(
        ran.stderr
            .contains("the result has no column an INSERT can write"),
        "{}",
        ran.stderr
    );
    assert_eq!(dir.list("out"), [format!("{table}.sql")]);
    database.drop(&dir, "table", &[&table, &view]);
}

#[test]
fn files_already_there_are_asked_about() {
    let dir = Dir::new("there");
    let database = Database::Sqlite;
    for table in ["a", "b", "c"] {
        database.create(&dir, table, 5);
    }
    let all = ["--table", "a", "b", "c"];
    assert_eq!(database.export(&dir, &all[..3]).code, Some(0));
    for table in ["a", "b"] {
        fs::write(dir.0.join(format!("out/{table}.csv")), "old").unwrap();
    }

    let list = format!("  {}\n  {}\n", dir.path("out/a.csv"), dir.path("out/b.csv"));
    let ran = database.export(&dir, &all);
    assert_eq!(ran.code, Some(1));
    assert_eq!(
        ran.stderr,
        format!(
            "error: 2 files are there already; nothing was exported\n{list}hint: run qd from a \
             terminal to answer, or add --yes to replace them without asking\n"
        )
    );
    assert_eq!(dir.list("out"), ["a.csv", "b.csv"]);

    let question = "Replace them? [y/N] ";
    let on_terminal = |keys: &[u8]| answer(on_a_terminal(&dir, &all), question, keys);
    let asked = on_terminal(b"n\n");
    assert_eq!(
        asked.terminal,
        format!("2 files are there already:\n{list}{question}n\n")
    );
    assert_eq!(
        (asked.ran.code, asked.ran.stderr.as_str()),
        (Some(1), "Nothing was exported.\n")
    );
    assert_eq!(dir.list("out"), ["a.csv", "b.csv"]);
    assert_eq!(dir.read("out/a.csv"), "old");

    let asked = on_terminal(b"y\n");
    assert_eq!(asked.ran.code, Some(0), "{}", asked.ran.stderr);
    assert_eq!(dir.list("out"), ["a.csv", "b.csv", "c.csv"]);
    assert_eq!(dir.read("out/a.csv"), dir.read("out/c.csv"));

    fs::write(dir.0.join("out/a.csv"), "old").unwrap();
    let ran = database.export(&dir, &["--table", "a", "--yes"]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(dir.read("out/a.csv"), dir.read("out/c.csv"));
}

/// As `exporting`, which starts a session without a terminal, but for `answer`.
fn on_a_terminal(dir: &Dir, args: &[&str]) -> Command {
    let (url, _) = Database::Sqlite.url_and_password(dir);
    let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
    command
        .args(["export", "--url", &url, "--dir", &dir.path("out")])
        .args(args)
        .env("QD_CONFIG_DIR", &dir.0)
        .stdin(Stdio::null());
    command
}

#[test]
fn numbered_files_of_an_earlier_export_are_asked_about_and_told() {
    let dir = Dir::new("numbers");
    let database = Database::Sqlite;
    database.create(&dir, "a", 10);
    database.create(&dir, "b", 10);
    let split = |rows: &'static str| ["--table", "a", "--split-rows", rows];
    assert_eq!(database.export(&dir, &split("2")).code, Some(0));
    assert_eq!(dir.list("out").len(), 5);
    let ran = database.export(&dir, &split("4"));
    assert_eq!(ran.code, Some(1));
    assert!(
        ran.stderr.starts_with("error: 5 files are there already;"),
        "{}",
        ran.stderr
    );
    let mut args = split("4").to_vec();
    args.push("--yes");
    let ran = database.export(&dir, &args);
    assert_eq!(ran.code, Some(0));
    let told = format!(
        "warning: 2 files are left from an earlier export:\n  {}\n  {}\n",
        dir.path("out/a-004.csv"),
        dir.path("out/a-005.csv")
    );
    assert!(ran.stderr.contains(&told), "{}", ran.stderr);
    assert_eq!(dir.read("out/a-003.csv").lines().next(), Some("id,note"));
    // Another table, and the same one in another format, meet none of them.
    for args in [
        ["--table", "b", "--split-rows", "4", "--format", "csv"],
        ["--table", "a", "--split-rows", "4", "--format", "json"],
    ] {
        let ran = database.export(&dir, &args);
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert!(!ran.stderr.contains("warning"), "{}", ran.stderr);
    }

    // `-o` asks for numbered files too, and for nothing else.
    let out = dir.path("out/a.csv");
    let select = ["-e", "select * from a", "-o", &out];
    let mut numbered = select.to_vec();
    numbered.extend(["--split-rows", "4"]);
    let ran = database.run(&dir, &numbered);
    assert_eq!(ran.code, Some(1));
    assert!(
        ran.stderr
            .starts_with("error: 5 files are there already; nothing ran\n"),
        "{}",
        ran.stderr
    );
    numbered.push("--yes");
    let ran = database.run(&dir, &numbered);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        ran.stderr.contains("Wrote ") && ran.stderr.contains("2 files are left from"),
        "{}",
        ran.stderr
    );
    assert_eq!(database.run(&dir, &select).code, Some(0));
    assert_eq!(database.run(&dir, &select).code, Some(0));
}

#[test]
fn ctrl_c_stops_every_table_and_keeps_the_ones_done() {
    for database in DATABASES {
        let dir = Dir::new("cancel");
        let (table, slow, later) = (name("quick"), name("slow"), name("later"));
        database.create(&dir, &table, 3);
        database.create(&dir, &later, 3);
        database.create_slow_view(&dir, &slow);
        let mut child = database
            .exporting(
                &dir,
                &["--table", &table, &slow, &slow, &later, "--jobs", "1"],
            )
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let done = dir.0.join(format!("out/{table}.csv"));
        let started = Instant::now();
        while !done.exists() || dir.list("out").len() < 2 {
            if started.elapsed() > Duration::from_secs(30) {
                let _ = child.kill();
                panic!("{database:?}: {}", finish(child).stderr);
            }
            sleep(Duration::from_millis(20));
        }
        sleep(Duration::from_millis(200));
        let sent = Instant::now();
        // SAFETY: kill only sends a signal to the child this test started.
        unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
        let ran = finish(child);
        assert_eq!(ran.code, Some(130), "{database:?}: {}", ran.stderr);
        assert!(sent.elapsed() < Duration::from_secs(10), "{database:?}");
        assert_eq!(
            ran.stderr.lines().last(),
            Some("Export cancelled; 1 of 3 tables exported."),
            "{database:?}: {}",
            ran.stderr
        );
        assert_eq!(dir.list("out"), [format!("{table}.csv")], "{database:?}");
        database.drop(&dir, "view", &[&slow]);
        database.drop(&dir, "table", &[&table, &later]);
    }
}

/// The second Ctrl+C, for when the server does not answer the cancel, leaves no file either.
#[test]
fn a_second_ctrl_c_leaves_at_once() {
    let dir = Dir::new("twice");
    let database = Database::Sqlite;
    database.create_slow_view(&dir, "slow");
    database.create_slow_view(&dir, "slower");
    let args = ["--table", "slow", "slower", "--split-rows", "5"];
    let child = database
        .exporting(&dir, &args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while !dir.0.join("out").exists() || dir.list("out").len() < 2 {
        assert!(started.elapsed() < Duration::from_secs(30));
        sleep(Duration::from_millis(20));
    }
    for _ in 0..2 {
        // SAFETY: kill only sends a signal to the child this test started.
        unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
        sleep(Duration::from_millis(5));
    }
    let ran = finish(child);
    assert_eq!(ran.code, Some(130), "{}", ran.stderr);
    let left = match dir.0.join("out").exists() {
        true => dir.list("out"),
        false => Vec::new(),
    };
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_lost_connection_stops_the_export() {
    let dir = Dir::new("lost");
    let database = Database::Postgres;
    let (table, slow, later) = (name("lost_a"), name("lost_slow"), name("lost_b"));
    database.create(&dir, &table, 3);
    database.create(&dir, &later, 3);
    database.create_slow_view(&dir, &slow);
    let child = database
        .exporting(&dir, &["--table", &table, &slow, &later, "--jobs", "1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let kill = format!(
        "select count(pg_terminate_backend(pid)) from pg_stat_activity where state = 'active' \
         and pid <> pg_backend_pid() and query like '%{slow}%'"
    );
    let started = Instant::now();
    while database.sql(&dir, &kill) != "count\n1\n" {
        assert!(started.elapsed() < Duration::from_secs(30));
        sleep(Duration::from_millis(50));
    }
    let ran = finish(child);
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert!(
        ran.stderr
            .ends_with("Export stopped; 1 of 3 tables exported.\n"),
        "{}",
        ran.stderr
    );
    assert_eq!(dir.list("out"), [format!("{table}.csv")]);
    database.drop(&dir, "view", &[&slow]);
    database.drop(&dir, "table", &[&table, &later]);
}

#[test]
fn a_server_that_takes_two_connections_gets_two() {
    let dir = Dir::new("few");
    let database = Database::Postgres;
    let role = name("few");
    let tables: Vec<String> = (0..6).map(|n| name(&format!("few_{n}"))).collect();
    for table in &tables {
        database.sql(
            &dir,
            &format!("create table {table} as select generate_series(1, 200000) as n"),
        );
    }
    let all = tables.join(", ");
    database.sql(
        &dir,
        &format!(
            "create role {role} login password 'qd_test' connection limit 2; \
             grant select on {all} to {role}"
        ),
    );
    let (url, _) = database.url_and_password(&dir);
    let mut url = url::Url::parse(&url).unwrap();
    url.set_username(&role).unwrap();
    let out = dir.path("out");
    let mut args = vec!["export", "--url", url.as_str(), "--dir", &out, "--table"];
    args.extend(tables.iter().map(String::as_str));
    let ran = run(qd(&dir, &args).env("QD_PASSWORD", "qd_test"));
    database.sql(&dir, &format!("drop table {all}; drop role {role}"));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        ran.stderr.contains(" of 4 connections opened: ")
            && ran.stderr.contains("too many connections for role"),
        "{}",
        ran.stderr
    );
    assert_eq!(dir.list("out").len(), 6);
}

#[test]
fn two_hundred_tables() {
    for database in [Database::Postgres, Database::Sqlite] {
        let dir = Dir::new("many");
        let schema = match database {
            Database::Sqlite => "main".to_owned(),
            _ => name("many"),
        };
        let mut script = match database {
            Database::Sqlite => String::new(),
            _ => format!("create schema {schema};\n"),
        };
        for n in 0..200 {
            script.push_str(&format!(
                "create table {schema}.t{n} as select {n} as n, 'x' as x;\n"
            ));
        }
        database.sql(&dir, &script);
        let args = ["--schema", &schema, "--jobs", "16", "--gzip", "--no-header"];
        let ran = database.export(&dir, &args);
        assert_eq!(ran.code, Some(0), "{database:?}: {}", ran.stderr);
        assert!(ran.stderr.contains("Exported 200 tables to "));
        assert_eq!(dir.list("out").len(), 200);
        assert_eq!(dir.gunzip("out/t137.csv.gz"), "137,x\n");
        if database != Database::Sqlite {
            database.sql(&dir, &format!("drop schema {schema} cascade"));
        }
    }
}

#[test]
fn wrong_flags_are_told_before_connecting() {
    let dir = Dir::new("usage");
    let nowhere = "postgres://nobody@127.0.0.1:1/none";
    fs::write(dir.0.join("file"), "").unwrap();
    let (out, deep, file) = (dir.path("out"), dir.path("no/deeper"), dir.path("file"));
    let table = ["--table", "t", "--dir", &out];
    let with = |more: &[&'static str]| {
        let mut args = table.to_vec();
        args.extend_from_slice(more);
        args
    };
    for (args, message) in [
        (vec!["--dir", &out], "--table"),
        (vec!["--table", "t"], "--dir"),
        (with(&["--schema", "s"]), "cannot be used with"),
        (with(&["--jobs", "0"]), "1..=16"),
        (with(&["--jobs", "17"]), "1..=16"),
        (with(&["--format", "table"]), "invalid value 'table'"),
        (with(&["--split-rows", "0"]), "invalid value '0'"),
        (with(&["--bom", "--format", "json"]), "--bom applies to"),
        (with(&["--insert-rows", "5"]), "--insert-rows applies to"),
        (
            vec!["--table", "a.b.c", "--dir", &out],
            "cannot read --table",
        ),
        (
            vec!["--schema", "a.b", "--dir", &out],
            "cannot read --schema",
        ),
        (vec!["--table", "t", "--dir", &deep], "there is no folder"),
        (
            vec!["--table", "t", "--dir", &file],
            "is a file, not a folder",
        ),
    ] {
        let mut all = vec!["export", "--url", nowhere];
        all.extend_from_slice(&args);
        let ran = run(&mut qd(&dir, &all));
        assert_eq!(ran.code, Some(2), "{args:?}: {}", ran.stderr);
        assert!(ran.stderr.contains(message), "{args:?}: {}", ran.stderr);
    }
    let mut all = vec!["export", "--url", nowhere];
    all.extend(table);
    let ran = run(&mut qd(&dir, &all));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert!(!dir.0.join("out").exists());
}

/// A table that is not there stops the export before it makes a file or the folder.
#[test]
fn a_table_that_is_not_there() {
    for database in DATABASES {
        let dir = Dir::new("gone");
        let table = name("here");
        database.create(&dir, &table, 1);
        let ran = database.export(&dir, &["--table", &table, "qd_nowhere"]);
        assert_eq!(ran.code, Some(1), "{database:?}: {}", ran.stderr);
        assert!(
            ran.stderr.starts_with("error: no table or view "),
            "{database:?}: {}",
            ran.stderr
        );
        assert!(!dir.0.join("out").exists(), "{database:?}");
        database.drop(&dir, "table", &[&table]);
    }
}

#[test]
fn compressed_output_of_one_statement() {
    let dir = Dir::new("one");
    let database = Database::Sqlite;
    database.create(&dir, "a", 5);
    let plain = database.sql(&dir, "select * from a");
    let (gz, csv) = (dir.path("x.csv.gz"), dir.path("y.csv"));
    let ran = database.run(&dir, &["-e", "select * from a", "-o", &gz]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(!ran.stderr.contains("Wrote"), "{}", ran.stderr);
    assert_eq!(dir.gunzip("x.csv.gz"), plain);
    let args = ["-e", "select * from a; select 1 as n", "-o", &csv, "--gzip"];
    let ran = database.run(&dir, &args);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        ran.stderr.ends_with(&format!("Wrote {csv}.gz\n")),
        "{}",
        ran.stderr
    );
    assert_eq!(dir.gunzip("y.csv.gz"), format!("{plain}n\n1\n"));
    assert!(!dir.0.join("y.csv").exists());

    let split = dir.path("z.csv");
    let args = [
        "-e",
        "select * from a; select 1 as n",
        "-o",
        &split,
        "--bom",
    ];
    let mut args = args.to_vec();
    args.extend(["--split-rows", "3"]);
    let ran = database.run(&dir, &args);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    for (file, head) in [
        ("z-001.csv", "id,note"),
        ("z-002.csv", "id,note"),
        ("z-003.csv", "n"),
    ] {
        let text = dir.read(file);
        assert!(
            text.starts_with(&format!("\u{feff}{head}\n")),
            "{file}: {text}"
        );
    }
    // A statement that fails leaves none of them.
    let fails = dir.path("f.csv");
    let args = ["-e", "select * from a; select * from nope", "-o", &fails];
    let mut args = args.to_vec();
    args.extend(["--split-rows", "3", "--gzip"]);
    assert_eq!(database.run(&dir, &args).code, Some(1));
    let left = dir.list("");
    assert!(
        !left
            .iter()
            .any(|name| name.contains("f-") || name.contains("f.csv")),
        "{left:?}"
    );
}
