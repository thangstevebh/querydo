//! Safety in `qd`: the question before dangerous statements, `--read-only`, saved connections with
//! an environment, and `--single-transaction`. The real binary runs against PostgreSQL 18 and MySQL
//! 8.4 of `docker/compose.yml` and a SQLite file (Safety).
//!
//! Runs that must not ask have no terminal (`setsid`). The question is answered on a
//! pseudo-terminal of the test's own, which `qd` opens as `/dev/tty`.

mod common;

use std::env;
use std::fs::{self, File};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use common::{LIMIT, Ran, answer, finish, run};
use percent_encoding::percent_decode_str;

const QUESTION_END: &str = "Run anyway? [y/N] ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Db {
    Postgres,
    MySql,
    Sqlite,
}

const DBS: [Db; 3] = [Db::Postgres, Db::MySql, Db::Sqlite];

impl Db {
    fn name(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::MySql => "mysql",
            Self::Sqlite => "sqlite",
        }
    }
}

/// The URL without its password, and the password: runs pass it in `QD_PASSWORD`.
fn server(var: &str, default: &str) -> (String, Option<String>) {
    let url = env::var(var).unwrap_or_else(|_| default.to_owned());
    let mut parsed = url::Url::parse(&url).expect("the test URL is not a URL");
    let password = percent_decode_str(parsed.password().unwrap_or(""))
        .decode_utf8()
        .unwrap()
        .into_owned();
    parsed.set_password(None).unwrap();
    (parsed.to_string(), Some(password))
}

/// A table of its own in one database, with a column `n`, and a folder for
/// `connections.toml` and the SQLite file. Both go when dropped.
struct Fixture {
    url: String,
    password: Option<String>,
    table: String,
    dir: PathBuf,
}

impl Fixture {
    fn new(db: Db, name: &str) -> Self {
        let id = std::process::id();
        let dir = env::temp_dir().join(format!("qd-safety-test-{id}-{}-{name}", db.name()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (url, password) = match db {
            Db::Postgres => server(
                "QD_TEST_POSTGRES_URL",
                "postgres://qd:qd_test@127.0.0.1:55432/qd_test",
            ),
            Db::MySql => server(
                "QD_TEST_MYSQL_URL",
                "mysql://qd:qd_test@127.0.0.1:53306/qd_test",
            ),
            Db::Sqlite => {
                let file = dir.join("test.db");
                File::create(&file).unwrap();
                (format!("sqlite://{}", file.display()), None)
            }
        };
        let fixture = Self {
            url,
            password,
            table: format!("qd_safety_{name}_{id}"),
            dir,
        };
        fixture.sql(&format!(
            "drop table if exists {t}; create table {t} (n int)",
            t = fixture.table
        ));
        fixture
    }

    /// `qd` with the connections in the folder and the password in `QD_PASSWORD`, without a
    /// terminal of its own yet.
    fn bare(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
        command
            .args(args)
            .env("QD_CONFIG_DIR", &self.dir)
            .stdin(Stdio::null());
        match &self.password {
            Some(password) => command.env("QD_PASSWORD", password),
            None => command.env_remove("QD_PASSWORD"),
        };
        command
    }

    /// `qd --url …` with no terminal.
    fn qd(&self, args: &[&str]) -> Command {
        no_terminal(self.on_url(args))
    }

    /// `qd --url …`, for [`answer`].
    fn on_url(&self, args: &[&str]) -> Command {
        let mut command = self.bare(&["--url", &self.url]);
        command.args(args);
        command
    }

    /// `qd` without `--url`, with no terminal.
    fn qd_saved(&self, args: &[&str]) -> Command {
        no_terminal(self.bare(args))
    }

    fn sql(&self, text: &str) {
        let ran = run(&mut self.qd(&["--yes", "-e", text]));
        assert_eq!(ran.code, Some(0), "{text}: {}", ran.stderr);
    }

    fn insert(&self, values: &[i32]) {
        for n in values {
            self.sql(&format!("insert into {} values ({n})", self.table));
        }
    }

    fn count(&self) -> i64 {
        let query = format!("select count(*) as n from {}", self.table);
        let ran = run(&mut self.qd(&["--format", "csv", "-e", &query]));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        ran.stdout
            .strip_prefix("n\n")
            .and_then(|rest| rest.trim_end().parse().ok())
            .unwrap_or_else(|| panic!("not a count: {:?}", ran.stdout))
    }

    /// Adds a saved connection to this database, without trying it and without a password: later
    /// runs take it from `QD_PASSWORD`, so no keychain is needed (Linux has none).
    fn add(&self, name: &str, flags: &[&str]) -> Ran {
        let mut args = vec!["conn", "add", name, "--url", &self.url, "--no-test"];
        args.extend_from_slice(flags);
        let mut command = self.qd_saved(&args);
        command.env_remove("QD_PASSWORD");
        run(&mut command)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = run(&mut self.qd(&[
            "--yes",
            "-e",
            &format!("drop table if exists {}", self.table),
        ]));
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn no_terminal(mut command: Command) -> Command {
    // SAFETY: setsid is async-signal-safe and touches nothing shared with the parent.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    command
}

#[test]
fn without_a_terminal_nothing_of_the_script_runs() {
    for db in DBS {
        let fixture = Fixture::new(db, "noterminal");
        let t = &fixture.table;
        fixture.insert(&[1, 2]);
        let script = format!("insert into {t} values (3);\ndelete from {t};\ndrop table {t}");
        let ran = run(&mut fixture.qd(&["-e", &script]));
        assert_eq!(ran.code, Some(1), "{db:?}: {}", ran.stderr);
        assert_eq!(ran.stdout, "", "{db:?}");
        let url = fixture.url.trim_end_matches('/');
        assert_eq!(
            ran.stderr,
            format!(
                "error: the script has 2 dangerous statements and runs on {url}; nothing ran\n\
                 \x20 line 2  DELETE without WHERE  delete from {t}\n\
                 \x20 line 3  DROP TABLE            drop table {t}\n\
                 hint: run qd from a terminal to answer, or add --yes to run them without asking\n"
            ),
            "{db:?}"
        );
        assert_eq!(fixture.count(), 2, "{db:?}: the insert before them ran");
    }
}

#[test]
fn yes_runs_without_asking() {
    for db in DBS {
        let fixture = Fixture::new(db, "yes");
        fixture.insert(&[1, 2]);
        let script = format!("delete from {}", fixture.table);
        let ran = run(&mut fixture.qd(&["--yes", "-e", &script]));
        assert_eq!(ran.code, Some(0), "{db:?}: {}", ran.stderr);
        assert!(
            ran.stderr.starts_with("DELETE 2 ("),
            "{db:?}: {}",
            ran.stderr
        );
        assert_eq!(fixture.count(), 0, "{db:?}");
    }
}

#[test]
fn statements_that_are_not_dangerous_do_not_ask() {
    for db in DBS {
        let fixture = Fixture::new(db, "safe");
        fixture.insert(&[1, 2]);
        let t = &fixture.table;
        let script = format!("update {t} set n = 5 where n = 1; delete from {t} where n = 2");
        let ran = run(&mut fixture.qd(&["-e", &script]));
        assert_eq!(ran.code, Some(0), "{db:?}: {}", ran.stderr);
        assert_eq!(fixture.count(), 1, "{db:?}");
    }
}

#[test]
fn y_on_the_terminal_runs_the_script() {
    let fixture = Fixture::new(Db::Sqlite, "answery");
    let t = &fixture.table;
    fixture.insert(&[1, 2]);
    let long = format!("update {t} set n = 7 -- {}", "x".repeat(80));
    let script = format!("insert into {t} values (3);\ndelete from {t};\n\n{long}");
    let asked = answer(fixture.on_url(&["-e", &script]), QUESTION_END, b"y\n");
    assert_eq!(asked.ran.code, Some(0), "{}", asked.ran.stderr);
    let url = fixture.url.trim_end_matches('/');
    let cut: String = long.chars().take(59).collect();
    assert_eq!(
        asked.terminal,
        format!(
            "The script has 2 dangerous statements and runs on {url}. Nothing has run yet.\n\
             \x20 line 2  DELETE without WHERE  delete from {t}\n\
             \x20 line 4  UPDATE without WHERE  {cut}…\n\
             {QUESTION_END}y\n"
        )
    );
    assert!(
        asked.ran.stderr.starts_with("INSERT 1 ("),
        "{}",
        asked.ran.stderr
    );
    assert_eq!(fixture.count(), 0);
}

#[test]
fn n_or_enter_on_the_terminal_runs_nothing() {
    for keys in [&b"n\n"[..], b"\n", b"no\n", b"yy\n"] {
        let fixture = Fixture::new(Db::Sqlite, "answern");
        let t = &fixture.table;
        fixture.insert(&[1, 2]);
        let script = format!("insert into {t} values (3);\ndelete from {t}");
        let asked = answer(fixture.on_url(&["-e", &script]), QUESTION_END, keys);
        let keys = String::from_utf8_lossy(keys);
        assert_eq!(asked.ran.code, Some(1), "{keys:?}: {}", asked.ran.stderr);
        assert_eq!(asked.ran.stderr, "Nothing ran.\n", "{keys:?}");
        assert_eq!(fixture.count(), 2, "{keys:?}");
    }
}

#[test]
fn ctrl_c_at_the_question_runs_nothing() {
    let fixture = Fixture::new(Db::Sqlite, "answerctrlc");
    let t = &fixture.table;
    fixture.insert(&[1, 2]);
    let script = format!("insert into {t} values (3);\ndelete from {t}");
    let asked = answer(fixture.on_url(&["-e", &script]), QUESTION_END, b"\x03");
    assert_eq!(asked.ran.code, Some(130), "{}", asked.ran.stderr);
    assert_eq!(asked.ran.stderr, "cancelled\n");
    assert_eq!(fixture.count(), 2);
}

/// `qd < script.sql` reads the script from stdin and the answer from the terminal.
#[test]
fn a_script_on_stdin_still_asks_on_the_terminal() {
    for db in DBS {
        let fixture = Fixture::new(db, "stdin");
        let t = &fixture.table;
        fixture.insert(&[1, 2]);
        let script = fixture.dir.join("script.sql");
        fs::write(&script, format!("delete from {t};\n")).unwrap();
        let mut command = fixture.on_url(&[]);
        command.stdin(File::open(&script).unwrap());
        let asked = answer(command, QUESTION_END, b"y\n");
        assert_eq!(asked.ran.code, Some(0), "{db:?}: {}", asked.ran.stderr);
        assert!(
            asked.terminal.contains("line 1  DELETE without WHERE"),
            "{db:?}: {}",
            asked.terminal
        );
        assert_eq!(fixture.count(), 0, "{db:?}");
    }
}

#[test]
fn read_only_runs_only_statements_that_read() {
    for db in DBS {
        let fixture = Fixture::new(db, "readonly");
        let t = &fixture.table;
        fixture.insert(&[1]);
        let query = format!("select n from {t}");
        let ran = run(&mut fixture.qd(&["--read-only", "--format", "csv", "-e", &query]));
        assert_eq!(ran.code, Some(0), "{db:?}: {}", ran.stderr);
        assert_eq!(ran.stdout, "n\n1\n", "{db:?}");

        let script = format!("select 1;\ninsert into {t} values (2)");
        let ran = run(&mut fixture.qd(&["--read-only", "-e", &script]));
        assert_eq!(ran.code, Some(1), "{db:?}: {}", ran.stderr);
        assert_eq!(
            ran.stderr,
            "error: read-only connection: querydo runs only statements that read; line 2 is \
             an INSERT, so nothing was sent to the server\n",
            "{db:?}"
        );
        assert_eq!(ran.stdout, "", "{db:?}: the select before it was sent");

        // A dangerous statement is refused, not asked about, and --yes does not let it through.
        for flags in [&["--read-only"][..], &["--read-only", "--yes"]] {
            let delete = format!("delete from {t}");
            let mut args = flags.to_vec();
            args.extend(["-e", &delete]);
            let ran = run(&mut fixture.qd(&args));
            assert_eq!(ran.code, Some(1), "{db:?} {flags:?}: {}", ran.stderr);
            assert!(ran.stderr.contains("read-only"), "{db:?}: {}", ran.stderr);
        }
        assert_eq!(fixture.count(), 1, "{db:?}");
    }
}

#[test]
fn a_saved_connection_brings_its_flag_and_environment() {
    for db in DBS {
        let fixture = Fixture::new(db, "saved");
        let t = &fixture.table;
        let insert = format!("insert into {t} values (1)");
        let delete = format!("delete from {t}");

        assert_eq!(fixture.add("plain", &[]).code, Some(0));
        assert_eq!(fixture.add("flagged", &["--read-only"]).code, Some(0));
        assert_eq!(fixture.add("prod", &["--env", "production"]).code, Some(0));
        let ran = fixture.add("prod-writes", &["--env", "Production", "--no-read-only"]);
        assert_eq!(ran.code, Some(0), "{db:?}: {}", ran.stderr);
        assert_eq!(fixture.add("dev", &["--env", "development"]).code, Some(0));

        for name in ["flagged", "prod"] {
            let ran = run(&mut fixture.qd_saved(&["--conn", name, "-e", &insert]));
            assert_eq!(ran.code, Some(1), "{db:?} {name}: {}", ran.stderr);
            assert!(ran.stderr.contains("read-only"), "{db:?}: {}", ran.stderr);
        }
        let ran = run(&mut fixture.qd_saved(&["--conn", "plain", "--read-only", "-e", &insert]));
        assert_eq!(ran.code, Some(1), "{db:?}: {}", ran.stderr);
        assert_eq!(fixture.count(), 0, "{db:?}");

        // Production commits by hand in the app; qd commits each statement.
        let ran = run(&mut fixture.qd_saved(&["--conn", "prod-writes", "-e", &insert]));
        assert_eq!(ran.code, Some(0), "{db:?}: {}", ran.stderr);
        assert_eq!(fixture.count(), 1, "{db:?}");

        for name in ["plain", "prod-writes", "dev"] {
            let ran = run(&mut fixture.qd_saved(&["--conn", name, "-e", &delete]));
            assert_eq!(ran.code, Some(1), "{db:?} {name}: {}", ran.stderr);
            assert!(
                ran.stderr.starts_with(&format!(
                    "error: the script has 1 dangerous statement and runs on {name}; nothing ran\n"
                )),
                "{db:?}: {}",
                ran.stderr
            );
        }
        assert_eq!(fixture.count(), 1, "{db:?}");
    }
}

#[test]
fn an_environment_that_does_not_confirm_runs_without_asking() {
    for db in DBS {
        let fixture = Fixture::new(db, "noconfirm");
        fs::write(
            fixture.dir.join("connections.toml"),
            r#"version = 1

[[environments]]
id = "6f1c2d3e-4b5a-4c6d-8e7f-901a2b3c4d5e"
name = "Scratch"
label = "Tmp"
color = "gray"
confirm = false
read_only = false
manual_commit = false
idle_close = "2m"
idle_rollback = "2m"
"#,
        )
        .unwrap();
        let ran = fixture.add("scratch", &["--env", "scratch"]);
        assert_eq!(ran.code, Some(0), "{db:?}: {}", ran.stderr);
        fixture.insert(&[1, 2]);
        let delete = format!("delete from {}", fixture.table);
        let ran = run(&mut fixture.qd_saved(&["--conn", "scratch", "-e", &delete]));
        assert_eq!(ran.code, Some(0), "{db:?}: {}", ran.stderr);
        assert_eq!(fixture.count(), 0, "{db:?}");
    }
}

#[test]
fn single_transaction_commits_once_at_the_end() {
    for db in DBS {
        let fixture = Fixture::new(db, "onecommit");
        let t = &fixture.table;
        let script = format!("insert into {t} values (1);\ninsert into {t} values (2)");
        let ran = run(&mut fixture.qd(&["--single-transaction", "-e", &script]));
        assert_eq!(ran.code, Some(0), "{db:?}: {}", ran.stderr);
        let lines: Vec<&str> = ran.stderr.lines().collect();
        assert_eq!(lines.len(), 3, "{db:?}: {}", ran.stderr);
        assert!(lines[2].starts_with("COMMIT ("), "{db:?}: {}", ran.stderr);
        assert_eq!(fixture.count(), 2, "{db:?}");
    }
}

#[test]
fn single_transaction_rolls_back_when_a_statement_fails() {
    for db in DBS {
        let fixture = Fixture::new(db, "rollback");
        let t = &fixture.table;
        fixture.insert(&[1, 2]);
        let script = format!(
            "delete from {t};\ninsert into {t} values (3);\ninsert into qd_safety_missing values (1)"
        );
        let ran = run(&mut fixture.qd(&["--single-transaction", "--yes", "-e", &script]));
        assert_eq!(ran.code, Some(1), "{db:?}: {}", ran.stderr);
        let last = ran.stderr.lines().last().unwrap_or_default();
        assert!(last.starts_with("ROLLBACK ("), "{db:?}: {}", ran.stderr);
        assert_eq!(fixture.count(), 2, "{db:?}: the delete was kept");

        // Answering no runs nothing, so there is nothing to roll back.
        let ran = run(&mut fixture.qd(&["--single-transaction", "-e", &script]));
        assert_eq!(ran.code, Some(1), "{db:?}: {}", ran.stderr);
        assert!(!ran.stderr.contains("ROLLBACK"), "{db:?}: {}", ran.stderr);
        assert_eq!(fixture.count(), 2, "{db:?}");
    }
}

#[test]
fn single_transaction_refuses_statements_that_end_it() {
    let refused = [
        (
            Db::Postgres,
            "begin",
            "BEGIN at line 2 starts a transaction of its own",
        ),
        (
            Db::Postgres,
            "commit",
            "COMMIT at line 2 ends the transaction",
        ),
        (
            Db::Postgres,
            "vacuum",
            "VACUUM at line 2 cannot run inside a transaction",
        ),
        (
            Db::MySql,
            "start transaction",
            "START at line 2 starts a transaction of its own",
        ),
        (
            Db::MySql,
            "create table qd_safety_never (n int)",
            "CREATE at line 2 commits the transaction before it runs",
        ),
        (
            Db::MySql,
            "truncate table qd_safety_never",
            "TRUNCATE at line 2 commits the transaction before it runs",
        ),
        (
            Db::Sqlite,
            "rollback",
            "ROLLBACK at line 2 ends the transaction",
        ),
        (
            Db::Sqlite,
            "vacuum",
            "VACUUM at line 2 cannot run inside a transaction",
        ),
    ];
    for db in DBS {
        let fixture = Fixture::new(db, "refused");
        let t = &fixture.table;
        for (_, statement, why) in refused.iter().filter(|(on, ..)| *on == db) {
            let script = format!("insert into {t} values (1);\n{statement}");
            let ran = run(&mut fixture.qd(&["--single-transaction", "--yes", "-e", &script]));
            assert_eq!(ran.code, Some(2), "{db:?} {statement}: {}", ran.stderr);
            assert_eq!(
                ran.stderr,
                format!(
                    "error: --single-transaction runs the script in one transaction, but {why}; \
                     take it out, or run without --single-transaction\n"
                ),
                "{db:?}"
            );
            assert_eq!(fixture.count(), 0, "{db:?}");
        }
    }
}

#[test]
fn single_transaction_names_the_line_of_a_file() {
    let fixture = Fixture::new(Db::Sqlite, "file");
    let file = fixture.dir.join("load.sql");
    fs::write(
        &file,
        format!(
            "-- load\ninsert into {} values (1);\n\ncommit;\n",
            fixture.table
        ),
    )
    .unwrap();
    let path = file.to_str().unwrap();
    let ran = run(&mut fixture.qd(&["--single-transaction", "-f", path]));
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert!(
        ran.stderr
            .contains(&format!("but COMMIT at {path}:4 ends the transaction;")),
        "{}",
        ran.stderr
    );
}

#[test]
fn single_transaction_and_continue_on_error_do_not_go_together() {
    let fixture = Fixture::new(Db::Sqlite, "conflict");
    let ran = run(&mut fixture.qd(&[
        "--single-transaction",
        "--continue-on-error",
        "-e",
        "select 1",
    ]));
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert!(ran.stderr.contains("cannot be used with"), "{}", ran.stderr);
}

/// The server drops the session in the middle of the script: the rows of the transaction go with
/// it. The sleep counts too: the server had answered it before the session went.
#[test]
fn single_transaction_lost_connection_exits_3() {
    let fixture = Fixture::new(Db::Postgres, "lost");
    let t = &fixture.table;
    let marker = format!("qd_safety_lost_{}", std::process::id());
    let script = format!("insert into {t} values (1);\nselect pg_sleep(30) as {marker}");
    let child = fixture
        .qd(&["--single-transaction", "-e", &script])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run qd");
    let others =
        format!("from pg_stat_activity where query like '%{marker}%' and pid <> pg_backend_pid()");
    let count = format!("select count(*) as n {others} and state = 'active'");
    let deadline = Instant::now() + LIMIT;
    loop {
        let ran = run(&mut fixture.qd(&["--format", "csv", "-e", &count]));
        if ran.stdout == "n\n1\n" {
            break;
        }
        assert!(Instant::now() < deadline, "the sleep never started");
        thread::sleep(Duration::from_millis(50));
    }
    let kill = format!("select pg_terminate_backend(pid) {others}");
    let ran = run(&mut fixture.qd(&["-e", &kill]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);

    let ran = finish(child);
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert!(
        ran.stderr.contains(
            "error: the connection was lost while a transaction was open; the server rolled back \
             2 statements"
        ),
        "{}",
        ran.stderr
    );
    assert!(!ran.stderr.contains("COMMIT"), "{}", ran.stderr);
    assert_eq!(fixture.count(), 0);
}
