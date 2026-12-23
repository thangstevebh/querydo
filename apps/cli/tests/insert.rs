//! `qd --format insert` with the real binary against the servers of `docker/compose.yml` and a
//! SQLite file. Runs have no terminal (`setsid`).

use std::env;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use percent_encoding::percent_decode_str;

const SECOND: &str = "--format insert takes one result for --table, and the script returns another";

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
            "qd-insert-test-{name}-{}-{}",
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

    fn file(&self, name: &str, text: &str) -> String {
        fs::write(self.0.join(name), text).unwrap();
        self.path(name)
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.0.join(name)).unwrap()
    }

    /// The file and nothing else starting with its name, such as the temporary file of `-o`.
    fn has(&self, name: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|known| known.contains(name))
            .collect();
        names.sort();
        names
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

    /// `qd --format insert --table table args`.
    fn insert(self, dir: &Dir, table: &str, args: &[&str]) -> Ran {
        let mut all = vec!["--format", "insert", "--table", table];
        all.extend_from_slice(args);
        self.run(dir, &all)
    }

    /// Runs `sql` and returns the CSV it printed; `--yes` so drops do not ask.
    fn sql(self, dir: &Dir, sql: &str) -> String {
        let ran = self.run(dir, &["-q", "--yes", "--format", "csv", "-e", sql]);
        assert_eq!(ran.code, Some(0), "{self:?}: {sql}: {}", ran.stderr);
        ran.stdout
    }

    /// An empty table: `id` the database numbers, `n`, `note`, `twice` it computes.
    fn create(self, dir: &Dir, table: &str) {
        let columns = match self {
            Self::Postgres => {
                "id int generated always as identity primary key, n int, note text,
                 twice int generated always as (n * 2) stored"
            }
            Self::MySql | Self::MariaDb => {
                "id int auto_increment primary key, n int, note varchar(40),
                 twice int generated always as (n * 2) stored"
            }
            Self::Sqlite => {
                "id integer primary key autoincrement, n int, note text,
                 twice int generated always as (n * 2) stored"
            }
            Self::SqlServer => {
                "id int identity primary key, n int, note nvarchar(40), twice as n * 2"
            }
        };
        self.sql(dir, &format!("drop table if exists {table}"));
        self.sql(dir, &format!("create table {table} ({columns})"));
    }

    fn fill(self, dir: &Dir, table: &str) {
        let rows = match self {
            Self::SqlServer => "(1, N'it''s Ánh; go'), (2, null), (3, N'')",
            _ => "(1, 'it''s Ánh; go'), (2, null), (3, '')",
        };
        self.sql(
            dir,
            &format!(
                "insert into {table} (n, note) values {rows}; delete from {table} where n = 2"
            ),
        );
        self.sql(dir, &format!("insert into {table} (n) values (4)"));
    }

    /// Where the first line of the file says the rows come from.
    fn place(self, dir: &Dir) -> String {
        if self == Self::Sqlite {
            return "app.db".to_owned();
        }
        let url = url::Url::parse(&self.url_and_password(dir).0).unwrap();
        format!(
            "{}:{}{}",
            url.host_str().unwrap(),
            url.port().unwrap(),
            url.path()
        )
    }

    fn quoted(self, name: &str) -> String {
        match self {
            Self::Postgres | Self::Sqlite => format!("\"{name}\""),
            Self::MySql | Self::MariaDb => format!("`{name}`"),
            Self::SqlServer => format!("[{name}]"),
        }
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

/// A name no other test run uses.
fn table(name: &str) -> String {
    format!("qd_cli_ins_{name}_{}", std::process::id())
}

/// The file loads into an empty table of the same shape: same rows, and the next number the
/// database hands out comes after them.
#[test]
fn a_table_goes_out_and_comes_back() {
    for database in DATABASES {
        let dir = Dir::new("trip");
        let table = table("trip");
        database.create(&dir, &table);
        database.fill(&dir, &table);
        let read = format!("select * from {table} order by id");
        let before = database.sql(&dir, &read);
        assert_eq!(before.lines().count(), 4, "{database:?}: {before}");

        let file = dir.path("out.sql");
        let ran = database.insert(&dir, &table, &["-q", "-e", &read, "-o", &file]);
        assert_eq!(
            (ran.code, ran.stdout.as_str(), ran.stderr.as_str()),
            (
                Some(0),
                "",
                "warning: 1 column left out, as the database computes it: twice\n"
            ),
            "{database:?}"
        );
        let text = dir.read("out.sql");
        let first = text.lines().next().unwrap();
        let heading = format!(
            "-- {table} from {}, written by qd at 20",
            database.place(&dir)
        );
        assert!(first.starts_with(&heading), "{database:?}: {first}");
        assert_eq!(
            first.len(),
            heading.len() + "26-12-07 02:10".len(),
            "{first}"
        );
        assert!(text.ends_with("-- 3 rows\n"), "{database:?}: {text}");
        assert!(!text.contains("twice"), "{database:?}: {text}");

        database.create(&dir, &table);
        let ran = database.run(&dir, &["-q", "-f", &file]);
        assert_eq!(ran.code, Some(0), "{database:?}: {}\n{text}", ran.stderr);
        assert_eq!(database.sql(&dir, &read), before, "{database:?}: {text}");
        database.sql(&dir, &format!("insert into {table} (n) values (9)"));
        assert_eq!(
            database.sql(&dir, &format!("select id from {table} where n = 9")),
            "id\n5\n",
            "{database:?}: {text}"
        );
        database.sql(&dir, &format!("drop table {table}"));
    }
}

/// `--table` goes into the file as typed, with the namespace only when it has one; the columns it
/// computes are found either way.
#[test]
fn the_table_is_named_as_typed() {
    for database in DATABASES {
        let dir = Dir::new("named");
        let table = table("named");
        database.create(&dir, &table);
        database.fill(&dir, &table);
        let read = format!("select n, twice from {table} order by id");
        let (name, namespace) = (
            database.quoted(&table),
            database.quoted(database.namespace()),
        );
        for (typed, written) in [
            (table.clone(), name.clone()),
            (name.clone(), name.clone()),
            (
                format!("{}.{table}", database.namespace()),
                format!("{namespace}.{name}"),
            ),
        ] {
            let ran = database.insert(&dir, &typed, &["-e", &read, "--insert-rows", "1"]);
            assert_eq!(ran.code, Some(0), "{database:?} {typed}: {}", ran.stderr);
            let statement = format!("INSERT INTO {written} ({})", database.quoted("n"));
            assert_eq!(
                ran.stdout.matches(&statement).count(),
                3,
                "{database:?} {typed}: {}",
                ran.stdout
            );
            assert!(
                ran.stderr.contains("left out"),
                "{database:?} {typed}: {}",
                ran.stderr
            );
        }

        // A table the connection does not have: every column goes out.
        let other = format!("{}.qd_elsewhere", database.namespace());
        for typed in ["qd_elsewhere", &other, "no_such_place.qd_elsewhere"] {
            let ran = database.insert(&dir, typed, &["-q", "-e", &read]);
            assert_eq!(
                (ran.code, ran.stderr.as_str()),
                (Some(0), ""),
                "{database:?} {typed}"
            );
            let columns = format!("({}, {})", database.quoted("n"), database.quoted("twice"));
            assert_eq!(
                ran.stdout.matches("INSERT INTO").count(),
                1,
                "{database:?} {typed}: {}",
                ran.stdout
            );
            assert!(
                ran.stdout.contains(&columns),
                "{database:?}: {}",
                ran.stdout
            );
        }
        database.sql(&dir, &format!("drop table {table}"));
    }
}

/// Unquoted names fold to lower case on PostgreSQL alone, and only PostgreSQL tells `Orders`
/// from `orders`.
#[test]
fn another_case_finds_the_table() {
    let dir = Dir::new("case");
    let database = Database::Sqlite;
    database.create(&dir, "Orders");
    let read = "select n, twice from orders";
    for typed in ["orders", "ORDERS", "Main.oRDERS"] {
        let ran = database.insert(&dir, typed, &["-q", "-e", read]);
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert!(ran.stderr.contains("twice"), "{typed}: {}", ran.stderr);
    }

    let database = Database::Postgres;
    let table = table("case");
    database.create(&dir, &table);
    let read = format!("select n, twice from {table}");
    let upper = table.to_uppercase();
    let ran = database.insert(&dir, &upper, &["-q", "-e", &read]);
    assert!(ran.stderr.contains("twice"), "{}", ran.stderr);
    let ran = database.insert(&dir, &format!("\"{upper}\""), &["-q", "-e", &read]);
    assert_eq!((ran.code, ran.stderr.as_str()), (Some(0), ""));
    database.sql(&dir, &format!("drop table {table}"));
}

/// The second result stops the run and no file is left.
#[test]
fn a_second_result_is_an_error() {
    for database in DATABASES {
        let dir = Dir::new("second");
        let script = dir.file(
            "two.sql",
            "select 1 as a;\n\nselect 2 as a;\nselect 3 as a;\n",
        );
        let out = dir.path("out.sql");
        let ran = database.insert(&dir, "t", &["-q", "-f", &script, "-o", &out]);
        assert_eq!(
            (ran.code, ran.stdout.as_str(), ran.stderr.as_str()),
            (
                Some(1),
                "",
                format!("{script}:3: error: {SECOND}\n").as_str()
            ),
            "{database:?}"
        );
        assert!(dir.has("out.sql").is_empty(), "{:?}", dir.has("out.sql"));

        dir.file("out.sql", "kept");
        for extra in [&[][..], &["--continue-on-error"], &["--single-transaction"]] {
            let mut args = vec!["-q", "-e", "select 1 as a; select 2 as a", "-o", &out];
            args.extend_from_slice(extra);
            let ran = database.insert(&dir, "t", &args);
            assert_eq!(
                (ran.code, ran.stderr),
                (Some(1), format!("error: {SECOND}\n")),
                "{database:?} {extra:?}"
            );
            assert_eq!(dir.read("out.sql"), "kept", "{database:?} {extra:?}");
            assert_eq!(dir.has("out.sql"), ["out.sql"], "{database:?} {extra:?}");
        }
    }
}

/// `CALL` returns several results from one statement.
#[test]
fn a_procedure_with_two_results_is_an_error() {
    let dir = Dir::new("call");
    let procedure = table("two");
    for database in [Database::MySql, Database::MariaDb] {
        database.sql(&dir, &format!("drop procedure if exists {procedure}"));
        database.sql(
            &dir,
            &format!(
                "delimiter //\ncreate procedure {procedure}() begin select 1 as a; select 2 as \
                 a; end//\n"
            ),
        );
        let call = format!("call {procedure}()");
        let ran = database.insert(&dir, "t", &["-q", "-e", &call]);
        assert_eq!(
            (ran.code, ran.stderr),
            (Some(1), format!("error: {SECOND}\n")),
            "{database:?}"
        );
        database.sql(&dir, &format!("drop procedure {procedure}"));
    }
}

/// The transaction of `--single-transaction` ends with `ROLLBACK`; without one, what ran stays.
#[test]
fn a_second_result_undoes_the_transaction() {
    let dir = Dir::new("undo");
    for database in DATABASES {
        let table = table("undo");
        database.create(&dir, &table);
        let script = format!(
            "insert into {table} (n) values (1); select n from {table}; select n from {table}; \
             insert into {table} (n) values (2)"
        );
        let count = format!("select count(*) as rows_there from {table}");
        let ran = database.insert(&dir, &table, &["-q", "--single-transaction", "-e", &script]);
        assert_eq!(ran.code, Some(1), "{database:?}: {}", ran.stderr);
        assert_eq!(
            database.sql(&dir, &count),
            "rows_there\n0\n",
            "{database:?}"
        );
        let ran = database.insert(&dir, &table, &["-q", "-e", &script]);
        assert_eq!(ran.code, Some(1), "{database:?}: {}", ran.stderr);
        assert_eq!(
            database.sql(&dir, &count),
            "rows_there\n1\n",
            "{database:?}"
        );
        database.sql(&dir, &format!("drop table {table}"));
    }
}

/// Statements that return no rows may stand around the one that does.
#[test]
fn statements_without_rows_write_nothing() {
    let dir = Dir::new("quiet");
    for database in DATABASES {
        let table = table("norows");
        database.create(&dir, &table);
        let script = format!(
            "insert into {table} (n) values (1); select n from {table} where n = 0; update \
             {table} set n = 2 where n = 1"
        );
        let ran = database.insert(&dir, &table, &["-q", "-e", &script]);
        assert_eq!(
            (ran.code, ran.stderr.as_str()),
            (Some(0), ""),
            "{database:?}"
        );
        assert!(!ran.stdout.contains("INSERT"), "{}", ran.stdout);
        assert!(ran.stdout.ends_with("-- 0 rows\n"), "{}", ran.stdout);

        let script = format!("update {table} set n = 3 where n = 2");
        let ran = database.insert(&dir, &table, &["-q", "-e", &script]);
        assert_eq!((ran.code, ran.stdout.as_str()), (Some(0), ""));
        database.sql(&dir, &format!("drop table {table}"));
    }
}

/// A result no `INSERT` can hold is not a failure to write.
#[test]
fn a_result_no_insert_can_hold() {
    let dir = Dir::new("refused");
    let out = dir.path("out.sql");
    let refused = |database: Database, table: &str, sql: &str, message: &str| {
        let ran = database.insert(&dir, table, &["-q", "-e", sql, "-o", &out]);
        assert_eq!(
            (ran.code, ran.stdout.as_str(), ran.stderr.as_str()),
            (Some(1), "", format!("error: {message}\n").as_str()),
            "{database:?}: {sql}"
        );
        assert!(dir.has("out.sql").is_empty(), "{database:?}: {sql}");
    };
    refused(
        Database::SqlServer,
        "t",
        "select 1 as a, 2",
        "column 2 of the result has no name to insert into",
    );
    for database in DATABASES {
        refused(
            database,
            "t",
            "select 1 as a, 2 as a",
            "two columns of the result are named a, and an INSERT takes each once",
        );
        let table = table("only");
        database.create(&dir, &table);
        refused(
            database,
            &table,
            &format!("select twice from {table}"),
            "the result has no column an INSERT can write",
        );
        database.sql(&dir, &format!("drop table {table}"));
    }
}

/// The server's own errors read as they do in other formats.
#[test]
fn a_failed_statement_leaves_no_file() {
    let dir = Dir::new("failed");
    let out = dir.path("out.sql");
    for database in DATABASES {
        let ran = database.insert(
            &dir,
            "t",
            &["-q", "-e", "select * from qd_no_such_table", "-o", &out],
        );
        assert_eq!(ran.code, Some(1), "{database:?}: {}", ran.stderr);
        assert!(ran.stderr.contains("qd_no_such_table"), "{}", ran.stderr);
        assert!(!ran.stderr.contains("cannot write"), "{}", ran.stderr);
        assert!(dir.has("out.sql").is_empty(), "{database:?}");
    }
}

/// Nothing listens on port 1: a connection would end with exit code 3.
#[test]
fn usage_errors_come_before_connecting() {
    let dir = Dir::new("usage");
    let closed = "postgres://qd@127.0.0.1:1/qd_test";
    for (args, message) in [
        (
            &["--format", "insert"][..],
            "--format insert needs --table, the table to insert into",
        ),
        (&["--table", "t"], "--table applies to --format insert"),
        (
            &["--table", "t", "--format", "csv"],
            "--table applies to --format insert",
        ),
        (
            &["--insert-rows", "5"],
            "--insert-rows applies to --format insert",
        ),
        (
            &["--table", "t", "--format", "insert", "--null", "x"],
            "--null applies to --format table, tsv and csv",
        ),
        (
            &["--table", "t", "--format", "insert", "--bom"],
            "--bom applies to",
        ),
        (
            &["--table", "t", "--format", "insert", "--no-header"],
            "--no-header applies to",
        ),
        (
            &["--table", "t", "--format", "insert", "--insert-rows", "0"],
            "invalid value '0' for '--insert-rows <N>'",
        ),
        (
            &["--table", "a b", "--format", "insert"],
            "cannot read --table",
        ),
        (
            &["--table", "", "--format", "insert"],
            "cannot read --table",
        ),
        (
            &["--table", "a.b.c", "--format", "insert"],
            "cannot read --table",
        ),
        (
            &["--table", "\"a", "--format", "insert"],
            "cannot read --table",
        ),
    ] {
        let mut all = vec!["--url", closed, "-e", "select 1"];
        all.extend_from_slice(args);
        let ran = run(&mut qd(&dir, &all));
        assert_eq!(ran.code, Some(2), "{args:?}: {}", ran.stderr);
        assert!(ran.stderr.contains(message), "{args:?}: {}", ran.stderr);
        assert!(ran.stdout.is_empty(), "{args:?}: {}", ran.stdout);
    }
    let insert = ["--format", "insert", "--table", "t", "-e", "select 1"];
    let mut all = vec!["--url", closed];
    all.extend_from_slice(&insert);
    let ran = run(&mut qd(&dir, &all));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);

    for args in [
        &["schema", "--url", closed, "--format", "insert"][..],
        &["conn", "list", "--format", "insert"],
    ] {
        let ran = run(&mut qd(&dir, args));
        assert_eq!(ran.code, Some(2), "{args:?}: {}", ran.stderr);
        assert!(
            ran.stderr
                .contains("[possible values: table, tsv, csv, json, jsonl]"),
            "{args:?}: {}",
            ran.stderr
        );
    }
}

/// `.sql` says nothing about the format.
#[test]
fn a_sql_file_name_alone_stays_tsv() {
    let dir = Dir::new("tsv");
    let out = dir.path("out.sql");
    let ran = Database::Sqlite.run(&dir, &["-q", "-e", "select 1 as a", "-o", &out]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(dir.read("out.sql"), "a\n1\n");
}

/// The first line names the saved connection; with `--url` the place, without the user.
#[test]
fn the_first_line_holds_no_user() {
    let dir = Dir::new("first");
    let database = Database::Sqlite;
    let (url, _) = database.url_and_password(&dir);
    let ran = run(&mut qd(&dir, &["conn", "add", "my lite", "--url", &url]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let select = [
        "-q",
        "--format",
        "insert",
        "--table",
        "t",
        "-e",
        "select 1 as a",
    ];
    let mut args = vec!["--conn", "MY LITE"];
    args.extend_from_slice(&select);
    let ran = run(&mut qd(&dir, &args));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        ran.stdout
            .starts_with("-- t from my lite, written by qd at 20"),
        "{}",
        ran.stdout
    );

    let database = Database::Postgres;
    let (url, password) = database.url_and_password(&dir);
    let mut with_password = url::Url::parse(&url).unwrap();
    with_password.set_password(Some(&password)).unwrap();
    let user = with_password.username().to_owned();
    let mut args = vec!["--url", with_password.as_str()];
    args.extend_from_slice(&select);
    let ran = run(&mut qd(&dir, &args));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let first = ran.stdout.lines().next().unwrap();
    assert!(!first.contains(&format!("{user}@")) && !first.contains(&format!(":{password}")));
    assert!(
        first.starts_with(&format!(
            "-- t from {}, written by qd",
            database.place(&dir)
        )),
        "{first}"
    );
}

/// The file stays readable when the name of the table holds a line break.
#[test]
fn an_odd_name_stays_in_its_comment() {
    let dir = Dir::new("odd");
    let database = Database::Sqlite;
    let table = "\"a\ndrop table t; --\"";
    database.sql(&dir, &format!("create table {table} (n int)"));
    database.sql(&dir, &format!("insert into {table} values (1)"));
    let out = dir.path("out.sql");
    let read = format!("select n from {table}");
    let ran = database.insert(&dir, table, &["-q", "-e", &read, "-o", &out]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let text = dir.read("out.sql");
    assert!(text.lines().nth(1).unwrap().starts_with("INSERT"), "{text}");
    database.sql(&dir, &format!("delete from {table}"));
    let ran = database.run(&dir, &["-q", "-f", &out]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(database.sql(&dir, &read), "n\n1\n");
}

#[test]
fn a_read_only_run_exports() {
    let dir = Dir::new("read-only");
    for database in DATABASES {
        let table = table("ro");
        database.create(&dir, &table);
        database.fill(&dir, &table);
        let read = format!("select * from {table}");
        let ran = database.insert(&dir, &table, &["-q", "--read-only", "-e", &read]);
        assert_eq!(ran.code, Some(0), "{database:?}: {}", ran.stderr);
        assert!(ran.stdout.ends_with("-- 3 rows\n"), "{}", ran.stdout);
        database.sql(&dir, &format!("drop table {table}"));
    }
}

/// Rows per statement: the number asked for, and the rest in the last one.
#[test]
fn rows_per_statement() {
    let dir = Dir::new("rows");
    let sql = "with recursive r(n) as (select 1 union all select n + 1 from r where n < 2500) \
               select n from r";
    for (rows, statements) in [
        (None, 3),
        (Some("1"), 2500),
        (Some("900"), 3),
        (Some("9999"), 3),
    ] {
        let mut args = vec!["-q", "-e", sql];
        if let Some(rows) = rows {
            args.extend_from_slice(&["--insert-rows", rows]);
        }
        let ran = Database::Sqlite.insert(&dir, "t", &args);
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert_eq!(
            ran.stdout.matches("INSERT INTO").count(),
            statements,
            "{rows:?}"
        );
        assert!(ran.stdout.ends_with("-- 2,500 rows\n"));
    }
}

/// A closed pipe ends quietly, as in other formats.
#[test]
fn a_closed_pipe_ends_quietly() {
    let dir = Dir::new("pipe");
    let (url, _) = Database::Sqlite.url_and_password(&dir);
    let sql = "with recursive r(n) as (select 1 union all select n + 1 from r where n < 200000) \
               select n from r";
    let args = [
        "--url", &url, "-q", "--format", "insert", "--table", "t", "-e", sql,
    ];
    let mut child = qd(&dir, &args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(141));
    assert_eq!(String::from_utf8(output.stderr).unwrap(), "");
}
