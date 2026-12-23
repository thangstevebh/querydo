//! The app's first name, `querydesk`: its folder moves to `querydo` unless querydesk still holds
//! it, and its passwords move to the new keychain service as each is read.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use secrecy::{ExposeSecret, SecretString};

use qd_store::{
    MemorySecrets, NAME, OLD_NAME, OldFolder, Prompt, QueryStore, SecretError, SecretStore,
    WithOldSecrets, Workspace, folder_in, move_old_folder,
};

/// A base folder of its own, as `~/Library/Application Support` is for the app.
fn base(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("qd-old-name-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// An old folder as querydesk leaves it: connections, a tab, a saved query, the history.
fn old_folder(base: &Path) -> PathBuf {
    let old = base.join(OLD_NAME);
    fs::create_dir_all(old.join("workspace").join("tabs")).unwrap();
    fs::create_dir_all(old.join("queries")).unwrap();
    fs::write(old.join("connections.toml"), "# connections\n").unwrap();
    fs::write(
        old.join("workspace").join("tabs").join("a.sql"),
        "select 1;\n",
    )
    .unwrap();
    fs::write(old.join("queries").join("q.sql"), "select 2;\n").unwrap();
    fs::write(old.join("history.sqlite"), "history").unwrap();
    old
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

#[test]
fn the_old_folder_moves_with_every_file() {
    let base = base("moves");
    old_folder(&base);

    let outcome = move_old_folder(&base).unwrap();

    let new = base.join(NAME);
    assert_eq!(outcome, OldFolder::Moved(new.clone()));
    assert!(!base.join(OLD_NAME).exists());
    assert_eq!(read(&new.join("connections.toml")), "# connections\n");
    assert_eq!(read(&new.join("workspace/tabs/a.sql")), "select 1;\n");
    assert_eq!(read(&new.join("queries/q.sql")), "select 2;\n");
    assert_eq!(read(&new.join("history.sqlite")), "history");
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn a_second_look_finds_nothing_to_move() {
    let base = base("twice");
    old_folder(&base);
    move_old_folder(&base).unwrap();

    assert_eq!(move_old_folder(&base).unwrap(), OldFolder::Nothing);
    assert_eq!(
        read(&base.join(NAME).join("connections.toml")),
        "# connections\n"
    );
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn a_new_folder_already_there_leaves_both_as_they_are() {
    let base = base("both");
    old_folder(&base);
    fs::create_dir_all(base.join(NAME)).unwrap();
    fs::write(base.join(NAME).join("connections.toml"), "# new\n").unwrap();

    assert_eq!(move_old_folder(&base).unwrap(), OldFolder::Nothing);
    assert_eq!(read(&base.join(NAME).join("connections.toml")), "# new\n");
    assert_eq!(
        read(&base.join(OLD_NAME).join("connections.toml")),
        "# connections\n"
    );
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn an_empty_new_folder_also_counts_as_there() {
    let base = base("empty-new");
    old_folder(&base);
    fs::create_dir_all(base.join(NAME)).unwrap();

    assert_eq!(move_old_folder(&base).unwrap(), OldFolder::Nothing);
    assert!(base.join(OLD_NAME).join("connections.toml").exists());
    assert_eq!(fs::read_dir(base.join(NAME)).unwrap().count(), 0);
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn no_old_folder_makes_no_new_one() {
    let base = base("none");

    assert_eq!(move_old_folder(&base).unwrap(), OldFolder::Nothing);
    assert!(!base.join(NAME).exists());
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn an_old_file_of_that_name_is_not_a_folder_to_move() {
    let base = base("file");
    fs::write(base.join(OLD_NAME), "not a folder").unwrap();

    assert_eq!(move_old_folder(&base).unwrap(), OldFolder::Nothing);
    assert_eq!(read(&base.join(OLD_NAME)), "not a folder");
    assert!(!base.join(NAME).exists());
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn an_old_folder_with_connections_only_moves() {
    let base = base("connections-only");
    fs::create_dir_all(base.join(OLD_NAME)).unwrap();
    fs::write(base.join(OLD_NAME).join("connections.toml"), "# only\n").unwrap();

    assert_eq!(
        move_old_folder(&base).unwrap(),
        OldFolder::Moved(base.join(NAME))
    );
    assert_eq!(read(&base.join(NAME).join("connections.toml")), "# only\n");
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn a_running_querydesk_keeps_its_folder_until_it_quits() {
    let base = base("running");
    let old = old_folder(&base);
    let (workspace, _) = Workspace::open(old.join("workspace")).unwrap();

    assert_eq!(
        move_old_folder(&base).unwrap(),
        OldFolder::InUse(old.clone())
    );
    assert!(old.join("connections.toml").exists());
    assert!(!base.join(NAME).exists());

    drop(workspace);
    assert_eq!(
        move_old_folder(&base).unwrap(),
        OldFolder::Moved(base.join(NAME))
    );
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn a_querydesk_holding_only_its_queries_keeps_the_folder() {
    let base = base("queries-held");
    let old = old_folder(&base);
    let queries = QueryStore::open(old.join("queries")).unwrap();

    assert_eq!(
        move_old_folder(&base).unwrap(),
        OldFolder::InUse(old.clone())
    );
    assert!(!base.join(NAME).exists());

    drop(queries);
    assert_eq!(
        move_old_folder(&base).unwrap(),
        OldFolder::Moved(base.join(NAME))
    );
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn lock_files_left_by_a_querydesk_that_quit_do_not_stop_the_move() {
    let base = base("stale-locks");
    let old = old_folder(&base);
    drop(Workspace::open(old.join("workspace")).unwrap());
    drop(QueryStore::open(old.join("queries")).unwrap());
    assert!(old.join("workspace/workspace.lock").exists());
    assert!(old.join("queries/queries.lock").exists());

    assert_eq!(
        move_old_folder(&base).unwrap(),
        OldFolder::Moved(base.join(NAME))
    );
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn an_old_folder_that_links_elsewhere_moves_as_the_link() {
    let base = base("link");
    let elsewhere = base.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join("connections.toml"), "# linked\n").unwrap();
    symlink(&elsewhere, base.join(OLD_NAME)).unwrap();

    assert_eq!(
        move_old_folder(&base).unwrap(),
        OldFolder::Moved(base.join(NAME))
    );
    assert!(fs::symlink_metadata(base.join(NAME)).unwrap().is_symlink());
    assert_eq!(
        read(&base.join(NAME).join("connections.toml")),
        "# linked\n"
    );
    assert_eq!(read(&elsewhere.join("connections.toml")), "# linked\n");
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn files_are_found_in_the_old_folder_until_it_moves() {
    let base = base("resolve");
    assert_eq!(folder_in(&base), base.join(NAME), "no folder yet");

    let old = old_folder(&base);
    assert_eq!(folder_in(&base), old, "only the old one");

    let (workspace, _) = Workspace::open(old.join("workspace")).unwrap();
    move_old_folder(&base).unwrap();
    assert_eq!(folder_in(&base), old, "querydesk still holds it");

    drop(workspace);
    move_old_folder(&base).unwrap();
    assert_eq!(folder_in(&base), base.join(NAME), "moved");
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn a_new_folder_wins_over_an_old_one_left_beside_it() {
    let base = base("resolve-both");
    old_folder(&base);
    fs::create_dir_all(base.join(NAME)).unwrap();

    assert_eq!(folder_in(&base), base.join(NAME));
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn an_old_file_of_that_name_is_not_where_files_are() {
    let base = base("resolve-file");
    fs::write(base.join(OLD_NAME), "not a folder").unwrap();

    assert_eq!(folder_in(&base), base.join(NAME));
    fs::remove_dir_all(base).unwrap();
}

fn secret(text: &str) -> SecretString {
    SecretString::from(text.to_owned())
}

fn get(store: &dyn SecretStore, account: &str) -> Option<String> {
    store
        .get(account, Prompt::Never)
        .unwrap()
        .map(|secret| secret.expose_secret().to_owned())
}

fn stores() -> (Arc<MemorySecrets>, Arc<MemorySecrets>, WithOldSecrets) {
    let new = Arc::new(MemorySecrets::default());
    let old = Arc::new(MemorySecrets::default());
    let both = WithOldSecrets::new(new.clone(), old.clone());
    (new, old, both)
}

#[test]
fn a_password_under_the_new_service_is_read_from_there() {
    let (new, old, both) = stores();
    new.set("a:password", &secret("new"), Prompt::Never)
        .unwrap();
    old.set("a:password", &secret("old"), Prompt::Never)
        .unwrap();

    assert_eq!(get(&both, "a:password").as_deref(), Some("new"));
    assert_eq!(get(old.as_ref(), "a:password").as_deref(), Some("old"));
}

#[test]
fn a_password_under_the_old_service_moves_when_read() {
    let (new, old, both) = stores();
    old.set("a:password", &secret("pw"), Prompt::Never).unwrap();
    old.set("b:password", &secret("other"), Prompt::Never)
        .unwrap();

    assert_eq!(get(&both, "a:password").as_deref(), Some("pw"));
    assert_eq!(get(new.as_ref(), "a:password").as_deref(), Some("pw"));
    assert_eq!(old.accounts(), ["b:password"], "only the one read moves");
}

#[test]
fn an_ssh_secret_moves_like_a_password() {
    let (new, old, both) = stores();
    old.set("a:ssh", &secret("passphrase"), Prompt::Never)
        .unwrap();

    assert_eq!(get(&both, "a:ssh").as_deref(), Some("passphrase"));
    assert_eq!(new.accounts(), ["a:ssh"]);
    assert!(old.accounts().is_empty());
}

#[test]
fn no_password_in_either_service_is_none() {
    let (new, old, both) = stores();

    assert_eq!(get(&both, "a:password"), None);
    assert!(new.accounts().is_empty());
    assert!(old.accounts().is_empty());
}

#[test]
fn saving_a_password_removes_the_old_one() {
    let (new, old, both) = stores();
    old.set("a:password", &secret("old"), Prompt::Never)
        .unwrap();

    both.set("a:password", &secret("typed"), Prompt::Never)
        .unwrap();

    assert_eq!(get(new.as_ref(), "a:password").as_deref(), Some("typed"));
    assert!(old.accounts().is_empty());
}

#[test]
fn deleting_a_password_removes_it_from_both_services() {
    let (new, old, both) = stores();
    new.set("a:password", &secret("new"), Prompt::Never)
        .unwrap();
    old.set("a:password", &secret("old"), Prompt::Never)
        .unwrap();

    both.delete("a:password", Prompt::Never).unwrap();

    assert!(new.accounts().is_empty());
    assert!(old.accounts().is_empty());
}

/// Reads from an inner store; writes fail, as a keychain may refuse them.
struct ReadOnly(MemorySecrets);

impl SecretStore for ReadOnly {
    fn get(&self, account: &str, prompt: Prompt) -> Result<Option<SecretString>, SecretError> {
        self.0.get(account, prompt)
    }

    fn set(&self, _: &str, _: &SecretString, _: Prompt) -> Result<(), SecretError> {
        Err(SecretError::Other("refused".into()))
    }

    fn delete(&self, _: &str, _: Prompt) -> Result<(), SecretError> {
        Err(SecretError::Other("refused".into()))
    }
}

#[test]
fn a_copy_the_new_service_refuses_still_returns_the_password_and_keeps_the_old_one() {
    let old = Arc::new(MemorySecrets::default());
    old.set("a:password", &secret("pw"), Prompt::Never).unwrap();
    let both = WithOldSecrets::new(Arc::new(ReadOnly(MemorySecrets::default())), old.clone());

    assert_eq!(get(&both, "a:password").as_deref(), Some("pw"));
    assert_eq!(old.accounts(), ["a:password"], "read again next time");
}

/// Every read fails, as the keychain does when macOS may not show its dialog.
struct Locked;

impl SecretStore for Locked {
    fn get(&self, _: &str, _: Prompt) -> Result<Option<SecretString>, SecretError> {
        Err(SecretError::Keychain {
            code: -25308,
            message: "User interaction is not allowed.".into(),
        })
    }

    fn set(&self, _: &str, _: &SecretString, _: Prompt) -> Result<(), SecretError> {
        Ok(())
    }

    fn delete(&self, _: &str, _: Prompt) -> Result<(), SecretError> {
        Ok(())
    }
}

#[test]
fn an_old_password_the_keychain_will_not_show_quietly_is_the_same_error_as_before() {
    let new = Arc::new(MemorySecrets::default());
    let both = WithOldSecrets::new(new.clone(), Arc::new(Locked));

    let error = both.get("a:password", Prompt::Never).unwrap_err();

    assert!(
        matches!(error, SecretError::Keychain { code: -25308, .. }),
        "{error}"
    );
    assert!(new.accounts().is_empty());
}

#[test]
fn a_saved_password_wins_even_when_the_old_service_cannot_be_read() {
    let new = Arc::new(MemorySecrets::default());
    new.set("a:password", &secret("new"), Prompt::Never)
        .unwrap();
    let both = WithOldSecrets::new(new, Arc::new(Locked));

    assert_eq!(get(&both, "a:password").as_deref(), Some("new"));
}

#[test]
fn saving_works_when_the_old_item_cannot_be_deleted() {
    let new = Arc::new(MemorySecrets::default());
    let old = Arc::new(ReadOnly(MemorySecrets::default()));
    let both = WithOldSecrets::new(new.clone(), old);

    both.set("a:password", &secret("typed"), Prompt::Never)
        .unwrap();

    assert_eq!(get(new.as_ref(), "a:password").as_deref(), Some("typed"));
}

#[test]
fn deleting_reports_an_old_item_that_stays() {
    let new = Arc::new(MemorySecrets::default());
    new.set("a:password", &secret("new"), Prompt::Never)
        .unwrap();
    let both = WithOldSecrets::new(new.clone(), Arc::new(ReadOnly(MemorySecrets::default())));

    assert!(both.delete("a:password", Prompt::Never).is_err());
    assert!(new.accounts().is_empty(), "the new one is gone first");
}
