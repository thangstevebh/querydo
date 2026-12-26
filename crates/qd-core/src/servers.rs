//! The servers of one database that hold the same data, and what a MongoDB address says of them:
//! `mongodb://` with several hosts, `mongodb+srv://`, and the options that change reading.

use std::collections::BTreeMap;
use std::fmt;
use std::net::Ipv6Addr;
use std::path::PathBuf;
use std::str::FromStr;

use crate::config::{decode, invalid};
use crate::{ConnectionConfig, Error, Result, TlsConfig, TlsMode};

/// How a client finds the server to read from when several hold the same data, and where the user
/// is kept. The default for a database whose [`Reach::server_set`](crate::Reach::server_set) is
/// false.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerSet {
    /// `host` is a name that DNS turns into the servers, and `port` is not used.
    pub srv: bool,
    /// Servers besides `host` and `port`.
    pub more: Vec<HostPort>,
    /// Read from the server reached, also when another one is the primary.
    pub direct: bool,
    /// The name the replica set must have; `None` takes any.
    pub name: Option<String>,
    /// The database the user was created in; `None` is `admin`, or what DNS says with `srv`.
    pub auth_database: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HostPort {
    pub host: String,
    /// `None` means [`Reach::default_port`](crate::Reach::default_port).
    pub port: Option<u16>,
}

pub(crate) const SRV_SCHEME: &str = "mongodb+srv";
/// Where a user is kept unless the address says otherwise.
const ADMIN: &str = "admin";

const TLS: &str = "tls";
const CA_FILE: &str = "tlsCAFile";
/// One PEM file with the client certificate and its key.
const CERT_AND_KEY: &str = "tlsCertificateKeyFile";
const ANY_CERTIFICATE: &str = "tlsAllowInvalidCertificates";
const ANY_NAME: &str = "tlsAllowInvalidHostnames";
const AUTH_DATABASE: &str = "authSource";
const SET_NAME: &str = "replicaSet";
const DIRECT: &str = "directConnection";
const MECHANISM: &str = "authMechanism";
/// Of querydo, as for every other database.
const CONNECT_TIMEOUT: &str = "connect_timeout";

/// Takes the hosts after the first out of a `mongodb://` address, which no URL parser reads.
pub(crate) fn split_hosts(input: &str) -> Result<(String, Vec<HostPort>)> {
    let Some((scheme, rest)) = input.split_once("://") else {
        return Ok((input.to_owned(), Vec::new()));
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let hosts_at = authority.rfind('@').map_or(0, |at| at + 1);
    let (user, hosts) = authority.split_at(hosts_at);
    let mut hosts = hosts.split(',');
    let first = hosts.next().unwrap_or_default();
    let more = hosts.map(host_port).collect::<Result<_>>()?;
    Ok((format!("{scheme}://{user}{first}{tail}"), more))
}

fn host_port(text: &str) -> Result<HostPort> {
    let mut server: HostPort = text.parse()?;
    server.host = decode(&server.host)?;
    Ok(server)
}

/// `host`, `host:port`, `[::1]` or `[::1]:27017`.
impl FromStr for HostPort {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        let problem =
            || invalid("each server is written host or host:port, with a comma between two");
        let (host, port) = match text.strip_prefix('[') {
            Some(rest) => {
                let (host, rest) = rest.split_once(']').ok_or_else(problem)?;
                let port = match rest {
                    "" => None,
                    rest => Some(rest.strip_prefix(':').ok_or_else(problem)?),
                };
                (host, port)
            }
            None => match text.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (text, None),
            },
        };
        let port = port
            .map(|port| port.parse::<u16>().ok().filter(|port| *port > 0))
            .map(|port| port.ok_or_else(problem))
            .transpose()?;
        if host.is_empty() {
            return Err(problem());
        }
        Ok(Self {
            host: host.to_owned(),
            port,
        })
    }
}

impl fmt::Display for HostPort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.host.parse::<Ipv6Addr>() {
            Ok(_) => write!(f, "[{}]", self.host)?,
            Err(_) => f.write_str(&self.host)?,
        }
        match self.port {
            Some(port) => write!(f, ":{port}"),
            None => Ok(()),
        }
    }
}

/// Moves the options of a MongoDB address into `config`, and returns the names of those that do not
/// change reading. Names are taken in any letter case, as MongoDB's own tools do.
pub(crate) fn take_options(
    config: &mut ConnectionConfig,
    srv: bool,
    more: Vec<HostPort>,
    mut options: BTreeMap<String, String>,
) -> Result<Vec<String>> {
    if srv && (config.port.is_some() || !more.is_empty()) {
        return Err(invalid(
            "a mongodb+srv address has one host name and no port: DNS names the servers",
        ));
    }
    let mut take = |name: &str| take(&mut options, name);
    if let Some(mechanism) = take(MECHANISM) {
        check_mechanism(&mechanism)?;
    }
    let old_name = take("ssl");
    let tls = flag(TLS, take(TLS).or(old_name))?;
    let any_certificate = flag(ANY_CERTIFICATE, take(ANY_CERTIFICATE))?;
    let any_name = flag(ANY_NAME, take(ANY_NAME))?;
    let insecure = flag("tlsInsecure", take("tlsInsecure"))?;
    let ca_file = take(CA_FILE).map(PathBuf::from);
    let certificate = take(CERT_AND_KEY).map(PathBuf::from);
    let checks_less = any_certificate == Some(true) || insecure == Some(true);
    // A TLS option without `tls=` turns TLS on, as in MongoDB's tools.
    let on = match tls {
        Some(on) => Some(on),
        None if srv || ca_file.is_some() || certificate.is_some() || checks_less => Some(true),
        None if any_name == Some(true) => Some(true),
        None => None,
    };
    config.tls = TlsConfig {
        mode: on.map(|on| match on {
            false => TlsMode::Disable,
            true if checks_less => TlsMode::Require,
            true if any_name == Some(true) => TlsMode::VerifyCa,
            true => TlsMode::VerifyFull,
        }),
        ca_file,
        client_cert: certificate.clone(),
        client_key: certificate,
        server_name: None,
    };
    let auth_database = match take(AUTH_DATABASE) {
        Some(name) if name.is_empty() => {
            return Err(invalid(format!("option `{AUTH_DATABASE}` is empty")));
        }
        // The keeper of a user who logs in with a certificate, which the driver knows.
        Some(name) if name == "$external" => None,
        Some(name) if name == ADMIN && !srv => None,
        Some(name) => Some(name),
        // MongoDB's rule: the database of the address keeps the user. With `srv` DNS may say.
        None if srv || config.user.is_none() => None,
        None => config.database.clone().filter(|name| name != ADMIN),
    };
    config.set = ServerSet {
        srv,
        more,
        direct: flag(DIRECT, take(DIRECT))?.unwrap_or(false),
        name: take(SET_NAME).filter(|name| !name.is_empty()),
        auth_database,
    };
    if config.set.direct && (srv || !config.set.more.is_empty()) {
        return Err(invalid(format!(
            "option `{DIRECT}` goes with one server, written as mongodb://host:port"
        )));
    }
    config.options = take(CONNECT_TIMEOUT)
        .map(|seconds| (CONNECT_TIMEOUT.to_owned(), seconds))
        .into_iter()
        .collect();
    Ok(options.into_keys().collect())
}

/// The ways to log in that need no code of another system.
fn check_mechanism(name: &str) -> Result<()> {
    match name.to_ascii_uppercase().as_str() {
        "DEFAULT" | "SCRAM-SHA-1" | "SCRAM-SHA-256" | "MONGODB-X509" => Ok(()),
        known @ ("MONGODB-AWS" | "MONGODB-OIDC" | "MONGODB-CR" | "GSSAPI" | "PLAIN") => {
            Err(invalid(format!(
                "querydo cannot log in with {known} yet; it can use a password or a client \
                 certificate"
            )))
        }
        _ => Err(invalid(format!(
            "option `{MECHANISM}` names no way to log in that MongoDB has"
        ))),
    }
}

fn take(options: &mut BTreeMap<String, String>, name: &str) -> Option<String> {
    let key = options
        .keys()
        .find(|key| key.eq_ignore_ascii_case(name))?
        .clone();
    options.remove(&key)
}

fn flag(name: &str, value: Option<String>) -> Result<Option<bool>, Error> {
    match value.as_deref() {
        None => Ok(None),
        Some("true") => Ok(Some(true)),
        Some("false") => Ok(Some(false)),
        Some(_) => Err(invalid(format!("option `{name}` takes true or false"))),
    }
}

/// What [`take_options`] reads back.
pub(crate) fn put_options(config: &ConnectionConfig, options: &mut BTreeMap<String, String>) {
    put_tls(&config.tls, options);
    let mut put = |name: &str, value: &str| {
        options.insert(name.to_owned(), value.to_owned());
    };
    let set = &config.set;
    match &set.auth_database {
        Some(name) => put(AUTH_DATABASE, name),
        None if !set.srv && config.user.is_some() && config.database.is_some() => {
            put(AUTH_DATABASE, ADMIN);
        }
        None => {}
    }
    if let Some(name) = &set.name {
        put(SET_NAME, name);
    }
    if set.direct {
        put(DIRECT, "true");
    }
}

pub(crate) fn put_tls(tls: &TlsConfig, options: &mut BTreeMap<String, String>) {
    let mut put = |name: &str, value: String| {
        options.insert(name.to_owned(), value);
    };
    match tls.mode {
        None => {}
        Some(TlsMode::Disable) => put(TLS, "false".into()),
        Some(mode) => {
            put(TLS, "true".into());
            match mode {
                TlsMode::Require => put(ANY_CERTIFICATE, "true".into()),
                TlsMode::VerifyCa => put(ANY_NAME, "true".into()),
                _ => {}
            }
        }
    }
    if let Some(path) = &tls.ca_file {
        put(CA_FILE, path.to_string_lossy().into_owned());
    }
    if let Some(path) = &tls.client_cert {
        put(CERT_AND_KEY, path.to_string_lossy().into_owned());
    }
}

#[cfg(test)]
mod tests {
    use secrecy::ExposeSecret;

    use super::*;
    use crate::Database;

    struct Read {
        config: ConnectionConfig,
        secret: Option<String>,
        ignored: Vec<String>,
    }

    fn read(url: &str) -> Read {
        let read = ConnectionConfig::read_url(url).unwrap_or_else(|error| panic!("{url}: {error}"));
        Read {
            config: read.config,
            secret: read.secret.map(|secret| secret.expose_secret().to_owned()),
            ignored: read.ignored,
        }
    }

    fn refused(url: &str) -> String {
        match ConnectionConfig::read_url(url) {
            Err(Error::InvalidConfig(message)) => {
                assert!(!message.contains("s3cret"), "{message}");
                message
            }
            Err(other) => panic!("{url}: {other}"),
            Ok(_) => panic!("{url} is taken"),
        }
    }

    fn at(host: &str, port: Option<u16>) -> HostPort {
        HostPort {
            host: host.into(),
            port,
        }
    }

    #[test]
    fn one_server() {
        let found = read("mongodb://qd:p%40ss@localhost:57017/shop?authSource=admin");
        assert_eq!(found.config.kind, Database::MongoDb);
        assert_eq!(found.config.host.as_deref(), Some("localhost"));
        assert_eq!(found.config.port, Some(57017));
        assert_eq!(found.config.user.as_deref(), Some("qd"));
        assert_eq!(found.config.database.as_deref(), Some("shop"));
        assert_eq!(found.config.set, ServerSet::default());
        assert_eq!(found.config.tls, TlsConfig::default());
        assert_eq!(found.secret.as_deref(), Some("p@ss"));
        assert_eq!(found.ignored, [""; 0]);

        let bare = read("mongodb://localhost");
        assert_eq!((bare.config.port, bare.config.user), (None, None));
        assert_eq!(bare.config.set, ServerSet::default());
    }

    #[test]
    fn several_servers() {
        let found = read(
            "mongodb://app:a,b@db1.internal,db2.internal:27018,[::1]:27019/shop?replicaSet=rs0",
        );
        assert_eq!(found.config.host.as_deref(), Some("db1.internal"));
        assert_eq!(found.config.port, None);
        assert_eq!(
            found.config.set.more,
            [at("db2.internal", Some(27018)), at("::1", Some(27019))]
        );
        assert_eq!(found.config.set.name.as_deref(), Some("rs0"));
        assert_eq!(found.config.database.as_deref(), Some("shop"));
        assert_eq!(found.secret.as_deref(), Some("a,b"));

        for url in [
            "mongodb://db1,/shop",
            "mongodb://db1,db2:port",
            "mongodb://db1,[::1/x",
            "mongodb://db1,:27017",
        ] {
            assert!(refused(url).starts_with("each server is written"), "{url}");
        }
    }

    #[test]
    fn a_server_reads_back_as_it_is_written() {
        for (text, server) in [
            ("db1.internal", at("db1.internal", None)),
            ("db1.internal:27018", at("db1.internal", Some(27018))),
            ("[::1]", at("::1", None)),
            ("[::1]:27019", at("::1", Some(27019))),
        ] {
            assert_eq!(text.parse::<HostPort>().unwrap(), server, "{text}");
            assert_eq!(server.to_string(), text);
        }
        for text in [
            "",
            ":27017",
            "db:",
            "db:0",
            "db:65536",
            "::1",
            "[::1",
            "[]",
            "[::1]27017",
        ] {
            assert!(text.parse::<HostPort>().is_err(), "{text}");
        }
    }

    #[test]
    fn dns_names_the_servers_of_an_srv_address() {
        let found = read(
            "mongodb+srv://app:s3cret@cluster0.ab1cd.example.com/shop?retryWrites=true&w=majority",
        );
        assert_eq!(found.config.kind, Database::MongoDb);
        assert!(found.config.set.srv);
        assert_eq!(
            found.config.host.as_deref(),
            Some("cluster0.ab1cd.example.com")
        );
        assert_eq!(found.config.set.auth_database, None);
        assert_eq!(found.config.tls.mode, Some(TlsMode::VerifyFull));
        assert_eq!(found.config.options, BTreeMap::new());
        assert_eq!(found.ignored, ["retryWrites", "w"]);
        assert_eq!(
            read("mongodb+srv://c.example.com/?tls=false")
                .config
                .tls
                .mode,
            Some(TlsMode::Disable)
        );
        // Kept: DNS may name another database.
        assert_eq!(
            read("mongodb+srv://a@c.example.com/?authSource=admin")
                .config
                .set
                .auth_database
                .as_deref(),
            Some("admin")
        );
        for url in [
            "mongodb+srv://a:s3cret@c.example.com:27017",
            "mongodb+srv://a:s3cret@c.example.com,d.example.com",
        ] {
            assert_eq!(
                refused(url),
                "a mongodb+srv address has one host name and no port: DNS names the servers"
            );
        }
    }

    /// As MongoDB reads an address: without `authSource` the user is in the database it names.
    #[test]
    fn where_the_user_was_created() {
        let auth = |url: &str| read(url).config.set.auth_database;
        assert_eq!(auth("mongodb://a@db/shop"), Some("shop".into()));
        assert_eq!(auth("mongodb://a@db/admin"), None);
        assert_eq!(auth("mongodb://a@db"), None);
        assert_eq!(auth("mongodb://db/shop"), None);
        assert_eq!(
            auth("mongodb://a@db/shop?authsource=users"),
            Some("users".into())
        );
        assert_eq!(auth("mongodb://a@db/shop?authSource=admin"), None);
        assert_eq!(auth("mongodb://db/?authSource=$external"), None);
        assert_eq!(auth("mongodb+srv://a@db.example.com/shop"), None);
        assert_eq!(
            refused("mongodb://a:s3cret@db/shop?authSource="),
            "option `authSource` is empty"
        );
    }

    #[test]
    fn tls_options_of_mongodb() {
        let mode = |options: &str| read(&format!("mongodb://db/?{options}")).config.tls.mode;
        for (options, expected) in [
            ("tls=false", TlsMode::Disable),
            ("ssl=true", TlsMode::VerifyFull),
            ("TLS=true", TlsMode::VerifyFull),
            (
                "tls=true&tlsAllowInvalidCertificates=true",
                TlsMode::Require,
            ),
            ("tls=true&tlsInsecure=true", TlsMode::Require),
            ("tls=true&tlsAllowInvalidHostnames=true", TlsMode::VerifyCa),
            (
                "tls=true&tlsAllowInvalidHostnames=false",
                TlsMode::VerifyFull,
            ),
            ("tlsCAFile=/ca.pem", TlsMode::VerifyFull),
            ("tls=false&tlsAllowInvalidHostnames=true", TlsMode::Disable),
        ] {
            assert_eq!(mode(options), Some(expected), "{options}");
        }
        let files = read("mongodb://db/?tls=true&tlsCAFile=~/ca.pem&tlsCertificateKeyFile=/me.pem");
        assert_eq!(files.config.tls.ca_file, Some("~/ca.pem".into()));
        assert_eq!(files.config.tls.client_cert, Some("/me.pem".into()));
        assert_eq!(files.config.tls.client_key, Some("/me.pem".into()));
        assert_eq!(
            refused("mongodb://db/?tls=yes"),
            "option `tls` takes true or false"
        );
        assert!(
            refused("mongodb://db/?tlsCertificateKeyFilePassword=s3cret")
                .contains("holds a secret")
        );
    }

    #[test]
    fn ways_to_log_in() {
        for name in ["SCRAM-SHA-256", "SCRAM-SHA-1", "MONGODB-X509"] {
            let found = read(&format!("mongodb://db/?authMechanism={name}"));
            assert_eq!(found.ignored, [""; 0], "{name}");
        }
        assert_eq!(
            refused("mongodb://key:s3cret@db/?authMechanism=MONGODB-AWS"),
            "querydo cannot log in with MONGODB-AWS yet; it can use a password or a client \
             certificate"
        );
        assert_eq!(
            refused("mongodb://db/?authMechanism=s3cret"),
            "option `authMechanism` names no way to log in that MongoDB has"
        );
    }

    #[test]
    fn one_server_only() {
        assert!(
            read("mongodb://db/?directConnection=true")
                .config
                .set
                .direct
        );
        assert!(
            !read("mongodb://db/?directConnection=false")
                .config
                .set
                .direct
        );
        for url in [
            "mongodb://a,b/?directConnection=true",
            "mongodb+srv://c.example.com/?directConnection=true",
        ] {
            assert!(refused(url).contains("goes with one server"), "{url}");
        }
    }

    #[test]
    fn options_that_do_not_change_reading_are_named_not_kept() {
        let found = read(
            "mongodb://db/?appName=x&compressors=zstd&connect_timeout=3&readPreference=secondary",
        );
        assert_eq!(found.ignored, ["appName", "compressors", "readPreference"]);
        assert_eq!(
            found.config.options,
            BTreeMap::from([("connect_timeout".to_owned(), "3".to_owned())])
        );
        let sql = ConnectionConfig::read_url("postgres://db/x?application_name=y").unwrap();
        assert_eq!(sql.ignored, [""; 0]);
    }

    #[test]
    fn an_address_reads_back_as_the_same_connection() {
        for url in [
            "mongodb://localhost",
            "mongodb://qd@localhost:57017/shop?authSource=admin",
            "mongodb://qd@localhost:57017/shop?authSource=users&directConnection=true",
            "mongodb://a%40b@db1,db2:27018,[::1]:27019/x?authSource=x&replicaSet=rs0",
            "mongodb+srv://app@cluster0.ab1cd.example.com/shop?tls=true",
            "mongodb://db?tls=true&tlsAllowInvalidHostnames=true&tlsCAFile=%2Fca%20b.pem",
            "mongodb://db?tls=true&tlsCertificateKeyFile=%2Fme.pem",
            "mongodb://db?connect_timeout=3&tls=false",
        ] {
            let config = read(url).config;
            assert_eq!(config.to_url(), url);
            assert_eq!(read(&config.to_url()).config, config, "{url}");
        }
    }

    #[test]
    fn no_error_and_no_debug_text_holds_the_password() {
        let read = ConnectionConfig::read_url("mongodb://a:s3cret@db1,db2/x").unwrap();
        assert!(!format!("{:?}", read).contains("s3cret"));
        assert!(!read.config.to_url().contains("s3cret"));
        refused("mongodb://a:s3cret@db1,db2:s3cret/x");
        refused("mongodb://a:s3cret@db/x#y");
        refused("mongodb://a:s3cret@db/x?password=other");
    }
}
