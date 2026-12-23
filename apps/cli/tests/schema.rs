//! `qd schema` with the real binary against PostgreSQL 18, MySQL 8.4 and MariaDB 11.8 of
//! `docker/compose.yml`, and a SQLite file.

use std::env;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use percent_encoding::percent_decode_str;

/// Made for these tests and nothing else, so other tests' tables never show.
const NAMESPACE: &str = "qd_cli_schema";

#[derive(Debug, Clone, Copy)]
enum Server {
    Postgres,
    MySql,
    MariaDb,
}

impl Server {
    /// Test-only defaults of `docker/compose.yml`.
    fn test_url(self, root: bool) -> String {
        let (var, default) = match (self, root) {
            (Self::Postgres, _) => (
                "QD_TEST_POSTGRES_URL",
                "postgres://qd:qd_test@127.0.0.1:55432/qd_test",
            ),
            (Self::MySql, false) => (
                "QD_TEST_MYSQL_URL",
                "mysql://qd:qd_test@127.0.0.1:53306/qd_test",
            ),
            (Self::MySql, true) => (
                "QD_TEST_MYSQL_ROOT_URL",
                "mysql://root:qd_test@127.0.0.1:53306/qd_test",
            ),
            (Self::MariaDb, false) => (
                "QD_TEST_MARIADB_URL",
                "mysql://qd:qd_test@127.0.0.1:53307/qd_test",
            ),
            (Self::MariaDb, true) => (
                "QD_TEST_MARIADB_ROOT_URL",
                "mysql://root:qd_test@127.0.0.1:53307/qd_test",
            ),
        };
        env::var(var).unwrap_or_else(|_| default.to_owned())
    }

    /// The URL without its password, and the password: runs pass it in `QD_PASSWORD`.
    fn url_and_password(self, root: bool) -> (String, String) {
        let mut parsed = url::Url::parse(&self.test_url(root)).expect("the test URL is not a URL");
        let password = percent_decode_str(parsed.password().unwrap_or(""))
            .decode_utf8()
            .unwrap()
            .into_owned();
        parsed.set_password(None).unwrap();
        if root && matches!(self, Self::MySql) {
            // MySQL 8.4 wants the full password exchange from root without TLS.
            parsed.set_query(Some("get_server_public_key=on"));
        }
        (parsed.to_string(), password)
    }

    /// The tables of `qd_cli_schema`. MySQL needs `root` to create a database (`qd` may not).
    fn build(self) {
        let statements = match self {
            Self::Postgres => format!(
                "drop schema if exists {NAMESPACE} cascade;
                 create schema {NAMESPACE};
                 create table {NAMESPACE}.parent (id integer primary key, code varchar(20) not null unique);
                 create table {NAMESPACE}.\"Odd.Name s\" (
                   id bigint generated always as identity primary key,
                   parent_id integer not null references {NAMESPACE}.parent (id) on delete cascade,
                   note varchar(40) collate \"C\" default 'none',
                   qty integer check (qty > 0),
                   price numeric(10, 2),
                   total numeric(12, 2) generated always as (price * qty) stored);
                 create index odd_note on {NAMESPACE}.\"Odd.Name s\" (lower(note));
                 create unique index odd_part on {NAMESPACE}.\"Odd.Name s\" (qty) include (note, price)
                   where qty > 10;
                 create function {NAMESPACE}.touch() returns trigger language plpgsql as
                   $$ begin return new; end $$;
                 create trigger odd_touch before insert or update on {NAMESPACE}.\"Odd.Name s\"
                   for each row execute function {NAMESPACE}.touch();
                 create trigger odd_off after truncate on {NAMESPACE}.\"Odd.Name s\"
                   for each statement execute function {NAMESPACE}.touch();
                 alter table {NAMESPACE}.\"Odd.Name s\" disable trigger odd_off;
                 comment on table {NAMESPACE}.parent is 'the parents';
                 comment on column {NAMESPACE}.\"Odd.Name s\".note is 'free text';
                 create view {NAMESPACE}.v as select id from {NAMESPACE}.parent;"
            ),
            Self::MySql | Self::MariaDb => format!(
                "drop database if exists {NAMESPACE};
                 create database {NAMESPACE};
                 grant all on {NAMESPACE}.* to 'qd'@'%';
                 create table {NAMESPACE}.parent (id integer primary key, code varchar(20) not null unique) comment 'the parents';
                 create table {NAMESPACE}.`Odd.Name s` (
                   id bigint not null auto_increment primary key,
                   parent_id integer not null,
                   note varchar(40) default 'none' comment 'free text',
                   qty integer,
                   price decimal(10, 2),
                   total decimal(12, 2) generated always as (price * qty) stored,
                   constraint odd_parent foreign key (parent_id) references {NAMESPACE}.parent (id)
                     on delete cascade on update restrict,
                   constraint odd_qty check (qty > 0),
                   index odd_note (note));
                 create trigger {NAMESPACE}.odd_touch before insert on {NAMESPACE}.`Odd.Name s`
                   for each row set new.qty = coalesce(new.qty, 1);
                 create view {NAMESPACE}.v as select id from {NAMESPACE}.parent;"
            ),
        };
        let (url, password) = self.url_and_password(true);
        let ran = run(Command::new(env!("CARGO_BIN_EXE_qd"))
            .args(["-q", "--yes", "--url", &url, "-e", &statements])
            .env("QD_PASSWORD", password)
            .stdin(Stdio::null()));
        assert_eq!(
            ran.code,
            Some(0),
            "cannot build the {self:?} tables: {}; start the databases with \
             `docker compose -f docker/compose.yml up -d --wait`",
            ran.stderr
        );
    }

    fn schema(self, args: &[&str]) -> Ran {
        let (url, password) = self.url_and_password(false);
        run(qd_schema(&url, args).env("QD_PASSWORD", password))
    }

    /// `qd_cli_schema.<the odd table>`, quoted as the dialect quotes it.
    fn odd_table(self) -> String {
        match self {
            Self::Postgres => format!("{NAMESPACE}.\"Odd.Name s\""),
            Self::MySql | Self::MariaDb => format!("{NAMESPACE}.`Odd.Name s`"),
        }
    }
}

/// No terminal (`setsid`): a server asking for a password gets none.
fn qd_schema(url: &str, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
    command
        .args(["schema", "--url", url])
        .args(args)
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

/// `line` without the value of a property that changes from run to run.
fn steady(line: &str) -> &str {
    const CHANGE: [&str; 6] = [
        "Estimated rows",
        "Total bytes",
        "Data bytes",
        "Index bytes",
        "Created",
        "Modified",
    ];
    CHANGE
        .into_iter()
        .find(|name| line.starts_with(&format!("{name}\t")))
        .unwrap_or(line)
}

/// Each run as its command line, exit code, stderr and stdout, for a snapshot.
fn render(runs: &[(String, Ran)]) -> String {
    let mut text = String::new();
    for (args, ran) in runs {
        text.push_str(&format!("── qd schema {args} → {:?}\n", ran.code));
        if !ran.stderr.is_empty() {
            text.push_str(&format!("stderr: {}", ran.stderr));
        }
        for line in ran.stdout.lines() {
            text.push_str(steady(line));
            text.push('\n');
        }
        text.push('\n');
    }
    text
}

fn server_runs(server: Server) -> String {
    server.build();
    let namespaces = server.schema(&[]);
    assert_eq!(namespaces.code, Some(0), "{}", namespaces.stderr);
    assert!(
        namespaces.stdout.starts_with("name\tdefault\n")
            && namespaces
                .stdout
                .contains(&format!("\n{NAMESPACE}\tfalse\n")),
        "{}",
        namespaces.stdout
    );
    check_sizes(server.schema(&[NAMESPACE, "--sizes"]), |relation| {
        server.schema(&[&format!("{NAMESPACE}.{relation}")])
    });
    let odd = server.odd_table();
    let missing = format!("{NAMESPACE}.nope");
    let parent = format!("{NAMESPACE}.parent");
    let view = format!("{NAMESPACE}.v");
    let runs: Vec<(String, Ran)> = [
        vec![NAMESPACE],
        vec![&odd],
        vec![&parent],
        vec![&view],
        vec![&odd, "--ddl"],
        vec![&missing],
        vec!["qd_cli_no_such_namespace"],
    ]
    .into_iter()
    .map(|args| (args.join(" "), server.schema(&args)))
    .collect();
    render(&runs)
}

/// `qd schema NAMESPACE --sizes`: the three columns after the others, a number for each table that
/// is `Total bytes` of its properties, and none for the view `v`.
fn check_sizes(ran: Ran, properties: impl Fn(&str) -> Ran) {
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stderr, "");
    let mut lines = ran.stdout.lines();
    assert_eq!(
        lines.next(),
        Some("name\tkind\tcomment\ttotal_bytes\tdata_bytes\tindex_bytes")
    );
    let mut tables = 0;
    for line in lines {
        let cells: Vec<&str> = line.split('\t').collect();
        let [name, kind, _, total, data, index] = cells[..] else {
            panic!("six cells in {line:?}");
        };
        if kind == "view" {
            assert_eq!([total, data, index], ["\\N"; 3], "{line}");
            continue;
        }
        tables += 1;
        let numbers: Vec<u64> = [total, data, index]
            .iter()
            .map(|n| n.parse().unwrap_or_else(|_| panic!("a number in {line:?}")))
            .collect();
        assert!(
            numbers[0] >= numbers[1] && numbers[0] >= numbers[2],
            "{line}"
        );
        if name == "parent" {
            let shown = properties(name);
            assert!(
                shown.stdout.contains(&format!("\nTotal bytes\t{total}\n")),
                "{line} against\n{}",
                shown.stdout
            );
        }
    }
    assert_eq!(tables, 2, "{}", ran.stdout);
}

#[test]
fn postgres() {
    insta::assert_snapshot!(server_runs(Server::Postgres));
}

#[test]
fn mysql() {
    insta::assert_snapshot!(server_runs(Server::MySql));
}

#[test]
fn mariadb() {
    insta::assert_snapshot!(server_runs(Server::MariaDb));
}

/// An account with `SELECT` alone. Both servers leave the trigger out, and `qd` says why; MariaDB
/// also lists the foreign key without its rules, and `qd` says so.
#[test]
fn an_account_that_may_only_read() {
    const READER: &str = "qd_cli_reader";
    let namespace = format!("{NAMESPACE}_ro");
    for server in [Server::MySql, Server::MariaDb] {
        let (url, password) = server.url_and_password(true);
        let statements = format!(
            "drop database if exists {namespace};
             create database {namespace};
             create table {namespace}.parent (id integer primary key);
             create table {namespace}.child (
               parent_id integer,
               constraint child_parent foreign key (parent_id) references {namespace}.parent (id)
                 on delete cascade);
             create trigger {namespace}.child_touch before insert on {namespace}.child
               for each row set new.parent_id = 1;
             create user if not exists '{READER}'@'%' identified by '{READER}';
             grant select on {namespace}.* to '{READER}'@'%';"
        );
        let ran = run(Command::new(env!("CARGO_BIN_EXE_qd"))
            .args(["-q", "--yes", "--url", &url, "-e", &statements])
            .env("QD_PASSWORD", password)
            .stdin(Stdio::null()));
        assert_eq!(ran.code, Some(0), "{server:?}: {}", ran.stderr);

        let mut reader = url::Url::parse(&url).unwrap();
        reader.set_username(READER).unwrap();
        reader.set_path(&namespace);
        let child = format!("{namespace}.child");
        let mut command = qd_schema(reader.as_str(), &[&child]);
        let ran = run(command.env("QD_PASSWORD", READER));
        assert_eq!(ran.code, Some(0), "{server:?}: {}", ran.stderr);
        let triggers = "warning: this account cannot see triggers; it needs the TRIGGER \
                        privilege on the table\n";
        let (rules, warning) = match server {
            Server::MariaDb => (
                "\\N\t\\N",
                "warning: this account cannot see ON DELETE and ON UPDATE; MariaDB shows them only \
                 with more than SELECT on the table\n",
            ),
            _ => ("cascade\tno action", ""),
        };
        assert_eq!(ran.stderr, format!("{triggers}{warning}"), "{server:?}");
        let key =
            format!("child_parent\tforeign key\tparent_id\t{namespace}.parent (id)\t{rules}\n");
        assert!(ran.stdout.contains(&key), "{server:?}: {}", ran.stdout);
        assert!(!ran.stdout.contains("child_touch"), "{}", ran.stdout);
    }
}

/// A folder of its own for each test, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("qd-schema-test-{}-{name}", std::process::id()));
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

fn sqlite_file(dir: &TempDir) -> String {
    let file = dir.path("app.db");
    let ran = run(Command::new(env!("CARGO_BIN_EXE_qd"))
        .args([
            "-q",
            "--url",
            &format!("sqlite://{}?mode=rwc", file.display()),
            "-e",
            "create table parent (id integer primary key, code text not null unique);
             create table \"Odd.Name s\" (
               id integer primary key autoincrement,
               parent_id integer not null references parent (id) on delete set null,
               note text collate nocase default 'none',
               qty integer check (qty > 0),
               total integer generated always as (qty * 2) virtual);
             create index odd_note on \"Odd.Name s\" (note) where qty > 10;
             create trigger odd_touch after delete on \"Odd.Name s\" begin select 1; end;
             create view v as select id from parent;",
        ])
        .stdin(Stdio::null()));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    format!("sqlite://{}", file.display())
}

#[test]
fn sqlite() {
    let dir = TempDir::new("sqlite");
    let url = sqlite_file(&dir);
    let runs: Vec<(String, Ran)> = [
        vec![],
        vec!["main"],
        vec![r#"main."Odd.Name s""#],
        vec!["main.[Odd.Name s]"],
        vec!["main.parent"],
        vec![r#"main."Odd.Name s""#, "--ddl"],
        vec!["main.nope"],
        vec!["temp2"],
    ]
    .into_iter()
    .map(|args| (args.join(" "), run(&mut qd_schema(&url, &args))))
    .collect();
    insta::assert_snapshot!(render(&runs));
}

#[test]
fn sqlite_sizes() {
    let dir = TempDir::new("sizes");
    let url = sqlite_file(&dir);
    check_sizes(
        run(&mut qd_schema(&url, &["main", "--sizes"])),
        |relation| run(&mut qd_schema(&url, &[&format!("main.{relation}")])),
    );
    let json = run(&mut qd_schema(
        &url,
        &["main", "--sizes", "--format", "json"],
    ));
    assert_eq!(json.code, Some(0), "{}", json.stderr);
    assert!(
        json.stdout.contains(
            "{\"name\":\"parent\",\"kind\":\"table\",\"comment\":null,\"total_bytes\":8192,\
             \"data_bytes\":4096,\"index_bytes\":4096}"
        ),
        "bytes are numbers in JSON: {}",
        json.stdout
    );
    assert!(
        json.stdout.contains("\"total_bytes\":null"),
        "{}",
        json.stdout
    );
}

/// A size read that fails, here on a lock it cannot see coming (the index of a partition), leaves
/// the names printed with empty sizes, an error on stderr and exit code 1.
#[test]
fn a_failed_size_read_still_lists_the_tables() {
    let namespace = "qd_cli_sizes_lock";
    let (url, password) = Server::Postgres.url_and_password(false);
    let qd = |sql: &str| {
        run(Command::new(env!("CARGO_BIN_EXE_qd"))
            .args(["-q", "--yes", "--format", "tsv", "--url", &url, "-e", sql])
            .env("QD_PASSWORD", &password)
            .stdin(Stdio::null()))
    };
    let built = qd(&format!(
        "drop schema if exists {namespace} cascade;
         create schema {namespace};
         create table {namespace}.parted (id integer primary key) partition by range (id);
         create table {namespace}.parted_1 partition of {namespace}.parted
           for values from (0) to (10);"
    ));
    assert_eq!(built.code, Some(0), "{}", built.stderr);
    let mut locker = Command::new(env!("CARGO_BIN_EXE_qd"))
        .args(["-q", "--yes", "--url", &url, "-e"])
        .arg(format!(
            "begin; reindex index {namespace}.parted_1_pkey; select pg_sleep(4); rollback;"
        ))
        .env("QD_PASSWORD", &password)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("run qd");
    let held = format!(
        "select count(*) from pg_locks where relation = '{namespace}.parted_1_pkey'::regclass \
         and mode = 'AccessExclusiveLock' and granted"
    );
    let started = std::time::Instant::now();
    while qd(&held).stdout.lines().nth(1) != Some("1") {
        assert!(started.elapsed().as_secs() < 3, "the lock never came");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let ran = run(qd_schema(&url, &[namespace, "--sizes"]).env("QD_PASSWORD", &password));
    locker.wait().expect("the locker ends");
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(
        ran.stderr
            .starts_with("error: cannot read the table sizes: canceling statement due to lock"),
        "{}",
        ran.stderr
    );
    assert_eq!(
        ran.stdout,
        "name\tkind\tcomment\ttotal_bytes\tdata_bytes\tindex_bytes\n\
         parted\ttable\t\\N\t\\N\t\\N\t\\N\n"
    );
}

/// One statement's sets in every format: tables apart by a blank line, a header per set in CSV
/// and TSV, an array per set in JSON.
#[test]
fn every_format() {
    let dir = TempDir::new("formats");
    let url = sqlite_file(&dir);
    let runs: Vec<(String, Ran)> = ["table", "tsv", "csv", "json", "jsonl"]
        .into_iter()
        .map(|format| {
            let args = ["main.parent", "--format", format];
            (args.join(" "), run(&mut qd_schema(&url, &args)))
        })
        .collect();
    insta::assert_snapshot!(render(&runs));
}

#[test]
fn a_saved_connection() {
    let dir = TempDir::new("conn");
    let url = sqlite_file(&dir);
    let config = dir.path("config");
    let qd = |args: &[&str]| {
        run(Command::new(env!("CARGO_BIN_EXE_qd"))
            .args(args)
            .env("QD_CONFIG_DIR", &config)
            .env_remove("QD_PASSWORD")
            .stdin(Stdio::null()))
    };
    let added = qd(&["conn", "add", "lite", "--url", &url]);
    assert_eq!(added.code, Some(0), "{}", added.stderr);
    let ran = qd(&["schema", "--conn", "LITE", "main", "--format", "csv"]);
    assert_eq!(
        (ran.code, ran.stdout.as_str(), ran.stderr.as_str()),
        (
            Some(0),
            "name,kind,comment\nOdd.Name s,table,\nparent,table,\nv,view,\n",
            ""
        )
    );
    let ran = qd(&["schema", "--conn", "nope"]);
    assert_eq!(ran.code, Some(2));
    assert!(ran.stderr.contains("see `qd conn list`"), "{}", ran.stderr);
}

/// A name `qd` cannot read, or `--ddl` without a relation, fails before connecting: nothing
/// listens on port 1, so a connection would end with exit code 3.
#[test]
fn usage_errors_come_before_connecting() {
    let closed = "postgres://qd@127.0.0.1:1/qd_test";
    for args in [
        &["a b"][..],
        &["a.b.c"],
        &[r#""unterminated"#],
        &["public", "--ddl"],
        &["--ddl"],
        &["--sizes"],
        &["public.t", "--sizes"],
    ] {
        let ran = run(&mut qd_schema(closed, args));
        assert_eq!(ran.code, Some(2), "{args:?}: {}", ran.stderr);
        assert!(ran.stdout.is_empty());
    }
    let ran = run(&mut qd_schema(closed, &["a b"]));
    assert_eq!(
        ran.stderr,
        "error: cannot read the name \"a b\": give NAMESPACE or NAMESPACE.RELATION, and quote \
         a name with a dot, a space or other special characters, e.g. \"my.schema\".\"my table\"\n"
    );
    let ran = run(&mut qd_schema(closed, &["public.t", "--sizes"]));
    assert_eq!(ran.stderr, "error: --sizes needs NAMESPACE\n");
    let ran = run(&mut qd_schema(closed, &[]));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);

    let ran = run(Command::new(env!("CARGO_BIN_EXE_qd"))
        .args(["schema", "--url", closed, "--conn", "a"])
        .stdin(Stdio::null()));
    assert_eq!(ran.code, Some(2));
    let ran = run(Command::new(env!("CARGO_BIN_EXE_qd"))
        .args(["schema"])
        .stdin(Stdio::null()));
    assert_eq!(ran.code, Some(2));
}

#[test]
fn a_refused_password_is_a_connection_error() {
    for server in [Server::Postgres, Server::MySql] {
        let (url, _) = server.url_and_password(false);
        let ran = run(qd_schema(&url, &[]).env("QD_PASSWORD", "not the password"));
        assert_eq!(ran.code, Some(3), "{server:?}: {}", ran.stderr);
        assert!(ran.stdout.is_empty());
        let ran = run(&mut qd_schema(&url, &[]));
        assert_eq!(ran.code, Some(3), "{server:?}: {}", ran.stderr);
        assert!(
            ran.stderr.contains("set QD_PASSWORD"),
            "{server:?}: {}",
            ran.stderr
        );
    }
}
