//! `connections.toml` with secrets in memory.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::thread;

use qd_core::{ConnectionConfig, DbKind, ServerInfo};
use qd_store::{
    AddOptions, ConnectionStore, KEYCHAIN_WORD, MemorySecrets, MySqlProduct, PasswordStorage,
    PasswordUpdate, Prompt, SecretError, SecretStore, StoreError, Update,
};
use secrecy::{ExposeSecret, SecretString};

const MARKER: &str = "pw-MARKER-51c9";

#[cfg(not(target_os = "linux"))]
const HEADER: &str = "\
# querydo connections. Passwords are not stored here: they are in the macOS Keychain, under
# the service \"querydo\" and the account \"<id>:password\" (\"<id>:ssh\" for SSH,
# \"<id>:ssh-jump\" for a jump host). Do not change an id.
";
#[cfg(target_os = "linux")]
const HEADER: &str = "\
# querydo connections. Passwords are not stored here: they are in the keyring, under
# the service \"querydo\" and the username \"<id>:password\" (\"<id>:ssh\" for SSH,
# \"<id>:ssh-jump\" for a jump host). Do not change an id.
";

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("qd-store-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn store(name: &str) -> (ConnectionStore, Arc<MemorySecrets>, PathBuf) {
    let dir = temp_dir(name);
    let secrets = Arc::new(MemorySecrets::default());
    (ConnectionStore::new(&dir, secrets.clone()), secrets, dir)
}

fn config(url: &str) -> ConnectionConfig {
    ConnectionConfig::from_url(url).unwrap().0
}

fn secret(text: &str) -> SecretString {
    SecretString::from(text.to_owned())
}

/// The built-in environments, as the first write puts them above the connections of a file of an
/// old version.
const BUILT_IN: &str = "\
[[environments]]
id = \"a2f09666-fc99-4ef0-8265-2fec12bfb32c\"
name = \"Production\"
label = \"Prod\"
color = \"red\"
confirm = true
read_only = true
manual_commit = true
idle_close = \"2m\"
idle_rollback = \"5m\"

[[environments]]
id = \"2c351b51-c601-4b06-ada1-6485ed75f4b6\"
name = \"Staging\"
label = \"Stage\"
color = \"amber\"
confirm = true
read_only = false
manual_commit = false
idle_close = \"15m\"
idle_rollback = \"15m\"

[[environments]]
id = \"9e22d9ab-b661-4740-be82-88a49fc08098\"
name = \"Development\"
label = \"Dev\"
color = \"green\"
confirm = true
read_only = false
manual_commit = false
idle_close = \"30m\"
idle_rollback = \"30m\"

";

fn with_built_in(text: &str) -> String {
    text.replacen("[[connections]]", &format!("{BUILT_IN}[[connections]]"), 1)
}

fn names(store: &ConnectionStore) -> Vec<String> {
    let listing = store.list().unwrap();
    listing.connections.into_iter().map(|c| c.name).collect()
}

#[test]
fn a_missing_file_is_an_empty_list() {
    let (store, _, dir) = store("missing");
    let listing = store.list().unwrap();
    assert!(listing.connections.is_empty());
    assert!(listing.skipped.is_empty());
    assert!(!dir.exists(), "listing creates nothing");
}

#[test]
fn add_then_find_and_read_the_password() {
    let (store, secrets, _) = store("add");
    let url = "postgres://qd@127.0.0.1:55432/qd_test?sslmode=disable";
    let saved = store
        .add(
            "local-pg",
            &config(url),
            AddOptions::default(),
            Some(&secret(MARKER)),
            Prompt::Never,
        )
        .unwrap();
    assert_eq!(saved.password, PasswordStorage::Keychain);
    assert_eq!(secrets.accounts(), [format!("{}:password", saved.id)]);

    let found = store.find("LOCAL-PG").unwrap();
    assert_eq!(found, saved);
    assert_eq!(found.config.to_url(), url);
    let password = store.password(&found, Prompt::Never).unwrap().unwrap();
    assert_eq!(password.expose_secret(), MARKER);

    let text = fs::read_to_string(store.path()).unwrap();
    assert!(!text.contains(MARKER), "{text}");
    let expected = format!(
        "{HEADER}\
         version = 1\n\
         \n\
         {BUILT_IN}\
         [[connections]]\n\
         id = \"{}\"\n\
         name = \"local-pg\"\n\
         kind = \"postgres\"\n\
         host = \"127.0.0.1\"\n\
         port = 55432\n\
         database = \"qd_test\"\n\
         user = \"qd\"\n\
         password = \"keychain\"\n\
         \n\
         [connections.tls]\n\
         mode = \"disable\"\n",
        saved.id
    );
    assert_eq!(text, expected);
}

#[test]
fn a_connection_without_a_password_never_asks_the_secret_store() {
    let (store, secrets, _) = store("nopassword");
    let saved = store
        .add(
            "trust",
            &config("postgres://localhost/app"),
            AddOptions::default(),
            None,
            Prompt::Never,
        )
        .unwrap();
    assert_eq!(saved.password, PasswordStorage::None);
    assert!(secrets.accounts().is_empty());
    assert!(store.password(&saved, Prompt::Never).unwrap().is_none());
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(!text.contains("password ="), "{text}");
}

#[test]
fn the_file_and_folder_are_private() {
    let (store, _, dir) = store("modes");
    store
        .add(
            "a",
            &config("postgres://localhost/app"),
            AddOptions::default(),
            None,
            Prompt::Never,
        )
        .unwrap();
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&store.path()), 0o600);
}

#[test]
fn names_are_unique_without_regard_to_case() {
    let (store, _, _) = store("unique");
    let pg = config("postgres://localhost/app");
    store
        .add("Local-PG", &pg, AddOptions::default(), None, Prompt::Never)
        .unwrap();
    let error = store
        .add("local-pg", &pg, AddOptions::default(), None, Prompt::Never)
        .unwrap_err();
    assert!(matches!(error, StoreError::NameTaken(_)), "{error}");
    assert!(matches!(
        store
            .add(" x", &pg, AddOptions::default(), None, Prompt::Never)
            .unwrap_err(),
        StoreError::InvalidName(_)
    ));
    assert!(matches!(
        store.find("nope").unwrap_err(),
        StoreError::NotFound(_)
    ));
}

#[test]
fn a_relative_sqlite_path_becomes_absolute() {
    let (store, _, _) = store("sqlite");
    let saved = store
        .add(
            "notes",
            &config("sqlite:data/notes.db"),
            AddOptions::default(),
            None,
            Prompt::Never,
        )
        .unwrap();
    let path = saved.config.path.unwrap();
    assert!(path.is_absolute(), "{}", path.display());
    assert!(path.ends_with("data/notes.db"));
    let memory = store
        .add(
            "scratch",
            &config("sqlite::memory:"),
            AddOptions::default(),
            None,
            Prompt::Never,
        )
        .unwrap();
    assert_eq!(memory.config.path.unwrap(), Path::new(":memory:"));
    assert_eq!(store.find("notes").unwrap().config.kind, DbKind::Sqlite);
}

#[test]
fn comments_order_and_unknown_keys_survive_changes() {
    let (store, _, dir) = store("keep");
    fs::create_dir_all(&dir).unwrap();
    let original = "\
# my connections
version = 1
future = \"kept\"

[[connections]]
id = \"0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42\"
name = \"first\" # the old one
kind = \"postgres\"
host = \"db.internal\"
folder = \"Work\"
";
    fs::write(store.path(), original).unwrap();
    store
        .add(
            "second",
            &config("postgres://localhost/app"),
            AddOptions::default(),
            None,
            Prompt::Never,
        )
        .unwrap();
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(text.starts_with(&with_built_in(original)), "{text}");
    assert_eq!(names(&store), ["first", "second"]);

    store.remove("second", Prompt::Never).unwrap();
    assert_eq!(
        fs::read_to_string(store.path()).unwrap(),
        with_built_in(original)
    );
}

#[test]
fn unusable_connections_are_skipped_and_kept() {
    let (store, _, dir) = store("skip");
    fs::create_dir_all(&dir).unwrap();
    let original = "\
version = 1

[[connections]]
id = \"0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42\"
name = \"sales\"
kind = \"oracle\"

[[connections]]
id = \"5a0f7b0e-2c1d-4f6a-8e3b-9d4c1a2b3c4d\"
name = \"ok\"
kind = \"postgres\"

[[connections]]
id = \"7c1e0a52-61aa-4c8b-b0f3-34b8d2a6e1f0\"
name = \"OK\"
kind = \"postgres\"

[[connections]]
name = \"no-id\"
kind = \"postgres\"
";
    fs::write(store.path(), original).unwrap();
    let listing = store.list().unwrap();
    assert_eq!(names(&store), ["ok"]);
    let skipped: Vec<String> = listing.skipped.iter().map(ToString::to_string).collect();
    assert_eq!(
        skipped,
        [
            "line 3: connection `sales`: kind `oracle` is not supported by this version",
            "line 13: connection `OK`: an earlier connection has this name",
            "line 18: connection `no-id`: `id` is missing",
        ]
    );
    let error = store.find("sales").unwrap_err().to_string();
    assert!(
        error.ends_with(
            "line 3: connection `sales`: kind `oracle` is not supported by this version"
        ),
        "{error}"
    );
    assert!(matches!(
        store.add(
            "Sales",
            &config("postgres://localhost/app"),
            AddOptions::default(),
            None,
            Prompt::Never
        ),
        Err(StoreError::NameTaken(_))
    ));

    store
        .add(
            "third",
            &config("postgres://localhost/app"),
            AddOptions::default(),
            None,
            Prompt::Never,
        )
        .unwrap();
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(text.starts_with(&with_built_in(original)), "{text}");
}

#[test]
fn the_version_guards_the_format() {
    let (store, _, dir) = store("version");
    fs::create_dir_all(&dir).unwrap();
    let pg = config("postgres://localhost/app");

    fs::write(store.path(), "version = 2\n").unwrap();
    let error = store.list().unwrap_err();
    assert!(
        matches!(error, StoreError::Newer { found: 2, .. }),
        "{error}"
    );
    assert!(error.to_string().contains("newer querydo"), "{error}");
    assert!(matches!(
        store.add("a", &pg, AddOptions::default(), None, Prompt::Never),
        Err(StoreError::Newer { .. })
    ));
    assert_eq!(fs::read_to_string(store.path()).unwrap(), "version = 2\n");

    fs::write(store.path(), "[[connections]]\nname = \"a\"\n").unwrap();
    let error = store.list().unwrap_err().to_string();
    assert!(
        error.ends_with("connections.toml:1:1: `version` is missing"),
        "{error}"
    );

    fs::write(store.path(), "# nothing yet\n").unwrap();
    store
        .add("a", &pg, AddOptions::default(), None, Prompt::Never)
        .unwrap();
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(text.starts_with("# nothing yet\nversion = 1\n"), "{text}");
}

#[test]
fn errors_never_quote_the_file() {
    let (store, _, dir) = store("quote");
    fs::create_dir_all(&dir).unwrap();
    for (text, expected) in [
        (
            format!("version = 1\n[[connections]]\nname = \"x\npassword = \"{MARKER}\"\n"),
            "connections.toml:3:",
        ),
        (
            format!("version = 1\nfoo = {MARKER}\n"),
            "connections.toml:2:",
        ),
    ] {
        fs::write(store.path(), &text).unwrap();
        let error = store.list().unwrap_err();
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains(MARKER), "{shown}");
        assert!(shown.contains(expected), "{shown}");
    }

    let table = |extra: &str| {
        format!(
            "version = 1\n[[connections]]\nid = \"0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42\"\n\
             name = \"x\"\nkind = \"postgres\"\n{extra}\n"
        )
    };
    for extra in [
        format!("password = \"{MARKER}\""),
        format!("port = \"{MARKER}\""),
        format!("[connections.options]\nsslpassword = \"{MARKER}\""),
    ] {
        fs::write(store.path(), table(&extra)).unwrap();
        let listing = store.list().unwrap();
        let shown = format!("{:?} {}", listing, listing.skipped[0]);
        assert!(!shown.contains(MARKER), "{shown}");
    }
}

#[test]
fn remove_takes_out_the_connection_and_its_password() {
    let (store, secrets, _) = store("remove");
    let pg = config("postgres://localhost/app");
    store
        .add(
            "a",
            &pg,
            AddOptions::default(),
            Some(&secret("one")),
            Prompt::Never,
        )
        .unwrap();
    store
        .add(
            "b",
            &pg,
            AddOptions::default(),
            Some(&secret("two")),
            Prompt::Never,
        )
        .unwrap();
    let removal = store.remove("A", Prompt::Never).unwrap();
    assert_eq!(removal.removed.name, "a");
    assert!(removal.secret_left.is_none());
    assert_eq!(names(&store), ["b"]);
    assert_eq!(secrets.accounts().len(), 1);
    assert!(matches!(
        store.remove("a", Prompt::Never),
        Err(StoreError::NotFound(_))
    ));
}

/// Fails every call, as a keychain that cannot be reached.
struct BrokenSecrets;

impl SecretStore for BrokenSecrets {
    fn get(&self, _: &str, _: Prompt) -> Result<Option<SecretString>, SecretError> {
        Err(SecretError::Other("broken".into()))
    }
    fn set(&self, _: &str, _: &SecretString, _: Prompt) -> Result<(), SecretError> {
        Err(SecretError::Other("broken".into()))
    }
    fn delete(&self, _: &str, _: Prompt) -> Result<(), SecretError> {
        Err(SecretError::Other("broken".into()))
    }
}

#[test]
fn a_password_that_cannot_be_saved_saves_nothing() {
    let dir = temp_dir("broken");
    let store = ConnectionStore::new(&dir, Arc::new(BrokenSecrets));
    let pg = config("postgres://localhost/app");
    let error = store
        .add(
            "a",
            &pg,
            AddOptions::default(),
            Some(&secret("x")),
            Prompt::Never,
        )
        .unwrap_err();
    assert!(matches!(error, StoreError::Secret(_)), "{error}");
    assert!(!store.path().exists());
}

#[test]
fn a_password_left_in_the_keychain_is_reported() {
    let dir = temp_dir("left");
    let memory = Arc::new(MemorySecrets::default());
    let pg = config("postgres://localhost/app");
    ConnectionStore::new(&dir, memory)
        .add(
            "a",
            &pg,
            AddOptions::default(),
            Some(&secret("x")),
            Prompt::Never,
        )
        .unwrap();
    let store = ConnectionStore::new(&dir, Arc::new(BrokenSecrets));
    let removal = store.remove("a", Prompt::Never).unwrap();
    assert!(removal.secret_left.is_some());
    assert!(names(&store).is_empty());
}

#[test]
fn a_file_that_cannot_be_written_takes_its_password_back() {
    let (store, secrets, dir) = store("readonly");
    let pg = config("postgres://localhost/app");
    store
        .add("a", &pg, AddOptions::default(), None, Prompt::Never)
        .unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
    let error = store.add(
        "b",
        &pg,
        AddOptions::default(),
        Some(&secret("x")),
        Prompt::Never,
    );
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(error, Err(StoreError::Io { .. })), "{error:?}");
    assert!(secrets.accounts().is_empty());
    assert_eq!(names(&store), ["a"]);
}

#[test]
fn threads_adding_at_once_lose_nothing() {
    let (store, _, _) = store("threads");
    let store = Arc::new(store);
    let pg = config("postgres://localhost/app");
    let workers: Vec<_> = (0..2)
        .map(|worker| {
            let store = Arc::clone(&store);
            let pg = pg.clone();
            thread::spawn(move || {
                for i in 0..50 {
                    store
                        .add(
                            &format!("t{worker}-{i}"),
                            &pg,
                            AddOptions::default(),
                            None,
                            Prompt::Never,
                        )
                        .unwrap();
                }
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
    assert_eq!(names(&store).len(), 100);
}

const CHILD_DIR: &str = "QD_STORE_TEST_CHILD_DIR";

/// Run by `processes_adding_at_once_lose_nothing` in two child processes; does nothing alone.
#[test]
fn child_adds_fifty() {
    let Some(dir) = std::env::var_os(CHILD_DIR) else {
        return;
    };
    let store = ConnectionStore::new(PathBuf::from(dir), Arc::new(MemorySecrets::default()));
    let pg = config("postgres://localhost/app");
    for i in 0..50 {
        store
            .add(
                &format!("p{}-{i}", std::process::id()),
                &pg,
                AddOptions::default(),
                None,
                Prompt::Never,
            )
            .unwrap();
    }
}

#[test]
fn processes_adding_at_once_lose_nothing() {
    let (store, _, dir) = store("processes");
    let children: Vec<_> = (0..2)
        .map(|_| {
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "child_adds_fifty", "--test-threads", "1"])
                .env(CHILD_DIR, &dir)
                .spawn()
                .unwrap()
        })
        .collect();
    for mut child in children {
        assert!(child.wait().unwrap().success());
    }
    assert_eq!(names(&store).len(), 100);
    let mut left: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["connections.toml", "connections.toml.lock"]);
}

#[test]
fn rename_keeps_the_id_and_the_password() {
    let (store, secrets, _) = store("rename");
    let pg = config("postgres://localhost/app");
    let saved = store
        .add(
            "old",
            &pg,
            AddOptions::default(),
            Some(&secret(MARKER)),
            Prompt::Never,
        )
        .unwrap();
    let rename = |name| Update {
        name: Some(name),
        ..Update::default()
    };
    let updated = store.update("OLD", rename("new"), Prompt::Never).unwrap();
    assert!(updated.secret_left.is_none());
    assert_eq!(updated.saved.id, saved.id);
    assert_eq!(updated.saved.name, "new");
    assert_eq!(store.find("new").unwrap().id, saved.id);
    assert!(matches!(store.find("old"), Err(StoreError::NotFound(_))));
    assert_eq!(secrets.accounts(), [saved.id.password_account()]);
    let password = store.password(&updated.saved, Prompt::Never).unwrap();
    assert_eq!(password.unwrap().expose_secret(), MARKER);

    // Its own name in another case is not taken.
    store.update("new", rename("New"), Prompt::Never).unwrap();
    assert_eq!(names(&store), ["New"]);
}

#[test]
fn sql_server_connections_are_kept_as_sqlserver() {
    let (store, _, _) = store("sqlserver");
    let config = config("sqlserver://app@db.example.com:14330/shop");
    store
        .add(
            "orders",
            &config,
            AddOptions::default(),
            None,
            Prompt::Never,
        )
        .unwrap();
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(text.contains("kind = \"sqlserver\"\n"), "{text}");
    assert!(!text.contains("product"), "{text}");
    let saved = store.find("orders").unwrap();
    assert_eq!(saved.config.kind, DbKind::SqlServer);
    assert_eq!(
        (
            saved.config.host.as_deref(),
            saved.config.port,
            saved.config.database.as_deref(),
            saved.config.user.as_deref()
        ),
        (
            Some("db.example.com"),
            Some(14330),
            Some("shop"),
            Some("app")
        )
    );

    // Other tools say `mssql`; this file has one word for each kind.
    fs::write(store.path(), text.replace("\"sqlserver\"", "\"mssql\"")).unwrap();
    let listing = store.list().unwrap();
    assert!(listing.connections.is_empty());
    let skipped = listing.skipped[0].to_string();
    assert!(
        skipped.ends_with("connection `orders`: kind `mssql` is not supported by this version"),
        "{skipped}"
    );
}

#[test]
fn rename_checks_the_new_name() {
    let (store, _, dir) = store("rename-check");
    let pg = config("postgres://localhost/app");
    store
        .add("a", &pg, AddOptions::default(), None, Prompt::Never)
        .unwrap();
    store
        .add("b", &pg, AddOptions::default(), None, Prompt::Never)
        .unwrap();
    fs::write(
        store.path(),
        fs::read_to_string(store.path()).unwrap()
            + "\n[[connections]]\nid = \"9b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42\"\nname = \"future\"\nkind = \"oracle\"\n",
    )
    .unwrap();
    let before = fs::read_to_string(dir.join("connections.toml")).unwrap();
    let rename = |name| Update {
        name: Some(name),
        ..Update::default()
    };
    for (from, to) in [("a", "B"), ("a", "FUTURE")] {
        let error = store.update(from, rename(to), Prompt::Never).unwrap_err();
        assert!(matches!(error, StoreError::NameTaken(_)), "{to}: {error}");
    }
    let error = store.update("a", rename(" a"), Prompt::Never).unwrap_err();
    assert!(matches!(error, StoreError::InvalidName(_)), "{error}");
    let error = store.update("c", rename("d"), Prompt::Never).unwrap_err();
    assert!(matches!(error, StoreError::NotFound(_)), "{error}");
    let error = store
        .update("future", rename("d"), Prompt::Never)
        .unwrap_err();
    assert!(matches!(error, StoreError::Unreadable { .. }), "{error}");
    assert_eq!(fs::read_to_string(store.path()).unwrap(), before);
}

#[test]
fn edit_changes_only_what_changed_in_place() {
    let (store, _, dir) = store("edit-in-place");
    fs::create_dir_all(&dir).unwrap();
    let original = "\
# my connections
version = 1

[[connections]]
id = \"0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42\"
name = \"main\" # the old one
kind = \"postgres\"
host = \"db.internal\" # behind the VPN
port = 5432
folder = \"Work\"

[connections.options]
sslmode = \"disable\" # for now
application_name = \"qd\"

[[connections]]
id = \"1b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42\"
name = \"other\"
kind = \"postgres\"
";
    fs::write(store.path(), original).unwrap();
    let new = config("postgres://app@db.internal:6432/sales?sslmode=disable&connect_timeout=5");
    let updated = store
        .update(
            "main",
            Update {
                config: Some(&new),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap();
    assert_eq!(updated.saved.config, new);
    let expected = "\
# my connections
version = 1

[[connections]]
id = \"0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42\"
name = \"main\" # the old one
kind = \"postgres\"
host = \"db.internal\" # behind the VPN
port = 6432
folder = \"Work\"
database = \"sales\"
user = \"app\"

[connections.options]
connect_timeout = \"5\"

[connections.tls]
mode = \"disable\"

[[connections]]
id = \"1b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42\"
name = \"other\"
kind = \"postgres\"
";
    let expected = with_built_in(expected);
    assert_eq!(fs::read_to_string(store.path()).unwrap(), expected);
    assert_eq!(store.find("main").unwrap().config, new);

    // The same config again writes the same file.
    store
        .update(
            "main",
            Update {
                config: Some(&new),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap();
    assert_eq!(fs::read_to_string(store.path()).unwrap(), expected);

    let plain = config("postgres://db.internal/sales");
    store
        .update(
            "main",
            Update {
                config: Some(&plain),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap();
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(!text.contains("options"), "{text}");
    assert!(!text.contains("port"), "{text}");
    assert!(text.contains("folder = \"Work\""), "{text}");
    assert_eq!(store.find("main").unwrap().config, plain);
}

#[test]
fn set_and_remove_the_password() {
    let (store, secrets, _) = store("password");
    let pg = config("postgres://localhost/app");
    let saved = store
        .add("a", &pg, AddOptions::default(), None, Prompt::Never)
        .unwrap();
    let account = saved.id.password_account();
    let set = |password| Update {
        password: PasswordUpdate::Set(password),
        ..Update::default()
    };

    let first = secret("first");
    let updated = store.update("a", set(&first), Prompt::Never).unwrap();
    assert_eq!(updated.saved.password, PasswordStorage::Keychain);
    assert!(
        fs::read_to_string(store.path())
            .unwrap()
            .contains("password = \"keychain\"")
    );
    let read = secrets.get(&account, Prompt::Never).unwrap().unwrap();
    assert_eq!(read.expose_secret(), "first");

    let second = secret("second");
    store.update("a", set(&second), Prompt::Never).unwrap();
    let read = secrets.get(&account, Prompt::Never).unwrap().unwrap();
    assert_eq!(read.expose_secret(), "second");

    let remove = Update {
        password: PasswordUpdate::Remove,
        ..Update::default()
    };
    let updated = store.update("a", remove, Prompt::Never).unwrap();
    assert!(updated.secret_left.is_none());
    assert_eq!(updated.saved.password, PasswordStorage::None);
    assert!(
        !fs::read_to_string(store.path())
            .unwrap()
            .contains("password = ")
    );
    assert!(secrets.accounts().is_empty());
    // Nothing to delete the second time.
    store.update("a", remove, Prompt::Never).unwrap();
}

#[test]
fn a_password_that_stays_in_the_keychain_is_reported() {
    let dir = temp_dir("update-left");
    let pg = config("postgres://localhost/app");
    ConnectionStore::new(&dir, Arc::new(MemorySecrets::default()))
        .add(
            "a",
            &pg,
            AddOptions::default(),
            Some(&secret("x")),
            Prompt::Never,
        )
        .unwrap();
    let store = ConnectionStore::new(&dir, Arc::new(BrokenSecrets));
    let remove = Update {
        password: PasswordUpdate::Remove,
        ..Update::default()
    };
    let updated = store.update("a", remove, Prompt::Never).unwrap();
    assert!(updated.secret_left.is_some());
    assert_eq!(store.find("a").unwrap().password, PasswordStorage::None);

    // A new password that cannot be saved changes nothing.
    let before = fs::read_to_string(store.path()).unwrap();
    let error = store
        .update(
            "a",
            Update {
                name: Some("b"),
                password: PasswordUpdate::Set(&secret("y")),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap_err();
    assert!(matches!(error, StoreError::Secret(_)), "{error}");
    assert_eq!(fs::read_to_string(store.path()).unwrap(), before);
}

#[test]
fn a_connection_that_becomes_sqlite_loses_its_password() {
    let (store, secrets, dir) = store("to-sqlite");
    let pg = config("postgres://localhost/app");
    store
        .add(
            "a",
            &pg,
            AddOptions::default(),
            Some(&secret("x")),
            Prompt::Never,
        )
        .unwrap();
    let lite = config("sqlite:notes.db");
    let updated = store
        .update(
            "a",
            Update {
                config: Some(&lite),
                password: PasswordUpdate::Set(&secret("y")),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap();
    assert_eq!(updated.saved.password, PasswordStorage::None);
    assert!(secrets.accounts().is_empty());
    let path = updated.saved.config.path.unwrap();
    assert!(path.is_absolute(), "{}", path.display());
    let text = fs::read_to_string(dir.join("connections.toml")).unwrap();
    assert!(
        !text.contains("host = ") && !text.contains("password = "),
        "{text}"
    );
}

#[test]
fn a_file_that_cannot_be_written_after_a_new_password() {
    let (store, secrets, dir) = store("update-readonly");
    let pg = config("postgres://localhost/app");
    store
        .add("none", &pg, AddOptions::default(), None, Prompt::Never)
        .unwrap();
    let kept = store
        .add(
            "kept",
            &pg,
            AddOptions::default(),
            Some(&secret("old")),
            Prompt::Never,
        )
        .unwrap();
    let new = secret("new");
    let set = |name| Update {
        name: Some(name),
        password: PasswordUpdate::Set(&new),
        ..Update::default()
    };
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
    let no_password_before = store.update("none", set("none-2"), Prompt::Never);
    let password_before = store.update("kept", set("kept-2"), Prompt::Never);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();

    // No item before: the new one is taken back.
    assert!(
        matches!(no_password_before, Err(StoreError::Io { .. })),
        "{no_password_before:?}"
    );
    // An item before: the old password cannot come back, and the error says so.
    let error = password_before.unwrap_err();
    assert!(
        matches!(error, StoreError::OnlyPasswordSaved { .. }),
        "{error}"
    );
    assert!(error.to_string().contains(&format!(
        "the new password is already in the {KEYCHAIN_WORD}"
    )));
    assert_eq!(secrets.accounts(), [kept.id.password_account()]);
    let read = secrets
        .get(&kept.id.password_account(), Prompt::Never)
        .unwrap()
        .unwrap();
    assert_eq!(read.expose_secret(), "new");
    assert_eq!(names(&store), ["none", "kept"]);
}

#[test]
fn a_mysql_connection_keeps_its_product() {
    let (store, _, _) = store("product");
    let maria = store
        .add(
            "maria",
            &config("mariadb://qd@127.0.0.1:53307/qd_test"),
            AddOptions {
                product: Some(MySqlProduct::MariaDb),
                ..AddOptions::default()
            },
            None,
            Prompt::Never,
        )
        .unwrap();
    assert_eq!(maria.config.kind, DbKind::MySql);
    assert_eq!(maria.product, Some(MySqlProduct::MariaDb));
    let pg = store
        .add(
            "pg",
            &config("postgres://localhost/app"),
            AddOptions {
                product: Some(MySqlProduct::MariaDb),
                ..AddOptions::default()
            },
            None,
            Prompt::Never,
        )
        .unwrap();
    assert_eq!(pg.product, None);
    store
        .add(
            "unknown",
            &config("mysql://localhost/app"),
            AddOptions::default(),
            None,
            Prompt::Never,
        )
        .unwrap();

    let text = fs::read_to_string(store.path()).unwrap();
    assert!(
        text.contains("name = \"maria\"\nkind = \"mysql\"\nproduct = \"mariadb\"\n"),
        "{text}"
    );
    assert_eq!(text.matches("product").count(), 1, "{text}");
    let listing = store.list().unwrap();
    let products: Vec<_> = listing.connections.iter().map(|c| c.product).collect();
    assert_eq!(products, [Some(MySqlProduct::MariaDb), None, None]);
    assert_eq!(store.find("maria").unwrap(), maria);
}

#[test]
fn update_sets_keeps_and_drops_the_product() {
    let (store, _, _) = store("product-update");
    let url = config("mysql://qd@127.0.0.1:53306/qd_test");
    store
        .add("db", &url, AddOptions::default(), None, Prompt::Never)
        .unwrap();
    let product = |store: &ConnectionStore| store.find("db").unwrap().product;

    let set = Update {
        product: Some(Some(MySqlProduct::MySql)),
        ..Update::default()
    };
    store.update("db", set, Prompt::Never).unwrap();
    assert_eq!(product(&store), Some(MySqlProduct::MySql));
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(text.ends_with("product = \"mysql\"\n"), "{text}");

    let rename = Update {
        name: Some("db"),
        ..Update::default()
    };
    store.update("db", rename, Prompt::Never).unwrap();
    let moved = config("mysql://qd@127.0.0.1:53307/qd_test");
    let edit = Update {
        config: Some(&moved),
        ..Update::default()
    };
    store.update("db", edit, Prompt::Never).unwrap();
    assert_eq!(product(&store), Some(MySqlProduct::MySql));

    let forget = Update {
        product: Some(None),
        ..Update::default()
    };
    store.update("db", forget, Prompt::Never).unwrap();
    assert_eq!(product(&store), None);
    assert!(
        !fs::read_to_string(store.path())
            .unwrap()
            .contains("product")
    );

    let maria = Update {
        product: Some(Some(MySqlProduct::MariaDb)),
        ..Update::default()
    };
    store.update("db", maria, Prompt::Never).unwrap();
    let pg = config("postgres://localhost/app");
    let to_pg = Update {
        config: Some(&pg),
        ..Update::default()
    };
    let updated = store.update("db", to_pg, Prompt::Never).unwrap();
    assert_eq!(updated.saved.product, None);
    assert!(
        !fs::read_to_string(store.path())
            .unwrap()
            .contains("product")
    );
}

#[test]
fn an_unknown_product_skips_the_connection() {
    let (store, _, dir) = store("product-read");
    fs::create_dir_all(&dir).unwrap();
    let original = "\
version = 1

[[connections]]
id = \"0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42\"
name = \"tidb\"
kind = \"mysql\"
product = \"tidb\"

[[connections]]
id = \"5a0f7b0e-2c1d-4f6a-8e3b-9d4c1a2b3c4d\"
name = \"number\"
kind = \"mysql\"
product = 3

[[connections]]
id = \"7c1e0a52-61aa-4c8b-b0f3-34b8d2a6e1f0\"
name = \"pg\"
kind = \"postgres\"
product = \"mariadb\"
";
    fs::write(store.path(), original).unwrap();
    let listing = store.list().unwrap();
    let skipped: Vec<String> = listing.skipped.iter().map(ToString::to_string).collect();
    assert_eq!(
        skipped,
        [
            "line 3: connection `tidb`: product `tidb` is not supported by this version",
            "line 9: connection `number`: `product` must be text",
        ]
    );
    assert_eq!(names(&store), ["pg"]);
    assert_eq!(store.find("pg").unwrap().product, None);
    assert_eq!(fs::read_to_string(store.path()).unwrap(), original);
}

#[test]
fn the_product_comes_from_what_the_server_says() {
    let server = |product: &str| ServerInfo {
        product: product.to_owned(),
        version: "1".to_owned(),
        tls: None,
    };
    assert_eq!(
        MySqlProduct::from_server(&server("MySQL")),
        Some(MySqlProduct::MySql)
    );
    assert_eq!(
        MySqlProduct::from_server(&server("MariaDB")),
        Some(MySqlProduct::MariaDb)
    );
    assert_eq!(MySqlProduct::from_server(&server("PostgreSQL")), None);
    assert_eq!(MySqlProduct::MariaDb.name(), "MariaDB");
}
