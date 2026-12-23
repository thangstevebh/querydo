//! [`MetadataOptions`] against the fake driver, on tokio's paused clock: what is old is read again,
//! a failure is not kept, and a read or a check nobody waits for is cancelled. The default does
//! none of it.

use std::sync::Arc;
use std::time::Duration;

use qd_core::{
    Checked, ColumnInfo, ConnectionConfig, DbKind, Error, Namespace, Relation, RelationDetails,
    RelationKind, Unchecked,
};
use qd_driver::testing::{FakeCatalog, FakeDriver, FakeNamespace, FakeRelation, FakeServer};
use qd_engine::{Engine, Load, Metadata, MetadataOptions, ScriptCheck, Secrets, Settings};
use tokio::time::{sleep, timeout};

const AGE: Duration = Duration::from_secs(30);
const AGENT: MetadataOptions = MetadataOptions {
    max_age: Some(AGE),
    cancel_unwanted: true,
};

fn relation(name: &str, columns: &[&str]) -> FakeRelation {
    let columns = columns
        .iter()
        .map(|name| ColumnInfo {
            name: (*name).to_owned(),
            type_name: "integer".to_owned(),
            ..ColumnInfo::default()
        })
        .collect();
    FakeRelation {
        denied: name == "payroll",
        ..FakeRelation::new(
            Relation {
                name: name.to_owned(),
                kind: RelationKind::Table,
                comment: None,
            },
            RelationDetails {
                columns,
                ..RelationDetails::default()
            },
        )
    }
}

fn catalog(orders: &[&str]) -> FakeCatalog {
    FakeCatalog {
        namespaces: vec![FakeNamespace {
            namespace: Namespace {
                name: "app".to_owned(),
                is_default: true,
            },
            relations: vec![
                relation("orders", orders),
                relation("items", &["id"]),
                relation("payroll", &["salary"]),
            ],
        }],
    }
}

async fn connected(options: MetadataOptions) -> (Metadata, Arc<FakeServer>) {
    let driver = FakeDriver::new(DbKind::Postgres);
    let server = driver.server();
    server.set_catalog(catalog(&["id"]));
    let engine = Engine::new(vec![Box::new(driver)], Settings::default());
    let metadata = engine.metadata_with(&ConnectionConfig::new(DbKind::Postgres), options);
    metadata.connect(&Secrets::default()).await.unwrap();
    (metadata, server)
}

async fn columns_of(metadata: &Metadata, relation: &str) -> usize {
    let details = metadata.details("app", relation).await.unwrap().unwrap();
    details.columns.len()
}

#[tokio::test(start_paused = true)]
async fn what_is_old_is_read_again() {
    let (metadata, server) = connected(AGENT).await;
    metadata.namespaces().await.unwrap();
    metadata.relations("app").await.unwrap();
    metadata.references("app", "orders").await.unwrap();
    assert_eq!(columns_of(&metadata, "orders").await, 1);
    let first = server.meta_reads();
    assert_eq!(first.len(), 4, "{first:?}");
    server.set_catalog(catalog(&["id", "total"]));

    sleep(AGE - Duration::from_millis(1)).await;
    metadata.namespaces().await.unwrap();
    metadata.relations("app").await.unwrap();
    metadata.references("app", "orders").await.unwrap();
    assert_eq!(columns_of(&metadata, "orders").await, 1);
    assert_eq!(server.meta_reads(), first);

    sleep(Duration::from_millis(1)).await;
    metadata.namespaces().await.unwrap();
    metadata.relations("app").await.unwrap();
    metadata.references("app", "orders").await.unwrap();
    assert_eq!(columns_of(&metadata, "orders").await, 2);
    assert_eq!(server.meta_reads(), [first.clone(), first].concat());
}

#[tokio::test(start_paused = true)]
async fn the_age_counts_from_the_question() {
    let (metadata, server) = connected(AGENT).await;
    server.set_meta_delay(Duration::from_secs(20));
    metadata.namespaces().await.unwrap();
    sleep(Duration::from_secs(10)).await;
    metadata.namespaces().await.unwrap();
    assert_eq!(server.meta_reads(), ["namespaces", "namespaces"]);
}

#[tokio::test(start_paused = true)]
async fn a_failure_is_not_kept() {
    let (metadata, server) = connected(AGENT).await;
    for _ in 0..2 {
        let refused = metadata.details("app", "payroll").await;
        assert!(matches!(refused, Err(Error::Database(_))), "{refused:?}");
    }
    assert_eq!(server.meta_reads().len(), 2);

    let (metadata, server) = connected(MetadataOptions::default()).await;
    for _ in 0..2 {
        assert!(metadata.details("app", "payroll").await.is_err());
    }
    assert_eq!(server.meta_reads().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_read_nobody_waits_for_is_cancelled() {
    let (metadata, server) = connected(AGENT).await;
    server.set_meta_delay(Duration::from_secs(20));
    let gone = timeout(Duration::from_secs(1), metadata.details("app", "orders")).await;
    assert!(gone.is_err());
    sleep(Duration::from_millis(1)).await;
    assert_eq!(server.running(), 0);
    assert!(server.journal().iter().any(|event| event == "cancel"));
    assert!(matches!(
        metadata.snapshot().details("app", "orders"),
        Load::NotLoaded
    ));
    server.set_meta_delay(Duration::ZERO);
    assert_eq!(columns_of(&metadata, "orders").await, 1);
}

#[tokio::test(start_paused = true)]
async fn one_caller_left_keeps_the_read() {
    let (metadata, server) = connected(AGENT).await;
    server.set_meta_delay(Duration::from_secs(5));
    let left = timeout(Duration::from_secs(1), metadata.details("app", "orders"));
    let (left, stayed) = tokio::join!(left, metadata.details("app", "orders"));
    assert!(left.is_err());
    assert!(stayed.unwrap().is_some());
    assert_eq!(server.meta_reads(), ["details app.orders"]);
}

#[tokio::test(start_paused = true)]
async fn a_read_left_in_the_queue_never_starts() {
    let (metadata, server) = connected(AGENT).await;
    server.set_meta_delay(Duration::from_secs(5));
    let first = metadata.details("app", "orders");
    let queued = timeout(Duration::from_secs(1), metadata.columns("app", &["items"]));
    let (first, queued) = tokio::join!(first, queued);
    assert!(first.unwrap().is_some());
    assert!(queued.is_err());
    metadata.close().await.unwrap();
    assert_eq!(server.meta_reads(), ["details app.orders"]);
}

/// A caller that comes while the read of the one before is being cancelled gets an answer of its
/// own, not that cancel.
#[tokio::test(start_paused = true)]
async fn a_caller_after_the_last_one_left_reads_again() {
    let (metadata, server) = connected(AGENT).await;
    server.set_meta_delay(Duration::from_secs(5));
    let left = timeout(Duration::from_secs(1), metadata.details("app", "orders")).await;
    assert!(left.is_err());
    assert_eq!(columns_of(&metadata, "orders").await, 1);
    assert_eq!(server.meta_reads().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn by_default_a_read_goes_on_for_the_cache() {
    let (metadata, server) = connected(MetadataOptions::default()).await;
    server.set_meta_delay(Duration::from_secs(5));
    let left = timeout(Duration::from_secs(1), metadata.details("app", "orders")).await;
    assert!(left.is_err());
    sleep(Duration::from_secs(5)).await;
    assert!(
        metadata
            .snapshot()
            .details("app", "orders")
            .loaded()
            .is_some()
    );
    sleep(AGE * 100).await;
    assert_eq!(columns_of(&metadata, "orders").await, 1);
    assert_eq!(server.meta_reads(), ["details app.orders"]);
    assert!(!server.journal().iter().any(|event| event == "cancel"));
}

#[tokio::test(start_paused = true)]
async fn a_check_nobody_waits_for_is_cancelled() {
    for (options, cancelled) in [(AGENT, true), (MetadataOptions::default(), false)] {
        let (metadata, server) = connected(options).await;
        let left = timeout(
            Duration::from_secs(1),
            metadata.check(1, "sleep 3000", true),
        )
        .await;
        assert!(left.is_err());
        sleep(Duration::from_millis(1)).await;
        assert_eq!(
            server.journal().iter().any(|event| event == "cancel"),
            cancelled
        );
        assert_eq!(metadata.check(2, "rows 1", true).await, Checked::Fine);
    }
}

#[tokio::test(start_paused = true)]
async fn a_script_stops_looking_at_names_once_it_changes_them() {
    let missing = "select 1 from missing";
    let (metadata, server) = connected(AGENT).await;
    let error = qd_core::DbError {
        code: Some("42P01".to_owned()),
        message: "relation \"missing\" does not exist".to_owned(),
        detail: None,
        hint: None,
        position: None,
    };
    server.answer(missing, qd_driver::testing::FakeAnswer::Error(error));
    let mut script = ScriptCheck::new(&metadata, 1, DbKind::Postgres);
    assert!(matches!(
        script.next(missing).await,
        Checked::Problem { .. }
    ));
    assert!(script.checks_names());
    let create = "create table missing (n int)";
    assert_eq!(script.next(create).await, Checked::Fine);
    assert!(!script.checks_names());
    assert_eq!(script.next(missing).await, Checked::Fine);
    assert_eq!(script.next("").await, Checked::Unchecked(Unchecked::Empty));
}
