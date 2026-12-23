//! Duplicating a saved connection.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use qd_core::{ConnectionConfig, SshAuth, SshConfig};
use qd_store::{
    AddOptions, ConnectionStore, EnvironmentId, FolderChoice, MemorySecrets, MissingSecret,
    PasswordStorage, Prompt, SecretError, SecretKind, SecretStore, StoreError,
};
use secrecy::{ExposeSecret, SecretString};

const PRODUCTION: &str = "a2f09666-fc99-4ef0-8265-2fec12bfb32c";

fn dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("qd-store-copy-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn store(name: &str) -> (ConnectionStore, Arc<MemorySecrets>) {
    let secrets = Arc::new(MemorySecrets::default());
    (ConnectionStore::new(dir(name), secrets.clone()), secrets)
}

fn secret(text: &str) -> SecretString {
    SecretString::from(text.to_owned())
}

fn text(store: &ConnectionStore) -> String {
    fs::read_to_string(store.path()).unwrap()
}

fn names(store: &ConnectionStore) -> Vec<String> {
    let listing = store.list().unwrap();
    listing.connections.into_iter().map(|c| c.name).collect()
}

fn through_ssh() -> ConnectionConfig {
    let url = "postgres://app_ro@10.0.3.12/shop?sslmode=verify-ca&application_name=qd";
    let mut config = ConnectionConfig::from_url(url).unwrap().0;
    let jump = SshConfig {
        host: "jump.example.com".into(),
        port: None,
        user: "hop".into(),
        auth: SshAuth::Password,
        jump: None,
    };
    let server = SshConfig {
        host: "bastion.example.com".into(),
        port: Some(2222),
        user: "deploy".into(),
        auth: SshAuth::Password,
        jump: Some(Box::new(jump)),
    };
    config.ssh = Some(server.into());
    config
}

/// `shop-prod` with everything a connection can have, between two plain ones.
fn add_all(store: &ConnectionStore) {
    let plain = ConnectionConfig::from_url("postgres://localhost/app")
        .unwrap()
        .0;
    let add = |name: &str| {
        store
            .add(name, &plain, AddOptions::default(), None, Prompt::Never)
            .unwrap()
    };
    add("first");
    let options = AddOptions {
        environment: Some(PRODUCTION.parse::<EnvironmentId>().unwrap()),
        read_only: true,
        ssh_secret: Some(&secret("ssh-secret")),
        ssh_jump_secret: Some(&secret("jump-secret")),
        folder: FolderChoice::Path("Acme/Shop"),
        ..AddOptions::default()
    };
    let password = secret("db-secret");
    store
        .add(
            "shop-prod",
            &through_ssh(),
            options,
            Some(&password),
            Prompt::Never,
        )
        .unwrap();
    add("last");
}

#[test]
fn a_copy_has_everything_but_its_id_and_name() {
    let (store, secrets) = store("all");
    add_all(&store);
    let original = store.find("shop-prod").unwrap();

    let copy = store.duplicate("SHOP-prod", None, Prompt::Never).unwrap();
    assert!(copy.missing.is_empty());
    let copy = copy.saved;
    assert_eq!(copy.name, "shop-prod copy");
    assert_ne!(copy.id, original.id);
    let mut same = copy.clone();
    same.id = original.id;
    same.name.clone_from(&original.name);
    assert_eq!(same, original);
    assert_eq!(
        store.find("shop-prod copy").unwrap(),
        copy,
        "as the file says"
    );
    assert_eq!(
        names(&store),
        ["first", "shop-prod", "shop-prod copy", "last"]
    );

    let read = |found: Result<Option<SecretString>, SecretError>| {
        found.unwrap().unwrap().expose_secret().to_owned()
    };
    assert_eq!(read(store.password(&copy, Prompt::Never)), "db-secret");
    assert_eq!(read(store.ssh_secret(&copy, Prompt::Never)), "ssh-secret");
    assert_eq!(
        read(store.ssh_jump_secret(&copy, Prompt::Never)),
        "jump-secret"
    );
    assert_eq!(secrets.accounts().len(), 6);
    assert!(!text(&store).contains("secret\n") && !text(&store).contains("db-secret"));

    store.remove("shop-prod", Prompt::Never).unwrap();
    assert_eq!(read(store.password(&copy, Prompt::Never)), "db-secret");
    assert_eq!(read(store.ssh_secret(&copy, Prompt::Never)), "ssh-secret");
}

#[test]
fn copies_of_copies_count_on() {
    let (store, _) = store("names");
    add_all(&store);
    let copy = |name: &str| {
        store
            .duplicate(name, None, Prompt::Never)
            .unwrap()
            .saved
            .name
    };
    assert_eq!(copy("shop-prod"), "shop-prod copy");
    assert_eq!(copy("shop-prod"), "shop-prod copy 2");
    assert_eq!(copy("shop-prod copy"), "shop-prod copy 3");
    assert_eq!(copy("last"), "last copy");
    assert_eq!(
        names(&store),
        [
            "first",
            "shop-prod",
            "shop-prod copy 2",
            "shop-prod copy",
            "shop-prod copy 3",
            "last",
            "last copy"
        ]
    );
    let ids: HashSet<_> = store
        .list()
        .unwrap()
        .connections
        .iter()
        .map(|saved| saved.id)
        .collect();
    assert_eq!(ids.len(), 7);
}

#[test]
fn a_given_name_is_checked() {
    let (store, secrets) = store("given");
    add_all(&store);
    let before = text(&store);
    let refused = |name: &str, new_name: &str| {
        store
            .duplicate(name, Some(new_name), Prompt::Never)
            .unwrap_err()
    };
    assert!(matches!(
        refused("shop-prod", "LAST"),
        StoreError::NameTaken(_)
    ));
    assert!(matches!(
        refused("shop-prod", "shop-prod"),
        StoreError::NameTaken(_)
    ));
    assert!(matches!(
        refused("shop-prod", " x"),
        StoreError::InvalidName(_)
    ));
    assert!(matches!(refused("nope", "x"), StoreError::NotFound(_)));
    assert_eq!(text(&store), before);
    assert_eq!(secrets.accounts().len(), 3, "no secret left behind");

    let copy = store
        .duplicate("shop-prod", Some("shop-staging"), Prompt::Never)
        .unwrap();
    assert_eq!(copy.saved.name, "shop-staging");
}

const BY_HAND: &str = "\
version = 1
environments = []
[[connections]] # the shop
id = \"0b6f3c1e-0000-4000-8000-000000000001\" # do not touch
name = \"shop\" # short
kind = \"postgres\"
host = \"h\"
sort = 3
# a note
[connections.ssh]
host = \"bastion\"
user = \"deploy\"
auth = \"agent\"
[connections.ssh.jump] # in front
host = \"outer\"
user = \"hop\"
auth = \"agent\"
[connections.ssh.later]
key = \"value\" # unknown
[connections.newer]
key = \"value\" # unknown
[connections.options]
application_name = \"x\"

# the blog
[[connections]]
id = \"0b6f3c1e-0000-4000-8000-000000000002\"
name = \"blog\"
kind = \"postgres\"
host = \"h2\"
tls = { mode = \"require\" }

[other]
kept = true
";

/// A copy is the same text as the original after it, so each `[connections.…]` table belongs to
/// its own connection, and keys this version does not know go along.
#[test]
fn a_copy_takes_unknown_keys_and_comments_along() {
    let (store, _) = store("by-hand");
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    fs::write(store.path(), BY_HAND).unwrap();
    let shop = store.duplicate("shop", None, Prompt::Never).unwrap().saved;
    let blog = store.duplicate("blog", None, Prompt::Never).unwrap().saved;

    let start = BY_HAND.find("[[connections]] # the shop").unwrap();
    let middle = BY_HAND.find("\n# the blog").unwrap();
    let end = BY_HAND.find("\n[other]").unwrap();
    let (shop_table, blog_table) = (&BY_HAND[start..middle], &BY_HAND[middle..end]);
    let as_copy = |table: &str, id: &str, name: &str, saved: &qd_store::SavedConnection| {
        table
            .replace(id, &saved.id.to_string())
            .replace(&format!("\"{name}\""), &format!("\"{}\"", saved.name))
    };
    let expected = format!(
        "{}{shop_table}\n{}{blog_table}{}{}",
        &BY_HAND[..start],
        as_copy(
            shop_table,
            "0b6f3c1e-0000-4000-8000-000000000001",
            "shop",
            &shop
        ),
        as_copy(
            blog_table,
            "0b6f3c1e-0000-4000-8000-000000000002",
            "blog",
            &blog
        ),
        &BY_HAND[end..],
    );
    assert_eq!(text(&store), expected);
    assert_eq!(names(&store), ["shop", "shop copy", "blog", "blog copy"]);
}

#[test]
fn an_unreadable_connection_is_not_copied() {
    let (store, _) = store("unreadable");
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    let broken = BY_HAND.replace("kind = \"postgres\"\nhost = \"h\"\n", "kind = \"oracle\"\n");
    fs::write(store.path(), &broken).unwrap();
    let error = store.duplicate("shop", None, Prompt::Never).unwrap_err();
    assert!(matches!(error, StoreError::Unreadable { .. }), "{error}");
    let error = store
        .duplicate("blog", Some("SHOP"), Prompt::Never)
        .unwrap_err();
    assert!(matches!(error, StoreError::NameTaken(_)), "{error}");
    assert_eq!(text(&store), broken);
}

/// Refuses some of the calls, as macOS does for an item another build made, or a locked
/// keychain.
#[derive(Default)]
struct Refusing {
    inner: MemorySecrets,
    /// The ends of the accounts that cannot be read, or written.
    read: Mutex<Vec<&'static str>>,
    write: Mutex<Vec<&'static str>>,
}

fn refused() -> SecretError {
    SecretError::Keychain {
        code: -25293,
        message: "the user name or passphrase you entered is not correct".into(),
    }
}

impl Refusing {
    fn refuses(list: &Mutex<Vec<&'static str>>, account: &str) -> bool {
        list.lock()
            .unwrap()
            .iter()
            .any(|end| account.ends_with(end))
    }
}

impl SecretStore for Refusing {
    fn get(&self, account: &str, prompt: Prompt) -> Result<Option<SecretString>, SecretError> {
        if Self::refuses(&self.read, account) {
            return Err(refused());
        }
        self.inner.get(account, prompt)
    }
    fn set(&self, account: &str, secret: &SecretString, prompt: Prompt) -> Result<(), SecretError> {
        if Self::refuses(&self.write, account) {
            return Err(refused());
        }
        self.inner.set(account, secret, prompt)
    }
    fn delete(&self, account: &str, prompt: Prompt) -> Result<(), SecretError> {
        self.inner.delete(account, prompt)
    }
}

#[test]
fn a_secret_that_cannot_be_read_is_named() {
    for (ends, missing) in [
        (&[":password"][..], &[SecretKind::Password][..]),
        (&[":ssh"], &[SecretKind::Ssh]),
        (&[":ssh-jump"], &[SecretKind::SshJump]),
        (
            &[":password", ":ssh", ":ssh-jump"],
            &[SecretKind::Password, SecretKind::Ssh, SecretKind::SshJump],
        ),
    ] {
        let secrets = Arc::new(Refusing::default());
        let store = ConnectionStore::new(dir("refused"), secrets.clone());
        add_all(&store);
        secrets.read.lock().unwrap().extend(ends);
        let copy = store.duplicate("shop-prod", None, Prompt::Never).unwrap();
        let expected: Vec<MissingSecret> = missing
            .iter()
            .map(|secret| MissingSecret {
                secret: *secret,
                error: Some(refused()),
            })
            .collect();
        assert_eq!(copy.missing, expected);
        let kept = |kind| {
            if missing.contains(&kind) {
                PasswordStorage::None
            } else {
                PasswordStorage::Keychain
            }
        };
        let saved = store.find("shop-prod copy").unwrap();
        assert_eq!(saved, copy.saved);
        assert_eq!(saved.password, kept(SecretKind::Password));
        assert_eq!(saved.ssh_secret, kept(SecretKind::Ssh));
        assert_eq!(saved.ssh_jump_secret, kept(SecretKind::SshJump));
        assert_eq!(secrets.inner.accounts().len(), 6 - missing.len());
        let original = store.find("shop-prod").unwrap();
        assert_eq!(original.password, PasswordStorage::Keychain, "left alone");
    }
}

#[test]
fn a_secret_that_is_gone_is_named_too() {
    let (store, secrets) = store("gone");
    add_all(&store);
    let account = store.find("shop-prod").unwrap().id.password_account();
    secrets.delete(&account, Prompt::Never).unwrap();
    let copy = store.duplicate("shop-prod", None, Prompt::Never).unwrap();
    let gone = MissingSecret {
        secret: SecretKind::Password,
        error: None,
    };
    assert_eq!(copy.missing, [gone]);
    assert_eq!(copy.saved.password, PasswordStorage::None);
    assert_eq!(copy.saved.ssh_secret, PasswordStorage::Keychain);
}

#[test]
fn a_copy_that_is_not_saved_leaves_no_secret() {
    let secrets = Arc::new(Refusing::default());
    let store = ConnectionStore::new(dir("unsaved"), secrets.clone());
    add_all(&store);
    let before = text(&store);
    let accounts = secrets.inner.accounts();

    secrets.write.lock().unwrap().push(":ssh");
    let error = store
        .duplicate("shop-prod", None, Prompt::Never)
        .unwrap_err();
    assert!(matches!(error, StoreError::Secret(_)), "{error}");
    assert_eq!(secrets.inner.accounts(), accounts);
    secrets.write.lock().unwrap().clear();

    let folder = store.path().parent().unwrap().to_owned();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o500)).unwrap();
    let error = store
        .duplicate("shop-prod", None, Prompt::Never)
        .unwrap_err();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(error, StoreError::Io { .. }), "{error}");
    assert_eq!(secrets.inner.accounts(), accounts);
    assert_eq!(text(&store), before);
}
