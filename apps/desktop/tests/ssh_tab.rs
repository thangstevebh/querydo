//! The SSH tab: a jump host in the fields, a name in `~/.ssh/config`, the errors of each server
//! with the button to its fields, the question about the second server's key, a copy without the
//! jump host's secret, and the tooltip of connections that share an SSH session. They need the two
//! SSH servers and the PostgreSQL of `docker/compose.yml`. Every `~/.ssh/config` is a file of the
//! test's own, which sets the keys, the agent and the known_hosts file: never the user's.

use std::path::{Path, PathBuf};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, ScrollDelta, TestAppContext, Window, point, px};
use qd_core::{ConnectionConfig, SshAuth, SshConfig, SshRoute, TlsMode};
use qd_desktop::bridge::EngineBridge;
use qd_desktop::connect::home_as_tilde;
use qd_engine::TunnelOptions;
use qd_store::{AddOptions, Prompt, SecretStore as _};
use secrecy::{ExposeSecret as _, SecretString};

#[allow(dead_code)]
mod common;

use common::*;

const PASSWORD: &str = "qd_test";
const PASSPHRASE: &str = "qd_test_passphrase";
const INNER: &str = "sshd-inner";
const INNER_PASSWORD: &str = "qd_test_inner";
#[cfg(not(target_os = "linux"))]
const KEEP_PASSPHRASE: &str = "Leave empty to keep the passphrase in the Keychain.";
#[cfg(target_os = "linux")]
const KEEP_PASSPHRASE: &str = "Leave empty to keep the passphrase in the keyring.";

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
        "{} is missing: start the SSH servers of docker/compose.yml",
        path.display()
    );
    path.canonicalize().unwrap()
}

/// `place type key`, as querydo writes a trusted key.
fn known_line(place: &str, public_key: &str) -> String {
    let text = std::fs::read_to_string(ssh_key(public_key)).unwrap();
    let key: Vec<&str> = text.split_whitespace().take(2).collect();
    format!("{place} {}\n", key.join(" "))
}

/// A known_hosts file that trusts both servers: the outer one at its port here, the inner one
/// by the name the outer one reaches it by.
fn trusting_both() -> PathBuf {
    let (host, port) = ssh_server();
    let file = empty_dir().join("known_hosts");
    let text = known_line(&format!("[{host}]:{port}"), "ssh_host_ed25519_key.pub")
        + &known_line(INNER, "ssh_host_inner_ed25519_key.pub");
    std::fs::write(&file, text).unwrap();
    file
}

/// The test's `~/.ssh/config`: `acme-db` is the outer server, `acme-inner` the inner one behind
/// it, and the rest are patterns the list leaves out.
fn ssh_config(dir: &Path, outer_port: u16) -> PathBuf {
    let (host, _) = ssh_server();
    let key = ssh_key("id_ed25519");
    let file = dir.join("ssh_config");
    std::fs::write(
        &file,
        format!(
            "Host acme-db\n  HostName {host}\n  Port {outer_port}\n  User qd\n  IdentityFile {key}\n\
             Host acme-inner\n  HostName {INNER}\n  User qd\n  ProxyJump acme-db\n  \
             IdentityFile {key}\n\
             Host *.example !nothing\n  User nobody\n\
             Host *\n  IdentityAgent none\n  UserKnownHostsFile none\n",
            key = key.display()
        ),
    )
    .unwrap();
    file
}

fn page(window: &mut Window, id: &'static str, cx: &mut App) {
    window.click(id, cx);
    window.render_frame(cx);
}

/// PostgreSQL as the SSH servers see it, without TLS.
fn fill_database(window: &mut Window, name: &str, cx: &mut App) {
    page(window, "page-general", cx);
    pick_type(window, "type-postgres", cx);
    fill(window, "field-name", name, cx);
    fill(window, "field-host", "postgres", cx);
    fill(window, "field-port", "5432", cx);
    fill(window, "field-database", "qd_test", cx);
    fill(window, "field-user", "qd", cx);
    fill(window, "field-password", PASSWORD, cx);
    page(window, "page-tls", cx);
    window.click("field-tls-mode", cx);
    window.render_frame(cx);
    window.click(("tls-mode", 0_usize), cx);
    window.render_frame(cx);
}

/// The fields of the SSH tab scroll in the test's window once the jump host's show.
fn scroll(window: &mut Window, down: f32, cx: &mut App) {
    window.scroll(
        "connection-dialog-body",
        ScrollDelta::Pixels(point(px(0.), px(-down))),
        cx,
    );
    window.render_frame(cx);
}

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

/// The inner server behind the outer one, typed in the fields.
fn through_jump() -> SshConfig {
    SshConfig {
        host: INNER.to_owned(),
        port: None,
        user: "qd".to_owned(),
        auth: SshAuth::Password,
        jump: Some(Box::new(outer(SshAuth::Key {
            path: ssh_key("id_ed25519_passphrase"),
        }))),
    }
}

async fn failure(cx: &mut TestAppContext, window: AnyWindowHandle) -> (String, Option<String>) {
    let text = message_starting(cx, window, "Could not connect: ").await;
    match text.split_once('\n') {
        Some((text, hint)) => (text.to_owned(), Some(hint.to_owned())),
        None => (text, None),
    }
}

fn value(window: &Window, id: &'static str) -> String {
    window.find(id).value().unwrap_or_default().to_owned()
}

/// The fields scrolled down to the message, which shows whole.
fn message_in_view(window: &Window) -> bool {
    let body = window.find("connection-dialog-body").bounds();
    let message = window.find("dialog-message").bounds();
    message.top() >= body.top() && message.bottom() <= body.bottom()
}

fn fix_label(window: &Window) -> Option<String> {
    window
        .try_find("fix-error")
        .and_then(|found| found.label().map(str::to_owned))
}

/// `through`: the question is about the server behind the jump host.
async fn asks_to_trust(cx: &mut TestAppContext, window: AnyWindowHandle, through: bool) {
    settle(cx, window, "the question about a new key", |window, _| {
        shows(window, "host-key-dialog") && window.try_find("host-key-through").is_some() == through
    })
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

/// What the frame under Name shows once `ssh -G` answered.
async fn settings_shown(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str) -> String {
    let mut shown = String::new();
    settle(cx, window, start, |window, _| {
        shown = window
            .try_find("ssh-name-settings")
            .and_then(|found| found.label().map(str::to_owned))
            .unwrap_or_default();
        shown.starts_with(start)
    })
    .await;
    shown
}

async fn warning_shown(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: &'static str,
) -> String {
    let mut shown = String::new();
    settle(cx, window, id, |window, _| {
        shown = window
            .try_find(id)
            .and_then(|found| found.label().map(str::to_owned))
            .unwrap_or_default();
        !shown.is_empty()
    })
    .await;
    shown
}

/// A jump host typed in the fields, its own way to log in and its own secret; the path; both keys
/// asked about in turn, the second with Through; Save keeps both secrets, and turning the jump host
/// off takes its secret away.
#[gpui_kit::test]
async fn a_jump_host_is_typed_saved_and_taken_away(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let known_hosts = empty_dir().join("known_hosts");
    let window = open_with_known_hosts(cx, &saved, known_hosts.clone());
    let key = ssh_key("id_ed25519_passphrase");
    let (ssh_host, ssh_port) = ssh_server();
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        fill_database(window, "pg", cx);
        page(window, "page-ssh", cx);
        window.click("field-ssh", cx);
        window.render_frame(cx);
        assert_eq!(window.find("ssh-way-fields").selected(), Some(true));
        fill(window, "field-ssh-host", INNER, cx);
        fill(window, "field-ssh-user", "qd", cx);
        window.click("ssh-auth-password", cx);
        window.render_frame(cx);
        fill(window, "field-ssh-password", INNER_PASSWORD, cx);
        assert!(window.try_find("field-jump-host").is_none());
        assert!(window.try_find("ssh-path").is_none());
        assert!(window.try_find("field-ssh-host-hint").is_none());
        scroll(window, 400., cx);
        window.click("field-jump", cx);
        window.render_frame(cx);
        assert_eq!(window.find("field-jump-host").focused(), Some(true));
        window.input(&ssh_host, cx);
        scroll(window, 400., cx);
        fill(window, "field-jump-port", &ssh_port.to_string(), cx);
        fill(window, "field-jump-user", "qd", cx);
        window.click("jump-auth-key", cx);
        window.render_frame(cx);
        scroll(window, 400., cx);
        fill(
            window,
            "field-jump-key-file",
            &key.display().to_string(),
            cx,
        );
        fill(window, "field-jump-passphrase", PASSPHRASE, cx);
        window.render_frame(cx);
        assert_eq!(
            label(window, "ssh-path"),
            format!("This Mac → {ssh_host} → {INNER} → postgres:5432")
        );
        assert_eq!(
            label(window, "page-ssh"),
            format!("SSH, {INNER} via {ssh_host}")
        );
        assert_eq!(
            label(window, "field-ssh-host-hint"),
            format!("As seen from {ssh_host}.")
        );
        window.click("test-connection", cx);
    });
    // The jump host first, then the server behind it, which says what it is reached through.
    asks_to_trust(cx, window, false).await;
    act(cx, window, |window, cx| window.click("trust-host", cx));
    asks_to_trust(cx, window, true).await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "host-key-through"), ssh_host);
        window.click("trust-host", cx);
    });
    let text = message_starting(cx, window, "Connected to PostgreSQL ").await;
    assert!(text.contains(&format!(" through {INNER} in ")), "{text}");
    let written = std::fs::read_to_string(&known_hosts).unwrap();
    assert_eq!(written.lines().count(), 2, "{written}");

    act(cx, window, |window, cx| window.click("save", cx));
    dialog_closed(cx, window).await;
    let list = saved.list();
    let id = list[0].id;
    assert_eq!(
        list[0].config.ssh,
        Some(SshRoute::Server(SshConfig {
            host: INNER.to_owned(),
            port: None,
            user: "qd".to_owned(),
            auth: SshAuth::Password,
            jump: Some(Box::new(SshConfig {
                host: ssh_host.clone(),
                port: Some(ssh_port),
                user: "qd".to_owned(),
                auth: SshAuth::Key { path: key.clone() },
                jump: None,
            })),
        }))
    );
    assert_eq!(
        accounts(&saved),
        [
            id.password_account(),
            id.ssh_account(),
            id.ssh_jump_account()
        ]
    );
    assert_eq!(
        secret(&saved, &id.ssh_account()).as_deref(),
        Some(INNER_PASSWORD)
    );
    assert_eq!(
        secret(&saved, &id.ssh_jump_account()).as_deref(),
        Some(PASSPHRASE)
    );

    // Edit shows both servers; empty secret fields keep what the keychain holds.
    first_row(cx, window).await;
    edit_row(cx, window, 0);
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "page-ssh"),
            format!("SSH, {INNER} via {ssh_host}")
        );
        page(window, "page-ssh", cx);
        assert_eq!(value(window, "field-ssh-host"), INNER);
        assert_eq!(window.find("field-jump").checked(), Some(true));
        assert_eq!(value(window, "field-jump-host"), ssh_host);
        assert_eq!(window.find("jump-auth-key").selected(), Some(true));
        assert_eq!(value(window, "field-jump-passphrase"), "");
        assert_eq!(
            window.find("field-jump-passphrase").placeholder(),
            Some("Unchanged")
        );
        assert_eq!(label(window, "field-jump-passphrase-hint"), KEEP_PASSPHRASE);
        page(window, "page-general", cx);
        fill(window, "field-name", "pg-inner", cx);
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    assert_eq!(saved.list()[0].name, "pg-inner");
    assert_eq!(
        secret(&saved, &id.ssh_jump_account()).as_deref(),
        Some(PASSPHRASE)
    );

    edit_row(cx, window, 0);
    act(cx, window, |window, cx| {
        page(window, "page-ssh", cx);
        scroll(window, 400., cx);
        window.click("field-jump", cx);
        window.render_frame(cx);
        assert!(window.try_find("field-jump-host").is_none());
        assert_eq!(label(window, "page-ssh"), format!("SSH, {INNER}"));
        window.click("save", cx);
    });
    failure(cx, window).await;
    act(cx, window, |window, cx| {
        window.click("save-without-testing", cx)
    });
    dialog_closed(cx, window).await;
    let list = saved.list();
    assert_eq!(
        list[0].config.ssh.as_ref().and_then(SshRoute::server),
        Some(&SshConfig {
            jump: None,
            ..through_jump()
        })
    );
    assert_eq!(accounts(&saved), [id.password_account(), id.ssh_account()]);
}

/// Through a jump host the error says which server failed, and its button opens that server's
/// fields.
#[gpui_kit::test]
async fn an_error_opens_the_fields_of_the_server_that_failed(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let (passphrase, inner) = (
        SecretString::from(PASSPHRASE),
        SecretString::from(INNER_PASSWORD),
    );
    let options = AddOptions {
        ssh_secret: Some(&inner),
        ssh_jump_secret: Some(&passphrase),
        ..AddOptions::default()
    };
    let password = SecretString::from(PASSWORD);
    saved
        .store
        .add(
            "pg",
            &postgres_by(SshRoute::Server(through_jump())),
            options,
            Some(&password),
            Prompt::Never,
        )
        .unwrap();
    let window = open_with_known_hosts(cx, &saved, trusting_both());
    first_row(cx, window).await;
    let (ssh_host, ssh_port) = ssh_server();

    edit_row(cx, window, 0);
    act(cx, window, |window, cx| {
        page(window, "page-ssh", cx);
        scroll(window, 400., cx);
        fill(window, "field-jump-port", "1", cx);
        window.click("test-connection", cx);
    });
    let (text, hint) = failure(cx, window).await;
    assert!(
        text.starts_with(&format!(
            "Could not connect: ssh: cannot reach the jump host {ssh_host}:1"
        )),
        "{text}"
    );
    assert_eq!(hint.as_deref(), Some("Check the jump host and its port."));
    act(cx, window, |window, cx| {
        assert!(message_in_view(window));
        assert_eq!(fix_label(window).as_deref(), Some("Edit Jump Host"));
        page(window, "page-general", cx);
        window.click("fix-error", cx);
        window.render_frame(cx);
        assert_eq!(window.find("page-ssh").selected(), Some(true));
        assert_eq!(window.find("field-jump-host").focused(), Some(true));
        fill(window, "field-jump-port", &ssh_port.to_string(), cx);
        scroll(window, -800., cx);
        fill(window, "field-ssh-password", "not the password", cx);
        window.click("test-connection", cx);
    });
    let (text, hint) = failure(cx, window).await;
    assert!(
        text.starts_with(&format!(
            "Could not connect: ssh: login failed for qd@{INNER}, reached through {ssh_host}"
        )),
        "{text}"
    );
    assert_eq!(
        hint.as_deref(),
        Some("The jump host is fine. The server did not accept the password.")
    );
    act(cx, window, |window, cx| {
        assert_eq!(fix_label(window).as_deref(), Some("Edit SSH Host"));
        page(window, "page-tls", cx);
        window.click("fix-error", cx);
        window.render_frame(cx);
        assert_eq!(window.find("field-ssh-password").focused(), Some(true));
        window.press(&common::key("cmd-a"), cx);
        window.input(INNER_PASSWORD, cx);
        window.click("test-connection", cx);
    });
    message_starting(cx, window, "Connected to PostgreSQL ").await;
}

/// Duplicate with a jump host: a copy whose jump host secret the keychain no longer has says so at
/// that field, and the SSH tab carries the warning dot.
#[gpui_kit::test]
async fn a_copy_says_it_lacks_the_secret_of_the_jump_host(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let (passphrase, inner) = (
        SecretString::from(PASSPHRASE),
        SecretString::from(INNER_PASSWORD),
    );
    let options = AddOptions {
        ssh_secret: Some(&inner),
        ssh_jump_secret: Some(&passphrase),
        ..AddOptions::default()
    };
    let id = saved
        .store
        .add(
            "pg",
            &postgres_by(SshRoute::Server(through_jump())),
            options,
            None,
            Prompt::Never,
        )
        .unwrap()
        .id;
    saved
        .secrets
        .delete(&id.ssh_jump_account(), Prompt::Never)
        .unwrap();
    let window = open_with_known_hosts(cx, &saved, trusting_both());
    first_row(cx, window).await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.click("menu-duplicate", cx);
    });
    settle(cx, window, "the copy's dialog", |window, _| {
        shows(window, "connection-dialog")
    })
    .await;
    act(cx, window, |window, cx| {
        assert!(window.try_find("ssh-tab-warning").is_some());
        page(window, "page-ssh", cx);
        assert_eq!(
            label(window, "field-ssh-password-hint"),
            format!("Leave empty to keep the password in the {KEYCHAIN}.")
        );
        scroll(window, 400., cx);
        assert_eq!(
            label(window, "field-jump-passphrase-hint"),
            format!(
                "The password or passphrase of the jump host of pg was not copied: it is not in \
                 the {KEYCHAIN}. Enter it here."
            )
        );
    });
}

/// A name in `~/.ssh/config`, chosen from the list or typed; the frame shows what `ssh -G` makes of
/// it, a name not in the file is not refused, Save keeps only the name, and each way of the tab
/// keeps what was typed in it.
#[gpui_kit::test]
async fn a_name_in_the_ssh_config_is_chosen_typed_and_saved(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let password = SecretString::from(PASSWORD);
    saved
        .store
        .add(
            "pg",
            &postgres_by(SshRoute::Alias("acme-db".to_owned())),
            AddOptions::default(),
            Some(&password),
            Prompt::Never,
        )
        .unwrap();
    let dir = empty_dir();
    let (ssh_host, ssh_port) = ssh_server();
    let config = ssh_config(&dir, ssh_port);
    let window = open_with_ssh_config(cx, &saved, trusting_both(), config.clone());
    first_row(cx, window).await;
    let key = home_as_tilde(&ssh_key("id_ed25519"));

    edit_row(cx, window, 0);
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "page-ssh"), "SSH, acme-db");
        page(window, "page-ssh", cx);
        assert_eq!(window.find("ssh-way-config").selected(), Some(true));
        assert_eq!(value(window, "field-ssh-name"), "acme-db");
        assert!(window.try_find("field-ssh-host").is_none());
    });
    let shown = settings_shown(cx, window, "Host ").await;
    assert_eq!(
        shown,
        format!("Host {ssh_host}:{ssh_port}, User qd, Key file {key}")
    );
    act(cx, window, |window, cx| {
        window.click("ssh-name-list", cx);
        window.render_frame(cx);
        assert_eq!(label(window, ("ssh-name-choice", 0_usize)), "acme-db");
        assert_eq!(label(window, ("ssh-name-choice", 1_usize)), "acme-inner");
        assert!(window.try_find(("ssh-name-choice", 2_usize)).is_none());
        window.click(("ssh-name-choice", 1_usize), cx);
        window.render_frame(cx);
        assert!(window.try_find("ssh-name-menu").is_none());
        assert_eq!(value(window, "field-ssh-name"), "acme-inner");
    });
    let shown = settings_shown(cx, window, &format!("Host {INNER}")).await;
    assert_eq!(
        shown,
        format!("Host {INNER}:22, User qd, Key file {key}, Through acme-db")
    );
    act(cx, window, |window, cx| {
        fill(window, "field-ssh-name", "acme-dbb", cx)
    });
    let warning = warning_shown(cx, window, "ssh-name-warning").await;
    assert_eq!(
        warning,
        "acme-dbb is not in ~/.ssh/config. SSH uses it as the host name."
    );
    act(cx, window, |window, cx| {
        fill(window, "field-ssh-name", "acme-inner", cx);
        window.click("test-connection", cx);
    });
    let text = message_starting(cx, window, "Connected to PostgreSQL ").await;
    assert!(text.contains(" through acme-inner in "), "{text}");

    // Each way keeps what was typed in it; Save keeps the way chosen.
    act(cx, window, |window, cx| {
        window.click("ssh-way-fields", cx);
        window.render_frame(cx);
        assert_eq!(window.find("field-ssh-host").focused(), Some(true));
        window.input("bastion.example.com", cx);
        window.render_frame(cx);
        assert_eq!(label(window, "page-ssh"), "SSH, bastion.example.com");
        window.click("ssh-way-config", cx);
        window.render_frame(cx);
        assert_eq!(value(window, "field-ssh-name"), "acme-inner");
        assert_eq!(label(window, "page-ssh"), "SSH, acme-inner");
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    let list = saved.list();
    assert_eq!(
        list[0].config.ssh,
        Some(SshRoute::Alias("acme-inner".to_owned()))
    );
    assert_eq!(accounts(&saved), [list[0].id.password_account()]);

    // A new connection by name, with the one secret it may need.
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        fill_database(window, "pg-new", cx);
        page(window, "page-ssh", cx);
        window.click("field-ssh", cx);
        window.render_frame(cx);
        window.click("ssh-way-config", cx);
        window.render_frame(cx);
        assert_eq!(window.find("field-ssh-name").focused(), Some(true));
        window.input("acme-db", cx);
        fill(window, "field-ssh-name-secret", "not needed by the key", cx);
        window.click("save", cx);
    });
    dialog_closed(cx, window).await;
    let new = saved
        .list()
        .into_iter()
        .find(|saved| saved.name == "pg-new")
        .expect("pg-new");
    assert_eq!(new.config.ssh, Some(SshRoute::Alias("acme-db".to_owned())));
    assert_eq!(
        secret(&saved, &new.id.ssh_account()).as_deref(),
        Some("not needed by the key")
    );

    // The file is the place to fix a server of a name: no button.
    ssh_config(&dir, 1);
    edit_row(cx, window, 0);
    act(cx, window, |window, cx| {
        assert_eq!(value(window, "field-name"), "pg");
        window.click("test-connection", cx);
    });
    let (text, hint) = failure(cx, window).await;
    assert!(text.starts_with("Could not connect: ssh: "), "{text}");
    assert_eq!(hint.as_deref(), Some("Check this server in ~/.ssh/config."));
    act(cx, window, |window, _| assert_eq!(fix_label(window), None));
}

/// No `~/.ssh/config` and no `ssh` on this computer: the tab says both, and the error's button
/// turns to the fields.
#[gpui_kit::test]
async fn without_ssh_the_error_offers_the_fields(cx: &mut TestAppContext) {
    let saved = store(&[]);
    saved
        .store
        .add(
            "pg",
            &postgres_by(SshRoute::Alias("acme-db".to_owned())),
            AddOptions::default(),
            None,
            Prompt::Never,
        )
        .unwrap();
    let dir = empty_dir();
    let options = TunnelOptions {
        config_file: Some(dir.join("no_config")),
        ssh_command: Some(dir.join("no_ssh")),
        ..TunnelOptions::default()
    };
    let window = open_with_tunnels(cx, &saved, trusting_both(), options);
    first_row(cx, window).await;
    edit_row(cx, window, 0);
    act(cx, window, |window, cx| page(window, "page-ssh", cx));
    let first = warning_shown(cx, window, "ssh-name-warning").await;
    assert!(
        first.starts_with("ssh: querydo cannot run ssh: "),
        "{first}"
    );
    let second = warning_shown(cx, window, "ssh-name-warning-2").await;
    assert_eq!(second, "No ~/.ssh/config on this Mac.");
    act(cx, window, |window, cx| {
        assert!(window.try_find("ssh-name-list").is_none());
        window.click("test-connection", cx);
    });
    let (_, hint) = failure(cx, window).await;
    assert_eq!(
        hint.as_deref(),
        Some("~/.ssh/config needs the ssh command. Enter the details instead.")
    );
    act(cx, window, |window, cx| {
        assert_eq!(fix_label(window).as_deref(), Some("Enter Details"));
        page(window, "page-general", cx);
        window.click("fix-error", cx);
        window.render_frame(cx);
        assert_eq!(window.find("page-ssh").selected(), Some(true));
        assert_eq!(window.find("ssh-way-fields").selected(), Some(true));
        assert_eq!(window.find("field-ssh-host").focused(), Some(true));
    });
}

/// Two connections in use through the same SSH server share one session, and the tooltip of each
/// mark names the other; a connection not in use is not named.
#[gpui_kit::test]
async fn connections_sharing_an_ssh_session_name_each_other(cx: &mut TestAppContext) {
    let saved = store(&[]);
    let password = SecretString::from(PASSWORD);
    let config = postgres_by(SshRoute::Server(outer(SshAuth::Password)));
    for name in ["pg-a", "pg-b", "pg-c"] {
        let options = AddOptions {
            ssh_secret: Some(&password),
            ..AddOptions::default()
        };
        saved
            .store
            .add(name, &config, options, Some(&password), Prompt::Never)
            .unwrap();
    }
    let window = open_with_known_hosts(cx, &saved, trusting_both());
    first_row(cx, window).await;
    // Closed again, the trees stay connected, and the three rows show.
    for name in ["pg-a", "pg-b"] {
        act(cx, window, |window, cx| open_node(window, &[name], cx));
        tree_shows(cx, window, &[name, "public"]).await;
        act(cx, window, |window, cx| open_node(window, &[name], cx));
    }
    let sessions = cx.read_global(|bridge: &EngineBridge, _| bridge.engine().open_ssh_sessions());
    assert_eq!(sessions, 1);
    let (ssh_host, _) = ssh_server();
    let tip = |cx: &mut TestAppContext, ix: usize| {
        act(cx, window, |window, cx| {
            window.hover(("connection-mark", ix), cx)
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        let mut tip = String::new();
        act(cx, window, |window, _| tip = label(window, "mark-tip"));
        tip
    };
    let a = tip(cx, 0);
    assert!(
        a.contains(&format!("Through {ssh_host} (SSH), shared with pg-b")),
        "{a}"
    );
    let c = tip(cx, 2);
    assert!(c.ends_with(&format!("Through {ssh_host} (SSH)")), "{c}");
}
