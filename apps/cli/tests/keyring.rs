//! What `qd` says of a secret it could not delete from a locked keyring: a command of
//! `secret-tool`, libsecret's own tool, that deletes the item. A test program of its own, since
//! locking the keyring is for the whole session. `scripts/linux.sh test` and CI run it with an
//! unlocked GNOME Keyring whose password, `querydo-test`, guards nothing.
#![cfg(target_os = "linux")]

#[allow(dead_code)]
mod common;

use std::env;
use std::fs;
use std::io::Write as _;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread::sleep;
use std::time::{Duration, Instant};

use secret_service::EncryptionType;
use secret_service::blocking::SecretService;

use common::run;

const KEYRING_PASSWORD: &str = "querydo-test";
/// Never reached: every connection is saved with `--no-test`.
const URL: &str = "postgres://qd@127.0.0.1:55432/qd_test";
const SSH: &str = "qd@127.0.0.1:52222";
const PASSWORD: &str = "pw-MARKER-b4a1";
const SSH_PASSWORD: &str = "ssh-MARKER-b4a1";

static KEYRING: Mutex<()> = Mutex::new(());

fn turn() -> MutexGuard<'static, ()> {
    KEYRING.lock().unwrap_or_else(PoisonError::into_inner)
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = env::temp_dir().join(format!("qd-keyring-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

/// `qd` with its connections in `dir` and no terminal, so it may not unlock the keyring.
fn qd(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qd"));
    command
        .args(args)
        .env("QD_CONFIG_DIR", dir)
        .env_remove("QD_PASSWORD")
        .env_remove("QD_SSH_PASSWORD")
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

/// Adds `kc`, with its password and the password of an SSH login in the keyring, and gives its id.
fn add(dir: &Path) -> String {
    let ran = run(qd(
        dir,
        &["conn", "add", "kc", "--url", URL, "--ssh", SSH, "--no-test"],
    )
    .env("QD_PASSWORD", PASSWORD)
    .env("QD_SSH_PASSWORD", SSH_PASSWORD));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let ran = run(&mut qd(dir, &["conn", "list", "--format", "tsv"]));
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let line = ran.stdout.lines().nth(1).expect("kc is listed");
    line.split('\t').nth(5).unwrap().to_owned()
}

/// What another program reads.
fn looked_up(account: &str) -> Option<String> {
    let output = Command::new("secret-tool")
        .args(["lookup", "service", "querydo", "username", account])
        .output()
        .unwrap();
    output
        .status
        .success()
        .then(|| String::from_utf8(output.stdout).unwrap())
}

/// Runs each command of the hint, as one pastes it into a shell.
fn run_hint(stderr: &str) -> usize {
    let hint = stderr
        .lines()
        .find_map(|line| line.strip_prefix("hint: delete it with "))
        .unwrap_or_else(|| panic!("no hint: {stderr}"));
    let commands: Vec<&str> = hint
        .split(" and ")
        .map(|command| command.trim_matches('`'))
        .collect();
    for command in &commands {
        let status = Command::new("sh").args(["-c", command]).status().unwrap();
        assert!(status.success(), "{command}");
    }
    commands.len()
}

/// Deletes the items of the connection when a test ends, even midway.
struct Cleanup(String);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for kind in ["password", "ssh"] {
            let account = format!("{}:{kind}", self.0);
            let _ = Command::new("secret-tool")
                .args(["clear", "service", "querydo", "username", &account])
                .status();
        }
    }
}

/// The keyring stays locked until this drops, which unlocks it also when a test fails midway:
/// the test programs after this one need it open.
struct Locked;

impl Locked {
    fn keyring() -> Self {
        let service = SecretService::connect(EncryptionType::Dh).unwrap();
        service.get_default_collection().unwrap().lock().unwrap();
        Locked
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        unlock_keyring();
    }
}

/// What `scripts/linux.sh oo7` sets.
fn on_oo7() -> bool {
    env::var_os("QD_TEST_KEYRING").is_some_and(|name| name == "oo7")
}

fn keyring_unlocked() -> bool {
    SecretService::connect(EncryptionType::Dh)
        .ok()
        .and_then(|service| service.get_default_collection().ok()?.is_locked().ok())
        == Some(false)
}

/// A running daemon does not take `--unlock`; one that replaces it opens the keyring from its file.
fn unlock_keyring() {
    if on_oo7() {
        // With `--login` oo7's daemon stays in the foreground, so a shell leaves it running;
        // it opens the keyring a moment after it takes the bus.
        let started = Command::new("sh")
            .args([
                "-c",
                "printf %s \"$1\" | /usr/libexec/oo7-daemon --replace --login >/dev/null 2>&1 &",
                "sh",
                KEYRING_PASSWORD,
            ])
            .status()
            .unwrap();
        assert!(started.success());
    } else {
        let mut daemon = Command::new("gnome-keyring-daemon")
            .args(["--replace", "--unlock", "--components=secrets"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        daemon
            .stdin
            .take()
            .unwrap()
            .write_all(KEYRING_PASSWORD.as_bytes())
            .unwrap();
        assert!(daemon.wait().unwrap().success());
    }
    let started = Instant::now();
    while !keyring_unlocked() {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the keyring did not open"
        );
        sleep(Duration::from_millis(100));
    }
}

#[test]
fn remove_names_the_commands_that_delete_what_a_locked_keyring_keeps() {
    let _turn = turn();
    let dir = temp_dir("remove");
    let id = add(&dir);
    let _cleanup = Cleanup(id.clone());
    let password = format!("{id}:password");
    let ssh = format!("{id}:ssh");

    let locked = Locked::keyring();
    let ran = run(&mut qd(&dir, &["conn", "remove", "kc"]));
    drop(locked);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(
        ran.stderr.starts_with(&format!(
            "error: removed `kc` from {}, but its secrets are still in the keyring: the keyring \
             is locked, and asking is turned off here\n",
            dir.join("connections.toml").display()
        )),
        "{}",
        ran.stderr
    );
    assert!(
        ran.stderr.ends_with(&format!(
            "\nhint: delete it with `secret-tool clear service querydo username {password}` and \
             `secret-tool clear service querydo username {ssh}`\n"
        )),
        "{}",
        ran.stderr
    );
    assert!(!ran.stderr.contains("MARKER"), "{}", ran.stderr);

    assert_eq!(looked_up(&password).as_deref(), Some(PASSWORD));
    assert_eq!(looked_up(&ssh).as_deref(), Some(SSH_PASSWORD));
    assert_eq!(run_hint(&ran.stderr), 2);
    assert_eq!(looked_up(&password), None);
    assert_eq!(looked_up(&ssh), None);
}

#[test]
fn edit_names_the_command_that_deletes_the_secret_it_no_longer_uses() {
    let _turn = turn();
    let dir = temp_dir("edit");
    let id = add(&dir);
    let _cleanup = Cleanup(id.clone());
    let ssh = format!("{id}:ssh");

    let locked = Locked::keyring();
    let ran = run(&mut qd(
        &dir,
        &["conn", "edit", "kc", "--no-ssh", "--no-test"],
    ));
    drop(locked);
    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(
        ran.stderr.starts_with(
            "error: saved `kc`, but a secret it no longer uses is still in the keyring: the \
             keyring is locked, and asking is turned off here\n"
        ),
        "{}",
        ran.stderr
    );
    assert!(
        ran.stderr.ends_with(&format!(
            "\nhint: delete it with `secret-tool clear service querydo username {ssh}`\n"
        )),
        "{}",
        ran.stderr
    );

    assert_eq!(looked_up(&ssh).as_deref(), Some(SSH_PASSWORD));
    assert_eq!(run_hint(&ran.stderr), 1);
    assert_eq!(looked_up(&ssh), None);
    assert_eq!(
        looked_up(&format!("{id}:password")).as_deref(),
        Some(PASSWORD),
        "the edit keeps the password"
    );
}
