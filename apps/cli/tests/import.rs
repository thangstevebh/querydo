//! `qd import` with the real binary against the five databases of `docker/compose.yml` and a SQLite
//! file. Runs have no terminal (`setsid`).

use std::env;
use std::fs;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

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

/// A folder of its own, removed on drop: the SQLite file, CSV files, `QD_CONFIG_DIR`.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = env::temp_dir().join(format!(
            "qd-import-test-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str, bytes: impl AsRef<[u8]>) -> String {
        let path = self.0.join(name);
        fs::write(&path, bytes).unwrap();
        path.display().to_string()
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
                let path = dir.0.join("import.db");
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

    /// `qd` with `args`, the password in `QD_PASSWORD`, no terminal.
    fn qd(self, dir: &Dir, args: &[&str]) -> Command {
        let (_, password) = self.url_and_password(dir);
        let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
        command
            .args(args)
            .env("QD_PASSWORD", password)
            .env("QD_CONFIG_DIR", &dir.0)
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

    fn import(self, dir: &Dir, table: &str, args: &[&str]) -> Command {
        let (url, _) = self.url_and_password(dir);
        let mut all = vec!["import", "--url", &url, "--table", table];
        all.extend_from_slice(args);
        self.qd(dir, &all)
    }

    /// Runs `sql` and returns the CSV it printed; `--yes` so drops do not ask.
    fn sql(self, dir: &Dir, sql: &str) -> String {
        let (url, _) = self.url_and_password(dir);
        let ran = run(&mut self.qd(dir, &["--url", &url, "--yes", "--format", "csv", "-e", sql]));
        assert_eq!(ran.code, Some(0), "{self:?}: {sql}: {}", ran.stderr);
        ran.stdout
    }

    /// The table as `qd import` names it: in the connection's default namespace.
    fn shown(self, table: &str) -> String {
        let namespace = match self {
            Self::Postgres => "public",
            Self::MySql | Self::MariaDb => "qd_test",
            Self::Sqlite => "main",
            Self::SqlServer => "dbo",
        };
        format!("{namespace}.{table}")
    }

    /// `id`, `name`, `qty`, and `note` with a default.
    fn create(self, dir: &Dir, table: &str) {
        let text = match self {
            Self::SqlServer => "nvarchar",
            _ => "varchar",
        };
        self.sql(dir, &format!("drop table if exists {table}"));
        self.sql(
            dir,
            &format!(
                "create table {table} (id int primary key, name {text}(40), qty int, note \
                 {text}(20) default 'x')"
            ),
        );
    }

    fn count(self, dir: &Dir, table: &str) -> String {
        self.sql(dir, &format!("select count(*) as n from {table}"))
    }

    /// Statements of other sessions running now: on PostgreSQL and SQL Server those waiting in
    /// a sleep; on MySQL and MariaDB those whose text starts with `text`.
    fn sleeping(self, dir: &Dir, text: &str) -> i64 {
        let sql = match self {
            Self::Postgres => {
                "select count(*) as n from pg_stat_activity where wait_event = 'PgSleep'".to_owned()
            }
            // A statement that returns rows runs prepared, as `Execute`.
            Self::MySql | Self::MariaDb => format!(
                "select count(*) as n from information_schema.processlist where command in \
                 ('Query', 'Execute') and id <> connection_id() and info like '{}%'",
                text.replace('\'', "''")
            ),
            Self::SqlServer => {
                "select count(*) as n from sys.dm_exec_requests where wait_type = 'WAITFOR'"
                    .to_owned()
            }
            Self::Sqlite => return 1,
        };
        self.sql(dir, &sql).lines().nth(1).unwrap().parse().unwrap()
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

fn table_name(name: &str) -> String {
    format!("qd_cli_import_{name}_{}", std::process::id())
}

/// Matching by name without regard to case, a column of the file the table lacks, quotes,
/// a line break in a cell, empty for NULL and `""` for empty text; then `--no-header`,
/// `--delimiter` and `--null`.
#[test]
fn a_file_goes_in_whole_on_every_database() {
    let dir = Dir::new("whole");
    let file = dir.file(
        "rows.csv",
        "ID,Name,qty,extra\n1,\"Ánh, \"\"quoted\"\"\",3,z\n2,,4,z\n3,\"\",,z\n4,\"two\nlines\",5,z\n",
    );
    let more = dir.file("more.csv", "5;NULL;6;n5\n6;e;NULL;n6\n");
    let table = table_name("whole");
    for database in DATABASES {
        database.create(&dir, &table);
        let shown = database.shown(&table);
        let ran = run(&mut database.import(&dir, &table, &[&file]));
        assert_eq!(ran.code, Some(0), "{database:?}: {}", ran.stderr);
        let lines: Vec<&str> = ran.stderr.lines().collect();
        assert_eq!(
            lines[..2],
            [
                format!("warning: 1 column of the file skipped, not in {shown}: extra"),
                format!("warning: 1 column of {shown} not in the file gets its default: note"),
            ],
            "{database:?}: {}",
            ran.stderr
        );
        assert!(
            lines[2].starts_with(&format!("Imported 4 rows into {shown} in ")),
            "{database:?}: {}",
            ran.stderr
        );
        assert_eq!(lines.len(), 3, "{database:?}: {}", ran.stderr);
        assert_eq!(ran.stdout, "");

        let ran = run(&mut database.import(
            &dir,
            &table,
            &["--no-header", "--delimiter", ";", "--null", "NULL", &more],
        ));
        assert_eq!(ran.code, Some(0), "{database:?}: {}", ran.stderr);
        assert!(
            ran.stderr
                .starts_with(&format!("Imported 2 rows into {shown} in ")),
            "{database:?}: {}",
            ran.stderr
        );
        assert_eq!(
            database.sql(
                &dir,
                &format!("select id, name, qty, note from {table} order by id")
            ),
            "id,name,qty,note\n1,\"Ánh, \"\"quoted\"\"\",3,x\n2,,4,x\n3,\"\",,x\n4,\"two\nlines\",\
             5,x\n5,,6,n5\n6,e,,n6\n",
            "{database:?}"
        );
        database.sql(&dir, &format!("drop table {table}"));
    }
}

/// The first row the server refuses stops the import and rolls back every batch before it; the
/// error names the line in the file.
#[test]
fn the_first_bad_row_rolls_everything_back() {
    let dir = Dir::new("bad-row");
    let mut text = String::from("id,name,qty\n");
    for id in 1..=2_500 {
        text.push_str(&format!("{id},n{id},{id}\n"));
    }
    text.push_str("1,again,1\n");
    let file = dir.file("rows.csv", &text);
    let table = table_name("bad");
    for database in DATABASES {
        database.create(&dir, &table);
        let shown = database.shown(&table);
        let ran = run(&mut database.import(&dir, &table, &[&file]));
        assert_eq!(ran.code, Some(1), "{database:?}: {}", ran.stderr);
        assert!(
            ran.stderr.contains(&format!("error: {file}: line 2502")),
            "{database:?}: {}",
            ran.stderr
        );
        assert!(
            ran.stderr
                .ends_with(&format!("\nNothing was imported: {shown} is unchanged.\n")),
            "{database:?}: {}",
            ran.stderr
        );
        assert_eq!(database.count(&dir, &table), "n\n0\n", "{database:?}");

        // A record with another number of cells never reaches the server.
        let cells = dir.file("cells.csv", "id,name,qty\n1,a,1\n2,b\n");
        let ran = run(&mut database.import(&dir, &table, &[&cells]));
        assert_eq!(ran.code, Some(1), "{database:?}: {}", ran.stderr);
        assert!(
            ran.stderr.starts_with(&format!(
                "warning: 1 column of {shown} not in the file gets its default: note\nerror: \
                 {cells}: line 3: 2 cells, expected 3\nNothing was imported"
            )),
            "{database:?}: {}",
            ran.stderr
        );
        assert_eq!(database.count(&dir, &table), "n\n0\n", "{database:?}");
        database.sql(&dir, &format!("drop table {table}"));
    }
}

/// Flags and the file are checked before connecting: the URL here leads nowhere.
#[test]
fn file_and_flag_errors_come_before_connecting() {
    let dir = Dir::new("usage");
    let file = dir.file("a.csv", "id\n1\n");
    let nowhere = "postgres://qd@127.0.0.1:1/qd_test";
    let missing = dir.0.join("missing.csv").display().to_string();
    let folder = dir.0.display().to_string();
    for (args, message) in [
        (
            vec!["--table", "t", &missing],
            format!("error: cannot read {missing}: No such file or directory (os error 2)\n"),
        ),
        (
            vec!["--table", "t", &folder],
            format!("error: cannot read {folder}: it is a folder\n"),
        ),
        (
            vec!["--table", "t", "--delimiter", "\"", &file],
            "error: the CSV delimiter must be one ASCII character other than a quote or a line \
             break, not '\"'\n"
                .to_owned(),
        ),
        (
            vec!["--table", "t", "--delimiter", "é", &file],
            "error: the CSV delimiter must be one ASCII character other than a quote or a line \
             break, not 'é'\n"
                .to_owned(),
        ),
        (
            vec!["--table", "a.b.c", &file],
            "error: cannot read --table \"a.b.c\": give TABLE or SCHEMA.TABLE, and quote a name \
             with a dot, a space or other special characters, e.g. \"my.schema\".\"my table\"\n"
                .to_owned(),
        ),
    ] {
        let mut all = vec!["import", "--url", nowhere];
        all.extend_from_slice(&args);
        let ran = run(&mut Database::Postgres.qd(&dir, &all));
        assert_eq!(ran.code, Some(2), "{args:?}: {}", ran.stderr);
        assert_eq!(ran.stderr, message, "{args:?}");
    }
    let ran = run(&mut Database::Postgres.qd(&dir, &["import", "--url", nowhere, &file]));
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert!(ran.stderr.contains("--table"), "{}", ran.stderr);
    let ran = run(&mut Database::Postgres.qd(&dir, &["import", "--table", "t", &file]));
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
}

#[test]
fn what_the_table_and_the_file_must_be() {
    let dir = Dir::new("table");
    let table = table_name("table");
    for database in [Database::Postgres, Database::Sqlite] {
        database.create(&dir, &table);
        let shown = database.shown(&table);
        let file = dir.file("a.csv", "id,name\n1,a\n");

        let ran = run(&mut database.import(&dir, "qd_no_such_table", &[&file]));
        assert_eq!(ran.code, Some(1), "{database:?}: {}", ran.stderr);
        assert_eq!(
            ran.stderr,
            format!(
                "error: no table or view {}\n",
                database.shown("qd_no_such_table")
            )
        );
        let ran = run(&mut database.import(&dir, &format!("nope.{table}"), &[&file]));
        assert_eq!(ran.code, Some(1), "{database:?}: {}", ran.stderr);
        assert!(
            ran.stderr.starts_with("error: no ") && ran.stderr.contains(" nope\n"),
            "{database:?}: {}",
            ran.stderr
        );

        let latin = dir.file("latin.csv", b"id,name\n1,caf\xe9\n");
        let ran = run(&mut database.import(&dir, &table, &[&latin]));
        assert_eq!(ran.code, Some(2), "{database:?}: {}", ran.stderr);
        assert_eq!(
            ran.stderr,
            format!(
                "error: {latin}: line 2: the file is not UTF-8\nhint: convert it first, e.g. \
                 iconv -f WINDOWS-1252 -t UTF-8 {latin} > utf8.csv\n"
            )
        );

        let none = dir.file("none.csv", "x,y\n1,2\n");
        let ran = run(&mut database.import(&dir, &table, &[&none]));
        assert_eq!(ran.code, Some(1), "{database:?}: {}", ran.stderr);
        assert_eq!(
            ran.stderr,
            format!(
                "error: no column of the file goes to a column of the table\nhint: the first \
                 line names none of the columns of {shown}; with --no-header the file's columns \
                 go to the table's in order\n"
            )
        );

        let empty = dir.file("empty.csv", "");
        let ran = run(&mut database.import(&dir, &table, &[&empty]));
        assert_eq!(ran.code, Some(1), "{database:?}: {}", ran.stderr);
        assert_eq!(
            ran.stderr,
            format!("error: {empty} has no rows; nothing was imported\n")
        );

        // A header and no rows: nothing to import, and that is done.
        let header = dir.file("header.csv", "id,name,qty,note\n");
        let ran = run(&mut database.import(&dir, &table, &[&header]));
        assert_eq!(ran.code, Some(0), "{database:?}: {}", ran.stderr);
        assert!(
            ran.stderr
                .starts_with(&format!("Imported 0 rows into {shown} in ")),
            "{database:?}: {}",
            ran.stderr
        );

        // A first line of numbers is a row; the columns go in order.
        let numbers = dir.file("numbers.csv", "7|8\n9|10\n");
        let ran = run(&mut database.import(&dir, &table, &[&numbers]));
        assert_eq!(ran.code, Some(0), "{database:?}: {}", ran.stderr);
        assert!(
            ran.stderr.starts_with(&format!(
                "warning: 2 columns of {shown} not in the file get their default: qty, note\n\
                 Imported 2 rows into {shown} in "
            )),
            "{database:?}: {}",
            ran.stderr
        );
        assert_eq!(
            database.sql(&dir, &format!("select id, name from {table} order by id")),
            "id,name\n7,8\n9,10\n"
        );
        database.sql(&dir, &format!("drop table {table}"));
    }
}

/// A connection with the read-only flag sends nothing, and asks for no password.
#[test]
fn a_read_only_connection_sends_nothing() {
    let dir = Dir::new("read-only");
    let table = table_name("ro");
    Database::Sqlite.create(&dir, &table);
    let (url, _) = Database::Sqlite.url_and_password(&dir);
    let ran = run(&mut Database::Sqlite.qd(
        &dir,
        &[
            "conn",
            "add",
            "ro",
            "--url",
            &url,
            "--read-only",
            "--no-test",
        ],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let file = dir.file("a.csv", "id,name\n1,a\n");
    let ran =
        run(&mut Database::Sqlite.qd(&dir, &["import", "--conn", "ro", "--table", &table, &file]));
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        "error: read-only connection: querydo does not import into it, so nothing was sent\n"
    );
    assert_eq!(Database::Sqlite.count(&dir, &table), "n\n0\n");

    let ran = run(&mut Database::Sqlite.qd(
        &dir,
        &["import", "--conn", "nope", "--table", &table, &file],
    ));
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        "error: no saved connection named `nope`; see `qd conn list`\n"
    );
}

/// Ctrl+C cancels on the server and rolls back; exit 130. The import is held on the server first: a
/// trigger that sleeps, or on MySQL and MariaDB (where the test account may not create triggers) a
/// row another session keeps locked; SQLite gets a file long enough.
#[test]
fn ctrl_c_rolls_back() {
    let dir = Dir::new("ctrl-c");
    let table = table_name("cancel");
    for database in DATABASES {
        database.create(&dir, &table);
        let shown = database.shown(&table);
        let mut locker = None;
        match database {
            Database::Postgres => {
                database.sql(
                    &dir,
                    &format!(
                        "create function {table}_slow() returns trigger language plpgsql as $$ \
                         begin perform pg_sleep(60); return new; end $$; create trigger \
                         {table}_slow before insert on {table} for each row execute function \
                         {table}_slow()"
                    ),
                );
            }
            Database::SqlServer => {
                database.sql(
                    &dir,
                    &format!(
                        "create trigger {table}_slow on {table} after insert as waitfor delay \
                         '00:01:00'"
                    ),
                );
            }
            Database::MySql | Database::MariaDb => {
                let (url, _) = database.url_and_password(&dir);
                let sql = format!(
                    "insert into {table} (id, name, qty) values (1, 'lock', 1); select sleep(60)"
                );
                let child = database
                    .qd(&dir, &["--url", &url, "--single-transaction", "-e", &sql])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
                locker = Some(Stop(child));
                wait_for(database, &dir, "the lock", |dir| {
                    database.sleeping(dir, "select sleep(60)") > 0
                });
            }
            Database::Sqlite => {}
        }
        let rows = if database == Database::Sqlite {
            2_000_000
        } else {
            10
        };
        let mut text = String::from("id,name,qty\n");
        for id in 1..=rows {
            text.push_str(&format!("{id},n,{id}\n"));
        }
        let file = dir.file("rows.csv", &text);
        let mut child = Stop(
            database
                .import(&dir, &table, &[&file])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        match database {
            Database::Sqlite => sleep(Duration::from_millis(1_500)),
            Database::Postgres | Database::SqlServer => {
                wait_for(database, &dir, "the sleeping trigger", |dir| {
                    database.sleeping(dir, "") > 0
                });
            }
            Database::MySql | Database::MariaDb => {
                wait_for(database, &dir, "the locked insert", |dir| {
                    database.sleeping(dir, &format!("insert into `qd_test`.`{table}`")) > 0
                });
            }
        }
        let sent = Instant::now();
        child.signal(libc::SIGINT);
        let output = child.wait_with_output();
        let stderr = String::from_utf8(output.stderr).unwrap();
        drop(locker);
        assert_eq!(output.status.code(), Some(130), "{database:?}: {stderr}");
        assert!(
            sent.elapsed() < Duration::from_secs(20),
            "{database:?}: {:?}",
            sent.elapsed()
        );
        let last = stderr.lines().last().unwrap_or_default();
        assert!(
            last.starts_with("Import cancelled after ")
                && last.ends_with(&format!(" rows. {shown} is unchanged.")),
            "{database:?}: {stderr}"
        );
        assert_eq!(database.count(&dir, &table), "n\n0\n", "{database:?}");
        database.sql(&dir, &format!("drop table {table}"));
        if database == Database::Postgres {
            database.sql(&dir, &format!("drop function {table}_slow()"));
        }
    }
}

/// A child that gets SIGTERM when the test is done with it, even when it fails midway.
struct Stop(std::process::Child);

impl Stop {
    fn signal(&self, signal: i32) {
        // SAFETY: kill only sends a signal to the child this test started.
        unsafe {
            libc::kill(self.0.id() as i32, signal);
        }
    }

    fn wait_with_output(&mut self) -> std::process::Output {
        let mut output = std::process::Output {
            status: self.0.wait().unwrap(),
            stdout: Vec::new(),
            stderr: Vec::new(),
        };

        if let Some(mut stdout) = self.0.stdout.take() {
            stdout.read_to_end(&mut output.stdout).unwrap();
        }
        if let Some(mut stderr) = self.0.stderr.take() {
            stderr.read_to_end(&mut output.stderr).unwrap();
        }
        output
    }
}

impl Drop for Stop {
    fn drop(&mut self) {
        if let Ok(None) = self.0.try_wait() {
            self.signal(libc::SIGTERM);
            let _ = self.0.wait();
        }
    }
}

fn wait_for(database: Database, dir: &Dir, what: &str, done: impl Fn(&Dir) -> bool) {
    let started = Instant::now();
    while !done(dir) {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "{database:?}: {what} never showed on the server"
        );
        sleep(Duration::from_millis(100));
    }
}
