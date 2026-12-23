//! The metadata connection and its cache against the fake driver, on tokio's paused clock.

use std::sync::Arc;
use std::time::Duration;

use qd_core::{
    ColumnInfo, ConnectErrorKind, ConnectionConfig, DbKind, Error, Namespace, Reference, Relation,
    RelationDetails, RelationKind, RelationProperties, TriggerEvent, TriggerInfo, TriggerTiming,
};
use qd_driver::testing::{FakeCatalog, FakeDriver, FakeNamespace, FakeRelation, FakeServer};
use qd_engine::{Engine, Load, Metadata, Node, Secrets, Settings};
use tokio::time::sleep;

fn column(name: &str) -> ColumnInfo {
    ColumnInfo {
        name: name.to_owned(),
        type_name: "integer".to_owned(),
        nullable: true,
        default: None,
        comment: None,
        primary_key: false,
        ..ColumnInfo::default()
    }
}

fn relation(name: &str, columns: &[&str]) -> FakeRelation {
    FakeRelation {
        ddl: format!("CREATE TABLE {name} ();"),
        denied: name == "payroll",
        ..FakeRelation::new(
            Relation {
                name: name.to_owned(),
                kind: RelationKind::Table,
                comment: None,
            },
            RelationDetails {
                columns: columns.iter().map(|c| column(c)).collect(),
                ..RelationDetails::default()
            },
        )
    }
}

/// `orders`, with a key of `items` pointing at it, one trigger and a row estimate.
fn orders() -> FakeRelation {
    let mut orders = relation("orders", &["id", "total"]);
    orders.references = vec![Reference {
        name: Some("items_order_fk".to_owned()),
        namespace: "app".to_owned(),
        relation: "items".to_owned(),
        columns: vec!["order_id".to_owned()],
        referenced: vec!["id".to_owned()],
        on_delete: None,
        on_update: None,
    }];
    orders.triggers = vec![TriggerInfo {
        name: "orders_touch".to_owned(),
        timing: TriggerTiming::After,
        events: vec![TriggerEvent::Update],
        row_level: true,
        enabled: true,
        definition: Some("CREATE TRIGGER orders_touch …".to_owned()),
        function: None,
    }];
    orders.properties = RelationProperties {
        estimated_rows: Some(3),
        comment: Some("what was bought".to_owned()),
        ..RelationProperties::default()
    };
    orders
}

fn catalog() -> FakeCatalog {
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
                    orders(),
                    relation("customers", &["id", "name"]),
                    relation("items", &["id"]),
                    relation("payroll", &["salary"]),
                ],
            ),
            namespace("audit", vec![relation("events", &["at"])]),
        ],
    }
}

fn engine_with(settings: Settings) -> (Engine, Arc<FakeServer>) {
    let driver = FakeDriver::new(DbKind::Postgres);
    let server = driver.server();
    server.set_catalog(catalog());
    (Engine::new(vec![Box::new(driver)], settings), server)
}

async fn connected(settings: Settings) -> (Metadata, Arc<FakeServer>) {
    let (engine, server) = engine_with(settings);
    let metadata = engine.metadata(&ConnectionConfig::new(DbKind::Postgres));
    metadata.connect(&Secrets::default()).await.unwrap();
    (metadata, server)
}

fn names(columns: &[ColumnInfo]) -> Vec<&str> {
    columns.iter().map(|c| c.name.as_str()).collect()
}

#[tokio::test(start_paused = true)]
async fn reads_once_then_answers_from_the_cache() {
    let (metadata, server) = connected(Settings::default()).await;
    assert!(metadata.is_connected());
    assert!(matches!(metadata.snapshot().namespaces(), Load::NotLoaded));
    let first = metadata.namespaces().await.unwrap();
    let again = metadata.namespaces().await.unwrap();
    assert!(Arc::ptr_eq(&first, &again));
    assert_eq!(server.meta_reads(), ["namespaces"]);
    let snapshot = metadata.snapshot();
    let namespaces = snapshot.namespaces();
    let listed: Vec<&str> = namespaces
        .loaded()
        .unwrap()
        .iter()
        .map(|n| n.name.as_str())
        .collect();
    assert_eq!(listed, ["app", "audit"]);
}

#[tokio::test(start_paused = true)]
async fn the_same_request_at_once_reads_once() {
    let (metadata, server) = connected(Settings::default()).await;
    server.set_meta_delay(Duration::from_millis(100));
    let mut changes = metadata.changes();
    let before = *changes.borrow_and_update();
    let tasks: Vec<_> = (0..3)
        .map(|_| {
            let metadata = metadata.clone();
            tokio::spawn(async move { metadata.relations("app").await })
        })
        .collect();
    sleep(Duration::from_millis(10)).await;
    assert!(metadata.snapshot().relations("app").is_loading());
    assert!(changes.has_changed().unwrap());
    let mut answers = Vec::new();
    for task in tasks {
        answers.push(task.await.unwrap().unwrap());
    }
    assert!(answers.iter().all(|a| Arc::ptr_eq(a, &answers[0])));
    assert_eq!(answers[0].len(), 4);
    assert_eq!(server.meta_reads(), ["relations app"]);
    assert!(*changes.borrow_and_update() > before);
}

#[tokio::test(start_paused = true)]
async fn columns_read_only_what_is_missing_in_one_read() {
    let (metadata, server) = connected(Settings::default()).await;
    let first = metadata
        .columns("app", &["orders", "customers", "orders"])
        .await
        .unwrap();
    assert_eq!(first.keys().collect::<Vec<_>>(), ["customers", "orders"]);
    assert_eq!(names(&first["orders"]), ["id", "total"]);
    let second = metadata
        .columns("app", &["orders", "items", "nope"])
        .await
        .unwrap();
    assert_eq!(second.keys().collect::<Vec<_>>(), ["items", "orders"]);
    assert_eq!(
        server.meta_reads(),
        ["columns app orders, customers", "columns app items, nope"]
    );
    assert!(matches!(
        metadata.snapshot().columns("app", "nope"),
        Load::NotLoaded
    ));
    assert!(metadata.columns("app", &[]).await.unwrap().is_empty());
}

/// A caller waits on a read another caller started; its own missing relation goes in a read
/// of its own.
#[tokio::test(start_paused = true)]
async fn columns_wait_on_a_read_under_way() {
    let (metadata, server) = connected(Settings::default()).await;
    server.set_meta_delay(Duration::from_millis(100));
    let first = {
        let metadata = metadata.clone();
        tokio::spawn(async move { metadata.columns("app", &["orders"]).await })
    };
    sleep(Duration::from_millis(10)).await;
    let second = metadata.columns("app", &["orders", "items"]).await.unwrap();
    assert_eq!(second.keys().collect::<Vec<_>>(), ["items", "orders"]);
    assert_eq!(first.await.unwrap().unwrap().len(), 1);
    assert_eq!(
        server.meta_reads(),
        ["columns app orders", "columns app items"]
    );
}

#[tokio::test(start_paused = true)]
async fn details_fill_the_columns() {
    let (metadata, server) = connected(Settings::default()).await;
    let details = metadata.details("app", "orders").await.unwrap().unwrap();
    assert_eq!(names(&details.columns), ["id", "total"]);
    let columns = metadata.columns("app", &["orders"]).await.unwrap();
    assert_eq!(names(&columns["orders"]), ["id", "total"]);
    assert_eq!(server.meta_reads(), ["details app.orders"]);
    assert_eq!(metadata.details("app", "gone").await.unwrap(), None);
    assert!(matches!(
        metadata.snapshot().details("app", "gone"),
        Load::NotLoaded
    ));
}

/// Each part is read once, on its own, and kept; a relation that is gone answers `None` and
/// leaves nothing behind.
#[tokio::test(start_paused = true)]
async fn references_triggers_and_properties_are_read_once_each() {
    let (metadata, server) = connected(Settings::default()).await;
    for _ in 0..2 {
        let references = metadata.references("app", "orders").await.unwrap().unwrap();
        assert_eq!(references[0].relation, "items");
        let triggers = metadata.triggers("app", "orders").await.unwrap().unwrap();
        assert_eq!(triggers[0].name, "orders_touch");
        let properties = metadata.properties("app", "orders").await.unwrap().unwrap();
        assert_eq!(properties.estimated_rows, Some(3));
    }
    assert_eq!(
        server.meta_reads(),
        [
            "references app.orders",
            "triggers app.orders",
            "properties app.orders"
        ]
    );
    let snapshot = metadata.snapshot();
    let cached = snapshot.references("app", "orders");
    let again = metadata.references("app", "orders").await.unwrap().unwrap();
    assert!(Arc::ptr_eq(cached.loaded().unwrap(), &again));
    assert!(snapshot.triggers("app", "orders").loaded().is_some());
    assert!(snapshot.properties("app", "orders").loaded().is_some());
    assert!(matches!(snapshot.details("app", "orders"), Load::NotLoaded));

    let empty = metadata.triggers("app", "items").await.unwrap().unwrap();
    assert!(empty.is_empty());
    assert_eq!(metadata.references("app", "gone").await.unwrap(), None);
    assert_eq!(metadata.triggers("app", "gone").await.unwrap(), None);
    assert_eq!(metadata.properties("app", "gone").await.unwrap(), None);
    let snapshot = metadata.snapshot();
    assert!(matches!(
        snapshot.references("app", "gone"),
        Load::NotLoaded
    ));
    assert!(matches!(
        snapshot.properties("app", "gone"),
        Load::NotLoaded
    ));
}

/// The same part asked for at once is read once; a refused part keeps its error, and the other
/// parts of the relation are read as usual.
#[tokio::test(start_paused = true)]
async fn parts_wait_together_and_fail_alone() {
    let (metadata, server) = connected(Settings::default()).await;
    server.set_meta_delay(Duration::from_millis(100));
    let tasks: Vec<_> = (0..3)
        .map(|_| {
            let metadata = metadata.clone();
            tokio::spawn(async move { metadata.properties("app", "orders").await })
        })
        .collect();
    sleep(Duration::from_millis(10)).await;
    assert!(metadata.snapshot().properties("app", "orders").is_loading());
    for task in tasks {
        assert!(task.await.unwrap().unwrap().is_some());
    }
    assert_eq!(server.meta_reads(), ["properties app.orders"]);
    server.set_meta_delay(Duration::ZERO);

    let denied = metadata.triggers("app", "payroll").await.unwrap_err();
    assert!(matches!(&denied, Error::Database(db) if db.code.as_deref() == Some("42501")));
    assert!(matches!(
        metadata.snapshot().triggers("app", "payroll"),
        Load::Failed(ref error) if *error == denied
    ));
    assert_eq!(
        metadata.triggers("app", "payroll").await.unwrap_err(),
        denied
    );
    assert_eq!(server.meta_reads().len(), 2, "the error is kept");
    let snapshot = metadata.snapshot();
    assert!(matches!(
        snapshot.references("app", "payroll"),
        Load::NotLoaded
    ));
    assert!(matches!(
        snapshot.details("app", "payroll"),
        Load::NotLoaded
    ));
}

/// Refresh of a relation, of its namespace, and a statement that changes the schema forget the
/// parts; an answer that comes after stays out of the cache.
#[tokio::test(start_paused = true)]
async fn parts_are_forgotten_with_their_relation() {
    let (metadata, server) = connected(Settings::default()).await;
    let read_all = || async {
        metadata.references("app", "orders").await.unwrap();
        metadata.triggers("app", "orders").await.unwrap();
        metadata.properties("app", "orders").await.unwrap();
    };
    let all_forgotten = |metadata: &Metadata| {
        let snapshot = metadata.snapshot();
        matches!(snapshot.references("app", "orders"), Load::NotLoaded)
            && matches!(snapshot.triggers("app", "orders"), Load::NotLoaded)
            && matches!(snapshot.properties("app", "orders"), Load::NotLoaded)
    };
    read_all().await;
    metadata
        .refresh(Node::Relation {
            namespace: "app".to_owned(),
            relation: "orders".to_owned(),
        })
        .await
        .unwrap();
    assert!(all_forgotten(&metadata));
    read_all().await;
    metadata
        .refresh(Node::Namespace("app".to_owned()))
        .await
        .unwrap();
    assert!(all_forgotten(&metadata));
    read_all().await;
    metadata.invalidate();
    assert!(all_forgotten(&metadata));

    server.set_meta_delay(Duration::from_millis(100));
    let late = {
        let metadata = metadata.clone();
        tokio::spawn(async move { metadata.references("app", "orders").await })
    };
    sleep(Duration::from_millis(10)).await;
    metadata.invalidate();
    assert_eq!(late.await.unwrap().unwrap().unwrap().len(), 1);
    assert!(all_forgotten(&metadata));
    let reads = server.meta_reads();
    assert_eq!(
        reads.iter().filter(|r| r.starts_with("references")).count(),
        4
    );
}

/// A part queued behind a read that meets the lost connection fails with it, and is left not
/// loaded.
#[tokio::test(start_paused = true)]
async fn queued_parts_fail_with_the_connection() {
    let (metadata, server) = connected(Settings::default()).await;
    server.set_meta_delay(Duration::from_millis(100));
    let under_way = {
        let metadata = metadata.clone();
        tokio::spawn(async move { metadata.relations("app").await.map(|r| r.len()) })
    };
    let next = {
        let metadata = metadata.clone();
        tokio::spawn(async move { metadata.triggers("app", "orders").await.map(|_| ()) })
    };
    let queued = {
        let metadata = metadata.clone();
        tokio::spawn(async move { metadata.properties("app", "orders").await.map(|_| ()) })
    };
    sleep(Duration::from_millis(10)).await;
    server.lose_connections();
    assert_eq!(under_way.await.unwrap().unwrap(), 4);
    for task in [next, queued] {
        let error = task.await.unwrap().unwrap_err();
        assert!(matches!(error, Error::ConnectionLost { .. }), "{error:?}");
    }
    let snapshot = metadata.snapshot();
    assert!(matches!(
        snapshot.triggers("app", "orders"),
        Load::NotLoaded
    ));
    assert!(matches!(
        snapshot.properties("app", "orders"),
        Load::NotLoaded
    ));
    assert!(!metadata.is_connected());
}

#[tokio::test(start_paused = true)]
async fn ddl_is_read_each_time() {
    let (metadata, server) = connected(Settings::default()).await;
    for _ in 0..2 {
        let ddl = metadata.ddl("app", "orders").await.unwrap();
        assert_eq!(ddl.as_deref(), Some("CREATE TABLE orders ();"));
    }
    assert_eq!(metadata.ddl("app", "gone").await.unwrap(), None);
    assert_eq!(
        server.meta_reads(),
        ["ddl app.orders", "ddl app.orders", "ddl app.gone"]
    );
}

/// A failed part keeps its error until refreshed; the others are not touched.
#[tokio::test(start_paused = true)]
async fn an_error_stays_at_its_node() {
    let (metadata, server) = connected(Settings::default()).await;
    let denied = metadata.details("app", "payroll").await.unwrap_err();
    assert!(matches!(&denied, Error::Database(db) if db.code.as_deref() == Some("42501")));
    assert!(matches!(
        metadata.snapshot().details("app", "payroll"),
        Load::Failed(ref error) if *error == denied
    ));
    assert_eq!(
        metadata.details("app", "payroll").await.unwrap_err(),
        denied
    );
    assert!(metadata.details("app", "orders").await.unwrap().is_some());
    assert_eq!(
        server.meta_reads(),
        ["details app.payroll", "details app.orders"]
    );
    let retried = metadata
        .refresh(Node::Relation {
            namespace: "app".to_owned(),
            relation: "payroll".to_owned(),
        })
        .await;
    assert_eq!(retried.unwrap_err(), denied);
    assert_eq!(server.meta_reads().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_slow_read_is_cancelled_after_the_time_limit() {
    let settings = Settings {
        metadata_timeout: Duration::from_secs(30),
        ..Settings::default()
    };
    let (metadata, server) = connected(settings).await;
    server.set_meta_delay(Duration::from_secs(60));
    let started = tokio::time::Instant::now();
    let error = metadata.relations("app").await.unwrap_err();
    assert_eq!(
        error,
        Error::TimedOut {
            after: Duration::from_secs(30)
        }
    );
    assert!(started.elapsed() < Duration::from_secs(31));
    assert_eq!(server.running(), 0, "the server still runs the read");
    assert!(server.journal().contains(&"cancel".to_owned()));
    assert!(matches!(
        metadata.snapshot().relations("app"),
        Load::Failed(Error::TimedOut { .. })
    ));
    assert!(metadata.is_connected());

    server.set_meta_delay(Duration::ZERO);
    metadata
        .refresh(Node::Namespace("app".to_owned()))
        .await
        .unwrap();
    assert_eq!(metadata.relations("app").await.unwrap().len(), 4);
}

#[tokio::test(start_paused = true)]
async fn a_lost_connection_keeps_the_cache() {
    let (metadata, server) = connected(Settings::default()).await;
    metadata.namespaces().await.unwrap();
    metadata.columns("app", &["orders"]).await.unwrap();
    server.lose_connections();
    let error = metadata.relations("app").await.unwrap_err();
    assert!(matches!(error, Error::ConnectionLost { .. }), "{error:?}");
    assert!(!metadata.is_connected());

    let snapshot = metadata.snapshot();
    assert!(snapshot.namespaces().loaded().is_some());
    assert!(snapshot.columns("app", "orders").loaded().is_some());
    assert!(matches!(snapshot.relations("app"), Load::NotLoaded));
    assert!(metadata.namespaces().await.is_ok());
    let reads = server.meta_reads().len();
    let error = metadata.relations("app").await.unwrap_err();
    assert!(matches!(error, Error::ConnectionLost { .. }));
    let error = metadata.refresh(Node::Connection).await.unwrap_err();
    assert!(matches!(error, Error::ConnectionLost { .. }));
    assert!(metadata.snapshot().namespaces().loaded().is_some());
    assert_eq!(server.meta_reads().len(), reads, "read while not open");

    metadata.connect(&Secrets::default()).await.unwrap();
    assert_eq!(metadata.relations("app").await.unwrap().len(), 4);
    assert_eq!(server.open_sessions(), 1);
}

/// The read under way when the connection goes finishes; the next one meets the lost
/// connection, and one queued behind it fails with the actor. Nothing is left loading.
#[tokio::test(start_paused = true)]
async fn queued_reads_fail_with_the_connection() {
    let (metadata, server) = connected(Settings::default()).await;
    server.set_meta_delay(Duration::from_millis(100));
    let spawn = |read: &'static str| {
        let metadata = metadata.clone();
        tokio::spawn(async move {
            match read {
                "namespaces" => metadata.namespaces().await.map(|n| n.len()),
                namespace => metadata.relations(namespace).await.map(|r| r.len()),
            }
        })
    };
    let under_way = spawn("app");
    let next = spawn("audit");
    let queued = spawn("namespaces");
    sleep(Duration::from_millis(10)).await;
    server.lose_connections();
    assert_eq!(under_way.await.unwrap().unwrap(), 4);
    for task in [next, queued] {
        let error = task.await.unwrap().unwrap_err();
        assert!(matches!(error, Error::ConnectionLost { .. }), "{error:?}");
    }
    assert_eq!(server.meta_reads(), ["relations app", "relations audit"]);
    let snapshot = metadata.snapshot();
    assert!(snapshot.relations("app").loaded().is_some());
    assert!(matches!(snapshot.relations("audit"), Load::NotLoaded));
    assert!(matches!(snapshot.namespaces(), Load::NotLoaded));
    assert!(!metadata.is_connected());
}

#[tokio::test(start_paused = true)]
async fn invalidate_forgets_everything_and_keeps_late_answers_out() {
    let (metadata, server) = connected(Settings::default()).await;
    metadata.namespaces().await.unwrap();
    metadata.columns("app", &["orders"]).await.unwrap();
    server.set_meta_delay(Duration::from_millis(100));
    let late = {
        let metadata = metadata.clone();
        tokio::spawn(async move { metadata.relations("app").await })
    };
    sleep(Duration::from_millis(10)).await;
    metadata.invalidate();
    assert_eq!(late.await.unwrap().unwrap().len(), 4);

    let snapshot = metadata.snapshot();
    assert!(matches!(snapshot.namespaces(), Load::NotLoaded));
    assert!(matches!(snapshot.relations("app"), Load::NotLoaded));
    assert!(matches!(snapshot.columns("app", "orders"), Load::NotLoaded));
    server.set_meta_delay(Duration::ZERO);
    metadata.relations("app").await.unwrap();
    assert_eq!(
        server.meta_reads(),
        [
            "namespaces",
            "columns app orders",
            "relations app",
            "relations app"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn refresh_forgets_the_node_and_what_is_under_it() {
    let (metadata, server) = connected(Settings::default()).await;
    metadata.namespaces().await.unwrap();
    metadata.relations("app").await.unwrap();
    metadata.relations("audit").await.unwrap();
    metadata.details("app", "orders").await.unwrap();
    metadata.columns("app", &["items"]).await.unwrap();
    let reads = server.meta_reads().len();

    let orders = Node::Relation {
        namespace: "app".to_owned(),
        relation: "orders".to_owned(),
    };
    metadata.refresh(orders).await.unwrap();
    assert_eq!(server.meta_reads()[reads..], ["details app.orders"]);
    assert!(
        metadata
            .snapshot()
            .columns("app", "items")
            .loaded()
            .is_some()
    );

    metadata
        .refresh(Node::Namespace("app".to_owned()))
        .await
        .unwrap();
    let snapshot = metadata.snapshot();
    assert!(snapshot.relations("app").loaded().is_some());
    assert!(matches!(snapshot.columns("app", "items"), Load::NotLoaded));
    assert!(matches!(snapshot.details("app", "orders"), Load::NotLoaded));
    assert!(snapshot.relations("audit").loaded().is_some());

    metadata.refresh(Node::Connection).await.unwrap();
    let snapshot = metadata.snapshot();
    assert!(snapshot.namespaces().loaded().is_some());
    assert!(matches!(snapshot.relations("audit"), Load::NotLoaded));
    assert_eq!(
        server.meta_reads()[reads..],
        ["details app.orders", "relations app", "namespaces"]
    );
}

#[tokio::test(start_paused = true)]
async fn the_server_is_known_from_the_first_connect_on() {
    let (engine, server) = engine_with(Settings::default());
    let mut config = ConnectionConfig::new(DbKind::Postgres);
    config
        .options
        .insert("fake.product".to_owned(), "MariaDB".to_owned());
    let metadata = engine.metadata(&config);
    assert_eq!(metadata.server(), None);
    assert!(metadata.connect(&Secrets::default()).await.is_ok());
    let product = |metadata: &Metadata| metadata.server().map(|server| server.product);
    assert_eq!(product(&metadata).as_deref(), Some("MariaDB"));
    server.lose_connections();
    assert!(metadata.namespaces().await.is_err());
    assert!(!metadata.is_connected());
    assert_eq!(product(&metadata).as_deref(), Some("MariaDB"));
    assert_eq!(product(&metadata.clone()).as_deref(), Some("MariaDB"));
}

#[tokio::test(start_paused = true)]
async fn nothing_is_read_before_connect() {
    let (engine, server) = engine_with(Settings::default());
    let metadata = engine.metadata(&ConnectionConfig::new(DbKind::Postgres));
    assert!(!metadata.is_connected());
    for error in [
        metadata.namespaces().await.unwrap_err(),
        metadata.ddl("app", "orders").await.unwrap_err(),
        metadata
            .columns("app", &["orders"])
            .await
            .map(|_| ())
            .unwrap_err(),
    ] {
        assert!(matches!(error, Error::ConnectionLost { .. }), "{error:?}");
    }
    assert!(matches!(
        metadata.snapshot().columns("app", "orders"),
        Load::NotLoaded
    ));
    assert!(server.meta_reads().is_empty());
    assert_eq!(server.open_sessions(), 0);
}

#[tokio::test(start_paused = true)]
async fn connect_errors_come_back_as_they_are() {
    let (engine, server) = engine_with(Settings::default());
    let mut config = ConnectionConfig::new(DbKind::Postgres);
    config
        .options
        .insert("fake.connect".to_owned(), "auth".to_owned());
    let metadata = engine.metadata(&config);
    let error = metadata.connect(&Secrets::default()).await.unwrap_err();
    assert!(matches!(
        error,
        Error::Connect {
            kind: ConnectErrorKind::Auth,
            ..
        }
    ));
    assert!(!metadata.is_connected());
    assert_eq!(server.open_sessions(), 0);

    let none = Engine::new(Vec::new(), Settings::default());
    let error = none
        .metadata(&ConnectionConfig::new(DbKind::Sqlite))
        .connect(&Secrets::default())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Unsupported(_)));
}

#[tokio::test(start_paused = true)]
async fn close_keeps_the_cache_and_dropping_the_last_handle_closes() {
    let (metadata, server) = connected(Settings::default()).await;
    metadata.connect(&Secrets::default()).await.unwrap();
    assert_eq!(server.open_sessions(), 1, "connect twice opens once");
    metadata.namespaces().await.unwrap();
    metadata.close().await.unwrap();
    assert!(!metadata.is_connected());
    assert_eq!(server.open_sessions(), 0);
    assert!(metadata.snapshot().namespaces().loaded().is_some());

    metadata.connect(&Secrets::default()).await.unwrap();
    let clone = metadata.clone();
    drop(metadata);
    assert_eq!(server.open_sessions(), 1);
    drop(clone);
    sleep(Duration::from_millis(10)).await;
    assert_eq!(server.open_sessions(), 0);
}

#[tokio::test(start_paused = true)]
async fn the_estimate_follows_what_is_loaded() {
    let (metadata, _server) = connected(Settings::default()).await;
    let empty = metadata.estimated_bytes();
    metadata.namespaces().await.unwrap();
    let with_namespaces = metadata.estimated_bytes();
    metadata.details("app", "orders").await.unwrap();
    let with_details = metadata.estimated_bytes();
    assert!(empty < with_namespaces && with_namespaces < with_details);
    let mut before = with_details;
    for part in ["references", "triggers", "properties"] {
        match part {
            "references" => drop(metadata.references("app", "orders").await.unwrap()),
            "triggers" => drop(metadata.triggers("app", "orders").await.unwrap()),
            _ => drop(metadata.properties("app", "orders").await.unwrap()),
        }
        let now = metadata.estimated_bytes();
        assert!(now > before, "{part}: {now} after {before}");
        before = now;
    }
    metadata.invalidate();
    assert_eq!(metadata.estimated_bytes(), empty);
}
