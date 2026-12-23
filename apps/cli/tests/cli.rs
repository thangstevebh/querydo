//! The real `qd` binary against PostgreSQL 18 of `docker/compose.yml`.

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::ops::{Deref, DerefMut};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use percent_encoding::percent_decode_str;
use qd_driver::tls::testing::cert;

/// Who does not trust the test CA, as the hint of qd names it.
const NOT_TRUSTING: &str = if cfg!(target_os = "linux") {
    "the system"
} else {
    "macOS"
};

/// Test-only defaults of `docker/compose.yml`.
const DEFAULT_URL: &str = "postgres://qd:qd_test@127.0.0.1:55432/qd_test";

/// The test URL without its password, and the password: runs pass it in `QD_PASSWORD`, since a
/// password in `--url` prints a warning.
fn url_and_password() -> (String, String) {
    let url = env::var("QD_TEST_POSTGRES_URL").unwrap_or_else(|_| DEFAULT_URL.to_owned());
    let mut parsed = url::Url::parse(&url).expect("QD_TEST_POSTGRES_URL is not a URL");
    let password = percent_decode_str(parsed.password().unwrap_or(""))
        .decode_utf8()
        .unwrap()
        .into_owned();
    parsed.set_password(None).unwrap();
    (parsed.to_string(), password)
}

fn qd_at(url: &str, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
    command
        .arg("--url")
        .arg(url)
        .args(args)
        .env("QD_PASSWORD", url_and_password().1)
        .stdin(Stdio::null());
    command
}

fn qd(args: &[&str]) -> Command {
    qd_at(&url_and_password().0, args)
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

fn temp_dir(name: &str) -> PathBuf {
    let dir = env::temp_dir().join(format!("qd-cli-test-{}-{name}", std::process::id()));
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

fn marker(name: &str) -> String {
    format!("qd_cli_test_{}_{name}", std::process::id())
}

/// Statements running on the server whose text holds `marker`, seen from a separate connection.
fn active(marker: &str) -> i64 {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let url = env::var("QD_TEST_POSTGRES_URL").unwrap_or_else(|_| DEFAULT_URL.to_owned());
        let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
            .await
            .expect("connect to the test PostgreSQL");
        tokio::spawn(connection);
        let row = client
            .query_one(
                "select count(*) from pg_stat_activity \
                 where state = 'active' and pid <> pg_backend_pid() \
                 and query like '%' || $1 || '%'",
                &[&marker],
            )
            .await
            .unwrap();
        row.get(0)
    })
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

impl Deref for Running {
    type Target = Child;

    fn deref(&self) -> &Child {
        &self.0
    }
}

impl DerefMut for Running {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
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

const ONE_ROW: &str = "select 1 as id, 'a b' as t, null::text as n, true as b, 12.50 as amount";

#[test]
fn every_format_on_stdout() {
    let expected = [
        (
            "table",
            " id |  t  |  n   |  b   | amount \n\
             ----+-----+------+------+--------\n\
             \x20 1 | a b | NULL | true |  12.50\n",
        ),
        ("tsv", "id\tt\tn\tb\tamount\n1\ta b\t\\N\ttrue\t12.50\n"),
        ("csv", "id,t,n,b,amount\n1,a b,,true,12.50\n"),
        (
            "json",
            "[\n{\"id\":1,\"t\":\"a b\",\"n\":null,\"b\":true,\"amount\":12.50}\n]\n",
        ),
        (
            "jsonl",
            "{\"id\":1,\"t\":\"a b\",\"n\":null,\"b\":true,\"amount\":12.50}\n",
        ),
    ];
    for (format, stdout) in expected {
        let ran = run(&mut qd(&["--format", format, "-e", ONE_ROW]));
        assert_eq!(ran.code, Some(0), "{format}: {}", ran.stderr);
        assert_eq!(ran.stdout, stdout, "{format}");
        assert!(
            ran.stderr.starts_with("(1 row, "),
            "{format}: {}",
            ran.stderr
        );
    }
}

/// Decomposed Hangul and kana come from `U&` escapes, so the source shows what they are.
const CJK: &str = r#"create temp table "注文" ("番号" int, "名前" text, "주문자" text, "订单金额" numeric, "メモ" text);
insert into "注文" values
  (1, '山田太郎', '김민준', 1200.50, 'ｶﾀｶﾅ（全角）'),
  (2, '李小龍', U&'\1112\1161\11AB\1100\1173\11AF', 35, null),
  (3, 'Ab', '이', 7, U&'\304B\3099');
select * from "注文" order by "番号";
"#;
const HANGUL_NFD: &str = "\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af}";
const GA_NFD: &str = "\u{304b}\u{3099}";

/// The table matches psql with `\pset null NULL`, except for decomposed Hangul, which psql
/// pads as if each jamo took a cell.
#[test]
fn cjk_names_and_values_line_up() {
    let ran = run(&mut qd(&["--format", "table", "-e", CJK]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(
        ran.stdout,
        format!(
            " 番号 |   名前   | 주문자 | 订单金额 |     メモ     \n\
             ------+----------+--------+----------+--------------\n\
             \x20   1 | 山田太郎 | 김민준 |  1200.50 | ｶﾀｶﾅ（全角）\n\
             \x20   2 | 李小龍   | {HANGUL_NFD}   |       35 | NULL\n\
             \x20   3 | Ab       | 이     |        7 | {GA_NFD}\n"
        )
    );

    let ran = run(&mut qd(&[
        "-e",
        "select '日本語' as \"名前\" where 1 = 'x'",
    ]));
    assert_eq!(ran.code, Some(1));
    assert!(
        ran.stderr.ends_with(
            "LINE 1: select '日本語' as \"名前\" where 1 = 'x'\n\
             \x20                                           ^\n"
        ),
        "{}",
        ran.stderr
    );
}

#[test]
fn cjk_text_stays_as_is_in_csv_and_json() {
    let expected = [
        (
            "csv",
            format!(
                "番号,名前,주문자,订单金额,メモ\n\
                 1,山田太郎,김민준,1200.50,ｶﾀｶﾅ（全角）\n\
                 2,李小龍,{HANGUL_NFD},35,\n\
                 3,Ab,이,7,{GA_NFD}\n"
            ),
        ),
        (
            "json",
            format!(
                "[\n\
                 {{\"番号\":1,\"名前\":\"山田太郎\",\"주문자\":\"김민준\",\"订单金额\":1200.50,\"メモ\":\"ｶﾀｶﾅ（全角）\"}},\n\
                 {{\"番号\":2,\"名前\":\"李小龍\",\"주문자\":\"{HANGUL_NFD}\",\"订单金额\":35,\"メモ\":null}},\n\
                 {{\"番号\":3,\"名前\":\"Ab\",\"주문자\":\"이\",\"订单金额\":7,\"メモ\":\"{GA_NFD}\"}}\n\
                 ]\n"
            ),
        ),
    ];
    for (format, stdout) in expected {
        let ran = run(&mut qd(&["--format", format, "-e", CJK]));
        assert_eq!(ran.code, Some(0), "{format}: {}", ran.stderr);
        assert_eq!(ran.stdout, stdout, "{format}");
    }
}

#[test]
fn leaving_utf8_closes_the_session() {
    let ran = run(&mut qd(&[
        "-e",
        "set client_encoding = 'LATIN1'; select 1 as a",
    ]));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert_eq!(ran.stdout, "");
    assert_eq!(
        ran.stderr,
        "error: connection lost: client_encoding was changed to LATIN1; \
         querydo needs UTF8, so the session was closed\n"
    );
}

#[test]
fn a_pipe_gets_tsv_by_default() {
    let ran = run(&mut qd(&["-e", "select 1 as a, 'x' as b"]));
    assert_eq!(ran.stdout, "a\tb\n1\tx\n");
}

#[test]
fn sql_can_come_from_standard_input() {
    for args in [&[][..], &["-f", "-"][..]] {
        let mut child = qd(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"\xef\xbb\xbfselect 1 as a;\nselect 2 as b;\n")
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(String::from_utf8(output.stdout).unwrap(), "a\n1\nb\n2\n");
    }
}

#[test]
fn status_lines_stay_off_stdout() {
    let sql = "set search_path = public; select 1 as a; \
               update pg_class set relname = relname where false";
    let ran = run(&mut qd(&["-e", sql]));
    assert_eq!(ran.code, Some(0));
    assert_eq!(ran.stdout, "a\n1\n");
    let lines: Vec<&str> = ran.stderr.lines().collect();
    assert_eq!(lines.len(), 3, "{}", ran.stderr);
    assert!(lines[0].starts_with("SET ("), "{}", ran.stderr);
    assert!(lines[1].starts_with("(1 row, "), "{}", ran.stderr);
    assert!(lines[2].starts_with("UPDATE 0 ("), "{}", ran.stderr);

    let ran = run(&mut qd(&["-q", "-e", sql]));
    assert_eq!(ran.stdout, "a\n1\n");
    assert_eq!(ran.stderr, "");
}

#[test]
fn a_failed_statement_stops_the_script() {
    let sql = "select 1 as a; select * from nope; select 2 as b";
    let ran = run(&mut qd(&["-e", sql]));
    assert_eq!(ran.code, Some(1));
    assert_eq!(ran.stdout, "a\n1\n");
    assert!(
        ran.stderr.contains(
            "error: relation \"nope\" does not exist (42P01)\n\
             LINE 1: select 1 as a; select * from nope; select 2 as b\n\
             \x20                                    ^\n"
        ),
        "{}",
        ran.stderr
    );

    let ran = run(&mut qd(&["--continue-on-error", "-e", sql]));
    assert_eq!(ran.code, Some(1));
    assert_eq!(ran.stdout, "a\n1\nb\n2\n");

    let ran = run(&mut qd(&["--format", "table", "-e", sql]));
    assert_eq!(ran.code, Some(1));
    assert_eq!(ran.stdout, " a \n---\n 1\n");
}

#[test]
fn errors_name_the_file_and_the_line() {
    let dir = temp_dir("lines");
    let script = dir.join("script.sql");
    fs::write(&script, "select 1 as a;\n\nselect *\n  from nope;\n").unwrap();
    let ran = run(&mut qd(&["-f", script.to_str().unwrap()]));
    assert_eq!(ran.code, Some(1));
    let expected = format!(
        "{}:4: error: relation \"nope\" does not exist (42P01)\n\
         LINE 4:   from nope;\n\
         \x20              ^\n",
        script.display()
    );
    assert!(ran.stderr.contains(&expected), "{}", ran.stderr);
}

#[test]
fn the_output_file_appears_once_the_script_ran() {
    let dir = temp_dir("output");
    for (name, content) in [
        ("out.csv", "a,b\n1,x\n"),
        ("out.json", "[\n{\"a\":1,\"b\":\"x\"}\n]\n"),
        ("out.jsonl", "{\"a\":1,\"b\":\"x\"}\n"),
        ("out.txt", "a\tb\n1\tx\n"),
    ] {
        let path = dir.join(name);
        let ran = run(&mut qd(&[
            "-e",
            "select 1 as a, 'x' as b",
            "-o",
            path.to_str().unwrap(),
        ]));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert_eq!(ran.stdout, "");
        assert_eq!(fs::read_to_string(&path).unwrap(), content, "{name}");
    }
    assert_eq!(
        entries(&dir),
        ["out.csv", "out.json", "out.jsonl", "out.txt"]
    );
}

#[test]
fn a_failed_script_leaves_the_old_file_alone() {
    let dir = temp_dir("old");
    let path = dir.join("out.csv");
    fs::write(&path, "old").unwrap();
    let out = path.to_str().unwrap();
    let sql = "select 1 as a; select * from nope; select 2 as b";
    let ran = run(&mut qd(&["-e", sql, "-o", out]));
    assert_eq!(ran.code, Some(1));
    assert_eq!(fs::read_to_string(&path).unwrap(), "old");
    assert_eq!(entries(&dir), ["out.csv"]);

    let ran = run(&mut qd(&["--continue-on-error", "-e", sql, "-o", out]));
    assert_eq!(ran.code, Some(1));
    assert_eq!(fs::read_to_string(&path).unwrap(), "a\n1\nb\n2\n");
    assert_eq!(entries(&dir), ["out.csv"]);
}

#[test]
fn the_bom_comes_once_for_the_whole_output() {
    let ran = run(&mut qd(&[
        "--format",
        "csv",
        "--bom",
        "-e",
        "set search_path = public; select 1 as a; select 2 as b",
    ]));
    assert_eq!(ran.stdout, "\u{feff}a\n1\nb\n2\n");
}

fn cancel_while_sleeping(name: &str, sig: i32, code: i32) {
    let marker = marker(name);
    let dir = temp_dir(name);
    let path = dir.join("out.csv");
    let mut child = spawn(
        qd(&[
            "-e",
            &format!("select /* {marker} */ pg_sleep(30)"),
            "-o",
            path.to_str().unwrap(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped()),
    );
    wait_until(Duration::from_secs(10), "the query runs", || {
        active(&marker) == 1
    });
    signal(&child, sig);
    let (status, took) = wait_exit(&mut child, Duration::from_secs(5));
    assert_eq!(status.code(), Some(code));
    assert!(took < Duration::from_secs(1), "exited after {took:?}");
    assert_eq!(active(&marker), 0, "the server still runs the query");
    let mut stderr = String::new();
    BufReader::new(child.stderr.take().unwrap())
        .read_line(&mut stderr)
        .unwrap();
    assert_eq!(stderr, "cancelled\n");
    assert!(entries(&dir).is_empty(), "{:?}", entries(&dir));
}

#[test]
fn ctrl_c_cancels_on_the_server() {
    cancel_while_sleeping("sigint", libc::SIGINT, 130);
}

#[test]
fn sigterm_cancels_on_the_server() {
    cancel_while_sleeping("sigterm", libc::SIGTERM, 143);
}

#[test]
fn ctrl_c_stops_an_export() {
    let marker = marker("export");
    let dir = temp_dir("export");
    let path = dir.join("big.csv");
    // In the select list, unlike in FROM, generate_series streams its rows.
    let sql = format!("select /* {marker} */ generate_series(1, 100000000) as g, repeat('x', 100)");
    let mut child = spawn(
        qd(&["-e", &sql, "-o", path.to_str().unwrap()])
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    );
    wait_until(Duration::from_secs(10), "rows reach the file", || {
        entries(&dir)
            .first()
            .is_some_and(|name| fs::metadata(dir.join(name)).unwrap().len() > 0)
    });
    signal(&child, libc::SIGINT);
    let (status, took) = wait_exit(&mut child, Duration::from_secs(5));
    assert_eq!(status.code(), Some(130));
    assert!(took < Duration::from_secs(1), "exited after {took:?}");
    assert_eq!(active(&marker), 0, "the server still runs the query");
    assert!(entries(&dir).is_empty(), "{:?}", entries(&dir));
}

#[test]
fn a_closed_pipe_ends_quietly() {
    let marker = marker("pipe");
    let sql = format!("select /* {marker} */ generate_series(1, 50000000) as g");
    let mut child = spawn(
        qd(&["-e", &sql])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    );
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    stdout.read_line(&mut first).unwrap();
    assert_eq!(first, "g\n");
    drop(stdout);
    let (status, took) = wait_exit(&mut child, Duration::from_secs(10));
    assert_eq!(status.code(), Some(141));
    assert!(took < Duration::from_secs(2), "exited after {took:?}");
    let mut stderr = String::new();
    BufReader::new(child.stderr.take().unwrap())
        .read_line(&mut stderr)
        .unwrap();
    assert_eq!(stderr, "");
    wait_until(Duration::from_secs(2), "the server stops the query", || {
        active(&marker) == 0
    });
}

/// In a new session: no controlling terminal, so `/dev/tty` cannot open.
fn without_terminal(command: &mut Command) -> &mut Command {
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        })
    }
}

#[test]
fn no_password_and_no_terminal_fails_without_waiting() {
    let mut command = qd(&["-e", "select 1"]);
    command.env_remove("QD_PASSWORD").stdout(Stdio::null());
    without_terminal(&mut command);
    let mut child = spawn(command.stderr(Stdio::piped()));
    let (status, _) = wait_exit(&mut child, Duration::from_secs(15));
    assert_eq!(status.code(), Some(3));
    let mut stderr = String::new();
    std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut stderr).unwrap();
    assert!(
        stderr.starts_with("error: authentication failed"),
        "{stderr}"
    );
    assert!(stderr.contains("set QD_PASSWORD"), "{stderr}");
}

#[test]
fn a_wrong_password_is_a_connection_error() {
    let mut command = qd(&["-e", "select 1"]);
    command.env("QD_PASSWORD", "wrong");
    without_terminal(&mut command);
    let ran = run(&mut command);
    assert_eq!(ran.code, Some(3));
    assert!(
        ran.stderr.starts_with("error: authentication failed"),
        "{}",
        ran.stderr
    );
}

#[test]
fn a_password_in_the_url_works_with_a_warning() {
    let url = env::var("QD_TEST_POSTGRES_URL").unwrap_or_else(|_| DEFAULT_URL.to_owned());
    let ran = run(qd_at(&url, &["-e", "select 1 as a"]).env_remove("QD_PASSWORD"));
    assert_eq!(ran.code, Some(0));
    assert_eq!(ran.stdout, "a\n1\n");
    assert!(
        ran.stderr
            .starts_with("warning: the password in --url ends up in shell history"),
        "{}",
        ran.stderr
    );
}

/// TLS settings in the URL reach the driver; errors add the way out.
#[test]
fn tls_settings_in_the_url_are_used() {
    let base = url_and_password().0;
    let ran = run(&mut qd_at(
        &format!("{base}?sslmode=require"),
        &[
            "-e",
            "select ssl::int as ssl from pg_stat_ssl where pid = pg_backend_pid()",
        ],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "ssl\n1\n");

    let other_ca = cert("other-ca.pem").display().to_string();
    let ran = run(&mut qd_at(
        &format!("{base}?sslmode=verify-full&sslrootcert={other_ca}"),
        &["-e", "select 1"],
    ));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        format!(
            "error: TLS: invalid peer certificate: UnknownIssuer\nhint: {other_ca} did not sign \
             the server's certificate; give the CA file from the server's provider: \
             sslrootcert=FILE\n"
        )
    );

    // Without a CA file the test CA is unknown to macOS.
    let ran = run(&mut qd_at(
        &format!("{base}?sslmode=verify-full"),
        &["-e", "select 1"],
    ));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        format!(
            "error: TLS: invalid peer certificate: UnknownIssuer\nhint: {NOT_TRUSTING} does not \
             trust the CA that signed the server's certificate; add the CA file from the server's \
             provider to the URL: sslrootcert=FILE\n"
        )
    );

    // The certificate names localhost and postgres, not 127.0.0.1.
    let ca = cert("ca.pem").display().to_string();
    let ran = run(&mut qd_at(
        &format!("{base}?sslmode=verify-full&sslrootcert={ca}"),
        &["-e", "select 1"],
    ));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    let lines: Vec<&str> = ran.stderr.lines().collect();
    assert_eq!(lines.len(), 2, "{}", ran.stderr);
    assert!(lines[0].starts_with("error: TLS: "), "{}", ran.stderr);
    assert!(lines[0].contains("127.0.0.1"), "{}", ran.stderr);
    assert_eq!(
        lines[1],
        "hint: connect by the host name the certificate is for, or check the CA only: \
         sslmode=verify-ca"
    );
    for (host, mode) in [("127.0.0.1", "verify-ca"), ("localhost", "verify-full")] {
        let url = base.replace("127.0.0.1", host);
        let ran = run(&mut qd_at(
            &format!("{url}?sslmode={mode}&sslrootcert={ca}"),
            &[
                "-e",
                "select ssl::int as ssl from pg_stat_ssl where pid = pg_backend_pid()",
            ],
        ));
        assert_eq!(ran.code, Some(0), "{host}: {}", ran.stderr);
        assert_eq!(ran.stdout, "ssl\n1\n", "{host}");
    }
}

/// A URL without a TLS mode goes without TLS to a local host.
#[test]
fn a_local_host_gets_no_tls_by_default() {
    let base = url_and_password().0;
    for host in ["127.0.0.1", "localhost"] {
        let ran = run(&mut qd_at(
            &base.replace("127.0.0.1", host),
            &[
                "-e",
                "select ssl::int as ssl from pg_stat_ssl where pid = pg_backend_pid()",
            ],
        ));
        assert_eq!(ran.code, Some(0), "{host}: {}", ran.stderr);
        assert_eq!(ran.stdout, "ssl\n0\n", "{host}");
    }
}

#[test]
fn usage_and_connection_errors() {
    let ran = run(&mut qd(&["--format", "json", "--bom", "-e", "select 1"]));
    assert_eq!(ran.code, Some(2));
    assert!(
        ran.stderr
            .contains("--bom applies to --format csv only, not to --format json"),
        "{}",
        ran.stderr
    );

    let ran = run(&mut qd_at("nope://x", &["-e", "select 1"]));
    assert_eq!(ran.code, Some(2));
    assert!(
        ran.stderr.contains("unknown scheme `nope`"),
        "{}",
        ran.stderr
    );

    let ran = run(&mut qd(&["-f", "/nonexistent/qd.sql"]));
    assert_eq!(ran.code, Some(2));
    assert!(
        ran.stderr
            .starts_with("error: cannot read /nonexistent/qd.sql"),
        "{}",
        ran.stderr
    );

    let ran = run(&mut qd_at(
        "postgres://qd@127.0.0.1:1/qd_test",
        &["-e", "select 1"],
    ));
    assert_eq!(ran.code, Some(3));
    assert!(
        ran.stderr.starts_with("error: network error"),
        "{}",
        ran.stderr
    );
}

#[test]
fn a_table_stops_at_the_memory_cap() {
    let dir = temp_dir("cap");
    let path = dir.join("out.txt");
    let ran = run(&mut qd(&[
        "--format",
        "table",
        "-e",
        "select repeat('x', 1000) as x from generate_series(1, 300000)",
        "-o",
        path.to_str().unwrap(),
    ]));
    assert_eq!(ran.code, Some(1));
    assert!(
        ran.stderr
            .contains("warning: stopped reading at the memory limit of 256 MB after "),
        "{}",
        ran.stderr
    );
    assert!(entries(&dir).is_empty(), "{:?}", entries(&dir));
}
