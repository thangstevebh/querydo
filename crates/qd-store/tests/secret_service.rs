//! The Secret Service of Linux, under the service `querydo-test`. `scripts/linux.sh test` runs it
//! on a session bus of its own with an unlocked GNOME Keyring, and `scripts/linux.sh oo7` with oo7,
//! the keyring of Fedora from 45; the keyring's password there is `querydo-test` and guards
//! nothing.
#![cfg(target_os = "linux")]

use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::sleep;
use std::time::{Duration, Instant};

use qd_core::ConnectionConfig;
use qd_store::{
    AddOptions, ConnectionId, ConnectionStore, Keychain, PasswordStorage, Prompt, SecretError,
    SecretStore,
};
use secrecy::{ExposeSecret, SecretString};
use secret_service::EncryptionType;
use secret_service::blocking::SecretService;

const KEYRING_PASSWORD: &str = "querydo-test";

fn keychain() -> Keychain {
    Keychain::with_service("querydo-test")
}

/// Locking the keyring is for the whole session: the other tests wait for it.
static KEYRING: Mutex<()> = Mutex::new(());

fn turn() -> MutexGuard<'static, ()> {
    KEYRING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Deletes the item when a test fails midway.
struct Cleanup(String);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = keychain().delete(&self.0, Prompt::Never);
    }
}

/// What another program reads: `secret-tool` of libsecret.
fn looked_up(account: &str) -> Option<String> {
    let output = Command::new("secret-tool")
        .args(["lookup", "service", "querydo-test", "username", account])
        .output()
        .unwrap();
    output
        .status
        .success()
        .then(|| String::from_utf8(output.stdout).unwrap())
}

fn lock_keyring() {
    let service = SecretService::connect(EncryptionType::Dh).unwrap();
    service.get_default_collection().unwrap().lock().unwrap();
}

fn locked() -> SecretError {
    SecretError::Other("the keyring is locked, and asking is turned off here".into())
}

/// What `scripts/linux.sh oo7` sets.
fn on_oo7() -> bool {
    std::env::var_os("QD_TEST_KEYRING").is_some_and(|name| name == "oo7")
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
        let started = Instant::now();
        while !keyring_unlocked() {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "oo7 did not open the keyring"
            );
            sleep(Duration::from_millis(100));
        }
        return;
    }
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

#[test]
fn set_get_overwrite_delete() {
    let _turn = turn();
    let keychain = keychain();
    let account = format!("test-{}", ConnectionId::new());
    let _cleanup = Cleanup(account.clone());
    assert!(keychain.get(&account, Prompt::Never).unwrap().is_none());

    let first = SecretString::from("pw-first-Ω");
    keychain.set(&account, &first, Prompt::Never).unwrap();
    let read = keychain.get(&account, Prompt::Never).unwrap().unwrap();
    assert_eq!(read.expose_secret(), "pw-first-Ω");

    let second = SecretString::from("pw-second");
    keychain.set(&account, &second, Prompt::Never).unwrap();
    let read = keychain.get(&account, Prompt::Never).unwrap().unwrap();
    assert_eq!(read.expose_secret(), "pw-second");
    assert_eq!(looked_up(&account).as_deref(), Some("pw-second"));

    keychain.delete(&account, Prompt::Never).unwrap();
    assert!(keychain.get(&account, Prompt::Never).unwrap().is_none());
    assert_eq!(looked_up(&account), None);
    keychain.delete(&account, Prompt::Never).unwrap();
}

#[test]
fn a_store_keeps_the_password_in_the_secret_service() {
    let _turn = turn();
    let dir = std::env::temp_dir().join(format!("qd-store-secret-service-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = ConnectionStore::new(&dir, Arc::new(keychain()));
    let (config, _) = ConnectionConfig::from_url("postgres://qd@localhost/app").unwrap();
    let password = SecretString::from("pw-MARKER-5d1c");
    let saved = store
        .add(
            "ss",
            &config,
            AddOptions::default(),
            Some(&password),
            Prompt::Never,
        )
        .unwrap();
    let account = saved.id.password_account();
    let _cleanup = Cleanup(account.clone());
    assert_eq!(saved.password, PasswordStorage::Keychain);
    let text = std::fs::read_to_string(dir.join("connections.toml")).unwrap();
    assert!(!text.contains("pw-MARKER-5d1c"), "{text}");
    assert_eq!(looked_up(&account).as_deref(), Some("pw-MARKER-5d1c"));
    let read = store.password(&saved, Prompt::Never).unwrap().unwrap();
    assert_eq!(read.expose_secret(), "pw-MARKER-5d1c");

    store.remove("ss", Prompt::Never).unwrap();
    assert_eq!(looked_up(&account), None);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A locked keyring is unlocked in its own dialog; a quiet call gets an error at once instead.
#[test]
fn a_locked_keyring_is_not_asked_to_open_by_a_quiet_call() {
    let _turn = turn();
    let keychain = keychain();
    let account = format!("test-{}", ConnectionId::new());
    let _cleanup = Cleanup(account.clone());
    keychain
        .set(&account, &SecretString::from("pw-locked"), Prompt::Never)
        .unwrap();

    lock_keyring();
    let read = keychain.get(&account, Prompt::Never);
    let set = keychain.set(&account, &SecretString::from("other"), Prompt::Never);
    let delete = keychain.delete(&account, Prompt::Never);
    unlock_keyring();

    assert_eq!(read.map(|found| found.is_some()), Err(locked()));
    assert_eq!(set, Err(locked()));
    assert_eq!(delete, Err(locked()));
    let read = keychain.get(&account, Prompt::Never).unwrap().unwrap();
    assert_eq!(read.expose_secret(), "pw-locked");
}

/// oo7 finds nothing in a locked keyring, where GNOME Keyring returns the items as locked: a quiet
/// call cannot tell a missing password from a locked one, so on both it names the lock.
#[test]
fn a_locked_keyring_is_named_for_a_password_it_does_not_have() {
    let _turn = turn();
    let keychain = keychain();
    let account = format!("test-{}", ConnectionId::new());

    lock_keyring();
    let read = keychain.get(&account, Prompt::Never);
    let delete = keychain.delete(&account, Prompt::Never);
    unlock_keyring();

    assert_eq!(read.map(|found| found.is_some()), Err(locked()));
    assert_eq!(delete, Err(locked()));
    assert!(keychain.get(&account, Prompt::Never).unwrap().is_none());
    keychain.delete(&account, Prompt::Never).unwrap();
}

/// The connection leaves the file and the password stays, said so: a first version left it unsaid
/// with oo7, as `qd conn remove` on Fedora 45 did.
#[test]
fn a_connection_removed_while_the_keyring_is_locked_says_its_password_is_left() {
    let _turn = turn();
    let dir = std::env::temp_dir().join(format!("qd-store-locked-keyring-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = ConnectionStore::new(&dir, Arc::new(keychain()));
    let (config, _) = ConnectionConfig::from_url("postgres://qd@localhost/app").unwrap();
    let saved = store
        .add(
            "locked",
            &config,
            AddOptions::default(),
            Some(&SecretString::from("pw-left")),
            Prompt::Never,
        )
        .unwrap();
    let account = saved.id.password_account();
    let _cleanup = Cleanup(account.clone());

    lock_keyring();
    let removal = store.remove("locked", Prompt::Never);
    unlock_keyring();

    assert_eq!(removal.unwrap().secret_left, Some(locked()));
    assert!(store.find("locked").is_err());
    assert_eq!(looked_up(&account).as_deref(), Some("pw-left"));
    std::fs::remove_dir_all(&dir).unwrap();
}
