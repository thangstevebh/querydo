//! The real `qd` binary against SQL Server 2022 of `docker/compose.yml`.

use std::env;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use percent_encoding::percent_decode_str;
use qd_driver::tls::testing::cert;

/// Who does not trust the test CA, as the hint of qd names it.
const NOT_TRUSTING: &str = if cfg!(target_os = "linux") {
    "the system"
} else {
    "macOS"
};

const DEFAULT_URL: &str = "sqlserver://qd:qd_test@127.0.0.1:51433/qd_test";

/// The URL without its password, and the password: runs pass it in `QD_PASSWORD`.
fn url_and_password() -> (String, String) {
    let url = env::var("QD_TEST_SQLSERVER_URL").unwrap_or_else(|_| DEFAULT_URL.to_owned());
    let mut parsed = url::Url::parse(&url).expect("QD_TEST_SQLSERVER_URL is not a URL");
    let password = percent_decode_str(parsed.password().unwrap_or(""))
        .decode_utf8()
        .unwrap()
        .into_owned();
    parsed.set_password(None).unwrap();
    (parsed.to_string(), password)
}

fn url() -> String {
    url_and_password().0
}

/// `qd --url … args` with the password in `QD_PASSWORD` and no terminal.
fn qd_at(url: &str, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
    command
        .arg("--url")
        .arg(url)
        .args(args)
        .env("QD_PASSWORD", url_and_password().1)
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

fn qd(args: &[&str]) -> Command {
    qd_at(&url(), args)
}

/// `qd schema --url … args`, as [`qd`] runs.
fn schema(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
    command
        .args(["schema", "--url", &url()])
        .args(args)
        .env("QD_PASSWORD", url_and_password().1)
        .stdin(Stdio::null());
    command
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

/// Runs `sql` with `--yes`, so drops do not ask.
fn sql(sql: &str) -> String {
    let ran = run(&mut qd(&["--yes", "--format", "csv", "-e", sql]));
    assert_eq!(ran.code, Some(0), "{sql}: {}", ran.stderr);
    ran.stdout
}

fn temp_file(name: &str, text: &str) -> PathBuf {
    let path = env::temp_dir().join(format!("qd-sqlserver-{}-{name}", std::process::id()));
    fs::write(&path, text).unwrap();
    path
}

/// `GO` ends a batch and statements without `;` go together; state lasts the session.
#[test]
fn a_script_with_go_runs_batch_by_batch() {
    let table = format!("qd_cli_go_{}", std::process::id());
    let script = format!(
        "create table {table} (id int primary key, name nvarchar(20))\nGO\ninsert into {table} \
         values (1, N'Ánh'), (2, N'b')\nselect id, name from {table} order by id\nGO\ndrop table \
         {table}\n"
    );
    let file = temp_file("go.sql", &script);
    let ran = run(&mut qd(&[
        "-f",
        file.to_str().unwrap(),
        "--format",
        "csv",
        "--yes",
    ]));
    let _ = fs::remove_file(&file);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "id,name\n1,Ánh\n2,b\n");

    let file = temp_file("go5.sql", "select 1 as a\nGO 5\n");
    let ran = run(&mut qd(&["-f", file.to_str().unwrap()]));
    let _ = fs::remove_file(&file);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(
        ran.stderr.ends_with(
            "error: not supported: `GO 5` on line 2 repeats a batch; querydo sends each batch \
             once, so nothing was sent\n"
        ),
        "{}",
        ran.stderr
    );
}

/// The flag blocks by the statement's text only.
#[test]
fn the_read_only_flag_blocks_by_the_statements_text() {
    let ran = run(&mut qd(&[
        "--read-only",
        "--format",
        "csv",
        "-e",
        "select 1 as n",
    ]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "n\n1\n");
    for (statement, verb) in [
        ("insert into nothing values (1)", "an INSERT"),
        ("exec sp_who", "an EXEC"),
        ("select 1 as n into qd_nothing", "a SELECT"),
        (
            "merge t using s on 1 = 1 when matched then delete;",
            "a MERGE",
        ),
    ] {
        let ran = run(&mut qd(&["--read-only", "-e", statement]));
        assert_eq!(ran.code, Some(1), "{statement}: {}", ran.stderr);
        assert!(
            ran.stderr.starts_with(&format!(
                "error: read-only connection: querydo runs only statements that read; line 1 is \
                 {verb}"
            )),
            "{statement}: {}",
            ran.stderr
        );
    }
}

/// `qd schema` reads `[a]]b]` as `a]b`, as SQL Server does.
#[test]
fn schema_reads_bracketed_names() {
    let table = format!("qd cli]{}", std::process::id());
    let quoted = format!("[{}]", table.replace(']', "]]"));
    sql(&format!(
        "create table {quoted} (id int primary key, [n]]x] nvarchar(10) null)"
    ));
    let ran = run(&mut schema(&["--format", "csv"]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(ran.stdout.contains("\ndbo,true\n"), "{}", ran.stdout);

    let ran = run(&mut schema(&[&format!("dbo.{quoted}"), "--format", "csv"]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        ran.stdout.starts_with(
            "name,type,nullable,default,comment,length,precision,scale,auto,generated,collation\n\
             id,int,false,,,,,,,,\nn]x,nvarchar(10),true,,,10,,,,,"
        ),
        "{}",
        ran.stdout
    );
    let ran = run(&mut schema(&["--ddl", &format!("dbo.{quoted}")]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        ran.stdout
            .contains(&format!("create table [dbo].{quoted} (\n")),
        "{}",
        ran.stdout
    );
    assert!(
        ran.stdout.contains("    [n]]x] nvarchar(10) null,\n"),
        "{}",
        ran.stdout
    );
    sql(&format!("drop table {quoted}"));

    let ran = run(&mut schema(&["dbo.[qd_no_such_table]"]));
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert_eq!(ran.stderr, "error: no table or view dbo.qd_no_such_table\n");
}

/// The six sets of a table, and what an account without `VIEW DEFINITION` misses of them.
#[test]
fn schema_prints_all_of_a_table() {
    const READER: &str = "qd_cli_reader";
    let id = std::process::id();
    let (parent, child) = (format!("qd_cli_parent_{id}"), format!("qd_cli_child_{id}"));
    sql(&format!(
        "create table {parent} (id int identity constraint pk_{id} primary key, n int, \
           twice as n * 2 persisted, half as n / 2, v decimal(9, 3), \
           constraint n_{id} check (n > 0))\nGO\n\
         create table {child} (id int, parent_id int constraint fk_{id} references {parent} (id) \
           on delete cascade on update set null)\nGO\n\
         create unique index ix_{id} on {parent} (n) include (v) where n > 10\nGO\n\
         create trigger tr_{id} on {parent} after insert, delete as select 1\nGO\n\
         disable trigger tr_{id} on {parent}\nGO\n\
         insert into {parent} (n, v) values (20, 1.5)\nGO\n\
         if suser_id(N'{READER}') is null create login {READER} with password = N'{READER}', \
           check_policy = off, default_database = qd_test\nGO\n\
         if user_id(N'{READER}') is null create user {READER} for login {READER}\nGO\n\
         grant select on {parent} to {READER}\nGO\n"
    ));
    let name = format!("dbo.{parent}");
    let ran = run(&mut schema(&[&name]));
    assert_eq!((ran.code, ran.stderr.as_str()), (Some(0), ""));
    for line in [
        "id\tint\tfalse\t\\N\t\\N\t\\N\t\\N\t\\N\tidentity\t\\N\t\\N".to_owned(),
        "twice\tint\ttrue\t\\N\t\\N\t\\N\t\\N\t\\N\t\\N\tstored: ([n]*(2))\t\\N".to_owned(),
        "half\tint\ttrue\t\\N\t\\N\t\\N\t\\N\t\\N\t\\N\tvirtual: ([n]/(2))\t\\N".to_owned(),
        "v\tdecimal(9,3)\ttrue\t\\N\t\\N\t\\N\t9\t3\t\\N\t\\N\t\\N".to_owned(),
        format!("pk_{id}\tid\ttrue\ttrue\tCLUSTERED\t\\N\t\\N"),
        format!("ix_{id}\tn\ttrue\tfalse\tNONCLUSTERED\tv\t([n]>(10))"),
        format!("n_{id}\tcheck\tn\t([n]>(0))\t\\N\t\\N"),
        format!("fk_{id}\tdbo.{child}\tparent_id\tid\tcascade\tset null"),
        format!(
            "tr_{id}\tafter\tinsert, delete\tstatement\tfalse\tcreate trigger tr_{id} on \
             {parent} after insert, delete as select 1"
        ),
    ] {
        assert!(
            ran.stdout.lines().any(|printed| printed == line),
            "{line}\n\n{}",
            ran.stdout
        );
    }
    let sizes = run(&mut schema(&["dbo", "--sizes"]));
    assert_eq!((sizes.code, sizes.stderr.as_str()), (Some(0), ""));
    let row = sizes
        .stdout
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{parent}\ttable\t\\N\t")))
        .unwrap_or_else(|| panic!("{parent} in\n{}", sizes.stdout));
    let [total, data, index]: [u64; 3] = row
        .split('\t')
        .map(|n| n.parse().unwrap())
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert!(total >= data + index && data > 0 && index > 0, "{row}");
    assert!(
        ran.stdout.contains(&format!("\nTotal bytes\t{total}\n")),
        "{row} against\n{}",
        ran.stdout
    );

    let reader = url().replacen("://qd@", &format!("://{READER}@"), 1);
    let ran = run(Command::new(env!("CARGO_BIN_EXE_qd"))
        .args(["schema", "--url", &reader, &name])
        .env("QD_PASSWORD", READER)
        .stdin(Stdio::null()));
    assert_eq!(
        (ran.code, ran.stderr.as_str()),
        (
            Some(0),
            "warning: this account cannot see triggers, computed columns and checks in full; it \
             needs VIEW DEFINITION on the table\n"
        )
    );
    assert!(
        ran.stdout
            .contains("\ntwice\tint\ttrue\t\\N\t\\N\t\\N\t\\N\t\\N\t\\N\tstored\t\\N\n"),
        "{}",
        ran.stdout
    );
    let check = format!("\nn_{id}\tcheck\tn\t\\N\t\\N\t\\N\n");
    assert!(ran.stdout.contains(&check), "{}", ran.stdout);
    sql(&format!("drop table {child}; drop table {parent}"));
}

/// TLS options of SQL Server's connection strings: the hint names them.
#[test]
fn tls_errors_name_the_sql_server_options() {
    let ca = cert("ca.pem").display().to_string();
    let check =
        "select encrypt_option as tls from sys.dm_exec_connections where session_id = @@SPID";
    let base = url();
    let ran = run(&mut qd_at(&format!("{base}?encrypt=true"), &["-e", check]));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        format!(
            "error: TLS: invalid peer certificate: UnknownIssuer\nhint: {NOT_TRUSTING} does not \
             trust the CA that signed the server's certificate; add the CA file from the server's \
             provider to the URL: trustServerCertificateCA=FILE\n"
        )
    );

    let ran = run(&mut qd_at(
        &format!("{base}?encrypt=true&trustServerCertificateCA={ca}"),
        &["-e", check],
    ));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert!(
        ran.stderr
            .ends_with("\nhint: connect by the host name the certificate is for\n"),
        "{}",
        ran.stderr
    );

    let localhost = base.replace("127.0.0.1", "localhost");
    for (url, tls) in [
        (
            format!("{localhost}?encrypt=true&trustServerCertificateCA={ca}"),
            "TRUE",
        ),
        (
            format!("{base}?encrypt=true&trustServerCertificate=true"),
            "TRUE",
        ),
        (base.clone(), "FALSE"),
    ] {
        let ran = run(&mut qd_at(&url, &["-e", check, "--format", "csv"]));
        assert_eq!(ran.code, Some(0), "{url}: {}", ran.stderr);
        assert_eq!(ran.stdout, format!("tls\n{tls}\n"), "{url}");
    }
}

#[test]
fn errors_of_the_server_and_of_the_login() {
    let ran = run(&mut qd(&["-e", "select * from qd_no_such_table"]));
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(
        ran.stderr
            .starts_with("error: Invalid object name 'qd_no_such_table'. (208)"),
        "{}",
        ran.stderr
    );

    let ran = run(qd(&["-e", "select 1"]).env("QD_PASSWORD", "wrong"));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert!(ran.stderr.starts_with("error: "), "{}", ran.stderr);
    assert!(!ran.stderr.contains("wrong"), "{}", ran.stderr);
}

#[test]
fn a_saved_sql_server_connection() {
    let dir = env::temp_dir().join(format!("qd-sqlserver-conn-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let mut add = Command::new(env!("CARGO_BIN_EXE_qd"));
    add.args(["conn", "add", "ss", "--url", &url(), "--no-test"])
        .env("QD_CONFIG_DIR", &dir)
        .env_remove("QD_PASSWORD")
        .stdin(Stdio::null());
    // SAFETY: setsid is async-signal-safe and touches nothing shared with the parent.
    unsafe {
        add.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let ran = run(&mut add);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let file = fs::read_to_string(dir.join("connections.toml")).unwrap();
    assert!(file.contains("kind = \"sqlserver\"\n"), "{file}");

    let mut select = Command::new(env!("CARGO_BIN_EXE_qd"));
    select
        .args(["--conn", "ss", "-e", "select 1 as n", "--format", "csv"])
        .env("QD_CONFIG_DIR", &dir)
        .env("QD_PASSWORD", url_and_password().1)
        .stdin(Stdio::null());
    let ran = run(&mut select);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "n\n1\n");
    let _ = fs::remove_dir_all(&dir);
}
