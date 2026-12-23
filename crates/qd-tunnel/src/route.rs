//! The SSH servers between querydo and the database, worked out on every connect: the fields of a
//! connection, or what OpenSSH makes of a name in `~/.ssh/config`.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

use qd_core::{Result, SshAuth, SshConfig, SshHop, SshRoute};

use crate::ssh_config;
use crate::tunnel::{Target, TunnelOptions};

/// Two equal routes go through the same servers with the same logins, so they share one SSH
/// session.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Route {
    /// From this computer outwards; the last one forwards to the database.
    pub(crate) hops: Vec<Hop>,
    /// The `ProxyCommand` of the first hop, ready for `sh -c`.
    pub(crate) command: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct Hop {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub login: Login,
    /// `HostKeyAlias`: the name the server's key is kept under.
    pub key_alias: Option<String>,
    /// `UserKnownHostsFile`; `None` is `~/.ssh/known_hosts`.
    pub known_hosts: Option<Vec<PathBuf>>,
    /// The name in `~/.ssh/config`, for messages only: two names of one server are equal.
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Login {
    Fields(SshAuth),
    Config(ConfigLogin),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ConfigLogin {
    /// `IdentityFile`, in order; OpenSSH lists its default names when the file gives none, so
    /// some may not exist.
    pub files: Vec<PathBuf>,
    pub agent: ConfigAgent,
    /// `IdentitiesOnly`: no other key of the agent.
    pub only_files: bool,
}

/// `IdentityAgent`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum ConfigAgent {
    /// `SSH_AUTH_SOCK`, or the socket of [`TunnelOptions`].
    Default,
    Socket(PathBuf),
    Off,
}

impl Hop {
    fn key(&self) -> impl PartialEq + Hash + '_ {
        (
            (&self.host, self.port, &self.user),
            &self.login,
            &self.key_alias,
            &self.known_hosts,
        )
    }

    /// What the known_hosts files list the server under.
    pub fn key_place(&self) -> (&str, u16) {
        match &self.key_alias {
            Some(alias) => (alias, 22),
            None => (&self.host, self.port),
        }
    }

    pub fn address(&self) -> Target {
        Target {
            host: self.host.clone(),
            port: self.port,
        }
    }
}

impl PartialEq for Hop {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for Hop {}

impl Hash for Hop {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

impl Route {
    /// Asks OpenSSH when `route` is a name in `~/.ssh/config`; the fields need no work.
    pub async fn resolve(route: &SshRoute, options: &TunnelOptions) -> Result<Self> {
        match route {
            SshRoute::Server(server) => Ok(Self::of(server)),
            SshRoute::Alias(name) => ssh_config::route(name, options).await,
        }
    }

    pub fn of(server: &SshConfig) -> Self {
        let mut hops = Vec::new();
        let mut next = Some(server);
        while let Some(server) = next {
            hops.push(Hop {
                host: server.host.clone(),
                port: server.port(),
                user: server.user.clone(),
                login: Login::Fields(server.auth.clone()),
                key_alias: None,
                known_hosts: None,
                name: None,
            });
            next = server.jump.as_deref();
        }
        hops.reverse();
        Self {
            hops,
            command: None,
        }
    }

    pub(crate) fn place(&self, index: usize) -> Place<'_> {
        Place { route: self, index }
    }
}

/// One server of a route, as the messages name it.
#[derive(Clone, Copy)]
pub(crate) struct Place<'a> {
    route: &'a Route,
    index: usize,
}

impl<'a> Place<'a> {
    pub fn hop(&self) -> &'a Hop {
        &self.route.hops[self.index]
    }

    pub fn which(&self) -> SshHop {
        if self.index + 1 == self.route.hops.len() {
            SshHop::Last
        } else {
            SshHop::Jump
        }
    }

    /// The host of the server in front.
    pub fn through(&self) -> Option<&'a str> {
        let front = self.index.checked_sub(1)?;
        Some(&self.route.hops[front].host)
    }

    /// Why it could not be reached, as the app writes it.
    pub fn cannot_reach(&self, why: impl fmt::Display) -> String {
        let hop = self.hop();
        let address = hop.address();
        let server = match &hop.name {
            Some(name) if *name != hop.host => format!("{name} ({address})"),
            _ if self.which() == SshHop::Jump && hop.name.is_none() => {
                format!("the jump host {address}")
            }
            _ => address.to_string(),
        };
        let way = self
            .through()
            .map_or_else(String::new, |host| format!(" through {host}"));
        format!("cannot reach {server}{way}: {why}")
    }

    pub fn login_failed(&self, why: impl fmt::Display) -> String {
        let hop = self.hop();
        let part = match (self.through(), self.which()) {
            (Some(host), _) => format!(", reached through {host}"),
            (None, SshHop::Jump) => ", the jump host".to_owned(),
            (None, SshHop::Last) => String::new(),
        };
        format!("login failed for {}@{}{part}: {why}", hop.user, hop.host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(host: &str, jump: Option<SshConfig>) -> SshConfig {
        SshConfig {
            host: host.into(),
            port: None,
            user: "deploy".into(),
            auth: SshAuth::Agent,
            jump: jump.map(Box::new),
        }
    }

    #[test]
    fn the_jump_host_comes_first() {
        let route = Route::of(&server("10.0.3.4", Some(server("bastion", None))));
        let hosts: Vec<&str> = route.hops.iter().map(|hop| hop.host.as_str()).collect();
        assert_eq!(hosts, ["bastion", "10.0.3.4"]);
        assert_eq!(route.place(0).which(), SshHop::Jump);
        assert_eq!(route.place(1).which(), SshHop::Last);
        assert_eq!(route.place(1).through(), Some("bastion"));
    }

    #[test]
    fn messages_say_which_server() {
        let alone = Route::of(&server("bastion", None));
        assert_eq!(
            alone.place(0).cannot_reach("connection refused"),
            "cannot reach bastion:22: connection refused"
        );
        assert_eq!(
            alone.place(0).login_failed("no"),
            "login failed for deploy@bastion: no"
        );

        let mut route = Route::of(&server("10.0.3.4", Some(server("bastion", None))));
        assert_eq!(
            route.place(0).cannot_reach("connection refused"),
            "cannot reach the jump host bastion:22: connection refused"
        );
        assert_eq!(
            route.place(1).cannot_reach("connection refused"),
            "cannot reach 10.0.3.4:22 through bastion: connection refused"
        );
        assert_eq!(
            route.place(0).login_failed("no"),
            "login failed for deploy@bastion, the jump host: no"
        );
        assert_eq!(
            route.place(1).login_failed("no"),
            "login failed for deploy@10.0.3.4, reached through bastion: no"
        );

        route.hops[0].name = Some("acme-bastion".into());
        route.hops[1].name = Some("10.0.3.4".into());
        assert_eq!(
            route.place(0).cannot_reach("connection refused"),
            "cannot reach acme-bastion (bastion:22): connection refused"
        );
        assert_eq!(
            route.place(1).cannot_reach("timed out"),
            "cannot reach 10.0.3.4:22 through bastion: timed out"
        );
    }

    #[test]
    fn the_name_in_the_config_does_not_tell_two_routes_apart() {
        let one = Route::of(&server("10.0.3.4", None));
        let mut two = one.clone();
        two.hops[0].name = Some("acme-db".into());
        assert_eq!(one, two);
        two.hops[0].user = "other".into();
        assert_ne!(one, two);
        let mut two = one.clone();
        two.command = Some("nc 10.0.3.4 22".into());
        assert_ne!(one, two);
    }
}
