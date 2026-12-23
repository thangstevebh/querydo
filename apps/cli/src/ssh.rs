//! The SSH servers of a connection in `qd`: their logins and secrets, the question about a host key
//! not seen before, and the hints of SSH errors.

use std::env;

use qd_core::{SshAuth, SshConfig, SshHop, SshRoute, SshSecret, SshStage};
use qd_engine::{KnownHosts, Secrets};
use qd_store::{
    ConnectionStore, KEYCHAIN_NAME, PasswordStorage, Prompt, SavedConnection, SecretError,
};
use secrecy::SecretString;

use crate::cli::SshArgs;
use crate::confirm::{self, Answer};
use crate::connect::{ask_password, blocking, env_secret, store};
use crate::exit::{Exit, Failure};

/// The logins of a connection that have a secret of their own.
pub const HOPS: [SshHop; 2] = [SshHop::Last, SshHop::Jump];

/// The place of `hop` in [`HOPS`].
pub fn index(hop: SshHop) -> usize {
    match hop {
        SshHop::Last => 0,
        SshHop::Jump => 1,
    }
}

/// The SSH settings of `--ssh` and the flags that go with it, or of `--ssh-config`.
pub fn route(args: &SshArgs) -> Result<Option<SshRoute>, Failure> {
    args.route()
        .map_err(|message| Failure::new(Exit::Usage, message))
}

/// One login with a secret of its own.
#[derive(Clone, Copy)]
pub enum Login<'a> {
    Server(&'a SshConfig),
    Jump(&'a SshConfig),
    /// A name in `~/.ssh/config`: one secret, for the keys the file names or the last server.
    Name(&'a str),
}

impl<'a> Login<'a> {
    pub fn of(route: Option<&'a SshRoute>, hop: SshHop) -> Option<Self> {
        match (route?, hop) {
            (SshRoute::Server(server), SshHop::Last) => Some(Self::Server(server)),
            (SshRoute::Server(server), SshHop::Jump) => server.jump.as_deref().map(Self::Jump),
            (SshRoute::Alias(name), SshHop::Last) => Some(Self::Name(name)),
            (SshRoute::Alias(_), SshHop::Jump) => None,
        }
    }

    /// Not the keys of the SSH agent.
    pub fn takes_secret(self) -> bool {
        match self {
            Self::Server(server) | Self::Jump(server) => server.auth != SshAuth::Agent,
            Self::Name(_) => true,
        }
    }

    /// `SSH password`, or `SSH key passphrase` for `--ssh-key`.
    pub fn secret_name(self) -> &'static str {
        match self {
            Self::Server(SshConfig {
                auth: SshAuth::Key { .. },
                ..
            }) => "SSH key passphrase",
            Self::Server(_) => "SSH password",
            Self::Jump(SshConfig {
                auth: SshAuth::Key { .. },
                ..
            }) => "jump host key passphrase",
            Self::Jump(_) => "jump host password",
            Self::Name(_) => "SSH password or passphrase",
        }
    }

    /// Where a secret that is not saved comes from before it is asked for.
    pub fn variable(self) -> &'static str {
        variable(self.hop())
    }

    pub fn flag(self) -> &'static str {
        match self.hop() {
            SshHop::Last => "--ssh-password",
            SshHop::Jump => "--ssh-jump-password",
        }
    }

    fn hop(self) -> SshHop {
        match self {
            Self::Server(_) | Self::Name(_) => SshHop::Last,
            Self::Jump(_) => SshHop::Jump,
        }
    }

    /// The secret as a question names it: `SSH password for deploy@bastion.example.com:22`.
    pub fn question(self) -> String {
        match self {
            Self::Server(SshConfig {
                auth: SshAuth::Key { path },
                ..
            })
            | Self::Jump(SshConfig {
                auth: SshAuth::Key { path },
                ..
            }) => format!("passphrase for the key {}", path.display()),
            Self::Server(server) | Self::Jump(server) => {
                format!("SSH password for {}", place(server))
            }
            Self::Name(name) => format!("SSH password or key passphrase for {name}"),
        }
    }

    /// `deploy@bastion:22 with the key ~/.ssh/id_ed25519 (no passphrase saved)`
    pub fn summary(self, secret: PasswordStorage) -> String {
        let saved = |what: &str| match secret {
            PasswordStorage::Keychain => format!("{what} in the {KEYCHAIN_NAME}"),
            PasswordStorage::None => format!("no {what} saved"),
        };
        match self {
            Self::Server(server) | Self::Jump(server) => {
                let place = place(server);
                match &server.auth {
                    SshAuth::Password => format!("{place} ({})", saved("password")),
                    SshAuth::Key { path } => {
                        let key = path.display();
                        format!("{place} with the key {key} ({})", saved("passphrase"))
                    }
                    SshAuth::Agent => format!("{place} with the SSH agent"),
                }
            }
            Self::Name(name) => {
                format!(
                    "{name} in ~/.ssh/config ({})",
                    saved("password or passphrase")
                )
            }
        }
    }
}

fn variable(hop: SshHop) -> &'static str {
    match hop {
        SshHop::Last => "QD_SSH_PASSWORD",
        SshHop::Jump => "QD_SSH_JUMP_PASSWORD",
    }
}

/// The secret of the login from its environment variable; the SSH agent takes none.
pub fn env_ssh_secret(route: Option<&SshRoute>, hop: SshHop) -> Option<SecretString> {
    let login = Login::of(route, hop)?;
    env_secret(login.variable()).filter(|_| login.takes_secret())
}

pub fn secret_of(secrets: &mut Secrets, hop: SshHop) -> &mut Option<SecretString> {
    match hop {
        SshHop::Last => &mut secrets.ssh,
        SshHop::Jump => &mut secrets.ssh_jump,
    }
}

pub fn read_saved(
    store: &ConnectionStore,
    saved: &SavedConnection,
    hop: SshHop,
    prompt: Prompt,
) -> Result<Option<SecretString>, SecretError> {
    match hop {
        SshHop::Last => store.ssh_secret(saved, prompt),
        SshHop::Jump => store.ssh_jump_secret(saved, prompt),
    }
}

pub fn storage(saved: &SavedConnection, hop: SshHop) -> PasswordStorage {
    match hop {
        SshHop::Last => saved.ssh_secret,
        SshHop::Jump => saved.ssh_jump_secret,
    }
}

pub fn refused_hint(saved: &SavedConnection, hop: SshHop) -> Option<String> {
    let login = Login::of(saved.config.ssh.as_ref(), hop)?;
    Some(format!(
        "hint: the {} saved for `{1}` was refused; save a new one with `qd conn edit {1} {2}`",
        login.secret_name(),
        saved.name,
        login.flag()
    ))
}

pub fn missing_hint(hop: SshHop) -> String {
    format!(
        "hint: set {}, or run qd from a terminal to type it",
        variable(hop)
    )
}

/// What to check after an error that is not about a saved secret.
pub fn hint(route: Option<&SshRoute>, stage: SshStage, hop: SshHop) -> Option<String> {
    let name = match route {
        Some(SshRoute::Alias(name)) => Some(name),
        _ => None,
    };
    match (stage, name) {
        (SshStage::Connect, Some(name)) => Some(format!(
            "hint: see whether `ssh {name}` gets there from a terminal"
        )),
        (SshStage::Connect, None) => Some(
            match hop {
                SshHop::Last => "hint: check the SSH host and port",
                SshHop::Jump => "hint: check the host and port of the jump host",
            }
            .to_owned(),
        ),
        (SshStage::Channel, _) => Some(
            "hint: the SSH server may not allow port forwarding (AllowTcpForwarding)".to_owned(),
        ),
        (SshStage::NoCommand, _) => Some(
            "hint: install the OpenSSH client, or name the server with --ssh USER@HOST".to_owned(),
        ),
        _ => None,
    }
}

/// An SSH server whose key no known_hosts file has.
pub struct UnknownHost<'a> {
    pub host: &'a str,
    pub port: u16,
    /// The server in front of it.
    pub through: Option<&'a str>,
    pub key_type: &'a str,
    pub fingerprint: &'a str,
    pub key: &'a str,
}

/// Asks on `/dev/tty` whether to trust the SSH server's key, and saves it in querydo's own
/// known_hosts file when the answer is yes. Without a terminal nothing is saved.
pub async fn trust(unknown: UnknownHost<'_>) -> Result<(), Failure> {
    let UnknownHost {
        host,
        port,
        key_type,
        fingerprint,
        key,
        ..
    } = unknown;
    let place = host_port(host, port);
    let through = unknown
        .through
        .map_or_else(String::new, |host| format!(", reached through {host},"));
    let question = format!(
        "The authenticity of host '{place}'{through} can't be established.\n{key_type} key \
         fingerprint is {fingerprint}.\nTrust this host and continue? [y/N] "
    );
    match confirm::ask_before_connect(question).await {
        Answer::Yes => {}
        Answer::NoTerminal => {
            return Err(Failure::new(
                Exit::Connect,
                format!(
                    "ssh: the authenticity of {place}{through} can't be established; {key_type} \
                     key fingerprint is {fingerprint}\nhint: run qd once from a terminal to check \
                     the fingerprint and trust the host"
                ),
            ));
        }
        Answer::No | Answer::Interrupted => {
            return Err(Failure::new(
                Exit::Connect,
                "the SSH server's key was not trusted",
            ));
        }
    }
    let path = store()?.known_hosts_path();
    let known_hosts = KnownHosts::new(path.clone());
    let (host, key) = (host.to_owned(), key.to_owned());
    blocking(move || known_hosts.trust(&host, port, &key))
        .await
        .map_err(|error| Failure::new(Exit::Failed, error.to_string()))?;
    eprintln!("Saved the key of {place} in {}.", path.display());
    Ok(())
}

pub async fn ask_secret(secret: &SshSecret) -> Result<SecretString, Failure> {
    let prompt = match secret {
        SshSecret::Password { user, host } => format!("SSH password for {user}@{host}: "),
        SshSecret::Passphrase { key } => format!("Passphrase for the key {}: ", key.display()),
    };
    ask_password(prompt).await
}

/// `host:port`, with an IPv6 address in brackets.
pub fn host_port(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// `deploy@bastion.example.com:22`
fn place(server: &SshConfig) -> String {
    format!("{}@{}", server.user, host_port(&server.host, server.port()))
}

/// The `ssh` column of `qd conn list`. The first word is the server that forwards to the
/// database, or the name in `~/.ssh/config`.
pub fn way(route: &SshRoute) -> String {
    match route {
        SshRoute::Server(server) => match &server.jump {
            Some(jump) => format!("{} through {}", place(server), place(jump)),
            None => place(server),
        },
        SshRoute::Alias(name) => format!("{name} in ~/.ssh/config"),
    }
}

/// `$USER`, for a server given without a user, as `ssh` takes it.
pub fn local_user() -> Option<String> {
    env::var("USER").ok().filter(|user| !user.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(host: &str, port: Option<u16>) -> SshConfig {
        SshConfig {
            host: host.into(),
            port,
            user: "deploy".into(),
            auth: SshAuth::Agent,
            jump: None,
        }
    }

    #[test]
    fn the_way_names_every_server_with_its_port() {
        let way = |server: SshConfig| way(&SshRoute::Server(server));
        assert_eq!(
            way(server("bastion.example.com", None)),
            "deploy@bastion.example.com:22"
        );
        assert_eq!(way(server("10.0.0.5", Some(2222))), "deploy@10.0.0.5:2222");
        assert_eq!(way(server("fe80::1", Some(22))), "deploy@[fe80::1]:22");
        assert_eq!(
            way(SshConfig {
                jump: Some(Box::new(server("bastion", None))),
                ..server("10.0.3.4", None)
            }),
            "deploy@10.0.3.4:22 through deploy@bastion:22"
        );
        assert_eq!(
            super::way(&SshRoute::Alias("acme-db".into())),
            "acme-db in ~/.ssh/config"
        );
    }

    #[test]
    fn each_login_names_its_secret() {
        let route = SshRoute::Server(SshConfig {
            auth: SshAuth::Password,
            jump: Some(Box::new(SshConfig {
                auth: SshAuth::Key {
                    path: "~/.ssh/id_ed25519".into(),
                },
                ..server("bastion", None)
            })),
            ..server("10.0.3.4", None)
        });
        let [last, jump] = HOPS.map(|hop| Login::of(Some(&route), hop).expect("a login"));
        assert_eq!(last.secret_name(), "SSH password");
        assert_eq!(last.question(), "SSH password for deploy@10.0.3.4:22");
        assert_eq!(
            (last.variable(), last.flag()),
            ("QD_SSH_PASSWORD", "--ssh-password")
        );
        assert_eq!(jump.secret_name(), "jump host key passphrase");
        assert_eq!(jump.question(), "passphrase for the key ~/.ssh/id_ed25519");
        assert_eq!(
            (jump.variable(), jump.flag()),
            ("QD_SSH_JUMP_PASSWORD", "--ssh-jump-password")
        );
        assert_eq!(
            jump.summary(PasswordStorage::Keychain),
            format!(
                "deploy@bastion:22 with the key ~/.ssh/id_ed25519 (passphrase in the {KEYCHAIN_NAME})"
            )
        );

        let name = SshRoute::Alias("acme-db".into());
        let login = Login::of(Some(&name), SshHop::Last).expect("a login");
        assert!(login.takes_secret());
        assert_eq!(
            login.summary(PasswordStorage::None),
            "acme-db in ~/.ssh/config (no password or passphrase saved)"
        );
        assert!(Login::of(Some(&name), SshHop::Jump).is_none());

        let agent = SshRoute::Server(server("bastion", None));
        assert!(
            !Login::of(Some(&agent), SshHop::Last)
                .expect("a login")
                .takes_secret()
        );
        assert!(Login::of(Some(&agent), SshHop::Jump).is_none());
        assert!(Login::of(None, SshHop::Last).is_none());
    }
}
