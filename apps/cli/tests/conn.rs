//! `qd conn` and `--conn` with the real `qd` binary, PostgreSQL 18 of `docker/compose.yml` and
//! `QD_CONFIG_DIR` in a temporary directory.
//!
//! Every run has no terminal (`setsid`), so `qd` never asks and never lets the keychain show a
//! dialog. The tests marked macOS use the real login keychain under the service `querydo`,
//! with fresh ids, and delete what they made.

use std::env;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use percent_encoding::percent_decode_str;

const DEFAULT_URL: &str = "postgres://qd:qd_test@127.0.0.1:55432/qd_test";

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

fn temp_dir(name: &str) -> PathBuf {
    let dir = env::temp_dir().join(format!("qd-conn-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

/// `qd` with its connections in `dir`, no `QD_PASSWORD` and no terminal.
fn qd(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
    command
        .args(args)
        .env("QD_CONFIG_DIR", dir)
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

fn file(dir: &Path) -> String {
    fs::read_to_string(dir.join("connections.toml")).unwrap_or_default()
}

/// The id of each saved connection, from `qd conn list`.
fn ids(dir: &Path) -> Vec<(String, String)> {
    run(&mut qd(dir, &["conn", "list", "--format", "tsv"]))
        .stdout
        .lines()
        .skip(1)
        .map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            (fields[0].to_owned(), fields[5].to_owned())
        })
        .collect()
}

#[test]
fn an_empty_list() {
    let dir = temp_dir("empty");
    let ran = run(&mut qd(&dir, &["conn", "list", "--format", "tsv"]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(
        ran.stdout,
        "name\turl\tpassword\tenvironment\tread_only\tid\tssh\tfolder\n"
    );
    assert_eq!(ran.stderr, "");
    let ran = run(&mut qd(&dir, &["conn", "list", "--format", "json"]));
    assert_eq!(ran.stdout.replace(['\n', ' '], ""), "[]", "{}", ran.stdout);
}

#[test]
fn saved_without_a_password_then_run_with_qd_password() {
    let dir = temp_dir("nopassword");
    let (url, password) = url_and_password();
    let ran = run(&mut qd(
        &dir,
        &["conn", "add", "Local-PG", "--url", &url, "--no-test"],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        format!(
            "Saved Local-PG ({}); no password saved.\n",
            url.trim_end_matches('/')
        )
    );
    assert!(!file(&dir).contains("password ="), "{}", file(&dir));

    let ran = run(qd(
        &dir,
        &[
            "--conn",
            "local-pg",
            "-e",
            "select 1 as n",
            "--format",
            "csv",
        ],
    )
    .env("QD_PASSWORD", &password));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "n\n1\n");

    let ran = run(&mut qd(&dir, &["--conn", "local-pg", "-e", "select 1"]));
    assert_eq!(ran.code, Some(3));
    assert!(ran.stderr.contains("QD_PASSWORD"), "{}", ran.stderr);
}

#[test]
fn a_failed_try_saves_nothing() {
    let dir = temp_dir("failedtry");
    let (url, _) = url_and_password();
    let ran = run(qd(&dir, &["conn", "add", "bad", "--url", &url]).env("QD_PASSWORD", "wrong"));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert!(
        ran.stderr.contains("authentication failed"),
        "{}",
        ran.stderr
    );
    assert!(!file(&dir).contains("bad"));

    let ran = run(&mut qd(&dir, &["conn", "add", "nopw", "--url", &url]));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert!(ran.stderr.contains("QD_PASSWORD"), "{}", ran.stderr);

    fs::create_dir_all(&dir).unwrap();
    let missing = dir.join("x.db");
    let url = format!("sqlite://{}", missing.display());
    let ran = run(&mut qd(&dir, &["conn", "add", "lite", "--url", &url]));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert!(
        ran.stderr.ends_with("; add ?mode=rwc to create one\n"),
        "{}",
        ran.stderr
    );
    assert!(!missing.exists());
    assert_eq!(file(&dir), "");
}

#[test]
fn names_and_targets() {
    let dir = temp_dir("names");
    let (url, _) = url_and_password();
    let add = |name: &str| {
        run(&mut qd(
            &dir,
            &["conn", "add", name, "--url", &url, "--no-test"],
        ))
    };
    assert_eq!(add("Local-PG").code, Some(0));
    let ran = add("local-pg");
    assert_eq!(ran.code, Some(2));
    assert!(ran.stderr.contains("already exists"), "{}", ran.stderr);
    let ran = add(" spaced");
    assert_eq!(ran.code, Some(2));
    assert!(ran.stderr.contains("space"), "{}", ran.stderr);
    let ran = run(&mut qd(&dir, &["conn", "add", "u", "--url", "nope://x"]));
    assert_eq!(ran.code, Some(2));

    let ran = run(&mut qd(&dir, &["--conn", "nope", "-e", "select 1"]));
    assert_eq!(ran.code, Some(2));
    assert!(ran.stderr.contains("see `qd conn list`"), "{}", ran.stderr);
    let ran = run(&mut qd(
        &dir,
        &["--conn", "a", "--url", &url, "-e", "select 1"],
    ));
    assert_eq!(ran.code, Some(2));
    let ran = run(&mut qd(&dir, &["conn", "remove", "nope"]));
    assert_eq!(ran.code, Some(2));

    let ran = run(&mut qd(&dir, &["conn", "remove", "LOCAL-pg"]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stderr, "Removed Local-PG.\n");
    assert!(ids(&dir).is_empty());
}

#[test]
fn list_formats() {
    let dir = temp_dir("formats");
    for (name, url) in [
        (
            "pg",
            "postgres://qd@127.0.0.1:55432/qd_test?sslmode=disable",
        ),
        ("notes", "sqlite:///tmp/notes.db"),
    ] {
        let ran = run(&mut qd(
            &dir,
            &["conn", "add", name, "--url", url, "--no-test"],
        ));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    }
    let saved = ids(&dir);
    assert_eq!(saved.len(), 2);

    let ran = run(&mut qd(&dir, &["conn", "list", "--format", "table"]));
    assert_eq!(ran.code, Some(0));
    let lines: Vec<&str> = ran.stdout.lines().collect();
    assert!(lines[0].starts_with(" name  |"), "{}", ran.stdout);
    assert!(
        lines[2].starts_with(" pg    | postgres://qd@127.0.0.1:55432/qd_test?sslmode=disable |"),
        "{}",
        ran.stdout
    );

    let ran = run(&mut qd(&dir, &["conn", "list", "--format", "jsonl"]));
    assert_eq!(
        ran.stdout.lines().nth(1).unwrap(),
        format!(
            "{{\"name\":\"notes\",\"url\":\"sqlite:///tmp/notes.db\",\"password\":\"\",\
             \"environment\":\"\",\"read_only\":\"\",\"id\":\"{}\",\"ssh\":\"\",\"folder\":\"\"}}",
            saved[1].1
        )
    );
}

#[test]
fn a_newer_file_is_refused() {
    let dir = temp_dir("newer");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("connections.toml"), "version = 2\n").unwrap();
    for args in [
        &["conn", "list"][..],
        &["--conn", "a", "-e", "select 1"],
        &[
            "conn",
            "add",
            "a",
            "--url",
            "postgres://localhost/x",
            "--no-test",
        ],
    ] {
        let ran = run(&mut qd(&dir, args));
        assert_eq!(ran.code, Some(2), "{args:?}: {}", ran.stderr);
        assert!(ran.stderr.contains("newer querydo"), "{}", ran.stderr);
    }
    assert_eq!(file(&dir), "version = 2\n");
}

/// Without a saved password, so nothing here reaches the keychain.
#[test]
fn edit_and_rename_keep_the_id() {
    let dir = temp_dir("edit");
    let (url, _) = url_and_password();
    let ran = run(&mut qd(
        &dir,
        &["conn", "add", "pg", "--url", &url, "--no-test"],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let id = ids(&dir)[0].1.clone();

    let ran = run(&mut qd(&dir, &["conn", "rename", "PG", "main"]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        format!(
            "Renamed to main ({}); no password saved.\n",
            url.trim_end_matches('/')
        )
    );
    assert_eq!(ids(&dir), [("main".to_owned(), id.clone())]);
    let ran = run(&mut qd(&dir, &["--conn", "pg", "-e", "select 1"]));
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);

    let other = url.replace("/qd_test", "/postgres");
    let ran = run(&mut qd(
        &dir,
        &["conn", "edit", "main", "--url", &other, "--no-test"],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        format!("Saved main ({other}); no password saved.\n")
    );
    assert_eq!(ids(&dir), [("main".to_owned(), id)]);
    assert!(
        file(&dir).contains("database = \"postgres\""),
        "{}",
        file(&dir)
    );
}

/// TLS settings come in the URL (`sslmode`, `sslrootcert`…) and are saved as `[connections.tls]`;
/// a URL without them keeps the saved ones, one with them replaces them.
#[test]
fn edit_keeps_the_tls_settings_a_url_does_not_name() {
    let dir = temp_dir("edit-tls");
    let (url, _) = url_and_password();
    let with_tls = format!("{url}?sslmode=verify-ca&sslrootcert=/c/ca.pem");
    let ran = run(&mut qd(
        &dir,
        &["conn", "add", "pg", "--url", &with_tls, "--no-test"],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let tls = "[connections.tls]\nmode = \"verify-ca\"\nca = \"/c/ca.pem\"\n";
    assert!(file(&dir).ends_with(tls), "{}", file(&dir));
    assert!(!file(&dir).contains("sslmode"), "{}", file(&dir));

    let other = url.replace("/qd_test", "/postgres");
    let ran = run(&mut qd(
        &dir,
        &["conn", "edit", "pg", "--url", &other, "--no-test"],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(file(&dir).ends_with(tls), "{}", file(&dir));
    assert!(
        ran.stderr
            .contains("sslmode=verify-ca&sslrootcert=%2Fc%2Fca.pem"),
        "{}",
        ran.stderr
    );

    let ran = run(&mut qd(
        &dir,
        &[
            "conn",
            "edit",
            "pg",
            "--url",
            &format!("{other}?sslmode=require"),
            "--no-test",
        ],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        file(&dir).ends_with("[connections.tls]\nmode = \"require\"\n"),
        "{}",
        file(&dir)
    );
}

#[test]
fn edit_and_rename_refuse_bad_input() {
    let dir = temp_dir("edit-bad");
    let (url, _) = url_and_password();
    for name in ["a", "b"] {
        let ran = run(&mut qd(
            &dir,
            &["conn", "add", name, "--url", &url, "--no-test"],
        ));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    }
    let before = file(&dir);
    for (args, said) in [
        (&["conn", "edit", "a"][..], "--url"),
        (
            &["conn", "edit", "nope", "--url", &url],
            "see `qd conn list`",
        ),
        (&["conn", "edit", "a", "--url", "nope://x"], ""),
        (
            &["conn", "edit", "a", "--password"],
            "--password needs a terminal",
        ),
        (&["conn", "rename", "a", "B"], "already exists"),
        (&["conn", "rename", "a", " c"], "space"),
        (&["conn", "rename", "nope", "c"], "see `qd conn list`"),
    ] {
        let ran = run(&mut qd(&dir, args));
        assert_eq!(ran.code, Some(2), "{args:?}: {}", ran.stderr);
        assert!(ran.stderr.contains(said), "{args:?}: {}", ran.stderr);
    }

    // A failed try saves nothing.
    let closed = url.replace(":55432", ":1");
    let ran = run(qd(&dir, &["conn", "edit", "a", "--url", &closed]).env("QD_PASSWORD", "x"));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    let ran = run(qd(&dir, &["conn", "edit", "a", "--password"]).env("QD_PASSWORD", "wrong"));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert!(
        ran.stderr.contains("authentication failed"),
        "{}",
        ran.stderr
    );
    assert_eq!(file(&dir), before);
}

#[test]
fn edit_to_sqlite() {
    let dir = temp_dir("edit-sqlite");
    let (url, _) = url_and_password();
    let ran = run(&mut qd(
        &dir,
        &["conn", "add", "app", "--url", &url, "--no-test"],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let db = dir.join("app.db");
    let lite = format!("sqlite://{}?mode=rwc", db.display());
    let ran = run(&mut qd(
        &dir,
        &["conn", "edit", "app", "--url", &lite, "--password"],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        format!(
            "warning: SQLite takes no password; --password is ignored\n\
             Saved app ({lite}); no password saved.\n"
        )
    );
    assert!(db.exists(), "the try opened the file");
    let ran = run(&mut qd(
        &dir,
        &["--conn", "app", "-e", "select 5 as n", "--format", "csv"],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "n\n5\n");
}

/// `--env` and the read-only flag on `conn add`, `edit`, `rename` and `list`.
#[test]
fn environments_and_the_read_only_flag() {
    let dir = temp_dir("environments");
    let (url, _) = url_and_password();
    let url = url.trim_end_matches('/').to_owned();
    // Nothing tries this one: a try would fail with code 3.
    let closed = url.replace(":55432", ":1");
    let saved = |ran: Ran, said: &str| {
        assert_eq!(ran.code, Some(0), "{said}: {}", ran.stderr);
        assert_eq!(ran.stderr, format!("{said}\n"));
    };

    let ran = run(&mut qd(
        &dir,
        &["conn", "add", "a", "--url", &url, "--env", "nope"],
    ));
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        "error: no environment named `nope`; the environments are Production, Staging, \
         Development\n"
    );
    assert_eq!(file(&dir), "");

    let add = |name: &str, flags: &[&str]| {
        let mut args = vec!["conn", "add", name, "--url", &closed, "--no-test"];
        args.extend_from_slice(flags);
        run(&mut qd(&dir, &args))
    };
    let line =
        |name: &str, rest: &str| format!("Saved {name} ({closed}); no password saved{rest}.");
    saved(
        add("a", &["--env", "PRODUCTION"]),
        &line("a", "; environment Production; read-only"),
    );
    saved(
        add("b", &["--env", "production", "--no-read-only"]),
        &line("b", "; environment Production"),
    );
    saved(
        add("c", &["--env", "staging", "--read-only"]),
        &line("c", "; environment Staging; read-only"),
    );
    saved(
        add("d", &["--env", "Staging"]),
        &line("d", "; environment Staging"),
    );
    saved(add("e", &[]), &line("e", ""));
    saved(add("f", &["--read-only"]), &line("f", "; read-only"));
    let ran = add("g", &["--read-only", "--no-read-only"]);
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);

    let edit = |name: &str, flags: &[&str]| {
        let mut args = vec!["conn", "edit", name];
        args.extend_from_slice(flags);
        run(&mut qd(&dir, &args))
    };
    // The flag stays as it is unless a flag is given.
    saved(
        edit("e", &["--env", "production"]),
        &line("e", "; environment Production"),
    );
    saved(
        edit("c", &["--env", "Development"]),
        &line("c", "; environment Development; read-only"),
    );
    saved(
        edit("a", &["--no-read-only"]),
        &line("a", "; environment Production"),
    );
    saved(edit("d", &["--no-env"]), &line("d", ""));
    saved(
        edit("f", &["--env", "staging", "--no-read-only"]),
        &line("f", "; environment Staging"),
    );
    let before = file(&dir);
    for flags in [
        &["--env", "nope"][..],
        &["--env", "staging", "--no-env"],
        &["--read-only", "--no-read-only"],
    ] {
        let ran = edit("a", flags);
        assert_eq!(ran.code, Some(2), "{flags:?}: {}", ran.stderr);
    }
    assert_eq!(file(&dir), before);

    let ran = run(&mut qd(&dir, &["conn", "rename", "c", "c2"]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        format!(
            "Renamed to c2 ({closed}); no password saved; environment Development; read-only.\n"
        )
    );

    let ran = run(&mut qd(&dir, &["conn", "list", "--format", "tsv"]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let rows: Vec<String> = ran
        .stdout
        .lines()
        .map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            [fields[0], fields[3], fields[4]].join("|")
        })
        .collect();
    assert_eq!(
        rows,
        [
            "name|environment|read_only",
            "a|Production|",
            "b|Production|",
            "c2|Development|yes",
            "d||",
            "e|Production|",
            "f|Staging|",
        ]
    );
}

/// `<folder>:<name>` of every connection, from the last column of `qd conn list`.
fn placed(dir: &Path) -> Vec<String> {
    run(&mut qd(dir, &["conn", "list", "--format", "tsv"]))
        .stdout
        .lines()
        .skip(1)
        .map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            format!("{}:{}", fields[7], fields[0])
        })
        .collect()
}

#[test]
fn folders() {
    let dir = temp_dir("folders");
    let (url, _) = url_and_password();
    // Nothing tries this one: a try would fail with code 3.
    let closed = url.trim_end_matches('/').replace(":55432", ":1");
    let said = |ran: &Ran, rest: &str| {
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert_eq!(
            ran.stderr,
            format!("Saved shop ({closed}); no password saved{rest}.\n")
        );
    };

    // A connection that cannot be reached is not saved, and neither is its folder.
    let ran = run(&mut qd(
        &dir,
        &[
            "conn",
            "add",
            "shop",
            "--url",
            &closed,
            "--folder",
            "Acme/Shop",
        ],
    ));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert_eq!(file(&dir), "");

    let add = [
        "conn",
        "add",
        "shop",
        "--url",
        &closed,
        "--no-test",
        "--folder",
        "Acme/Shop",
    ];
    said(&run(&mut qd(&dir, &add)), "; folder Acme/Shop");
    assert_eq!(placed(&dir), ["Acme/Shop:shop"]);

    let edit = |flags: &[&str]| {
        let mut args = vec!["conn", "edit", "shop"];
        args.extend_from_slice(flags);
        run(&mut qd(&dir, &args))
    };
    said(&edit(&["--folder", "acme/Blog"]), "; folder Acme/Blog");
    let ran = edit(&["--env", "production", "--read-only"]);
    said(
        &ran,
        "; environment Production; read-only; folder Acme/Blog",
    );
    said(&edit(&["--no-env", "--no-read-only"]), "; folder Acme/Blog");
    assert_eq!(placed(&dir), ["Acme/Blog:shop"]);
    said(&edit(&["--no-folder"]), "");
    assert_eq!(placed(&dir), [":shop"]);
    assert_eq!(
        file(&dir).matches("[[folders]]").count(),
        3,
        "{}",
        file(&dir)
    );

    let before = file(&dir);
    for (path, problem) in [
        ("", "the folder name must not be empty"),
        ("Acme/", "the folder name must not be empty"),
        (
            "Acme / Shop",
            "the folder name must not start or end with a space",
        ),
    ] {
        let ran = edit(&["--folder", path]);
        assert_eq!(ran.code, Some(2), "{path}: {}", ran.stderr);
        assert_eq!(ran.stderr, format!("error: {problem}\n"));
        let ran = run(&mut qd(
            &dir,
            &["conn", "add", "new", "--url", &closed, "--folder", path],
        ));
        assert_eq!(
            ran.code,
            Some(2),
            "checked before connecting: {}",
            ran.stderr
        );
    }
    let ran = edit(&["--folder", "Acme", "--no-folder"]);
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert_eq!(file(&dir), before);
}

#[test]
fn a_broken_folder_is_a_warning() {
    let dir = temp_dir("broken-folder");
    let (url, _) = url_and_password();
    let add = [
        "conn",
        "add",
        "pg",
        "--url",
        &url,
        "--no-test",
        "--folder",
        "Acme",
    ];
    assert_eq!(run(&mut qd(&dir, &add)).code, Some(0));
    let broken = file(&dir).replace("name = \"Acme\"", "name = \"\"");
    fs::write(dir.join("connections.toml"), &broken).unwrap();

    let ran = run(&mut qd(&dir, &["conn", "list", "--format", "tsv"]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        ran.stderr.starts_with("warning: ")
            && ran
                .stderr
                .ends_with("folder ``: the folder name must not be empty\n"),
        "{}",
        ran.stderr
    );
    assert_eq!(placed(&dir), [":pg"]);
    assert_eq!(file(&dir), broken);
}

#[test]
fn a_copy_is_saved_without_trying_it() {
    let dir = temp_dir("duplicate");
    let (url, _) = url_and_password();
    let closed = url.trim_end_matches('/').replace(":55432", ":1");
    let add = [
        "conn",
        "add",
        "shop",
        "--url",
        &closed,
        "--no-test",
        "--folder",
        "Acme",
        "--env",
        "production",
    ];
    assert_eq!(run(&mut qd(&dir, &add)).code, Some(0));
    let duplicate =
        |name: &str, new_name: &str| run(&mut qd(&dir, &["conn", "duplicate", name, new_name]));
    let ran = duplicate("SHOP", "shop-staging");
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        format!(
            "Saved shop-staging ({closed}); no password saved; environment Production; \
             read-only; folder Acme.\n"
        )
    );
    assert_eq!(ran.stdout, "");
    assert_eq!(placed(&dir), ["Acme:shop", "Acme:shop-staging"]);
    let ids = ids(&dir);
    assert_ne!(ids[0].1, ids[1].1);

    let before = file(&dir);
    for (name, new_name, problem) in [
        ("nope", "x", "see `qd conn list`"),
        ("shop", "Shop-Staging", "already exists"),
        ("shop", " x", "space"),
    ] {
        let ran = duplicate(name, new_name);
        assert_eq!(ran.code, Some(2), "{}", ran.stderr);
        assert!(ran.stderr.contains(problem), "{}", ran.stderr);
    }
    assert_eq!(file(&dir), before);
}

/// A connection flagged read-only in the file: the engine sends only statements that read, and
/// refuses a script with one other statement before any of it runs.
#[test]
fn a_read_only_connection_runs_only_reads() {
    let dir = temp_dir("read-only");
    fs::create_dir_all(&dir).unwrap();
    let db = dir.join("app.db");
    let lite = format!("sqlite://{}?mode=rwc", db.display());
    let ran = run(&mut qd(&dir, &["conn", "add", "app", "--url", &lite]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let ran = run(&mut qd(
        &dir,
        &["--conn", "app", "-e", "create table t (n int)"],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let flagged = file(&dir).replacen("name = \"app\"\n", "name = \"app\"\nread_only = true\n", 1);
    assert!(flagged.contains("read_only = true"), "{flagged}");
    fs::write(dir.join("connections.toml"), flagged).unwrap();

    let ran = run(&mut qd(
        &dir,
        &["--conn", "app", "-e", "insert into t values (1)"],
    ));
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(
        ran.stderr.contains(
            "read-only connection: querydo runs only statements that read; line 1 is an \
             INSERT, so nothing was sent to the server"
        ),
        "{}",
        ran.stderr
    );
    let script = "select 1;\nselect 2;\ninsert into t values (2)";
    let ran = run(&mut qd(
        &dir,
        &["--conn", "app", "-e", script, "--format", "csv"],
    ));
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(ran.stderr.contains("line 3 is an INSERT"), "{}", ran.stderr);
    assert_eq!(ran.stdout, "", "no statement of the script ran");
    let ran = run(&mut qd(
        &dir,
        &["--conn", "app", "-e", script, "--format", "table"],
    ));
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(ran.stderr.contains("line 3 is an INSERT"), "{}", ran.stderr);
    assert_eq!(ran.stdout, "", "no statement of the script ran");

    let ran = run(&mut qd(
        &dir,
        &[
            "--conn",
            "app",
            "-e",
            "select count(*) as n from t",
            "--format",
            "csv",
        ],
    ));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "n\n0\n");
}

#[cfg(target_os = "macos")]
mod keychain {
    use super::*;

    /// Deletes the keychain items of the connections in `dir` when a test ends, even midway.
    struct Cleanup(PathBuf);

    impl Drop for Cleanup {
        fn drop(&mut self) {
            for (_, id) in ids(&self.0) {
                security(&[
                    "delete-generic-password",
                    "-s",
                    "querydo",
                    "-a",
                    &account(&id),
                ]);
            }
        }
    }

    fn account(id: &str) -> String {
        format!("{id}:password")
    }

    fn security(args: &[&str]) -> Option<i32> {
        Command::new("/usr/bin/security")
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .code()
    }

    fn in_keychain(id: &str) -> bool {
        security(&["find-generic-password", "-s", "querydo", "-a", &account(id)]) == Some(0)
    }

    #[test]
    fn the_saved_password_comes_from_the_keychain() {
        let dir = temp_dir("keychain");
        let _cleanup = Cleanup(dir.clone());
        let (url, password) = url_and_password();
        let ran =
            run(qd(&dir, &["conn", "add", "kc", "--url", &url]).env("QD_PASSWORD", &password));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert!(
            ran.stderr
                .ends_with(&format!("; password in the {}.\n", qd_store::KEYCHAIN_NAME)),
            "{}",
            ran.stderr
        );
        assert!(file(&dir).contains("password = \"keychain\""));
        let id = ids(&dir)[0].1.clone();
        assert!(in_keychain(&id));

        // The saved password wins over a QD_PASSWORD left in the environment.
        let ran = run(qd(
            &dir,
            &["--conn", "kc", "-e", "select 2 as n", "--format", "csv"],
        )
        .env("QD_PASSWORD", "wrong"));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert_eq!(ran.stdout, "n\n2\n");
        assert!(ran.stderr.starts_with("(1 row, "), "{}", ran.stderr);
    }

    #[test]
    fn the_password_never_reaches_the_file_or_the_output() {
        const MARKER: &str = "pw-MARKER-3d81";
        let dir = temp_dir("marker");
        let _cleanup = Cleanup(dir.clone());
        let (url, _) = url_and_password();
        let mut seen = String::new();
        let ran =
            run(qd(&dir, &["conn", "add", "mk", "--url", &url, "--no-test"])
                .env("QD_PASSWORD", MARKER));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        seen += &(ran.stdout + &ran.stderr);
        for format in ["table", "tsv", "csv", "json", "jsonl"] {
            let ran = run(&mut qd(&dir, &["conn", "list", "--format", format]));
            seen += &(ran.stdout + &ran.stderr);
        }
        let ran = run(&mut qd(&dir, &["--conn", "mk", "-e", "select 1"]));
        assert_eq!(ran.code, Some(3));
        assert!(ran.stderr.contains("was refused"), "{}", ran.stderr);
        seen += &(ran.stdout + &ran.stderr);
        seen += &file(&dir);
        let id = ids(&dir)[0].1.clone();
        let ran = run(&mut qd(&dir, &["conn", "remove", "mk"]));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        seen += &(ran.stdout + &ran.stderr);
        assert!(!seen.contains(MARKER), "{seen}");
        assert!(!in_keychain(&id));
    }

    /// SQLite takes no password, so a `QD_PASSWORD` set for another database is not saved with it.
    #[test]
    fn sqlite_saves_no_password() {
        let dir = temp_dir("sqlite");
        let _cleanup = Cleanup(dir.clone());
        fs::create_dir_all(&dir).unwrap();
        let url = format!("sqlite://{}?mode=rwc", dir.join("app.db").display());
        let ran = run(qd(&dir, &["conn", "add", "lite", "--url", &url])
            .env("QD_PASSWORD", "meant-for-postgres"));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert_eq!(
            ran.stderr,
            format!("Saved lite ({url}); no password saved.\n")
        );
        assert!(!file(&dir).contains("keychain"), "{}", file(&dir));
        let id = ids(&dir)[0].1.clone();
        assert!(!in_keychain(&id));

        let ran = run(qd(
            &dir,
            &["--conn", "lite", "-e", "select 4 as n", "--format", "csv"],
        )
        .env("QD_PASSWORD", "meant-for-postgres"));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert_eq!(ran.stdout, "n\n4\n");
    }

    /// An item `qd` may not read without asking, as after a rebuild or an upgrade: made here by
    /// Apple's `security` tool. Without a terminal `qd` does not ask; it warns and falls back to
    /// `QD_PASSWORD`, and `qd conn remove` still deletes the item.
    #[test]
    fn a_keychain_item_qd_may_not_read() {
        let dir = temp_dir("foreign");
        let _cleanup = Cleanup(dir.clone());
        let (url, password) = url_and_password();
        let ran =
            run(qd(&dir, &["conn", "add", "fx", "--url", &url, "--no-test"])
                .env("QD_PASSWORD", "x"));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        let id = ids(&dir)[0].1.clone();
        let account = account(&id);
        security(&["delete-generic-password", "-s", "querydo", "-a", &account]);
        let added = security(&[
            "add-generic-password",
            "-s",
            "querydo",
            "-a",
            &account,
            "-w",
            &password,
        ]);
        assert_eq!(added, Some(0));

        let ran = run(qd(
            &dir,
            &["--conn", "fx", "-e", "select 3 as n", "--format", "csv"],
        )
        .env("QD_PASSWORD", &password));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert_eq!(ran.stdout, "n\n3\n");
        assert!(
            ran.stderr
                .starts_with("warning: cannot read the password of `fx` from the keychain:"),
            "{}",
            ran.stderr
        );

        let ran = run(&mut qd(&dir, &["--conn", "fx", "-e", "select 1"]));
        assert_eq!(ran.code, Some(3), "{}", ran.stderr);

        let ran = run(&mut qd(&dir, &["conn", "remove", "fx"]));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert!(!in_keychain(&id));
    }

    #[test]
    fn a_copy_has_the_password_in_an_item_of_its_own() {
        let dir = temp_dir("duplicate-keychain");
        let _cleanup = Cleanup(dir.clone());
        let (url, password) = url_and_password();
        let add = ["conn", "add", "shop", "--url", &url];
        let ran = run(qd(&dir, &add).env("QD_PASSWORD", &password));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        let ran = run(&mut qd(&dir, &["conn", "duplicate", "shop", "copy"]));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert!(
            ran.stderr
                .ends_with(&format!("; password in the {}.\n", qd_store::KEYCHAIN_NAME)),
            "{}",
            ran.stderr
        );
        let ran = run(&mut qd(&dir, &["conn", "remove", "shop"]));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        let select = ["--conn", "copy", "-e", "select 5 as n", "--format", "csv"];
        let ran = run(&mut qd(&dir, &select));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert_eq!(ran.stdout, "n\n5\n");
    }

    /// The copy is there, but a script must see that it has no password.
    #[test]
    fn a_copy_without_its_password_ends_with_code_1() {
        const MARKER: &str = "pw-MARKER-6e52";
        let dir = temp_dir("duplicate-foreign");
        let _cleanup = Cleanup(dir.clone());
        let (url, _) = url_and_password();
        let add = ["conn", "add", "shop", "--url", &url, "--no-test"];
        let ran = run(qd(&dir, &add).env("QD_PASSWORD", MARKER));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        let account = account(&ids(&dir)[0].1);
        let item = ["-s", "querydo", "-a", &account];
        security(&[&["delete-generic-password"], &item[..]].concat());
        let added = security(&[&["add-generic-password"], &item[..], &["-w", MARKER]].concat());
        assert_eq!(added, Some(0));

        let ran = run(&mut qd(&dir, &["conn", "duplicate", "shop", "one"]));
        assert_eq!(ran.code, Some(1), "{}", ran.stderr);
        let lines: Vec<&str> = ran.stderr.lines().collect();
        assert!(lines[0].starts_with("Saved one ("), "{}", ran.stderr);
        assert!(lines[0].ends_with("; no password saved."), "{}", ran.stderr);
        assert!(
            lines[1].starts_with("error: the password was not copied: keychain: "),
            "{}",
            ran.stderr
        );
        assert_eq!(
            lines[2],
            "hint: enter it with `qd conn edit one --password`"
        );
        assert!(!ran.stderr.contains(MARKER), "{}", ran.stderr);

        security(&[&["delete-generic-password"], &item[..]].concat());
        let ran = run(&mut qd(&dir, &["conn", "duplicate", "shop", "two"]));
        assert_eq!(ran.code, Some(1), "{}", ran.stderr);
        assert!(
            ran.stderr
                .contains("error: the password was not copied: it is no longer in the keychain\n"),
            "{}",
            ran.stderr
        );
        let names: Vec<String> = ids(&dir).into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["shop", "two", "one"]);
    }

    #[test]
    fn edit_changes_and_keeps_the_saved_password() {
        const MARKER: &str = "pw-MARKER-91be";
        let dir = temp_dir("edit-keychain");
        let _cleanup = Cleanup(dir.clone());
        let (url, password) = url_and_password();
        let mut seen = String::new();
        let ran =
            run(qd(&dir, &["conn", "add", "kc", "--url", &url]).env("QD_PASSWORD", &password));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        let id = ids(&dir)[0].1.clone();
        let select = |n: &str| {
            let sql = format!("select {n} as n");
            run(&mut qd(
                &dir,
                &["--conn", "kc", "-e", &sql, "--format", "csv"],
            ))
        };

        // A change of URL alone tries the saved password and keeps it.
        let with_timeout = format!("{url}?connect_timeout=5");
        let ran = run(&mut qd(
            &dir,
            &["conn", "edit", "kc", "--url", &with_timeout],
        ));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert!(
            ran.stderr
                .ends_with(&format!("; password in the {}.\n", qd_store::KEYCHAIN_NAME)),
            "{}",
            ran.stderr
        );
        assert_eq!(select("6").stdout, "n\n6\n");

        // A wrong new password fails the try; the saved one stays.
        let ran = run(qd(&dir, &["conn", "edit", "kc", "--password"]).env("QD_PASSWORD", MARKER));
        assert_eq!(ran.code, Some(3), "{}", ran.stderr);
        seen += &(ran.stdout + &ran.stderr);
        assert_eq!(select("7").stdout, "n\n7\n");

        // Saved without a try, the server refuses it; the hint names `qd conn edit`.
        let ran =
            run(qd(&dir, &["conn", "edit", "kc", "--password", "--no-test"])
                .env("QD_PASSWORD", MARKER));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        seen += &(ran.stdout + &ran.stderr);
        let ran = select("8");
        assert_eq!(ran.code, Some(3), "{}", ran.stderr);
        assert!(
            ran.stderr
                .contains("save a new one with `qd conn edit kc --password`"),
            "{}",
            ran.stderr
        );
        seen += &(ran.stdout + &ran.stderr);

        let ran =
            run(qd(&dir, &["conn", "edit", "kc", "--password"]).env("QD_PASSWORD", &password));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert_eq!(select("9").stdout, "n\n9\n");
        assert_eq!(ids(&dir), [("kc".to_owned(), id.clone())]);
        assert!(in_keychain(&id));
        seen += &file(&dir);
        assert!(!seen.contains(MARKER), "{seen}");

        // Renaming keeps the password: the keychain item is named by id.
        let ran = run(&mut qd(&dir, &["conn", "rename", "kc", "kc2"]));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        let ran = run(&mut qd(
            &dir,
            &["--conn", "kc2", "-e", "select 10 as n", "--format", "csv"],
        ));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert_eq!(ran.stdout, "n\n10\n");
    }

    /// After a rebuild `qd` may not read or overwrite its old item. `edit` connects with
    /// `QD_PASSWORD`, then puts a new item in place of the old one, which `qd` reads again.
    #[test]
    fn edit_replaces_an_item_qd_may_not_read() {
        let dir = temp_dir("edit-foreign");
        let _cleanup = Cleanup(dir.clone());
        let (url, password) = url_and_password();
        let ran =
            run(qd(&dir, &["conn", "add", "fx", "--url", &url, "--no-test"])
                .env("QD_PASSWORD", "x"));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        let id = ids(&dir)[0].1.clone();
        let account = account(&id);
        security(&["delete-generic-password", "-s", "querydo", "-a", &account]);
        let added = security(&[
            "add-generic-password",
            "-s",
            "querydo",
            "-a",
            &account,
            "-w",
            "stale",
        ]);
        assert_eq!(added, Some(0));

        let ran =
            run(qd(&dir, &["conn", "edit", "fx", "--url", &url]).env("QD_PASSWORD", &password));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert!(
            ran.stderr
                .starts_with("warning: cannot read the password of `fx` from the keychain:"),
            "{}",
            ran.stderr
        );
        let ran = run(&mut qd(
            &dir,
            &["--conn", "fx", "-e", "select 11 as n", "--format", "csv"],
        ));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert_eq!(ran.stdout, "n\n11\n");
        assert!(!ran.stderr.contains("warning"), "{}", ran.stderr);
    }
}
