//! `ConnectionConfig` to a `tiberius` configuration.

use std::time::Duration;

use qd_core::{ConnectionConfig, Database, DbKind, Error, Result, TlsConfig, TlsMode};
use qd_driver::tls::CertificateFailure;
use secrecy::{ExposeSecret, SecretString};
use tiberius::{AuthMethod, Config, EncryptionLevel};

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) struct Settings {
    /// Holds the password, inside `tiberius`.
    pub config: Config,
    pub host: String,
    pub port: u16,
    pub connect_timeout: Duration,
    pub tls: TlsMode,
    /// What the certificate check found wrong: `tiberius` reports a failed handshake in words
    /// only.
    pub failure: CertificateFailure,
}

/// The password goes straight into the configuration, never into a connection string. Error
/// messages name option keys, never their values.
pub(crate) fn settings(
    config: &ConnectionConfig,
    secret: Option<&SecretString>,
) -> Result<Settings> {
    if config.kind != DbKind::SqlServer {
        return Err(Error::InvalidConfig(format!(
            "not a SQL Server connection ({:?})",
            config.kind
        )));
    }
    let Some(user) = &config.user else {
        return Err(Error::InvalidConfig("a user name is required".into()));
    };
    let mut connect_timeout = DEFAULT_CONNECT_TIMEOUT;
    for (key, value) in &config.options {
        match key.as_str() {
            "connect_timeout" => {
                let seconds = value
                    .parse::<u64>()
                    .ok()
                    .filter(|s| *s > 0)
                    .ok_or_else(|| {
                        Error::InvalidConfig(
                            "connect_timeout must be a whole number of seconds above 0".into(),
                        )
                    })?;
                connect_timeout = Duration::from_secs(seconds);
            }
            _ => {
                return Err(Error::InvalidConfig(format!(
                    "unknown SQL Server option `{key}`"
                )));
            }
        }
    }
    let host = config
        .host
        .clone()
        .unwrap_or_else(|| "localhost".to_owned());
    let port = config
        .port
        .or(Database::Sql(DbKind::SqlServer).reach().default_port)
        .unwrap_or(1433);
    let mut tds = Config::new();
    tds.host(&host);
    tds.port(port);
    if let Some(database) = &config.database {
        tds.database(database);
    }
    tds.application_name("querydo");
    tds.authentication(AuthMethod::sql_server(
        user,
        secret.map(|secret| secret.expose_secret()).unwrap_or(""),
    ));
    // A statement runs as long as it runs; the user stops it with Cancel.
    tds.command_timeout(None);
    let (tls, failure) = tls(&mut tds, config)?;
    Ok(Settings {
        config: tds,
        host,
        port,
        connect_timeout,
        tls,
        failure,
    })
}

/// SQL Server has no mode that checks the CA but not the name, none that falls back to plain text,
/// and no client certificate.
fn tls(tds: &mut Config, config: &ConnectionConfig) -> Result<(TlsMode, CertificateFailure)> {
    let tls = &config.tls;
    let mode = tls.mode();
    if !Database::Sql(DbKind::SqlServer)
        .reach()
        .tls_modes
        .contains(&mode)
    {
        return Err(Error::InvalidConfig(format!(
            "SQL Server takes TLS modes disable, require and verify-full, not {}",
            mode.as_str()
        )));
    }
    if tls.client_cert.is_some() || tls.client_key.is_some() {
        return Err(Error::InvalidConfig(
            "SQL Server connections take no client certificate".into(),
        ));
    }
    // Without TLS the login still goes encrypted when the server has a certificate, as
    // `encrypt=false` does in Microsoft's clients; the certificate is not checked then.
    let checks = match mode {
        TlsMode::Disable => TlsConfig {
            mode: Some(TlsMode::Require),
            ..tls.clone()
        },
        _ => tls.clone(),
    };
    let Some((client_config, failure)) = qd_driver::tls::client_config_noting(&checks)? else {
        return Err(Error::InvalidConfig(
            "no TLS settings for SQL Server".into(),
        ));
    };
    tds.encryption(match mode {
        TlsMode::Disable => EncryptionLevel::Off,
        _ => EncryptionLevel::Required,
    });
    tds.tls_client_config(client_config);
    // Through an SSH tunnel `host` is the tunnel's end; the certificate names the database host.
    if let Some(name) = &tls.server_name {
        tds.hostname_in_certificate(name);
    }
    qd_driver::tls::server_name(config)?;
    Ok((mode, failure))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn config(mode: Option<TlsMode>) -> ConnectionConfig {
        ConnectionConfig {
            kind: DbKind::SqlServer.into(),
            host: Some("db.example".into()),
            port: None,
            database: Some("app".into()),
            user: Some("qd".into()),
            path: None,
            options: BTreeMap::new(),
            read_only: false,
            ssh: None,
            tls: TlsConfig {
                mode,
                ..TlsConfig::default()
            },
            set: qd_core::ServerSet::default(),
        }
    }

    fn refused(config: &ConnectionConfig) -> String {
        match settings(config, None) {
            Err(Error::InvalidConfig(message)) => message,
            Err(other) => panic!("expected InvalidConfig, got {other:?}"),
            Ok(_) => panic!("expected InvalidConfig"),
        }
    }

    #[test]
    fn defaults() {
        let settings = settings(&config(None), None).unwrap();
        assert_eq!(settings.port, 1433);
        assert_eq!(settings.host, "db.example");
        assert_eq!(settings.connect_timeout, DEFAULT_CONNECT_TIMEOUT);
        assert_eq!(settings.tls, TlsMode::Disable);
        assert_eq!(settings.config.get_addr(), "db.example:1433");
    }

    #[test]
    fn modes_sql_server_has() {
        for mode in [TlsMode::Disable, TlsMode::Require, TlsMode::VerifyFull] {
            assert_eq!(settings(&config(Some(mode)), None).unwrap().tls, mode);
        }
        for mode in [TlsMode::Prefer, TlsMode::VerifyCa] {
            let message = refused(&config(Some(mode)));
            assert!(message.contains(mode.as_str()), "{message}");
        }
        let mut with_cert = config(Some(TlsMode::Require));
        with_cert.tls.client_cert = Some("client.pem".into());
        with_cert.tls.client_key = Some("client.key".into());
        assert!(refused(&with_cert).contains("client certificate"));
    }

    #[test]
    fn options() {
        let mut timeout = config(None);
        timeout.options.insert("connect_timeout".into(), "3".into());
        let settings = settings(&timeout, None).unwrap();
        assert_eq!(settings.connect_timeout, Duration::from_secs(3));

        timeout.options.insert("connect_timeout".into(), "0".into());
        assert!(refused(&timeout).contains("connect_timeout"));

        let mut unknown = config(None);
        unknown
            .options
            .insert("encrypt".into(), "secret-value".into());
        let message = refused(&unknown);
        assert!(message.contains("`encrypt`"), "{message}");
        assert!(!message.contains("secret-value"), "{message}");

        let mut other = config(None);
        other.kind = DbKind::MySql.into();
        assert!(refused(&other).contains("not a SQL Server connection"));
        let mut nobody = config(None);
        nobody.user = None;
        assert!(refused(&nobody).contains("user name"));
    }
}
