//! `qd` through the test SSH servers of `docker/compose.yml`, with the real binary. `QD_CONFIG_DIR`
//! and `HOME` point to a temporary folder, so neither the user's connections nor their
//! `~/.ssh/known_hosts` take part. Runs have no terminal (`setsid`), except the ones on a
//! pseudo-terminal that answer the questions `qd` asks there.

use std::env;
use std::ffi::c_int;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Who does not trust the test CA, as the hint of qd names it.
const NOT_TRUSTING: &str = if cfg!(target_os = "linux") {
    "the system"
} else {
    "macOS"
};

const PASSWORD: &str = "qd_test";
/// The second SSH server, as the first one sees it, and its password.
const INNER: &str = "qd@sshd-inner";
const INNER_PASSWORD: &str = "qd_test_inner";
const PASSPHRASE: &str = "qd_test_passphrase";

/// `QD_TEST_SSH_ADDR`, else `127.0.0.1:52222`.
fn server() -> (String, u16) {
    let addr = env::var("QD_TEST_SSH_ADDR").unwrap_or_else(|_| "127.0.0.1:52222".into());
    let (host, port) = addr
        .rsplit_once(':')
        .expect("QD_TEST_SSH_ADDR is host:port");
    (
        host.to_owned(),
        port.parse().expect("QD_TEST_SSH_ADDR port"),
    )
}

fn ssh(user: &str) -> String {
    let (host, port) = server();
    format!("{user}@{host}:{port}")
}

fn keys_dir() -> PathBuf {
    env::var_os("QD_TEST_SSH_KEYS")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../docker/sshd/keys")
                .canonicalize()
                .expect("start the test SSH server: docker compose -f docker/compose.yml up -d")
        })
}

fn key(name: &str) -> String {
    keys_dir().join(name).display().to_string()
}

fn host_key() -> String {
    public_key("ssh_host_ed25519_key.pub")
}

fn public_key(name: &str) -> String {
    let text = fs::read_to_string(keys_dir().join(name)).unwrap();
    text.split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ")
}

fn ca() -> String {
    qd_driver::tls::testing::cert("ca.pem")
        .display()
        .to_string()
}

/// The databases of the compose file as the SSH server sees them, without TLS.
const POSTGRES: &str = "postgres://qd@postgres:5432/qd_test?sslmode=disable";
const MYSQL: &str = "mysql://qd@mysql:3306/qd_test?ssl_mode=DISABLED";
const MARIADB: &str = "mariadb://qd@mariadb:3306/qd_test?ssl_mode=DISABLED";
const SQLSERVER: &str = "sqlserver://qd@sqlserver:1433/qd_test?encrypt=false";

/// A folder for `QD_CONFIG_DIR` and `HOME`, removed on drop.
struct Home(PathBuf);

impl Home {
    fn new(name: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = env::temp_dir().join(format!(
            "qd-ssh-test-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    /// The server's key is known, in querydo's own file.
    fn trusting(name: &str) -> Self {
        let home = Self::new(name);
        home.write_known_hosts(&host_key());
        home
    }

    /// The keys of both servers are known.
    fn trusting_both(name: &str) -> Self {
        let home = Self::trusting(name);
        let inner = public_key("ssh_host_inner_ed25519_key.pub");
        let known = fs::read_to_string(home.known_hosts()).unwrap();
        fs::write(home.known_hosts(), format!("{known}sshd-inner {inner}\n")).unwrap();
        home
    }

    /// For `QD_SSH_CONFIG`: never the user's `~/.ssh/config`, which `ssh` finds without `HOME`.
    fn ssh_config(&self, hosts: &str) -> PathBuf {
        let path = self.0.join("ssh_config");
        let text = format!(
            "{hosts}\nHost *\n  IdentityFile none\n  IdentityAgent none\n  \
             UserKnownHostsFile none\n"
        );
        fs::write(&path, text).unwrap();
        path
    }

    fn write_known_hosts(&self, key: &str) {
        let (host, port) = server();
        let name = if port == 22 {
            host
        } else {
            format!("[{host}]:{port}")
        };
        fs::write(self.known_hosts(), format!("{name} {key}\n")).unwrap();
    }

    fn known_hosts(&self) -> PathBuf {
        self.0.join("known_hosts")
    }

    /// `qd` with no secret in its environment, no SSH agent and no terminal.
    fn qd(&self, args: &[&str]) -> Command {
        let mut command = self.qd_on_terminal(args);
        // SAFETY: setsid is async-signal-safe and touches nothing shared with the parent.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        command
    }

    /// As [`qd`](Self::qd), for [`Pty::spawn`] to give a terminal.
    fn qd_on_terminal(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
        command
            .args(args)
            .env("QD_CONFIG_DIR", &self.0)
            .env("HOME", &self.0)
            .env_remove("QD_PASSWORD")
            .env_remove("QD_SSH_PASSWORD")
            .env_remove("QD_SSH_JUMP_PASSWORD")
            .env_remove("QD_SSH_CONFIG")
            .env_remove("SSH_AUTH_SOCK")
            .stdin(Stdio::null());
        command
    }

    fn file(&self) -> String {
        fs::read_to_string(self.0.join("connections.toml")).unwrap_or_default()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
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

fn select(url: &str, ssh_args: &[&str]) -> Vec<String> {
    let mut args = vec!["--url", url];
    args.extend_from_slice(ssh_args);
    args.extend_from_slice(&["-e", "select 1 as n", "--format", "csv"]);
    args.into_iter().map(str::to_owned).collect()
}

fn strs(args: &[String]) -> Vec<&str> {
    args.iter().map(String::as_str).collect()
}

#[test]
fn every_database_through_the_tunnel_by_password() {
    let home = Home::trusting("databases");
    let via = ssh("qd");
    for url in [POSTGRES, MYSQL, MARIADB, SQLSERVER] {
        let args = select(url, &["--ssh", &via]);
        let ran = run(home
            .qd(&strs(&args))
            .env("QD_PASSWORD", PASSWORD)
            .env("QD_SSH_PASSWORD", PASSWORD));
        assert_eq!(ran.code, Some(0), "{url}: {}", ran.stderr);
        assert_eq!(ran.stdout, "n\n1\n", "{url}");
    }
}

#[test]
fn keys_passphrases_and_the_agent_log_in() {
    let home = Home::trusting("keys");
    let via = ssh("qd");
    for name in ["id_ed25519", "id_rsa", "id_ecdsa", "id_rsa_pem"] {
        let key = key(name);
        let args = select(POSTGRES, &["--ssh", &via, "--ssh-key", &key]);
        let ran = run(home.qd(&strs(&args)).env("QD_PASSWORD", PASSWORD));
        assert_eq!(ran.code, Some(0), "{name}: {}", ran.stderr);
        assert_eq!(ran.stdout, "n\n1\n", "{name}");
    }
    for name in ["id_ed25519_passphrase", "id_rsa_passphrase"] {
        let key = key(name);
        let args = select(POSTGRES, &["--ssh", &via, "--ssh-key", &key]);
        let ran = run(home
            .qd(&strs(&args))
            .env("QD_PASSWORD", PASSWORD)
            .env("QD_SSH_PASSWORD", PASSPHRASE));
        assert_eq!(ran.code, Some(0), "{name}: {}", ran.stderr);

        // Without the passphrase and without a terminal to type it.
        let ran = run(home.qd(&strs(&args)).env("QD_PASSWORD", PASSWORD));
        assert_eq!(ran.code, Some(3), "{name}: {}", ran.stderr);
        assert_eq!(
            ran.stderr,
            format!(
                "error: ssh: the key {key} needs a passphrase\nhint: set QD_SSH_PASSWORD, or run \
                 qd from a terminal to type it\n"
            )
        );

        let ran = run(home
            .qd(&strs(&args))
            .env("QD_PASSWORD", PASSWORD)
            .env("QD_SSH_PASSWORD", "wrong"));
        assert_eq!(ran.code, Some(3), "{name}: {}", ran.stderr);
        assert!(
            ran.stderr.contains("the passphrase is wrong"),
            "{name}: {}",
            ran.stderr
        );
    }

    let agent = Agent::start(&["id_ed25519"]);
    let args = select(POSTGRES, &["--ssh", &via, "--ssh-agent"]);
    let ran = run(home
        .qd(&strs(&args))
        .env("QD_PASSWORD", PASSWORD)
        // The agent logs in; a password lying around is not used.
        .env("QD_SSH_PASSWORD", "wrong")
        .env("SSH_AUTH_SOCK", &agent.socket));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "n\n1\n");

    let empty = Agent::start(&[]);
    let ran = run(home
        .qd(&strs(&args))
        .env("QD_PASSWORD", PASSWORD)
        .env("SSH_AUTH_SOCK", &empty.socket));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert!(ran.stderr.starts_with("error: ssh: "), "{}", ran.stderr);
}

#[test]
fn ssh_errors_say_what_to_check() {
    let home = Home::trusting("errors");
    let via = ssh("qd");
    let args = select(POSTGRES, &["--ssh", &via]);

    let ran = run(home.qd(&strs(&args)).env("QD_PASSWORD", PASSWORD));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    let (host, _) = server();
    assert_eq!(
        ran.stderr,
        format!(
            "error: ssh: the login to qd@{host} needs a password\nhint: set QD_SSH_PASSWORD, or \
             run qd from a terminal to type it\n"
        )
    );

    let ran = run(home
        .qd(&strs(&args))
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", "wrong"));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert!(
        ran.stderr
            .starts_with(&format!("error: ssh: login failed for qd@{host}")),
        "{}",
        ran.stderr
    );

    let no_forward = ssh("qd_noforward");
    let args = select(POSTGRES, &["--ssh", &no_forward]);
    let ran = run(home
        .qd(&strs(&args))
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", PASSWORD));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert!(
        ran.stderr.ends_with(
            "\nhint: the SSH server may not allow port forwarding (AllowTcpForwarding)\n"
        ),
        "{}",
        ran.stderr
    );

    // Keyboard-interactive with the password.
    let keyboard = ssh("qd_kbd");
    let args = select(POSTGRES, &["--ssh", &keyboard]);
    let ran = run(home
        .qd(&strs(&args))
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", PASSWORD));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);

    let nobody = format!("qd@{host}:1");
    let args = select(POSTGRES, &["--ssh", &nobody]);
    let ran = run(home
        .qd(&strs(&args))
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", PASSWORD));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert!(
        ran.stderr.starts_with("error: ssh: cannot reach")
            && ran
                .stderr
                .ends_with("\nhint: check the SSH host and port\n"),
        "{}",
        ran.stderr
    );

    // The database's address as the SSH server sees it.
    let elsewhere = POSTGRES.replace("postgres:5432", "postgres:5999");
    let args = select(&elsewhere, &["--ssh", &via]);
    let ran = run(home
        .qd(&strs(&args))
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", PASSWORD));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert!(ran.stderr.starts_with("error: "), "{}", ran.stderr);
    assert!(!ran.stderr.contains(PASSWORD), "{}", ran.stderr);
}

#[test]
fn ssh_flags_that_do_not_fit() {
    let home = Home::new("usage");
    let via = ssh("qd");
    for (args, message) in [
        (
            vec![
                "--url",
                "sqlite:///tmp/a.db",
                "--ssh",
                &via,
                "-e",
                "select 1",
            ],
            "error: SQLite connections do not go through SSH\n",
        ),
        (
            vec!["--conn", "pg", "--ssh", &via, "-e", "select 1"],
            "error: --ssh goes with --url; `pg` keeps its own SSH settings, changed with `qd \
             conn edit pg --ssh …`\n",
        ),
        (
            vec!["--url", POSTGRES, "--ssh", "@host", "-e", "select 1"],
            "error: cannot read --ssh \"@host\": give USER@HOST or USER@HOST:PORT, with an IPv6 \
             address in brackets\n",
        ),
        (
            vec!["schema", "--conn", "pg", "--ssh", &via],
            "error: --ssh goes with --url; `pg` keeps its own SSH settings, changed with `qd \
             conn edit pg --ssh …`\n",
        ),
        (
            vec![
                "import",
                "--url",
                "sqlite:///tmp/a.db",
                "--ssh",
                &via,
                "--table",
                "t",
                "a.csv",
            ],
            "error: SQLite connections do not go through SSH\n",
        ),
    ] {
        let ran = run(&mut home.qd(&args));
        assert_eq!(ran.code, Some(2), "{args:?}: {}", ran.stderr);
        assert_eq!(ran.stderr, message, "{args:?}");
    }
    let ran = run(&mut home.qd(&["--url", POSTGRES, "--ssh-agent", "-e", "select 1"]));
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert!(ran.stderr.contains("--ssh"), "{}", ran.stderr);
}

#[test]
fn an_unknown_host_needs_a_terminal() {
    let home = Home::new("unknown");
    let args = select(POSTGRES, &["--ssh", &ssh("qd")]);
    let ran = run(home
        .qd(&strs(&args))
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", PASSWORD));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    let (host, port) = server();
    assert!(
        ran.stderr.starts_with(&format!(
            "error: ssh: the authenticity of {host}:{port} can't be established; ED25519 key \
             fingerprint is SHA256:"
        )),
        "{}",
        ran.stderr
    );
    assert!(
        ran.stderr.ends_with(
            "\nhint: run qd once from a terminal to check the fingerprint and trust the host\n"
        ),
        "{}",
        ran.stderr
    );
    assert!(!home.known_hosts().exists());
}

#[test]
fn a_changed_host_key_is_never_asked_about() {
    let home = Home::new("changed");
    let other = fs::read_to_string(keys_dir().join("id_ed25519.pub")).unwrap();
    let other: Vec<&str> = other.split_whitespace().take(2).collect();
    home.write_known_hosts(&other.join(" "));
    let args = select(POSTGRES, &["--ssh", &ssh("qd")]);
    let mut pty = Pty::spawn(
        home.qd_on_terminal(&strs(&args))
            .env("QD_PASSWORD", PASSWORD)
            .env("QD_SSH_PASSWORD", PASSWORD),
    );
    let ran = pty.wait();
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    let (host, port) = server();
    assert_eq!(
        ran.stderr,
        format!(
            "error: ssh: the key of {host}:{port} changed; the saved key is on line 1 of {}. If \
             the new key is expected, delete that line and connect again\n",
            home.known_hosts().display()
        )
    );
    assert_eq!(pty.output(), "", "nothing is asked");
}

/// The question about a new host key, on the terminal; yes saves the key, so the next run does not
/// ask.
#[test]
fn an_unknown_host_trusted_on_the_terminal() {
    let home = Home::new("trust");
    let args = select(POSTGRES, &["--ssh", &ssh("qd")]);
    let (host, port) = server();

    let mut pty = Pty::spawn(
        home.qd_on_terminal(&strs(&args))
            .env("QD_PASSWORD", PASSWORD)
            .env("QD_SSH_PASSWORD", PASSWORD),
    );
    pty.expect("Trust this host and continue? [y/N] ");
    pty.send("n");
    let ran = pty.wait();
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert_eq!(ran.stderr, "error: the SSH server's key was not trusted\n");
    assert!(!home.known_hosts().exists());

    let mut pty = Pty::spawn(
        home.qd_on_terminal(&strs(&args))
            .env("QD_PASSWORD", PASSWORD)
            .env("QD_SSH_PASSWORD", PASSWORD),
    );
    pty.expect("Trust this host and continue? [y/N] ");
    pty.send("yes");
    let ran = pty.wait();
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "n\n1\n");
    let question = pty.output();
    assert!(
        question.starts_with(&format!(
            "The authenticity of host '{host}:{port}' can't be established.\r\nED25519 key \
             fingerprint is SHA256:"
        )),
        "{question:?}"
    );
    assert!(
        ran.stderr.starts_with(&format!(
            "Saved the key of {host}:{port} in {}.\n(1 row, ",
            home.known_hosts().display()
        )),
        "{}",
        ran.stderr
    );
    let saved = fs::read_to_string(home.known_hosts()).unwrap();
    assert!(saved.ends_with(&format!("{}\n", host_key())), "{saved}");

    let ran = run(home
        .qd(&strs(&args))
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", PASSWORD));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(ran.stderr.starts_with("(1 row, "), "{}", ran.stderr);
}

/// Trust, the SSH password and the database password, one after the other on the terminal.
#[test]
fn every_secret_typed_on_the_terminal() {
    let home = Home::new("typed");
    let args = select(POSTGRES, &["--ssh", &ssh("qd")]);
    let (host, _) = server();
    let mut pty = Pty::spawn(&mut home.qd_on_terminal(&strs(&args)));
    pty.expect("[y/N] ");
    pty.send("y");
    pty.expect(&format!("SSH password for qd@{host}: "));
    pty.send(PASSWORD);
    pty.expect("Password for qd@postgres:5432: ");
    pty.send(PASSWORD);
    let ran = pty.wait();
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "n\n1\n");
    assert!(!pty.output().contains(PASSWORD), "{}", pty.output());

    let key = key("id_ed25519_passphrase");
    let args = select(POSTGRES, &["--ssh", &ssh("qd"), "--ssh-key", &key]);
    let mut pty = Pty::spawn(
        home.qd_on_terminal(&strs(&args))
            .env("QD_PASSWORD", PASSWORD),
    );
    pty.expect(&format!("Passphrase for the key {key}: "));
    pty.send(PASSPHRASE);
    let ran = pty.wait();
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
}

/// The default TLS mode goes by the database's host, also through SSH: `postgres` is not local, so
/// a URL without a TLS mode checks the certificate, by the name `postgres` it is for.
#[test]
fn tls_through_the_tunnel_checks_the_real_host_name() {
    let home = Home::trusting("tls");
    let via = ssh("qd");
    let check = "select ssl::int as ssl from pg_stat_ssl where pid = pg_backend_pid()";
    let url = "postgres://qd@postgres:5432/qd_test";
    let ran = run(home
        .qd(&["--url", url, "--ssh", &via, "-e", check])
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", PASSWORD));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        format!(
            "error: TLS: invalid peer certificate: UnknownIssuer\nhint: the URL names no TLS mode, \
             so qd checks the certificate and the host name of a server other than localhost\n\
             hint: {NOT_TRUSTING} does not trust the CA that signed the server's certificate; add \
             the CA file from the server's provider to the URL: sslrootcert=FILE\n"
        )
    );

    let with_ca = format!("{url}?sslrootcert={}", ca());
    let ran = run(home
        .qd(&[
            "--url", &with_ca, "--ssh", &via, "-e", check, "--format", "csv",
        ])
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", PASSWORD));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "ssl\n1\n");
}

#[test]
fn schema_and_import_go_through_the_tunnel() {
    let home = Home::trusting("schema");
    let via = ssh("qd");
    let ran = run(home
        .qd(&[
            "schema", "--url", POSTGRES, "--ssh", &via, "--format", "csv",
        ])
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", PASSWORD));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(ran.stdout.starts_with("name,default\n"), "{}", ran.stdout);
    assert!(ran.stdout.contains("\npublic,true\n"), "{}", ran.stdout);

    let table = format!("qd_ssh_import_{}", std::process::id());
    let sql = |sql: &str| {
        let ran = run(home
            .qd(&[
                "--url", POSTGRES, "--ssh", &via, "-e", sql, "--format", "csv", "--yes",
            ])
            .env("QD_PASSWORD", PASSWORD)
            .env("QD_SSH_PASSWORD", PASSWORD));
        assert_eq!(ran.code, Some(0), "{sql}: {}", ran.stderr);
        ran.stdout
    };
    sql(&format!(
        "drop table if exists {table}; create table {table} (id int, name text)"
    ));
    let file = home.0.join("rows.csv");
    fs::write(&file, "id,name\n1,a\n2,b\n").unwrap();
    let ran = run(home
        .qd(&[
            "import",
            "--url",
            POSTGRES,
            "--ssh",
            &via,
            "--table",
            &table,
            file.to_str().unwrap(),
        ])
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", PASSWORD));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        ran.stderr
            .starts_with(&format!("Imported 2 rows into public.{table} in ")),
        "{}",
        ran.stderr
    );
    assert_eq!(
        sql(&format!("select id, name from {table} order by id")),
        "id,name\n1,a\n2,b\n"
    );
    sql(&format!("drop table {table}"));
}

/// `qd conn add/edit` save the SSH settings in `[connections.ssh]`; `--conn` uses them.
#[test]
fn saved_connections_keep_their_ssh_settings() {
    let home = Home::trusting("saved");
    let via = ssh("qd");
    let key = key("id_ed25519");
    let ran = run(&mut home.qd(&[
        "conn",
        "add",
        "tunnel",
        "--url",
        POSTGRES,
        "--ssh",
        &via,
        "--ssh-key",
        &key,
        "--no-test",
    ]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let (host, port) = server();
    assert_eq!(
        ran.stderr,
        format!(
            "Saved tunnel (postgres://qd@postgres:5432/qd_test?sslmode=disable); no password \
             saved; through SSH qd@{host}:{port} with the key {key} (no passphrase saved).\n"
        )
    );
    let file = home.file();
    assert!(
        file.contains(&format!(
            "[connections.ssh]\nhost = \"{host}\"\nport = {port}\nuser = \"qd\"\nauth = \"key\"\nkey = \"{key}\"\n"
        )),
        "{file}"
    );

    let ran = run(home
        .qd(&["--conn", "tunnel", "-e", "select 1 as n", "--format", "csv"])
        .env("QD_PASSWORD", PASSWORD));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "n\n1\n");

    let ran = run(&mut home.qd(&["conn", "list", "--format", "tsv"]));
    let row: Vec<&str> = ran.stdout.lines().nth(1).unwrap().split('\t').collect();
    assert_eq!(row[6], format!("qd@{host}:{port}"));

    // Through the agent: nothing to save in the keychain.
    let agent = Agent::start(&["id_ed25519"]);
    let ran = run(&mut home.qd(&[
        "conn",
        "edit",
        "tunnel",
        "--ssh",
        &via,
        "--ssh-agent",
        "--no-test",
    ]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        ran.stderr.ends_with(&format!(
            "; through SSH qd@{host}:{port} with the SSH agent.\n"
        )),
        "{}",
        ran.stderr
    );
    assert!(
        home.file().contains("auth = \"agent\"\n"),
        "{}",
        home.file()
    );
    let ran = run(home
        .qd(&["--conn", "tunnel", "-e", "select 1 as n", "--format", "csv"])
        .env("QD_PASSWORD", PASSWORD)
        .env("SSH_AUTH_SOCK", &agent.socket));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "n\n1\n");
    let ran = run(&mut home.qd(&["conn", "edit", "tunnel", "--ssh-password"]));
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        "error: `tunnel` logs in to SSH with the keys of the SSH agent, which takes no password\n"
    );

    // A failed try saves nothing.
    let before = home.file();
    let ran = run(home
        .qd(&["conn", "edit", "tunnel", "--ssh", &ssh("qd_noforward")])
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", PASSWORD));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert_eq!(home.file(), before);

    let ran = run(&mut home.qd(&["conn", "edit", "tunnel", "--no-ssh", "--no-test"]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        !home.file().contains("[connections.ssh]"),
        "{}",
        home.file()
    );

    let ran = run(&mut home.qd(&["conn", "edit", "tunnel", "--ssh-password"]));
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        "error: `tunnel` does not go through SSH; give --ssh USER@HOST with --ssh-password\n"
    );

    let ran = run(&mut home.qd(&[
        "conn",
        "add",
        "file",
        "--url",
        "sqlite:///tmp/a.db",
        "--ssh",
        &via,
        "--no-test",
    ]));
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        "error: SQLite connections do not go through SSH\n"
    );
}

#[test]
fn a_jump_host_in_front_of_the_ssh_server() {
    let home = Home::trusting_both("jump");
    let via = ssh("qd");
    let key = key("id_ed25519_passphrase");
    let args = select(POSTGRES, &["--ssh", INNER, "--ssh-jump", &via]);
    let ran = run(home
        .qd(&strs(&args))
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", INNER_PASSWORD)
        .env("QD_SSH_JUMP_PASSWORD", PASSWORD));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "n\n1\n");

    let args = select(
        MYSQL,
        &["--ssh", INNER, "--ssh-jump", &via, "--ssh-jump-key", &key],
    );
    let ran = run(home
        .qd(&strs(&args))
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", INNER_PASSWORD)
        .env("QD_SSH_JUMP_PASSWORD", PASSPHRASE));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);

    // Each secret has its variable, and each error names the server it is about.
    let ran = run(home
        .qd(&strs(&args))
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", INNER_PASSWORD));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        format!(
            "error: ssh: the key {key} needs a passphrase\nhint: set QD_SSH_JUMP_PASSWORD, or \
             run qd from a terminal to type it\n"
        )
    );
    let ran = run(home
        .qd(&strs(&args))
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", PASSWORD)
        .env("QD_SSH_JUMP_PASSWORD", PASSPHRASE));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        "error: ssh: login failed for qd@sshd-inner, reached through 127.0.0.1: the server did \
         not accept the password\n"
    );

    let args = select(POSTGRES, &["--ssh", INNER, "--ssh-jump", "qd@127.0.0.1:1"]);
    let ran = run(home.qd(&strs(&args)).env("QD_PASSWORD", PASSWORD));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert!(
        ran.stderr
            .starts_with("error: ssh: cannot reach the jump host 127.0.0.1:1: ")
            && ran
                .stderr
                .ends_with("\nhint: check the host and port of the jump host\n"),
        "{}",
        ran.stderr
    );
}

/// Two servers to trust and three secrets, each asked once.
#[test]
fn everything_about_two_servers_typed_on_the_terminal() {
    let home = Home::new("jump-typed");
    let (host, _) = server();
    let args = select(POSTGRES, &["--ssh", INNER, "--ssh-jump", &ssh("qd")]);
    let mut pty = Pty::spawn(&mut home.qd_on_terminal(&strs(&args)));
    pty.expect("[y/N] ");
    pty.send("y");
    pty.expect(&format!("SSH password for qd@{host}: "));
    pty.send(PASSWORD);
    pty.expect(&format!(
        "The authenticity of host 'sshd-inner:22', reached through {host}, can't be established."
    ));
    pty.expect("[y/N] ");
    pty.send("y");
    pty.expect("SSH password for qd@sshd-inner: ");
    pty.send(INNER_PASSWORD);
    pty.expect("Password for qd@postgres:5432: ");
    pty.send(PASSWORD);
    let ran = pty.wait();
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "n\n1\n");
    assert!(!pty.output().contains(PASSWORD), "{}", pty.output());
}

fn acme(more: &str) -> String {
    let (host, port) = server();
    format!(
        "Host acme-bastion\n  HostName {host}\n  Port {port}\n  User qd\n  IdentityFile {}\n\
         Host acme-db\n  HostName sshd-inner\n  User qd\n  ProxyJump acme-bastion\n  {more}\n",
        key("id_ed25519")
    )
}

#[test]
fn a_name_in_the_ssh_config_is_the_way() {
    let home = Home::trusting_both("name");
    let config = home.ssh_config(&acme(""));
    let args = select(POSTGRES, &["--ssh-config", "acme-db"]);
    let ran = run(home
        .qd(&strs(&args))
        .env("QD_SSH_CONFIG", &config)
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", INNER_PASSWORD));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "n\n1\n");

    let ran = run(home
        .qd(&strs(&args))
        .env("QD_SSH_CONFIG", &config)
        .env("QD_PASSWORD", PASSWORD));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        "error: ssh: the login to qd@sshd-inner needs a password\nhint: set QD_SSH_PASSWORD, or \
         run qd from a terminal to type it\n"
    );

    let broken = home.ssh_config("Host acme-db\n  NoSuchSetting yes\n");
    let ran = run(home
        .qd(&strs(&args))
        .env("QD_SSH_CONFIG", &broken)
        .env("QD_PASSWORD", PASSWORD));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert!(
        ran.stderr
            .starts_with("error: ssh: cannot read the settings of acme-db: ")
            && ran.stderr.contains("line 2"),
        "{}",
        ran.stderr
    );

    let nobody = home.ssh_config("Host acme-db\n  HostName 127.0.0.1\n  Port 1\n  User qd\n");
    let ran = run(home
        .qd(&strs(&args))
        .env("QD_SSH_CONFIG", &nobody)
        .env("QD_PASSWORD", PASSWORD));
    assert_eq!(ran.code, Some(3), "{}", ran.stderr);
    assert!(
        ran.stderr
            .starts_with("error: ssh: cannot reach acme-db (127.0.0.1:1): ")
            && ran
                .stderr
                .ends_with("\nhint: see whether `ssh acme-db` gets there from a terminal\n"),
        "{}",
        ran.stderr
    );

    for (args, message) in [
        (
            vec!["--url", POSTGRES, "--ssh-config", "a b", "-e", "select 1"],
            "error: cannot use --ssh-config \"a b\": ",
        ),
        (
            vec!["--conn", "pg", "--ssh-config", "acme-db", "-e", "select 1"],
            "error: --ssh-config goes with --url; `pg` keeps its own SSH settings",
        ),
        (
            vec![
                "--url",
                "sqlite:///tmp/a.db",
                "--ssh-config",
                "x",
                "-e",
                "select 1",
            ],
            "error: SQLite connections do not go through SSH",
        ),
    ] {
        let ran = run(&mut home.qd(&args));
        assert_eq!(ran.code, Some(2), "{args:?}: {}", ran.stderr);
        assert!(ran.stderr.starts_with(message), "{args:?}: {}", ran.stderr);
    }
}

#[test]
fn saved_connections_keep_the_jump_host_or_the_name() {
    let home = Home::trusting_both("saved-jump");
    let via = ssh("qd");
    let (key, jump_key) = (key("id_ed25519"), key("id_rsa"));
    let ran = run(&mut home.qd(&[
        "conn",
        "add",
        "jump",
        "--url",
        POSTGRES,
        "--ssh",
        INNER,
        "--ssh-key",
        &key,
        "--ssh-jump",
        &via,
        "--ssh-jump-key",
        &jump_key,
        "--no-test",
    ]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        ran.stderr.ends_with(&format!(
            "; through SSH qd@sshd-inner:22 with the key {key} (no passphrase saved); behind \
             {via} with the key {jump_key} (no passphrase saved).\n"
        )),
        "{}",
        ran.stderr
    );
    let qd = |args: &[&str]| {
        let mut command = home.qd(args);
        command.env("QD_PASSWORD", PASSWORD);
        command
    };
    let query = &["--conn", "jump", "-e", "select 1 as n", "--format", "csv"];
    let ran = run(&mut qd(query));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "n\n1\n");
    let listed = || {
        let ran = run(&mut home.qd(&["conn", "list", "--format", "tsv"]));
        let row = ran.stdout.lines().nth(1).unwrap().to_owned();
        row.split('\t').nth(6).unwrap().to_owned()
    };
    assert_eq!(listed(), format!("qd@sshd-inner:22 through {via}"));

    // `--url` alone keeps the way; the copy has it too.
    let ran = run(&mut home.qd(&["conn", "edit", "jump", "--url", MYSQL, "--no-test"]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        home.file().contains("[connections.ssh.jump]"),
        "{}",
        home.file()
    );

    let config = home.ssh_config(&acme(&format!("IdentityFile {key}")));
    let ran = run(&mut home.qd(&[
        "conn",
        "edit",
        "jump",
        "--ssh-config",
        "acme-db",
        "--no-test",
    ]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        ran.stderr.ends_with(
            "; through SSH acme-db in ~/.ssh/config (no password or passphrase saved).\n"
        ),
        "{}",
        ran.stderr
    );
    let file = home.file();
    assert!(
        file.contains("[connections.ssh]\nconfig = \"acme-db\"\n"),
        "{file}"
    );
    assert!(
        !file.contains("sshd-inner") && !file.contains("[connections.ssh.jump]"),
        "{file}"
    );
    assert_eq!(listed(), "acme-db in ~/.ssh/config");
    let ran = run(qd(query).env("QD_SSH_CONFIG", &config));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);

    for (ssh, message) in [
        (
            vec![],
            "error: `jump` goes through no jump host; give --ssh USER@HOST --ssh-jump USER@HOST \
             with --ssh-jump-password\n",
        ),
        (
            vec!["--ssh", INNER, "--ssh-jump", &via, "--ssh-jump-agent"],
            "error: `jump` logs in to the jump host with the keys of the SSH agent, which takes \
             no password\n",
        ),
    ] {
        let mut args = vec!["conn", "edit", "jump", "--ssh-jump-password"];
        args.extend(ssh);
        let ran = run(&mut home.qd(&args));
        assert_eq!(ran.code, Some(2), "{args:?}: {}", ran.stderr);
        assert_eq!(ran.stderr, message);
    }
    assert_eq!(home.file(), file, "a refused change saves nothing");
}

/// The default TLS mode of `qd conn add`: a host other than localhost gets TLS that checks the
/// certificate, saved as `[connections.tls]`; a local one gets none.
#[test]
fn conn_add_saves_the_default_tls_mode() {
    let home = Home::new("tls-default");
    for (name, url, tls) in [
        (
            "remote",
            "postgres://qd@db.internal/app",
            Some("mode = \"verify-full\""),
        ),
        ("local", "postgres://qd@127.0.0.1:55432/qd_test", None),
        (
            "asked",
            "postgres://qd@db.internal/app?sslmode=disable",
            Some("mode = \"disable\""),
        ),
    ] {
        let ran = run(&mut home.qd(&["conn", "add", name, "--url", url, "--no-test"]));
        assert_eq!(ran.code, Some(0), "{name}: {}", ran.stderr);
        let file = home.file();
        let entry = &file[file.rfind("[[connections]]").unwrap()..];
        match tls {
            Some(mode) => assert!(
                entry.contains(&format!("[connections.tls]\n{mode}\n")),
                "{name}: {entry}"
            ),
            None => assert!(!entry.contains("[connections.tls]"), "{name}: {entry}"),
        }
    }
    let ran = run(&mut home.qd(&["conn", "list", "--format", "tsv"]));
    assert!(
        ran.stdout
            .contains("\tpostgres://qd@db.internal/app?sslmode=verify-full\t"),
        "{}",
        ran.stdout
    );
}

#[cfg(target_os = "macos")]
mod keychain {
    use super::*;

    /// Deletes the keychain items of the connections in `home` when a test ends.
    struct Cleanup<'a>(&'a Home);

    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            for id in ids(self.0) {
                for secret in ["password", "ssh", "ssh-jump"] {
                    let account = format!("{id}:{secret}");
                    security(&["delete-generic-password", "-s", "querydo", "-a", &account]);
                }
            }
        }
    }

    fn ids(home: &Home) -> Vec<String> {
        run(&mut home.qd(&["conn", "list", "--format", "tsv"]))
            .stdout
            .lines()
            .skip(1)
            .map(|line| line.split('\t').nth(5).unwrap().to_owned())
            .collect()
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

    fn in_keychain(account: &str) -> bool {
        security(&["find-generic-password", "-s", "querydo", "-a", account]) == Some(0)
    }

    /// The SSH password goes to `<id>:ssh`, never to the file or the output.
    #[test]
    fn the_ssh_password_is_kept_in_the_keychain() {
        // HOME stays the user's: the keychain is found through it.
        let home = Home::trusting("keychain");
        let _cleanup = Cleanup(&home);
        let via = ssh("qd");
        let qd = |args: &[&str]| {
            let mut command = home.qd(args);
            command.env("HOME", env::var_os("HOME").unwrap());
            command
        };
        let ran = run(qd(&["conn", "add", "kc", "--url", POSTGRES, "--ssh", &via])
            .env("QD_PASSWORD", PASSWORD)
            .env("QD_SSH_PASSWORD", PASSWORD));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        let (host, port) = server();
        assert!(
            ran.stderr.ends_with(&format!(
                "; password in the {keychain}; through SSH qd@{host}:{port} (password in the \
                 {keychain}).\n",
                keychain = qd_store::KEYCHAIN_NAME
            )),
            "{}",
            ran.stderr
        );
        let id = ids(&home)[0].clone();
        assert!(in_keychain(&format!("{id}:ssh")));
        assert!(
            home.file()
                .contains("auth = \"password\"\nsecret = \"keychain\"\n"),
            "{}",
            home.file()
        );

        // The saved secrets win over wrong ones left in the environment.
        let ran = run(
            qd(&["--conn", "kc", "-e", "select 1 as n", "--format", "csv"])
                .env("QD_PASSWORD", "wrong")
                .env("QD_SSH_PASSWORD", "wrong"),
        );
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert_eq!(ran.stdout, "n\n1\n");

        // A new SSH password is tried before it is saved.
        let ran =
            run(qd(&["conn", "edit", "kc", "--ssh-password"]).env("QD_SSH_PASSWORD", "wrong"));
        assert_eq!(ran.code, Some(3), "{}", ran.stderr);
        let ran = run(&mut qd(&["--conn", "kc", "-e", "select 1"]));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);

        // A saved one that stopped working says how to replace it.
        let ran = run(qd(&["conn", "edit", "kc", "--ssh-password", "--no-test"])
            .env("QD_SSH_PASSWORD", "stale"));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        let ran = run(&mut qd(&["--conn", "kc", "-e", "select 1"]));
        assert_eq!(ran.code, Some(3), "{}", ran.stderr);
        assert!(
            ran.stderr.ends_with(
                "\nhint: the SSH password saved for `kc` was refused; save a new one with `qd \
                 conn edit kc --ssh-password`\n"
            ),
            "{}",
            ran.stderr
        );
        let ran =
            run(qd(&["conn", "edit", "kc", "--ssh-password"]).env("QD_SSH_PASSWORD", PASSWORD));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        let ran = run(&mut qd(&["--conn", "kc", "-e", "select 1"]));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);

        // Without SSH the SSH secret leaves the keychain.
        let ran = run(&mut qd(&["conn", "edit", "kc", "--no-ssh", "--no-test"]));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert!(!in_keychain(&format!("{id}:ssh")));
        assert!(in_keychain(&format!("{id}:password")));

        let ran = run(&mut qd(&["conn", "remove", "kc"]));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert!(!in_keychain(&format!("{id}:password")));
    }
    /// The jump host's password goes to `<id>:ssh-jump`.
    #[test]
    fn the_password_of_the_jump_host_is_kept_beside_it() {
        let home = Home::trusting_both("keychain-jump");
        let _cleanup = Cleanup(&home);
        let via = ssh("qd");
        let qd = |args: &[&str]| {
            let mut command = home.qd(args);
            command.env("HOME", env::var_os("HOME").unwrap());
            command
        };
        let ran = run(qd(&[
            "conn",
            "add",
            "kc",
            "--url",
            POSTGRES,
            "--ssh",
            INNER,
            "--ssh-jump",
            &via,
        ])
        .env("QD_PASSWORD", PASSWORD)
        .env("QD_SSH_PASSWORD", INNER_PASSWORD)
        .env("QD_SSH_JUMP_PASSWORD", PASSWORD));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        let file = home.file();
        assert!(
            !file.contains(INNER_PASSWORD) && !ran.stderr.contains(INNER_PASSWORD),
            "{file}"
        );
        let query = |name: &str| run(&mut qd(&["--conn", name, "-e", "select 1"]));
        let ran = query("kc");
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);

        let ran = run(&mut qd(&["conn", "duplicate", "kc", "copy"]));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        let found = ids(&home);
        for id in &found {
            assert!(in_keychain(&format!("{id}:ssh-jump")), "{id}");
        }
        let ran = query("copy");
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);

        // One that stopped working says which of the two to replace.
        let ran = run(
            qd(&["conn", "edit", "copy", "--ssh-jump-password", "--no-test"])
                .env("QD_SSH_JUMP_PASSWORD", "stale"),
        );
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        let ran = query("copy");
        assert_eq!(ran.code, Some(3), "{}", ran.stderr);
        assert!(
            ran.stderr.ends_with(
                "\nhint: the jump host password saved for `copy` was refused; save a new one \
                 with `qd conn edit copy --ssh-jump-password`\n"
            ),
            "{}",
            ran.stderr
        );
        let ran = run(qd(&["conn", "edit", "copy", "--ssh-jump-password"])
            .env("QD_SSH_JUMP_PASSWORD", PASSWORD));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert_eq!(query("copy").code, Some(0));

        // Straight to a server without a jump host: its secret leaves the keychain.
        let ran =
            run(qd(&["conn", "edit", "copy", "--ssh", &via]).env("QD_SSH_PASSWORD", PASSWORD));
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert!(!in_keychain(&format!("{}:ssh-jump", found[1])));
        assert!(in_keychain(&format!("{}:ssh", found[1])));
        assert_eq!(query("copy").code, Some(0));

        for name in ["kc", "copy"] {
            let ran = run(&mut qd(&["conn", "remove", name]));
            assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        }
        for id in &found {
            for secret in ["password", "ssh", "ssh-jump"] {
                assert!(!in_keychain(&format!("{id}:{secret}")), "{id}:{secret}");
            }
        }
    }
}

/// `ssh-agent` of the system on a socket of its own: never the user's agent.
struct Agent {
    child: Child,
    socket: PathBuf,
    _dir: Home,
}

impl Agent {
    fn start(keys: &[&str]) -> Self {
        let dir = Home::new("agent");
        let socket = dir.0.join("agent.sock");
        let child = Command::new("ssh-agent")
            .arg("-D")
            .arg("-a")
            .arg(&socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("ssh-agent");
        let started = Instant::now();
        while !socket.exists() {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "ssh-agent did not start"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        for name in keys {
            let status = Command::new("ssh-add")
                .arg("-q")
                .arg(key(name))
                .env("SSH_AUTH_SOCK", &socket)
                .stdin(Stdio::null())
                .status()
                .expect("ssh-add");
            assert!(status.success(), "ssh-add {name}");
        }
        Self {
            child,
            socket,
            _dir: dir,
        }
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `qd` on a pseudo-terminal of its own, which becomes its `/dev/tty`; stdout and stderr stay
/// pipes.
struct Pty {
    child: Option<Child>,
    master: File,
    output: Arc<Mutex<Vec<u8>>>,
    /// Where the next [`expect`](Self::expect) looks from.
    seen: usize,
    reader: Option<JoinHandle<()>>,
}

impl Pty {
    fn spawn(command: &mut Command) -> Self {
        let (mut master, mut slave): (c_int, c_int) = (0, 0);
        // SAFETY: openpty writes the two descriptors; the other arguments may be null.
        let opened = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(opened, 0, "openpty");
        // Other tests spawn processes meanwhile; none of them may hold this terminal open.
        // SAFETY: fcntl on descriptors this function owns.
        unsafe {
            libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        // SAFETY: setsid and ioctl are async-signal-safe; the slave stays open in the child.
        unsafe {
            command.pre_exec(move || {
                if libc::setsid() < 0 || libc::fcntl(slave, libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(slave, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                libc::close(master);
                Ok(())
            });
        }
        let child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run qd on a terminal");
        // SAFETY: both descriptors came from openpty and are owned here from now on.
        let (master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
        drop(slave);
        let output = Arc::new(Mutex::new(Vec::new()));
        let mut reading = master.try_clone().unwrap();
        let shared = Arc::clone(&output);
        let reader = std::thread::spawn(move || {
            let mut buffer = [0; 1024];
            while let Ok(read) = reading.read(&mut buffer) {
                if read == 0 {
                    break;
                }
                shared.lock().unwrap().extend_from_slice(&buffer[..read]);
            }
        });
        Self {
            child: Some(child),
            master,
            output,
            seen: 0,
            reader: Some(reader),
        }
    }

    fn output(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned()
    }

    /// Waits until the terminal shows `text` after what earlier calls waited for.
    fn expect(&mut self, text: &str) {
        let started = Instant::now();
        loop {
            let output = self.output();
            if let Some(at) = output[self.seen.min(output.len())..].find(text) {
                self.seen += at + text.len();
                return;
            }
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "the terminal never showed {text:?}; it shows {output:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn send(&mut self, line: &str) {
        self.master
            .write_all(format!("{line}\n").as_bytes())
            .unwrap();
    }

    fn wait(&mut self) -> Ran {
        let child = self.child.take().expect("waited once");
        let output = child.wait_with_output().expect("wait for qd");
        // The reader ends when the last holder of the terminal is gone.
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        Ran {
            code: output.status.code(),
            stdout: String::from_utf8(output.stdout).expect("UTF-8 stdout"),
            stderr: String::from_utf8(output.stderr).expect("UTF-8 stderr"),
        }
    }
}
