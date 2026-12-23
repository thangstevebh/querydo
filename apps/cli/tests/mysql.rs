//! The real `qd` binary against MySQL 8.4 and MariaDB 11.8 of `docker/compose.yml`.

use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use percent_encoding::percent_decode_str;

#[derive(Debug, Clone, Copy)]
enum Server {
    MySql,
    MariaDb,
}

const SERVERS: [Server; 2] = [Server::MySql, Server::MariaDb];

impl Server {
    fn name(self) -> &'static str {
        match self {
            Self::MySql => "mysql",
            Self::MariaDb => "mariadb",
        }
    }

    fn product(self) -> &'static str {
        match self {
            Self::MySql => "MySQL",
            Self::MariaDb => "MariaDB",
        }
    }

    /// Test-only defaults of `docker/compose.yml`.
    fn test_url(self) -> String {
        let (var, port) = match self {
            Self::MySql => ("QD_TEST_MYSQL_URL", 53306),
            Self::MariaDb => ("QD_TEST_MARIADB_URL", 53307),
        };
        env::var(var).unwrap_or_else(|_| format!("mysql://qd:qd_test@127.0.0.1:{port}/qd_test"))
    }

    /// The URL without its password, and the password: runs pass it in `QD_PASSWORD`.
    fn url_and_password(self) -> (String, String) {
        let mut parsed = url::Url::parse(&self.test_url()).expect("the test URL is not a URL");
        let password = percent_decode_str(parsed.password().unwrap_or(""))
            .decode_utf8()
            .unwrap()
            .into_owned();
        parsed.set_password(None).unwrap();
        (parsed.to_string(), password)
    }

    fn url(self) -> String {
        self.url_and_password().0
    }

    fn password(self) -> String {
        self.url_and_password().1
    }

    fn qd(self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
        command
            .arg("--url")
            .arg(self.url())
            .args(args)
            .env("QD_PASSWORD", self.password())
            .stdin(Stdio::null());
        command
    }

    /// Statements running on the server whose text holds `marker`, seen from another `qd`.
    fn active(self, marker: &str) -> i64 {
        let ran = run(&mut self.qd(&[
            "--format",
            "csv",
            "--quiet",
            "-e",
            &format!(
                "select count(*) as n from information_schema.processlist \
                 where id <> connection_id() and info like '%{marker}%'"
            ),
        ]));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        ran.stdout
            .strip_prefix("n\n")
            .and_then(|count| count.trim().parse().ok())
            .unwrap_or_else(|| panic!("unexpected count: {}", ran.stdout))
    }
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

/// In a new session: no controlling terminal, so `qd` never asks for a password and never
/// lets the keychain show a dialog.
fn without_terminal(command: &mut Command) -> &mut Command {
    // SAFETY: setsid is async-signal-safe and touches nothing shared with the parent.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        })
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = env::temp_dir().join(format!("qd-mysql-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn marker(server: Server, name: &str) -> String {
    format!(
        "qd_cli_test_{}_{}_{name}",
        std::process::id(),
        server.name()
    )
}

fn wait_until(limit: Duration, what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < limit, "{what} within {limit:?}");
        sleep(Duration::from_millis(20));
    }
}

/// Kills `qd` when a test fails midway, so no process outlives the test holding a pipe.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn(command: &mut Command) -> Running {
    Running(command.spawn().expect("start qd"))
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

fn signal(child: &Child, signal: i32) {
    let pid = i32::try_from(child.id()).unwrap();
    assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
}

#[test]
fn every_format_on_stdout() {
    let sql = "select 1 as id, 'a b' as t, null as n, true as b, 12.50 as amount";
    let expected = [
        (
            "table",
            " id |  t  |  n   | b | amount \n\
             ----+-----+------+---+--------\n\
             \x20 1 | a b | NULL | 1 |  12.50\n",
        ),
        ("tsv", "id\tt\tn\tb\tamount\n1\ta b\t\\N\t1\t12.50\n"),
        ("csv", "id,t,n,b,amount\n1,a b,,1,12.50\n"),
        (
            "json",
            "[\n{\"id\":1,\"t\":\"a b\",\"n\":null,\"b\":1,\"amount\":12.50}\n]\n",
        ),
        (
            "jsonl",
            "{\"id\":1,\"t\":\"a b\",\"n\":null,\"b\":1,\"amount\":12.50}\n",
        ),
    ];
    for server in SERVERS {
        for (format, stdout) in expected {
            let ran = run(&mut server.qd(&["--format", format, "-e", sql]));
            assert_eq!(ran.code, Some(0), "{server:?} {format}: {}", ran.stderr);
            assert_eq!(ran.stdout, stdout, "{server:?} {format}");
            assert!(
                ran.stderr.starts_with("(1 row, "),
                "{server:?} {format}: {}",
                ran.stderr
            );
        }
    }
}

#[test]
fn errors_name_the_file_and_the_line() {
    let dir = temp_dir("lines");
    let script = dir.join("script.sql");
    fs::write(&script, "select 1 as a;\n\nselect *\n  frm nope;\n").unwrap();
    for server in SERVERS {
        let ran = run(&mut server.qd(&["-f", script.to_str().unwrap()]));
        assert_eq!(ran.code, Some(1), "{server:?}");
        assert_eq!(ran.stdout, "a\n1\n");
        let expected = format!(
            "{}:4: error: You have an error in your SQL syntax; check the manual that corresponds \
             to your {} server version for the right syntax to use near 'frm nope' at line 2 \
             (1064)\n\
             LINE 4:   frm nope;\n\
             \x20         ^\n",
            script.display(),
            server.product()
        );
        assert!(ran.stderr.ends_with(&expected), "{}", ran.stderr);
    }
}

#[test]
fn a_failed_script_leaves_the_old_file_alone() {
    let sql = "select 1 as a; select * from nope; select 2 as b";
    for server in SERVERS {
        let dir = temp_dir(&format!("old-{}", server.name()));
        let path = dir.join("out.csv");
        fs::write(&path, "old").unwrap();
        let out = path.to_str().unwrap();
        let ran = run(&mut server.qd(&["-e", sql, "-o", out]));
        assert_eq!(ran.code, Some(1), "{server:?}");
        assert!(
            ran.stderr
                .contains("error: Table 'qd_test.nope' doesn't exist (1146)\n"),
            "{}",
            ran.stderr
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "old");
        assert_eq!(entries(&dir), ["out.csv"]);

        let ran = run(&mut server.qd(&["--continue-on-error", "-e", sql, "-o", out]));
        assert_eq!(ran.code, Some(1), "{server:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "a\n1\nb\n2\n");
    }
}

#[test]
fn ctrl_c_cancels_on_the_server() {
    for server in SERVERS {
        let marker = marker(server, "sigint");
        let dir = temp_dir(&format!("sigint-{}", server.name()));
        let path = dir.join("out.csv");
        let mut child = spawn(
            server
                .qd(&[
                    "-e",
                    &format!("select /* {marker} */ sleep(30)"),
                    "-o",
                    path.to_str().unwrap(),
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::piped()),
        );
        wait_until(Duration::from_secs(10), "the query runs", || {
            server.active(&marker) == 1
        });
        signal(&child.0, libc::SIGINT);
        let (status, took) = wait_exit(&mut child.0, Duration::from_secs(5));
        assert_eq!(status.code(), Some(130), "{server:?}");
        assert!(
            took < Duration::from_secs(1),
            "{server:?} exited after {took:?}"
        );
        assert_eq!(server.active(&marker), 0, "{server:?} still runs the query");
        let mut stderr = String::new();
        BufReader::new(child.0.stderr.take().unwrap())
            .read_line(&mut stderr)
            .unwrap();
        assert_eq!(stderr, "cancelled\n");
        assert!(entries(&dir).is_empty(), "{:?}", entries(&dir));
    }
}

/// 10^8 rows from digit tables crossed with each other; without `order by` they stream.
fn many_rows(marker: &str) -> String {
    let digits = "(select 0 d union all select 1 union all select 2 union all select 3 \
                  union all select 4 union all select 5 union all select 6 union all select 7 \
                  union all select 8 union all select 9)";
    let tables: Vec<String> = (0..8).map(|i| format!("{digits} t{i}")).collect();
    let sum: Vec<String> = (0..8)
        .map(|i| format!("t{i}.d * {}", 10_u64.pow(i)))
        .collect();
    format!(
        "select /* {marker} */ {} as n from {}",
        sum.join(" + "),
        tables.join(" cross join ")
    )
}

#[test]
fn a_closed_pipe_ends_quietly() {
    for server in SERVERS {
        let marker = marker(server, "pipe");
        let mut child = spawn(
            server
                .qd(&["-e", &many_rows(&marker)])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        );
        let mut stdout = BufReader::new(child.0.stdout.take().unwrap());
        let mut first = String::new();
        stdout.read_line(&mut first).unwrap();
        assert_eq!(first, "n\n");
        drop(stdout);
        let (status, took) = wait_exit(&mut child.0, Duration::from_secs(10));
        assert_eq!(status.code(), Some(141), "{server:?}");
        assert!(
            took < Duration::from_secs(2),
            "{server:?} exited after {took:?}"
        );
        let mut stderr = String::new();
        BufReader::new(child.0.stderr.take().unwrap())
            .read_line(&mut stderr)
            .unwrap();
        assert_eq!(stderr, "");
        wait_until(Duration::from_secs(2), "the server stops the query", || {
            server.active(&marker) == 0
        });
    }
}

/// Every result set of a `CALL` prints as the result of a statement of its own.
#[test]
fn call_prints_every_result_set() {
    let dir = temp_dir("call");
    let expected = [
        (
            "table",
            " a \n\
             ---\n\
             \x201\n\
             \n\
             \x20b | c \n\
             ---+---\n\
             \x202 | x\n\
             \n\
             \x20d \n\
             ---\n\
             \x203\n",
        ),
        ("tsv", "a\n1\nb\tc\n2\tx\nd\n3\n"),
        ("csv", "a\n1\nb,c\n2,x\nd\n3\n"),
        (
            "json",
            "[\n{\"a\":1}\n]\n[\n{\"b\":2,\"c\":\"x\"}\n]\n[\n{\"d\":3}\n]\n",
        ),
        ("jsonl", "{\"a\":1}\n{\"b\":2,\"c\":\"x\"}\n{\"d\":3}\n"),
    ];
    for server in SERVERS {
        let procedure = marker(server, "two_sets");
        let script = dir.join(format!("{}.sql", server.name()));
        fs::write(
            &script,
            format!(
                "drop procedure if exists {procedure};\n\
                 delimiter //\n\
                 create procedure {procedure}() begin select 1 as a; select 2 as b, 'x' as c; end//\n\
                 delimiter ;\n\
                 call {procedure}();\n\
                 select 3 as d;\n\
                 drop procedure {procedure};\n"
            ),
        )
        .unwrap();
        for (format, stdout) in expected {
            let ran =
                run(&mut server.qd(&["--yes", "--format", format, "-f", script.to_str().unwrap()]));
            assert_eq!(ran.code, Some(0), "{server:?} {format}: {}", ran.stderr);
            assert_eq!(ran.stdout, stdout, "{server:?} {format}");
            assert_eq!(
                ran.stderr.matches("(1 row, ").count(),
                3,
                "{server:?} {format}: {}",
                ran.stderr
            );
            assert!(!ran.stderr.contains("warning"), "{}", ran.stderr);
        }
    }
}

/// TLS settings in the URL reach the driver.
#[test]
fn tls_settings_in_the_url_are_used() {
    for server in SERVERS {
        let ran = run(Command::new(env!("CARGO_BIN_EXE_qd"))
            .arg("--url")
            .arg(format!("{}?ssl_mode=REQUIRED", server.url()))
            .args(["-e", "show session status like 'Ssl_version'"])
            .env("QD_PASSWORD", server.password()));
        assert_eq!(ran.code, Some(0), "{server:?}: {}", ran.stderr);
        assert!(ran.stdout.contains("TLSv1.3"), "{server:?}: {}", ran.stdout);
    }
}

#[test]
fn no_password_and_no_terminal_fails_without_waiting() {
    for server in SERVERS {
        let mut command = server.qd(&["-e", "select 1"]);
        command.env_remove("QD_PASSWORD");
        let ran = run(without_terminal(&mut command));
        assert_eq!(ran.code, Some(3), "{server:?}");
        assert!(
            ran.stderr.contains("(using password: NO) (1045)\n")
                && ran.stderr.ends_with(
                    "hint: the server asks for a password: set QD_PASSWORD, or run qd from a \
                     terminal to type it\n"
                ),
            "{}",
            ran.stderr
        );
    }
}

/// `qd conn` with its connections in `dir`, no `QD_PASSWORD` and no terminal.
fn qd_conn(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
    command
        .args(args)
        .env("QD_CONFIG_DIR", dir)
        .env_remove("QD_PASSWORD")
        .stdin(Stdio::null());
    without_terminal(&mut command);
    command
}

#[test]
fn a_saved_connection_runs_with_conn() {
    for server in SERVERS {
        let dir = temp_dir(&format!("conn-{}", server.name()));
        let url = server.url();
        let name = format!("local-{}", server.name());

        let ran = run(qd_conn(&dir, &["conn", "add", &name, "--url", &url])
            .env("QD_PASSWORD", "wrong-secret"));
        assert_eq!(ran.code, Some(3), "{server:?}: {}", ran.stderr);
        assert!(!ran.stderr.contains("wrong-secret"), "{}", ran.stderr);
        assert!(
            !dir.join("connections.toml").exists(),
            "a failed try saves nothing"
        );

        let ran = run(&mut qd_conn(
            &dir,
            &["conn", "add", &name, "--url", &url, "--no-test"],
        ));
        assert_eq!(ran.code, Some(0), "{server:?}: {}", ran.stderr);
        assert_eq!(
            ran.stderr,
            format!(
                "Saved {name} ({}); no password saved.\n",
                url.trim_end_matches('/')
            )
        );
        let file = fs::read_to_string(dir.join("connections.toml")).unwrap();
        assert!(!file.contains("product"), "mysql:// says nothing: {file}");
        let ran = run(qd_conn(
            &dir,
            &["--conn", &name, "--format", "csv", "-e", "select 1 as n"],
        )
        .env("QD_PASSWORD", server.password()));
        assert_eq!(ran.code, Some(0), "{server:?}: {}", ran.stderr);
        assert_eq!(ran.stdout, "n\n1\n");
    }
}

/// The ids of the connections saved in `dir`, by the `id` column of `qd conn list`.
#[cfg(target_os = "macos")]
fn saved_ids(dir: &Path) -> Vec<String> {
    let ran = run(&mut qd_conn(dir, &["conn", "list", "--format", "tsv"]));
    let mut lines = ran.stdout.lines();
    let column = lines
        .next()
        .and_then(|header| header.split('\t').position(|name| name == "id"));
    lines
        .filter_map(|line| line.split('\t').nth(column?).map(str::to_owned))
        .collect()
}

/// A tried connection keeps the password that worked, in the real login keychain; the items are
/// deleted at the end, even when the test fails midway.
#[cfg(target_os = "macos")]
#[test]
fn a_tried_connection_keeps_its_password_in_the_keychain() {
    struct Cleanup(PathBuf);

    impl Drop for Cleanup {
        fn drop(&mut self) {
            for id in saved_ids(&self.0) {
                let _ = Command::new("/usr/bin/security")
                    .args(["delete-generic-password", "-s", "querydo", "-a"])
                    .arg(format!("{id}:password"))
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }

    fn in_keychain(id: &str) -> bool {
        Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", "querydo", "-a"])
            .arg(format!("{id}:password"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    }

    for server in SERVERS {
        let dir = temp_dir(&format!("keychain-{}", server.name()));
        let cleanup = Cleanup(dir.clone());
        let ran = run(
            qd_conn(&dir, &["conn", "add", "kc", "--url", &server.url()])
                .env("QD_PASSWORD", server.password()),
        );
        assert_eq!(ran.code, Some(0), "{server:?}: {}", ran.stderr);
        assert!(
            ran.stderr
                .ends_with(&format!("; password in the {}.\n", qd_store::KEYCHAIN_NAME)),
            "{}",
            ran.stderr
        );
        // Both test URLs are mysql://: the product comes from the server.
        let file = fs::read_to_string(dir.join("connections.toml")).unwrap();
        assert!(
            file.contains(&format!("product = \"{}\"", server.name())),
            "{server:?}: {file}"
        );
        let ran = run(&mut qd_conn(
            &dir,
            &["--conn", "kc", "--format", "csv", "-e", "select 2 as n"],
        ));
        assert_eq!(ran.code, Some(0), "{server:?}: {}", ran.stderr);
        assert_eq!(ran.stdout, "n\n2\n");

        let ids = saved_ids(&dir);
        assert_eq!(ids.len(), 1, "{server:?}");
        assert!(in_keychain(&ids[0]), "{server:?}");
        drop(cleanup);
        assert!(
            !in_keychain(&ids[0]),
            "{server:?}: the test leaves no keychain item"
        );
    }
}

/// Saved without trying, only `mariadb://` names the product.
#[test]
fn without_a_try_the_scheme_names_the_product() {
    let dir = temp_dir("product-scheme");
    let file = || fs::read_to_string(dir.join("connections.toml")).unwrap();
    let maria = "mariadb://qd@127.0.0.1:53307/qd_test";
    let ran = run(&mut qd_conn(
        &dir,
        &["conn", "add", "m", "--url", maria, "--no-test"],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        file().contains("kind = \"mysql\"\nproduct = \"mariadb\"\n"),
        "{}",
        file()
    );

    let mysql = "mysql://qd@127.0.0.1:53307/qd_test";
    let ran = run(&mut qd_conn(
        &dir,
        &["conn", "edit", "m", "--url", mysql, "--no-test"],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(!file().contains("product"), "{}", file());

    let ran = run(&mut qd_conn(
        &dir,
        &["conn", "edit", "m", "--url", maria, "--no-test"],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(file().contains("product = \"mariadb\""), "{}", file());
    let ran = run(&mut qd_conn(&dir, &["conn", "rename", "m", "maria"]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(file().contains("product = \"mariadb\""), "{}", file());
}

/// A `FLOAT` has every digit; with `exact_floats=off` the server's 6 digits, and every output with
/// one says so before its rows: results on stdout, in a file, and `qd export`. A saved connection
/// keeps the switch.
#[test]
fn floats_have_every_digit_unless_the_connection_says_off() {
    let sql = "select cast(16777217 as float) as f, cast(0.1 as double) as d";
    let warning = "warning: FLOAT columns have 6 digits: exact_floats is off for this connection\n";
    for server in SERVERS {
        let full = run(&mut server.qd(&["--format", "csv", "-e", sql]));
        assert_eq!(full.code, Some(0), "{server:?}: {}", full.stderr);
        assert_eq!(full.stdout, "f,d\n1.6777216e+07,0.1\n", "{server:?}");
        assert!(!full.stderr.contains("6 digits"), "{}", full.stderr);

        let off = format!("{}?exact_floats=off", server.url());
        let qd_off = |args: &[&str]| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
            command
                .args(["--url", &off])
                .args(args)
                .env("QD_PASSWORD", server.password())
                .stdin(Stdio::null());
            command
        };
        let short = run(&mut qd_off(&["--format", "csv", "-e", sql]));
        assert_eq!(short.code, Some(0), "{server:?}: {}", short.stderr);
        assert_eq!(short.stdout, "f,d\n1.67772e+07,0.1\n", "{server:?}");
        assert_eq!(short.stderr.matches(warning).count(), 1, "{}", short.stderr);
        let table = run(&mut qd_off(&["--format", "table", "-e", sql]));
        assert_eq!(table.code, Some(0), "{server:?}: {}", table.stderr);
        assert!(table.stderr.starts_with(warning), "{}", table.stderr);
        let none = run(&mut qd_off(&["--format", "csv", "-e", "select 0.5e0 as d"]));
        assert!(!none.stderr.contains("6 digits"), "{}", none.stderr);

        let dir = temp_dir(&format!("floats-{}", server.name()));
        let file = dir.join("floats.csv");
        let written = run(&mut qd_off(&["-o", file.to_str().unwrap(), "-e", sql]));
        assert_eq!(written.code, Some(0), "{server:?}: {}", written.stderr);
        assert_eq!(
            written.stderr.matches(warning).count(),
            1,
            "{}",
            written.stderr
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "f,d\n1.67772e+07,0.1\n");

        let table = marker(server, "floats");
        let made = run(&mut server.qd(&[
            "-e",
            &format!("create table {table} (id int primary key, f float, n int)"),
        ]));
        assert_eq!(made.code, Some(0), "{server:?}: {}", made.stderr);
        let out = dir.join("out");
        let exported = run(Command::new(env!("CARGO_BIN_EXE_qd"))
            .args(["export", "--url", &off, "--dir", out.to_str().unwrap()])
            .args(["--table", &table])
            .env("QD_PASSWORD", server.password())
            .stdin(Stdio::null()));
        run(&mut server.qd(&["-e", &format!("drop table {table}")]));
        assert_eq!(exported.code, Some(0), "{server:?}: {}", exported.stderr);
        assert!(
            exported.stderr.contains(&format!(
                "{table}: FLOAT columns have 6 digits: exact_floats is off for this connection\n"
            )),
            "{}",
            exported.stderr
        );

        let name = format!("short-{}", server.name());
        let saved = run(&mut qd_conn(
            &dir,
            &["conn", "add", &name, "--url", &off, "--no-test"],
        ));
        assert_eq!(saved.code, Some(0), "{server:?}: {}", saved.stderr);
        let config = fs::read_to_string(dir.join("connections.toml")).unwrap();
        assert!(config.contains("exact_floats = \"off\""), "{config}");
        let ran = run(
            qd_conn(&dir, &["--conn", &name, "--format", "csv", "-e", sql])
                .env("QD_PASSWORD", server.password()),
        );
        assert_eq!(ran.code, Some(0), "{server:?}: {}", ran.stderr);
        assert_eq!(ran.stdout, "f,d\n1.67772e+07,0.1\n", "{server:?}");
        assert!(ran.stderr.contains(warning), "{}", ran.stderr);
        let _ = fs::remove_dir_all(&dir);
    }
}
