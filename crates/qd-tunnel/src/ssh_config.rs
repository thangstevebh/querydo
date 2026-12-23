//! `~/.ssh/config` as OpenSSH itself reads it: `ssh -G <name>` prints the settings of a host with
//! `Include`, `Match` and the defaults worked out.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use qd_core::{Error, Result, SshHop, SshStage, check_ssh_alias};
use tokio::process::Command;

use crate::known_hosts::io_text;
use crate::route::{ConfigAgent, ConfigLogin, Hop, Login, Route};
use crate::tunnel::{TunnelOptions, ssh_error};

const ANSWER_WAIT: Duration = Duration::from_secs(5);
const MAX_HOPS: usize = 10;

/// What `ssh -G` says about one name.
#[derive(Debug, Default, PartialEq, Eq)]
struct Answer {
    name: String,
    host: String,
    port: u16,
    user: String,
    jump: Option<String>,
    command: Option<String>,
    files: Vec<String>,
    agent: Option<String>,
    only_files: bool,
    key_alias: Option<String>,
    known_hosts: Vec<PathBuf>,
    /// Settings the login would need and querydo cannot give it.
    unusable: Option<&'static str>,
}

/// `ProxyJump a,b` goes through `a`, then `b`. How `a` is reached is the business of its own
/// settings; those of `b` about that are not used, as in OpenSSH.
pub(crate) async fn route(name: &str, options: &TunnelOptions) -> Result<Route> {
    check_ssh_alias(name).map_err(config_error)?;
    let mut answers = vec![ask(name, None, None, options).await?];
    let mut command = None;
    loop {
        let first = &answers[0];
        if let Some(jumps) = &first.jump {
            let jumps: Vec<Jump> = jumps
                .split(',')
                .map(|spec| {
                    Jump::parse(spec)
                        .ok_or_else(|| config_error(format!("cannot read ProxyJump {spec:?}")))
                })
                .collect::<Result<_>>()?;
            if answers.len() + jumps.len() > MAX_HOPS {
                return Err(config_error(format!(
                    "{name} goes through more than {MAX_HOPS} servers; does a ProxyJump lead \
                     back to itself?"
                )));
            }
            for (index, jump) in jumps.iter().enumerate() {
                let answer = ask(&jump.host, jump.user.as_deref(), jump.port, options).await?;
                answers.insert(index, answer);
            }
        } else {
            if let Some(text) = &first.command {
                command = Some(first.expand_command(text)?);
            }
            break;
        }
    }
    let hops = answers
        .into_iter()
        .map(Answer::into_hop)
        .collect::<Result<_>>()?;
    Ok(Route { hops, command })
}

/// What OpenSSH makes of a name in `~/.ssh/config`, as the SSH tab shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameSettings {
    pub host: String,
    pub port: u16,
    pub user: String,
    /// The `IdentityFile`s on this computer: OpenSSH lists its default names even where there
    /// is no such file.
    pub key_files: Vec<PathBuf>,
    /// `ProxyJump`, as OpenSSH gives it.
    pub through: Option<String>,
    /// `ProxyCommand`, as the file gives it.
    pub command: Option<String>,
}

/// One `ssh -G` for `name`, which runs no `ProxyCommand`; a `Match exec` of the file runs, as
/// it does for `ssh` in a terminal.
pub async fn name_settings(name: &str, options: &TunnelOptions) -> Result<NameSettings> {
    check_ssh_alias(name).map_err(config_error)?;
    let answer = ask(name, None, None, options).await?;
    let key_files = answer
        .files
        .iter()
        .filter_map(|file| answer.expand_path(file))
        .map(|file| qd_core::expand_home(&file))
        .filter(|file| file.is_file())
        .collect();
    Ok(NameSettings {
        key_files,
        host: answer.host,
        port: answer.port,
        user: answer.user,
        through: answer.jump,
        command: answer.command,
    })
}

/// How deep OpenSSH follows `Include`.
const MAX_INCLUDE_DEPTH: usize = 16;

/// The names of the `Host` lines of `~/.ssh/config` and of the files it includes, sorted:
/// not patterns, and not names querydo refuses. `None` when there is no such file. Nothing is
/// run, and the settings under the names are not read: `ssh -G` works those out.
pub fn config_names(options: &TunnelOptions) -> Option<Vec<String>> {
    let ssh_dir = std::env::home_dir().map(|home| home.join(".ssh"));
    let file = config_file(options).or_else(|| Some(ssh_dir.as_ref()?.join("config")))?;
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return Some(Vec::new()),
    };
    let mut names = BTreeSet::new();
    names_in(&text, ssh_dir.as_deref(), 0, &mut names);
    Some(names.into_iter().collect())
}

/// `ssh_dir` is where `Include` finds a relative path, as OpenSSH does for the user's file.
fn names_in(text: &str, ssh_dir: Option<&Path>, depth: usize, names: &mut BTreeSet<String>) {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let end = line
            .find(|c: char| c.is_whitespace() || c == '=')
            .unwrap_or(line.len());
        let (keyword, rest) = line.split_at(end);
        let rest = rest.trim_start();
        let rest = rest.strip_prefix('=').unwrap_or(rest);
        if keyword.eq_ignore_ascii_case("host") {
            names.extend(
                words(rest)
                    .into_iter()
                    .filter(|name| check_ssh_alias(name).is_ok()),
            );
        } else if keyword.eq_ignore_ascii_case("include") && depth < MAX_INCLUDE_DEPTH {
            for pattern in words(rest) {
                for file in included(&pattern, ssh_dir) {
                    if let Ok(text) = std::fs::read_to_string(&file) {
                        names_in(&text, ssh_dir, depth + 1, names);
                    }
                }
            }
        }
    }
}

/// The words of a line, a pair of double quotes holding one with spaces; a `#` that starts a
/// word ends the line.
fn words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut chars = text.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        match chars.peek() {
            None | Some('#') => return words,
            Some('"') => {
                chars.next();
                words.push(chars.by_ref().take_while(|c| *c != '"').collect());
            }
            Some(_) => {
                let mut word = String::new();
                while let Some(c) = chars.next_if(|c| !c.is_whitespace()) {
                    word.push(c);
                }
                words.push(word);
            }
        }
    }
}

/// The files of one `Include` pattern, in the order OpenSSH reads them.
fn included(pattern: &str, ssh_dir: Option<&Path>) -> Vec<PathBuf> {
    let path = qd_core::expand_home(Path::new(pattern));
    let path = match ssh_dir {
        Some(dir) if path.is_relative() => dir.join(path),
        None if path.is_relative() => return Vec::new(),
        _ => path,
    };
    let Some(pattern) = path.to_str() else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = glob::glob(pattern)
        .map(|found| found.filter_map(std::result::Result::ok).collect())
        .unwrap_or_default();
    files.sort();
    files
}

/// The file read in place of `~/.ssh/config` and the system's one, when there is one.
fn config_file(options: &TunnelOptions) -> Option<PathBuf> {
    options.config_file.clone().or_else(|| {
        std::env::var_os("QD_SSH_CONFIG")
            .filter(|file| !file.is_empty())
            .map(PathBuf::from)
    })
}

async fn ask(
    name: &str,
    user: Option<&str>,
    port: Option<u16>,
    options: &TunnelOptions,
) -> Result<Answer> {
    let mut command = match &options.ssh_command {
        Some(path) => Command::new(path),
        None if cfg!(target_os = "macos") => Command::new("/usr/bin/ssh"),
        None => Command::new("ssh"),
    };
    if let Some(file) = config_file(options) {
        command.arg("-F").arg(file);
    }
    command.arg("-G");
    if let Some(user) = user {
        command.arg("-l").arg(user);
    }
    if let Some(port) = port {
        command.arg("-p").arg(port.to_string());
    }
    command.arg("--").arg(name).stdin(Stdio::null());
    let output = tokio::time::timeout(ANSWER_WAIT, detached(&mut command).output())
        .await
        .map_err(|_| {
            config_error(format!(
                "ssh -G {name} did not answer in {} s",
                ANSWER_WAIT.as_secs()
            ))
        })?
        .map_err(|err| {
            ssh_error(
                SshStage::NoCommand,
                SshHop::Last,
                format!("querydo cannot run ssh: {}", io_text(&err)),
            )
        })?;
    if !output.status.success() {
        let errors = String::from_utf8_lossy(&output.stderr);
        let why = errors
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with("Pseudo-terminal"))
            .unwrap_or("ssh -G failed");
        return Err(config_error(format!(
            "cannot read the settings of {name}: {why}"
        )));
    }
    let answer = parse(name, &String::from_utf8_lossy(&output.stdout));
    if answer.host.is_empty() || answer.user.is_empty() || answer.port == 0 {
        return Err(config_error(format!(
            "cannot read the settings of {name}: ssh -G gave no host, port or user"
        )));
    }
    if let Some(setting) = answer.unusable {
        return Err(config_error(format!(
            "{setting} is set for {name}, and querydo cannot use it"
        )));
    }
    Ok(answer)
}

fn parse(name: &str, text: &str) -> Answer {
    let mut answer = Answer {
        name: name.to_owned(),
        ..Answer::default()
    };
    for line in text.lines() {
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        let value = value.trim();
        let set = || (!value.is_empty() && value != "none").then(|| value.to_owned());
        match key {
            "hostname" => answer.host = value.to_owned(),
            "port" => answer.port = value.parse().unwrap_or(0),
            "user" => answer.user = value.to_owned(),
            "proxyjump" => answer.jump = set(),
            "proxycommand" => answer.command = set(),
            "identityfile" => answer.files.extend(set()),
            "identityagent" => answer.agent = Some(value.to_owned()),
            "identitiesonly" => answer.only_files = value == "yes",
            "hostkeyalias" => answer.key_alias = set(),
            "userknownhostsfile" => {
                let files = value.split_whitespace().filter(|file| *file != "none");
                answer.known_hosts = files.map(PathBuf::from).collect();
            }
            "certificatefile" if set().is_some() => answer.unusable = Some("CertificateFile"),
            "pkcs11provider" if set().is_some() => answer.unusable = Some("PKCS11Provider"),
            _ => {}
        }
    }
    answer
}

impl Answer {
    /// The tokens OpenSSH takes in a `ProxyCommand`.
    fn expand_command(&self, text: &str) -> Result<String> {
        expand(text, |token| match token {
            'h' => Some(self.host.clone()),
            'n' => Some(self.name.clone()),
            'p' => Some(self.port.to_string()),
            'r' => Some(self.user.clone()),
            _ => None,
        })
        .map_err(|token| {
            config_error(format!(
                "the ProxyCommand of {} has {token}, which it cannot have",
                self.name
            ))
        })
    }

    /// `None` for a path with a token querydo does not know: the key is then not tried, as one
    /// that does not exist.
    fn expand_path(&self, text: &str) -> Option<PathBuf> {
        let text = expand(text, |token| match token {
            'd' => std::env::home_dir().map(|home| home.to_string_lossy().into_owned()),
            'u' => std::env::var("USER").ok(),
            'h' => Some(self.host.clone()),
            'k' => Some(self.key_alias.clone().unwrap_or_else(|| self.name.clone())),
            'n' => Some(self.name.clone()),
            'p' => Some(self.port.to_string()),
            'r' => Some(self.user.clone()),
            _ => None,
        })
        .ok()?;
        Some(PathBuf::from(variables(&text)?))
    }

    fn into_hop(self) -> Result<Hop> {
        let agent = match self.agent.as_deref() {
            None | Some("" | "SSH_AUTH_SOCK") => ConfigAgent::Default,
            Some("none") => ConfigAgent::Off,
            Some(text) => {
                let name = text.strip_prefix('$').filter(|name| !name.starts_with('{'));
                let socket = match name {
                    Some(name) => std::env::var_os(name).map(PathBuf::from),
                    None => self.expand_path(text),
                };
                socket.map_or(ConfigAgent::Off, |socket| {
                    ConfigAgent::Socket(qd_core::expand_home(&socket))
                })
            }
        };
        let files = self
            .files
            .iter()
            .filter_map(|file| self.expand_path(file))
            .collect();
        Ok(Hop {
            login: Login::Config(ConfigLogin {
                files,
                agent,
                only_files: self.only_files,
            }),
            host: self.host,
            port: self.port,
            user: self.user,
            key_alias: self.key_alias,
            known_hosts: Some(self.known_hosts),
            name: Some(self.name),
        })
    }
}

/// Puts a value for each `%x`; `Err` names the token that has none.
fn expand(
    text: &str,
    value: impl Fn(char) -> Option<String>,
) -> std::result::Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('%') => out.push('%'),
            Some(token) => out.push_str(&value(token).ok_or_else(|| format!("%{token}"))?),
            None => return Err("a lone %".to_owned()),
        }
    }
    Ok(out)
}

/// `${NAME}` from the environment, as OpenSSH reads it in paths.
fn variables(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        let end = rest[start..].find('}')? + start;
        out.push_str(&rest[..start]);
        out.push_str(&std::env::var(&rest[start + 2..end]).ok()?);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// One server of a `ProxyJump`: `[user@]host[:port]`, also behind `ssh://`.
#[derive(Debug, PartialEq, Eq)]
struct Jump {
    user: Option<String>,
    host: String,
    port: Option<u16>,
}

impl Jump {
    fn parse(spec: &str) -> Option<Self> {
        let spec = spec.trim();
        let spec = spec.strip_prefix("ssh://").unwrap_or(spec);
        let spec = spec.strip_suffix('/').unwrap_or(spec);
        let (user, place) = match spec.rsplit_once('@') {
            Some((user, place)) => (Some(user.to_owned()), place),
            None => (None, spec),
        };
        let (host, port) = match place.strip_prefix('[') {
            Some(inner) => {
                let (host, after) = inner.split_once(']')?;
                (host, after.strip_prefix(':'))
            }
            // An address of IPv6 without brackets has no port.
            None => match place.split_once(':') {
                Some((host, port)) if !port.contains(':') => (host, Some(port)),
                _ => (place, None),
            },
        };
        let port = match port {
            Some(port) => Some(port.parse().ok().filter(|port| *port > 0)?),
            None => None,
        };
        check_ssh_alias(host).ok()?;
        Some(Self {
            user: user.filter(|user| !user.is_empty() && !user.starts_with('-')),
            host: host.to_owned(),
            port,
        })
    }
}

/// A command of the user's own file. It gets no terminal and a session of its own: Ctrl-C in
/// `qd` cancels the query, not the way to the server.
pub(crate) fn detached(command: &mut Command) -> &mut Command {
    command.kill_on_drop(true).env("PATH", search_path());
    // SAFETY: setsid is async-signal-safe and touches nothing shared with the parent.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        })
    }
}

/// An app opened from the Finder has only the system's folders in `PATH`, while the commands
/// of a `ProxyCommand` (`cloudflared`, `aws`) come from Homebrew or an installer.
fn search_path() -> OsString {
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin:/usr/sbin:/sbin".into());
    let mut folders: Vec<PathBuf> = std::env::split_paths(&path).collect();
    for folder in ["/opt/homebrew/bin", "/usr/local/bin"] {
        if !folders.iter().any(|known| known == Path::new(folder)) {
            folders.push(folder.into());
        }
    }
    std::env::join_paths(folders).unwrap_or(path)
}

fn config_error(message: impl Into<String>) -> Error {
    ssh_error(SshStage::Config, SshHop::Last, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWER: &str = "\
user deploy
hostname 10.0.3.4
port 2222
identitiesonly yes
proxyjump ops@bastion:2200,[fd00::5]:22
proxycommand none
identityagent /Users/me/Library/agent.sock
hostkeyalias acme
userknownhostsfile /Users/me/.ssh/known_hosts /Users/me/.ssh/known_hosts2
identityfile ~/.ssh/work key
identityfile ~/.ssh/id_%r
setting-of-a-later-openssh whatever
pkcs11provider none
";

    #[test]
    fn the_answer_of_ssh_is_read_line_by_line() {
        let answer = parse("acme-db", ANSWER);
        assert_eq!(
            answer,
            Answer {
                name: "acme-db".into(),
                host: "10.0.3.4".into(),
                port: 2222,
                user: "deploy".into(),
                jump: Some("ops@bastion:2200,[fd00::5]:22".into()),
                command: None,
                files: vec!["~/.ssh/work key".into(), "~/.ssh/id_%r".into()],
                agent: Some("/Users/me/Library/agent.sock".into()),
                only_files: true,
                key_alias: Some("acme".into()),
                known_hosts: vec![
                    "/Users/me/.ssh/known_hosts".into(),
                    "/Users/me/.ssh/known_hosts2".into(),
                ],
                unusable: None,
            }
        );
        let hop = answer.into_hop().expect("hop");
        assert_eq!(hop.key_place(), ("acme", 22));
        let Login::Config(login) = hop.login else {
            panic!("a login of the file");
        };
        assert_eq!(
            login.files,
            [
                PathBuf::from("~/.ssh/work key"),
                PathBuf::from("~/.ssh/id_deploy")
            ]
        );
        assert_eq!(
            login.agent,
            ConfigAgent::Socket("/Users/me/Library/agent.sock".into())
        );

        let provider = parse("acme-db", "pkcs11provider /opt/lib/token.so\n");
        assert_eq!(provider.unusable, Some("PKCS11Provider"));
    }

    #[test]
    fn which_agent_to_ask() {
        let agent = |value: &str| {
            let answer = parse("acme-db", &format!("identityagent {value}\n"));
            let Login::Config(login) = answer.into_hop().expect("hop").login else {
                panic!("a login of the file");
            };
            login.agent
        };
        assert_eq!(agent("SSH_AUTH_SOCK"), ConfigAgent::Default);
        assert_eq!(agent("none"), ConfigAgent::Off);
        // A variable that is not set names no agent, and the default one is not what was asked.
        assert_eq!(agent("$QD_TEST_NO_SUCH_VARIABLE"), ConfigAgent::Off);
        assert_eq!(agent("${QD_TEST_NO_SUCH_VARIABLE}/a"), ConfigAgent::Off);
        assert_eq!(
            agent("~/agent.sock"),
            ConfigAgent::Socket(qd_core::expand_home(Path::new("~/agent.sock")))
        );
    }

    #[test]
    fn the_servers_of_a_proxy_jump() {
        let jump = |user: Option<&str>, host: &str, port| {
            Some(Jump {
                user: user.map(str::to_owned),
                host: host.into(),
                port,
            })
        };
        assert_eq!(Jump::parse("bastion"), jump(None, "bastion", None));
        assert_eq!(
            Jump::parse(" ops@bastion:2200 "),
            jump(Some("ops"), "bastion", Some(2200))
        );
        assert_eq!(
            Jump::parse("ssh://ops@bastion:2200/"),
            jump(Some("ops"), "bastion", Some(2200))
        );
        assert_eq!(
            Jump::parse("ops@[fd00::5]:2200"),
            jump(Some("ops"), "fd00::5", Some(2200))
        );
        assert_eq!(Jump::parse("fd00::5"), jump(None, "fd00::5", None));
        assert_eq!(
            Jump::parse("me@example.com@bastion"),
            jump(Some("me@example.com"), "bastion", None)
        );
        for bad in [
            "",
            "-oProxyCommand=x",
            "a@-b",
            "bastion:0",
            "bastion:x",
            "[fd00::5",
        ] {
            assert_eq!(Jump::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn tokens_of_a_proxy_command() {
        let mut answer = parse("acme-db", "hostname 10.0.3.4\nport 22\nuser deploy\n");
        let expand = |text: &str| answer.expand_command(text);
        assert_eq!(
            expand("aws ssm --target %n %h:%p %r 100%%").expect("expand"),
            "aws ssm --target acme-db 10.0.3.4:22 deploy 100%"
        );
        for bad in ["nc %x", "nc %"] {
            assert!(
                matches!(
                    expand(bad),
                    Err(Error::Ssh {
                        stage: SshStage::Config,
                        ..
                    })
                ),
                "{bad}"
            );
        }
        answer.key_alias = Some("acme".into());
        assert_eq!(
            answer.expand_path("/keys/%k/%h"),
            Some("/keys/acme/10.0.3.4".into())
        );
        assert_eq!(answer.expand_path("/keys/%Z"), None);
    }

    #[test]
    fn commands_are_looked_for_where_installers_put_them() {
        let folders: Vec<PathBuf> = std::env::split_paths(&search_path()).collect();
        for folder in ["/opt/homebrew/bin", "/usr/local/bin"] {
            assert!(folders.contains(&folder.into()), "{folder}");
        }
    }
}
