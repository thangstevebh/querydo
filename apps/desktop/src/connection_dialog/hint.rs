//! The second line under a connection error, and the button that fixes it. The first line keeps the
//! words of the error.

use gpui_kit::SharedString;
use qd_core::{
    ConnectErrorKind, ConnectionConfig, Error, SshAuth, SshConfig, SshHop, SshRoute, SshSecret,
    SshStage, TlsMode, TlsProblem,
};
use rust_i18n::t;

use super::Field;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hint {
    /// `None` when the error says it all and only the button is new.
    pub text: Option<SharedString>,
    pub fix: Option<Fix>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fix {
    /// Open General Tab, Open SSH Tab, Open TLS Tab: the field's tab, the field focused.
    Field(Field),
    /// Edit Jump Host, Edit SSH Host: a field of one server of a way through two.
    Hop(SshHop, Field),
    /// Enter Details: the SSH tab's fields in place of the name in `~/.ssh/config`.
    EnterDetails,
    /// Choose CA File….
    ChooseCa,
    /// Use Verify CA: the mode changes, and Test Connection runs again.
    UseVerifyCa,
    /// Use 6333: the port changes, and Test Connection runs again.
    UsePort(u16),
    /// Connect to This Server Only: the box is ticked, and Test Connection runs again.
    ThisServerOnly,
}

/// `config`: the settings the connection failed with.
pub fn of(error: &Error, config: &ConnectionConfig) -> Option<Hint> {
    let hint = |text: String, fix: Option<Fix>| {
        Some(Hint {
            text: Some(text.into()),
            fix,
        })
    };
    // The error says it all.
    let only = |fix: Fix| {
        Some(Hint {
            text: None,
            fix: Some(fix),
        })
    };
    let field = |field| Some(Fix::Field(field));
    let ssh = config.ssh.as_ref();
    let server = ssh.and_then(SshRoute::server);
    match error {
        Error::Ssh {
            stage: SshStage::Channel,
            ..
        } => hint(t!("fix.ssh_channel").into(), None),
        Error::Ssh { .. } | Error::SshSecretMissing { .. } if ssh.is_none() => None,
        Error::Ssh {
            stage: SshStage::HostKey,
            ..
        } => None,
        Error::Ssh {
            stage: SshStage::NoCommand,
            ..
        } => hint(t!("fix.no_ssh_command").into(), Some(Fix::EnterDetails)),
        Error::Ssh {
            stage: SshStage::Config,
            message,
            ..
        } => hint(config_text(message), None),
        // A name in `~/.ssh/config`: the first line names the server, which is fixed in the file.
        Error::Ssh { .. } if server.is_none() => hint(t!("fix.check_ssh_config").into(), None),
        Error::Ssh {
            stage,
            hop,
            message,
        } => server_hint(*stage, *hop, message, server?),
        Error::SshSecretMissing { hop, secret } => {
            let (text, last) = match secret {
                SshSecret::Passphrase { .. } => (t!("fix.type_passphrase"), Field::Passphrase),
                SshSecret::Password { .. } => (t!("fix.type_ssh_password"), Field::SshPassword),
            };
            let fix = match server {
                None => Fix::Field(Field::NameSecret),
                Some(server) => button(server, *hop, last),
            };
            hint(text.into(), Some(fix))
        }
        Error::Connect {
            kind: ConnectErrorKind::Network,
            ..
        } => ssh.and_then(|ssh| {
            hint(
                t!("fix.database_through", ssh = ssh.host()).into(),
                field(Field::Host),
            )
        }),
        Error::Connect {
            kind: ConnectErrorKind::Auth,
            message,
        } if config.kind.reach().server_set && message.contains("in a database other than") => {
            only(Fix::Field(Field::LoginDatabase))
        }
        Error::PrimaryUnreachable { .. } if one_server(config) => only(Fix::ThisServerOnly),
        Error::Connect {
            kind: ConnectErrorKind::Other,
            message,
        } if message.ends_with("connect to this server only") && one_server(config) => {
            only(Fix::ThisServerOnly)
        }
        Error::Connect {
            kind: ConnectErrorKind::Other,
            message,
        } if config.kind.sql().is_none() => {
            let fix = if message.ends_with("it may need TLS") {
                Fix::Field(Field::TlsMode)
            } else if message.contains("is the gRPC port") {
                Fix::UsePort(config.kind.reach().default_port?)
            } else {
                return None;
            };
            only(fix)
        }
        Error::HostKeyChanged {
            line,
            revoked: false,
            ..
        } => hint(t!("fix.key_changed", line = line).into(), None),
        Error::HostKeyChanged { revoked: true, .. } => hint(t!("fix.key_revoked").into(), None),
        Error::Tls { problem, message } => match problem {
            TlsProblem::UnknownCa => {
                let text = match &config.tls.ca_file {
                    Some(file) => t!("fix.ca_not_signer", file = file.display()),
                    None => {
                        crate::system::on_linux(t!("fix.unknown_ca"), t!("fix.unknown_ca_linux"))
                    }
                };
                hint(text.into(), Some(Fix::ChooseCa))
            }
            // Where no mode checks the CA only, as on SQL Server.
            TlsProblem::WrongName
                if !config.kind.reach().tls_modes.contains(&TlsMode::VerifyCa) =>
            {
                let text = match dns_name(message) {
                    Some(name) => t!("fix.use_name", name = name),
                    None => t!("fix.use_certificate_name"),
                };
                hint(text.into(), field(Field::Host))
            }
            TlsProblem::WrongName => {
                let text = match dns_name(message) {
                    Some(name) => t!("fix.use_name_or_verify_ca", name = name),
                    None => t!("fix.use_certificate_name_or_verify_ca"),
                };
                hint(text.into(), Some(Fix::UseVerifyCa))
            }
            TlsProblem::NoTls => hint(t!("fix.no_tls").into(), field(Field::TlsMode)),
            TlsProblem::OldCertificate => {
                hint(t!("fix.old_certificate").into(), field(Field::TlsMode))
            }
            TlsProblem::Other => None,
        },
        _ => None,
    }
}

fn one_server(config: &ConnectionConfig) -> bool {
    !config.set.srv && config.set.more.is_empty() && !config.set.direct
}

/// The field of the SSH tab to type a secret the connection has not saved.
pub fn secret_field(hop: SshHop, secret: &SshSecret, config: &ConnectionConfig) -> Field {
    let last = match secret {
        SshSecret::Passphrase { .. } => Field::Passphrase,
        SshSecret::Password { .. } => Field::SshPassword,
    };
    match config.ssh.as_ref() {
        Some(SshRoute::Alias(_)) => Field::NameSecret,
        _ if hop == SshHop::Jump => last.of_jump(),
        _ => last,
    }
}

/// Connecting to or logging in to one server of the fields: the button names the server when
/// there are two.
fn server_hint(stage: SshStage, hop: SshHop, message: &str, server: &SshConfig) -> Option<Hint> {
    let jump = server.jump.as_deref();
    let at = match hop {
        SshHop::Jump => jump?,
        SshHop::Last => server,
    };
    let behind_jump = hop == SshHop::Last && jump.is_some();
    let (text, last) = match stage {
        SshStage::Connect => match (hop, jump) {
            (SshHop::Jump, _) => (t!("fix.jump_connect"), Field::SshHost),
            (SshHop::Last, Some(jump)) => (
                t!("fix.ssh_connect_through", jump = jump.host),
                Field::SshHost,
            ),
            (SshHop::Last, None) => (t!("fix.ssh_connect"), Field::SshHost),
        },
        SshStage::Auth => match &at.auth {
            SshAuth::Agent if behind_jump => (t!("fix.ssh_agent_through"), Field::SshUser),
            SshAuth::Agent => (t!("fix.ssh_agent"), Field::SshUser),
            SshAuth::Password => (t!("fix.ssh_password"), Field::SshPassword),
            SshAuth::Key { .. } if message.ends_with("the passphrase is wrong") => {
                (t!("fix.passphrase_wrong"), Field::Passphrase)
            }
            SshAuth::Key { .. } if message.starts_with("cannot read the key") => {
                (t!("fix.key_unreadable"), Field::KeyFile)
            }
            SshAuth::Key { .. } => (t!("fix.key_refused"), Field::KeyFile),
        },
        SshStage::Channel | SshStage::HostKey | SshStage::Config | SshStage::NoCommand => {
            return None;
        }
    };
    let text = match (behind_jump, &at.auth, stage) {
        (true, SshAuth::Password | SshAuth::Key { .. }, SshStage::Auth) => {
            t!("fix.jump_fine", fix = text)
        }
        _ => text,
    };
    Some(Hint {
        text: Some(text.into()),
        fix: Some(button(server, hop, last)),
    })
}

/// `last`: the field as the server before the database has it.
fn button(server: &SshConfig, hop: SshHop, last: Field) -> Fix {
    match (hop, server.jump.is_some()) {
        (SshHop::Jump, _) => Fix::Hop(SshHop::Jump, last.of_jump()),
        (SshHop::Last, true) => Fix::Hop(SshHop::Last, last),
        (SshHop::Last, false) => Fix::Field(last),
    }
}

/// A setting of `~/.ssh/config` querydo cannot use, or a file it cannot read.
fn config_text(message: &str) -> String {
    if message.starts_with("CertificateFile is set") {
        t!("fix.certificate_file").into()
    } else if message.starts_with("PKCS11Provider is set") {
        t!("fix.pkcs11_provider").into()
    } else {
        t!("fix.check_ssh_config").into()
    }
}

/// The first name rustls says the certificate is for: `…; certificate is only valid for
/// DnsName("db1.internal.example.com")`. A wildcard is no host to connect to.
fn dns_name(message: &str) -> Option<&str> {
    const START: &str = "DnsName(\"";
    let rest = &message[message.find(START)? + START.len()..];
    let name = &rest[..rest.find('"')?];
    Some(name).filter(|name| !name.is_empty() && !name.contains('*'))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use qd_core::{Database, DbKind, SshConfig, SshHop, TlsMode};

    use super::*;

    fn through(auth: SshAuth) -> ConnectionConfig {
        let mut config = ConnectionConfig::new(DbKind::Postgres);
        config.host = Some("10.0.3.12".into());
        config.ssh = Some(
            SshConfig {
                host: "bastion.example.com".into(),
                port: None,
                user: "deploy".into(),
                auth,
                jump: None,
            }
            .into(),
        );
        config
    }

    fn ssh(stage: SshStage, message: &str) -> Error {
        Error::Ssh {
            stage,
            hop: SshHop::Last,
            message: message.into(),
        }
    }

    fn key() -> SshAuth {
        SshAuth::Key {
            path: PathBuf::from("~/.ssh/id_ed25519"),
        }
    }

    fn text(hint: Option<Hint>) -> (String, Option<Fix>) {
        let hint = hint.expect("a hint");
        (hint.text.expect("words").to_string(), hint.fix)
    }

    #[test]
    fn ssh_errors_point_to_their_field() {
        let config = through(key());
        assert_eq!(
            text(of(
                &ssh(
                    SshStage::Connect,
                    "cannot reach bastion.example.com:22: connection refused"
                ),
                &config
            )),
            (
                "Check the SSH host and port.".into(),
                Some(Fix::Field(Field::SshHost))
            )
        );
        assert_eq!(
            text(of(
                &ssh(
                    SshStage::Auth,
                    "login failed for deploy@bastion.example.com: tried the key ~/.ssh/id_ed25519"
                ),
                &config
            )),
            (
                "The server did not accept the key, or the passphrase is wrong.".into(),
                Some(Fix::Field(Field::KeyFile))
            )
        );
        assert_eq!(
            of(
                &ssh(
                    SshStage::Auth,
                    "cannot open the key ~/.ssh/id_ed25519: the passphrase is wrong"
                ),
                &config
            )
            .unwrap()
            .fix,
            Some(Fix::Field(Field::Passphrase))
        );
        assert_eq!(
            of(
                &ssh(
                    SshStage::Auth,
                    "cannot read the key ~/.ssh/nope: no such file"
                ),
                &config
            )
            .unwrap()
            .fix,
            Some(Fix::Field(Field::KeyFile))
        );
        assert_eq!(
            of(
                &ssh(
                    SshStage::Auth,
                    "login failed for deploy@bastion.example.com"
                ),
                &through(SshAuth::Password)
            )
            .unwrap()
            .fix,
            Some(Fix::Field(Field::SshPassword))
        );
        assert_eq!(
            of(
                &ssh(
                    SshStage::Auth,
                    "login failed for deploy@bastion.example.com"
                ),
                &through(SshAuth::Agent)
            )
            .unwrap()
            .fix,
            Some(Fix::Field(Field::SshUser))
        );
        assert_eq!(
            text(of(
                &ssh(
                    SshStage::Channel,
                    "bastion.example.com refused to forward to 10.0.3.12:5432: administratively \
                     prohibited"
                ),
                &config
            )),
            (
                "The SSH server may not allow port forwarding (AllowTcpForwarding).".into(),
                None
            )
        );
        assert_eq!(of(&ssh(SshStage::HostKey, "cannot read"), &config), None);

        let refused = Error::Connect {
            kind: ConnectErrorKind::Network,
            message: "connection refused by 10.0.3.12:5432, through bastion.example.com".into(),
        };
        assert_eq!(
            text(of(&refused, &config)),
            (
                "Check the database host and port as seen from bastion.example.com.".into(),
                Some(Fix::Field(Field::Host))
            )
        );
        // Without SSH, the error says enough.
        assert_eq!(of(&refused, &ConnectionConfig::new(DbKind::Postgres)), None);
    }

    #[test]
    fn host_keys_and_missing_secrets() {
        let config = through(key());
        let changed = |revoked| Error::HostKeyChanged {
            host: "bastion.example.com".into(),
            port: 22,
            key_type: "ED25519".into(),
            fingerprint: "SHA256:x".into(),
            file: PathBuf::from("/Users/me/.ssh/known_hosts"),
            line: 14,
            revoked,
        };
        assert_eq!(
            text(of(&changed(false), &config)),
            (
                "Someone may be intercepting the connection, or the server was reinstalled. Ask \
                 the server's admin. If the new key is expected, delete line 14 and connect again."
                    .into(),
                None
            )
        );
        assert_eq!(of(&changed(true), &config).unwrap().fix, None);
        let missing = |secret| Error::SshSecretMissing {
            hop: SshHop::Last,
            secret,
        };
        assert_eq!(
            of(
                &missing(SshSecret::Passphrase {
                    key: PathBuf::from("~/.ssh/id_ed25519")
                }),
                &config
            )
            .unwrap()
            .fix,
            Some(Fix::Field(Field::Passphrase))
        );
        assert_eq!(
            of(
                &missing(SshSecret::Password {
                    user: "deploy".into(),
                    host: "bastion.example.com".into()
                }),
                &config
            )
            .unwrap()
            .fix,
            Some(Fix::Field(Field::SshPassword))
        );
    }

    #[test]
    fn tls_errors_by_problem_and_database() {
        let tls = |problem, message: &str| Error::Tls {
            problem,
            message: message.into(),
        };
        let mut config = ConnectionConfig::new(DbKind::Postgres);
        config.tls.mode = Some(TlsMode::VerifyFull);
        let unknown = tls(
            TlsProblem::UnknownCa,
            "invalid peer certificate: UnknownIssuer",
        );
        assert_eq!(
            text(of(&unknown, &config)),
            (
                format!(
                    "{} does not trust the CA that signed the server's certificate. Choose the CA \
                     file from the server's provider.",
                    crate::system::on_linux("macOS", "The system")
                ),
                Some(Fix::ChooseCa)
            )
        );
        let mut with_ca = config.clone();
        with_ca.tls.ca_file = Some(PathBuf::from("/certs/rds.pem"));
        assert_eq!(
            text(of(&unknown, &with_ca)).0,
            "/certs/rds.pem did not sign the server's certificate. Choose the CA file from the \
             server's provider."
        );

        let wrong = tls(
            TlsProblem::WrongName,
            "invalid peer certificate: certificate not valid for name \"10.0.3.12\"; certificate \
             is only valid for DnsName(\"db1.internal.example.com\")",
        );
        assert_eq!(
            text(of(&wrong, &config)),
            (
                "Use db1.internal.example.com as Host, or choose Verify CA to skip the name check."
                    .into(),
                Some(Fix::UseVerifyCa)
            )
        );
        let mut sql_server = ConnectionConfig::new(DbKind::SqlServer);
        sql_server.tls.mode = Some(TlsMode::VerifyFull);
        assert_eq!(
            text(of(&wrong, &sql_server)),
            (
                "Use db1.internal.example.com as Host.".into(),
                Some(Fix::Field(Field::Host))
            )
        );
        let wildcard = tls(
            TlsProblem::WrongName,
            "certificate is only valid for DnsName(\"*.example.com\")",
        );
        assert_eq!(
            text(of(&wildcard, &config)).0,
            "Use the host name the certificate is for, or choose Verify CA to skip the name check."
        );
        assert_eq!(
            text(of(
                &tls(
                    TlsProblem::NoTls,
                    "the server does not accept TLS connections"
                ),
                &config
            )),
            (
                "Choose Off only on a network you trust.".into(),
                Some(Fix::Field(Field::TlsMode))
            )
        );
        // The same way out for every database, SQL Server's self-made certificate first.
        let old = tls(
            TlsProblem::OldCertificate,
            "the server's certificate is X.509 version 1, which querydo can't verify",
        );
        for config in [&config, &sql_server] {
            assert_eq!(
                text(of(&old, config)),
                (
                    "Use Require, or give the server a version 3 certificate.".into(),
                    Some(Fix::Field(Field::TlsMode))
                )
            );
        }
        assert_eq!(of(&tls(TlsProblem::Other, "handshake"), &config), None);
        assert_eq!(
            of(
                &Error::Connect {
                    kind: ConnectErrorKind::Auth,
                    message: "password authentication failed".into()
                },
                &config
            ),
            None
        );
    }

    #[test]
    fn the_first_dns_name() {
        assert_eq!(
            dns_name("only valid for [DnsName(\"a.example\"), DnsName(\"b.example\")]"),
            Some("a.example")
        );
        assert_eq!(dns_name("only valid for IpAddress(10.0.0.1)"), None);
        assert_eq!(dns_name("DnsName(\"\")"), None);
        assert_eq!(dns_name("DnsName(\"cut"), None);
    }

    fn jumping(last: SshAuth, jump: SshAuth) -> ConnectionConfig {
        let mut config = through(last);
        if let Some(SshRoute::Server(server)) = &mut config.ssh {
            server.host = "10.0.3.4".into();
            server.jump = Some(Box::new(SshConfig {
                host: "bastion.acme.example".into(),
                port: None,
                user: "deploy".into(),
                auth: jump,
                jump: None,
            }));
        }
        config
    }

    fn at(stage: SshStage, hop: SshHop, message: &str) -> Error {
        Error::Ssh {
            stage,
            hop,
            message: message.into(),
        }
    }

    /// Through a jump host, the hint says which server failed and the button goes to its fields.
    #[test]
    fn a_way_through_two_servers_names_the_one_that_failed() {
        let config = jumping(SshAuth::Agent, key());
        assert_eq!(
            text(of(
                &at(
                    SshStage::Connect,
                    SshHop::Jump,
                    "cannot reach the jump host bastion.acme.example:22: connection refused"
                ),
                &config
            )),
            (
                "Check the jump host and its port.".into(),
                Some(Fix::Hop(SshHop::Jump, Field::JumpHost))
            )
        );
        assert_eq!(
            text(of(
                &at(
                    SshStage::Auth,
                    SshHop::Last,
                    "login failed for deploy@10.0.3.4, reached through bastion.acme.example: the \
                     server accepts none of the keys in ssh-agent"
                ),
                &config
            )),
            (
                "The jump host is fine. Check the user and key of the SSH host.".into(),
                Some(Fix::Hop(SshHop::Last, Field::SshUser))
            )
        );
        assert_eq!(
            text(of(
                &at(SshStage::Connect, SshHop::Last, "cannot reach 10.0.3.4:22"),
                &config
            )),
            (
                "The jump host is fine. Check the SSH host and port as seen from \
                 bastion.acme.example."
                    .into(),
                Some(Fix::Hop(SshHop::Last, Field::SshHost))
            )
        );
        let jump_key = |message: &str| {
            of(&at(SshStage::Auth, SshHop::Jump, message), &config)
                .unwrap()
                .fix
        };
        assert_eq!(
            jump_key("cannot open the key ~/.ssh/id_ed25519: the passphrase is wrong"),
            Some(Fix::Hop(SshHop::Jump, Field::JumpPassphrase))
        );
        assert_eq!(
            jump_key("cannot read the key ~/.ssh/nope: no such file"),
            Some(Fix::Hop(SshHop::Jump, Field::JumpKeyFile))
        );
        assert_eq!(
            jump_key("login failed for deploy@bastion.acme.example"),
            Some(Fix::Hop(SshHop::Jump, Field::JumpKeyFile))
        );
        let passwords = jumping(SshAuth::Password, SshAuth::Password);
        assert_eq!(
            text(of(
                &at(SshStage::Auth, SshHop::Last, "login failed"),
                &passwords
            )),
            (
                "The jump host is fine. The server did not accept the password.".into(),
                Some(Fix::Hop(SshHop::Last, Field::SshPassword))
            )
        );
        assert_eq!(
            of(
                &at(SshStage::Auth, SshHop::Jump, "login failed"),
                &passwords
            )
            .unwrap()
            .fix,
            Some(Fix::Hop(SshHop::Jump, Field::JumpPassword))
        );
        let missing = |hop, secret| Error::SshSecretMissing { hop, secret };
        let password = || SshSecret::Password {
            user: "deploy".into(),
            host: "bastion.acme.example".into(),
        };
        assert_eq!(
            of(&missing(SshHop::Jump, password()), &passwords)
                .unwrap()
                .fix,
            Some(Fix::Hop(SshHop::Jump, Field::JumpPassword))
        );
        assert_eq!(
            secret_field(SshHop::Jump, &password(), &passwords),
            Field::JumpPassword
        );
        assert_eq!(
            secret_field(SshHop::Last, &password(), &passwords),
            Field::SshPassword
        );
        assert_eq!(
            of(&missing(SshHop::Last, password()), &passwords)
                .unwrap()
                .fix,
            Some(Fix::Hop(SshHop::Last, Field::SshPassword))
        );
    }

    /// A name in `~/.ssh/config` is fixed in the file, so its errors have no button, except where
    /// the tab can help.
    #[test]
    fn a_name_of_the_ssh_config_is_fixed_in_the_file() {
        let mut named = through(key());
        named.ssh = Some(SshRoute::Alias("acme-db".into()));
        for stage in [SshStage::Connect, SshStage::Auth] {
            for hop in [SshHop::Last, SshHop::Jump] {
                assert_eq!(
                    text(of(&at(stage, hop, "login failed for qd@acme-db"), &named)),
                    ("Check this server in ~/.ssh/config.".into(), None)
                );
            }
        }
        assert_eq!(
            text(of(
                &at(
                    SshStage::Config,
                    SshHop::Last,
                    "CertificateFile is set for acme-db, and querydo cannot use it"
                ),
                &named
            )),
            (
                "Use a key without a certificate, or connect with ssh -L and use localhost.".into(),
                None
            )
        );
        assert_eq!(
            text(of(
                &at(
                    SshStage::Config,
                    SshHop::Last,
                    "PKCS11Provider is set for acme-db, and querydo cannot use it"
                ),
                &named
            ))
            .1,
            None
        );
        assert_eq!(
            text(of(
                &at(
                    SshStage::Config,
                    SshHop::Last,
                    "cannot read the settings of acme-db: line 3: Bad configuration option"
                ),
                &named
            )),
            ("Check this server in ~/.ssh/config.".into(), None)
        );
        assert_eq!(
            text(of(
                &at(
                    SshStage::NoCommand,
                    SshHop::Last,
                    "querydo cannot run ssh: no such file or directory"
                ),
                &named
            )),
            (
                "~/.ssh/config needs the ssh command. Enter the details instead.".into(),
                Some(Fix::EnterDetails)
            )
        );
        let secret = SshSecret::Passphrase {
            key: PathBuf::from("~/.ssh/id_ed25519"),
        };
        let missing = Error::SshSecretMissing {
            hop: SshHop::Jump,
            secret: secret.clone(),
        };
        assert_eq!(
            of(&missing, &named).unwrap().fix,
            Some(Fix::Field(Field::NameSecret))
        );
        assert_eq!(
            secret_field(SshHop::Jump, &secret, &named),
            Field::NameSecret
        );
        assert_eq!(
            of(&at(SshStage::HostKey, SshHop::Last, "cannot read"), &named),
            None
        );
        let refused = of(&at(SshStage::Channel, SshHop::Last, "refused"), &named);
        assert_eq!(refused.unwrap().fix, None);
        let database = Error::Connect {
            kind: ConnectErrorKind::Network,
            message: "timed out".into(),
        };
        assert_eq!(
            text(of(&database, &named)),
            (
                "Check the database host and port as seen from acme-db.".into(),
                Some(Fix::Field(Field::Host))
            )
        );
    }

    #[test]
    fn every_tls_hint_of_each_database() {
        let name = "certificate is only valid for DnsName(\"db1.example.com\")";
        let mut said = String::new();
        let with_tls = DbKind::ALL.into_iter();
        let with_tls = with_tls.filter(|kind| !Database::from(*kind).reach().tls_modes.is_empty());
        for kind in with_tls {
            said.push_str(&format!("{kind:?}\n"));
            for (problem, message) in [
                (TlsProblem::UnknownCa, "UnknownIssuer"),
                (TlsProblem::WrongName, name),
                (TlsProblem::WrongName, "no name"),
                (TlsProblem::NoTls, "no TLS"),
                (TlsProblem::OldCertificate, "version 1"),
                (TlsProblem::Other, "handshake"),
            ] {
                for ca_file in [None, Some(PathBuf::from("/certs/ca.pem"))] {
                    let mut config = ConnectionConfig::new(kind);
                    config.tls.ca_file.clone_from(&ca_file);
                    let error = Error::Tls {
                        problem,
                        message: message.into(),
                    };
                    let hint = of(&error, &config).map(|hint| (hint.text.unwrap(), hint.fix));
                    said.push_str(&format!("  {problem:?} {ca_file:?}\n    {hint:?}\n"));
                }
            }
        }
        insta::assert_snapshot!(said.replace("The system does not", "macOS does not"));
    }

    fn servers(address: &str) -> ConnectionConfig {
        ConnectionConfig::read_url(address).unwrap().config
    }

    fn connect(kind: ConnectErrorKind, message: &str) -> Error {
        Error::Connect {
            kind,
            message: message.into(),
        }
    }

    #[test]
    fn a_user_of_another_database_points_to_the_login_database() {
        let error = connect(
            ConnectErrorKind::Auth,
            "the server did not accept this user and password; the user may have been created in \
             a database other than admin",
        );
        let hint = of(&error, &servers("mongodb://app@db1")).unwrap();
        assert_eq!(hint.text, None);
        assert_eq!(hint.fix, Some(Fix::Field(Field::LoginDatabase)));
        let other = connect(
            ConnectErrorKind::Auth,
            "this server needs a user and password",
        );
        assert_eq!(of(&other, &servers("mongodb://db1")), None);
        assert_eq!(of(&error, &through(SshAuth::Agent)), None);
    }

    /// Not where the servers are several, or are not known before DNS says: which one to read
    /// from is for the user to say.
    #[test]
    fn a_primary_out_of_reach_offers_the_one_server_there_is() {
        let unreachable = Error::PrimaryUnreachable {
            primary: "db2.internal:27017".into(),
            reason: "no address found".into(),
        };
        let none = connect(
            ConnectErrorKind::Other,
            "none of the servers reached is the primary, and none names one; to read from one of \
             them all the same, connect to this server only",
        );
        for error in [&unreachable, &none] {
            let hint = of(error, &servers("mongodb://db1")).unwrap();
            assert_eq!((hint.text, hint.fix), (None, Some(Fix::ThisServerOnly)));
            for address in ["mongodb://db1,db2", "mongodb+srv://db.example.com"] {
                assert_eq!(of(error, &servers(address)), None, "{address}");
            }
        }
    }
}
