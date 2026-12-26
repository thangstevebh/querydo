//! SSH, TLS and SQL Server in the connection dialog and the tabs: the tabs of the dialog and their
//! summaries, the question before a new SSH server, what the dialog and the keychain keep, the way
//! out of a failure at each stage, and a run whose passphrase is not saved. They need the SSH
//! server, PostgreSQL, SQL Server and Qdrant of `docker/compose.yml`, and its test certificates.
//! Host keys go to a known_hosts file in the temp directory.

use std::path::{Path, PathBuf};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, TestAppContext, Window};
use qd_core::{ConnectionConfig, SshAuth, SshConfig, SshRoute, TlsMode};
use qd_desktop::bridge::EngineBridge;
use qd_desktop::tree::Line;
use qd_store::{AddOptions, PasswordStorage, Prompt, SavedConnection, SecretStore as _};
use secrecy::{ExposeSecret as _, SecretString};

#[allow(dead_code)]
mod common;

use common::*;

const PASSWORD: &str = "qd_test";
const PASSPHRASE: &str = "qd_test_passphrase";

/// `QD_TEST_SSH_ADDR`, else `127.0.0.1:52222`.
fn ssh_server() -> (String, u16) {
    let addr = std::env::var("QD_TEST_SSH_ADDR").unwrap_or_else(|_| "127.0.0.1:52222".into());
    let (host, port) = addr
        .rsplit_once(':')
        .expect("QD_TEST_SSH_ADDR is host:port");
    (
        host.to_owned(),
        port.parse().expect("QD_TEST_SSH_ADDR port"),
    )
}

fn ssh_key(name: &str) -> PathBuf {
    let dir = std::env::var_os("QD_TEST_SSH_KEYS")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docker/sshd/keys"));
    let path = dir.join(name);
    assert!(
        path.exists(),
        "{} is missing: start the SSH server of docker/compose.yml",
        path.display()
    );
    path.canonicalize().unwrap()
}

fn ca_file() -> PathBuf {
    let dir = std::env::var_os("QD_TEST_TLS_CERTS")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docker/tls/certs"));
    dir.join("ca.pem").canonicalize().unwrap()
}

/// `[host]:port type key`, as querydo writes a trusted key.
fn known_line(public_key: &Path) -> String {
    let (host, port) = ssh_server();
    let text = std::fs::read_to_string(public_key).unwrap();
    let key: Vec<&str> = text.split_whitespace().take(2).collect();
    format!("[{host}]:{port} {}\n", key.join(" "))
}

/// A known_hosts file that does not exist yet.
fn no_known_hosts() -> PathBuf {
    empty_dir().join("known_hosts")
}

/// A known_hosts file that already trusts the test server.
fn trusting() -> PathBuf {
    let file = no_known_hosts();
    std::fs::write(&file, known_line(&ssh_key("ssh_host_ed25519_key.pub"))).unwrap();
    file
}

fn page(window: &mut Window, id: &'static str, cx: &mut App) {
    window.click(id, cx);
    window.render_frame(cx);
}

/// The database as the SSH server sees it: the service name of `docker/compose.yml`.
fn fill_database(
    window: &mut Window,
    type_id: &'static str,
    name: &str,
    host: &str,
    port: u16,
    cx: &mut App,
) {
    page(window, "page-general", cx);
    pick_type(window, type_id, cx);
    fill(window, "field-name", name, cx);
    fill(window, "field-host", host, cx);
    fill(window, "field-port", &port.to_string(), cx);
    fill(window, "field-database", "qd_test", cx);
    fill(window, "field-user", "qd", cx);
    fill(window, "field-password", PASSWORD, cx);
}

enum Login<'a> {
    Password(&'a str),
    Key(&'a Path, &'a str),
}

fn fill_ssh(window: &mut Window, user: &str, login: Login, cx: &mut App) {
    page(window, "page-ssh", cx);
    if window.find("field-ssh").checked() != Some(true) {
        window.click("field-ssh", cx);
        window.render_frame(cx);
    }
    let (host, port) = ssh_server();
    fill(window, "field-ssh-host", &host, cx);
    fill(window, "field-ssh-port", &port.to_string(), cx);
    fill(window, "field-ssh-user", user, cx);
    match login {
        Login::Password(password) => {
            window.click("ssh-auth-password", cx);
            window.render_frame(cx);
            fill(window, "field-ssh-password", password, cx);
        }
        Login::Key(path, passphrase) => {
            window.click("ssh-auth-key", cx);
            window.render_frame(cx);
            fill(window, "field-key-file", &path.display().to_string(), cx);
            fill(window, "field-passphrase", passphrase, cx);
        }
    }
}

fn choose_mode(window: &mut Window, ix: usize, cx: &mut App) {
    page(window, "page-tls", cx);
    window.click("field-tls-mode", cx);
    window.render_frame(cx);
    window.click(("tls-mode", ix), cx);
    window.render_frame(cx);
}

/// The message of the dialog and the hint under it.
async fn failure(cx: &mut TestAppContext, window: AnyWindowHandle) -> (String, Option<String>) {
    let text = message_starting(cx, window, "Could not connect: ").await;
    match text.split_once('\n') {
        Some((text, hint)) => (text.to_owned(), Some(hint.to_owned())),
        None => (text, None),
    }
}

/// What a field of the dialog holds.
fn value(window: &Window, id: &'static str) -> String {
    window.find(id).value().unwrap_or_default().to_owned()
}

fn fix_label(window: &Window) -> Option<String> {
    window
        .try_find("fix-error")
        .and_then(|found| found.label().map(str::to_owned))
}

async fn asks_to_trust(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(
        cx,
        window,
        "the question before a new SSH server",
        |window, _| shows(window, "host-key-dialog"),
    )
    .await;
}

fn accounts(saved: &Saved) -> Vec<String> {
    let mut accounts = saved.secrets.accounts();
    accounts.sort();
    accounts
}

fn secret(saved: &Saved, account: &str) -> Option<String> {
    saved
        .secrets
        .get(account, Prompt::Never)
        .unwrap()
        .map(|secret| secret.expose_secret().to_owned())
}

fn server_of(saved: &SavedConnection) -> Option<&SshConfig> {
    saved.config.ssh.as_ref().and_then(SshRoute::server)
}

fn edit_first(cx: &mut TestAppContext, window: AnyWindowHandle) {
    edit_row(cx, window, 0);
}

fn edit_row(cx: &mut TestAppContext, window: AnyWindowHandle, ix: usize) {
    act(cx, window, |window, cx| {
        window.right_click(row(ix), cx);
        window.click("menu-edit", cx);
    });
    act(cx, window, |window, _| {
        assert!(shows(window, "connection-dialog"));
    });
}

async fn first_row(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
}

/// The summary by each tab name follows the fields; SQLite has no tabs; SQL Server offers three
/// modes and no client certificate; a mode that checks no certificate warns.
#[gpui_kit::test]
async fn the_tabs_say_what_ssh_and_tls_do(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        pick_type(window, "type-postgres", cx);
        fill(window, "field-host", "127.0.0.1", cx);
        window.render_frame(cx);
        assert_eq!(label(window, "page-general"), "General");
        assert_eq!(label(window, "page-ssh"), "SSH, Off");
        assert_eq!(label(window, "page-tls"), "TLS, Off");
        fill(window, "field-host", "db.example.com", cx);
        window.render_frame(cx);
        assert_eq!(label(window, "page-tls"), "TLS, Verify CA and host name");
        fill(window, "field-host", "localhost", cx);
        window.render_frame(cx);
        assert_eq!(label(window, "page-tls"), "TLS, Off");

        page(window, "page-ssh", cx);
        assert_eq!(window.find("field-ssh").checked(), Some(false));
        window.click("field-ssh-host", cx);
        window.render_frame(cx);
        assert_ne!(window.find("field-ssh-host").focused(), Some(true));
        window.click("field-ssh", cx);
        window.render_frame(cx);
        assert_eq!(window.find("field-ssh-host").focused(), Some(true));
        assert_eq!(value(window, "field-ssh-port"), "22");
        window.input("bastion.example.com", cx);
        window.render_frame(cx);
        assert_eq!(label(window, "page-ssh"), "SSH, bastion.example.com");
        assert!(window.try_find("field-key-file").is_some());
        window.click("ssh-auth-agent", cx);
        window.render_frame(cx);
        assert!(window.try_find("field-key-file").is_none());
        assert!(window.try_find("field-passphrase").is_none());
        window.click("ssh-auth-password", cx);
        window.render_frame(cx);
        assert!(window.try_find("field-ssh-password").is_some());

        choose_mode(window, 1, cx);
        assert_eq!(label(window, "page-tls"), "TLS, Prefer");
        assert!(shows(window, "tls-warning"));
        choose_mode(window, 4, cx);
        assert!(!shows(window, "tls-warning"));
        choose_mode(window, 1, cx);

        page(window, "page-general", cx);
        pick_type(window, "type-sqlserver", cx);
        assert_eq!(value(window, "field-port"), "1433");
        assert_eq!(
            window.find("field-database").placeholder(),
            Some("The login's default database")
        );
        assert_eq!(label(window, "page-tls"), "TLS, Require");
        page(window, "page-tls", cx);
        window.click("field-client-cert", cx);
        window.render_frame(cx);
        assert_ne!(window.find("field-client-cert").focused(), Some(true));
        window.click("field-tls-mode", cx);
        window.render_frame(cx);
        let modes: Vec<String> = (0..3_usize)
            .map(|ix| label(window, ("tls-mode", ix)))
            .collect();
        assert_eq!(modes, ["Off", "Require", "Verify CA and host name"]);
        assert!(window.try_find(("tls-mode", 3_usize)).is_none());
        window.press("escape", cx);
        window.render_frame(cx);

        page(window, "page-general", cx);
        pick_type(window, "type-sqlite", cx);
        assert!(window.try_find("page-ssh").is_none());
        assert!(window.try_find("page-tls").is_none());
    });
}

/// A new SSH server asks first, with Cancel on Enter; Trust writes the key and connects. Save keeps
/// the passphrase as `<id>:ssh`; Edit keeps it, a password replaces it, and SSH off takes it away.
#[gpui_kit::test]
async fn a_new_ssh_server_is_trusted_once_then_saved(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let known_hosts = no_known_hosts();
    let window = open_with_known_hosts(cx, &saved, known_hosts.clone());
    let key = ssh_key("id_ed25519_passphrase");
    let (ssh_host, ssh_port) = ssh_server();
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        fill_database(window, "type-postgres", "pg", "postgres", 5432, cx);
        assert_eq!(label(window, "page-tls"), "TLS, Verify CA and host name");
        fill_ssh(window, "qd", Login::Key(&key, PASSPHRASE), cx);
        page(window, "page-tls", cx);
        fill(
            window,
            "field-ca-file",
            &ca_file().display().to_string(),
            cx,
        );
        window.click("test-connection", cx);
    });
    asks_to_trust(cx, window).await;
    act(cx, window, |window, cx| {
        opens_on(window, "host-key-dialog", "cancel", &["trust-host"]);
        let fingerprint = label(window, "host-key-fingerprint");
        assert!(fingerprint.starts_with("SHA256:"), "{fingerprint}");
        window.press("enter", cx);
    });
    let (text, hint) = failure(cx, window).await;
    assert_eq!(
        text,
        "Could not connect: the SSH server's key was not trusted."
    );
    assert_eq!(hint, None);
    assert!(!known_hosts.exists(), "Cancel writes nothing");
    act(cx, window, |window, _| {
        assert!(!shows(window, "host-key-dialog"));
        assert_eq!(window.find("test-connection").focused(), Some(true));
    });

    act(cx, window, |window, cx| window.click("test-connection", cx));
    asks_to_trust(cx, window).await;
    act(cx, window, |window, cx| window.click("trust-host", cx));
    let text = message_starting(cx, window, "Connected to PostgreSQL ").await;
    assert!(text.contains(&format!(" through {ssh_host} in ")), "{text}");
    assert!(text.ends_with(", certificate verified."), "{text}");
    let written = std::fs::read_to_string(&known_hosts).unwrap();
    assert_eq!(written, known_line(&ssh_key("ssh_host_ed25519_key.pub")));

    act(cx, window, |window, cx| window.click("save", cx));
    dialog_closed(cx, window).await;
    let list = saved.list();
    let id = list[0].id;
    assert_eq!(
        list[0].config.ssh,
        Some(SshRoute::Server(SshConfig {
            host: ssh_host.clone(),
            port: Some(ssh_port),
            user: "qd".to_owned(),
            auth: SshAuth::Key { path: key.clone() },
            jump: None,
        }))
    );
    assert_eq!(list[0].config.tls.mode, Some(TlsMode::VerifyFull));
    assert_eq!(
        list[0].config.tls.ca_file.as_deref(),
        Some(ca_file().as_path())
    );
    assert_eq!(list[0].ssh_secret, PasswordStorage::Keychain);
    assert_eq!(accounts(&saved), [id.password_account(), id.ssh_account()]);
    assert_eq!(
        secret(&saved, &id.ssh_account()).as_deref(),
        Some(PASSPHRASE)
    );

    first_row(cx, window).await;
    edit_first(cx, window);
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "page-ssh"), format!("SSH, {ssh_host}"));
        page(window, "page-ssh", cx);
        assert_eq!(value(window, "field-key-file"), key.display().to_string());
        assert_eq!(value(window, "field-passphrase"), "");
        assert_eq!(
            window.find("field-passphrase").placeholder(),
            Some("Unchanged")
        );
        page(window, "page-general", cx);
        fill(window, "field-name", "pg-tunnel", cx);
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    assert_eq!(saved.list()[0].name, "pg-tunnel");
    assert_eq!(
        secret(&saved, &id.ssh_account()).as_deref(),
        Some(PASSPHRASE)
    );

    edit_first(cx, window);
    act(cx, window, |window, cx| {
        fill_ssh(window, "qd", Login::Password(PASSWORD), cx);
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    let list = saved.list();
    assert_eq!(
        server_of(&list[0]).map(|server| &server.auth),
        Some(&SshAuth::Password)
    );
    assert_eq!(secret(&saved, &id.ssh_account()).as_deref(), Some(PASSWORD));

    edit_first(cx, window);
    act(cx, window, |window, cx| {
        page(window, "page-ssh", cx);
        window.click("field-ssh", cx);
        window.render_frame(cx);
        assert_eq!(label(window, "page-ssh"), "SSH, Off");
        window.click("save", cx);
    });
    failure(cx, window).await;
    act(cx, window, |window, cx| {
        window.click("save-without-testing", cx)
    });
    dialog_closed(cx, window).await;
    let list = saved.list();
    assert_eq!(list[0].config.ssh, None);
    assert_eq!(list[0].ssh_secret, PasswordStorage::None);
    assert_eq!(accounts(&saved), [id.password_account()]);
}

#[cfg(not(target_os = "linux"))]
const KEEP_PASSWORD: &str = "Leave empty to keep the password in the Keychain.";
#[cfg(not(target_os = "linux"))]
const NEW_PASSWORD: &str = "Saved in the macOS Keychain.";
#[cfg(not(target_os = "linux"))]
const KEEP_PASSPHRASE: &str = "Leave empty to keep the passphrase in the Keychain.";
#[cfg(not(target_os = "linux"))]
const NEW_PASSPHRASE: &str = "Saved in the macOS Keychain. Leave empty if the key has none.";
#[cfg(target_os = "linux")]
const KEEP_PASSWORD: &str = "Leave empty to keep the password in the keyring.";
#[cfg(target_os = "linux")]
const NEW_PASSWORD: &str = "Saved in the keyring.";
#[cfg(target_os = "linux")]
const KEEP_PASSPHRASE: &str = "Leave empty to keep the passphrase in the keyring.";
#[cfg(target_os = "linux")]
const NEW_PASSPHRASE: &str = "Saved in the keyring. Leave empty if the key has none.";

/// The hint under a secret's field and the field's placeholder.
fn secret_field(window: &Window, field: &'static str, hint: &'static str) -> (String, String) {
    (
        label(window, hint),
        window
            .find(field)
            .placeholder()
            .unwrap_or_default()
            .to_owned(),
    )
}

async fn cancel(cx: &mut TestAppContext, window: AnyWindowHandle) {
    act(cx, window, |window, cx| {
        window.within("connection-dialog").click("cancel", cx)
    });
    dialog_closed(cx, window).await;
}

/// Edit offers to keep a saved password or SSH secret only while the keychain holds it: an item
/// deleted outside querydo leaves the field as on a new connection. No server is reached.
#[gpui_kit::test]
async fn edit_keeps_only_the_secrets_the_keychain_holds(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let (mut config, _) = ConnectionConfig::from_url("postgres://qd@db.example.com/shop").unwrap();
    let ssh = |auth| {
        SshRoute::Server(SshConfig {
            host: "ssh.example.com".to_owned(),
            port: None,
            user: "qd".to_owned(),
            auth,
            jump: None,
        })
    };
    let secret = SecretString::from("not-a-real-secret".to_owned());
    let options = AddOptions {
        ssh_secret: Some(&secret),
        ..AddOptions::default()
    };
    config.ssh = Some(ssh(SshAuth::Key {
        path: PathBuf::from("/keys/id_ed25519"),
    }));
    let key = saved
        .store
        .add("a-key", &config, options, Some(&secret), Prompt::Never)
        .unwrap();
    config.ssh = Some(ssh(SshAuth::Password));
    let password = saved
        .store
        .add("b-password", &config, options, None, Prompt::Never)
        .unwrap();
    assert_eq!(accounts(&saved).len(), 3);
    let window = open(cx, &saved);
    first_row(cx, window).await;

    edit_row(cx, window, 0);
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert_eq!(
            secret_field(window, "field-password", "field-password-hint"),
            (KEEP_PASSWORD.to_owned(), "Unchanged".to_owned())
        );
        page(window, "page-ssh", cx);
        assert_eq!(
            secret_field(window, "field-passphrase", "field-passphrase-hint"),
            (KEEP_PASSPHRASE.to_owned(), "Unchanged".to_owned())
        );
    });
    cancel(cx, window).await;

    saved
        .secrets
        .delete(&key.id.password_account(), Prompt::Never)
        .unwrap();
    edit_row(cx, window, 0);
    settle(cx, window, "the keychain's answer", |window, _| {
        label(window, "field-password-hint") == NEW_PASSWORD
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(
            secret_field(window, "field-password", "field-password-hint"),
            (NEW_PASSWORD.to_owned(), String::new())
        );
        page(window, "page-ssh", cx);
        assert_eq!(
            secret_field(window, "field-passphrase", "field-passphrase-hint"),
            (KEEP_PASSPHRASE.to_owned(), "Unchanged".to_owned()),
            "the passphrase is still there"
        );
    });
    cancel(cx, window).await;

    saved
        .secrets
        .delete(&key.id.ssh_account(), Prompt::Never)
        .unwrap();
    edit_row(cx, window, 0);
    act(cx, window, |window, cx| page(window, "page-ssh", cx));
    settle(cx, window, "the keychain's answer", |window, _| {
        label(window, "field-passphrase-hint") == NEW_PASSPHRASE
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(
            secret_field(window, "field-passphrase", "field-passphrase-hint"),
            (NEW_PASSPHRASE.to_owned(), String::new())
        );
    });
    cancel(cx, window).await;

    edit_row(cx, window, 1);
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert_eq!(
            secret_field(window, "field-password", "field-password-hint"),
            (NEW_PASSWORD.to_owned(), String::new()),
            "saved without a password"
        );
        page(window, "page-ssh", cx);
        assert_eq!(
            secret_field(window, "field-ssh-password", "field-ssh-password-hint"),
            (KEEP_PASSWORD.to_owned(), "Unchanged".to_owned())
        );
    });
    cancel(cx, window).await;

    saved
        .secrets
        .delete(&password.id.ssh_account(), Prompt::Never)
        .unwrap();
    edit_row(cx, window, 1);
    act(cx, window, |window, cx| page(window, "page-ssh", cx));
    settle(cx, window, "the keychain's answer", |window, _| {
        label(window, "field-ssh-password-hint") == NEW_PASSWORD
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(
            secret_field(window, "field-ssh-password", "field-ssh-password-hint"),
            (NEW_PASSWORD.to_owned(), String::new())
        );
    });
    cancel(cx, window).await;
    assert!(accounts(&saved).is_empty(), "Cancel saves nothing");
}

/// A failure says which stage failed, and its button opens the tab and the field to fix.
#[gpui_kit::test]
async fn each_stage_of_a_failure_has_its_way_out(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let window = open_with_known_hosts(cx, &saved, trusting());
    let key = ssh_key("id_ed25519_passphrase");
    let (ssh_host, _) = ssh_server();

    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        fill_database(window, "type-postgres", "pg", "postgres", 5432, cx);
        fill_ssh(window, "qd", Login::Key(&key, PASSPHRASE), cx);
        fill(window, "field-ssh-port", "1", cx);
        choose_mode(window, 0, cx);
        page(window, "page-general", cx);
        window.click("test-connection", cx);
    });
    let (text, hint) = failure(cx, window).await;
    assert!(text.starts_with("Could not connect: ssh: "), "{text}");
    assert_eq!(hint.as_deref(), Some("Check the SSH host and port."));
    act(cx, window, |window, cx| {
        assert_eq!(fix_label(window).as_deref(), Some("Open SSH Tab"));
        window.click("fix-error", cx);
        window.render_frame(cx);
        assert_eq!(window.find("page-ssh").selected(), Some(true));
        assert_eq!(window.find("field-ssh-host").focused(), Some(true));
        fill(window, "field-ssh-port", &ssh_server().1.to_string(), cx);
        fill(window, "field-passphrase", "not the passphrase", cx);
        page(window, "page-general", cx);
        window.click("test-connection", cx);
    });
    let (text, hint) = failure(cx, window).await;
    assert_eq!(
        text,
        format!(
            "Could not connect: ssh: cannot open the key {}: the passphrase is wrong.",
            key.display()
        )
    );
    assert_eq!(
        hint.as_deref(),
        Some("Type the passphrase of the key again.")
    );
    act(cx, window, |window, cx| {
        assert_eq!(fix_label(window).as_deref(), Some("Open SSH Tab"));
        window.click("fix-error", cx);
        window.render_frame(cx);
        assert_eq!(window.find("field-passphrase").focused(), Some(true));
        fill(window, "field-passphrase", PASSPHRASE, cx);
        page(window, "page-general", cx);
        fill(window, "field-port", "5433", cx);
        window.click("test-connection", cx);
    });
    let (text, hint) = failure(cx, window).await;
    assert!(text.contains("postgres:5433"), "{text}");
    assert_eq!(
        hint,
        Some(format!(
            "Check the database host and port as seen from {ssh_host}."
        ))
    );
    act(cx, window, |window, cx| {
        assert_eq!(fix_label(window).as_deref(), Some("Open General Tab"));
        page(window, "page-ssh", cx);
        window.click("fix-error", cx);
        window.render_frame(cx);
        assert_eq!(window.find("page-general").selected(), Some(true));
        assert_eq!(window.find("field-host").focused(), Some(true));
        fill(window, "field-port", "5432", cx);
        fill_ssh(window, "qd_noforward", Login::Password(PASSWORD), cx);
        window.click("test-connection", cx);
    });
    let (text, hint) = failure(cx, window).await;
    assert!(text.contains("refused to forward"), "{text}");
    assert_eq!(
        hint.as_deref(),
        Some("The SSH server may not allow port forwarding (AllowTcpForwarding).")
    );
    act(cx, window, |window, _| assert_eq!(fix_label(window), None));

    act(cx, window, |window, cx| {
        fill_ssh(window, "qd", Login::Password("not the password"), cx);
        window.click("test-connection", cx);
    });
    let (text, hint) = failure(cx, window).await;
    assert!(text.contains("login failed for qd@"), "{text}");
    assert_eq!(
        hint.as_deref(),
        Some("The server did not accept the password.")
    );
    act(cx, window, |window, cx| {
        assert_eq!(fix_label(window).as_deref(), Some("Open SSH Tab"));
        page(window, "page-general", cx);
        window.click("fix-error", cx);
        window.render_frame(cx);
        assert_eq!(window.find("field-ssh-password").focused(), Some(true));
    });
}

/// A key that is not the saved one stops the connection, names the line, and asks nothing.
#[gpui_kit::test]
async fn a_changed_host_key_stops_the_connection(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let known_hosts = no_known_hosts();
    std::fs::write(&known_hosts, known_line(&ssh_key("id_ed25519.pub"))).unwrap();
    let window = open_with_known_hosts(cx, &saved, known_hosts.clone());
    let (ssh_host, ssh_port) = ssh_server();
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        fill_database(window, "type-postgres", "pg", "postgres", 5432, cx);
        fill_ssh(window, "qd", Login::Password(PASSWORD), cx);
        choose_mode(window, 0, cx);
        window.click("test-connection", cx);
    });
    let (text, hint) = failure(cx, window).await;
    assert_eq!(
        text,
        format!(
            "Could not connect: ssh: the key of {ssh_host}:{ssh_port} changed. The saved key is \
             on line 1 of {}.",
            known_hosts.display()
        )
    );
    assert_eq!(
        hint.as_deref(),
        Some(
            "Someone may be intercepting the connection, or the server was reinstalled. Ask the \
             server's admin. If the new key is expected, delete line 1 and connect again."
        )
    );
    act(cx, window, |window, _| {
        assert_eq!(fix_label(window), None);
        assert!(!shows(window, "host-key-dialog"));
    });
    assert_eq!(
        std::fs::read_to_string(&known_hosts).unwrap(),
        known_line(&ssh_key("id_ed25519.pub"))
    );
}

/// A run asks before a new SSH server; a passphrase that is not saved leaves Edit Connection… in
/// Messages, which opens the SSH tab at Passphrase. Messages and the mark's tooltip name the SSH
/// server.
#[gpui_kit::test]
async fn a_run_without_the_passphrase_opens_the_ssh_tab(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let key = ssh_key("id_ed25519_passphrase");
    let (ssh_host, ssh_port) = ssh_server();
    let (mut config, _) =
        ConnectionConfig::from_url("postgres://qd@postgres:5432/qd_test").unwrap();
    config.ssh = Some(SshRoute::Server(SshConfig {
        host: ssh_host.clone(),
        port: Some(ssh_port),
        user: "qd".to_owned(),
        auth: SshAuth::Key { path: key.clone() },
        jump: None,
    }));
    config.tls.mode = Some(TlsMode::Disable);
    let password = SecretString::from(PASSWORD);
    saved
        .store
        .add(
            "pg",
            &config,
            AddOptions::default(),
            Some(&password),
            Prompt::Never,
        )
        .unwrap();
    let known_hosts = no_known_hosts();
    let window = open_with_known_hosts(cx, &saved, known_hosts.clone());
    first_row(cx, window).await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, "select 1 as one;", cx);
        keys(window, &["cmd-enter"], cx);
    });
    asks_to_trust(cx, window).await;
    act(cx, window, |window, cx| {
        opens_on(window, "host-key-dialog", "cancel", &["trust-host"]);
        window.click("trust-host", cx);
    });
    let notice = label_starting(cx, window, "messages-notice", "Could not connect: ").await;
    assert_eq!(
        notice,
        format!(
            "Could not connect: ssh: the key {} needs a passphrase, and none is saved for pg.",
            key.display()
        )
    );
    assert!(known_hosts.exists());
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "edit-connection"), "Edit Connection…");
        window.click("edit-connection", cx);
    });
    act(cx, window, |window, cx| {
        assert!(shows(window, "connection-dialog"));
        assert_eq!(window.find("page-ssh").selected(), Some(true));
        assert_eq!(window.find("field-passphrase").focused(), Some(true));
        window.input(PASSPHRASE, cx);
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    let id = saved.list()[0].id;
    assert_eq!(
        secret(&saved, &id.ssh_account()).as_deref(),
        Some(PASSPHRASE)
    );

    act(cx, window, |window, cx| keys(window, &["cmd-enter"], cx));
    run_ended(cx, window).await;
    let lines = act_lines(cx, window);
    assert!(
        lines
            .iter()
            .any(|line| line == &format!("Connected to pg through {ssh_host}.")),
        "{lines:#?}"
    );
    act(cx, window, |window, cx| {
        window.hover(("connection-mark", 0_usize), cx)
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    act(cx, window, |window, _| {
        let tip = label(window, "mark-tip");
        assert!(
            tip.ends_with(&format!("\nThrough {ssh_host} (SSH)")),
            "{tip}"
        );
    });
}

fn act_lines(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    let mut lines = Vec::new();
    act(cx, window, |window, cx| {
        if window.try_find("messages-tab").is_some() && !shows(window, "messages") {
            window.click("messages-tab", cx);
            window.render_frame(cx);
        }
        lines = message_lines(window);
    });
    lines
}

/// TLS failures with PostgreSQL at 127.0.0.1, whose certificate is for localhost: the name check
/// fails and Use Verify CA connects; without the CA file the button chooses it.
#[gpui_kit::test]
async fn tls_failures_offer_verify_ca_and_the_ca_file(cx: &mut TestAppContext) {
    let (config, _) = ConnectionConfig::from_url(&postgres_url()).unwrap();
    let host = config.host.unwrap();
    let port = config.port.unwrap();
    let window = open(cx, &store(&[]));
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        fill_database(window, "type-postgres", "pg", &host, port, cx);
        choose_mode(window, 4, cx);
        fill(
            window,
            "field-ca-file",
            &ca_file().display().to_string(),
            cx,
        );
        page(window, "page-general", cx);
        window.click("test-connection", cx);
    });
    let (text, hint) = failure(cx, window).await;
    assert!(text.starts_with("Could not connect: TLS: "), "{text}");
    assert_eq!(
        hint.as_deref(),
        Some("Use localhost as Host, or choose Verify CA to skip the name check.")
    );
    act(cx, window, |window, cx| {
        assert_eq!(fix_label(window).as_deref(), Some("Use Verify CA"));
        window.click("fix-error", cx);
    });
    let text = message_starting(cx, window, "Connected to PostgreSQL ").await;
    assert!(text.ends_with(", certificate verified."), "{text}");
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "page-tls"), "TLS, Verify CA");
        choose_mode(window, 2, cx);
        assert!(shows(window, "tls-warning"));
        window.click("test-connection", cx);
    });
    let text = message_starting(cx, window, "Connected to PostgreSQL ").await;
    assert!(text.ends_with(", certificate not checked."), "{text}");

    act(cx, window, |window, cx| {
        page(window, "page-general", cx);
        fill(window, "field-host", "localhost", cx);
        choose_mode(window, 4, cx);
        fill(window, "field-ca-file", "", cx);
        window.click("test-connection", cx);
    });
    let (text, hint) = failure(cx, window).await;
    assert!(text.starts_with("Could not connect: TLS: "), "{text}");
    let system = if cfg!(target_os = "linux") {
        "The system"
    } else {
        "macOS"
    };
    assert_eq!(
        hint,
        Some(format!(
            "{system} does not trust the CA that signed the server's certificate. Choose the CA \
             file from the server's provider."
        ))
    );
    act(cx, window, |window, _| {
        assert_eq!(fix_label(window).as_deref(), Some("Choose CA File…"));
    });
}

/// SQL Server through SSH with a password, its certificate checked by the test CA: saved with
/// both secrets, and its tree opens through the tunnel.
#[gpui_kit::test]
async fn sql_server_through_ssh_saves_and_opens_its_tree(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let window = open_with_known_hosts(cx, &saved, trusting());
    let (ssh_host, _) = ssh_server();
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        fill_database(window, "type-sqlserver", "mssql", "sqlserver", 1433, cx);
        fill_ssh(window, "qd", Login::Password(PASSWORD), cx);
        page(window, "page-tls", cx);
        assert_eq!(label(window, "page-tls"), "TLS, Verify CA and host name");
        fill(
            window,
            "field-ca-file",
            &ca_file().display().to_string(),
            cx,
        );
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    let list = saved.list();
    let id = list[0].id;
    assert_eq!(list[0].config.kind, qd_core::DbKind::SqlServer);
    assert_eq!(list[0].config.tls.mode, Some(TlsMode::VerifyFull));
    assert_eq!(accounts(&saved), [id.password_account(), id.ssh_account()]);

    first_row(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(window.find(row(0)).description(), Some("SQL Server"));
        let toggle = ("tree-toggle", 0_usize);
        window.click(toggle, cx);
        window.render_frame(cx);
    });
    let mut tree = Vec::new();
    settle(cx, window, "dbo in the tree", |window, cx| {
        tree = node_names(window, cx);
        tree.iter()
            .any(|name| name == "dbo" || name.starts_with("error: "))
    })
    .await;
    assert!(tree.iter().any(|name| name == "dbo"), "{tree:#?}");
    act(cx, window, |window, cx| {
        window.hover(("connection-mark", 0_usize), cx)
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    act(cx, window, |window, _| {
        let tip = label(window, "mark-tip");
        assert!(
            tip.ends_with(&format!("\nThrough {ssh_host} (SSH)")),
            "{tip}"
        );
    });
}

/// The tab and the tree reach a new SSH server at once. One question answers both, and the key is
/// written once.
#[gpui_kit::test]
async fn one_question_answers_the_tab_and_the_tree(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let (ssh_host, ssh_port) = ssh_server();
    let (mut config, _) =
        ConnectionConfig::from_url("postgres://qd@postgres:5432/qd_test").unwrap();
    config.ssh = Some(SshRoute::Server(SshConfig {
        host: ssh_host,
        port: Some(ssh_port),
        user: "qd".to_owned(),
        auth: SshAuth::Password,
        jump: None,
    }));
    config.tls.mode = Some(TlsMode::Disable);
    let password = SecretString::from(PASSWORD);
    let options = AddOptions {
        ssh_secret: Some(&password),
        ..AddOptions::default()
    };
    saved
        .store
        .add("pg", &config, options, Some(&password), Prompt::Never)
        .unwrap();
    let known_hosts = no_known_hosts();
    let window = open_with_known_hosts(cx, &saved, known_hosts.clone());
    first_row(cx, window).await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        type_text(window, "select 1 as one;", cx);
        keys(window, &["cmd-enter"], cx);
        window.click(("tree-toggle", 0_usize), cx);
    });
    asks_to_trust(cx, window).await;
    pause(cx).await;
    act(cx, window, |window, cx| window.click("trust-host", cx));
    run_ended(cx, window).await;
    let mut tree = Vec::new();
    settle(cx, window, "public in the tree", |window, cx| {
        tree = node_names(window, cx);
        tree.iter().any(|name| name == "public")
    })
    .await;
    pause(cx).await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "host-key-dialog"), "asked once");
        assert_eq!(label(window, "result-rows"), "1 row");
    });
    assert_eq!(
        std::fs::read_to_string(&known_hosts).unwrap(),
        known_line(&ssh_key("ssh_host_ed25519_key.pub"))
    );
}

fn node_names(window: &Window, cx: &App) -> Vec<String> {
    main_window(window, cx)
        .read(cx)
        .sidebar()
        .read(cx)
        .rows()
        .iter()
        .filter_map(|row| match &row.line {
            Line::Node { name, .. } => Some(name.to_string()),
            Line::Error { text, .. } => Some(format!("error: {text}")),
            _ => None,
        })
        .collect()
}

/// PostgreSQL as the SSH servers see it, reached by `route`.
fn postgres_by(route: SshRoute) -> ConnectionConfig {
    let (mut config, _) =
        ConnectionConfig::from_url("postgres://qd@postgres:5432/qd_test").unwrap();
    config.tls.mode = Some(TlsMode::Disable);
    config.ssh = Some(route);
    config
}

fn outer(auth: SshAuth) -> SshConfig {
    let (host, port) = ssh_server();
    SshConfig {
        host,
        port: Some(port),
        user: "qd".to_owned(),
        auth,
        jump: None,
    }
}

/// Databases share an SSH session, whose login is over: Test Connection logs in again, so a wrong
/// password shows.
#[gpui_kit::test]
async fn test_connection_logs_in_to_ssh_again(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let config = postgres_by(SshRoute::Server(outer(SshAuth::Password)));
    let password = SecretString::from(PASSWORD);
    let options = AddOptions {
        ssh_secret: Some(&password),
        ..AddOptions::default()
    };
    saved
        .store
        .add("pg", &config, options, Some(&password), Prompt::Never)
        .unwrap();
    let window = open_with_known_hosts(cx, &saved, trusting());
    first_row(cx, window).await;
    act(cx, window, |window, cx| open_node(window, &["pg"], cx));
    tree_shows(cx, window, &["pg", "public"]).await;
    let sessions = |cx: &mut TestAppContext| {
        cx.read_global(|bridge: &EngineBridge, _| bridge.engine().open_ssh_sessions())
    };
    assert_eq!(sessions(cx), 1);

    edit_first(cx, window);
    act(cx, window, |window, cx| {
        page(window, "page-ssh", cx);
        fill(window, "field-ssh-password", "not the password", cx);
        window.click("test-connection", cx);
    });
    let (text, _) = failure(cx, window).await;
    assert!(
        text.starts_with("Could not connect: ssh: login failed for qd@"),
        "{text}"
    );
    act(cx, window, |window, cx| {
        fill(window, "field-ssh-password", PASSWORD, cx);
        window.click("test-connection", cx);
    });
    message_starting(cx, window, "Connected to PostgreSQL ").await;
    assert_eq!(sessions(cx), 1, "the session of the tree is still open");
}

fn fill_vectors(window: &mut Window, host: &str, port: u16, api_key: &str, cx: &mut App) {
    page(window, "page-general", cx);
    pick_type(window, "type-qdrant", cx);
    fill(window, "field-name", "vectors", cx);
    fill(window, "field-host", host, cx);
    fill(window, "field-port", &port.to_string(), cx);
    fill(window, "field-password", api_key, cx);
}

/// What Qdrant answers a wrong port, key or TLS mode, and the button that puts it right.
#[gpui_kit::test]
async fn qdrant_failures_say_what_to_change(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    let ca = ca_file().display().to_string();
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        fill_vectors(window, "localhost", 56333, PASSWORD, cx);
        assert_eq!(label(window, "page-tls"), "TLS, Off");
        window.click("test-connection", cx);
    });
    assert_eq!(
        failure(cx, window).await,
        (
            "Could not connect: the server does not speak plain HTTP on this port. It may need TLS."
                .to_owned(),
            None
        )
    );
    act(cx, window, |window, cx| {
        assert_eq!(fix_label(window).as_deref(), Some("Open TLS Tab"));
        window.click("fix-error", cx);
        window.render_frame(cx);
        choose_mode(window, 3, cx);
        fill(window, "field-ca-file", &ca, cx);
        window.click("test-connection", cx);
    });
    let text = message_starting(cx, window, "Connected to Qdrant 1.").await;
    assert!(
        text.ends_with(" ms. TLS 1.3, certificate verified."),
        "{text}"
    );

    act(cx, window, |window, cx| {
        fill_vectors(window, "localhost", 56334, PASSWORD, cx);
        window.click("test-connection", cx);
    });
    assert_eq!(
        failure(cx, window).await,
        (
            "Could not connect: 56334 is the gRPC port of Qdrant. querydo uses the HTTP port, \
             usually 6333."
                .to_owned(),
            None
        )
    );
    act(cx, window, |window, cx| {
        assert_eq!(fix_label(window).as_deref(), Some("Use 6333"));
        window.click("fix-error", cx);
        window.render_frame(cx);
        assert_eq!(value(window, "field-port"), "6333");
    });
    settle(cx, window, "the test on 6333", |window, _| {
        window.try_find("dialog-message").is_some_and(|found| {
            let text = found.label().unwrap_or_default();
            text.starts_with("Could not connect: ") && !text.contains("gRPC")
        })
    })
    .await;

    act(cx, window, |window, cx| {
        fill_vectors(window, "localhost", 56333, "wrong", cx);
        window.click("test-connection", cx);
    });
    assert_eq!(
        failure(cx, window).await,
        (
            "Could not connect: Qdrant did not accept the API key.".to_owned(),
            None
        )
    );
    act(cx, window, |window, _| assert_eq!(fix_label(window), None));
}

/// The API key, the certificate and SSH together: saved, then its collections list through the
/// tunnel.
#[gpui_kit::test]
async fn qdrant_through_ssh_saves_and_lists_its_collections(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let window = open_with_known_hosts(cx, &saved, trusting());
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        fill_vectors(window, "qdrant", 6333, PASSWORD, cx);
        fill_ssh(window, "qd", Login::Password(PASSWORD), cx);
        page(window, "page-tls", cx);
        assert_eq!(label(window, "page-tls"), "TLS, Verify CA and host name");
        fill(
            window,
            "field-ca-file",
            &ca_file().display().to_string(),
            cx,
        );
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    let list = saved.list();
    let id = list[0].id;
    assert_eq!(list[0].config.kind, qd_core::Database::Qdrant);
    assert_eq!(accounts(&saved), [id.password_account(), id.ssh_account()]);

    first_row(cx, window).await;
    act(cx, window, |window, cx| {
        window.click(("tree-toggle", 0_usize), cx);
        window.render_frame(cx);
    });
    let mut below = None;
    settle(cx, window, "the collections", |window, cx| {
        below = tree_rows(window, cx).get(1).map(|row| row.line.clone());
        below
            .as_ref()
            .is_some_and(|line| !matches!(line, Line::Wait(_)))
    })
    .await;
    // Whatever collections the test server holds, it answered.
    assert!(
        matches!(below, Some(Line::Node { .. } | Line::Nothing(_))),
        "{below:?}"
    );
}

fn fill_documents(window: &mut Window, host: &str, port: u16, password: &str, cx: &mut App) {
    page(window, "page-general", cx);
    pick_type(window, "type-mongodb", cx);
    fill(window, "field-name", "documents", cx);
    fill(window, "field-host", host, cx);
    fill(window, "field-port", &port.to_string(), cx);
    fill(window, "field-user", "qd", cx);
    fill(window, "field-password", password, cx);
}

/// What MongoDB answers a connection without TLS, a wrong password and a login database that does
/// not have the user, and the button that puts it right.
#[gpui_kit::test]
async fn mongodb_failures_say_what_to_change(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    let ca = ca_file().display().to_string();
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        fill_documents(window, "localhost", 57017, PASSWORD, cx);
        assert_eq!(label(window, "page-tls"), "TLS, Off");
        window.click("test-connection", cx);
    });
    assert_eq!(
        failure(cx, window).await,
        (
            "Could not connect: the server closed the connection. It may need TLS.".to_owned(),
            None
        )
    );
    act(cx, window, |window, cx| {
        assert_eq!(fix_label(window).as_deref(), Some("Open TLS Tab"));
        window.click("fix-error", cx);
        window.render_frame(cx);
        choose_mode(window, 3, cx);
        fill(window, "field-ca-file", &ca, cx);
        window.click("test-connection", cx);
    });
    let text = message_starting(cx, window, "Connected to MongoDB 9.").await;
    assert!(
        text.ends_with(" ms. TLS 1.3, certificate verified."),
        "{text}"
    );

    for (password, login_database) in [("wrong", ""), (PASSWORD, "qd_test")] {
        act(cx, window, |window, cx| {
            page(window, "page-general", cx);
            fill(window, "field-password", password, cx);
            fill(window, "field-login-database", login_database, cx);
            window.click("test-connection", cx);
        });
        let other = if login_database.is_empty() {
            "admin"
        } else {
            login_database
        };
        assert_eq!(
            failure(cx, window).await,
            (
                format!(
                    "Could not connect: the server did not accept this user and password. The \
                     user may have been created in a database other than {other}."
                ),
                None
            )
        );
        act(cx, window, |window, _| {
            assert_eq!(fix_label(window).as_deref(), Some("Edit Login Database"));
        });
    }
}

/// The password, the certificate and SSH together: saved, then the databases and a collection of
/// the server list through the tunnel, to the address the replica set gives inside.
#[gpui_kit::test]
async fn mongodb_through_ssh_saves_and_lists_its_databases(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let window = open_with_known_hosts(cx, &saved, trusting());
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        fill_documents(window, "mongodb", 27017, PASSWORD, cx);
        fill_ssh(window, "qd", Login::Password(PASSWORD), cx);
        page(window, "page-tls", cx);
        assert_eq!(label(window, "page-tls"), "TLS, Verify CA and host name");
        fill(
            window,
            "field-ca-file",
            &ca_file().display().to_string(),
            cx,
        );
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    let list = saved.list();
    let id = list[0].id;
    assert_eq!(list[0].config.kind, qd_core::Database::MongoDb);
    assert_eq!(accounts(&saved), [id.password_account(), id.ssh_account()]);

    first_row(cx, window).await;
    act(cx, window, |window, cx| {
        window.click(("tree-toggle", 0_usize), cx);
        window.render_frame(cx);
    });
    // The server always has these, after whatever else it holds.
    settle(cx, window, "the databases", |window, cx| {
        node_names(window, cx).ends_with(&["admin", "config", "local"].map(str::to_owned))
    })
    .await;
}
