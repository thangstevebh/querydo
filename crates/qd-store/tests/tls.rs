//! `[connections.tls]`: the mode and the files are kept, the name to check through a tunnel never
//! is.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use qd_core::{ConnectionConfig, Database, DbKind, TlsConfig, TlsMode};
use qd_store::{
    AddOptions, ConnectionStore, MemorySecrets, Prompt, SkippedKind, StoreError, Update,
};

fn store(name: &str) -> (ConnectionStore, PathBuf) {
    let dir = std::env::temp_dir().join(format!("qd-store-tls-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let secrets = Arc::new(MemorySecrets::default());
    (ConnectionStore::new(&dir, secrets), dir)
}

fn config(url: &str) -> ConnectionConfig {
    ConnectionConfig::from_url(url).unwrap().0
}

fn add(store: &ConnectionStore, name: &str, config: &ConnectionConfig) -> Result<(), StoreError> {
    store
        .add(name, config, AddOptions::default(), None, Prompt::Never)
        .map(|_| ())
}

fn change(store: &ConnectionStore, name: &str, config: &ConnectionConfig) {
    store
        .update(
            name,
            Update {
                config: Some(config),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap();
}

fn full_check() -> TlsConfig {
    TlsConfig {
        mode: Some(TlsMode::VerifyFull),
        ca_file: Some("~/certs/rds-global-bundle.pem".into()),
        client_cert: Some("/Users/me/certs/client.pem".into()),
        client_key: Some("/Users/me/certs/client.key".into()),
        server_name: None,
    }
}

#[test]
fn tls_settings_are_written_and_read_back() {
    let (store, _dir) = store("roundtrip");
    let mut config = config("postgres://app_ro@10.0.3.12/orders");
    config.tls = TlsConfig {
        server_name: Some("db.internal".into()),
        ..full_check()
    };
    add(&store, "orders-prod", &config).unwrap();

    let text = fs::read_to_string(store.path()).unwrap();
    assert!(
        text.ends_with(
            "[connections.tls]\n\
             mode = \"verify-full\"\n\
             ca = \"~/certs/rds-global-bundle.pem\"\n\
             cert = \"/Users/me/certs/client.pem\"\n\
             key = \"/Users/me/certs/client.key\"\n"
        ),
        "{text}"
    );
    assert!(!text.contains("db.internal"), "{text}");

    let found = store.find("orders-prod").unwrap();
    assert_eq!(found.config.tls, full_check());
}

#[test]
fn every_mode_reads_back_and_no_mode_writes_no_table() {
    let (store, _dir) = store("modes");
    for mode in TlsMode::ALL {
        let mut config = config("mysql://app@db.example.com/shop");
        config.tls.mode = Some(mode);
        add(&store, mode.as_str(), &config).unwrap();
        assert_eq!(
            store.find(mode.as_str()).unwrap().config.tls.mode,
            Some(mode)
        );
    }
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(
        text.contains("[connections.tls]\nmode = \"disable\"\n"),
        "{text}"
    );

    add(
        &store,
        "before-m5",
        &config("mysql://app@db.example.com/shop"),
    )
    .unwrap();
    let text = fs::read_to_string(store.path()).unwrap();
    let last = &text[text.rfind("[[connections]]").unwrap()..];
    assert!(!last.contains("tls"), "{last}");
    assert_eq!(
        store.find("before-m5").unwrap().config.tls,
        TlsConfig::default()
    );
}

#[test]
fn tls_options_of_a_url_are_kept_as_tls_settings_not_options() {
    let (store, _dir) = store("url");
    let config = config(
        "mysql://app@db.example.com/shop?ssl_mode=VERIFY_CA&ssl_ca=/c/ca.pem&connect_timeout=3",
    );
    add(&store, "shop", &config).unwrap();
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(!text.contains("ssl_"), "{text}");
    assert!(
        text.ends_with(
            "[connections.tls]\nmode = \"verify-ca\"\nca = \"/c/ca.pem\"\n\n\
             [connections.options]\nconnect_timeout = \"3\"\n"
        ),
        "{text}"
    );
    let found = store.find("shop").unwrap();
    assert_eq!(found.config, config);
    assert_eq!(
        found.config.to_url(),
        "mysql://app@db.example.com/shop?connect_timeout=3&ssl_ca=%2Fc%2Fca.pem&ssl_mode=VERIFY_CA"
    );
}

#[test]
fn updates_change_and_take_off_the_tls_table() {
    let (store, _dir) = store("update");
    let mut config = config("postgres://app_ro@10.0.3.12/orders");
    config.tls = full_check();
    add(&store, "orders-prod", &config).unwrap();

    config.tls = TlsConfig {
        mode: Some(TlsMode::Require),
        ..TlsConfig::default()
    };
    change(&store, "orders-prod", &config);
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(
        text.ends_with("[connections.tls]\nmode = \"require\"\n"),
        "{text}"
    );
    assert_eq!(store.find("orders-prod").unwrap().config.tls, config.tls);

    config.tls = TlsConfig::default();
    change(&store, "orders-prod", &config);
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(!text.contains("tls"), "{text}");
}

#[test]
fn hand_written_keys_and_comments_in_the_table_stay() {
    let (store, dir) = store("hand");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        store.path(),
        "version = 1\n\n[[connections]]\nid = \"0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42\"\n\
         name = \"rds\"\nkind = \"postgres\"\nhost = \"db\"\n\n[connections.tls]\n\
         # the bundle of every region\nmode = \"verify-full\"\nca = \"/c/rds.pem\"\nnote = \"kept\"\n",
    )
    .unwrap();
    let mut config = store.find("rds").unwrap().config;
    config.tls.mode = Some(TlsMode::VerifyCa);
    change(&store, "rds", &config);
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(text.contains("# the bundle of every region\n"), "{text}");
    assert!(text.contains("mode = \"verify-ca\"\n"), "{text}");
    assert!(text.contains("note = \"kept\"\n"), "{text}");
}

#[test]
fn sqlite_never_uses_tls() {
    let (store, _dir) = store("sqlite");
    let mut config = config("sqlite:///tmp/app.db");
    config.tls.mode = Some(TlsMode::Require);
    let error = add(&store, "lite", &config).unwrap_err();
    assert!(matches!(error, StoreError::TlsOnSqlite), "{error}");
    assert!(!store.path().exists());

    config.tls = TlsConfig {
        ca_file: Some("/c/ca.pem".into()),
        ..TlsConfig::default()
    };
    let error = add(&store, "lite", &config).unwrap_err();
    assert!(matches!(error, StoreError::TlsOnSqlite), "{error}");

    let mut plain = config.clone();
    plain.tls = TlsConfig::default();
    add(&store, "lite", &plain).unwrap();
    let error = store
        .update(
            "lite",
            Update {
                config: Some(&config),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap_err();
    assert!(matches!(error, StoreError::TlsOnSqlite), "{error}");
}

#[test]
fn a_client_certificate_needs_its_key() {
    let (store, _dir) = store("pair");
    let mut config = config("postgres://app@db/x");
    for (cert, key) in [(Some("/c/client.pem"), None), (None, Some("/c/client.key"))] {
        config.tls = TlsConfig {
            mode: Some(TlsMode::VerifyFull),
            client_cert: cert.map(PathBuf::from),
            client_key: key.map(PathBuf::from),
            ..TlsConfig::default()
        };
        let error = add(&store, "half", &config).unwrap_err();
        assert!(matches!(error, StoreError::ClientCertWithoutKey), "{error}");
        assert_eq!(
            error.to_string(),
            "a client certificate and its key go together"
        );
    }
    assert!(!store.path().exists());
}

/// SQL Server's driver offers three modes and no client certificate.
#[test]
fn sql_server_takes_its_three_modes_and_no_client_certificate() {
    let (store, _dir) = store("sqlserver");
    let base = config("sqlserver://app@db.example.com/shop");
    for mode in [TlsMode::Disable, TlsMode::Require, TlsMode::VerifyFull] {
        let mut config = base.clone();
        config.tls = TlsConfig {
            mode: Some(mode),
            ca_file: Some("/c/ca.pem".into()),
            ..TlsConfig::default()
        };
        add(&store, mode.as_str(), &config).unwrap();
        assert_eq!(store.find(mode.as_str()).unwrap().config.tls, config.tls);
    }
    for mode in [TlsMode::Prefer, TlsMode::VerifyCa] {
        let mut config = base.clone();
        config.tls.mode = Some(mode);
        let error = add(&store, "other", &config).unwrap_err();
        assert!(
            matches!(error, StoreError::TlsModeNotOffered { kind: Database::Sql(DbKind::SqlServer), mode: m } if m == mode),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            format!(
                "SQL Server connections do not offer TLS mode `{}`; use \"disable\", \"require\" \
                 or \"verify-full\"",
                mode.as_str()
            )
        );
    }

    let mut config = base.clone();
    config.tls = TlsConfig {
        mode: Some(TlsMode::VerifyFull),
        ..full_check()
    };
    let error = add(&store, "cert", &config).unwrap_err();
    assert!(
        matches!(
            error,
            StoreError::NoClientCertificate(Database::Sql(DbKind::SqlServer))
        ),
        "{error}"
    );
    assert_eq!(
        error.to_string(),
        "SQL Server connections do not show a client certificate"
    );
    let error = store
        .update(
            "require",
            Update {
                config: Some(&config),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap_err();
    assert!(
        matches!(error, StoreError::NoClientCertificate(_)),
        "{error}"
    );
    assert_eq!(
        store.find("require").unwrap().config.tls.mode,
        Some(TlsMode::Require),
        "unchanged"
    );
    assert!(store.find("other").is_err() && store.find("cert").is_err());
}

#[test]
fn tls_tables_that_break_a_rule_are_skipped() {
    let (store, dir) = store("invalid");
    fs::create_dir_all(&dir).unwrap();
    let connection = |name: &str, kind: &str, tls: &str| {
        format!(
            "[[connections]]\nid = \"{}\"\nname = \"{name}\"\nkind = \"{kind}\"\n{}\n{tls}\n",
            uuid(name),
            if kind == "sqlite" {
                "path = \"/tmp/a.db\""
            } else {
                "host = \"db\""
            }
        )
    };
    let cases = [
        (
            "odd-mode",
            "postgres",
            "[connections.tls]\nmode = \"verify-identity\"",
            "`tls.mode` `verify-identity` is not supported",
        ),
        (
            "upper-mode",
            "mysql",
            "[connections.tls]\nmode = \"VERIFY_CA\"",
            "`tls.mode` `VERIFY_CA` is not supported",
        ),
        (
            "number-mode",
            "postgres",
            "[connections.tls]\nmode = 1",
            "`tls.mode` must be text",
        ),
        (
            "cert-alone",
            "postgres",
            "[connections.tls]\nmode = \"require\"\ncert = \"/c/client.pem\"",
            "`tls.cert` and `tls.key` go together",
        ),
        (
            "key-alone",
            "mysql",
            "[connections.tls]\nmode = \"require\"\nkey = \"/c/client.key\"",
            "`tls.cert` and `tls.key` go together",
        ),
        (
            "list-ca",
            "postgres",
            "[connections.tls]\nca = [\"/a.pem\", \"/b.pem\"]",
            "`tls.ca` must be text",
        ),
        ("flag", "postgres", "tls = true", "`tls` must be a table"),
        (
            "lite",
            "sqlite",
            "[connections.tls]\nmode = \"disable\"",
            "SQLite connections do not use TLS",
        ),
        (
            "ss-prefer",
            "sqlserver",
            "[connections.tls]\nmode = \"prefer\"",
            "SQL Server connections do not offer TLS mode `prefer`",
        ),
        (
            "ss-verify-ca",
            "sqlserver",
            "[connections.tls]\nmode = \"verify-ca\"\nca = \"/c/ca.pem\"",
            "SQL Server connections do not offer TLS mode `verify-ca`",
        ),
        (
            "ss-cert",
            "sqlserver",
            "[connections.tls]\nmode = \"require\"\ncert = \"/c/client.pem\"\nkey = \"/c/client.key\"",
            "SQL Server connections do not show a client certificate",
        ),
    ];
    let mut text = "version = 1\n\n".to_owned();
    for (name, kind, tls, _) in &cases {
        text.push_str(&connection(name, kind, tls));
    }
    text.push_str(&connection(
        "fine",
        "postgres",
        "[connections.tls]\nca = \"/c/ca.pem\"",
    ));
    fs::write(store.path(), &text).unwrap();

    let listing = store.list().unwrap();
    assert_eq!(
        listing
            .connections
            .iter()
            .map(|saved| saved.name.as_str())
            .collect::<Vec<_>>(),
        ["fine"]
    );
    let fine = &listing.connections[0].config.tls;
    assert_eq!(fine.mode, None, "a CA without a mode goes without TLS");
    assert_eq!(fine.ca_file, Some(PathBuf::from("/c/ca.pem")));
    assert_eq!(listing.skipped.len(), cases.len());
    for ((name, _, _, reason), skipped) in cases.iter().zip(&listing.skipped) {
        assert_eq!(skipped.kind, SkippedKind::Connection);
        assert!(
            skipped.reason.contains(reason),
            "{name}: {}",
            skipped.reason
        );
    }
}

fn uuid(name: &str) -> String {
    let mut bytes = [0u8; 16];
    for (ix, b) in name.bytes().enumerate() {
        bytes[ix % 16] ^= b;
    }
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-4{}-8{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..32]
    )
}
