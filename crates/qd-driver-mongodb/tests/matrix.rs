//! The other versions of MongoDB: 7.0, 8.0 and 8.3 of the matrix profile, off unless started with
//! `docker compose -f docker/compose.yml --profile matrix up -d --wait mongodb-7.0 mongodb-8.0
//! mongodb-8.3`, run with `cargo test --workspace --test matrix -- --ignored`. Older ones are tried
//! by hand, one at a time, at the port in `QD_TEST_MONGODB_OLD_PORT`.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use bson::{Bson, doc};
use common::server::{DATABASE, Server};
use common::{find, javascript, pipeline, read_all, sorted, text};
use qd_core::{CollectionKind, CollectionName, DocumentQuery, DocumentRead, Error, value_text};
use qd_driver::{Direct, DocumentDriver};
use qd_driver_mongodb::MongoDbDriver;

#[tokio::test]
#[ignore = "version matrix: needs mongodb-7.0 of the matrix profile"]
async fn mongodb_7_0() {
    works(Server::At(57070), "7.0.").await;
}

#[tokio::test]
#[ignore = "version matrix: needs mongodb-8.0 of the matrix profile"]
async fn mongodb_8_0() {
    works(Server::At(57080), "8.0.").await;
}

#[tokio::test]
#[ignore = "version matrix: needs mongodb-8.3 of the matrix profile"]
async fn mongodb_8_3() {
    works(Server::At(57083), "8.3.").await;
}

#[tokio::test]
#[ignore = "version matrix: needs mongodb-7.0 of the matrix profile"]
async fn js_mongodb_7_0() {
    javascript::a_cancel_stops_javascript(Server::At(57070), "qd_drv_matrix_js").await;
}

#[tokio::test]
#[ignore = "version matrix: needs mongodb-8.0 of the matrix profile"]
async fn js_mongodb_8_0() {
    javascript::a_cancel_stops_javascript(Server::At(57080), "qd_drv_matrix_js").await;
}

#[tokio::test]
#[ignore = "version matrix: needs mongodb-8.3 of the matrix profile"]
async fn js_mongodb_8_3() {
    javascript::a_cancel_stops_javascript(Server::At(57083), "qd_drv_matrix_js").await;
}

#[tokio::test]
#[ignore = "by hand: needs a server older than 7.0 and QD_TEST_MONGODB_OLD_PORT"]
async fn an_older_mongodb() {
    let Ok(port) = std::env::var("QD_TEST_MONGODB_OLD_PORT") else {
        return;
    };
    works(Server::At(port.parse().unwrap()), "").await;
}

/// What the tests of 9.0 see one by one, on a server on its own and without TLS.
async fn works(server: Server, version: &str) {
    let mut admin = server.admin("root").await;
    let built = admin.run("admin", doc! { "buildInfo": 1 }).await;
    let whole = built.get_str("version").unwrap().to_owned();
    let major: u32 = whole.split('.').next().unwrap().parse().unwrap();
    let driver = MongoDbDriver::default();
    let mut session = server.connect().await;
    let seen = session.server().clone();
    println!("MongoDB {whole}, shown as {}", seen.version);
    assert!(whole.starts_with(version), "{whole}");
    // Before 6.0 no answer of a reading command holds the version, only the release.
    assert!(whole.starts_with(&seen.version), "{}", seen.version);
    assert_eq!(seen.version == whole, major >= 6);
    assert_eq!(seen.tls, None);
    assert_eq!(driver.untested(&seen).is_some(), major < 7);

    let mut nobody = server.config("qd");
    nobody.user = None;
    let wrong = "wrong".into();
    let direct = || Arc::new(Direct);
    let config = server.config("qd");
    for (said, result) in [
        (
            "this server needs a user and password",
            driver.connect(&nobody, None, direct()).await,
        ),
        (
            "did not accept this user and password",
            driver.connect(&config, Some(&wrong), direct()).await,
        ),
    ] {
        let error = result.map(|_| ()).unwrap_err().to_string();
        assert!(error.contains(said), "{error}");
    }

    let decimal = |text: &str| Bson::Decimal128(text.parse().unwrap());
    let documents = (0..2_500).map(|n| {
        let mut document = doc! {
            "_id": n, "kind": n % 4, "total": decimal(&format!("{n}.50")),
            "at": bson::DateTime::from_millis(0), "deep": { "n": -n },
        };
        if n % 2 == 0 {
            document.insert("coupon", Bson::Null);
        }
        document
    });
    let name = CollectionName::new(DATABASE, "qd_drv_matrix");
    admin.fill("qd_drv_matrix", documents.collect()).await;
    let deep = doc! { "key": { "deep.n": 1 }, "name": "deep" };
    admin.index("qd_drv_matrix", deep).await;
    admin.drop("qd_drv_matrix_view").await;
    let view = doc! {
        "create": "qd_drv_matrix_view", "viewOn": "qd_drv_matrix",
        "pipeline": [{ "$match": { "kind": 1 } }],
    };
    admin.run(DATABASE, view).await;

    assert!(
        session
            .databases()
            .await
            .unwrap()
            .contains(&DATABASE.to_owned())
    );
    let collections = session.collections(DATABASE).await.unwrap();
    let view = collections
        .iter()
        .find(|it| it.name == "qd_drv_matrix_view");
    assert!(matches!(view.unwrap().kind, CollectionKind::View { .. }));
    let indexes = session.indexes(&name).await.unwrap();
    assert_eq!(indexes.len(), 2);
    let of_view = CollectionName::new(DATABASE, "qd_drv_matrix_view");
    assert!(session.indexes(&of_view).await.unwrap().is_empty());
    let some = read_all(&mut *session, &of_view, &DocumentQuery::default()).await;
    assert_eq!(some.unwrap().len(), 625);

    let all = DocumentQuery::default();
    session.read(&name, &all, 200).await.unwrap();
    let first = session.next_batch(200).await.unwrap();
    session.end_read().await.unwrap();
    let columns = driver.columns(&first, &indexes);
    let row = driver.row(first.get(1).unwrap(), &columns);
    let text: Vec<_> = row
        .iter()
        .map(|cell| match cell {
            Some(value) => value_text(value, &mut String::new()).to_owned(),
            None => "-".to_owned(),
        })
        .collect();
    assert_eq!(
        text,
        [
            "1",
            "1",
            "1.50",
            "1970-01-01T00:00:00Z",
            r#"{"n":-1}"#,
            "-",
            "-"
        ]
    );
    assert_eq!(
        read_all(&mut *session, &name, &all).await.unwrap().len(),
        2_500
    );

    assert_eq!(session.about(&name).await.unwrap(), 2_500);
    let sizes = session.sizes(&name).await.unwrap();
    assert_eq!(sizes.documents, Some(2_500));
    assert!(sizes.data > 0 && sizes.average.is_some(), "{sizes:?}");
    let together: u64 = sizes.of_each_index.iter().map(|(_, bytes)| bytes).sum();
    assert!(together == sizes.indexes && together > 0, "{sizes:?}");
    for (filter, count) in [
        (doc! {}, 2_500),
        (doc! { "coupon": { "$type": "null" } }, 1_250),
        (doc! { "coupon": { "$exists": false } }, 1_250),
        (doc! { "$where": "this._id < 5" }, 5),
        (doc! { "total": { "$gte": decimal("2490.5") } }, 10),
    ] {
        let read = find(filter).read;
        assert_eq!(
            session.count(&name, &read).await.unwrap(),
            count,
            "{read:?}"
        );
    }
    let mut order = sorted(doc! {}, &[(&["deep", "n"], false)]);
    order.limit = Some(1);
    let read = read_all(&mut *session, &name, &order).await.unwrap();
    assert_eq!(read[0].get_i32("_id").unwrap(), 2_499);
    let plan = session.plan(&name, &order).await.unwrap();
    assert_eq!(
        (plan.indexes, plan.reads_all, plan.sorts),
        (vec!["deep".into()], false, false)
    );
    let by_kind = sorted(doc! {}, &[(&["kind"], true)]);
    let plan = session.plan(&name, &by_kind).await.unwrap();
    assert_eq!(
        (plan.indexes.len(), plan.reads_all, plan.sorts),
        (0, true, true)
    );
    let grouped = pipeline(&[
        doc! { "$group": { "_id": "$kind", "n": { "$sum": 1 } } },
        doc! { "$sort": { "_id": 1 } },
    ]);
    let read = read_all(&mut *session, &name, &grouped).await.unwrap();
    assert_eq!(read[3], doc! { "_id": 3, "n": 625 });
    assert!(session.plan(&name, &grouped).await.unwrap().reads_all);
    let odd = find(doc! { "a": { "$gtt": 1 } });
    let error = read_all(&mut *session, &name, &odd).await.unwrap_err();
    assert_eq!(error.to_string(), "unknown operator: $gtt (BadValue)");

    text::copied_values_find_their_document(server, "qd_drv_matrix_copied").await;
    text::conditions_find_what_they_say(server, "qd_drv_matrix_conditions").await;
    text::followed_ids_find_their_documents(server, "qd_drv_matrix_followed").await;

    // More than the 100 MB a sort may hold in memory.
    admin.drop("qd_drv_matrix_large").await;
    let text = "x".repeat(10 << 20);
    for n in 0..12 {
        let one = doc! { "_id": n, "n": n % 5, "text": &text };
        let insert = doc! { "insert": "qd_drv_matrix_large", "documents": [one] };
        admin.run(DATABASE, insert).await;
    }
    let large = CollectionName::new(DATABASE, "qd_drv_matrix_large");
    let by_n = sorted(doc! {}, &[(&["n"], true)]);
    let read = read_all(&mut *session, &large, &by_n).await.unwrap();
    assert_eq!((read.len(), read[0].get_i32("n").unwrap()), (12, 4));
    drop(read);
    admin.drop("qd_drv_matrix_large").await;

    let words = &format!("qd_drv_matrix_{}", std::process::id());
    let long = format!("function() {{ /* {words} */ while (true) {{}} }}");
    let canceller = session.canceller();
    let endless = find(doc! { "$where": long });
    let over = name.clone();
    let read = tokio::spawn(async move {
        let result = read_all(&mut *session, &over, &endless).await;
        (session, result.unwrap_err())
    });
    let start = Instant::now();
    while admin.running(words).await.is_empty() {
        assert!(start.elapsed() < Duration::from_secs(5), "it never ran");
    }
    let start = Instant::now();
    canceller.cancel().await.unwrap();
    let (mut session, error) = read.await.unwrap();
    assert!(matches!(error, Error::Cancelled), "{error}");
    while !admin.running(words).await.is_empty() {
        assert!(start.elapsed() < Duration::from_secs(5), "it still runs");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    println!("a cancelled command is gone after {:?}", start.elapsed());
    let count = session.count(&name, &DocumentRead::default()).await;
    assert_eq!(count.unwrap(), 2_500);

    session.read(&name, &all, 200).await.unwrap();
    session.next_batch(200).await.unwrap();
    admin.drop("qd_drv_matrix").await;
    let error = session.next_batch(1_000).await.unwrap_err();
    assert!(matches!(error, Error::NoSuchCollection(_)), "{error}");
    admin.drop("qd_drv_matrix_view").await;
}
