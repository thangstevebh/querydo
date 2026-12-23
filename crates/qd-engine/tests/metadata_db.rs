//! [`Metadata`] against PostgreSQL 18, MySQL 8.4, MariaDB 11.8, SQL Server 2022 of
//! `docker/compose.yml` and a SQLite file: a small schema of its own, read through the cache, changed behind its back, then
//! refreshed and invalidated.

mod common;

use common::meta::{Server, Target, exec};
use qd_core::KeyKind;
use qd_engine::{Engine, Load, Metadata, Node, Secrets, Settings};

const NAMESPACE: &str = "qd_engine_meta";

fn namespace(target: &Target) -> &'static str {
    match target.server {
        Server::Sqlite => "main",
        _ => NAMESPACE,
    }
}

/// SQLite takes no namespace in a foreign key or an index target.
fn name(target: &Target, relation: &str) -> String {
    match target.server {
        Server::Sqlite => relation.to_owned(),
        _ => format!("{NAMESPACE}.{relation}"),
    }
}

fn fixture(target: &Target) -> Vec<String> {
    let (parent, child) = (name(target, "parent"), name(target, "child"));
    vec![
        format!("create table {parent} (id integer primary key, code varchar(20) not null)"),
        format!(
            "create table {child} (id integer primary key, parent_id integer, \
             name varchar(40), constraint child_parent_fk foreign key (parent_id) \
             references {parent} (id))"
        ),
        format!("create index child_name_idx on {child} (name)"),
        format!(
            "create view {} as select id, name from {child}",
            name(target, "child_names")
        ),
    ]
}

fn names<'a>(items: impl IntoIterator<Item = &'a String>) -> Vec<&'a str> {
    let mut names: Vec<_> = items.into_iter().map(String::as_str).collect();
    names.sort_unstable();
    names
}

async fn column_names(metadata: &Metadata, namespace: &str, relation: &str) -> Vec<String> {
    let columns = metadata.columns(namespace, &[relation]).await.unwrap();
    columns[relation].iter().map(|c| c.name.clone()).collect()
}

async fn reads_through_the_cache(server: Server) {
    let target = Target::new(server, "meta");
    let admin = target.admin().await;
    for sql in target.reset(NAMESPACE).iter().chain(&fixture(&target)) {
        exec(&admin, sql).await;
    }
    let ns = namespace(&target);

    let engine = Engine::with_default_drivers(Settings::default());
    let (config, secret) = target.config(false);
    let metadata = engine.metadata(&config);
    metadata.connect(&Secrets::database(secret)).await.unwrap();

    let namespaces = metadata.namespaces().await.unwrap();
    assert!(namespaces.iter().any(|n| n.name == ns), "{namespaces:?}");
    let relations = metadata.relations(ns).await.unwrap();
    assert_eq!(
        names(relations.iter().map(|r| &r.name)),
        ["child", "child_names", "parent"]
    );

    let columns = metadata.columns(ns, &["parent", "child"]).await.unwrap();
    assert_eq!(names(columns.keys()), ["child", "parent"]);
    let child: Vec<_> = columns["child"].iter().map(|c| c.name.as_str()).collect();
    assert_eq!(child, ["id", "parent_id", "name"]);

    let details = metadata.details(ns, "child").await.unwrap().expect("child");
    assert!(
        details.indexes.iter().any(|i| i.name == "child_name_idx"),
        "{:?}",
        details.indexes
    );
    assert!(
        details.keys.iter().any(|k| matches!(
            &k.kind,
            KeyKind::Foreign { relation, .. } if relation == "parent"
        )),
        "{:?}",
        details.keys
    );
    let ddl = metadata.ddl(ns, "child_names").await.unwrap().expect("ddl");
    assert!(ddl.to_lowercase().contains("child"), "{ddl}");
    assert!(metadata.estimated_bytes() > 0);

    exec(
        &admin,
        &format!("create table {} (x integer)", name(&target, "added")),
    )
    .await;
    let add = match server {
        Server::SqlServer2022 => "add",
        _ => "add column",
    };
    exec(
        &admin,
        &format!(
            "alter table {} {add} note varchar(10)",
            name(&target, "parent")
        ),
    )
    .await;
    assert_eq!(metadata.relations(ns).await.unwrap().len(), 3);
    assert_eq!(column_names(&metadata, ns, "parent").await, ["id", "code"]);

    metadata
        .refresh(Node::Relation {
            namespace: ns.to_owned(),
            relation: "parent".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(
        column_names(&metadata, ns, "parent").await,
        ["id", "code", "note"]
    );
    assert_eq!(metadata.relations(ns).await.unwrap().len(), 3);

    metadata.invalidate();
    assert!(matches!(metadata.snapshot().relations(ns), Load::NotLoaded));
    let relations = metadata.relations(ns).await.unwrap();
    assert_eq!(
        names(relations.iter().map(|r| &r.name)),
        ["added", "child", "child_names", "parent"]
    );

    metadata.close().await.unwrap();
    assert!(!metadata.is_connected());
    assert!(metadata.snapshot().relations(ns).loaded().is_some());
    admin.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres() {
    reads_through_the_cache(Server::Postgres).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql() {
    reads_through_the_cache(Server::MySql).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mariadb() {
    reads_through_the_cache(Server::MariaDb).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite() {
    reads_through_the_cache(Server::Sqlite).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlserver() {
    reads_through_the_cache(Server::SqlServer2022).await;
}
