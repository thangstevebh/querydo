use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv6Addr};
use std::path::{Path, PathBuf};

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use secrecy::SecretString;
use url::{Host, Url};

use crate::servers::{self, ServerSet};
use crate::{Database, Error, Login, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DbKind {
    Postgres,
    /// MySQL and MariaDB alike; which one is known only after connecting ([`ServerInfo`]).
    MySql,
    Sqlite,
    SqlServer,
}

impl DbKind {
    pub const ALL: [Self; 4] = [Self::Postgres, Self::MySql, Self::Sqlite, Self::SqlServer];

    /// The products of the kind, as people write them.
    pub fn products(self) -> &'static [&'static str] {
        match self {
            Self::Postgres => &["PostgreSQL"],
            Self::MySql => &["MySQL", "MariaDB"],
            Self::Sqlite => &["SQLite"],
            Self::SqlServer => &["SQL Server"],
        }
    }

    /// The product as people write it; `MySQL` stands for MariaDB too.
    pub fn name(self) -> &'static str {
        self.products()[0]
    }

    /// The release line of a version the server reports: `18.1` → `18` for PostgreSQL,
    /// `11.8.3-MariaDB` → `11.8` for the others.
    pub fn release(self, version: &str) -> &str {
        let end = version
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(version.len());
        let number = version[..end].trim_end_matches('.');
        let parts = if self == Self::Postgres { 1 } else { 2 };
        match number.match_indices('.').nth(parts - 1) {
            Some((at, _)) => &number[..at],
            None if number.is_empty() => version,
            None => number,
        }
    }

    /// The word for each of the [`products`](Self::products), in the same order: the scheme of
    /// its URLs, and what a flag takes.
    pub fn schemes(self) -> &'static [&'static str] {
        match self {
            Self::Postgres => &["postgres"],
            Self::MySql => &["mysql", "mariadb"],
            Self::Sqlite => &["sqlite"],
            Self::SqlServer => &["sqlserver"],
        }
    }

    /// Takes the [`schemes`](Self::schemes), and the other names people write in URLs.
    pub fn from_scheme(scheme: &str) -> Option<Self> {
        match scheme {
            "postgresql" => Some(Self::Postgres),
            "mssql" => Some(Self::SqlServer),
            _ => Self::ALL
                .into_iter()
                .find(|kind| kind.schemes().contains(&scheme)),
        }
    }
}

/// Where and how to connect. It has no secret field, so printing, logging or saving it leaks
/// nothing; the password travels beside it as a [`SecretString`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionConfig {
    pub kind: Database,
    pub host: Option<String>,
    /// `None` means the driver uses [`Reach::default_port`](crate::Reach::default_port).
    pub port: Option<u16>,
    pub database: Option<String>,
    pub user: Option<String>,
    /// SQLite only.
    pub path: Option<PathBuf>,
    /// Driver-specific settings such as `application_name`. The TLS options of a URL go to
    /// [`tls`](Self::tls) instead.
    pub options: BTreeMap<String, String>,
    /// The session refuses writes: the driver turns the server's read-only mode on and closes the
    /// session when the server reports it turned off. Never part of a URL.
    pub read_only: bool,
    /// Reach the database through SSH. Drivers never see it: the engine opens the tunnel and hands
    /// them a config pointing at its local port. Never part of a URL.
    pub ssh: Option<SshRoute>,
    pub tls: TlsConfig,
    pub set: ServerSet,
}

/// What an address says: [`ConnectionConfig::read_url`].
#[derive(Debug)]
pub struct UrlRead {
    pub config: ConnectionConfig,
    pub secret: Option<SecretString>,
    /// Options left out because they do not change reading, for the shell to name.
    pub ignored: Vec<String>,
}

/// TLS with the database.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TlsConfig {
    /// `None`: no mode was chosen, as in a connection saved by an old version or a URL without
    /// `sslmode`; the connection goes without TLS. A shell making a new connection fills it with
    /// [`TlsMode::default_for`].
    pub mode: Option<TlsMode>,
    /// Trust only the CAs in this PEM file; `None` trusts the CAs of the system (the macOS keychain,
    /// `/etc/ssl/certs` on Linux).
    pub ca_file: Option<PathBuf>,
    /// A client certificate and its key (PEM), when the server asks for one.
    pub client_cert: Option<PathBuf>,
    pub client_key: Option<PathBuf>,
    /// The name the certificate must be for, when `host` is not the server's own: the engine sets
    /// it to the database host when it points `host` at an SSH tunnel. Never saved, never part of a
    /// URL.
    pub server_name: Option<String>,
}

impl TlsConfig {
    pub fn mode(&self) -> TlsMode {
        self.mode.unwrap_or(TlsMode::Disable)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TlsMode {
    Disable,
    /// TLS when the server takes it; the certificate is not checked.
    Prefer,
    /// Always TLS; the certificate is not checked.
    Require,
    /// The certificate must come from a trusted CA, for any host name.
    VerifyCa,
    /// The certificate must come from a trusted CA and be for the host connected to.
    VerifyFull,
}

impl TlsMode {
    pub const ALL: [Self; 5] = [
        Self::Disable,
        Self::Prefer,
        Self::Require,
        Self::VerifyCa,
        Self::VerifyFull,
    ];

    /// The mode of a new connection: none to this machine, a full check anywhere else. `host` is
    /// the database's, also when the connection goes through SSH.
    pub fn default_for(host: Option<&str>) -> Self {
        let local = match host {
            None => true,
            Some(host) => {
                host.starts_with('/')
                    || host.eq_ignore_ascii_case("localhost")
                    || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
            }
        };
        if local {
            Self::Disable
        } else {
            Self::VerifyFull
        }
    }

    /// The name in `connections.toml`, and in a PostgreSQL URL's `sslmode`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disable => "disable",
            Self::Prefer => "prefer",
            Self::Require => "require",
            Self::VerifyCa => "verify-ca",
            Self::VerifyFull => "verify-full",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.as_str() == name)
    }

    /// MySQL's `ssl_mode` names this mode so.
    fn mysql_name(self) -> &'static str {
        match self {
            Self::Disable => "DISABLED",
            Self::Prefer => "PREFERRED",
            Self::Require => "REQUIRED",
            Self::VerifyCa => "VERIFY_CA",
            Self::VerifyFull => "VERIFY_IDENTITY",
        }
    }

    pub fn checks_certificate(self) -> bool {
        matches!(self, Self::VerifyCa | Self::VerifyFull)
    }
}

/// The TLS a connection got, for the line after Test Connection and the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsInfo {
    /// `TLS 1.3`, `TLS 1.2`.
    pub version: String,
    /// As the driver can learn it: rustls's name on PostgreSQL (`TLS13_AES_256_GCM_SHA384`),
    /// the server's OpenSSL name on MySQL (`TLS_AES_256_GCM_SHA384`).
    pub cipher: String,
    /// The certificate was checked against a trusted CA ([`TlsMode::checks_certificate`]).
    pub verified: bool,
}

/// `~` and `~/…` as the shell reads them; `~user` is left alone.
pub fn expand_home(path: &Path) -> PathBuf {
    let Ok(rest) = path.strip_prefix("~") else {
        return path.to_owned();
    };
    match std::env::home_dir() {
        Some(home) => home.join(rest),
        None => path.to_owned(),
    }
}

/// The way to the database over SSH. Like [`ConnectionConfig`] it has no secret field; the
/// passwords and passphrases travel beside it as [`SecretString`]s.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SshRoute {
    Server(SshConfig),
    /// A `Host` of `~/.ssh/config`, fit for [`check_ssh_alias`]. Only the name is kept: what
    /// OpenSSH makes of it is asked for on every connect.
    Alias(String),
}

impl SshRoute {
    /// The server that forwards to the database, as the user wrote it.
    pub fn host(&self) -> &str {
        match self {
            Self::Server(server) => &server.host,
            Self::Alias(name) => name,
        }
    }

    pub fn server(&self) -> Option<&SshConfig> {
        match self {
            Self::Server(server) => Some(server),
            Self::Alias(_) => None,
        }
    }
}

impl From<SshConfig> for SshRoute {
    fn from(server: SshConfig) -> Self {
        Self::Server(server)
    }
}

/// Whether `name` may be handed to `ssh` as a host: it goes on a command line, and into the
/// `ProxyCommand` of the user's own file as `%n`. OpenSSH refuses the same characters since 9.6.
pub fn check_ssh_alias(name: &str) -> std::result::Result<(), &'static str> {
    if name.is_empty() {
        return Err("the name in ~/.ssh/config is empty");
    }
    if name.starts_with('-') {
        return Err("a name in ~/.ssh/config cannot start with `-`");
    }
    let unfit = |c: char| c.is_whitespace() || c.is_control() || "'`\"$\\;&<>|(){}*?!,".contains(c);
    if name.contains(unfit) {
        return Err("a name in ~/.ssh/config has no spaces, quotes, wildcards or shell characters");
    }
    Ok(())
}

/// One SSH server, behind another one when `jump` is set.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SshConfig {
    pub host: String,
    /// `None` means [`SshConfig::DEFAULT_PORT`].
    pub port: Option<u16>,
    pub user: String,
    pub auth: SshAuth,
    /// The server to go through first; `host` is as seen from there.
    pub jump: Option<Box<SshConfig>>,
}

impl SshConfig {
    pub const DEFAULT_PORT: u16 = 22;

    pub fn port(&self) -> u16 {
        self.port.unwrap_or(Self::DEFAULT_PORT)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SshAuth {
    /// The secret is the password; the server may ask for it by keyboard-interactive.
    Password,
    /// A private key file, kept as written: a leading `~` is expanded when connecting. The
    /// secret, if any, is its passphrase.
    Key { path: PathBuf },
    /// The keys of the agent at `SSH_AUTH_SOCK`.
    Agent,
}

/// The MySQL and MariaDB option that turns reading `FLOAT` in full off: `on` (the default) or
/// `off`.
pub const EXACT_FLOATS: &str = "exact_floats";

impl ConnectionConfig {
    pub fn new(kind: impl Into<Database>) -> Self {
        Self {
            kind: kind.into(),
            host: None,
            port: None,
            database: None,
            user: None,
            path: None,
            options: BTreeMap::new(),
            read_only: false,
            ssh: None,
            tls: TlsConfig::default(),
            set: ServerSet::default(),
        }
    }

    /// Whether a `FLOAT` reads with every digit it holds. Only MySQL and MariaDB can be told
    /// otherwise, with [`EXACT_FLOATS`] `off`: their server then writes it in 6 digits.
    pub fn exact_floats(&self) -> bool {
        !self
            .kind
            .sql()
            .is_some_and(|kind| kind.capabilities().exact_floats_option)
            || self
                .options
                .get(EXACT_FLOATS)
                .is_none_or(|value| value != "off")
    }

    /// Reads `postgres://`, `postgresql://`, `mysql://`, `mariadb://`, `sqlserver://`, `mssql://`,
    /// `qdrant://`, `mongodb://`, `mongodb+srv://` and `sqlite:` URLs. A Qdrant URL holds its API key
    /// where a password goes: `qdrant://:KEY@host`.
    ///
    /// Error messages quote only the scheme and option names, never values: the input may
    /// hold the password.
    pub fn from_url(input: &str) -> Result<(Self, Option<SecretString>)> {
        Self::read_url(input).map(|read| (read.config, read.secret))
    }

    /// As [`from_url`](Self::from_url), with the options that were left out.
    pub fn read_url(input: &str) -> Result<UrlRead> {
        let input = input.trim();
        let mongodb = input.split_once("://").is_some_and(|(scheme, _)| {
            Database::from_scheme(&scheme.to_ascii_lowercase()) == Some(Database::MongoDb)
        });
        let (first, more) = if mongodb {
            servers::split_hosts(input)?
        } else {
            (input.to_owned(), Vec::new())
        };
        let url = Url::parse(&first).map_err(|err| invalid(format!("not a URL: {err}")))?;
        let kind = Database::from_scheme(url.scheme()).ok_or_else(|| {
            invalid(format!(
                "unknown scheme `{}`; expected postgres, postgresql, mysql, mariadb, sqlserver, \
                 mssql, sqlite, qdrant, mongodb or mongodb+srv",
                url.scheme()
            ))
        })?;
        if url.fragment().is_some() {
            return Err(invalid(
                "the URL has a `#` part; write `#` in a password as %23",
            ));
        }
        let (mut options, query_password) = parse_query(url.query())?;
        let mut config = Self::new(kind);
        if !mongodb {
            config.tls = take_tls(kind, &mut options)?;
            config.options = std::mem::take(&mut options);
        }

        if kind == DbKind::Sqlite {
            config.path = Some(sqlite_path(&url)?);
            if query_password.is_some() {
                return Err(invalid("SQLite takes no password"));
            }
            return Ok(UrlRead {
                config,
                secret: None,
                ignored: Vec::new(),
            });
        }

        if !url.has_authority() {
            return Err(invalid(format!(
                "expected {}://[user[:password]@]host[:port][/database]",
                url.scheme()
            )));
        }
        config.host = host(&url)?;
        config.port = url.port();
        config.user = non_empty(decode(url.username())?);
        config.database = non_empty(decode(url.path().trim_start_matches('/'))?);
        let reach = kind.reach();
        if config.user.is_some() && reach.login == Login::ApiKey {
            return Err(invalid(format!(
                "{} URLs hold no user name; the API key goes where a password does: {}://:KEY@host",
                kind.name(),
                url.scheme()
            )));
        }
        if config.database.is_some() && !reach.names_database {
            return Err(invalid(format!(
                "{} URLs name no database: {}://host[:port]",
                kind.name(),
                url.scheme()
            )));
        }
        let password = match (url.password(), query_password) {
            (Some(_), Some(_)) => {
                return Err(invalid(
                    "the password is given twice, before `@` and as an option",
                ));
            }
            (Some(encoded), None) => Some(SecretString::from(decode(encoded)?)),
            (None, from_query) => from_query,
        };
        let ignored = if mongodb {
            let srv = url.scheme() == servers::SRV_SCHEME;
            servers::take_options(&mut config, srv, more, options)?
        } else {
            Vec::new()
        };
        Ok(UrlRead {
            config,
            secret: password,
            ignored,
        })
    }

    /// The URL that [`from_url`](Self::from_url) reads back as this config. It never holds a
    /// password, since the config has none, nor [`read_only`](Self::read_only),
    /// [`ssh`](Self::ssh) or [`TlsConfig::server_name`].
    pub fn to_url(&self) -> String {
        let scheme = match self.set.srv {
            true => servers::SRV_SCHEME,
            false => self.kind.schemes()[0],
        };
        let mut url = format!("{scheme}:");
        if self.kind == DbKind::Sqlite {
            let path = self
                .path
                .as_deref()
                .map(|path| path.to_string_lossy())
                .unwrap_or_default();
            if path.starts_with('/') {
                url.push_str("//");
            }
            url.extend(utf8_percent_encode(&path, PATH));
        } else {
            url.push_str("//");
            if let Some(user) = &self.user {
                url.extend(utf8_percent_encode(user, COMPONENT));
                url.push('@');
            }
            push_place(&mut url, self.host.as_deref(), self.port);
            for server in &self.set.more {
                url.push(',');
                push_place(&mut url, Some(&server.host), server.port);
            }
            if let Some(database) = &self.database {
                url.push('/');
                url.extend(utf8_percent_encode(database, COMPONENT));
            }
        }
        let mut options = self.options.clone();
        if self.kind.reach().server_set {
            servers::put_options(self, &mut options);
        } else {
            put_tls(self.kind, &self.tls, &mut options);
        }
        for (i, (key, value)) in options.iter().enumerate() {
            url.push(if i == 0 { '?' } else { '&' });
            url.extend(utf8_percent_encode(key, COMPONENT));
            url.push('=');
            url.extend(utf8_percent_encode(value, COMPONENT));
        }
        url
    }
}

fn push_place(url: &mut String, host: Option<&str>, port: Option<u16>) {
    match host {
        Some(host) if host.parse::<Ipv6Addr>().is_ok() => {
            let _ = write!(url, "[{host}]");
        }
        Some(host) => url.extend(utf8_percent_encode(host, COMPONENT)),
        None => {}
    }
    if let Some(port) = port {
        let _ = write!(url, ":{port}");
    }
}

/// Everything but the unreserved characters of RFC 3986, so any text survives a trip through
/// [`decode`].
const COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');
/// SQLite paths keep `/` and `:` readable: `sqlite:///tmp/app.db`, `sqlite::memory:`.
const PATH: &AsciiSet = &COMPONENT.remove(b'/').remove(b':');

/// Where the session's transaction stands after its last statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionStatus {
    Idle,
    Active,
    /// PostgreSQL: a statement of the open transaction failed, and the server refuses every
    /// statement but `ROLLBACK` until the transaction ends.
    Failed,
}

/// Product name and version the server reports at connect time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInfo {
    /// `PostgreSQL`, `MySQL`, `MariaDB`, `SQLite`, `SQL Server`, `Qdrant` or `MongoDB`.
    pub product: String,
    /// As the server reports it, e.g. `18.1` or `11.8.3-MariaDB-ubu2404`.
    pub version: String,
    /// `None` without TLS.
    pub tls: Option<TlsInfo>,
}

pub(crate) fn invalid(message: impl Into<String>) -> Error {
    Error::InvalidConfig(message.into())
}

pub(crate) fn decode(encoded: &str) -> Result<String> {
    percent_decode_str(encoded)
        .decode_utf8()
        .map(|text| text.into_owned())
        .map_err(|_| invalid("the URL has %-encoded bytes that are not UTF-8"))
}

fn non_empty(text: String) -> Option<String> {
    (!text.is_empty()).then_some(text)
}

fn host(url: &Url) -> Result<Option<String>> {
    Ok(match url.host() {
        None | Some(Host::Domain("")) => None,
        // Decoded so `%2Fvar%2Frun%2Fpostgresql` names a Unix socket directory.
        Some(Host::Domain(domain)) => Some(decode(domain)?),
        Some(Host::Ipv4(addr)) => Some(addr.to_string()),
        Some(Host::Ipv6(addr)) => Some(addr.to_string()),
    })
}

fn sqlite_path(url: &Url) -> Result<PathBuf> {
    const FORMS: &str =
        "SQLite URLs hold a file path only: sqlite:///absolute/path.db or sqlite:relative/path.db";
    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
        return Err(invalid(FORMS));
    }
    if url.cannot_be_a_base() {
        let path = decode(url.path())?;
        if path.is_empty() {
            return Err(invalid(FORMS));
        }
        return Ok(PathBuf::from(path));
    }
    url.to_file_path().map_err(|()| invalid(FORMS))
}

/// The TLS options of a URL, under the names of the database's own client (`sslmode` of libpq,
/// `ssl_mode` of `mysql`), so a URL copied from the database's docs works.
struct TlsNames {
    mode: &'static str,
    ca: &'static str,
    cert: &'static str,
    key: &'static str,
}

fn tls_names(kind: Database) -> Option<TlsNames> {
    match kind {
        Database::Sql(DbKind::Postgres) | Database::Qdrant => Some(TlsNames {
            mode: "sslmode",
            ca: "sslrootcert",
            cert: "sslcert",
            key: "sslkey",
        }),
        Database::Sql(DbKind::MySql) => Some(TlsNames {
            mode: "ssl_mode",
            ca: "ssl_ca",
            cert: "ssl_cert",
            key: "ssl_key",
        }),
        Database::Sql(DbKind::Sqlite | DbKind::SqlServer) | Database::MongoDb => None,
    }
}

/// SQL Server's options, under the names of its .NET client (ADO.NET), any letter case.
const SQLSERVER_ENCRYPT: &str = "encrypt";
const SQLSERVER_TRUST: &str = "trustServerCertificate";
const SQLSERVER_CA: &str = "trustServerCertificateCA";

fn take_tls(kind: Database, options: &mut BTreeMap<String, String>) -> Result<TlsConfig> {
    if kind == DbKind::SqlServer {
        return take_sqlserver_tls(options);
    }
    let Some(names) = tls_names(kind) else {
        return Ok(TlsConfig::default());
    };
    let offered = kind.reach().tls_modes;
    let mysql = kind == DbKind::MySql;
    let mode = match options.remove(names.mode) {
        None => None,
        Some(value) => Some(
            offered
                .iter()
                .copied()
                .find(|mode| match mysql {
                    true => mode.mysql_name().eq_ignore_ascii_case(&value),
                    false => mode.as_str() == value,
                })
                .ok_or_else(|| {
                    let mut taken: Vec<&str> = offered
                        .iter()
                        .map(|mode| match mysql {
                            true => mode.mysql_name(),
                            false => mode.as_str(),
                        })
                        .collect();
                    let last = taken.pop().unwrap_or_default();
                    invalid(format!(
                        "option `{}` takes {} or {last}",
                        names.mode,
                        taken.join(", ")
                    ))
                })?,
        ),
    };
    let ca_file = options
        .remove(names.ca)
        // libpq 16: the system's CAs, which is what no file means here.
        .filter(|path| !(kind == DbKind::Postgres && path == "system"))
        .map(PathBuf::from);
    let client_cert = options.remove(names.cert).map(PathBuf::from);
    let client_key = options.remove(names.key).map(PathBuf::from);
    if client_cert.is_some() != client_key.is_some() {
        return Err(invalid(format!(
            "options `{}` and `{}` go together",
            names.cert, names.key
        )));
    }
    if client_cert.is_some() && !kind.reach().client_certificate {
        return Err(invalid(format!(
            "{} connections show no client certificate; leave out `{}` and `{}`",
            kind.name(),
            names.cert,
            names.key
        )));
    }
    Ok(TlsConfig {
        mode,
        ca_file,
        client_cert,
        client_key,
        server_name: None,
    })
}

/// `encrypt=false` is no TLS, `encrypt=true` the full check, `trustServerCertificate=true` with it
/// TLS without a check.
fn take_sqlserver_tls(options: &mut BTreeMap<String, String>) -> Result<TlsConfig> {
    let flag = |options: &mut BTreeMap<String, String>, name: &str| {
        take_any_case(options, name)
            .map(|value| match value.to_ascii_lowercase().as_str() {
                "true" => Ok(true),
                "false" => Ok(false),
                _ => Err(invalid(format!("option `{name}` takes true or false"))),
            })
            .transpose()
    };
    let encrypt = flag(options, SQLSERVER_ENCRYPT)?;
    let trust = flag(options, SQLSERVER_TRUST)?;
    let mode = match (encrypt, trust) {
        (None, None) => None,
        (Some(false), None | Some(false)) => Some(TlsMode::Disable),
        (Some(true), None | Some(false)) => Some(TlsMode::VerifyFull),
        (Some(true), Some(true)) => Some(TlsMode::Require),
        (_, Some(_)) => {
            return Err(invalid(format!(
                "option `{SQLSERVER_TRUST}` goes with `{SQLSERVER_ENCRYPT}=true`"
            )));
        }
    };
    Ok(TlsConfig {
        mode,
        ca_file: take_any_case(options, SQLSERVER_CA).map(PathBuf::from),
        ..TlsConfig::default()
    })
}

fn take_any_case(options: &mut BTreeMap<String, String>, name: &str) -> Option<String> {
    let key = options
        .keys()
        .find(|key| key.eq_ignore_ascii_case(name))?
        .clone();
    options.remove(&key)
}

fn put_tls(kind: Database, tls: &TlsConfig, options: &mut BTreeMap<String, String>) {
    if kind == DbKind::SqlServer {
        let flags: &[(&str, &str)] = match tls.mode {
            Some(TlsMode::Disable) => &[(SQLSERVER_ENCRYPT, "false")],
            Some(TlsMode::Require) => &[(SQLSERVER_ENCRYPT, "true"), (SQLSERVER_TRUST, "true")],
            Some(TlsMode::VerifyFull) => &[(SQLSERVER_ENCRYPT, "true")],
            // Not modes of SQL Server (`Reach::tls_modes`); stores refuse them.
            Some(TlsMode::Prefer | TlsMode::VerifyCa) | None => &[],
        };
        for (key, value) in flags {
            options.insert((*key).into(), (*value).into());
        }
        if let Some(path) = &tls.ca_file {
            options.insert(SQLSERVER_CA.into(), path.to_string_lossy().into_owned());
        }
        return;
    }
    if kind.reach().server_set {
        return servers::put_tls(tls, options);
    }
    let Some(names) = tls_names(kind) else {
        return;
    };
    if let Some(mode) = tls.mode {
        let name = match kind {
            Database::Sql(DbKind::MySql) => mode.mysql_name(),
            _ => mode.as_str(),
        };
        options.insert(names.mode.into(), name.into());
    }
    for (key, path) in [
        (names.ca, &tls.ca_file),
        (names.cert, &tls.client_cert),
        (names.key, &tls.client_key),
    ] {
        if let Some(path) = path {
            options.insert(key.into(), path.to_string_lossy().into_owned());
        }
    }
}

impl TlsConfig {
    /// These settings as the options of a URL of `kind`, to tell the user what to write:
    /// `sslmode=require`, `encrypt=false`.
    pub fn url_options(&self, kind: Database) -> String {
        let mut options = BTreeMap::new();
        put_tls(kind, self, &mut options);
        let options: Vec<String> = options
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect();
        options.join("&")
    }
}

/// Splits `key=value&…` by hand: `form_urlencoded` would turn `+` in a password into a space.
fn parse_query(query: Option<&str>) -> Result<(BTreeMap<String, String>, Option<SecretString>)> {
    let mut options = BTreeMap::new();
    let mut password = None;
    for pair in query
        .unwrap_or("")
        .split('&')
        .filter(|pair| !pair.is_empty())
    {
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| invalid("every option needs a value: key=value"))?;
        let key = decode(key)?;
        let value = decode(value)?;
        if key == "password" {
            if password.is_some() {
                return Err(invalid("option `password` is given twice"));
            }
            password = Some(SecretString::from(value));
            continue;
        }
        if key.to_ascii_lowercase().contains("password") {
            return Err(invalid(format!(
                "option `{key}` holds a secret; only the connection password can be given"
            )));
        }
        match options.entry(key) {
            Entry::Occupied(entry) => {
                return Err(invalid(format!("option `{}` is given twice", entry.key())));
            }
            Entry::Vacant(entry) => {
                entry.insert(value);
            }
        }
    }
    Ok((options, password))
}

#[cfg(test)]
mod tests {
    use super::*;
    use secrecy::ExposeSecret;

    fn parse(input: &str) -> (ConnectionConfig, Option<String>) {
        let (config, password) = ConnectionConfig::from_url(input).unwrap();
        (config, password.map(|p| p.expose_secret().to_owned()))
    }

    #[test]
    fn releases_are_the_numbers_people_name() {
        for (version, kind, release) in [
            ("18.1 (Debian 18.1-1.pgdg13+1)", DbKind::Postgres, "18"),
            ("17", DbKind::Postgres, "17"),
            ("8.4.7", DbKind::MySql, "8.4"),
            ("11.8.3-MariaDB-ubu2404", DbKind::MySql, "11.8"),
            ("16.0.4135.4", DbKind::SqlServer, "16.0"),
            ("devel", DbKind::Postgres, "devel"),
        ] {
            assert_eq!(kind.release(version), release, "{version}");
        }
    }

    fn parse_err(input: &str) -> String {
        match ConnectionConfig::from_url(input) {
            Err(Error::InvalidConfig(message)) => message,
            other => panic!("expected InvalidConfig, got {other:?}"),
        }
    }

    fn options(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn home_is_expanded_only_at_the_start() {
        let home = std::env::home_dir().unwrap();
        assert_eq!(expand_home(Path::new("~/.ssh/id")), home.join(".ssh/id"));
        assert_eq!(expand_home(Path::new("~")), home);
        assert_eq!(expand_home(Path::new("/k/~/id")), PathBuf::from("/k/~/id"));
        assert_eq!(
            expand_home(Path::new("~other/id")),
            PathBuf::from("~other/id")
        );
    }

    #[test]
    fn new_connections_check_tls_unless_the_database_is_on_this_machine() {
        for local in [
            None,
            Some("localhost"),
            Some("LocalHost"),
            Some("127.0.0.1"),
            Some("127.0.0.53"),
            Some("::1"),
            Some("/var/run/postgresql"),
        ] {
            assert_eq!(TlsMode::default_for(local), TlsMode::Disable, "{local:?}");
        }
        for remote in [
            "db.example.com",
            "10.0.3.12",
            "192.168.1.5",
            "fd00::5",
            "postgres",
            "localhost.example.com",
        ] {
            assert_eq!(
                TlsMode::default_for(Some(remote)),
                TlsMode::VerifyFull,
                "{remote}"
            );
        }
    }

    #[test]
    fn tls_options_of_a_url_go_to_the_tls_settings() {
        let (config, _) = parse(
            "postgres://qd@db.example.com/x?sslmode=verify-ca&sslrootcert=~/rds.pem&\
             sslcert=me.crt&sslkey=me.key&application_name=qd",
        );
        assert_eq!(config.options, options(&[("application_name", "qd")]));
        assert_eq!(
            config.tls,
            TlsConfig {
                mode: Some(TlsMode::VerifyCa),
                ca_file: Some("~/rds.pem".into()),
                client_cert: Some("me.crt".into()),
                client_key: Some("me.key".into()),
                server_name: None,
            }
        );

        let names = [
            ("disable", TlsMode::Disable),
            ("prefer", TlsMode::Prefer),
            ("require", TlsMode::Require),
            ("verify-ca", TlsMode::VerifyCa),
            ("verify-full", TlsMode::VerifyFull),
        ];
        for (name, mode) in names {
            let (config, _) = parse(&format!("postgres://db/x?sslmode={name}"));
            assert_eq!(config.tls.mode, Some(mode));
            assert_eq!(TlsMode::from_name(name), Some(mode));
            assert_eq!(mode.as_str(), name);
        }
        let names = [
            ("DISABLED", TlsMode::Disable),
            ("preferred", TlsMode::Prefer),
            ("Required", TlsMode::Require),
            ("VERIFY_CA", TlsMode::VerifyCa),
            ("verify_identity", TlsMode::VerifyFull),
        ];
        for (name, mode) in names {
            let (config, _) = parse(&format!("mysql://db/x?ssl_mode={name}"));
            assert_eq!(config.tls.mode, Some(mode), "{name}");
            assert!(config.options.is_empty());
        }
        let (config, _) = parse("mariadb://db/x?ssl_ca=%2Fca.pem&ssl_cert=c&ssl_key=k");
        assert_eq!(config.tls.mode, None);
        assert_eq!(config.tls.ca_file, Some("/ca.pem".into()));
        assert_eq!(config.tls.client_key, Some("k".into()));
    }

    #[test]
    fn a_url_without_tls_options_chooses_no_mode() {
        let (config, _) = parse("postgres://qd@db.example.com/x");
        assert_eq!(config.tls, TlsConfig::default());
        assert_eq!(config.tls.mode(), TlsMode::Disable);
        let (config, _) = parse("postgres://db/x?sslrootcert=system");
        assert_eq!(config.tls.ca_file, None);
    }

    #[test]
    fn tls_options_of_another_database_stay_options() {
        let (config, _) = parse("mysql://db/x?sslmode=require");
        assert_eq!(config.tls.mode, None);
        assert_eq!(config.options, options(&[("sslmode", "require")]));
        let (config, _) = parse("postgres://db/x?ssl_mode=REQUIRED");
        assert_eq!(config.options, options(&[("ssl_mode", "REQUIRED")]));
        let (config, _) = parse("sqlite:app.db?sslmode=require");
        assert_eq!(config.tls, TlsConfig::default());
        assert_eq!(config.options, options(&[("sslmode", "require")]));
    }

    #[test]
    fn bad_tls_options_are_rejected() {
        assert_eq!(
            parse_err("postgres://db/x?sslmode=allow"),
            "option `sslmode` takes disable, prefer, require, verify-ca or verify-full"
        );
        assert_eq!(
            parse_err("postgres://db/x?sslmode=VERIFY-FULL"),
            "option `sslmode` takes disable, prefer, require, verify-ca or verify-full"
        );
        assert_eq!(
            parse_err("mysql://db/x?ssl_mode=verify-full"),
            "option `ssl_mode` takes DISABLED, PREFERRED, REQUIRED, VERIFY_CA or VERIFY_IDENTITY"
        );
        assert_eq!(
            parse_err("postgres://db/x?sslcert=me.crt"),
            "options `sslcert` and `sslkey` go together"
        );
        assert_eq!(
            parse_err("mysql://db/x?ssl_key=me.key"),
            "options `ssl_cert` and `ssl_key` go together"
        );
    }

    #[test]
    fn tls_settings_write_back_under_the_names_of_the_database() {
        let mut config = ConnectionConfig::new(DbKind::MySql);
        config.host = Some("db".into());
        config.tls = TlsConfig {
            mode: Some(TlsMode::VerifyFull),
            ca_file: Some("/certs/ca.pem".into()),
            client_cert: None,
            client_key: None,
            server_name: Some("db.internal".into()),
        };
        assert_eq!(
            config.to_url(),
            "mysql://db?ssl_ca=%2Fcerts%2Fca.pem&ssl_mode=VERIFY_IDENTITY"
        );
        let (again, _) = parse(&config.to_url());
        assert_eq!(again.tls.server_name, None, "never part of a URL");
        assert_eq!(again.tls.mode, Some(TlsMode::VerifyFull));
    }

    #[test]
    fn only_the_checking_modes_check_the_certificate() {
        let checking: Vec<_> = TlsMode::ALL
            .into_iter()
            .filter(|mode| mode.checks_certificate())
            .collect();
        assert_eq!(checking, [TlsMode::VerifyCa, TlsMode::VerifyFull]);
    }

    #[test]
    fn ssh_settings_stay_out_of_the_url() {
        let (mut config, _) = parse("postgres://qd@10.0.3.12/orders");
        let ssh = SshConfig {
            host: "bastion.example.com".into(),
            port: None,
            user: "deploy".into(),
            auth: SshAuth::Agent,
            jump: None,
        };
        assert_eq!(ssh.port(), 22);
        assert_eq!(
            SshConfig {
                port: Some(2222),
                ..ssh.clone()
            }
            .port(),
            2222
        );
        config.ssh = Some(ssh.into());
        let url = config.to_url();
        assert_eq!(url, "postgres://qd@10.0.3.12/orders");
        assert_eq!(parse(&url).0.ssh, None);
    }

    #[test]
    fn a_name_for_ssh_is_no_flag_and_no_shell_text() {
        for fine in [
            "acme-db",
            "10.0.3.4",
            "db.acme.example",
            "a_b",
            "fe80::1%en0",
            "Šálek",
        ] {
            assert_eq!(check_ssh_alias(fine), Ok(()), "{fine}");
        }
        for unfit in [
            "",
            "-oProxyCommand=x",
            "-",
            "a b",
            "a\tb",
            "a\nb",
            "a;b",
            "$(x)",
            "`x`",
            "a|b",
            "a&b",
            "a>b",
            "'a'",
            "\"a\"",
            "a\\b",
            "*",
            "acme-*",
            "db?",
            "!db",
            "a,b",
            "\u{7f}",
            "a\u{a0}b",
        ] {
            assert!(check_ssh_alias(unfit).is_err(), "{unfit:?}");
        }
    }

    #[test]
    fn postgres_url() {
        let (config, password) = parse(
            "postgres://qd:qd_test@127.0.0.1:55432/qd_test?sslmode=disable&application_name=qd",
        );
        assert_eq!(
            config,
            ConnectionConfig {
                kind: DbKind::Postgres.into(),
                host: Some("127.0.0.1".into()),
                port: Some(55432),
                database: Some("qd_test".into()),
                user: Some("qd".into()),
                path: None,
                options: options(&[("application_name", "qd")]),
                read_only: false,
                ssh: None,
                tls: TlsConfig {
                    mode: Some(TlsMode::Disable),
                    ..TlsConfig::default()
                },
                set: ServerSet::default(),
            }
        );
        assert_eq!(password.as_deref(), Some("qd_test"));
    }

    #[test]
    fn a_scheme_for_each_product() {
        for kind in DbKind::ALL {
            assert_eq!(kind.products().len(), kind.schemes().len(), "{kind:?}");
            assert_eq!(kind.products()[0], kind.name());
            for scheme in kind.schemes() {
                assert_eq!(DbKind::from_scheme(scheme), Some(kind), "{scheme}");
            }
        }
        assert_eq!(DbKind::from_scheme("postgresql"), Some(DbKind::Postgres));
        assert_eq!(DbKind::from_scheme("mssql"), Some(DbKind::SqlServer));
        assert_eq!(DbKind::from_scheme("oracle"), None);
        assert_eq!(DbKind::from_scheme(""), None);
    }

    #[test]
    fn tls_settings_as_the_options_a_user_writes() {
        for kind in Database::ALL {
            assert_eq!(TlsConfig::default().url_options(kind), "", "{kind:?}");
            for &mode in kind.reach().tls_modes {
                let tls = TlsConfig {
                    mode: Some(mode),
                    ca_file: Some("/c/a b.pem".into()),
                    ..TlsConfig::default()
                };
                let written = tls.url_options(kind);
                let path = if kind.reach().names_database {
                    "/x"
                } else {
                    ""
                };
                let url = format!("{}://db{path}?{written}", kind.schemes()[0]);
                let (config, _) = parse(&url);
                assert_eq!(config.tls, tls, "{url}");
            }
        }
        let full = TlsConfig {
            mode: Some(TlsMode::VerifyFull),
            ..TlsConfig::default()
        };
        assert_eq!(full.url_options(DbKind::Sqlite.into()), "");
    }

    #[test]
    fn postgresql_scheme_and_missing_parts() {
        let (config, password) = parse("postgresql://db.example.com");
        assert_eq!(config.kind, DbKind::Postgres);
        assert_eq!(config.host.as_deref(), Some("db.example.com"));
        assert_eq!(config.port, None);
        assert_eq!(config.user, None);
        assert_eq!(config.database, None);
        assert_eq!(password, None);
        assert_eq!(config.kind.reach().default_port, Some(5432));

        let (config, _) = parse("postgres:///qd_test");
        assert_eq!(config.host, None);
        assert_eq!(config.database.as_deref(), Some("qd_test"));
    }

    #[test]
    fn percent_encoded_parts_are_decoded() {
        let (config, password) =
            parse("postgres://us%40er:p%40ss%3Aw%2Fd+1@db.example.com/my%20db");
        assert_eq!(config.user.as_deref(), Some("us@er"));
        assert_eq!(password.as_deref(), Some("p@ss:w/d+1"));
        assert_eq!(config.database.as_deref(), Some("my db"));
    }

    #[test]
    fn password_option_becomes_the_secret() {
        let (config, password) =
            parse("postgres://qd@localhost/qd_test?password=a+b%26c&sslmode=require");
        assert_eq!(password.as_deref(), Some("a+b&c"));
        assert!(config.options.is_empty());
        assert_eq!(config.tls.mode, Some(TlsMode::Require));
    }

    #[test]
    fn ipv6_and_socket_hosts() {
        let (config, _) = parse("postgres://[::1]:5432/qd_test");
        assert_eq!(config.host.as_deref(), Some("::1"));
        assert_eq!(config.port, Some(5432));

        let (config, _) = parse("postgres://%2Fvar%2Frun%2Fpostgresql/qd_test");
        assert_eq!(config.host.as_deref(), Some("/var/run/postgresql"));
    }

    #[test]
    fn mysql_and_mariadb_urls() {
        let (config, password) = parse("mysql://root@localhost:53306/qd_test");
        assert_eq!(config.kind, DbKind::MySql);
        assert_eq!(config.host.as_deref(), Some("localhost"));
        assert_eq!(config.port, Some(53306));
        assert_eq!(config.user.as_deref(), Some("root"));
        assert_eq!(config.database.as_deref(), Some("qd_test"));
        assert_eq!(password, None);

        let (config, password) = parse("mariadb://qd:qd_test@127.0.0.1:53307/qd_test");
        assert_eq!(config.kind, DbKind::MySql);
        assert_eq!(config.port, Some(53307));
        assert_eq!(password.as_deref(), Some("qd_test"));
        assert_eq!(config.kind.reach().default_port, Some(3306));
    }

    #[test]
    #[cfg(unix)]
    fn sqlite_absolute_path() {
        let (config, password) = parse("sqlite:///tmp/qd%20test.db");
        assert_eq!(config.kind, DbKind::Sqlite);
        assert_eq!(config.path, Some(PathBuf::from("/tmp/qd test.db")));
        assert_eq!(config.host, None);
        assert_eq!(password, None);
        assert_eq!(config.kind.reach().default_port, None);

        let (config, _) = parse("sqlite:/tmp/qd.db");
        assert_eq!(config.path, Some(PathBuf::from("/tmp/qd.db")));
    }

    #[test]
    fn sqlite_relative_path_and_memory() {
        let (config, _) = parse("sqlite:data/app.db?mode=ro");
        assert_eq!(config.path, Some(PathBuf::from("data/app.db")));
        assert_eq!(config.options, options(&[("mode", "ro")]));

        let (config, _) = parse("sqlite::memory:");
        assert_eq!(config.path, Some(PathBuf::from(":memory:")));
    }

    #[test]
    fn sqlserver_urls() {
        let (config, password) = parse("sqlserver://qd:qd_test@127.0.0.1:51433/qd_test");
        assert_eq!(config.kind, DbKind::SqlServer);
        assert_eq!(config.host.as_deref(), Some("127.0.0.1"));
        assert_eq!(config.port, Some(51433));
        assert_eq!(config.user.as_deref(), Some("qd"));
        assert_eq!(config.database.as_deref(), Some("qd_test"));
        assert_eq!(password.as_deref(), Some("qd_test"));
        assert_eq!(config.kind.reach().default_port, Some(1433));

        let (config, _) = parse("mssql://sa@db.example.com");
        assert_eq!(config.kind, DbKind::SqlServer);
        assert_eq!(config.to_url(), "sqlserver://sa@db.example.com");
    }

    #[test]
    fn qdrant_urls_hold_the_key_where_a_password_goes() {
        let (config, key) = parse("qdrant://:k%40y@127.0.0.1:56333?sslmode=verify-ca");
        assert_eq!(config.kind, Database::Qdrant);
        assert_eq!(config.host.as_deref(), Some("127.0.0.1"));
        assert_eq!(config.port, Some(56333));
        assert_eq!(config.user, None);
        assert_eq!(config.database, None);
        assert_eq!(config.tls.mode, Some(TlsMode::VerifyCa));
        assert!(config.options.is_empty());
        assert_eq!(key.as_deref(), Some("k@y"));
        assert_eq!(
            config.to_url(),
            "qdrant://127.0.0.1:56333?sslmode=verify-ca"
        );

        let (config, key) = parse("qdrant://vectors.example.com?password=k");
        assert_eq!(config.port, None);
        assert_eq!(config.kind.reach().default_port, Some(6333));
        assert_eq!(key.as_deref(), Some("k"));
        let (_, key) = parse("qdrant://localhost");
        assert_eq!(key, None);
    }

    #[test]
    fn a_qdrant_url_has_no_user_database_prefer_or_client_certificate() {
        let user = parse_err("qdrant://me:secret@localhost");
        assert_eq!(
            user,
            "Qdrant URLs hold no user name; the API key goes where a password does: \
             qdrant://:KEY@host"
        );
        assert_eq!(
            parse_err("qdrant://:secret@localhost/products"),
            "Qdrant URLs name no database: qdrant://host[:port]"
        );
        assert_eq!(
            parse_err("qdrant://localhost?sslmode=prefer"),
            "option `sslmode` takes disable, require, verify-ca or verify-full"
        );
        assert_eq!(
            parse_err("qdrant://localhost?sslcert=me.crt&sslkey=me.key"),
            "Qdrant connections show no client certificate; leave out `sslcert` and `sslkey`"
        );
        assert_eq!(
            parse_err("qdrant://localhost?sslkey=me.key"),
            "options `sslcert` and `sslkey` go together"
        );
        assert!(parse_err("qdrant:localhost").starts_with("expected qdrant://"));
        for message in [user, parse_err("qdrant://:secret@localhost/products")] {
            assert!(
                !message.contains("secret") && !message.contains("me:"),
                "{message}"
            );
        }
    }

    #[test]
    fn sqlserver_tls_options_use_the_names_of_its_dotnet_client() {
        for (query, mode) in [
            ("encrypt=false", TlsMode::Disable),
            (
                "encrypt=false&trustServerCertificate=false",
                TlsMode::Disable,
            ),
            ("encrypt=true", TlsMode::VerifyFull),
            (
                "Encrypt=True&TrustServerCertificate=False",
                TlsMode::VerifyFull,
            ),
            ("encrypt=true&trustServerCertificate=true", TlsMode::Require),
            ("ENCRYPT=TRUE&trustservercertificate=TRUE", TlsMode::Require),
        ] {
            let (config, _) = parse(&format!("sqlserver://db/x?{query}&app=qd"));
            assert_eq!(config.tls.mode, Some(mode), "{query}");
            assert_eq!(config.options, options(&[("app", "qd")]), "{query}");
        }
        let (config, _) = parse("sqlserver://db/x?encrypt=true&trustServerCertificateCA=~/ca.pem");
        assert_eq!(config.tls.ca_file, Some("~/ca.pem".into()));
        let (config, _) = parse("sqlserver://db/x");
        assert_eq!(config.tls, TlsConfig::default());
        let (config, _) = parse("sqlserver://db/x?sslmode=require&ssl_ca=c");
        assert_eq!(config.tls, TlsConfig::default());
        assert_eq!(
            config.options,
            options(&[("ssl_ca", "c"), ("sslmode", "require")])
        );
    }

    #[test]
    fn bad_sqlserver_tls_options_are_rejected() {
        assert_eq!(
            parse_err("sqlserver://db/x?encrypt=strict"),
            "option `encrypt` takes true or false"
        );
        assert_eq!(
            parse_err("sqlserver://db/x?encrypt=true&trustServerCertificate=1"),
            "option `trustServerCertificate` takes true or false"
        );
        for query in [
            "trustServerCertificate=true",
            "trustServerCertificate=false",
            "encrypt=false&trustServerCertificate=true",
        ] {
            assert_eq!(
                parse_err(&format!("sqlserver://db/x?{query}")),
                "option `trustServerCertificate` goes with `encrypt=true`",
                "{query}"
            );
        }
    }

    #[test]
    fn sqlserver_tls_settings_write_back_as_its_options() {
        let mut config = ConnectionConfig::new(DbKind::SqlServer);
        config.host = Some("db".into());
        for (mode, url) in [
            (TlsMode::Disable, "sqlserver://db?encrypt=false"),
            (
                TlsMode::Require,
                "sqlserver://db?encrypt=true&trustServerCertificate=true",
            ),
            (TlsMode::VerifyFull, "sqlserver://db?encrypt=true"),
            (TlsMode::Prefer, "sqlserver://db"),
            (TlsMode::VerifyCa, "sqlserver://db"),
        ] {
            config.tls.mode = Some(mode);
            assert_eq!(config.to_url(), url, "{mode:?}");
        }
        config.tls = TlsConfig {
            mode: Some(TlsMode::VerifyFull),
            ca_file: Some("/c/ca.pem".into()),
            client_cert: Some("/c/me.pem".into()),
            client_key: Some("/c/me.key".into()),
            server_name: Some("db.internal".into()),
        };
        assert_eq!(
            config.to_url(),
            "sqlserver://db?encrypt=true&trustServerCertificateCA=%2Fc%2Fca.pem"
        );
    }

    #[test]
    fn bad_urls_are_rejected() {
        assert_eq!(
            parse_err("oracle://sa@localhost/xe"),
            "unknown scheme `oracle`; expected postgres, postgresql, mysql, mariadb, sqlserver, \
             mssql, sqlite, qdrant, mongodb or mongodb+srv"
        );
        assert!(parse_err("localhost:5432").contains("unknown scheme `localhost`"));
        assert!(parse_err("not a url").starts_with("not a URL"));
        assert!(parse_err("postgres://qd@localhost:99999/qd_test").starts_with("not a URL"));
        assert!(parse_err("postgres:qd_test").starts_with("expected postgres://"));
        assert!(parse_err("sqlite://app.db").starts_with("SQLite URLs hold a file path only"));
        assert!(parse_err("sqlite://qd@localhost/tmp/app.db").starts_with("SQLite URLs"));
        assert!(parse_err("sqlite:").starts_with("SQLite URLs"));
        assert_eq!(
            parse_err("sqlite:app.db?password=x"),
            "SQLite takes no password"
        );
        assert!(parse_err("postgres://qd@localhost/qd_test#x").contains("`#`"));
        assert!(parse_err("postgres://qd@localhost/qd_test?flag").contains("key=value"));
        assert_eq!(
            parse_err("postgres://localhost/qd_test?sslmode=require&sslmode=disable"),
            "option `sslmode` is given twice"
        );
        assert!(parse_err("postgres://localhost/qd_test?password=a&password=b").contains("twice"));
        assert!(parse_err("postgres://qd:a@localhost/qd_test?password=b").contains("twice"));
        assert!(parse_err("postgres://localhost/qd_test?sslpassword=x").contains("`sslpassword`"));
        assert!(parse_err("postgres://qd:%FF@localhost/qd_test").contains("UTF-8"));
    }

    #[test]
    fn to_url_reads_back_as_the_same_config() {
        for input in [
            "postgres://qd@127.0.0.1:55432/qd_test?application_name=qd&sslmode=disable",
            "postgres://db.example.com",
            "postgres:///qd_test",
            "postgres://us%40er@db.example.com/my%20db",
            "postgres://dvo%C5%99%C3%A1k@localhost/%E1%BA%85_k%C3%A1va",
            "postgres://[::1]:5432/qd_test",
            "postgres://%2Fvar%2Frun%2Fpostgresql/qd_test",
            "postgres://localhost/qd_test?application_name=a%26b%3Dc%20d%2B",
            "postgres://db.example.com/x?sslcert=%2Fc%2Fme.crt&sslkey=%2Fc%2Fme.key&sslmode=verify-full&sslrootcert=%2Fc%2Fca.pem",
            "mysql://root@localhost:53306/qd_test",
            "mysql://db.example.com/x?ssl_ca=ca.pem&ssl_mode=VERIFY_CA",
            "sqlserver://qd@127.0.0.1:51433/qd_test",
            "sqlserver://db.example.com/x?encrypt=true&trustServerCertificate=true",
            "sqlserver://db.example.com/x?encrypt=true&trustServerCertificateCA=%2Fc%2Fca.pem",
            "sqlite:///tmp/qd%20test.db",
            "sqlite:data/app.db?mode=ro",
            "sqlite::memory:",
            "qdrant://localhost:56333?sslmode=verify-full&sslrootcert=%2Fc%2Fca.pem",
            "qdrant://db.example.com?sslmode=require",
            "qdrant://[::1]",
        ] {
            let (config, _) = parse(input);
            let url = config.to_url();
            let (again, password) = parse(&url);
            assert_eq!(again, config, "{input} -> {url}");
            assert_eq!(password, None);
        }
    }

    #[test]
    fn read_only_stays_out_of_urls() {
        let (mut config, _) = parse("postgres://qd@127.0.0.1:55432/qd_test");
        assert!(!config.read_only);
        let plain = config.to_url();
        config.read_only = true;
        assert_eq!(config.to_url(), plain);
        let (config, _) = parse("postgres://qd@localhost/qd_test?read_only=true");
        assert!(!config.read_only, "a URL never turns the flag on");
    }

    #[test]
    fn to_url_is_plain_where_it_can_be() {
        let (config, _) = parse("postgresql://qd:secret@127.0.0.1:55432/qd_test?sslmode=disable");
        assert_eq!(
            config.to_url(),
            "postgres://qd@127.0.0.1:55432/qd_test?sslmode=disable"
        );
        let (config, _) = parse("mariadb://qd@localhost/qd_test");
        assert_eq!(config.to_url(), "mysql://qd@localhost/qd_test");
        let (config, _) = parse("sqlite:///Users/me/notes.db");
        assert_eq!(config.to_url(), "sqlite:///Users/me/notes.db");
        assert_eq!(
            ConnectionConfig::new(DbKind::Postgres).to_url(),
            "postgres://"
        );
    }

    #[test]
    fn password_never_shows_in_debug_or_errors() {
        const MARKER: &str = "pw-MARKER-7f3a";
        let (config, password) =
            ConnectionConfig::from_url(&format!("postgres://qd:{MARKER}@localhost/qd_test"))
                .unwrap();
        assert!(!format!("{config:?}").contains(MARKER));
        let password = password.unwrap();
        assert_eq!(password.expose_secret(), MARKER);
        assert!(!format!("{password:?}").contains(MARKER));

        let (config, password) =
            ConnectionConfig::from_url(&format!("mysql://localhost/qd_test?password={MARKER}"))
                .unwrap();
        assert!(!format!("{config:?}").contains(MARKER));
        assert!(!format!("{password:?}").contains(MARKER));

        for bad in [
            format!("postgres://qd:{MARKER}@localhost:99999/qd_test"),
            format!("postgres://qd:{MARKER}@localhost/qd_test#frag"),
            format!("postgres://qd:{MARKER}@localhost/qd_test?password={MARKER}"),
            format!("postgres://qd:{MARKER}@localhost/qd_test?{MARKER}"),
            format!("postgres://localhost/qd_test?sslpassword={MARKER}"),
            format!("oracle://qd:{MARKER}@localhost/xe"),
            format!("sqlserver://qd:{MARKER}@localhost/x?encrypt=maybe"),
            format!("sqlite://qd:{MARKER}@localhost/tmp/app.db"),
            format!("sqlite:app.db?password={MARKER}"),
            MARKER.to_string(),
        ] {
            let err = ConnectionConfig::from_url(&bad).unwrap_err();
            assert!(!err.to_string().contains(MARKER), "{err}");
            assert!(!format!("{err:?}").contains(MARKER), "{err:?}");
        }
    }

    #[test]
    fn only_mysql_can_read_floats_short() {
        let (config, _) = parse("mysql://db/x");
        assert!(config.exact_floats());
        let (config, _) = parse("mariadb://db/x?exact_floats=on");
        assert!(config.exact_floats());
        let (config, _) = parse("mysql://db/x?exact_floats=off");
        assert_eq!(
            config.options.get(EXACT_FLOATS).map(String::as_str),
            Some("off")
        );
        assert!(!config.exact_floats());
        let (config, _) = parse("postgres://db/x?exact_floats=off");
        assert!(config.exact_floats());
        assert!(ConnectionConfig::new(DbKind::Sqlite).exact_floats());
    }
}
