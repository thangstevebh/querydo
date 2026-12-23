//! A name in `~/.ssh/config` as the way to the database. Every test writes a file of its own and
//! sets the keys, the agent and the known_hosts files in it: never those of the user.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use qd_core::{Error, SshHop, SshRoute, SshSecret, SshStage};
use qd_tunnel::testing::{self, Agent, INNER, TempDir};
use qd_tunnel::{KnownHosts, Route, SshSecrets, SshSession, TunnelOptions};
use secrecy::SecretString;
use tokio::process::Command;

struct Setup {
    dir: TempDir,
    known: KnownHosts,
    options: TunnelOptions,
}

impl Setup {
    /// `hosts` goes first: OpenSSH keeps the first value it finds.
    fn new(hosts: &str) -> Self {
        let dir = TempDir::new("config");
        let known = testing::known_hosts_of_both(dir.path());
        let file = dir.path().join("config");
        let text = format!(
            "{hosts}\nHost *\n  IdentityFile none\n  IdentityAgent none\n  UserKnownHostsFile {}\n",
            dir.path().join("user_known_hosts").display()
        );
        std::fs::write(&file, text).expect("config");
        let options = TunnelOptions {
            config_file: Some(file),
            ..TunnelOptions::default()
        };
        Self {
            dir,
            known,
            options,
        }
    }

    async fn route(&self, name: &str) -> Result<Route, Error> {
        Route::resolve(&SshRoute::Alias(name.into()), &self.options).await
    }

    async fn open(&self, name: &str, secret: Option<&str>) -> Result<SshSession, Error> {
        let secret = secret.map(SecretString::from);
        let secrets = SshSecrets {
            server: secret.as_ref(),
            jump: None,
        };
        let route = self.route(name).await?;
        SshSession::open(&route, secrets, &self.known, &self.options).await
    }
}

/// `Host` lines for the first server as `name`, with `more` in them.
fn outer(name: &str, more: &str) -> String {
    let (host, port) = testing::server();
    format!("Host {name}\n  HostName {host}\n  Port {port}\n  User qd\n  {more}\n")
}

fn inner(name: &str, more: &str) -> String {
    format!("Host {name}\n  HostName {INNER}\n  User qd\n  {more}\n")
}

fn identity(name: &str) -> String {
    format!("IdentityFile {}", testing::key(name).display())
}

async fn assert_forwards(session: &SshSession) {
    let tunnel = session.forward(&testing::postgres()).expect("forward");
    assert_eq!(
        testing::ask_postgres(tunnel.local_addr())
            .await
            .expect("through"),
        b'S'
    );
}

fn ssh_error(error: Error) -> (SshStage, SshHop, String) {
    match error {
        Error::Ssh {
            stage,
            hop,
            message,
        } => (stage, hop, message),
        other => panic!("expected an SSH error, got {other:?}"),
    }
}

fn config_error(error: Error) -> String {
    let (stage, _, message) = ssh_error(error);
    assert_eq!(stage, SshStage::Config, "{message}");
    message
}

fn auth_error(error: Error, hop: SshHop) -> String {
    let (stage, at, message) = ssh_error(error);
    assert_eq!((stage, at), (SshStage::Auth, hop), "{message}");
    message
}

#[tokio::test(flavor = "multi_thread")]
async fn the_name_gives_the_host_the_user_and_the_key() {
    let setup = Setup::new(&outer("acme-db", &identity("id_ed25519")));
    let session = setup.open("acme-db", None).await.expect("open");
    assert_forwards(&session).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn include_and_match_are_worked_out() {
    let dir = TempDir::new("config-include");
    let folder = dir.path().join("with space");
    std::fs::create_dir(&folder).expect("folder");
    let key = folder.join("my key");
    std::fs::copy(testing::key("id_ed25519"), &key).expect("key");
    std::fs::write(
        dir.path().join("work"),
        format!(
            "{}\n{}",
            outer("acme-bastion", ""),
            inner("acme-db", "ProxyJump acme-bastion")
        ),
    )
    .expect("work");
    let setup = Setup::new(&format!(
        "Include {}\nMatch user qd\n  IdentityFile \"{}\"\n",
        dir.path().join("work").display(),
        key.display()
    ));
    let session = setup.open("acme-db", None).await.expect("open");
    assert_forwards(&session).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_jump_may_carry_its_own_user_and_port() {
    let (host, port) = testing::server();
    let setup = Setup::new(&format!(
        "{}\nHost *\n  {}\n",
        inner("acme-db", &format!("ProxyJump qd@{host}:{port}")),
        identity("id_ed25519")
    ));
    let session = setup.open("acme-db", None).await.expect("open");
    assert_forwards(&session).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_names_of_one_server_are_one_route() {
    let key = identity("id_ed25519");
    let setup = Setup::new(&format!(
        "{}\n{}",
        outer("one two", &key),
        outer("three", "")
    ));
    let one = setup.route("one").await.expect("one");
    assert_eq!(one, setup.route("two").await.expect("two"));
    assert_ne!(one, setup.route("three").await.expect("another key"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_file_is_read_again_on_every_connect() {
    let setup = Setup::new(&outer("acme-db", &identity("id_ed25519")));
    let before = setup.route("acme-db").await.expect("before");
    let file = setup.options.config_file.as_ref().expect("file");
    let text = std::fs::read_to_string(file).expect("read");
    std::fs::write(file, text.replace("User qd", "User deploy")).expect("write");
    assert_ne!(before, setup.route("acme-db").await.expect("after"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_proxy_command_is_the_way_to_the_first_server() {
    let (host, port) = testing::server();
    let setup = Setup::new(&format!(
        "Host acme-db\n  HostName {host}\n  Port {port}\n  User qd\n  {}\n  \
         ProxyCommand nc %h %p\n",
        identity("id_ed25519")
    ));
    let session = setup.open("acme-db", None).await.expect("open");
    assert_forwards(&session).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_proxy_command_ends_with_the_session() {
    let dir = TempDir::new("config-pid");
    let pid = dir.path().join("pid");
    let script = dir.path().join("way");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho $$ > '{}'\nexec nc \"$1\" \"$2\"\n",
            pid.display()
        ),
    )
    .expect("script");
    std::fs::set_permissions(&script, PermissionsExt::from_mode(0o700)).expect("mode");
    let setup = Setup::new(&outer(
        "acme-db",
        &format!(
            "{}\n  ProxyCommand {} %h %p",
            identity("id_ed25519"),
            script.display()
        ),
    ));
    let session = setup.open("acme-db", None).await.expect("open");
    assert_forwards(&session).await;
    let pid = std::fs::read_to_string(pid).expect("pid");
    assert!(runs(pid.trim()).await);
    drop(session);
    let started = Instant::now();
    while runs(pid.trim()).await {
        assert!(started.elapsed() < Duration::from_secs(5), "still runs");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn runs(pid: &str) -> bool {
    Command::new("ps")
        .args(["-p", pid])
        .output()
        .await
        .expect("ps")
        .status
        .success()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_proxy_command_that_fails_says_why() {
    let command = |command: &str| {
        Setup::new(&outer(
            "acme-db",
            &format!("{}\n  ProxyCommand {command}", identity("id_ed25519")),
        ))
    };
    let setup = command("no-such-command-of-querydo %h");
    let (stage, hop, message) = ssh_error(setup.open("acme-db", None).await.unwrap_err());
    assert_eq!((stage, hop), (SshStage::Connect, SshHop::Last));
    assert!(
        message.starts_with("cannot reach acme-db (127.0.0.1:")
            && message.contains("ProxyCommand: ")
            && message.contains("not found"),
        "{message}"
    );

    let setup = command("sh -c 'echo starting >&2; echo session not allowed >&2; exit 1'");
    let (_, _, message) = ssh_error(setup.open("acme-db", None).await.unwrap_err());
    assert!(
        message.ends_with(": ProxyCommand: session not allowed"),
        "{message}"
    );

    let setup = command("sh -c 'exit 1'");
    let (_, _, message) = ssh_error(setup.open("acme-db", None).await.unwrap_err());
    assert!(
        message.ends_with(": the server closed the connection"),
        "{message}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn names_ssh_would_not_take_never_reach_it() {
    let setup = Setup::new("");
    for name in ["", "-oProxyCommand=touch x", "a b", "a;b", "$(id)", "a\nb"] {
        let message = config_error(setup.open(name, None).await.unwrap_err());
        assert!(!message.contains("ssh -G"), "{name:?}: {message}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_openssh_cannot_read_is_named_with_its_line() {
    let setup = Setup::new("Host acme-db\n  ProxyJump a:b:c@:\n");
    let message = config_error(setup.open("acme-db", None).await.unwrap_err());
    assert!(
        message.starts_with("cannot read the settings of acme-db: ") && message.contains("line 2"),
        "{message}"
    );

    let setup = Setup::new("Host acme-db\n  NoSuchSetting yes\n");
    let message = config_error(setup.open("acme-db", None).await.unwrap_err());
    assert!(message.contains("line 2"), "{message}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_without_ssh_says_so() {
    let mut setup = Setup::new("");
    setup.options.ssh_command = Some("/nowhere/ssh".into());
    let (stage, _, message) = ssh_error(setup.open("acme-db", None).await.unwrap_err());
    assert_eq!(stage, SshStage::NoCommand);
    assert_eq!(
        message.to_lowercase(),
        "querydo cannot run ssh: no such file or directory"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ssh_that_hangs_is_given_up() {
    let mut setup = Setup::new("");
    let script = setup.dir.path().join("ssh");
    std::fs::write(&script, "#!/bin/sh\nexec sleep 60\n").expect("script");
    std::fs::set_permissions(&script, PermissionsExt::from_mode(0o700)).expect("mode");
    setup.options.ssh_command = Some(script);
    let started = Instant::now();
    let message = config_error(setup.open("acme-db", None).await.unwrap_err());
    assert_eq!(message, "ssh -G acme-db did not answer in 5 s");
    assert!(started.elapsed() < Duration::from_secs(8));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_jump_back_to_itself_is_found_out() {
    let setup = Setup::new(&format!(
        "{}\n{}",
        outer("one", "ProxyJump two"),
        outer("two", "ProxyJump one")
    ));
    let message = config_error(setup.open("one", None).await.unwrap_err());
    assert!(
        message.starts_with("one goes through more than 10 servers"),
        "{message}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_querydo_cannot_use_are_named() {
    let setup = Setup::new(&outer("acme-db", "CertificateFile ~/.ssh/id-cert.pub"));
    assert_eq!(
        config_error(setup.open("acme-db", None).await.unwrap_err()),
        "CertificateFile is set for acme-db, and querydo cannot use it"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_password_goes_to_the_last_server_only() {
    let setup = Setup::new(&format!(
        "{}\n{}",
        outer("acme-bastion", &identity("id_ed25519")),
        inner("acme-db", "ProxyJump acme-bastion")
    ));
    let session = setup
        .open("acme-db", Some(testing::INNER_PASSWORD))
        .await
        .expect("open");
    assert_forwards(&session).await;

    // The first server would take this password, so a login that fails proves it was not sent.
    let setup = Setup::new(&format!(
        "{}\n{}",
        outer("acme-bastion", ""),
        inner("acme-db", "ProxyJump acme-bastion")
    ));
    let message = auth_error(
        setup
            .open("acme-db", Some(testing::PASSWORD))
            .await
            .unwrap_err(),
        SshHop::Jump,
    );
    assert!(
        message.ends_with(
            "a password goes to the last server only, so this one needs a key or an agent"
        ),
        "{message}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_password_is_asked_for() {
    let setup = Setup::new(&outer("acme-db", ""));
    assert_eq!(
        setup.open("acme-db", None).await.unwrap_err(),
        Error::SshSecretMissing {
            hop: SshHop::Last,
            secret: SshSecret::Password {
                user: "qd".into(),
                host: "127.0.0.1".into(),
            },
        }
    );
    let message = auth_error(
        setup.open("acme-db", Some("not-it")).await.unwrap_err(),
        SshHop::Last,
    );
    assert_eq!(
        message,
        "login failed for qd@127.0.0.1: the server did not accept the password"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_passphrase_of_a_key_is_asked_for() {
    let key = testing::key("id_ed25519_passphrase");
    // This user takes no password, so the key is the only way in.
    let setup = Setup::new(&outer("acme-db", &identity("id_ed25519_passphrase")));
    assert_eq!(
        setup.open("acme-db", None).await.unwrap_err(),
        Error::SshSecretMissing {
            hop: SshHop::Last,
            secret: SshSecret::Passphrase { key },
        }
    );
    let session = setup
        .open("acme-db", Some(testing::PASSPHRASE))
        .await
        .expect("open");
    assert_forwards(&session).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_passphrase_is_never_sent_as_a_password() {
    let dir = TempDir::new("config-passphrase");
    let key = dir.path().join("key");
    // Its passphrase is the password the server takes: were it sent, the login would succeed.
    new_key(&key, testing::PASSWORD).await;
    let setup = Setup::new(&outer(
        "acme-db",
        &format!("IdentityFile {}", key.display()),
    ));
    let message = auth_error(
        setup
            .open("acme-db", Some(testing::PASSWORD))
            .await
            .unwrap_err(),
        SshHop::Last,
    );
    assert_eq!(
        message,
        format!(
            "login failed for qd@127.0.0.1: the server did not accept the key {}",
            key.display()
        )
    );
}

async fn new_key(path: &Path, passphrase: &str) {
    let status = Command::new("ssh-keygen")
        .args([
            "-q",
            "-t",
            "ed25519",
            "-C",
            "querydo-test",
            "-N",
            passphrase,
        ])
        .arg("-f")
        .arg(path)
        .status()
        .await
        .expect("ssh-keygen");
    assert!(status.success());
}

/// An agent with more keys than the server lets one login try, all refused.
async fn full_agent(dir: &Path, more: &[PathBuf]) -> Agent {
    let mut keys = Vec::new();
    for index in 0..7 {
        let key = dir.join(format!("other{index}"));
        new_key(&key, "").await;
        keys.push(key);
    }
    keys.extend_from_slice(more);
    Agent::start(&keys).await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_key_the_file_names_goes_before_the_others_of_the_agent() {
    let dir = TempDir::new("config-agent");
    let agent = full_agent(dir.path(), &[testing::key("id_rsa")]).await;
    let with_agent = |more: &str| {
        outer(
            "acme-db",
            &format!("{more}\n  IdentityAgent {}", agent.socket().display()),
        )
    };
    let setup = Setup::new(&with_agent(&identity("id_rsa")));
    let session = setup.open("acme-db", None).await.expect("open");
    assert_forwards(&session).await;

    // Only the public half is here: the private one is in the agent.
    let public = dir.path().join("work.pub");
    std::fs::copy(testing::key("id_rsa.pub"), &public).expect("public key");
    for file in ["work.pub", "work"] {
        let setup = Setup::new(&with_agent(&format!(
            "IdentityFile {}",
            dir.path().join(file).display()
        )));
        let session = setup.open("acme-db", None).await.expect(file);
        assert_forwards(&session).await;
    }

    // Nothing names the right one among eight.
    let setup = Setup::new(&with_agent(""));
    let message = auth_error(setup.open("acme-db", None).await.unwrap_err(), SshHop::Last);
    assert!(
        message.contains("the server closed the connection after ")
            && message
                .ends_with("name the right key with IdentityFile, and set IdentitiesOnly yes"),
        "{message}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn identities_only_leaves_the_rest_of_the_agent_alone() {
    let agent = Agent::start(&[testing::key("id_rsa")]).await;
    let with = |more: &str| {
        outer(
            "acme-db",
            &format!(
                "{}\n  IdentityAgent {}\n  {more}",
                identity("id_ed25519_refused"),
                agent.socket().display()
            ),
        )
    };
    let setup = Setup::new(&with(""));
    let session = setup.open("acme-db", None).await.expect("the agent's key");
    assert_forwards(&session).await;

    let setup = Setup::new(&with("IdentitiesOnly yes"));
    assert!(matches!(
        setup.open("acme-db", None).await.unwrap_err(),
        Error::SshSecretMissing { .. }
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn without_identity_agent_the_agent_of_the_session_is_used() {
    let agent = Agent::start(&[testing::key("id_ed25519")]).await;
    let mut setup = Setup::new(&outer("acme-db", "IdentityAgent SSH_AUTH_SOCK"));
    setup.options.agent_socket = Some(agent.socket().to_owned());
    let session = setup.open("acme-db", None).await.expect("open");
    assert_forwards(&session).await;

    // An agent that is gone is one without keys: the password is still asked for.
    setup.options.agent_socket = Some(setup.dir.path().join("none.sock"));
    assert!(matches!(
        setup.open("acme-db", None).await.unwrap_err(),
        Error::SshSecretMissing { .. }
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_host_key_is_asked_about_whatever_the_file_says() {
    let mut setup = Setup::new(&outer(
        "acme-db",
        &format!("{}\n  StrictHostKeyChecking no", identity("id_ed25519")),
    ));
    setup.known = KnownHosts::with_files(None, Some(setup.dir.path().join("empty")));
    let error = setup.open("acme-db", None).await.unwrap_err();
    assert!(
        matches!(&error, Error::HostKeyUnknown { host, through: None, .. } if host == "127.0.0.1"),
        "{error:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn host_keys_are_looked_up_where_the_file_says() {
    let mut setup = Setup::new(&outer(
        "acme-db",
        &format!("{}\n  HostKeyAlias acme", identity("id_ed25519")),
    ));
    setup.known = KnownHosts::with_files(None, Some(setup.dir.path().join("empty")));
    let error = setup.open("acme-db", None).await.unwrap_err();
    assert!(
        matches!(&error, Error::HostKeyUnknown { host, port: 22, .. } if host == "acme"),
        "{error:?}"
    );
    std::fs::write(
        setup.dir.path().join("user_known_hosts"),
        format!("acme {}\n", testing::host_key()),
    )
    .expect("known_hosts");
    let session = setup.open("acme-db", None).await.expect("known");
    assert_forwards(&session).await;
}

/// The names of the SSH tab's list: every file is the test's own, and the `Include` paths are
/// absolute, so `~/.ssh` is never read.
#[test]
fn the_names_of_the_file_and_its_includes_are_listed() {
    let setup = Setup::new("");
    let dir = setup.dir.path();
    std::fs::create_dir_all(dir.join("conf.d/deeper")).expect("folders");
    std::fs::write(
        dir.join("conf.d/a"),
        "Host hanoi-post-vpn\n  HostName 10.9.0.1\nHost acme-db\n",
    )
    .expect("a");
    std::fs::write(
        dir.join("conf.d/b"),
        format!("Include {}/conf.d/deeper/*\n", dir.display()),
    )
    .expect("b");
    std::fs::write(dir.join("conf.d/deeper/c"), "Host deep\n").expect("c");
    // Includes itself: OpenSSH stops at a depth of 16, and so does the list.
    std::fs::write(
        dir.join("loop"),
        format!("Host looped\nInclude {}/loop\n", dir.display()),
    )
    .expect("loop");
    let text = format!(
        "# Host commented\n\
         Host acme-db acme-bastion\n  HostName 10.0.3.4\n\
         Host *.example !blocked\n\
         host=blue-bakery\n\
         HOST = \"quoted\" # a comment Host-after-the-comment\n\
         \tHost  tabbed\n\
         Host -oProxyCommand=x a;b \"two words\" 'single' what? lone*\n\
         Match host acme-db\n  User ops\n\
         Include {dir}/conf.d/*\n\
         Include {dir}/nothing-here/*\n\
         Include {dir}/loop\n\
         Host *\n  User qd\n",
        dir = dir.display()
    );
    let file = setup.options.config_file.as_ref().expect("file");
    std::fs::write(file, text).expect("config");
    assert_eq!(
        qd_tunnel::config_names(&setup.options),
        Some(
            [
                "acme-bastion",
                "acme-db",
                "blue-bakery",
                "deep",
                "hanoi-post-vpn",
                "looped",
                "quoted",
                "tabbed"
            ]
            .map(String::from)
            .to_vec()
        )
    );
}

#[test]
fn no_file_lists_no_names() {
    let dir = TempDir::new("config");
    let options = TunnelOptions {
        config_file: Some(dir.path().join("config")),
        ..TunnelOptions::default()
    };
    assert_eq!(qd_tunnel::config_names(&options), None);
    std::fs::write(dir.path().join("config"), "").expect("empty");
    assert_eq!(qd_tunnel::config_names(&options), Some(Vec::new()));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_settings_of_a_name_are_those_ssh_gives() {
    let missing = "IdentityFile /nonexistent/qd-test-key";
    let setup = Setup::new(&format!(
        "{}\n{}\n{}\n{}",
        outer("acme-bastion", &identity("id_ed25519")),
        inner(
            "acme-db",
            &format!(
                "ProxyJump acme-bastion\n  {missing}\n  {}",
                identity("id_ed25519")
            )
        ),
        inner("acme-proxy", "ProxyCommand ssh -W %h:%p acme-bastion"),
        outer("acme-no-key", ""),
    ));
    let settings = |name: &'static str| {
        let options = setup.options.clone();
        async move { qd_tunnel::name_settings(name, &options).await }
    };
    let db = settings("acme-db").await.expect("acme-db");
    assert_eq!(
        (db.host.as_str(), db.port, db.user.as_str()),
        (INNER, 22, "qd")
    );
    assert_eq!(db.key_files, [testing::key("id_ed25519")]);
    assert_eq!(db.through.as_deref(), Some("acme-bastion"));
    assert_eq!(db.command, None);

    let proxy = settings("acme-proxy").await.expect("acme-proxy");
    assert_eq!(proxy.through, None);
    assert_eq!(proxy.command.as_deref(), Some("ssh -W %h:%p acme-bastion"));
    // `Host *` says `IdentityFile none`: OpenSSH's default names are not listed.
    let bare = settings("acme-no-key").await.expect("acme-no-key");
    assert!(bare.key_files.is_empty(), "{:?}", bare.key_files);

    // Not in the file: ssh takes the name as the host name.
    let unknown = settings("acme-dbb").await.expect("acme-dbb");
    assert_eq!(unknown.host, "acme-dbb");

    assert_eq!(
        config_error(settings("a;b").await.unwrap_err()),
        "a name in ~/.ssh/config has no spaces, quotes, wildcards or shell characters"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_settings_of_a_name_say_what_querydo_cannot_use() {
    let setup = Setup::new(&outer("acme-db", "CertificateFile ~/.ssh/id-cert.pub"));
    assert_eq!(
        config_error(
            qd_tunnel::name_settings("acme-db", &setup.options)
                .await
                .unwrap_err()
        ),
        "CertificateFile is set for acme-db, and querydo cannot use it"
    );
    let options = TunnelOptions {
        ssh_command: Some(setup.dir.path().join("no-ssh-here")),
        ..setup.options.clone()
    };
    let (stage, _, message) = ssh_error(
        qd_tunnel::name_settings("acme-db", &options)
            .await
            .unwrap_err(),
    );
    assert_eq!(stage, SshStage::NoCommand, "{message}");
}
