//! `qd format` with the real binary. No database: the
//! command never connects.

use std::env;
use std::fs;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A folder of its own for each test, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("qd-format-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, file: &str) -> PathBuf {
        self.0.join(file)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// No terminal (`setsid`), no `QD_PASSWORD`; connections in `config`, which need not exist.
fn qd(config: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
    command
        .args(args)
        .env("QD_CONFIG_DIR", config)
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

struct Ran {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: String,
}

impl Ran {
    fn text(&self) -> &str {
        std::str::from_utf8(&self.stdout).expect("UTF-8 stdout")
    }
}

fn run(command: &mut Command) -> Ran {
    run_with(command, None)
}

fn run_with(command: &mut Command, stdin: Option<&[u8]>) -> Ran {
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run qd");
    if let Some(bytes) = stdin {
        child.stdin.take().unwrap().write_all(bytes).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    Ran {
        code: output.status.code(),
        stdout: output.stdout,
        stderr: String::from_utf8(output.stderr).expect("UTF-8 stderr"),
    }
}

const SCRIPT: &str = "select a, count(*) from t where b = 1 group by a;\n\
                      -- the next one\n\
                      update t set a = 2 where id in (select id from u)";

const FORMATTED: &str = "SELECT a, count(*)\nFROM t\nWHERE b = 1\nGROUP BY a;\n\
                         -- the next one\n\
                         UPDATE t\nSET a = 2\nWHERE id IN (SELECT id FROM u)";

#[test]
fn a_file_and_standard_input_are_formatted() {
    let dir = TempDir::new("file");
    let file = dir.path("a.sql");
    fs::write(&file, SCRIPT).unwrap();
    let file = file.to_str().unwrap();

    let ran = run(&mut qd(
        &dir.0,
        &["format", "-f", file, "--dialect", "postgres"],
    ));
    assert_eq!(
        (ran.code, ran.text(), ran.stderr.as_str()),
        (Some(0), FORMATTED, "")
    );

    for args in [
        &["format", "--dialect", "postgres"][..],
        &["format", "--dialect", "postgres", "-f", "-"],
    ] {
        let ran = run_with(&mut qd(&dir.0, args), Some(SCRIPT.as_bytes()));
        assert_eq!(
            (ran.code, ran.text(), ran.stderr.as_str()),
            (Some(0), FORMATTED, ""),
            "{args:?}"
        );
    }
}

#[test]
fn the_byte_order_mark_and_line_endings_stay() {
    let dir = TempDir::new("bom");
    let text = format!("\u{feff}{}", SCRIPT.replace('\n', "\r\n"));
    let ran = run_with(
        &mut qd(&dir.0, &["format", "--dialect", "postgres"]),
        Some(text.as_bytes()),
    );
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(
        ran.text(),
        format!("\u{feff}{}", FORMATTED.replace('\n', "\r\n"))
    );
}

/// `data` is a PostgreSQL keyword only; `div` is reserved in MySQL only.
const DIALECT_SAMPLE: &str = "select data, 7 div 2\nfrom t";

fn formatted_as(dir: &Path, args: &[&str]) -> Ran {
    let mut all = vec!["format"];
    all.extend_from_slice(args);
    run_with(&mut qd(dir, &all), Some(DIALECT_SAMPLE.as_bytes()))
}

#[test]
fn the_dialect_comes_from_the_url_without_connecting() {
    let dir = TempDir::new("url");
    let postgres = formatted_as(&dir.0, &["--dialect", "postgres"]);
    let mysql = formatted_as(&dir.0, &["--dialect", "mysql"]);
    let sqlite = formatted_as(&dir.0, &["--dialect", "sqlite"]);
    assert_eq!(postgres.text(), "SELECT DATA, 7 div 2\nFROM t");
    assert_eq!(mysql.text(), "SELECT data, 7 DIV 2\nFROM t");
    assert_eq!(sqlite.text(), "SELECT data, 7 div 2\nFROM t");
    assert_eq!(
        formatted_as(&dir.0, &["--dialect", "mariadb"]).stdout,
        mysql.stdout
    );

    // Nothing listens on port 1: a connection would fail with exit code 3.
    for (url, expected) in [
        ("mysql://qd@127.0.0.1:1/db", &mysql),
        ("mariadb://qd@127.0.0.1:1/db", &mysql),
        ("postgres://qd@127.0.0.1:1/db", &postgres),
        ("sqlite:///nowhere/at/all.db", &sqlite),
    ] {
        let ran = formatted_as(&dir.0, &["--url", url]);
        assert_eq!(
            (ran.code, &ran.stdout, ran.stderr.as_str()),
            (Some(0), &expected.stdout, ""),
            "{url}"
        );
    }

    let ran = formatted_as(&dir.0, &["--url", "mysql://qd:secret@127.0.0.1:1/db"]);
    assert_eq!(ran.code, Some(0));
    assert!(
        ran.stderr.starts_with("warning: the password in --url"),
        "{}",
        ran.stderr
    );

    let ran = formatted_as(
        &dir.0,
        &[
            "--url",
            "mysql://qd@127.0.0.1:1/db",
            "--dialect",
            "postgres",
        ],
    );
    assert_eq!(ran.stdout, postgres.stdout, "--dialect wins");
}

#[test]
fn the_dialect_comes_from_a_saved_connection_without_connecting() {
    let dir = TempDir::new("conn");
    let added = run(&mut qd(
        &dir.0,
        &[
            "conn",
            "add",
            "far-mysql",
            "--url",
            "mysql://qd@127.0.0.1:1/db",
            "--no-test",
        ],
    ));
    assert_eq!(added.code, Some(0), "{}", added.stderr);
    let ran = formatted_as(&dir.0, &["--conn", "FAR-mysql"]);
    assert_eq!(
        (ran.code, ran.text(), ran.stderr.as_str()),
        (Some(0), "SELECT data, 7 DIV 2\nFROM t", "")
    );
    let ran = formatted_as(&dir.0, &["--conn", "nope"]);
    assert_eq!(ran.code, Some(2));
    assert!(ran.stderr.contains("see `qd conn list`"), "{}", ran.stderr);
    assert!(ran.stdout.is_empty());
}

#[test]
fn a_statement_that_would_change_is_printed_as_it_was() {
    let dir = TempDir::new("kept");
    let file = dir.path("kept.sql");
    // On a line of its own, `delimiter x` would be the client command, not a statement.
    fs::write(
        &file,
        "select 1;\n\nselect a,b from t; delimiter x;\nselect 2",
    )
    .unwrap();
    let file = file.to_str().unwrap();
    let ran = run(&mut qd(
        &dir.0,
        &["format", "--dialect", "mysql", "-f", file],
    ));
    assert_eq!(ran.code, Some(0));
    assert_eq!(
        ran.text(),
        "SELECT 1;\n\nSELECT a, b\nFROM t; delimiter x;\nSELECT 2"
    );
    assert_eq!(
        ran.stderr,
        format!("warning: {file}:3: statement left as is; formatting would change its tokens\n")
    );
}

#[test]
fn usage_errors() {
    let dir = TempDir::new("usage");
    let ran = run_with(&mut qd(&dir.0, &["format"]), Some(b"select 1"));
    assert_eq!(ran.code, Some(2));
    assert_eq!(
        ran.stderr,
        "error: give --dialect postgres|mysql|sqlite|sqlserver, or --conn or --url to take it from\n"
    );

    let ran = run_with(
        &mut qd(&dir.0, &["format", "--dialect", "sqlite"]),
        Some(b"select '\xff'"),
    );
    assert_eq!(ran.code, Some(2));
    assert!(
        ran.stderr.contains("<stdin> is not UTF-8"),
        "{}",
        ran.stderr
    );
    assert!(ran.stdout.is_empty());

    let missing = dir.path("missing.sql");
    let ran = run(&mut qd(
        &dir.0,
        &[
            "format",
            "--dialect",
            "sqlite",
            "-f",
            missing.to_str().unwrap(),
        ],
    ));
    assert_eq!(ran.code, Some(2));
    assert!(ran.stderr.contains("cannot read"), "{}", ran.stderr);

    for args in [
        &["format", "--dialect", "oracle"][..],
        &["format", "--url", "postgres://h/db", "--conn", "a"],
        &[
            "--url",
            "postgres://h/db",
            "format",
            "--dialect",
            "postgres",
        ],
    ] {
        let ran = run_with(&mut qd(&dir.0, args), Some(b"select 1"));
        assert_eq!(ran.code, Some(2), "{args:?}: {}", ran.stderr);
        assert!(ran.stdout.is_empty());
    }
}

#[test]
fn a_closed_pipe_ends_quietly() {
    let dir = TempDir::new("pipe");
    let mut child = qd(&dir.0, &["format", "--dialect", "postgres"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    child
        .stdin
        .take()
        .unwrap()
        .write_all("select a, b from t;\n".repeat(20_000).as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(141));
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
}
