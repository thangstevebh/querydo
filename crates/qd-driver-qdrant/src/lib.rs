//! Qdrant, read only, through its HTTP API: eight requests that read, over HTTP/1.1 on TCP or TLS.
//! No other crate of querydo speaks HTTP.

use std::time::Duration;

use qd_core::{
    CollectionInfo, ConnectionConfig, Database, Error, FormFilter, NotForm, Result, ServerInfo,
    TextMatch,
};
use qd_driver::{BoxFuture, PointDriver, PointSession};
use secrecy::SecretString;

mod answer;
mod body;
mod columns;
mod filter;
mod http;
mod json;
mod map;
mod read;
mod session;

pub use read::MOST_TIES;

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub struct QdrantDriver;

impl PointDriver for QdrantDriver {
    fn database(&self) -> Database {
        Database::Qdrant
    }

    fn connect<'a>(
        &'a self,
        config: &'a ConnectionConfig,
        secret: Option<&'a SecretString>,
    ) -> BoxFuture<'a, Result<Box<dyn PointSession>>> {
        Box::pin(async move {
            let session = session::QdrantSession::connect(config, secret).await?;
            Ok(Box::new(session) as Box<dyn PointSession>)
        })
    }

    fn text_match(&self, server: &ServerInfo, info: &CollectionInfo, key: &str) -> TextMatch {
        filter::text_match(&server.version, info, key)
    }

    fn filter_json(&self, form: &FormFilter) -> String {
        filter::to_json(form)
    }

    fn filter_form(
        &self,
        info: &CollectionInfo,
        json: &str,
    ) -> std::result::Result<FormFilter, NotForm> {
        filter::to_form(info, json)
    }
}

/// `1.20.4`, `v1.10.1-dev` as numbers.
fn version(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.trim().trim_start_matches('v').split(['.', '-', '+']);
    let mut next = || -> Option<u64> { parts.next()?.parse().ok() };
    Some((next()?, next()?, next().unwrap_or(0)))
}

/// Options other than `connect_timeout` are refused by name, never by value.
fn target(config: &ConnectionConfig) -> Result<http::Target> {
    let invalid = |message: String| Err(Error::InvalidConfig(message));
    if config.kind != Database::Qdrant {
        return invalid(format!("not a Qdrant connection ({})", config.kind.name()));
    }
    if config.user.is_some() {
        return invalid("Qdrant connections have no user name".into());
    }
    if config.database.is_some() {
        return invalid("Qdrant connections name no database".into());
    }
    let mut connect_timeout = DEFAULT_CONNECT_TIMEOUT;
    for (key, value) in &config.options {
        match key.as_str() {
            "connect_timeout" => match value.parse::<u64>() {
                Ok(seconds) if seconds > 0 => connect_timeout = Duration::from_secs(seconds),
                _ => {
                    return invalid(
                        "connect_timeout must be a whole number of seconds above 0".into(),
                    );
                }
            },
            _ => return invalid(format!("unknown Qdrant option `{key}`")),
        }
    }
    let reach = Database::Qdrant.reach();
    let mode = config.tls.mode();
    if !reach.tls_modes.contains(&mode) {
        return invalid(format!(
            "Qdrant takes TLS modes disable, require, verify-ca and verify-full, not {}",
            mode.as_str()
        ));
    }
    if config.tls.client_cert.is_some() || config.tls.client_key.is_some() {
        return invalid("Qdrant connections take no client certificate".into());
    }
    let tls = match qd_driver::tls::client_config(&config.tls)? {
        Some(client) => Some((client, qd_driver::tls::server_name(config)?)),
        None => None,
    };
    Ok(http::Target {
        host: config
            .host
            .clone()
            .unwrap_or_else(|| "localhost".to_owned()),
        port: config.port.or(reach.default_port).unwrap_or(6333),
        tls,
        mode,
        connect_timeout,
    })
}

#[cfg(test)]
mod tests {
    use qd_core::{DbKind, TlsMode};

    use super::*;

    #[test]
    fn versions_read_as_numbers() {
        assert_eq!(version("1.20.4"), Some((1, 20, 4)));
        assert_eq!(version("v1.10.1-dev"), Some((1, 10, 1)));
        assert_eq!(version("1.9"), Some((1, 9, 0)));
        assert_eq!(version("dev"), None);
        assert!(version("1.9.7").unwrap() < session::OLDEST);
        assert!(version("1.10.0").unwrap() >= session::OLDEST);
    }

    fn config(url: &str) -> ConnectionConfig {
        ConnectionConfig::from_url(url).unwrap().0
    }

    fn refused(config: &ConnectionConfig) -> String {
        match target(config) {
            Err(Error::InvalidConfig(message)) => message,
            Err(other) => panic!("{other}"),
            Ok(_) => panic!("taken"),
        }
    }

    #[test]
    fn settings_take_the_port_timeout_and_tls_of_qdrant_only() {
        let found = target(&config("qdrant://db.example.com?connect_timeout=3")).unwrap();
        assert_eq!((found.host.as_str(), found.port), ("db.example.com", 6333));
        assert_eq!(found.connect_timeout, Duration::from_secs(3));
        assert!(found.tls.is_none());
        let found = target(&config("qdrant://localhost:56333?sslmode=require")).unwrap();
        assert_eq!((found.port, found.mode), (56333, TlsMode::Require));
        assert!(found.tls.is_some());

        assert_eq!(
            refused(&config("qdrant://localhost?timeout=3")),
            "unknown Qdrant option `timeout`"
        );
        assert_eq!(
            refused(&config("qdrant://localhost?connect_timeout=0")),
            "connect_timeout must be a whole number of seconds above 0"
        );
        let mut prefer = config("qdrant://localhost");
        prefer.tls.mode = Some(TlsMode::Prefer);
        assert_eq!(
            refused(&prefer),
            "Qdrant takes TLS modes disable, require, verify-ca and verify-full, not prefer"
        );
        let mut certificate = config("qdrant://localhost");
        certificate.tls.client_cert = Some("/c.pem".into());
        assert_eq!(
            refused(&certificate),
            "Qdrant connections take no client certificate"
        );
        let mut user = config("qdrant://localhost");
        user.user = Some("ann".into());
        assert_eq!(refused(&user), "Qdrant connections have no user name");
        let postgres = ConnectionConfig::new(DbKind::Postgres);
        assert_eq!(refused(&postgres), "not a Qdrant connection (PostgreSQL)");
    }
}
