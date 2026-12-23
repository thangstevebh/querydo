//! `[connections.ssh]` and the SSH secret in the keychain.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use qd_core::{ConnectionConfig, SshAuth, SshConfig, SshRoute};
use qd_store::{
    AddOptions, ConnectionStore, MemorySecrets, PasswordStorage, PasswordUpdate, Prompt,
    SkippedKind, StoreError, Update,
};
use secrecy::{ExposeSecret, SecretString};

const MARKER: &str = "ssh-MARKER-7f3a";

fn store(name: &str) -> (ConnectionStore, Arc<MemorySecrets>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("qd-store-ssh-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let secrets = Arc::new(MemorySecrets::default());
    (ConnectionStore::new(&dir, secrets.clone()), secrets, dir)
}

fn through(auth: SshAuth) -> ConnectionConfig {
    let mut config = ConnectionConfig::from_url("postgres://app_ro@10.0.3.12/orders")
        .unwrap()
        .0;
    config.ssh = Some(bastion(auth).into());
    config
}

fn bastion(auth: SshAuth) -> SshConfig {
    SshConfig {
        host: "bastion.example.com".into(),
        port: Some(2222),
        user: "deploy".into(),
        auth,
        jump: None,
    }
}

/// `bastion` behind a jump host, with a password each.
fn behind_a_jump_host() -> ConnectionConfig {
    let mut config = through(SshAuth::Password);
    let jump = SshConfig {
        host: "jump.example.com".into(),
        port: None,
        user: "hop".into(),
        auth: key(),
        jump: None,
    };
    let server = SshConfig {
        jump: Some(Box::new(jump)),
        ..bastion(SshAuth::Password)
    };
    config.ssh = Some(server.into());
    config
}

fn alias(name: &str) -> ConnectionConfig {
    let mut config = through(SshAuth::Agent);
    config.ssh = Some(SshRoute::Alias(name.into()));
    config
}

fn secret(text: &str) -> SecretString {
    SecretString::from(text.to_owned())
}

fn key() -> SshAuth {
    SshAuth::Key {
        path: PathBuf::from("~/.ssh/id_ed25519"),
    }
}

#[test]
fn ssh_settings_are_written_and_read_back() {
    let (store, secrets, _dir) = store("roundtrip");
    let config = through(key());
    let saved = store
        .add(
            "orders-prod",
            &config,
            AddOptions {
                ssh_secret: Some(&secret(MARKER)),
                ..AddOptions::default()
            },
            Some(&secret("db-password")),
            Prompt::Never,
        )
        .unwrap();
    assert_eq!(saved.ssh_secret, PasswordStorage::Keychain);
    assert_eq!(saved.config.ssh, config.ssh);

    let text = fs::read_to_string(store.path()).unwrap();
    assert!(!text.contains(MARKER), "{text}");
    assert!(
        text.ends_with(
            "[connections.ssh]\n\
             host = \"bastion.example.com\"\n\
             port = 2222\n\
             user = \"deploy\"\n\
             auth = \"key\"\n\
             key = \"~/.ssh/id_ed25519\"\n\
             secret = \"keychain\"\n"
        ),
        "{text}"
    );

    let found = store.find("orders-prod").unwrap();
    assert_eq!(found, saved);
    let ssh = store.ssh_secret(&found, Prompt::Never).unwrap().unwrap();
    assert_eq!(ssh.expose_secret(), MARKER);
    let password = store.password(&found, Prompt::Never).unwrap().unwrap();
    assert_eq!(password.expose_secret(), "db-password");
    assert_eq!(secrets.accounts(), {
        let mut accounts = vec![saved.id.password_account(), saved.id.ssh_account()];
        accounts.sort();
        accounts
    });
    assert_eq!(saved.id.ssh_account(), format!("{}:ssh", saved.id));
}

#[test]
fn every_way_to_log_in_reads_back() {
    let (store, _secrets, _dir) = store("auths");
    for (name, auth) in [
        ("by-password", SshAuth::Password),
        ("by-key", key()),
        ("by-agent", SshAuth::Agent),
    ] {
        let mut config = through(SshAuth::Agent);
        let server = SshConfig {
            port: None,
            ..bastion(auth)
        };
        config.ssh = Some(server.into());
        let saved = store
            .add(name, &config, AddOptions::default(), None, Prompt::Never)
            .unwrap();
        assert_eq!(saved.ssh_secret, PasswordStorage::None);
        assert_eq!(store.find(name).unwrap().config.ssh, config.ssh, "{name}");
    }
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(
        !text.contains("port = 22\n"),
        "no port written when none is set"
    );
    assert!(!text.contains("secret"), "{text}");
}

#[test]
fn without_ssh_the_secret_is_not_kept() {
    let (store, secrets, _dir) = store("nossh");
    let config = ConnectionConfig::from_url("postgres://app@db/app")
        .unwrap()
        .0;
    let saved = store
        .add(
            "plain",
            &config,
            AddOptions {
                ssh_secret: Some(&secret(MARKER)),
                ..AddOptions::default()
            },
            None,
            Prompt::Never,
        )
        .unwrap();
    assert_eq!(saved.ssh_secret, PasswordStorage::None);
    assert!(secrets.accounts().is_empty());
    assert!(
        !fs::read_to_string(store.path())
            .unwrap()
            .contains("[connections.ssh]")
    );
}

#[test]
fn sqlite_never_goes_through_ssh() {
    let (store, secrets, _dir) = store("sqlite");
    let mut config = ConnectionConfig::from_url("sqlite:///tmp/app.db")
        .unwrap()
        .0;
    config.ssh = through(SshAuth::Agent).ssh;
    let error = store
        .add("lite", &config, AddOptions::default(), None, Prompt::Never)
        .unwrap_err();
    assert!(matches!(error, StoreError::SshOnSqlite), "{error}");
    assert!(secrets.accounts().is_empty());
    assert!(!store.path().exists());

    let plain = ConnectionConfig::from_url("sqlite:///tmp/app.db")
        .unwrap()
        .0;
    store
        .add("lite", &plain, AddOptions::default(), None, Prompt::Never)
        .unwrap();
    let error = store
        .update(
            "lite",
            Update {
                config: Some(&config),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap_err();
    assert!(matches!(error, StoreError::SshOnSqlite), "{error}");
}

#[test]
fn removing_a_connection_removes_both_secrets() {
    let (store, secrets, _dir) = store("remove");
    store
        .add(
            "orders-prod",
            &through(SshAuth::Password),
            AddOptions {
                ssh_secret: Some(&secret(MARKER)),
                ..AddOptions::default()
            },
            Some(&secret("db-password")),
            Prompt::Never,
        )
        .unwrap();
    assert_eq!(secrets.accounts().len(), 2);
    let removal = store.remove("orders-prod", Prompt::Never).unwrap();
    assert!(removal.secret_left.is_none());
    assert!(secrets.accounts().is_empty());
}

#[test]
fn updates_set_keep_and_take_off_the_ssh_secret() {
    let (store, secrets, _dir) = store("update");
    let saved = store
        .add(
            "orders-prod",
            &through(key()),
            AddOptions::default(),
            None,
            Prompt::Never,
        )
        .unwrap();
    let account = saved.id.ssh_account();

    fn set(update: PasswordUpdate<'_>) -> Update<'_> {
        Update {
            ssh_secret: update,
            ..Update::default()
        }
    }
    let passphrase = secret(MARKER);
    let updated = store
        .update(
            "orders-prod",
            set(PasswordUpdate::Set(&passphrase)),
            Prompt::Never,
        )
        .unwrap();
    assert_eq!(updated.saved.ssh_secret, PasswordStorage::Keychain);
    assert_eq!(secrets.accounts(), vec![account.clone()]);

    let renamed = store
        .update(
            "orders-prod",
            Update {
                name: Some("orders"),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap();
    assert_eq!(renamed.saved.ssh_secret, PasswordStorage::Keychain);
    assert_eq!(renamed.saved.config.ssh, through(key()).ssh);

    let updated = store
        .update("orders", set(PasswordUpdate::Remove), Prompt::Never)
        .unwrap();
    assert!(updated.secret_left.is_none());
    assert_eq!(updated.saved.ssh_secret, PasswordStorage::None);
    assert!(secrets.accounts().is_empty());
    assert!(!fs::read_to_string(store.path()).unwrap().contains("secret"));
}

#[test]
fn taking_ssh_off_takes_its_secret_off() {
    let (store, secrets, _dir) = store("drop");
    store
        .add(
            "orders-prod",
            &through(SshAuth::Password),
            AddOptions {
                ssh_secret: Some(&secret(MARKER)),
                ..AddOptions::default()
            },
            None,
            Prompt::Never,
        )
        .unwrap();
    let direct = ConnectionConfig::from_url("postgres://app_ro@10.0.3.12/orders")
        .unwrap()
        .0;
    let passphrase = secret("ignored");
    let updated = store
        .update(
            "orders-prod",
            Update {
                config: Some(&direct),
                ssh_secret: PasswordUpdate::Set(&passphrase),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap();
    assert_eq!(updated.saved.config.ssh, None);
    assert_eq!(updated.saved.ssh_secret, PasswordStorage::None);
    assert!(secrets.accounts().is_empty());
    assert!(
        !fs::read_to_string(store.path())
            .unwrap()
            .contains("[connections.ssh]")
    );
}

#[test]
fn a_jump_host_is_written_and_read_back_with_its_own_secret() {
    let (store, secrets, _dir) = store("jump");
    let config = behind_a_jump_host();
    let saved = store
        .add(
            "orders-prod",
            &config,
            AddOptions {
                ssh_secret: Some(&secret("the-password")),
                ssh_jump_secret: Some(&secret(MARKER)),
                ..AddOptions::default()
            },
            None,
            Prompt::Never,
        )
        .unwrap();
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(!text.contains(MARKER), "{text}");
    assert!(
        text.ends_with(
            "[connections.ssh]\n\
             host = \"bastion.example.com\"\n\
             port = 2222\n\
             user = \"deploy\"\n\
             auth = \"password\"\n\
             secret = \"keychain\"\n\
             \n\
             [connections.ssh.jump]\n\
             host = \"jump.example.com\"\n\
             user = \"hop\"\n\
             auth = \"key\"\n\
             key = \"~/.ssh/id_ed25519\"\n\
             secret = \"keychain\"\n"
        ),
        "{text}"
    );
    let found = store.find("orders-prod").unwrap();
    assert_eq!(found, saved);
    assert_eq!(found.config.ssh, config.ssh);
    let read = |secret: Option<SecretString>| secret.unwrap().expose_secret().to_owned();
    let jump = store.ssh_jump_secret(&found, Prompt::Never).unwrap();
    assert_eq!(read(jump), MARKER);
    let server = store.ssh_secret(&found, Prompt::Never).unwrap();
    assert_eq!(read(server), "the-password");
    assert_eq!(
        secrets.accounts(),
        [saved.id.ssh_account(), format!("{}:ssh-jump", saved.id)]
    );

    let removal = store.remove("orders-prod", Prompt::Never).unwrap();
    assert!(removal.secret_left.is_none());
    assert!(secrets.accounts().is_empty());
}

#[test]
fn taking_the_jump_host_off_takes_its_secret_off() {
    let (store, secrets, _dir) = store("jump-off");
    let saved = store
        .add(
            "orders-prod",
            &behind_a_jump_host(),
            AddOptions {
                ssh_secret: Some(&secret("the-password")),
                ssh_jump_secret: Some(&secret(MARKER)),
                ..AddOptions::default()
            },
            None,
            Prompt::Never,
        )
        .unwrap();
    let ignored = secret("ignored");
    let updated = store
        .update(
            "orders-prod",
            Update {
                config: Some(&through(SshAuth::Password)),
                ssh_jump_secret: PasswordUpdate::Set(&ignored),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap();
    assert_eq!(updated.saved.ssh_jump_secret, PasswordStorage::None);
    assert_eq!(updated.saved.ssh_secret, PasswordStorage::Keychain, "kept");
    assert_eq!(secrets.accounts(), [saved.id.ssh_account()]);
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(!text.contains("jump]"), "{text}");
    assert_eq!(store.find("orders-prod").unwrap(), updated.saved);
}

#[test]
fn a_name_in_the_ssh_config_is_all_that_is_kept() {
    let (store, _secrets, _dir) = store("alias");
    store
        .add(
            "orders-prod",
            &behind_a_jump_host(),
            AddOptions {
                ssh_jump_secret: Some(&secret(MARKER)),
                ..AddOptions::default()
            },
            None,
            Prompt::Never,
        )
        .unwrap();
    let passphrase = secret("passphrase");
    let updated = store
        .update(
            "orders-prod",
            Update {
                config: Some(&alias("acme-db")),
                ssh_secret: PasswordUpdate::Set(&passphrase),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap();
    assert_eq!(updated.saved.ssh_jump_secret, PasswordStorage::None);
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(
        text.ends_with("[connections.ssh]\nconfig = \"acme-db\"\nsecret = \"keychain\"\n"),
        "{text}"
    );
    assert_eq!(store.find("orders-prod").unwrap(), updated.saved);
    assert_eq!(updated.saved.config.ssh, alias("acme-db").ssh);

    let back = store
        .update(
            "orders-prod",
            Update {
                config: Some(&behind_a_jump_host()),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap();
    assert_eq!(store.find("orders-prod").unwrap(), back.saved);
    assert_eq!(back.saved.config.ssh, behind_a_jump_host().ssh);
    assert!(!fs::read_to_string(store.path()).unwrap().contains("config"));
}

#[test]
fn what_the_file_could_not_read_back_is_refused() {
    let (store, _secrets, _dir) = store("unreadable");
    let add = |config: &ConnectionConfig| {
        store.add("odd", config, AddOptions::default(), None, Prompt::Never)
    };
    for name in ["", "-oProxyCommand=x", "a b", "a;b"] {
        let error = add(&alias(name)).unwrap_err();
        assert!(matches!(error, StoreError::SshAlias(_)), "{name}: {error}");
    }
    let mut config = behind_a_jump_host();
    let Some(SshRoute::Server(server)) = &mut config.ssh else {
        unreachable!()
    };
    server.jump.as_mut().unwrap().jump = Some(Box::new(bastion(SshAuth::Agent)));
    let error = add(&config).unwrap_err();
    assert!(matches!(error, StoreError::TwoJumpHosts), "{error}");
    assert!(!store.path().exists());
}

/// Each line breaks one rule of the SSH settings; the connection is skipped with the reason, and
/// the rest of the file still reads.
#[test]
fn ssh_tables_that_break_a_rule_are_skipped() {
    let (store, _secrets, dir) = store("invalid");
    fs::create_dir_all(&dir).unwrap();
    let connection = |name: &str, kind: &str, ssh: &str| {
        format!(
            "[[connections]]\nid = \"{}\"\nname = \"{name}\"\nkind = \"{kind}\"\n{}\n[connections.ssh]\n{ssh}\n",
            uuid(name),
            if kind == "sqlite" {
                "path = \"/tmp/a.db\""
            } else {
                "host = \"db\""
            }
        )
    };
    let cases = [
        (
            "no-host",
            "postgres",
            "user = \"u\"\nauth = \"agent\"",
            "`ssh.host` is missing",
        ),
        (
            "no-user",
            "postgres",
            "host = \"h\"\nauth = \"agent\"",
            "`ssh.user` is missing",
        ),
        (
            "no-auth",
            "postgres",
            "host = \"h\"\nuser = \"u\"",
            "`ssh.auth` is missing",
        ),
        (
            "odd-auth",
            "postgres",
            "host = \"h\"\nuser = \"u\"\nauth = \"kerberos\"",
            "`ssh.auth` `kerberos` is not supported",
        ),
        (
            "no-key",
            "postgres",
            "host = \"h\"\nuser = \"u\"\nauth = \"key\"",
            "`ssh.key` is missing",
        ),
        (
            "plain-secret",
            "postgres",
            "host = \"h\"\nuser = \"u\"\nauth = \"password\"\nsecret = \"hunter2\"",
            "`ssh.secret` must be \"keychain\"",
        ),
        (
            "bad-port",
            "mysql",
            "host = \"h\"\nport = 70000\nuser = \"u\"\nauth = \"agent\"",
            "`ssh.port` must be a number",
        ),
        (
            "alias-host",
            "postgres",
            "config = \"acme-db\"\nhost = \"h\"",
            "`ssh.config` goes alone: take out `ssh.host`",
        ),
        (
            "alias-jump",
            "postgres",
            "config = \"acme-db\"\njump = { host = \"j\", user = \"u\", auth = \"agent\" }",
            "`ssh.config` goes alone: take out `ssh.jump`",
        ),
        (
            "alias-flag",
            "postgres",
            "config = \"-oProxyCommand=touch /tmp/x\"",
            "`ssh.config`: a name in ~/.ssh/config cannot start with `-`",
        ),
        (
            "alias-shell",
            "postgres",
            "config = \"a;touch\"",
            "`ssh.config`: a name in ~/.ssh/config has no spaces",
        ),
        (
            "alias-number",
            "postgres",
            "config = 7",
            "`ssh.config` must be text",
        ),
        (
            "jump-no-user",
            "postgres",
            "host = \"h\"\nuser = \"u\"\nauth = \"agent\"\njump = { host = \"j\", auth = \"agent\" }",
            "`ssh.jump.user` is missing",
        ),
        (
            "jump-secret",
            "postgres",
            "host = \"h\"\nuser = \"u\"\nauth = \"agent\"\njump = { host = \"j\", user = \"u\", auth = \"password\", secret = \"hunter2\" }",
            "`ssh.jump.secret` must be \"keychain\"",
        ),
        (
            "jump-text",
            "postgres",
            "host = \"h\"\nuser = \"u\"\nauth = \"agent\"\njump = \"j\"",
            "`ssh.jump` must be a table",
        ),
        (
            "jump-twice",
            "postgres",
            "host = \"h\"\nuser = \"u\"\nauth = \"agent\"\njump = { host = \"j\", user = \"u\", auth = \"agent\", jump = { host = \"k\" } }",
            "goes through one jump host",
        ),
        (
            "lite",
            "sqlite",
            "host = \"h\"\nuser = \"u\"\nauth = \"agent\"",
            "SQLite connections do not go through SSH",
        ),
    ];
    let mut text = "version = 1\n\n".to_owned();
    for (name, kind, ssh, _) in &cases {
        text.push_str(&connection(name, kind, ssh));
    }
    text.push_str(&connection(
        "fine",
        "postgres",
        "host = \"h\"\nuser = \"u\"\nauth = \"agent\"",
    ));
    fs::write(store.path(), &text).unwrap();

    let listing = store.list().unwrap();
    assert_eq!(
        listing
            .connections
            .iter()
            .map(|saved| saved.name.as_str())
            .collect::<Vec<_>>(),
        ["fine"]
    );
    assert_eq!(listing.skipped.len(), cases.len());
    for ((name, _, _, reason), skipped) in cases.iter().zip(&listing.skipped) {
        assert_eq!(skipped.kind, SkippedKind::Connection);
        assert!(
            skipped.reason.contains(reason),
            "{name}: {}",
            skipped.reason
        );
        assert!(!skipped.reason.contains("hunter2"), "{}", skipped.reason);
    }
}

#[test]
fn the_known_hosts_file_sits_beside_connections() {
    let (store, _secrets, dir) = store("known");
    assert_eq!(store.known_hosts_path(), dir.join("known_hosts"));
    assert_eq!(store.known_hosts_path().parent(), store.path().parent());
}

fn uuid(name: &str) -> String {
    let mut bytes = [0u8; 16];
    for (ix, b) in name.bytes().enumerate() {
        bytes[ix % 16] ^= b;
    }
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-4{}-8{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..32]
    )
}
