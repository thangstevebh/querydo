//! The driver against the MongoDB 9.0 of `docker/compose.yml`.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use bson::{Bson, Document, RawDocument, doc, rawdoc};
use common::dns::{Zone, dns};
use common::server::{DATABASE, PASSWORD, Server, broken, cert, connect};
use common::{Names, find, javascript, pipeline, read_all, sorted, text};
use qd_core::{
    CollectionKind, CollectionName, ConnectErrorKind, DocumentBatch, DocumentQuery, DocumentRead,
    DocumentUpdate, DocumentValue, Error, KeyOrder, TlsMode, TlsProblem, Value, value_text,
};
use qd_driver::{Direct, DocumentDriver, DocumentSession, Settled};
use qd_driver_mongodb::MongoDbDriver;
use qd_tunnel::testing::TempDir;

const SERVER: Server = Server::Main;

fn name(collection: &str) -> CollectionName {
    CollectionName::new(DATABASE, collection)
}

fn failure<T>(result: qd_core::Result<T>) -> Error {
    match result {
        Err(error) => error,
        Ok(_) => panic!("no error"),
    }
}

fn ids(documents: &[Document]) -> Vec<i32> {
    documents
        .iter()
        .map(|it| it.get_i32("_id").unwrap())
        .collect()
}

async fn first_batch(
    session: &mut dyn DocumentSession,
    name: &CollectionName,
    query: &DocumentQuery,
) -> DocumentBatch {
    session.read(name, query, 200).await.unwrap();
    let batch = session.next_batch(200).await.unwrap();
    session.end_read().await.unwrap();
    batch
}

#[tokio::test]
async fn connects_by_every_mode_of_tls() {
    for (mode, ca, problem) in [
        (TlsMode::VerifyFull, "ca.pem", None),
        (TlsMode::VerifyCa, "ca.pem", None),
        (TlsMode::Require, "ca.pem", None),
        (
            TlsMode::VerifyFull,
            "other-ca.pem",
            Some(TlsProblem::UnknownCa),
        ),
    ] {
        let mut config = SERVER.config("qd");
        config.tls.mode = Some(mode);
        config.tls.ca_file = Some(cert(ca));
        match (connect(&config).await, problem) {
            (Ok(session), None) => {
                let server = session.server();
                assert_eq!(server.product, "MongoDB");
                assert!(server.version.starts_with("9.0."), "{}", server.version);
                let tls = server.tls.as_ref().unwrap();
                assert_eq!(tls.version, "TLS 1.3");
                assert_eq!(tls.verified, mode.checks_certificate());
            }
            (Err(Error::Tls { problem: found, .. }), Some(problem)) => assert_eq!(found, problem),
            (Err(error), _) => panic!("{mode:?} {ca}: {error}"),
            (Ok(_), Some(_)) => panic!("{mode:?} {ca} connects"),
        }
    }
    let mut elsewhere = SERVER.config("qd");
    elsewhere.tls.server_name = Some("mongodb.example.net".into());
    let error = failure(connect(&elsewhere).await);
    assert!(
        matches!(
            error,
            Error::Tls {
                problem: TlsProblem::WrongName,
                ..
            }
        ),
        "{error}"
    );
    let mut plain = SERVER.config("qd");
    plain.tls.mode = Some(TlsMode::Disable);
    assert_eq!(
        failure(connect(&plain).await).to_string(),
        "cannot connect: the server closed the connection; it may need TLS"
    );
}

#[tokio::test]
async fn logins_that_fail_say_why() {
    let driver = MongoDbDriver::default();
    let wrong = "wrong".into();
    let mut nobody = SERVER.config("qd");
    nobody.user = None;
    let mut elsewhere = SERVER.config("qd");
    elsewhere.set.auth_database = Some("shop".into());
    let right = PASSWORD.into();
    for (config, password, said) in [
        (
            SERVER.config("qd"),
            Some(&wrong),
            "the server did not accept this user and password; the user may have been created in \
             a database other than admin",
        ),
        (
            SERVER.config("no_such_user"),
            Some(&right),
            "the server did not accept this user and password; the user may have been created in \
             a database other than admin",
        ),
        (
            elsewhere,
            Some(&right),
            "the server did not accept this user and password; the user may have been created in \
             a database other than shop",
        ),
        (nobody, None, "this server needs a user and password"),
    ] {
        let error = failure(driver.connect(&config, password, Arc::new(Direct)).await);
        let Error::Connect { kind, message } = error else {
            panic!("{error}");
        };
        assert_eq!((kind, message.as_str()), (ConnectErrorKind::Auth, said));
    }
}

/// One user for each other way to log in, made and dropped here.
#[tokio::test]
async fn logs_in_by_sha_1_and_by_certificate() {
    let mut root = SERVER.admin("root").await;
    let odd = "qd_drv=a,b";
    root.ask("admin", doc! { "dropUser": odd }).await;
    root.ask("$external", doc! { "dropUser": "CN=qd_cert" })
        .await;
    let read = doc! { "role": "read", "db": DATABASE };
    let old = doc! {
        "createUser": odd, "pwd": PASSWORD, "mechanisms": ["SCRAM-SHA-1"],
        "roles": [read.clone()],
    };
    root.run("admin", old).await;

    let by_old = connect(&SERVER.config(odd)).await.map(|_| ());
    root.run("admin", doc! { "dropUser": odd }).await;
    by_old.unwrap();

    let driver = MongoDbDriver::default();
    let mut config = SERVER.config("qd");
    config.user = None;
    config.tls.client_cert = Some(cert("client.pem"));
    config.tls.client_key = Some(cert("client.key"));
    let unknown = driver.connect(&config, None, Arc::new(Direct)).await;
    let user = doc! { "createUser": "CN=qd_cert", "roles": [read] };
    root.run("$external", user).await;
    let mut known = Vec::new();
    for user in [None, Some("CN=qd_cert".to_owned())] {
        config.user = user;
        known.push(
            driver
                .connect(&config, None, Arc::new(Direct))
                .await
                .map(|_| ()),
        );
    }
    root.run("$external", doc! { "dropUser": "CN=qd_cert" })
        .await;
    for result in known {
        result.unwrap();
    }
    let error = failure(unknown);
    assert!(
        error
            .to_string()
            .contains("did not accept this client certificate"),
        "{error}"
    );
}

#[tokio::test]
async fn reads_through_an_ssh_tunnel_with_the_servers_own_name() {
    let dir = TempDir::new("mongodb-tunnel");
    let target = qd_tunnel::Target {
        host: "mongodb".into(),
        port: 27017,
    };
    let tunnel = qd_tunnel::testing::tunnel(dir.path(), target).await;
    let mut config = SERVER.config("qd");
    config.host = Some("mongodb".into());
    config.port = None;
    let names = Names::new([("mongodb", tunnel.local_addr().port())]);
    let password = PASSWORD.into();
    let mut session = MongoDbDriver::default()
        .connect(&config, Some(&password), names)
        .await
        .unwrap();
    assert!(session.server().tls.as_ref().unwrap().verified);
    assert!(
        session
            .databases()
            .await
            .unwrap()
            .contains(&"shop".to_owned())
    );
}

#[tokio::test]
async fn finds_the_server_through_dns() {
    let host = "cluster0.ab1cd.example.net";
    let server = "mongodb.ab1cd.example.net";
    let zone = Zone::new(
        host,
        &[(server, 27017)],
        &["authSource=admin&replicaSet=qd"],
    );
    let resolver = dns(zone).await;
    let port = SERVER.config("qd").port.unwrap();
    let mut config = SERVER.config("qd");
    config.host = Some(host.into());
    config.port = None;
    config.set.srv = true;
    let driver = MongoDbDriver::with_name_servers(vec![resolver.addr]);
    let password = PASSWORD.into();
    let names = || Names::new([(server, port)]);
    // The certificate must be for the name DNS gave, which this one is not.
    let error = failure(driver.connect(&config, Some(&password), names()).await);
    assert!(
        matches!(
            error,
            Error::Tls {
                problem: TlsProblem::WrongName,
                ..
            }
        ),
        "{error}"
    );
    config.tls.mode = Some(TlsMode::VerifyCa);
    let session = driver
        .connect(&config, Some(&password), names())
        .await
        .unwrap();
    assert!(session.server().version.starts_with("9.0."));
}

#[tokio::test]
async fn lists_what_there_is() {
    let mut admin = SERVER.admin("qd").await;
    let names = ["qd_drv_kinds", "qd_drv_view", "qd_drv_log", "qd_drv_temps"];
    for name in names {
        admin.drop(name).await;
    }
    admin
        .fill("qd_drv_kinds", vec![doc! { "_id": 1, "a": 1 }])
        .await;
    let text = doc! { "a": 1, "title": "text", "body": "text" };
    for index in [
        doc! { "key": { "a": 1, "b.c": -1 }, "name": "a_b", "unique": true, "sparse": true },
        doc! { "key": { "at": 1 }, "name": "at", "expireAfterSeconds": 3600 },
        doc! { "key": { "h": "hashed" }, "name": "h", "hidden": true },
        doc! { "key": { "p": 1 }, "name": "p", "partialFilterExpression": { "p": { "$gt": 5 } } },
        doc! { "key": text, "name": "words" },
    ] {
        admin.index("qd_drv_kinds", index).await;
    }
    let create = |rest: Document| rest;
    for command in [
        create(doc! { "create": "qd_drv_view", "viewOn": "qd_drv_kinds", "pipeline": [] }),
        create(doc! { "create": "qd_drv_log", "capped": true, "size": 4096 }),
        create(doc! { "create": "qd_drv_temps", "timeseries": { "timeField": "at" } }),
    ] {
        admin.run(DATABASE, command).await;
    }

    let mut session = SERVER.connect().await;
    let databases = session.databases().await.unwrap();
    let mut in_order = databases.clone();
    in_order.sort();
    assert_eq!(databases, in_order);
    for expected in ["admin", "local", DATABASE] {
        assert!(
            databases.iter().any(|name| name == expected),
            "{databases:?}"
        );
    }

    let found = session.collections(DATABASE).await.unwrap();
    assert!(found.iter().all(|it| !it.name.starts_with("system.")));
    let kind = |name: &str| {
        let found = found.iter().find(|it| it.name == name).unwrap();
        (found.kind.clone(), found.capped)
    };
    assert_eq!(kind("qd_drv_kinds"), (CollectionKind::Collection, false));
    assert_eq!(kind("qd_drv_log"), (CollectionKind::Collection, true));
    assert_eq!(kind("qd_drv_temps"), (CollectionKind::TimeSeries, false));
    let on = Some("qd_drv_kinds".to_owned());
    assert_eq!(kind("qd_drv_view"), (CollectionKind::View { on }, false));

    let indexes = session.indexes(&name("qd_drv_kinds")).await.unwrap();
    let words: Vec<_> = indexes
        .iter()
        .map(|index| {
            let keys = index.keys.iter().map(|key| match &key.order {
                KeyOrder::Ascending => key.path.clone(),
                KeyOrder::Descending => format!("-{}", key.path),
                KeyOrder::Special(kind) => format!("{} {kind}", key.path),
            });
            format!("{}: {}", index.name, keys.collect::<Vec<_>>().join(", "))
        })
        .collect();
    assert_eq!(
        words,
        [
            "_id_: _id",
            "a_b: a, -b.c",
            "at: at",
            "h: h hashed",
            "p: p",
            "words: a, body text, title text",
        ]
    );
    assert!(indexes[0].unique && !indexes[2].unique);
    assert!(indexes[1].unique && indexes[1].sparse && !indexes[1].hidden);
    assert_eq!(indexes[2].expires_after_seconds, Some(3600));
    assert!(indexes[3].hidden && indexes[4].partial);
    for none in ["qd_drv_view", "qd_drv_missing"] {
        assert!(session.indexes(&name(none)).await.unwrap().is_empty());
    }
    let (missing, all) = (name("qd_drv_missing"), DocumentQuery::default());
    let nothing = read_all(&mut *session, &missing, &all).await;
    assert!(nothing.unwrap().is_empty());
    assert!(
        session
            .collections("qd_no_such_db")
            .await
            .unwrap()
            .is_empty()
    );
    for name in names {
        admin.drop(name).await;
    }
}

/// What Properties shows: the sizes, the stages of a view and what an index sets.
#[tokio::test]
async fn tells_what_a_collection_takes_and_is_made_of() {
    let mut admin = SERVER.admin("qd").await;
    let names = ["qd_drv_sized", "qd_drv_empty", "qd_drv_rich", "qd_drv_days"];
    for name in names {
        admin.drop(name).await;
    }
    let documents = (0..2_000).map(|n| doc! { "_id": n, "status": "paid", "at": { "city": n } });
    admin.fill("qd_drv_sized", documents.collect()).await;
    for index in [
        doc! { "key": { "at.city": 1 }, "name": "at.city" },
        doc! {
            "key": { "status": 1 }, "name": "some", "sparse": true,
            "expireAfterSeconds": 3600,
        },
        doc! {
            "key": { "at.city": -1 }, "name": "few",
            "partialFilterExpression": { "at.city": { "$gt": 5 } },
        },
    ] {
        admin.index("qd_drv_sized", index).await;
    }
    for command in [
        doc! { "create": "qd_drv_empty" },
        doc! {
            "create": "qd_drv_rich", "viewOn": "qd_drv_sized",
            "pipeline": [{ "$match": { "status": "paid" } }, { "$limit": 5 }],
        },
        doc! { "create": "qd_drv_days", "timeseries": { "timeField": "at" } },
    ] {
        admin.run(DATABASE, command).await;
    }

    let mut session = SERVER.connect().await;
    let sized = name("qd_drv_sized");
    let sizes = session.sizes(&sized).await.unwrap();
    assert_eq!(sizes.documents, Some(2_000));
    let one = rawdoc! { "_id": 7, "status": "paid", "at": { "city": 7 } };
    assert_eq!(sizes.average, Some(one.as_bytes().len() as u64));
    assert!(sizes.data > 0, "{sizes:?}");
    let named: Vec<_> = sizes
        .of_each_index
        .iter()
        .map(|(name, _)| &**name)
        .collect();
    assert_eq!(named, ["_id_", "at.city", "some", "few"]);
    let together: u64 = sizes.of_each_index.iter().map(|(_, bytes)| bytes).sum();
    assert_eq!(together, sizes.indexes);

    let empty = session.sizes(&name("qd_drv_empty")).await.unwrap();
    assert_eq!((empty.documents, empty.average), (Some(0), None));
    let series = session.sizes(&name("qd_drv_days")).await.unwrap();
    assert_eq!((series.documents, series.average), (None, None));
    for none in ["qd_drv_rich", "qd_drv_missing"] {
        let error = failure(session.sizes(&name(none)).await);
        assert!(matches!(error, Error::Database(_)), "{none}: {error}");
    }
    // The connection goes on after an answer that is an error.
    assert_eq!(session.about(&sized).await.unwrap(), 2_000);

    let driver = MongoDbDriver::default();
    let indexes = session.indexes(&sized).await.unwrap();
    let options: Vec<_> = indexes.iter().map(|it| driver.index_options(it)).collect();
    assert_eq!(
        options,
        [
            "",
            "",
            "sparse: true, expireAfterSeconds: 3600",
            "partialFilterExpression: {'at.city': {$gt: 5}}",
        ]
    );
    let all = session.collections(DATABASE).await.unwrap();
    let definition = |name: &str| driver.definition(all.iter().find(|it| it.name == name).unwrap());
    assert_eq!(
        definition("qd_drv_rich").as_deref(),
        Some("[\n  {$match: {status: 'paid'}},\n  {$limit: 5},\n]")
    );
    assert_eq!(definition("qd_drv_sized"), None);

    // A user who may read the documents and nothing about them.
    let mut root = SERVER.admin("root").await;
    let user = "qd_drv_finder";
    root.ask("admin", doc! { "dropUser": user }).await;
    root.ask("admin", doc! { "dropRole": user }).await;
    let resource = doc! { "db": DATABASE, "collection": "qd_drv_sized" };
    let role = doc! {
        "createRole": user, "roles": [],
        "privileges": [{ "resource": resource, "actions": ["find"] }],
    };
    root.run("admin", role).await;
    let finder = doc! { "createUser": user, "pwd": PASSWORD, "roles": [user] };
    root.run("admin", finder).await;
    let mut session = connect(&SERVER.config(user)).await.unwrap();
    let refused = failure(session.sizes(&sized).await);
    let about = session.about(&sized).await;
    let listed = session.collections(DATABASE).await;
    root.run("admin", doc! { "dropUser": user }).await;
    root.run("admin", doc! { "dropRole": user }).await;
    let Error::Database(refused) = refused else {
        panic!("{refused}");
    };
    assert_eq!(refused.code.as_deref(), Some("Unauthorized"));
    assert_eq!(about.unwrap(), 2_000);
    let listed: Vec<_> = listed.unwrap().into_iter().map(|it| it.name).collect();
    assert_eq!(listed, ["qd_drv_sized"]);

    for name in names {
        admin.drop(name).await;
    }
}

/// `qd_read` reads one database only.
#[tokio::test]
async fn a_user_sees_what_it_may_read() {
    let mut session = connect(&SERVER.config("qd_read")).await.unwrap();
    assert_eq!(session.databases().await.unwrap(), [DATABASE]);
    session.collections(DATABASE).await.unwrap();
    let orders = CollectionName::new("shop", "orders");
    let error = failure(read_all(&mut *session, &orders, &DocumentQuery::default()).await);
    let Error::Database(error) = error else {
        panic!("{error}");
    };
    assert_eq!(error.code.as_deref(), Some("Unauthorized"));
    assert!(error.message.contains("not authorized on shop"), "{error}");
}

#[tokio::test]
async fn finds_sorts_limits_and_counts() {
    let mut admin = SERVER.admin("qd").await;
    let coupon = |n: i32| match n % 3 {
        0 => doc! { "coupon": "WELCOME" },
        1 => doc! { "coupon": null },
        _ => doc! {},
    };
    let documents = (0..3_000).map(|n| {
        let mut document = doc! { "_id": n, "even": n % 2 == 0, "deep": { "n": 3_000 - n } };
        document.extend(coupon(n));
        document
    });
    admin.fill("qd_drv_find", documents.collect()).await;
    admin
        .index(
            "qd_drv_find",
            doc! { "key": { "deep.n": 1 }, "name": "deep" },
        )
        .await;
    let mut session = SERVER.connect().await;
    let name = name("qd_drv_find");

    let all = read_all(&mut *session, &name, &DocumentQuery::default())
        .await
        .unwrap();
    assert_eq!(ids(&all), (0..3_000).collect::<Vec<_>>());
    assert_eq!(session.about(&name).await.unwrap(), 3_000);

    for (filter, count) in [
        (doc! {}, 3_000),
        (doc! { "_id": { "$gte": 10, "$lt": 20 } }, 10),
        (doc! { "coupon": null }, 2_000),
        (doc! { "coupon": { "$type": "null" } }, 1_000),
        (doc! { "coupon": { "$exists": false } }, 1_000),
        (doc! { "$where": "this._id < 5" }, 5),
        (doc! { "_id": -1 }, 0),
    ] {
        let query = find(filter);
        let read = read_all(&mut *session, &name, &query).await.unwrap();
        assert_eq!(read.len(), count, "{query:?}");
        assert_eq!(
            session.count(&name, &query.read).await.unwrap(),
            count as u64
        );
    }

    let mut order = sorted(doc! { "even": true }, &[(&["deep", "n"], false)]);
    order.limit = Some(3);
    let read = read_all(&mut *session, &name, &order).await.unwrap();
    assert_eq!(ids(&read), [2_998, 2_996, 2_994]);
    let plan = session.plan(&name, &order).await.unwrap();
    assert_eq!(plan.indexes, ["deep"]);
    assert!(!plan.reads_all && !plan.sorts);
    let no_index = sorted(doc! {}, &[(&["even"], true), (&["_id"], true)]);
    let read = read_all(&mut *session, &name, &no_index).await.unwrap();
    assert_eq!(ids(&read)[..2], [2_998, 2_996]);
    let plan = session.plan(&name, &no_index).await.unwrap();
    assert!(
        plan.reads_all && plan.sorts && plan.indexes.is_empty(),
        "{plan:?}"
    );
    let by_id = session.plan(&name, &find(doc! { "_id": 5 })).await.unwrap();
    assert!(!by_id.reads_all, "{by_id:?}");
    assert_eq!(by_id.indexes, ["_id_"]);

    let error = failure(read_all(&mut *session, &name, &find(doc! { "a": { "$gtt": 1 } })).await);
    assert_eq!(error.to_string(), "unknown operator: $gtt (BadValue)");
    assert_eq!(session.about(&name).await.unwrap(), 3_000);
    admin.drop("qd_drv_find").await;
}

/// Each filter is one querydo sends; the server alone knows what is wrong with it.
#[tokio::test]
async fn a_filter_the_server_refuses_is_known_from_other_errors() {
    let driver = MongoDbDriver::default();
    let orders = CollectionName::new("shop", "orders");
    let mut session = SERVER.connect().await;
    let mut refused = Vec::new();
    for text in [
        "{total: {$gtt: 400}}",
        "{$foo: 1}",
        "{status: {$in: 5}}",
        "{status: {$regex: '('}}",
        "{status: {$type: 'words'}}",
        "{total: {$mod: [0, 1]}}",
        "{$text: {$search: 'x'}}",
        "{address: {$near: [1, 2]}}",
        "{$expr: {$foo: 1}}",
        "{$expr: {$add: ['$status', 1]}}",
        "{$jsonSchema: {type: 5}}",
        "{$where: 'return ('}",
    ] {
        let query = DocumentQuery {
            read: DocumentRead::Find {
                filter: driver.read_filter(text).unwrap(),
                order: Vec::new(),
            },
            limit: None,
        };
        let error = failure(session.read(&orders, &query, 1).await);
        let Error::Database(error) = error else {
            panic!("{text}: {error}");
        };
        if !driver.refuses_filter(&error) {
            refused.push(format!("{text}: {error:?}"));
        }
    }
    assert!(refused.is_empty(), "{refused:#?}");

    let mut session = connect(&SERVER.config("qd_read")).await.unwrap();
    let query = find(doc! { "a": 1 });
    let error = failure(session.read(&orders, &query, 1).await);
    let Error::Database(error) = error else {
        panic!("{error}");
    };
    assert!(!driver.refuses_filter(&error), "{error}");
}

#[tokio::test]
async fn an_id_written_as_text_finds_its_documents_once_put_right() {
    let driver = MongoDbDriver::default();
    let orders = CollectionName::new("shop", "orders");
    let mut session = SERVER.connect().await;
    let indexes = session.indexes(&orders).await.unwrap();
    let first = first_batch(&mut *session, &orders, &DocumentQuery::default()).await;
    let keys = driver.keys(&[Arc::new(first)], &indexes);
    let text = "{customer_id: '650000000000000000007919'}";
    let mistaken = driver.mistaken_key(text, &keys).unwrap();
    assert_eq!(mistaken.key, "customer_id");
    for (text, found) in [(text, 0), (mistaken.fixed.as_deref().unwrap(), 20)] {
        let filter = driver.read_filter(text).unwrap();
        let read = DocumentRead::Find {
            filter,
            order: Vec::new(),
        };
        assert_eq!(
            session.count(&orders, &read).await.unwrap(),
            found,
            "{text}"
        );
    }
}

#[tokio::test]
async fn runs_a_pipeline_of_stages_that_read() {
    let mut admin = SERVER.admin("qd").await;
    let documents = (0..2_500).map(|n| doc! { "_id": n, "kind": n % 4 });
    admin.fill("qd_drv_pipe", documents.collect()).await;
    let mut session = SERVER.connect().await;
    let name = name("qd_drv_pipe");
    let grouped = pipeline(&[
        doc! { "$group": { "_id": "$kind", "n": { "$sum": 1 } } },
        doc! { "$sort": { "_id": 1 } },
    ]);
    let read = read_all(&mut *session, &name, &grouped).await.unwrap();
    assert_eq!(read[3], doc! { "_id": 3, "n": 625 });
    assert_eq!(session.count(&name, &grouped.read).await.unwrap(), 4);
    let plan = session.plan(&name, &grouped).await.unwrap();
    assert!(plan.reads_all, "{plan:?}");

    let whole = pipeline(&[doc! { "$match": {} }]);
    let read = read_all(&mut *session, &name, &whole).await.unwrap();
    assert_eq!(read.len(), 2_500);
    let some = DocumentQuery {
        limit: Some(300),
        ..whole
    };
    let read = read_all(&mut *session, &name, &some).await.unwrap();
    assert_eq!(read.len(), 300);
    let none = pipeline(&[doc! { "$match": { "_id": -1 } }]);
    assert_eq!(session.count(&name, &none.read).await.unwrap(), 0);
    assert_eq!(
        session.count(&name, &pipeline(&[]).read).await.unwrap(),
        2_500
    );
    admin.drop("qd_drv_pipe").await;
}

/// Every type a server keeps, read back as cells.
#[tokio::test]
async fn cells_show_what_was_stored() {
    let mut admin = SERVER.admin("qd").await;
    let id = bson::oid::ObjectId::parse_str("650000000000000000007919").unwrap();
    let binary = |subtype: u8, bytes: &[u8]| {
        Bson::Binary(bson::Binary {
            subtype: subtype.into(),
            bytes: bytes.to_vec(),
        })
    };
    let regex = Bson::RegularExpression(bson::Regex {
        pattern: "^an".try_into().unwrap(),
        options: "i".try_into().unwrap(),
    });
    let at = |millis: i64| Bson::DateTime(bson::DateTime::from_millis(millis));
    let decimal = |text: &str| Bson::Decimal128(text.parse().unwrap());
    let cases: Vec<(Bson, &str, &str)> = vec![
        (id.into(), "objectId", "650000000000000000007919"),
        (7.into(), "int", "7"),
        (9_007_199_254_740_993_i64.into(), "long", "9007199254740993"),
        (0.1.into(), "double", "0.1"),
        (f64::NEG_INFINITY.into(), "double", "-Infinity"),
        (decimal("12.3400"), "decimal", "12.3400"),
        (decimal("NaN"), "decimal", "NaN"),
        (
            decimal("1E+6144"),
            "decimal",
            "1.000000000000000000000000000000000E+6144",
        ),
        ("日本語".into(), "string", "日本語"),
        (at(1_798_074_123_004), "date", "2026-12-24T01:02:03.004Z"),
        (at(253_402_300_800_000), "date", "+010000-01-01T00:00:00Z"),
        (true.into(), "bool", "true"),
        (Bson::Null, "null", "NULL"),
        (
            doc! { "a": [1, decimal("2.50")] }.into(),
            "object",
            r#"{"a":[1,"2.50"]}"#,
        ),
        (
            Bson::Array(vec![at(0)]),
            "array",
            r#"["1970-01-01T00:00:00Z"]"#,
        ),
        (binary(0, b"\x01\xff"), "binData", "\\x01ff"),
        (
            binary(3, &[1; 16]),
            "binData",
            "01010101010101010101010101010101 (subtype 3)",
        ),
        (
            binary(4, &[1; 16]),
            "uuid",
            "01010101-0101-0101-0101-010101010101",
        ),
        (regex, "regex", "/^an/i"),
        (
            Bson::Timestamp(bson::Timestamp {
                time: 5,
                increment: 2,
            }),
            "timestamp",
            "Timestamp({ t: 5, i: 2 })",
        ),
        (
            Bson::JavaScriptCode("f()".into()),
            "javascript",
            r#"Code("f()")"#,
        ),
        (Bson::MinKey, "minKey", "MinKey()"),
        (Bson::MaxKey, "maxKey", "MaxKey()"),
    ];
    let documents = cases
        .iter()
        .enumerate()
        .map(|(at, (value, _, _))| doc! { "_id": at as i32, "v": value.clone() });
    admin.fill("qd_drv_types", documents.collect()).await;
    let bad = doc! { "insert": "qd_drv_types", "documents": [{ "_id": 99, "v": "aXXb" }], "$db": DATABASE };
    let stored = admin.send(broken(&bad).as_bytes()).await;
    assert_eq!(stored.get_i32("n").unwrap(), 1, "{stored}");

    let mut session = SERVER.connect().await;
    let driver = MongoDbDriver::default();
    let order = sorted(doc! {}, &[(&["_id"], false)]);
    let batch = first_batch(&mut *session, &name("qd_drv_types"), &order).await;
    assert_eq!(batch.len(), cases.len() + 1);
    let columns = driver.columns(&batch, &[]);
    for (at, (_, kind, text)) in cases.iter().enumerate() {
        let document = batch.get(at).unwrap();
        let cell = driver.row(document, &columns)[1].clone().unwrap();
        assert_eq!(value_text(&cell, &mut String::new()), *text);
        let mut one = batch.clone();
        let mut one = {
            let _ = one.split_to(at);
            one.split_to(1)
        };
        let column = driver.column(&[Arc::new(one.clone())], &["v".to_owned()], &[]);
        assert_eq!(column.type_name, *kind);
        assert!(!one.split_to(1).is_empty());
    }
    let last = driver.row(batch.get(cases.len()).unwrap(), &columns);
    assert_eq!(last[1], Some(Value::Text("a�Xb".into())));
    admin.drop("qd_drv_types").await;
}

/// The server ends a batch at 16 MB, however many documents were asked for.
#[tokio::test]
async fn copied_values_find_their_document() {
    text::copied_values_find_their_document(SERVER, "qd_drv_copied").await;
}

#[tokio::test]
async fn conditions_find_what_they_say() {
    text::conditions_find_what_they_say(SERVER, "qd_drv_conditions").await;
}

#[tokio::test]
async fn followed_ids_find_their_documents() {
    text::followed_ids_find_their_documents(SERVER, "qd_drv_followed").await;
}

#[tokio::test]
async fn a_typed_pipeline_runs_up_to_each_stage() {
    let mut session = SERVER.connect().await;
    let driver = MongoDbDriver::default();
    let typed = driver.read_pipeline(
        "[
          {$match: {'address.city': 'Hue', placed_at: {$lt: ISODate('2024-02-01')}}}, // January
          {$group: {_id: '$status', orders: {$sum: 1}, total: {$sum: '$total'}}},
          {$sort: {_id: 1}},
          {$grop: {}}
        ]",
    );
    assert_eq!(typed.stages.len(), 3);
    assert!(typed.problem.is_some());
    let orders = CollectionName::new("shop", "orders");
    let mut counts = Vec::new();
    for last in 1..=typed.stages.len() {
        let stages = typed.stages[..last].iter().map(|it| it.stage.clone());
        let query = DocumentQuery {
            read: DocumentRead::Pipeline(stages.collect()),
            limit: None,
        };
        let read = read_all(&mut *session, &orders, &query).await.unwrap();
        counts.push(read.len());
        if last == 3 {
            let names: Vec<_> = read.iter().map(|it| it.get_str("_id").unwrap()).collect();
            assert_eq!(names, ["open", "paid", "returned", "sent"]);
        }
    }
    assert!(counts[0] > 4, "{counts:?}");
    assert_eq!(counts[1..], [4, 4]);
}

#[tokio::test]
async fn large_documents_come_a_few_at_a_time() {
    let mut admin = SERVER.admin("qd").await;
    admin.drop("qd_drv_large").await;
    let text = "x".repeat(6 << 20);
    for n in 0..5 {
        let one = doc! { "insert": "qd_drv_large", "documents": [{ "_id": n, "text": &text }] };
        admin.run(DATABASE, one).await;
    }
    let mut session = SERVER.connect().await;
    let name = name("qd_drv_large");
    let query = DocumentQuery::default();
    session.read(&name, &query, 200).await.unwrap();
    let mut sizes = Vec::new();
    loop {
        let batch = session.next_batch(1_000).await.unwrap();
        if batch.is_empty() {
            break;
        }
        assert!(batch.heap_bytes() < 20 << 20);
        sizes.push(batch.len());
    }
    assert_eq!(sizes.iter().sum::<usize>(), 5);
    assert!(sizes.len() > 1, "{sizes:?}");
    admin.drop("qd_drv_large").await;
}

/// A pipeline that would run for minutes, on this collection of three documents.
fn endless(words: &str) -> DocumentQuery {
    let long = format!("function() {{ /* {words} */ while (true) {{}} }}");
    find(doc! { "$where": long })
}

#[tokio::test]
async fn a_cancel_stops_the_command_on_the_server() {
    let words = "qd_drv_cancel_marker";
    let mut admin = SERVER.admin("root").await;
    admin.fill("qd_drv_cancel", vec![doc! { "_id": 1 }]).await;
    let name = name("qd_drv_cancel");
    let mut session = SERVER.connect().await;
    let canceller = session.canceller();
    let (query, over) = (endless(words), name.clone());
    let read = tokio::spawn(async move {
        let error = failure(read_all(&mut *session, &over, &query).await);
        (session, error)
    });
    let start = Instant::now();
    let running = loop {
        // Asked twice, the server may leave a command out the second time.
        if let Some(running) = admin.running(words).await.pop() {
            break running;
        }
        assert!(start.elapsed() < Duration::from_secs(5), "it never ran");
    };
    assert_eq!(running.get_str("appName").unwrap(), "querydo");
    let start = Instant::now();
    canceller.cancel().await.unwrap();
    let (mut session, error) = read.await.unwrap();
    assert!(matches!(error, Error::Cancelled), "{error}");
    assert!(start.elapsed() < Duration::from_millis(500));
    while !admin.running(words).await.is_empty() {
        assert!(start.elapsed() < Duration::from_secs(5), "it still runs");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(session.about(&name).await.unwrap(), 1);
    admin.drop("qd_drv_cancel").await;
}

/// The tests beside each other share a server, and one of them sends text that is broken on purpose.
#[tokio::test]
async fn broken_text_under_way_does_not_hide_the_other_commands() {
    let mut admin = SERVER.admin("root").await;
    let mut other = SERVER.admin("root").await;
    let of_others = "qd_drv_broken_under_way";
    admin.fill(of_others, vec![doc! { "_id": 1 }]).await;
    let slow = doc! {
        "find": of_others, "$db": DATABASE, "comment": "qd_drv_broken_marker XX",
        "filter": { "$where": "function() { sleep(1000); return true; }" },
    };
    let slow = broken(&slow);
    let start = Instant::now();
    let (_, seen) = tokio::join!(other.send(slow.as_bytes()), async {
        loop {
            if let Some(seen) = admin.running("qd_drv_broken_marker").await.pop() {
                return seen;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "it never ran");
        }
    });
    let command = seen.get_document("command").unwrap();
    let comment = command.get_str("comment").unwrap();
    assert_eq!(comment, "qd_drv_broken_marker \u{fffd}X");
    admin.drop(of_others).await;
}

#[tokio::test]
async fn a_cancel_stops_javascript() {
    javascript::a_cancel_stops_javascript(SERVER, "qd_drv_js").await;
}

/// An update waits while another program's transaction holds its document, and a server goes on
/// waiting when the client is gone.
#[tokio::test]
async fn a_write_that_was_cancelled_is_not_done_later() {
    let name = "qd_drv_write_waits";
    let mut admin = Server::Main.admin("root").await;
    let mut other = Server::Main.admin("root").await;
    admin
        .fill(name, vec![doc! { "_id": 1, "by": "nobody" }])
        .await;
    let config = Server::Main.config("qd");
    let password = PASSWORD.into();
    let driver = MongoDbDriver::default();
    let mut writer = driver
        .writer(&config, Some(&password), Arc::new(Direct))
        .unwrap();
    let canceller = writer.canceller();
    writer.connect().await.unwrap();

    let session = doc! { "id": bson::Uuid::new() };
    let hold = doc! {
        "update": name, "updates": [{ "q": { "_id": 1 }, "u": { "$set": { "held": true } } }],
        "lsid": session.clone(), "txnNumber": 1_i64, "autocommit": false, "startTransaction": true,
    };
    other.run(DATABASE, hold).await;
    let mine = DocumentUpdate {
        filter: common::bytes(&doc! { "_id": 1, "by": "nobody" }),
        update: common::bytes(&doc! { "$set": { "by": "qd_drv_mine" } }),
        text: String::new(),
    };
    let collection = CollectionName::new(DATABASE, name);
    let (updated, ()) = tokio::join!(writer.update(&collection, &mine), async {
        while admin.running("qd_drv_mine").await.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        canceller.cancel().await.unwrap();
    });
    assert_eq!(updated, Err(Error::Cancelled));
    assert_eq!(writer.settle().await, Ok(Settled::Read));
    assert!(admin.running("qd_drv_mine").await.is_empty());

    let give_up = doc! {
        "abortTransaction": 1, "lsid": session, "txnNumber": 1_i64, "autocommit": false,
    };
    other.run("admin", give_up).await;
    let ids = [DocumentValue(common::bytes(&doc! { "v": 1 }))];
    let now = writer.documents(&collection, &ids, None).await.unwrap();
    let now = RawDocument::from_bytes(now[0].get(0).unwrap()).unwrap();
    assert_eq!(now.get_str("by").unwrap(), "nobody");
    writer.rest().await;
    admin.drop(name).await;
}

#[tokio::test]
async fn no_cursor_is_left_on_the_server() {
    // A name of its own: what a run that broke off left is there for 10 minutes.
    let words = &format!("qd_drv_cursors_{}", std::process::id());
    let mut admin = SERVER.admin("root").await;
    let documents = (0..2_000).map(|n| doc! { "_id": n });
    admin.fill(words, documents.collect()).await;
    let name = name(words);
    let mut session = SERVER.connect().await;
    let query = DocumentQuery::default();
    session.read(&name, &query, 200).await.unwrap();
    assert_eq!(admin.running(words).await.len(), 1);
    session.end_read().await.unwrap();
    assert_eq!(admin.running(words).await.len(), 0);
    session.read(&name, &query, 200).await.unwrap();
    session.databases().await.unwrap();
    assert_eq!(admin.running(words).await.len(), 1);
    session.read(&name, &query, 200).await.unwrap();
    assert_eq!(admin.running(words).await.len(), 1);
    session.close().await.unwrap();
    assert_eq!(admin.running(words).await.len(), 0);

    // Gone while it is read: what came stays, and the next batch says why there is no more.
    let mut session = SERVER.connect().await;
    session.read(&name, &query, 200).await.unwrap();
    assert_eq!(session.next_batch(200).await.unwrap().len(), 200);
    admin.drop(words).await;
    let error = failure(session.next_batch(1_000).await);
    assert!(
        matches!(&error, Error::NoSuchCollection(name) if name == words),
        "{error}"
    );
}

#[tokio::test]
async fn a_result_left_for_too_long_is_dropped_by_the_server() {
    let mut admin = SERVER.admin("root").await;
    let documents = (0..2_000).map(|n| doc! { "_id": n });
    admin.fill("qd_drv_idle", documents.collect()).await;
    let name = name("qd_drv_idle");
    let mut session = SERVER.connect().await;
    let query = DocumentQuery::default();
    session.read(&name, &query, 200).await.unwrap();
    // Dropped by hand here: the server's own 10 minutes are a setting of all its users.
    let cursors = admin
        .run(
            "admin",
            doc! {
                "aggregate": 1, "cursor": {}, "pipeline": [
                    { "$currentOp": { "allUsers": true, "idleCursors": true } },
                    { "$match": { "ns": "qd_test.qd_drv_idle", "type": "idleCursor" } },
                ],
            },
        )
        .await;
    let found = cursors
        .get_document("cursor")
        .unwrap()
        .get_array("firstBatch")
        .unwrap();
    let cursor = found[0]
        .as_document()
        .unwrap()
        .get_document("cursor")
        .unwrap();
    let id = cursor.get_i64("cursorId").unwrap();
    admin
        .run(
            DATABASE,
            doc! { "killCursors": "qd_drv_idle", "cursors": [id] },
        )
        .await;
    assert_eq!(session.next_batch(200).await.unwrap().len(), 200);
    assert!(matches!(
        failure(session.next_batch(1_000).await),
        Error::ResultDropped
    ));
    assert_eq!(
        read_all(&mut *session, &name, &query).await.unwrap().len(),
        2_000
    );
    admin.drop("qd_drv_idle").await;
}

/// The cursor belongs to the user and not to the connection.
#[tokio::test]
async fn a_result_goes_on_after_a_count_was_cancelled() {
    let words = "qd_drv_count_marker";
    let mut admin = SERVER.admin("root").await;
    let documents = (0..2_000).map(|n| doc! { "_id": n });
    admin.fill("qd_drv_goes_on", documents.collect()).await;
    let name = name("qd_drv_goes_on");
    let mut session = SERVER.connect().await;
    let canceller = session.canceller();
    session
        .read(&name, &DocumentQuery::default(), 200)
        .await
        .unwrap();
    assert_eq!(session.next_batch(200).await.unwrap().len(), 200);
    let slow = endless(words).read;
    let (counted, ()) = tokio::join!(session.count(&name, &slow), async {
        while admin.running(words).await.is_empty() {}
        canceller.cancel().await.unwrap();
    });
    assert!(matches!(counted, Err(Error::Cancelled)), "{counted:?}");
    let mut read = 200;
    loop {
        match session.next_batch(1_000).await.unwrap().len() {
            0 => break,
            more => read += more,
        }
    }
    assert_eq!(read, 2_000);
    admin.drop("qd_drv_goes_on").await;
}

/// Views and time series read as collections do.
#[tokio::test]
async fn views_and_time_series_read_as_collections() {
    let mut admin = SERVER.admin("qd").await;
    for name in ["qd_drv_paid", "qd_drv_series"] {
        admin.drop(name).await;
    }
    let documents = (0..500).map(|n| doc! { "_id": n, "paid": n % 5 == 0 });
    admin.fill("qd_drv_base", documents.collect()).await;
    let view = doc! {
        "create": "qd_drv_paid", "viewOn": "qd_drv_base",
        "pipeline": [{ "$match": { "paid": true } }],
    };
    admin.run(DATABASE, view).await;
    let series = doc! { "create": "qd_drv_series", "timeseries": { "timeField": "at" } };
    admin.run(DATABASE, series).await;
    let points: Vec<_> = (0..300)
        .map(|n| doc! { "_id": n, "at": bson::DateTime::from_millis(n * 1000), "n": n })
        .collect();
    admin
        .run(
            DATABASE,
            doc! { "insert": "qd_drv_series", "documents": points },
        )
        .await;

    let mut session = SERVER.connect().await;
    let mut order = sorted(doc! { "_id": { "$gt": 10 } }, &[(&["_id"], true)]);
    order.limit = Some(2);
    let paid = name("qd_drv_paid");
    let read = read_all(&mut *session, &paid, &order).await.unwrap();
    assert_eq!(ids(&read), [495, 490]);
    assert_eq!(
        session
            .count(&paid, &DocumentRead::default())
            .await
            .unwrap(),
        100
    );
    assert_eq!(session.about(&paid).await.unwrap(), 100);
    let series = name("qd_drv_series");
    let read = read_all(&mut *session, &series, &DocumentQuery::default())
        .await
        .unwrap();
    assert_eq!(read.len(), 300);
    assert_eq!(
        session
            .count(&series, &DocumentRead::default())
            .await
            .unwrap(),
        300
    );
    for name in ["qd_drv_paid", "qd_drv_series", "qd_drv_base"] {
        admin.drop(name).await;
    }
}
