//! `ConnectionConfig` to `mysql_async` options.

use std::time::Duration;

use mysql_async::{ClientIdentity, Opts, OptsBuilder, SslOpts};
use qd_core::{
    ConnectionConfig, Database, DbKind, EXACT_FLOATS, Error, Result, TlsMode, expand_home,
};
use secrecy::{ExposeSecret, SecretString};

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub(crate) struct Settings {
    pub opts: Opts,
    /// [`TlsMode::Prefer`]: the same options without TLS, for a server that has none.
    pub plain: Option<Opts>,
    pub connect_timeout: Duration,
    pub tls: TlsMode,
    /// Statements that return rows go by the binary protocol, which sends a `FLOAT` in full;
    /// `false` reads everything as text.
    pub exact_floats: bool,
}

/// The password goes straight into the builder, never into a connection string. Error messages name
/// option keys, never their values.
pub(crate) fn settings(
    config: &ConnectionConfig,
    secret: Option<&SecretString>,
) -> Result<Settings> {
    if config.kind != DbKind::MySql {
        return Err(Error::InvalidConfig(format!(
            "not a MySQL or MariaDB connection ({:?})",
            config.kind
        )));
    }
    let Some(user) = &config.user else {
        return Err(Error::InvalidConfig("a user name is required".into()));
    };
    let mut connect_timeout = DEFAULT_CONNECT_TIMEOUT;
    let mut get_server_public_key = false;
    for (key, value) in &config.options {
        match key.as_str() {
            // Only in a connection saved by an old version, when both values went without TLS; a
            // URL's `ssl_mode` now goes to `config.tls`.
            "ssl_mode" => {
                if !["disabled", "preferred"].contains(&value.to_ascii_lowercase().as_str()) {
                    return Err(Error::InvalidConfig(
                        "option `ssl_mode` of a connection saved before TLS was available: \
                         choose the mode in its TLS settings"
                            .into(),
                    ));
                }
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
                connect_timeout = Duration::from_secs(seconds);
            }
            EXACT_FLOATS if value != "on" && value != "off" => {
                return Err(Error::InvalidConfig(format!(
                    "MySQL option `{EXACT_FLOATS}` takes on or off"
                )));
            }
            EXACT_FLOATS => {}
            "get_server_public_key" => {
                get_server_public_key = match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(Error::InvalidConfig(
                            "MySQL option `get_server_public_key` takes on or off".into(),
                        ));
                    }
                }
            }
            _ => {
                return Err(Error::InvalidConfig(format!(
                    "unknown MySQL option `{key}`"
                )));
            }
        }
    }
    let builder = OptsBuilder::default()
        .ip_or_hostname(config.host.as_deref().unwrap_or("localhost"))
        .tcp_port(
            config
                .port
                .or(Database::Sql(DbKind::MySql).reach().default_port)
                .unwrap_or(3306),
        )
        .user(Some(user))
        .pass(secret.map(|secret| secret.expose_secret()))
        .db_name(config.database.as_deref())
        // Always TCP: asking `@@socket` first and trying a local file is useless for a remote
        // server.
        .prefer_socket(false)
        // `UPDATE` counts matched rows, as Connector/J, PostgreSQL and SQLite do.
        .client_found_rows(true)
        .get_server_public_key(get_server_public_key)
        // The session keeps its own (`cache`): this one cannot be emptied after `USE` without
        // resetting the whole session.
        .stmt_cache_size(0);
    let tls = config.tls.mode();
    let plain = (tls == TlsMode::Prefer).then(|| builder.clone().into());
    Ok(Settings {
        opts: builder.ssl_opts(ssl_opts(config)?).into(),
        plain,
        connect_timeout,
        tls,
        exact_floats: config.exact_floats(),
    })
}

/// How `mysql_async` checks the certificate; `None` without TLS.
fn ssl_opts(config: &ConnectionConfig) -> Result<Option<SslOpts>> {
    let tls = &config.tls;
    // Reads the files as PostgreSQL does, so one that cannot be read fails before connecting and
    // in the same words.
    if qd_driver::tls::client_config(tls)?.is_none() {
        return Ok(None);
    }
    qd_driver::tls::server_name(config)?;
    qd_driver::tls::provider();
    let mut ssl = match tls.mode() {
        TlsMode::Disable => return Ok(None),
        // Mozilla's list stays: `mysql_async` builds its verifier from a store that must not be
        // empty, even when it accepts any certificate.
        TlsMode::Prefer | TlsMode::Require => {
            SslOpts::default().with_danger_accept_invalid_certs(true)
        }
        mode @ (TlsMode::VerifyCa | TlsMode::VerifyFull) => SslOpts::default()
            .with_root_certs(
                qd_driver::tls::root_certs(tls)?
                    .into_iter()
                    .map(|cert| cert.to_vec().into())
                    .collect(),
            )
            // Mozilla's list, built into `mysql_async`, gives way to the keychain or the file.
            .with_disable_built_in_roots(true)
            // Tells a name error by its rustls kind, which the patched `mysql_async` lets through.
            .with_danger_skip_domain_validation(mode == TlsMode::VerifyCa),
    };
    if let (Some(cert), Some(key)) = (&tls.client_cert, &tls.client_key) {
        ssl = ssl.with_client_identity(Some(ClientIdentity::new(
            expand_home(cert).into(),
            expand_home(key).into(),
        )));
    }
    if let Some(name) = &tls.server_name {
        ssl = ssl.with_danger_tls_hostname_override(Some(name.clone()));
    }
    Ok(Some(ssl))
}

#[cfg(test)]
mod tests {
    use qd_core::TlsConfig;
    use qd_driver::tls::testing::cert;

    use super::*;

    fn settings_for(url: &str) -> Result<Settings> {
        let (config, secret) = ConnectionConfig::from_url(url).unwrap();
        settings(&config, secret.as_ref())
    }

    fn message(url: &str) -> String {
        match settings_for(url) {
            Err(Error::InvalidConfig(message) | Error::Unsupported(message)) => message,
            Err(other) => panic!("{url}: {other:?}"),
            Ok(_) => panic!("{url}: accepted"),
        }
    }

    #[test]
    fn fills_the_options() {
        let s = settings_for("mysql://ann:s3cret@db.local:3407/sales?connect_timeout=3").unwrap();
        assert_eq!(s.opts.user(), Some("ann"));
        assert_eq!(s.opts.pass(), Some("s3cret"));
        assert_eq!(s.opts.db_name(), Some("sales"));
        assert_eq!(s.opts.ip_or_hostname(), "db.local");
        assert_eq!(s.opts.tcp_port(), 3407);
        assert!(!s.opts.prefer_socket());
        assert!(s.opts.client_found_rows());
        assert!(!s.opts.get_server_public_key());
        assert_eq!(s.connect_timeout, Duration::from_secs(3));

        let s = settings_for("mariadb://ann@db.local").unwrap();
        assert_eq!(s.opts.tcp_port(), 3306);
        assert_eq!(s.opts.pass(), None);
        assert_eq!(s.opts.db_name(), None);
        assert_eq!(s.connect_timeout, DEFAULT_CONNECT_TIMEOUT);

        let s = settings_for("mysql://ann@db?get_server_public_key=on").unwrap();
        assert!(s.opts.get_server_public_key());
        assert!(s.exact_floats);
        assert_eq!(s.opts.stmt_cache_size(), 0);

        let s = settings_for("mysql://ann@db?exact_floats=off").unwrap();
        assert!(!s.exact_floats);
        let s = settings_for("mysql://ann@db?exact_floats=on").unwrap();
        assert!(s.exact_floats);
    }

    #[test]
    fn tls_modes_set_how_the_certificate_is_checked() {
        for url in ["mysql://ann@db", "mysql://ann@db?ssl_mode=disabled"] {
            let s = settings_for(url).unwrap();
            assert_eq!(s.tls, TlsMode::Disable, "{url}");
            assert!(s.opts.ssl_opts().is_none(), "{url}");
            assert!(s.plain.is_none(), "{url}");
        }

        let s = settings_for("mysql://ann@db?ssl_mode=PREFERRED").unwrap();
        let ssl = s.opts.ssl_opts().unwrap();
        assert!(ssl.accept_invalid_certs());
        assert!(!ssl.disable_built_in_roots());
        let plain = s.plain.expect("prefer can go on without TLS");
        assert!(plain.ssl_opts().is_none());
        assert_eq!(plain.user(), Some("ann"));

        let s = settings_for("mysql://ann@db?ssl_mode=Required").unwrap();
        assert!(s.opts.ssl_opts().unwrap().accept_invalid_certs());
        assert!(s.plain.is_none(), "require never goes without TLS");

        for (mode, skip_name) in [("VERIFY_CA", true), ("VERIFY_IDENTITY", false)] {
            let s = settings_for(&format!("mysql://ann@db?ssl_mode={mode}")).unwrap();
            let ssl = s.opts.ssl_opts().unwrap();
            assert!(!ssl.accept_invalid_certs(), "{mode}");
            assert_eq!(ssl.skip_domain_validation(), skip_name, "{mode}");
            assert!(ssl.disable_built_in_roots(), "{mode}");
            assert!(ssl.root_certs().len() > 10, "{mode}: the keychain");
            assert_eq!(ssl.tls_hostname_override(), None);
            assert!(ssl.client_identity().is_none());
        }
    }

    #[test]
    fn a_ca_file_a_client_certificate_and_a_tunnel_reach_the_tls_settings() {
        let (mut config, _) = ConnectionConfig::from_url("mysql://ann@127.0.0.1:41234").unwrap();
        config.tls = TlsConfig {
            mode: Some(TlsMode::VerifyFull),
            ca_file: Some(cert("ca.pem")),
            client_cert: Some(cert("client.pem")),
            client_key: Some(cert("client.key")),
            server_name: Some("db.internal".into()),
        };
        let s = settings(&config, None).unwrap();
        let ssl = s.opts.ssl_opts().unwrap();
        assert_eq!(ssl.root_certs().len(), 1, "only the file");
        assert!(ssl.client_identity().is_some());
        assert_eq!(ssl.tls_hostname_override(), Some("db.internal"));
        assert_eq!(s.opts.ip_or_hostname(), "127.0.0.1");
    }

    #[test]
    fn tls_files_that_cannot_be_read_fail_here() {
        let (mut config, _) =
            ConnectionConfig::from_url("mysql://ann@db?ssl_mode=VERIFY_CA").unwrap();
        config.tls.ca_file = Some("/nowhere/ca.pem".into());
        assert_eq!(
            settings(&config, None).err().unwrap().to_string(),
            "TLS: cannot read the CA file /nowhere/ca.pem: no such file or directory"
        );
        config.tls.ca_file = None;
        config.tls.client_cert = Some(cert("client.pem"));
        config.tls.client_key = Some("/nowhere/client.key".into());
        assert_eq!(
            settings(&config, None).err().unwrap().to_string(),
            "TLS: cannot read the client key /nowhere/client.key: no such file or directory"
        );
    }

    #[test]
    fn ssl_mode_saved_by_an_old_version_still_goes_without_tls() {
        let mut config = ConnectionConfig::new(DbKind::MySql);
        config.user = Some("ann".into());
        for value in ["DISABLED", "preferred"] {
            config.options.insert("ssl_mode".into(), value.into());
            assert!(settings(&config, None).unwrap().opts.ssl_opts().is_none());
        }
        config.options.insert("ssl_mode".into(), "REQUIRED".into());
        assert!(
            settings(&config, None)
                .err()
                .unwrap()
                .to_string()
                .contains("choose the mode in its TLS settings")
        );
    }

    #[test]
    fn refuses_what_it_cannot_do() {
        assert_eq!(message("mysql://db"), "a user name is required");
        assert_eq!(
            message("mysql://ann@db?connect_timeout=0"),
            "connect_timeout must be a whole number of seconds above 0"
        );
        assert_eq!(
            message("mysql://ann@db?get_server_public_key=yes"),
            "MySQL option `get_server_public_key` takes on or off"
        );
        assert_eq!(
            message("mysql://ann@db?exact_floats=OFF"),
            "MySQL option `exact_floats` takes on or off"
        );
        assert_eq!(
            message("mysql://ann@db?sslmode=disable"),
            "unknown MySQL option `sslmode`"
        );
    }
}
