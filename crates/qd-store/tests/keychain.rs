//! The real login keychain, under the service `querydo-test` (and `querydo-test-old`, standing for
//! querydesk's service). The items are made, read and deleted by this one process, so macOS has no
//! reason to ask; `Prompt::Never` turns any dialog into an error instead of a hang.
#![cfg(target_os = "macos")]

use std::process::{Command, Stdio};
use std::sync::Arc;

use qd_core::ConnectionConfig;
use qd_store::{
    AddOptions, ConnectionId, ConnectionStore, Keychain, PasswordStorage, PasswordUpdate, Prompt,
    SecretKind, SecretStore, Update, WithOldSecrets,
};
use secrecy::{ExposeSecret, SecretString};

fn keychain() -> Keychain {
    Keychain::with_service("querydo-test")
}

/// Deletes the item when a test fails midway.
struct Cleanup(String);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = keychain().delete(&self.0, Prompt::Never);
    }
}

#[test]
fn set_get_overwrite_delete() {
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

    keychain.delete(&account, Prompt::Never).unwrap();
    assert!(keychain.get(&account, Prompt::Never).unwrap().is_none());
    keychain.delete(&account, Prompt::Never).unwrap();
}

#[test]
fn a_store_keeps_the_password_in_the_keychain() {
    let dir = std::env::temp_dir().join(format!("qd-store-keychain-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = ConnectionStore::new(&dir, Arc::new(keychain()));
    let (config, _) = ConnectionConfig::from_url("postgres://qd@localhost/app").unwrap();
    let password = SecretString::from("pw-MARKER-e04b");
    let saved = store
        .add(
            "kc",
            &config,
            AddOptions::default(),
            Some(&password),
            Prompt::Never,
        )
        .unwrap();
    let _cleanup = Cleanup(saved.id.password_account());

    let read = store.password(&saved, Prompt::Never).unwrap().unwrap();
    assert_eq!(read.expose_secret(), "pw-MARKER-e04b");
    let text = std::fs::read_to_string(store.path()).unwrap();
    assert!(!text.contains("pw-MARKER-e04b"));

    let removal = store.remove("kc", Prompt::Never).unwrap();
    assert!(removal.secret_left.is_none(), "{:?}", removal.secret_left);
    assert!(
        keychain()
            .get(&saved.id.password_account(), Prompt::Never)
            .unwrap()
            .is_none()
    );
}

/// As an item made by an earlier build: Apple's `security` tool makes it, so this program may
/// not read it without asking.
fn foreign_item(account: &str, password: &str) {
    foreign_item_under(&keychain(), account, password);
}

fn foreign_item_under(keychain: &Keychain, account: &str, password: &str) {
    let _ = keychain.delete(account, Prompt::Never);
    let status = Command::new("/usr/bin/security")
        .args([
            "add-generic-password",
            "-s",
            keychain.service(),
            "-a",
            account,
            "-w",
            password,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn a_new_password_replaces_an_item_made_by_another_program() {
    let keychain = keychain();
    let account = format!("test-{}", ConnectionId::new());
    let _cleanup = Cleanup(account.clone());
    foreign_item(&account, "old");
    assert!(keychain.get(&account, Prompt::Never).is_err());

    keychain
        .set(&account, &SecretString::from("new"), Prompt::Never)
        .unwrap();
    let read = keychain.get(&account, Prompt::Never).unwrap().unwrap();
    assert_eq!(read.expose_secret(), "new");
}

#[test]
fn update_changes_the_password_of_an_item_made_by_another_program() {
    let dir = std::env::temp_dir().join(format!("qd-store-keychain-up-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = ConnectionStore::new(&dir, Arc::new(keychain()));
    let (config, _) = ConnectionConfig::from_url("postgres://qd@localhost/app").unwrap();
    let saved = store
        .add(
            "kc",
            &config,
            AddOptions::default(),
            Some(&SecretString::from("first")),
            Prompt::Never,
        )
        .unwrap();
    let account = saved.id.password_account();
    let _cleanup = Cleanup(account.clone());
    foreign_item(&account, "first");

    let new = SecretString::from("pw-MARKER-77a2");
    let updated = store
        .update(
            "kc",
            Update {
                name: Some("kc-renamed"),
                password: PasswordUpdate::Set(&new),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap();
    let read = store
        .password(&updated.saved, Prompt::Never)
        .unwrap()
        .unwrap();
    assert_eq!(read.expose_secret(), "pw-MARKER-77a2");
    assert!(
        !std::fs::read_to_string(store.path())
            .unwrap()
            .contains("MARKER")
    );

    let remove = Update {
        password: PasswordUpdate::Remove,
        ..Update::default()
    };
    let updated = store.update("kc-renamed", remove, Prompt::Never).unwrap();
    assert!(updated.secret_left.is_none(), "{:?}", updated.secret_left);
    assert!(keychain().get(&account, Prompt::Never).unwrap().is_none());
}

#[test]
fn a_store_keeps_the_ssh_secret_in_its_own_item() {
    let dir = std::env::temp_dir().join(format!("qd-store-keychain-ssh-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = ConnectionStore::new(&dir, Arc::new(keychain()));
    let (mut config, _) = ConnectionConfig::from_url("postgres://qd@10.0.3.12/app").unwrap();
    let server = |host: &str, jump| qd_core::SshConfig {
        host: host.into(),
        port: None,
        user: "deploy".into(),
        auth: qd_core::SshAuth::Password,
        jump,
    };
    let jump = Box::new(server("jump.example.com", None));
    config.ssh = Some(server("bastion.example.com", Some(jump)).into());
    let password = SecretString::from("pw-MARKER-5d21");
    let ssh = SecretString::from("ssh-MARKER-9a07");
    let jump = SecretString::from("jump-MARKER-31c8");
    let saved = store
        .add(
            "kc-ssh",
            &config,
            AddOptions {
                ssh_secret: Some(&ssh),
                ssh_jump_secret: Some(&jump),
                ..AddOptions::default()
            },
            Some(&password),
            Prompt::Never,
        )
        .unwrap();
    let _cleanup = (
        Cleanup(saved.id.password_account()),
        Cleanup(saved.id.ssh_account()),
        Cleanup(saved.id.ssh_jump_account()),
    );

    let read = store.ssh_secret(&saved, Prompt::Never).unwrap().unwrap();
    assert_eq!(read.expose_secret(), "ssh-MARKER-9a07");
    let read = store.ssh_jump_secret(&saved, Prompt::Never).unwrap();
    assert_eq!(read.unwrap().expose_secret(), "jump-MARKER-31c8");
    let read = store.password(&saved, Prompt::Never).unwrap().unwrap();
    assert_eq!(read.expose_secret(), "pw-MARKER-5d21");
    let text = std::fs::read_to_string(store.path()).unwrap();
    assert!(!text.contains("MARKER"), "{text}");

    let removal = store.remove("kc-ssh", Prompt::Never).unwrap();
    assert!(removal.secret_left.is_none(), "{:?}", removal.secret_left);
    for account in [
        saved.id.password_account(),
        saved.id.ssh_account(),
        saved.id.ssh_jump_account(),
    ] {
        assert!(
            keychain().get(&account, Prompt::Never).unwrap().is_none(),
            "{account} is gone"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn old_keychain() -> Keychain {
    Keychain::with_service("querydo-test-old")
}

fn with_old() -> WithOldSecrets {
    WithOldSecrets::new(Arc::new(keychain()), Arc::new(old_keychain()))
}

/// Deletes the item under both services when a test fails midway.
struct CleanupBoth(String);

impl Drop for CleanupBoth {
    fn drop(&mut self) {
        let _ = keychain().delete(&self.0, Prompt::Never);
        let _ = old_keychain().delete(&self.0, Prompt::Never);
    }
}

#[test]
fn a_password_under_the_old_service_moves_to_the_new_one() {
    let account = format!("test-{}", ConnectionId::new());
    let _cleanup = CleanupBoth(account.clone());
    old_keychain()
        .set(&account, &SecretString::from("pw-old-Ω"), Prompt::Never)
        .unwrap();

    let read = with_old().get(&account, Prompt::Never).unwrap().unwrap();
    assert_eq!(read.expose_secret(), "pw-old-Ω");
    let moved = keychain().get(&account, Prompt::Never).unwrap().unwrap();
    assert_eq!(moved.expose_secret(), "pw-old-Ω");
    assert!(
        old_keychain()
            .get(&account, Prompt::Never)
            .unwrap()
            .is_none()
    );

    let read = with_old().get(&account, Prompt::Never).unwrap().unwrap();
    assert_eq!(read.expose_secret(), "pw-old-Ω");
}

/// querydesk's items belong to querydesk.app: querydo may not read them without asking, and with
/// `Prompt::Never` nothing is copied; removing the connection still deletes them.
#[test]
fn an_old_item_of_another_program_waits_for_a_dialog_and_goes_with_the_connection() {
    let account = format!("test-{}", ConnectionId::new());
    let _cleanup = CleanupBoth(account.clone());
    foreign_item_under(&old_keychain(), &account, "pw-of-querydesk");

    assert!(with_old().get(&account, Prompt::Never).is_err());
    assert!(keychain().get(&account, Prompt::Never).unwrap().is_none());

    with_old().delete(&account, Prompt::Never).unwrap();
    let found = Command::new("/usr/bin/security")
        .args([
            "find-generic-password",
            "-s",
            old_keychain().service(),
            "-a",
            &account,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(found.code(), Some(44), "the old item is gone");
}

#[test]
fn saving_through_both_services_leaves_only_the_new_item() {
    let account = format!("test-{}", ConnectionId::new());
    let _cleanup = CleanupBoth(account.clone());
    old_keychain()
        .set(&account, &SecretString::from("pw-old"), Prompt::Never)
        .unwrap();

    with_old()
        .set(&account, &SecretString::from("pw-new"), Prompt::Never)
        .unwrap();
    let read = keychain().get(&account, Prompt::Never).unwrap().unwrap();
    assert_eq!(read.expose_secret(), "pw-new");
    assert!(
        old_keychain()
            .get(&account, Prompt::Never)
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_copy_has_items_of_its_own_and_names_the_one_it_may_not_read() {
    let dir = std::env::temp_dir().join(format!("qd-store-keychain-copy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = ConnectionStore::new(&dir, Arc::new(keychain()));
    let (config, _) = ConnectionConfig::from_url("postgres://qd@localhost/app").unwrap();
    let password = SecretString::from("pw-MARKER-c0b1");
    let options = AddOptions::default();
    let saved = store
        .add("kc", &config, options, Some(&password), Prompt::Never)
        .unwrap();
    let account = saved.id.password_account();
    let _cleanup = Cleanup(account.clone());

    let copy = store.duplicate("kc", None, Prompt::Never).unwrap();
    let copy_account = copy.saved.id.password_account();
    let _cleanup_copy = Cleanup(copy_account.clone());
    assert!(copy.missing.is_empty(), "{:?}", copy.missing);
    store.remove("kc", Prompt::Never).unwrap();
    let read = store.password(&copy.saved, Prompt::Never).unwrap().unwrap();
    assert_eq!(read.expose_secret(), "pw-MARKER-c0b1");

    foreign_item(&copy_account, "pw-MARKER-c0b1");
    let second = store.duplicate("kc copy", None, Prompt::Never).unwrap();
    assert_eq!(second.saved.name, "kc copy 2");
    assert_eq!(second.saved.password, PasswordStorage::None);
    let [missing] = &second.missing[..] else {
        panic!("{:?}", second.missing);
    };
    assert_eq!(missing.secret, SecretKind::Password);
    assert!(missing.error.is_some());
    assert!(
        keychain()
            .get(&second.saved.id.password_account(), Prompt::Never)
            .unwrap()
            .is_none()
    );
    let text = std::fs::read_to_string(store.path()).unwrap();
    assert!(!text.contains("MARKER"), "{text}");
}
