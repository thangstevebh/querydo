//! The real `qd` binary with a SQLite file in a temporary folder.

use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use qd_driver::time_limit::on_this_cpu;

/// Never ends unless interrupted.
const ENDLESS: &str = "with recursive c(x) as (select 1 union all select x + 1 from c)";

/// A folder of its own for each test, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("qd-sqlite-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, file: &str) -> PathBuf {
        self.0.join(file)
    }

    fn entries(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn url(db: &Path) -> String {
    format!("sqlite://{}", db.display())
}

fn qd_at(url: &str, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
    command
        .arg("--url")
        .arg(url)
        .args(args)
        .env_remove("QD_PASSWORD")
        .stdin(Stdio::null());
    command
}

fn qd(db: &Path, args: &[&str]) -> Command {
    qd_at(&url(db), args)
}

struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run(command: &mut Command) -> Ran {
    let output = command.output().expect("run qd");
    Ran {
        code: output.status.code(),
        stdout: String::from_utf8(output.stdout).expect("UTF-8 stdout"),
        stderr: String::from_utf8(output.stderr).expect("UTF-8 stderr"),
    }
}

/// `test.db` in `dir`, made by `qd` with `?mode=rwc` and filled by `sql`.
fn database(dir: &TempDir, sql: &str) -> PathBuf {
    let db = dir.path("test.db");
    let ran = run(&mut qd_at(&format!("{}?mode=rwc", url(&db)), &["-e", sql]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    db
}

/// Kills `qd` when a test fails midway, so no process outlives the test holding a pipe.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_exit(child: &mut Child, limit: Duration) -> (ExitStatus, Duration) {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return (status, start.elapsed());
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            panic!("qd did not exit within {limit:?}");
        }
        sleep(Duration::from_millis(5));
    }
}

fn first_line(from: impl std::io::Read) -> String {
    let mut line = String::new();
    BufReader::new(from).read_line(&mut line).unwrap();
    line
}

const ITEMS: &str = "create table items(id integer primary key, name text, amount numeric, \
    data blob); insert into items values (1, 'a b', 12.5, x'00ff'), (2, null, 3, null)";

#[test]
fn every_format_on_stdout() {
    let dir = TempDir::new("formats");
    let db = database(&dir, ITEMS);
    let expected = [
        (
            "table",
            " id | name | amount |  data  \n\
             ----+------+--------+--------\n\
             \x20 1 | a b  |   12.5 | \\x00ff\n\
             \x20 2 | NULL |      3 | NULL\n",
        ),
        (
            "tsv",
            "id\tname\tamount\tdata\n1\ta b\t12.5\t\\\\x00ff\n2\t\\N\t3\t\\N\n",
        ),
        ("csv", "id,name,amount,data\n1,a b,12.5,\\x00ff\n2,,3,\n"),
        (
            "json",
            "[\n{\"id\":1,\"name\":\"a b\",\"amount\":12.5,\"data\":\"\\\\x00ff\"},\n\
             {\"id\":2,\"name\":null,\"amount\":3,\"data\":null}\n]\n",
        ),
        (
            "jsonl",
            "{\"id\":1,\"name\":\"a b\",\"amount\":12.5,\"data\":\"\\\\x00ff\"}\n\
             {\"id\":2,\"name\":null,\"amount\":3,\"data\":null}\n",
        ),
    ];
    for (format, stdout) in expected {
        let ran = run(&mut qd(
            &db,
            &["--format", format, "-e", "select * from items order by id"],
        ));
        assert_eq!(ran.code, Some(0), "{format}: {}", ran.stderr);
        assert_eq!(ran.stdout, stdout, "{format}");
        assert!(
            ran.stderr.starts_with("(2 rows, "),
            "{format}: {}",
            ran.stderr
        );
    }
}

#[test]
fn commands_show_their_tag() {
    let dir = TempDir::new("tags");
    let db = database(&dir, "create table t(x)");
    let ran = run(&mut qd(
        &db,
        &[
            "-e",
            "insert into t values (1), (2); delete from t where x = 1",
        ],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let lines: Vec<_> = ran.stderr.lines().collect();
    assert!(
        matches!(
            lines.as_slice(),
            [insert, delete] if insert.starts_with("INSERT 2 (") && delete.starts_with("DELETE 1 (")
        ),
        "{}",
        ran.stderr
    );
}

#[test]
fn errors_name_the_file_and_the_line() {
    let dir = TempDir::new("lines");
    let db = database(&dir, "create table u(x)");
    let script = dir.path("script.sql");
    fs::write(&script, "select 1 as a;\n\nselect x,\n  nope from u;\n").unwrap();
    let ran = run(&mut qd(&db, &["-f", script.to_str().unwrap()]));
    assert_eq!(ran.code, Some(1));
    assert_eq!(ran.stdout, "a\n1\n");
    let expected = format!(
        "{}:4: error: no such column: nope (1)\n\
         LINE 4:   nope from u;\n\
         \x20         ^\n",
        script.display()
    );
    assert!(ran.stderr.contains(&expected), "{}", ran.stderr);
}

#[test]
fn a_failed_script_leaves_the_old_file_alone() {
    let dir = TempDir::new("old");
    let db = database(&dir, "create table t(x)");
    let path = dir.path("out.csv");
    fs::write(&path, "old").unwrap();
    let out = path.to_str().unwrap();
    let sql = "select 1 as a; select * from nope; select 2 as b";
    let ran = run(&mut qd(&db, &["-e", sql, "-o", out]));
    assert_eq!(ran.code, Some(1));
    assert!(
        ran.stderr.contains("error: no such table: nope (1)\n"),
        "{}",
        ran.stderr
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "old");
    assert_eq!(dir.entries(), ["out.csv", "test.db"]);

    let ran = run(&mut qd(&db, &["-e", "select 1 as a", "-o", out]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(fs::read_to_string(&path).unwrap(), "a\n1\n");
    assert_eq!(dir.entries(), ["out.csv", "test.db"]);
}

/// The query runs on the CPU, not on a server; the session thread stops it with
/// `sqlite3_interrupt`.
#[test]
fn ctrl_c_stops_an_endless_query() {
    let dir = TempDir::new("sigint");
    let db = database(&dir, "create table t(x)");
    let out = dir.path("out.csv");
    let sql = format!("{ENDLESS} select count(*) from c");
    let mut child = Running(
        qd(&db, &["-e", &sql, "-o", out.to_str().unwrap()])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start qd"),
    );
    sleep(on_this_cpu(Duration::from_millis(500)));
    assert!(child.0.try_wait().unwrap().is_none(), "the query ended");
    let pid = i32::try_from(child.0.id()).unwrap();
    assert_eq!(unsafe { libc::kill(pid, libc::SIGINT) }, 0);
    let (status, took) = wait_exit(&mut child.0, Duration::from_secs(5));
    assert_eq!(status.code(), Some(130));
    assert!(took < Duration::from_secs(1), "exited after {took:?}");
    assert_eq!(first_line(child.0.stderr.take().unwrap()), "cancelled\n");
    assert_eq!(dir.entries(), ["test.db"]);
}

#[test]
fn a_closed_pipe_ends_quietly() {
    let dir = TempDir::new("pipe");
    let db = database(&dir, "create table t(x)");
    let sql = format!("{ENDLESS} select x from c");
    let mut child = Running(
        qd(&db, &["-e", &sql])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start qd"),
    );
    let mut stdout = BufReader::new(child.0.stdout.take().unwrap());
    let mut first = String::new();
    stdout.read_line(&mut first).unwrap();
    assert_eq!(first, "x\n");
    drop(stdout);
    let (status, took) = wait_exit(&mut child.0, Duration::from_secs(10));
    assert_eq!(status.code(), Some(141));
    assert!(took < Duration::from_secs(2), "exited after {took:?}");
    assert_eq!(first_line(child.0.stderr.take().unwrap()), "");
}

#[test]
fn a_missing_file_is_not_created() {
    let dir = TempDir::new("missing");
    let db = dir.path("new.db");
    let ran = run(&mut qd(&db, &["-e", "select 1"]));
    assert_eq!(ran.code, Some(3));
    assert_eq!(
        ran.stderr,
        format!(
            "error: cannot connect: no SQLite database at {}; add ?mode=rwc to create one\n",
            db.display()
        )
    );
    assert!(dir.entries().is_empty(), "{:?}", dir.entries());
}

/// The bundled SQLite reads names that start with `file:` as URIs; `qd` opens the file as named.
#[test]
fn a_file_prefix_is_part_of_the_name() {
    let dir = TempDir::new("fileprefix");
    let ran =
        run(qd_at("sqlite:file:app.db?mode=rwc", &["-e", "create table t(x)"]).current_dir(&dir.0));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(dir.entries(), ["file:app.db"]);
}

#[test]
fn read_only_and_foreign_keys_from_the_url() {
    let dir = TempDir::new("options");
    let db = database(
        &dir,
        "create table parent(id integer primary key);
         create table child(parent integer references parent(id))",
    );
    let ran = run(&mut qd_at(
        &format!("{}?mode=ro", url(&db)),
        &["-e", "insert into parent values (1)"],
    ));
    assert_eq!(ran.code, Some(1));
    assert!(
        ran.stderr
            .starts_with("error: attempt to write a readonly database (8)\n"),
        "{}",
        ran.stderr
    );

    let orphan = "insert into child values (99)";
    let ran = run(&mut qd(&db, &["-e", orphan]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let ran = run(&mut qd_at(
        &format!("{}?foreign_keys=on", url(&db)),
        &["-e", orphan],
    ));
    assert_eq!(ran.code, Some(1));
    assert!(
        ran.stderr
            .starts_with("error: FOREIGN KEY constraint failed (787)\n"),
        "{}",
        ran.stderr
    );

    let ran = run(&mut qd_at(
        &format!("{}?journal_mode=wal", url(&db)),
        &["-e", "select 1"],
    ));
    assert_eq!(ran.code, Some(2));
    assert_eq!(
        ran.stderr,
        "error: invalid connection settings: unknown SQLite option `journal_mode`\n"
    );
}
