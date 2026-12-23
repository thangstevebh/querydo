//! `qd check` with the real binary against the databases of `docker/compose.yml`. Runs have no
//! terminal (`setsid`); `QD_PASSWORD` gives the password.

#[allow(dead_code)]
mod common;

use std::env;
use std::fs;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use common::{Ran, finish, run};
use percent_encoding::percent_decode_str;

/// Test-only defaults of `docker/compose.yml`.
fn test_url(var: &str, default: &str) -> String {
    env::var(var).unwrap_or_else(|_| default.to_owned())
}

fn postgres() -> String {
    test_url(
        "QD_TEST_POSTGRES_URL",
        "postgres://qd:qd_test@127.0.0.1:55432/qd_test",
    )
}

fn mysql() -> String {
    test_url(
        "QD_TEST_MYSQL_URL",
        "mysql://qd:qd_test@127.0.0.1:53306/qd_test",
    )
}

fn mariadb() -> String {
    test_url(
        "QD_TEST_MARIADB_URL",
        "mysql://qd:qd_test@127.0.0.1:53307/qd_test",
    )
}

fn sqlserver() -> String {
    test_url(
        "QD_TEST_SQLSERVER_URL",
        "sqlserver://qd:qd_test@127.0.0.1:51433/qd_test",
    )
}

/// `qd args` for the database at `url`, its password in `QD_PASSWORD`, without a terminal.
fn qd(url: &str, args: &[&str]) -> Command {
    let mut parsed = url::Url::parse(url).expect("the test URL is not a URL");
    let password = percent_decode_str(parsed.password().unwrap_or(""))
        .decode_utf8()
        .unwrap()
        .into_owned();
    if parsed.scheme() != "sqlite" {
        parsed.set_password(None).unwrap();
    }
    let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
    command
        .args(args.iter().map(|arg| arg.replace("{url}", parsed.as_str())))
        .env("QD_PASSWORD", password)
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

fn check(url: &str, args: &[&str]) -> Ran {
    let mut all = vec!["check", "--url", "{url}"];
    all.extend_from_slice(args);
    run(&mut qd(url, &all))
}

fn execute(url: &str, sql: &str) -> Ran {
    let ran = run(&mut qd(
        url,
        &[
            "--url", "{url}", "--format", "csv", "-q", "--yes", "-e", sql,
        ],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    ran
}

/// A folder of its own, removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("qd-check-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str, text: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, text).unwrap();
        path
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn path(file: &Path) -> &str {
    file.to_str().unwrap()
}

#[test]
fn writes_are_checked_and_nothing_runs() {
    let url = postgres();
    execute(
        &url,
        "drop table if exists qd_cli_check_w; \
         create table qd_cli_check_w (id int); insert into qd_cli_check_w values (1)",
    );
    let dir = Dir::new("writes");
    let file = dir.file(
        "w.sql",
        "-- every kind of write\n\
         insert into qd_cli_check_w values (2);\n\
         update qd_cli_check_w set id = 3;\n\
         delete from qd_cli_check_w;\n\
         truncate qd_cli_check_w;\n\
         create table qd_cli_check_w2 (id int);\n\
         alter table qd_cli_check_w add column c int;\n\
         drop table qd_cli_check_w;\n",
    );
    let ran = check(&url, &["-f", path(&file)]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "");
    assert!(
        ran.stderr.starts_with("7 statements: 0 errors ("),
        "{}",
        ran.stderr
    );
    let after = execute(
        &url,
        "select count(*) as n, max(id) as id, \
         (select count(*) from information_schema.columns where table_name = 'qd_cli_check_w') \
         as columns, to_regclass('qd_cli_check_w2') is null as no_new_table from qd_cli_check_w",
    );
    assert_eq!(after.stdout, "n,id,columns,no_new_table\n1,1,1,true\n");
    execute(&url, "drop table qd_cli_check_w");
}

#[test]
fn every_error_names_the_file_the_line_and_the_spot() {
    let url = postgres();
    let dir = Dir::new("errors");
    let file = dir.file(
        "e.sql",
        "select 1;\n\nselect id\n  from qd_cli_nope;\n\nselec 2;\nselect 3;\n",
    );
    let ran = check(&url, &["-f", path(&file)]);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    let file = path(&file);
    assert!(
        ran.stderr.contains(&format!(
            "{file}:4: error: relation \"qd_cli_nope\" does not exist (42P01)\n\
             LINE 4:   from qd_cli_nope;\n\
             \x20              ^\n"
        )),
        "{}",
        ran.stderr
    );
    assert!(
        ran.stderr.contains(&format!(
            "{file}:6: error: syntax error at or near \"selec\" (42601)\n\
             LINE 6: selec 2;\n\
             \x20       ^\n"
        )),
        "{}",
        ran.stderr
    );
    assert!(
        ran.stderr.contains("\n4 statements: 2 errors ("),
        "{}",
        ran.stderr
    );
}

#[test]
fn after_a_statement_that_makes_a_table_only_syntax_errors_count() {
    let url = postgres();
    let ran = check(
        &url,
        &[
            "-e",
            "select * from qd_cli_nope_1;\n\
             create table qd_cli_check_made (id int);\n\
             insert into qd_cli_check_made values (1);\n\
             select * from qd_cli_nope_2;\n\
             selec 1",
        ],
    );
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(ran.stderr.contains("qd_cli_nope_1"), "{}", ran.stderr);
    assert!(!ran.stderr.contains("qd_cli_check_made"), "{}", ran.stderr);
    assert!(!ran.stderr.contains("qd_cli_nope_2"), "{}", ran.stderr);
    assert!(ran.stderr.contains("near \"selec\""), "{}", ran.stderr);
    assert!(
        ran.stderr.contains("5 statements: 2 errors"),
        "{}",
        ran.stderr
    );

    let ran = check(
        &url,
        &[
            "-e",
            "create temp table qd_cli_check_t (id int); select id from qd_cli_check_t",
        ],
    );
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
}

#[test]
fn a_statement_with_a_password_is_not_sent() {
    let url = postgres();
    let dir = Dir::new("password");
    let file = dir.file(
        "p.sql",
        "select 1;\ncreate role qd_cli_nobody password 'not sent';\n",
    );
    let ran = check(&url, &["-f", path(&file)]);
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert!(
        ran.stderr.starts_with(&format!(
            "{}:2: not checked: the statement contains a password, so it is not sent before it \
             runs.\n2 statements: 0 errors, 1 not checked (",
            path(&file)
        )),
        "{}",
        ran.stderr
    );
}

#[test]
fn standard_input_and_quiet() {
    let url = postgres();
    let mut command = qd(&url, &["check", "--url", "{url}", "-q"]);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"select 1;\nselec 2;\n")
        .unwrap();
    let ran = finish(child);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(
        ran.stderr
            .starts_with("<stdin>:2: error: syntax error at or near \"selec\""),
        "{}",
        ran.stderr
    );
    assert!(!ran.stderr.contains("statements"), "{}", ran.stderr);

    let ran = check(&url, &["-q", "-e", "select 1"]);
    assert_eq!((ran.code, ran.stderr.as_str()), (Some(0), ""));
}

#[test]
fn an_execute_error_has_no_file_name() {
    let ran = check(&postgres(), &["-e", "select 1; selec 2"]);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(
        ran.stderr
            .starts_with("error: syntax error at or near \"selec\" (42601)\nLINE 1: "),
        "{}",
        ran.stderr
    );
}

#[test]
fn no_server_is_exit_3_and_no_target_is_exit_2() {
    let ran = check("postgres://qd@127.0.0.1:1/qd_test", &["-e", "select 1"]);
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert!(ran.stderr.starts_with("error: "), "{}", ran.stderr);

    let ran = run(&mut qd(&postgres(), &["check", "-e", "select 1"]));
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);

    let ran = check(&postgres(), &["-e", "select 1", "--format", "csv"]);
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
}

#[test]
fn mysql_cannot_check_use_and_mariadb_can() {
    let ran = check(&mysql(), &["-e", "use qd_test; select 1"]);
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert!(
        ran.stderr
            .starts_with("not checked: MySQL cannot check USE without running it.\n"),
        "{}",
        ran.stderr
    );

    let ran = check(&mariadb(), &["-e", "use qd_test; select 1"]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);

    let ran = check(&mysql(), &["-e", "select * from qd_cli_nope"]);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(
        ran.stderr
            .contains("Table 'qd_test.qd_cli_nope' doesn't exist (1146)"),
        "{}",
        ran.stderr
    );
}

#[test]
fn sqlite_cannot_check_pragma_and_an_error_outranks_it() {
    let dir = Dir::new("sqlite");
    let db = dir.0.join("t.db");
    let url = format!("sqlite://{}?mode=rwc", db.display());
    execute(&url, "create table t (id integer)");
    let url = format!("sqlite://{}", db.display());
    let ran = check(&url, &["-e", "pragma foreign_keys = on; select id from t"]);
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert!(
        ran.stderr
            .starts_with("not checked: SQLite cannot check PRAGMA without running it.\n"),
        "{}",
        ran.stderr
    );

    let ran = check(
        &url,
        &["-e", "pragma foreign_keys = on; select nope from t"],
    );
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(
        ran.stderr.contains("no such column: nope"),
        "{}",
        ran.stderr
    );
    assert!(
        ran.stderr.contains("2 statements: 1 error, 1 not checked"),
        "{}",
        ran.stderr
    );
}

#[test]
fn sqlserver_batches_and_a_view() {
    let url = sqlserver();
    let dir = Dir::new("sqlserver");
    let file = dir.file(
        "s.sql",
        "select 1\ngo\nselect * from qd_cli_nope\ngo\ncreate view qd_cli_check_v as select 1 as a\ngo\n",
    );
    let ran = check(&url, &["-f", path(&file)]);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    let file = path(&file);
    assert!(
        ran.stderr.contains(&format!(
            "{file}:3: error: Invalid object name 'qd_cli_nope'."
        )),
        "{}",
        ran.stderr
    );
    assert!(
        ran.stderr.contains(&format!(
            "{file}:5: not checked: SQL Server cannot check CREATE VIEW without running it.\n"
        )),
        "{}",
        ran.stderr
    );
    assert!(
        ran.stderr.contains("3 statements: 1 error, 1 not checked"),
        "{}",
        ran.stderr
    );
    let views = execute(
        &url,
        "select count(*) as n from sys.views where name = 'qd_cli_check_v'",
    );
    assert_eq!(views.stdout, "n\n0\n");
}
