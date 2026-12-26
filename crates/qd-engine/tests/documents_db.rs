//! The MongoDB 9.0 of `docker/compose.yml` read through the engine, directly and through the SSH
//! server.

#[allow(dead_code)]
#[path = "../../qd-driver-mongodb/tests/common/server.rs"]
mod server;

use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bson::{Document, doc};
use qd_core::{
    CollectionName, Column, ConnectErrorKind, ConnectionConfig, Database, DocumentBytes,
    DocumentOrder, DocumentQuery, DocumentRead, Error, JsonForm, Row, SshAuth, SshConfig, SshHop,
    SshRoute, SshStage, Value,
};
use qd_engine::{
    DocumentShape, DocumentsHandle, Engine, RowSink, Run, RunState, RunStatus, Secrets, Settings,
};
use qd_tunnel::KnownHosts;
use qd_tunnel::testing::{self, Proxy, TempDir};
use server::{DATABASE, PASSWORD, Server};

fn secrets() -> Secrets {
    Secrets {
        database: Some(PASSWORD.into()),
        ssh: Some(testing::password()),
        ssh_jump: None,
    }
}

fn via(ssh: impl Into<SshRoute>) -> ConnectionConfig {
    let mut config = Server::Main.config("qd");
    // By the name the SSH server knows it by, which its certificate has too.
    config.host = Some("mongodb".into());
    config.port = None;
    config.ssh = Some(ssh.into());
    config
}

fn ssh() -> SshConfig {
    testing::config(testing::USER, SshAuth::Password)
}

fn engine(known: KnownHosts) -> Engine {
    Engine::with_default_drivers(Settings::default()).with_known_hosts(known)
}

async fn open(engine: &Engine, config: &ConnectionConfig) -> DocumentsHandle {
    engine
        .open_documents(config, &secrets())
        .await
        .unwrap_or_else(|error| panic!("{error}; start MongoDB with docker compose"))
}

async fn local() -> DocumentsHandle {
    let engine = Engine::with_default_drivers(Settings::default());
    open(&engine, &Server::Main.config("qd")).await
}

fn name(collection: &str) -> CollectionName {
    CollectionName::new(DATABASE, collection)
}

fn numbered(count: i32) -> Vec<Document> {
    let document = |n: i32| {
        let mut document = doc! { "_id": n, "n": i64::from(n), "at": { "city": "Hue" } };
        match n % 3 {
            0 => document.insert("coupon", bson::Bson::Null),
            1 => document.insert("coupon", "WELCOME"),
            _ => None,
        };
        document
    };
    (0..count).map(document).collect()
}

fn endless(words: &str) -> DocumentRead {
    let forever = format!("/* {words} */ while (true) {{}}");
    let function = doc! { "$function": { "body": format!("function() {{ {forever} }}"), "args": [], "lang": "js" } };
    let stage = doc! { "$match": { "$expr": function } };
    DocumentRead::Pipeline(vec![DocumentBytes(stage.to_vec().unwrap())])
}

async fn finished(run: &Run) -> RunStatus {
    let mut status = run.status();
    let ended = status.wait_for(|status| status.state.is_final());
    let ended = tokio::time::timeout(Duration::from_secs(20), ended).await;
    ended.expect("the read ended in time").unwrap().clone()
}

async fn loaded(run: &Run, rows: usize) -> RunStatus {
    let mut status = run.status();
    let there = status.wait_for(|status| status.loaded >= rows || status.state.is_final());
    let there = tokio::time::timeout(Duration::from_secs(20), there).await;
    there.expect("the rows came in time").unwrap().clone()
}

#[derive(Default, Clone)]
struct Kept(Arc<Mutex<(Vec<Column>, Vec<Row>)>>);

impl RowSink for Kept {
    fn begin(&mut self, columns: &[Column]) -> io::Result<()> {
        self.0.lock().unwrap().0 = columns.to_vec();
        Ok(())
    }

    fn rows(&mut self, rows: &[Row]) -> io::Result<()> {
        self.0.lock().unwrap().1.extend_from_slice(rows);
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_collection_is_read_counted_and_exported() {
    let mut admin = Server::Main.admin("qd").await;
    admin.fill("qd_engine_read", numbered(3_000)).await;
    let index = doc! { "name": "city", "key": { "at.city": 1 } };
    admin.index("qd_engine_read", index).await;
    let coupon = doc! { "name": "coupon", "key": { "coupon": 1 } };
    admin.index("qd_engine_read", coupon).await;

    let handle = local().await;
    assert!(handle.server().version.starts_with("9.0."));
    assert_eq!(handle.untested(), None);
    let name = name("qd_engine_read");
    let indexes = handle.indexes(&name).await.unwrap();
    assert_eq!(indexes.len(), 3);
    let query = DocumentQuery {
        read: DocumentRead::Find {
            filter: handle.texts().read_filter("{n: {$lt: 2500}}").unwrap(),
            order: vec![DocumentOrder {
                path: vec!["n".into()],
                descending: true,
            }],
        },
        limit: None,
    };
    let run = handle.read(&name, query.clone(), indexes.clone());
    assert_eq!(loaded(&run, 200).await.state, RunState::Reading);
    assert_eq!(handle.about(&name).await.unwrap(), 3_000);
    let counted = handle.count(&name, query.read.clone()).await;
    assert_eq!(counted.unwrap(), 2_500);
    let plan = handle.plan(&name, query.clone()).await.unwrap();
    assert!(plan.reads_all && plan.sorts);
    run.load_all();
    let status = finished(&run).await;
    assert_eq!((status.loaded, status.state), (2_500, RunState::Done));

    let buffer = run.buffer();
    let names: Vec<_> = buffer.columns().iter().map(|it| it.name.clone()).collect();
    assert_eq!(names, ["_id", "n", "at", "coupon", "other keys"]);
    let rows = buffer.rows(0..3);
    let shown: Vec<_> = (0..3)
        .map(|row| (rows.get(row).unwrap()[0].clone(), rows.is_missing(row, 3)))
        .collect();
    let first = [
        (Value::Int(2_499), false),
        (Value::Int(2_498), true),
        (Value::Int(2_497), false),
    ];
    assert_eq!(shown, first);
    assert_eq!(rows.get(0).unwrap()[3], Value::Null);
    let city = ["at".to_owned(), "city".to_owned()];
    let city = buffer.column_at(&city, &indexes).unwrap();
    assert!(city.indexed && city.type_name == "string");
    let view = buffer.with_columns(vec![city.clone()]).unwrap();
    assert_eq!(
        view.rows(2_000..2_001).get(0).unwrap()[..],
        [Value::Text("Hue".into())]
    );
    assert_eq!(
        buffer.json(0, JsonForm::Line).unwrap(),
        r#"{"_id":2499,"n":2499,"at":{"city":"Hue"},"coupon":null}"#
    );
    assert_eq!(buffer.nodes(0, &[], 0..9).unwrap().total, 4);

    for (shape, first) in [
        (
            DocumentShape::Whole,
            Value::Json(r#"{"_id":2498,"n":2498,"at":{"city":"Hue"}}"#.into()),
        ),
        (
            DocumentShape::Columns {
                columns: Some(vec![city]),
                missing: Value::Null,
            },
            Value::Text("Hue".into()),
        ),
    ] {
        let kept = Kept::default();
        let sink = Box::new(kept.clone());
        let written = handle
            .export(&name, query.clone(), Vec::new(), shape, sink)
            .await;
        assert_eq!(written.unwrap().rows, 2_500);
        let (columns, rows) = &*kept.0.lock().unwrap();
        assert_eq!((columns.len(), rows.len()), (1, 2_500));
        assert_eq!(rows[1], [first]);
    }

    // Dropped while it is read: the documents that came stay.
    let run = handle.read(&name, DocumentQuery::default(), Vec::new());
    loaded(&run, 200).await;
    admin.drop("qd_engine_read").await;
    run.load_all();
    let status = finished(&run).await;
    let gone = Error::NoSuchCollection("qd_engine_read".into());
    assert_eq!((status.loaded, status.state), (200, RunState::Failed(gone)));
    assert_eq!(run.buffer().rows(0..200).len(), 200);
    handle.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn every_server_is_reached_through_one_ssh_session() {
    let dir = TempDir::new("documents-ssh");
    let engine = engine(testing::known_hosts(dir.path()));
    let config = via(ssh());
    let first = open(&engine, &config).await;
    assert!(first.server().tls.as_ref().unwrap().verified);
    let databases = first.databases().await.unwrap();
    assert!(databases.contains(&"admin".to_owned()), "{databases:?}");
    let second = open(&engine, &config).await;
    second.databases().await.unwrap();
    assert_eq!(engine.open_ssh_sessions(), 1);
    let alone = engine.open_documents_alone(&config, &secrets()).await;
    let alone = alone.unwrap();
    alone.databases().await.unwrap();
    assert_eq!(engine.open_ssh_sessions(), 1, "its session is not shared");
    for handle in [first, second, alone] {
        handle.close().await.unwrap();
    }
    let started = Instant::now();
    while engine.open_ssh_sessions() > 0 {
        assert!(started.elapsed() < Duration::from_secs(5), "still open");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_through_ssh_stops_the_server_and_the_read_goes_on() {
    let words = "qd_engine_cancel_marker";
    let mut admin = Server::Main.admin("root").await;
    admin.fill("qd_engine_cancel", numbered(1_000)).await;
    let dir = TempDir::new("documents-cancel");
    let engine = engine(testing::known_hosts(dir.path()));
    let handle = open(&engine, &via(ssh())).await;
    let name = name("qd_engine_cancel");
    let run = handle.read(&name, DocumentQuery::default(), Vec::new());
    loaded(&run, 200).await;
    let slow = handle.count(&name, endless(words));
    let ((counted, answered), asked) =
        tokio::join!(async { (slow.await, Instant::now()) }, async {
            while admin.running(words).await.is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let asked = Instant::now();
            handle.cancel().await.unwrap();
            // MongoDB 9.0 looks for a closed connection once a second.
            while !admin.running(words).await.is_empty() {
                assert!(asked.elapsed() < Duration::from_secs(5), "it still runs");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            asked
        });
    assert_eq!(counted.unwrap_err(), Error::Cancelled);
    let waited = answered - asked;
    assert!(waited < Duration::from_millis(500), "{waited:?}");
    run.load_all();
    let status = finished(&run).await;
    assert_eq!((status.loaded, status.state), (1_000, RunState::Done));
    admin.drop("qd_engine_cancel").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_stops_on_the_way_there_is_named() {
    let dir = TempDir::new("documents-refused");
    let engine = engine(testing::known_hosts(dir.path()));
    let refused = via(testing::config(testing::NO_FORWARD_USER, SshAuth::Password));
    let error = engine.open_documents(&refused, &secrets()).await;
    assert_eq!(
        error.err().unwrap(),
        Error::Ssh {
            stage: SshStage::Channel,
            hop: SshHop::Last,
            message: "127.0.0.1 refused to forward to mongodb:27017: administratively prohibited"
                .into(),
        }
    );
    let mut wrong_port = via(ssh());
    wrong_port.port = Some(27_018);
    let error = engine.open_documents(&wrong_port, &secrets()).await;
    let Error::Connect { kind, message } = error.err().unwrap() else {
        panic!("another error");
    };
    assert_eq!(kind, ConnectErrorKind::Network);
    assert_eq!(
        message,
        "connection refused by mongodb:27018, through 127.0.0.1"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_ssh_session_says_so_and_leaves_what_is_loaded() {
    let mut admin = Server::Main.admin("qd").await;
    admin.fill("qd_engine_lost", numbered(1_000)).await;
    let dir = TempDir::new("documents-lost");
    let proxy = Proxy::start(testing::server()).await;
    let known = testing::known_hosts_for(dir.path(), "127.0.0.1", proxy.port());
    let engine = engine(known);
    let config = via(SshConfig {
        host: "127.0.0.1".into(),
        port: Some(proxy.port()),
        user: testing::USER.into(),
        auth: SshAuth::Password,
        jump: None,
    });
    let handle = open(&engine, &config).await;
    let run = handle.read(
        &name("qd_engine_lost"),
        DocumentQuery::default(),
        Vec::new(),
    );
    loaded(&run, 200).await;
    proxy.cut();
    while engine.open_ssh_sessions() > 0 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    run.load_all();
    let status = finished(&run).await;
    let said = |error: &Error| {
        let message = error.to_string();
        assert!(
            message.contains("the SSH connection to 127.0.0.1 closed ("),
            "{message}"
        );
    };
    match &status.state {
        RunState::Failed(error) => said(error),
        other => panic!("{other:?}"),
    }
    assert_eq!(status.loaded, 200);
    said(&handle.databases().await.unwrap_err());
    let again = open(&engine, &config).await;
    assert!(!again.databases().await.unwrap().is_empty());
    admin.drop("qd_engine_lost").await;
}

#[tokio::test]
async fn the_default_engine_reads_mongodb() {
    let engine = Engine::with_default_drivers(Settings::default());
    assert!(engine.has_driver(Database::MongoDb));
    let bare = Engine::new(Vec::new(), Settings::default());
    assert!(!bare.has_driver(Database::MongoDb));
    let config = Server::Main.config("qd");
    let none = bare.open_documents(&config, &secrets()).await;
    assert_eq!(
        none.err().unwrap().to_string(),
        "not supported: no driver for MongoDB"
    );
}
