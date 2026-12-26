//! A MongoDB connection in `connections.toml`: one server, several, or a name that DNS turns into
//! them; the database that keeps its user; and which collection a key points to.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use qd_core::{CollectionName, ConnectionConfig, Database, ServerSet};
use qd_store::{
    AddOptions, ConnectionStore, LinkedKey, MemorySecrets, Prompt, SavedConnection, StoreError,
    Update,
};
use secrecy::{ExposeSecret, SecretString};

fn store(name: &str) -> ConnectionStore {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("qd-store-mongodb-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    ConnectionStore::new(&dir, Arc::new(MemorySecrets::default()))
}

fn config(url: &str) -> ConnectionConfig {
    ConnectionConfig::from_url(url).unwrap().0
}

fn add(store: &ConnectionStore, name: &str, url: &str) -> Result<SavedConnection, StoreError> {
    let options = AddOptions::default();
    store.add(name, &config(url), options, None, Prompt::Never)
}

/// The file below its environments.
fn connections(store: &ConnectionStore) -> String {
    let text = fs::read_to_string(store.path()).unwrap();
    text[text.find("[[connections]]").unwrap()..].to_owned()
}

fn write(store: &ConnectionStore, blocks: &[&str]) -> String {
    let mut text = "version = 1\n".to_owned();
    for (index, block) in blocks.iter().enumerate() {
        text.push_str(&format!(
            "\n[[connections]]\nid = \"0190a5f0-0000-7000-8000-{index:012}\"\nname = \"c{index}\"\n\
             kind = \"mongodb\"\n{block}\n"
        ));
    }
    fs::write(store.path(), &text).unwrap();
    text
}

fn key(collection: &str, path: &[&str]) -> LinkedKey {
    LinkedKey {
        collection: CollectionName::new("shop", collection),
        path: path.iter().map(|name| (*name).to_owned()).collect(),
    }
}

fn shop(collection: &str) -> CollectionName {
    CollectionName::new("shop", collection)
}

#[test]
fn every_way_to_the_servers_is_written_and_read_back() {
    let store = store("roundtrip");
    let urls = [
        "mongodb://localhost",
        "mongodb://app@db.internal:27018/shop?authSource=users&directConnection=true",
        "mongodb://app@db1.internal,db2.internal:27018,[::1]:27019/shop?replicaSet=rs0",
        "mongodb+srv://app@cluster0.example.com/shop?tls=true",
        "mongodb://db.internal?tls=true&tlsCAFile=~/ca.pem&tlsCertificateKeyFile=~/me.pem",
    ];
    for (index, url) in urls.into_iter().enumerate() {
        let name = format!("c{index}");
        let saved = add(&store, &name, url).unwrap();
        assert_eq!(saved.config, config(url), "{url}");
        assert_eq!(store.find(&name).unwrap(), saved, "{url}");
    }
    assert_eq!(store.list().unwrap().skipped, []);

    let text = connections(&store);
    let blocks: Vec<&str> = text.split("[[connections]]\n").skip(1).collect();
    let after_kind = |index: usize| blocks[index].split_once("kind = \"mongodb\"\n").unwrap().1;
    assert_eq!(after_kind(0), "host = \"localhost\"\nread_only = false\n\n");
    assert_eq!(
        after_kind(1),
        "host = \"db.internal\"\nport = 27018\ndirect = true\ndatabase = \"shop\"\n\
         user = \"app\"\nauth_database = \"users\"\nread_only = false\n\n"
    );
    assert_eq!(
        after_kind(2),
        "hosts = [\"db1.internal\", \"db2.internal:27018\", \"[::1]:27019\"]\n\
         replica_set = \"rs0\"\ndatabase = \"shop\"\nuser = \"app\"\nauth_database = \"shop\"\n\
         read_only = false\n\n"
    );
    assert_eq!(
        after_kind(3),
        "host = \"cluster0.example.com\"\nsrv = true\ndatabase = \"shop\"\nuser = \"app\"\n\
         read_only = false\n\n[connections.tls]\nmode = \"verify-full\"\n\n"
    );
}

#[test]
fn the_password_is_in_the_keychain_and_not_in_the_file() {
    let store = store("password");
    let password = SecretString::from("the-password".to_owned());
    let config = config("mongodb://app@db1,db2/shop");
    let options = AddOptions::default();
    let saved = store
        .add("orders", &config, options, Some(&password), Prompt::Never)
        .unwrap();
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(text.contains("password = \"keychain\"\n"), "{text}");
    assert!(!text.contains("the-password"), "{text}");
    let kept = store.password(&saved, Prompt::Never).unwrap().unwrap();
    assert_eq!(kept.expose_secret(), "the-password");
}

#[test]
fn one_server_becomes_several_and_one_again() {
    let store = store("edited");
    add(&store, "orders", "mongodb://db1:27018/shop").unwrap();
    let edit = |url: &str| {
        let config = config(url);
        let update = Update {
            config: Some(&config),
            ..Update::default()
        };
        store.update("orders", update, Prompt::Never).unwrap();
        assert_eq!(store.find("orders").unwrap().config, config, "{url}");
        connections(&store)
    };
    let several = edit("mongodb://db1:27018,db2/shop");
    assert!(!several.contains("host ="), "{several}");
    assert!(!several.contains("port ="), "{several}");
    let dns = edit("mongodb+srv://db.example.com/shop");
    assert!(!dns.contains("hosts"), "{dns}");
    let one = edit("mongodb://db1:27018/shop");
    for gone in ["hosts", "srv", "[connections.tls]"] {
        assert!(!one.contains(gone), "{gone}: {one}");
    }
    let sql = edit("postgres://app@db1/shop");
    assert!(!sql.contains("mongodb"), "{sql}");
}

/// They come from versions that could not write there, and nobody was asked.
#[test]
fn a_connection_that_does_not_say_whether_it_writes_only_reads() {
    let store = store("read-only");
    let hosts = ["", "read_only = false\n", "read_only = true\n"];
    let blocks = hosts.map(|flag| format!("host = \"db1\"\n{flag}"));
    let before = write(&store, &blocks.each_ref().map(String::as_str));
    let flags = || {
        let listing = store.list().unwrap();
        assert_eq!(listing.skipped, []);
        let flags = listing.connections.iter().map(|saved| {
            assert_eq!(saved.read_only, saved.config.read_only);
            saved.read_only
        });
        flags.collect::<Vec<_>>()
    };
    assert_eq!(flags(), [true, false, true]);
    assert_eq!(fs::read_to_string(store.path()).unwrap(), before);

    // The next change writes it down, for any version after this one.
    for name in ["c0", "c1", "c2"] {
        let update = Update {
            config: Some(&config("mongodb://db2")),
            ..Update::default()
        };
        store.update(name, update, Prompt::Never).unwrap();
    }
    assert_eq!(flags(), [true, false, true]);
    let text = connections(&store);
    let written: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("read_only"))
        .collect();
    let (yes, no) = ("read_only = true", "read_only = false");
    assert_eq!(written, [yes, no, yes]);
    let copy = store.duplicate("c0", Some("copy"), Prompt::Never).unwrap();
    assert!(copy.saved.read_only);

    // Other databases are as they were.
    let text = before.replace("\"mongodb\"", "\"postgres\"");
    fs::write(store.path(), text).unwrap();
    assert_eq!(flags(), [false, false, true]);
}

#[test]
fn servers_that_do_not_go_together_are_refused() {
    let store = store("refused");
    let mut dns = config("mongodb+srv://db.example.com");
    dns.port = Some(27017);
    let mut direct = config("mongodb://db1,db2");
    direct.set.direct = true;
    let mut sql = config("postgres://db1/app");
    sql.set = ServerSet {
        srv: true,
        ..ServerSet::default()
    };
    for (config, message) in [
        (
            dns,
            "a name that DNS turns into the servers (srv) goes with no port and no other server",
        ),
        (
            direct,
            "a direct connection goes to one server, by its host and port",
        ),
        (sql, "PostgreSQL connections name one server"),
    ] {
        let options = AddOptions::default();
        let refused = store.add("a", &config, options, None, Prompt::Never);
        assert_eq!(refused.unwrap_err().to_string(), message);
    }
    let mut unnamed = config("mongodb://db1,db2");
    unnamed.host = None;
    let options = AddOptions::default();
    let saved = store
        .add("b", &unnamed, options, None, Prompt::Never)
        .unwrap();
    assert_eq!(saved.config.host.as_deref(), Some("localhost"));
    assert_eq!(store.find("b").unwrap(), saved);
}

#[test]
fn a_block_with_a_mistake_is_skipped_with_the_reason_and_kept() {
    let store = store("mistakes");
    let blocks = [
        ("hosts = [\"db1\"]\nsrv = false\nreplica_set = \"\"", None),
        (
            "host = \"db1\"\nhosts = [\"db2\"]",
            Some("`hosts` goes without `host` and `port`"),
        ),
        (
            "port = 27017\nhosts = [\"db2\"]",
            Some("`hosts` goes without `host` and `port`"),
        ),
        (
            "hosts = []",
            Some("`hosts` must be a list of servers, each \"host\" or \"host:port\""),
        ),
        (
            "hosts = \"db1,db2\"",
            Some("`hosts` must be a list of servers, each \"host\" or \"host:port\""),
        ),
        (
            "hosts = [\"db1\", \"db2:port\"]",
            Some("`hosts` must be a list of servers, each \"host\" or \"host:port\""),
        ),
        (
            "srv = true",
            Some(
                "a name that DNS turns into the servers (srv) goes with no port and no other server",
            ),
        ),
        (
            "host = \"db1\"\nsrv = \"yes\"",
            Some("`srv` must be true or false"),
        ),
        (
            "hosts = [\"db1\", \"db2\"]\ndirect = true",
            Some("a direct connection goes to one server, by its host and port"),
        ),
        (
            "host = \"db1\"\nauth_database = 5",
            Some("`auth_database` must be text"),
        ),
    ];
    let text = write(&store, &blocks.map(|(block, _)| block));
    let listing = store.list().unwrap();
    assert_eq!(listing.connections.len(), 1);
    let good = ConnectionConfig {
        read_only: true,
        ..config("mongodb://db1")
    };
    assert_eq!(listing.connections[0].config, good);
    let reasons: Vec<&str> = listing
        .skipped
        .iter()
        .map(|it| it.reason.as_str())
        .collect();
    let expected: Vec<&str> = blocks.iter().filter_map(|(_, reason)| *reason).collect();
    assert_eq!(reasons, expected);

    add(&store, "other", "postgres://localhost/other").unwrap();
    let after = fs::read_to_string(store.path()).unwrap();
    for block in text.split("\n\n").skip(1) {
        assert!(after.contains(block.trim_end()), "{block}\n---\n{after}");
    }
}

#[test]
fn links_go_with_the_connection() {
    let store = store("links");
    let saved = add(&store, "orders", "mongodb://db1/shop").unwrap();
    assert_eq!(saved.links, []);
    let link = |key: &LinkedKey, to: Option<&CollectionName>| {
        store.set_link(saved.id, key, to).unwrap().links
    };
    let customer = key("orders", &["customer_id"]);
    let dotted = key("orders.items", &["sku"]);
    link(&customer, Some(&shop("customers")));
    let links = link(&dotted, Some(&shop("products.all")));
    let text = connections(&store);
    assert!(
        text.contains(
            "[connections.links]\n\"shop.orders.customer_id\" = \"shop.customers\"\n\
             'shop.\"orders.items\".sku' = \"shop.products.all\"\n"
        ),
        "{text}"
    );
    assert_eq!(links.len(), 2);
    assert_eq!(
        (&links[0].key, &links[0].to),
        (&customer, &shop("customers"))
    );
    assert_eq!(
        (&links[1].key, &links[1].to),
        (&dotted, &shop("products.all"))
    );
    assert_eq!(store.find("orders").unwrap().links, links);

    let update = Update {
        name: Some("renamed"),
        ..Update::default()
    };
    store.update("orders", update, Prompt::Never).unwrap();
    assert_eq!(store.find("renamed").unwrap().links, links);
    let copy = store.duplicate("renamed", None, Prompt::Never).unwrap();
    assert_eq!(copy.saved.links, links);

    assert_eq!(link(&customer, Some(&shop("people")))[0].to, shop("people"));
    assert_eq!(link(&customer, None).len(), 1);
    assert_eq!(link(&dotted, None), []);
    assert_eq!(link(&dotted, None), [], "none to forget");
    let listing = store.list().unwrap();
    assert_eq!(listing.connections[0].links, []);
    assert_eq!(
        listing.connections[1].links, links,
        "the copy keeps its own"
    );
    let first = connections(&store);
    let first = first.split("[[connections]]").nth(1).unwrap();
    assert!(!first.contains("links"), "{first}");

    store.remove("renamed", Prompt::Never).unwrap();
    store.remove(&copy.saved.name, Prompt::Never).unwrap();
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(!text.contains("customer_id"), "{text}");
}

#[test]
fn a_link_that_cannot_be_read_counts_as_none_and_stays() {
    let store = store("odd-links");
    let links = "host = \"db1\"\n\n[connections.links]\n# by hand\n\
        \"shop.orders\" = \"shop.customers\"\n\"shop.orders.a\" = 5\n\
        \"shop.orders.b\" = \"customers\"\n'shop.\"orders\".customer_id' = \"shop.customers\"\n\
        \"shop.orders.customer_id\" = \"shop.people\"";
    write(&store, &[links, "host = \"db1\"\nlinks = \"none\""]);
    let listing = store.list().unwrap();
    assert_eq!(listing.skipped, []);
    let [first, second] = &listing.connections[..] else {
        panic!("{listing:?}");
    };
    assert_eq!(first.links.len(), 1);
    assert_eq!(first.links[0].to, shop("customers"));
    assert_eq!(second.links, []);

    // One name of the key is left, whichever way it was written.
    let customer = key("orders", &["customer_id"]);
    let changed = store.set_link(first.id, &customer, Some(&shop("buyers")));
    assert_eq!(changed.unwrap().links[0].to, shop("buyers"));
    let text = connections(&store);
    assert_eq!(text.matches("customer_id").count(), 1, "{text}");
    for kept in [
        "# by hand\n\"shop.orders\" =",
        "\"shop.orders.a\" = 5",
        "\"shop.orders.b\" =",
    ] {
        assert!(text.contains(kept), "{kept}: {text}");
    }
}

#[test]
fn only_mongodb_keeps_links() {
    let store = store("sql-links");
    let postgres = add(&store, "app", "postgres://db1/app").unwrap();
    let customer = key("orders", &["customer_id"]);
    let refused = store.set_link(postgres.id, &customer, Some(&shop("customers")));
    assert_eq!(
        refused.unwrap_err().to_string(),
        "PostgreSQL connections keep no links between collections"
    );

    let mongodb = add(&store, "orders", "mongodb://db1/shop").unwrap();
    let set = store.set_link(mongodb.id, &customer, Some(&shop("customers")));
    assert_eq!(set.unwrap().links.len(), 1);
    let config = config("postgres://db1/app");
    let update = Update {
        config: Some(&config),
        ..Update::default()
    };
    store.update("orders", update, Prompt::Never).unwrap();
    assert_eq!(store.find("orders").unwrap().links, []);
    assert!(!connections(&store).contains("links"));

    store.remove("orders", Prompt::Never).unwrap();
    let gone = store.set_link(mongodb.id, &customer, None).unwrap_err();
    assert!(matches!(gone, StoreError::ConnectionNotFound(_)), "{gone}");
}

/// A shell that reads no documents does what a querydo that does not know the kind does.
#[test]
fn a_store_without_mongodb_saves_none_and_loses_none() {
    let full = store("left-out");
    let store = ConnectionStore::new(
        full.path().parent().unwrap(),
        Arc::new(MemorySecrets::default()),
    )
    .without(Database::MongoDb);
    let refused = add(&store, "orders", "mongodb://db1,db2/shop").unwrap_err();
    assert!(matches!(refused, StoreError::NotSaved(Database::MongoDb)));
    assert_eq!(
        refused.to_string(),
        "MongoDB connections cannot be saved by this version"
    );
    add(&store, "local", "postgres://localhost/app").unwrap();
    let mongodb = config("mongodb://db1");
    let update = Update {
        config: Some(&mongodb),
        ..Update::default()
    };
    let refused = store.update("local", update, Prompt::Never).unwrap_err();
    assert!(matches!(refused, StoreError::NotSaved(_)), "{refused}");

    let saved = add(&full, "orders", "mongodb://db1,db2/shop").unwrap();
    let customer = key("orders", &["customer_id"]);
    let saved = full
        .set_link(saved.id, &customer, Some(&shop("customers")))
        .unwrap();
    let block = |text: &str| text[text.find("name = \"orders\"").unwrap()..].to_owned();
    let before = block(&connections(&full));

    let listing = store.list().unwrap();
    assert_eq!(listing.connections.len(), 1);
    assert_eq!(listing.skipped.len(), 1);
    assert_eq!(
        listing.skipped[0].reason,
        "kind `mongodb` is not supported by this version"
    );
    let unread = store.find("orders").unwrap_err();
    assert!(matches!(unread, StoreError::Unreadable { .. }), "{unread}");
    let taken = add(&store, "orders", "postgres://localhost/b").unwrap_err();
    assert!(matches!(taken, StoreError::NameTaken(_)), "{taken}");

    store.remove("local", Prompt::Never).unwrap();
    assert_eq!(block(&connections(&full)), before);
    assert_eq!(full.find("orders").unwrap(), saved);
}
