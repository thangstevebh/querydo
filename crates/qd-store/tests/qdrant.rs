//! A Qdrant connection in `connections.toml`: `kind = "qdrant"`, a host, a port, TLS and SSH as any
//! server, no user and no database, and its API key in the keychain where a password goes.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use qd_core::{
    ConnectionConfig, Database, DbKind, SshAuth, SshConfig, SshRoute, TlsConfig, TlsMode,
};
use qd_store::{AddOptions, ConnectionStore, MemorySecrets, Prompt, StoreError};
use secrecy::{ExposeSecret, SecretString};

fn store(name: &str) -> (ConnectionStore, PathBuf) {
    let dir = std::env::temp_dir().join(format!("qd-store-qdrant-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let secrets = Arc::new(MemorySecrets::default());
    (ConnectionStore::new(&dir, secrets), dir)
}

fn config(url: &str) -> ConnectionConfig {
    ConnectionConfig::from_url(url).unwrap().0
}

fn add(
    store: &ConnectionStore,
    name: &str,
    config: &ConnectionConfig,
    key: Option<&str>,
) -> Result<(), StoreError> {
    let key = key.map(|key| SecretString::from(key.to_owned()));
    store
        .add(
            name,
            config,
            AddOptions::default(),
            key.as_ref(),
            Prompt::Never,
        )
        .map(|_| ())
}

#[test]
fn a_qdrant_connection_is_written_and_read_back_with_its_key_in_the_keychain() {
    let (store, _dir) = store("roundtrip");
    let mut vectors = config("qdrant://vectors.example.com:6333?sslmode=verify-full");
    vectors.tls.ca_file = Some("~/certs/ca.pem".into());
    vectors.ssh = Some(SshRoute::Server(SshConfig {
        host: "bastion.example.com".into(),
        port: None,
        user: "me".into(),
        auth: SshAuth::Agent,
        jump: None,
    }));
    add(&store, "vectors", &vectors, Some("the-key")).unwrap();

    let text = fs::read_to_string(store.path()).unwrap();
    let block = &text[text.find("[[connections]]").unwrap()..];
    let main = &block[..block.find("\n[connections.").unwrap()];
    assert!(main.contains("kind = \"qdrant\"\n"), "{block}");
    assert!(
        block.contains("host = \"vectors.example.com\"\nport = 6333\n"),
        "{block}"
    );
    assert!(block.contains("password = \"keychain\"\n"), "{block}");
    assert!(
        block.contains("[connections.tls]\nmode = \"verify-full\"\nca = \"~/certs/ca.pem\"\n"),
        "{block}"
    );
    assert!(block.contains("[connections.ssh]\n"), "{block}");
    for absent in ["user =", "database =", "read_only ="] {
        assert!(!main.contains(absent), "{absent}: {block}");
    }
    assert!(!text.contains("the-key"), "{text}");

    let found = store.find("vectors").unwrap();
    assert_eq!(found.config, vectors);
    assert_eq!(found.config.kind, Database::Qdrant);
    let key = store.password(&found, Prompt::Never).unwrap().unwrap();
    assert_eq!(key.expose_secret(), "the-key");
}

#[test]
fn a_qdrant_connection_without_a_key_keeps_none() {
    let (store, _dir) = store("no-key");
    add(&store, "local", &config("qdrant://localhost"), None).unwrap();
    let text = fs::read_to_string(store.path()).unwrap();
    let block = &text[text.find("[[connections]]").unwrap()..];
    assert!(!block.contains("password ="), "{block}");
    let found = store.find("local").unwrap();
    assert_eq!(found.config.port, None);
    assert!(store.password(&found, Prompt::Never).unwrap().is_none());
}

#[test]
fn what_qdrant_has_not_is_refused_before_it_is_written() {
    let (store, dir) = store("refused");
    let with = |change: fn(&mut ConnectionConfig)| {
        let mut config = config("qdrant://localhost");
        change(&mut config);
        add(&store, "vectors", &config, None).unwrap_err()
    };
    let user = with(|config| config.user = Some("me".into()));
    assert!(matches!(user, StoreError::NoUserName(Database::Qdrant)));
    assert_eq!(
        user.to_string(),
        "Qdrant connections have no user name: the API key is kept where a password is"
    );
    let database = with(|config| config.database = Some("products".into()));
    assert!(matches!(database, StoreError::NoDatabase(Database::Qdrant)));
    assert_eq!(database.to_string(), "Qdrant connections name no database");
    let prefer = with(|config| config.tls.mode = Some(TlsMode::Prefer));
    assert_eq!(
        prefer.to_string(),
        "Qdrant connections do not offer TLS mode `prefer`; use \"disable\", \"require\", \
         \"verify-ca\" or \"verify-full\""
    );
    let certificate = with(|config| {
        config.tls = TlsConfig {
            mode: Some(TlsMode::VerifyFull),
            client_cert: Some("/c/me.pem".into()),
            client_key: Some("/c/me.key".into()),
            ..TlsConfig::default()
        }
    });
    assert!(matches!(
        certificate,
        StoreError::NoClientCertificate(Database::Qdrant)
    ));
    assert!(!dir.join("connections.toml").exists() || store.list().unwrap().connections.is_empty());
}

#[test]
fn a_sql_connection_still_takes_a_user_and_a_database() {
    let (store, _dir) = store("sql");
    let postgres = config("postgres://app@db.example.com/orders");
    add(&store, "orders", &postgres, None).unwrap();
    let found = store.find("orders").unwrap();
    assert_eq!(found.config.kind, DbKind::Postgres);
    assert_eq!(found.config.user.as_deref(), Some("app"));
    assert_eq!(found.config.database.as_deref(), Some("orders"));
}

#[test]
fn a_qdrant_block_that_names_a_user_or_a_database_is_skipped_and_kept() {
    let (store, dir) = store("skipped");
    fs::create_dir_all(&dir).unwrap();
    let text = "\
version = 1

[[connections]]
id = \"0b0e3b2e-8f2f-4f53-9c3e-7a1d7d3f0a01\"
name = \"fine\"
kind = \"qdrant\"
host = \"localhost\"

[[connections]]
id = \"0b0e3b2e-8f2f-4f53-9c3e-7a1d7d3f0a02\"
name = \"with-user\"
kind = \"qdrant\"
host = \"localhost\"
user = \"me\"

[[connections]]
id = \"0b0e3b2e-8f2f-4f53-9c3e-7a1d7d3f0a03\"
name = \"with-database\"
kind = \"qdrant\"
host = \"localhost\"
database = \"products\"

[[connections]]
id = \"0b0e3b2e-8f2f-4f53-9c3e-7a1d7d3f0a04\"
name = \"other\"
kind = \"milvus\"
host = \"localhost\"
";
    fs::write(store.path(), text).unwrap();

    let listing = store.list().unwrap();
    let names: Vec<&str> = listing
        .connections
        .iter()
        .map(|saved| saved.name.as_str())
        .collect();
    assert_eq!(names, ["fine"]);
    let reasons: Vec<&str> = listing
        .skipped
        .iter()
        .map(|skipped| skipped.reason.as_str())
        .collect();
    assert_eq!(
        reasons,
        [
            "Qdrant has no user name; remove `user`",
            "Qdrant names no database; remove `database`",
            "kind `milvus` is not supported by this version",
        ]
    );

    add(&store, "orders", &config("postgres://app@db/orders"), None).unwrap();
    let after = fs::read_to_string(store.path()).unwrap();
    for block in text.split("\n\n").skip(1) {
        assert!(after.contains(block), "{block}\n---\n{after}");
    }
}
