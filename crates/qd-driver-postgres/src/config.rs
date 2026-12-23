use std::time::Duration;

use qd_core::{ConnectionConfig, DbKind, Error, Result, TlsMode};
use secrecy::{ExposeSecret, SecretString};
use tokio_postgres::config::{ChannelBinding, SslMode};

pub(crate) const APPLICATION_NAME: &str = "querydo";
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// `ConnectionConfig` to the library's builder. The password goes straight into the builder, never
/// into a connection string. Error messages name option keys, never their values.
pub(crate) fn to_postgres(
    config: &ConnectionConfig,
    secret: Option<&SecretString>,
) -> Result<tokio_postgres::Config> {
    if config.kind != DbKind::Postgres {
        return Err(Error::InvalidConfig(format!(
            "not a PostgreSQL connection ({:?})",
            config.kind
        )));
    }
    let Some(user) = &config.user else {
        return Err(Error::InvalidConfig("a user name is required".into()));
    };
    let mut postgres = tokio_postgres::Config::new();
    postgres
        .host(config.host.as_deref().unwrap_or("localhost"))
        .port(config.port.unwrap_or(5432))
        .user(user)
        .application_name(APPLICATION_NAME)
        .ssl_mode(ssl_mode(config.tls.mode()))
        .connect_timeout(DEFAULT_CONNECT_TIMEOUT);
    if let Some(database) = &config.database {
        postgres.dbname(database);
    }
    if let Some(secret) = secret {
        postgres.password(secret.expose_secret());
    }
    for (key, value) in &config.options {
        match key.as_str() {
            // Only in a connection saved by an old version, when both values went without TLS; a
            // URL's `sslmode` now goes to `config.tls`.
            "sslmode" => match value.as_str() {
                "disable" | "prefer" => {}
                _ => {
                    return Err(Error::InvalidConfig(
                        "option `sslmode` of a connection saved before TLS was available: \
                         choose the mode in its TLS settings"
                            .into(),
                    ));
                }
            },
            "channel_binding" => {
                postgres.channel_binding(match value.as_str() {
                    "disable" => ChannelBinding::Disable,
                    "prefer" => ChannelBinding::Prefer,
                    "require" => ChannelBinding::Require,
                    _ => {
                        return Err(Error::InvalidConfig(
                            "channel_binding takes disable, prefer or require".into(),
                        ));
                    }
                });
            }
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
                postgres.connect_timeout(Duration::from_secs(seconds));
            }
            _ => {
                return Err(Error::InvalidConfig(format!(
                    "unknown PostgreSQL option `{key}`"
                )));
            }
        }
    }
    Ok(postgres)
}

/// tokio-postgres knows whether to ask for TLS; how the certificate is checked is the
/// adapter's (`tls.rs`).
fn ssl_mode(mode: TlsMode) -> SslMode {
    match mode {
        TlsMode::Disable => SslMode::Disable,
        TlsMode::Prefer => SslMode::Prefer,
        TlsMode::Require | TlsMode::VerifyCa | TlsMode::VerifyFull => SslMode::Require,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(url: &str) -> (ConnectionConfig, Option<SecretString>) {
        ConnectionConfig::from_url(url).unwrap()
    }

    #[test]
    fn fills_the_builder() {
        let (config, secret) =
            config("postgres://ann:s3cret@db.local:6543/sales?connect_timeout=3");
        let postgres = to_postgres(&config, secret.as_ref()).unwrap();
        assert_eq!(postgres.get_user(), Some("ann"));
        assert_eq!(postgres.get_dbname(), Some("sales"));
        assert_eq!(postgres.get_ports(), [6543]);
        assert_eq!(postgres.get_password(), Some(&b"s3cret"[..]));
        assert_eq!(postgres.get_application_name(), Some(APPLICATION_NAME));
        assert_eq!(
            postgres.get_connect_timeout(),
            Some(&Duration::from_secs(3))
        );
        assert_eq!(postgres.get_ssl_mode(), SslMode::Disable);
    }

    #[test]
    fn defaults_host_and_port() {
        let mut config = ConnectionConfig::new(DbKind::Postgres);
        config.user = Some("ann".to_owned());
        let postgres = to_postgres(&config, None).unwrap();
        assert_eq!(
            postgres.get_hosts(),
            [tokio_postgres::config::Host::Tcp("localhost".to_owned())]
        );
        assert_eq!(postgres.get_ports(), [5432]);
        assert_eq!(postgres.get_password(), None);
        assert_eq!(
            postgres.get_connect_timeout(),
            Some(&DEFAULT_CONNECT_TIMEOUT)
        );
    }

    #[test]
    fn tls_modes_ask_for_tls() {
        for (name, expected) in [
            ("disable", SslMode::Disable),
            ("prefer", SslMode::Prefer),
            ("require", SslMode::Require),
            ("verify-ca", SslMode::Require),
            ("verify-full", SslMode::Require),
        ] {
            let (config, _) = config(&format!("postgres://ann@db/x?sslmode={name}"));
            assert_eq!(to_postgres(&config, None).unwrap().get_ssl_mode(), expected);
        }
        let (config, _) = config("postgres://ann@db/x?channel_binding=require");
        assert_eq!(
            to_postgres(&config, None).unwrap().get_channel_binding(),
            ChannelBinding::Require
        );
    }

    #[test]
    fn sslmode_saved_by_an_old_version_still_goes_without_tls() {
        let mut config = ConnectionConfig::new(DbKind::Postgres);
        config.user = Some("ann".into());
        for value in ["disable", "prefer"] {
            config.options.insert("sslmode".into(), value.into());
            assert_eq!(
                to_postgres(&config, None).unwrap().get_ssl_mode(),
                SslMode::Disable
            );
        }
        config.options.insert("sslmode".into(), "require".into());
        assert!(
            to_postgres(&config, None)
                .unwrap_err()
                .to_string()
                .contains("choose the mode in its TLS settings")
        );
    }

    #[test]
    fn rejects_what_it_cannot_do() {
        let cases = [
            (
                "postgres://ann@db/x?channel_binding=always",
                "channel_binding takes",
            ),
            ("postgres://ann@db/x?gssencmode=disable", "`gssencmode`"),
            (
                "postgres://ann@db/x?connect_timeout=soon",
                "connect_timeout",
            ),
            ("postgres://db/x", "user name"),
        ];
        for (url, expected) in cases {
            let (config, _) = config(url);
            let error = to_postgres(&config, None).unwrap_err().to_string();
            assert!(error.contains(expected), "{url}: {error}");
        }
    }
}
