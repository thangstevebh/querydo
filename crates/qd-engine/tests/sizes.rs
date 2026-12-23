//! The sizes of a namespace's tables on the metadata connection, against the fake driver, on
//! tokio's paused clock.

use std::sync::Arc;
use std::time::Duration;

use qd_core::{
    ConnectionConfig, DbKind, Error, Namespace, Relation, RelationDetails, RelationKind,
    RelationProperties, TableSize,
};
use qd_driver::testing::{FakeCatalog, FakeDriver, FakeNamespace, FakeRelation, FakeServer};
use qd_engine::{Engine, Load, Metadata, Node, SIZES_TIMEOUT, Secrets, Settings};
use tokio::time::sleep;

fn size(total: u64) -> TableSize {
    TableSize {
        total_bytes: total,
        data_bytes: total / 4,
        index_bytes: total - total / 4,
    }
}

/// A relation whose properties carry `total` bytes; `None` for one without a size, as a view.
fn relation(name: &str, total: Option<u64>) -> FakeRelation {
    let mut relation = FakeRelation::new(
        Relation {
            name: name.to_owned(),
            kind: if total.is_some() {
                RelationKind::Table
            } else {
                RelationKind::View
            },
            comment: None,
        },
        RelationDetails::default(),
    );
    relation.denied = name == "payroll";
    if let Some(total) = total {
        let size = size(total);
        relation.properties = RelationProperties {
            total_bytes: Some(size.total_bytes),
            data_bytes: Some(size.data_bytes),
            index_bytes: Some(size.index_bytes),
            ..RelationProperties::default()
        };
    }
    relation
}

/// `app`: `orders` 32 KiB, `customers` 8 KiB, the view `recent` without a size, `payroll` the
/// user may not read; `audit`: `events` 4 KiB.
fn catalog(orders: u64) -> FakeCatalog {
    let namespace = |name: &str, relations: Vec<FakeRelation>| FakeNamespace {
        namespace: Namespace {
            name: name.to_owned(),
            is_default: name == "app",
        },
        relations,
    };
    FakeCatalog {
        namespaces: vec![
            namespace(
                "app",
                vec![
                    relation("orders", Some(orders)),
                    relation("customers", Some(8_192)),
                    relation("recent", None),
                    relation("payroll", Some(1_024)),
                ],
            ),
            namespace("audit", vec![relation("events", Some(4_096))]),
        ],
    }
}

async fn connected(settings: Settings) -> (Metadata, Arc<FakeServer>) {
    let driver = FakeDriver::new(DbKind::Postgres);
    let server = driver.server();
    server.set_catalog(catalog(32_768));
    let engine = Engine::new(vec![Box::new(driver)], settings);
    let metadata = engine.metadata(&ConnectionConfig::new(DbKind::Postgres));
    metadata.connect(&Secrets::default()).await.unwrap();
    (metadata, server)
}

fn sized(sizes: &std::collections::BTreeMap<String, TableSize>) -> Vec<(&str, u64)> {
    sizes
        .iter()
        .map(|(name, size)| (name.as_str(), size.total_bytes))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn one_read_for_everyone_who_asks_then_the_cache() {
    let (metadata, server) = connected(Settings::default()).await;
    server.set_meta_delay(Duration::from_millis(100));
    let asks: Vec<_> = (0..3)
        .map(|_| {
            let metadata = metadata.clone();
            tokio::spawn(async move { metadata.sizes("app").await })
        })
        .collect();
    sleep(Duration::from_millis(10)).await;
    assert!(metadata.snapshot().sizes("app").is_loading());
    for ask in asks {
        let sizes = ask.await.unwrap().unwrap();
        assert_eq!(sized(&sizes), [("customers", 8_192), ("orders", 32_768)]);
    }
    let again = metadata.sizes("app").await.unwrap();
    assert_eq!(again["orders"], size(32_768));
    assert_eq!(server.meta_reads(), ["sizes app"]);
    assert!(metadata.snapshot().sizes("app").loaded().is_some());
    assert!(matches!(
        metadata.snapshot().sizes("audit"),
        Load::NotLoaded
    ));
}

#[tokio::test(start_paused = true)]
async fn a_namespace_that_is_not_there_has_no_sizes() {
    let (metadata, _server) = connected(Settings::default()).await;
    assert!(metadata.sizes("nowhere").await.unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_slow_read_gives_up_after_its_own_limit_and_stays_failed() {
    let settings = Settings {
        metadata_timeout: Duration::from_secs(30),
        ..Settings::default()
    };
    let (metadata, server) = connected(settings).await;
    server.set_meta_delay(Duration::from_secs(60));
    let started = tokio::time::Instant::now();
    let error = metadata.sizes("app").await.unwrap_err();
    assert_eq!(
        error,
        Error::TimedOut {
            after: SIZES_TIMEOUT
        }
    );
    assert!(started.elapsed() < SIZES_TIMEOUT + Duration::from_secs(1));
    assert_eq!(server.running(), 0, "the server still runs the read");
    assert!(server.journal().contains(&"cancel".to_owned()));
    assert!(matches!(
        metadata.snapshot().sizes("app"),
        Load::Failed(Error::TimedOut { .. })
    ));

    server.set_meta_delay(Duration::ZERO);
    let again = metadata.sizes("app").await.unwrap_err();
    assert!(matches!(again, Error::TimedOut { .. }), "{again:?}");
    assert_eq!(server.meta_reads(), ["sizes app"], "a failed read is kept");
    metadata
        .refresh(Node::Namespace("app".to_owned()))
        .await
        .unwrap();
    assert_eq!(metadata.sizes("app").await.unwrap().len(), 2);
    assert!(metadata.is_connected());
}

#[tokio::test(start_paused = true)]
async fn a_shorter_request_limit_applies_to_sizes_too() {
    let settings = Settings {
        metadata_timeout: Duration::from_secs(2),
        ..Settings::default()
    };
    let (metadata, server) = connected(settings).await;
    server.set_meta_delay(Duration::from_secs(60));
    let error = metadata.sizes("app").await.unwrap_err();
    assert_eq!(
        error,
        Error::TimedOut {
            after: Duration::from_secs(2)
        }
    );
}

#[tokio::test(start_paused = true)]
async fn refresh_of_the_namespace_or_connection_and_schema_changes_read_again() {
    let (metadata, server) = connected(Settings::default()).await;
    assert_eq!(metadata.sizes("app").await.unwrap()["orders"], size(32_768));
    metadata.sizes("audit").await.unwrap();
    server.set_catalog(catalog(65_536));

    metadata
        .refresh(Node::Relation {
            namespace: "app".to_owned(),
            relation: "orders".to_owned(),
        })
        .await
        .unwrap();
    assert!(
        metadata.snapshot().sizes("app").loaded().is_some(),
        "a relation's refresh keeps the namespace's sizes"
    );
    metadata
        .refresh(Node::Namespace("app".to_owned()))
        .await
        .unwrap();
    assert!(matches!(metadata.snapshot().sizes("app"), Load::NotLoaded));
    assert!(metadata.snapshot().sizes("audit").loaded().is_some());
    assert_eq!(metadata.sizes("app").await.unwrap()["orders"], size(65_536));

    server.set_catalog(catalog(16_384));
    metadata.invalidate();
    assert!(matches!(
        metadata.snapshot().sizes("audit"),
        Load::NotLoaded
    ));
    assert_eq!(metadata.sizes("app").await.unwrap()["orders"], size(16_384));

    server.set_catalog(catalog(8_192));
    metadata.refresh(Node::Connection).await.unwrap();
    assert_eq!(metadata.sizes("app").await.unwrap()["orders"], size(8_192));
    let reads = server.meta_reads();
    let sizes: Vec<&String> = reads.iter().filter(|r| r.starts_with("sizes")).collect();
    assert_eq!(
        sizes,
        [
            "sizes app",
            "sizes audit",
            "sizes app",
            "sizes app",
            "sizes app"
        ]
    );
}

/// Properties read later than the tree's sizes put their number in the tree; before the namespace's
/// sizes are read, they leave them unread.
#[tokio::test(start_paused = true)]
async fn properties_bring_the_tree_their_size() {
    let (metadata, server) = connected(Settings::default()).await;
    metadata.properties("app", "customers").await.unwrap();
    assert!(matches!(metadata.snapshot().sizes("app"), Load::NotLoaded));

    metadata.sizes("app").await.unwrap();
    server.set_catalog(catalog(98_304));
    let mut changes = metadata.changes();
    changes.mark_unchanged();
    let properties = metadata.properties("app", "orders").await.unwrap().unwrap();
    assert_eq!(properties.total_bytes, Some(98_304));
    assert!(changes.has_changed().unwrap(), "the tree hears of it");
    let snapshot = metadata.snapshot();
    let sizes = snapshot.sizes("app");
    let sizes = sizes.loaded().unwrap();
    assert_eq!(sizes["orders"], size(98_304));
    assert_eq!(sizes["customers"], size(8_192));
    assert_eq!(
        server
            .meta_reads()
            .iter()
            .filter(|r| r.starts_with("sizes"))
            .count(),
        1
    );

    let view = metadata.properties("app", "recent").await.unwrap().unwrap();
    assert_eq!(view.total_bytes, None);
    assert!(
        !metadata
            .snapshot()
            .sizes("app")
            .loaded()
            .unwrap()
            .contains_key("recent")
    );
}

#[tokio::test(start_paused = true)]
async fn a_queued_read_fails_with_the_connection_and_is_read_again_later() {
    let (metadata, server) = connected(Settings::default()).await;
    server.set_meta_delay(Duration::from_millis(100));
    let under_way = {
        let metadata = metadata.clone();
        tokio::spawn(async move { metadata.relations("app").await.map(|r| r.len()) })
    };
    let queued = {
        let metadata = metadata.clone();
        tokio::spawn(async move { metadata.sizes("app").await })
    };
    sleep(Duration::from_millis(10)).await;
    server.lose_connections();
    assert_eq!(under_way.await.unwrap().unwrap(), 4);
    let error = queued.await.unwrap().unwrap_err();
    assert!(matches!(error, Error::ConnectionLost { .. }), "{error:?}");
    assert!(matches!(metadata.snapshot().sizes("app"), Load::NotLoaded));

    server.set_meta_delay(Duration::ZERO);
    metadata.connect(&Secrets::default()).await.unwrap();
    assert_eq!(metadata.sizes("app").await.unwrap().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn the_estimate_counts_the_sizes() {
    let (metadata, _server) = connected(Settings::default()).await;
    metadata.relations("app").await.unwrap();
    let before = metadata.estimated_bytes();
    metadata.sizes("app").await.unwrap();
    assert!(metadata.estimated_bytes() > before);
    metadata.invalidate();
    metadata.sizes("app").await.unwrap();
    assert!(metadata.estimated_bytes() < before + 1_000);
}
