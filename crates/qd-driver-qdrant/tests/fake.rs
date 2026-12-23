//! The driver against a server that records every request (4th layer): only the eight reads go out,
//! whatever is called.

mod common;

use std::time::{Duration, Instant};

use common::fake::{Data, Fake, Reply, VERSION, assert_only_reads, fake, ok, skipped_ids};
use qd_core::{
    CollectionInfo, Condition, ConnectErrorKind, ConnectionConfig, Error, FilterKey, FilterOp,
    FormFilter, MapQuery, PointFilter, PointId, PointOrder, PointQuery, Similar, Value, ValueKind,
};
use qd_driver::{PointDriver, PointSession};
use qd_driver_qdrant::{MOST_TIES, QdrantDriver};
use secrecy::SecretString;
use serde_json::json;

const KEY: &str = "k3y-never-shown";

async fn connect(fake: &Fake, key: Option<&str>) -> qd_core::Result<Box<dyn PointSession>> {
    let config = ConnectionConfig::from_url(&format!("qdrant://127.0.0.1:{}", fake.port))
        .unwrap()
        .0;
    let secret = key.map(|key| SecretString::from(key.to_owned()));
    QdrantDriver.connect(&config, secret.as_ref()).await
}

async fn read_all(
    session: &mut dyn PointSession,
    info: &CollectionInfo,
    query: &PointQuery,
) -> qd_core::Result<Vec<Vec<Value>>> {
    let mut execution = session.read(info, query).await?;
    let mut rows = Vec::new();
    loop {
        let batch = execution.next_batch(300).await?;
        if batch.is_empty() {
            return Ok(rows);
        }
        rows.extend(batch);
    }
}

fn condition(path: &str, kind: ValueKind, op: FilterOp) -> Condition {
    Condition {
        key: FilterKey::Payload {
            path: vec![path.into()],
            kind,
        },
        op,
    }
}

#[tokio::test]
async fn every_call_sends_only_the_eight_reads_with_the_key() {
    let mut data = Data::new(2_500);
    data.missing = 12;
    let fake = fake(data).await;
    let mut session = connect(&fake, Some(KEY)).await.unwrap();
    assert_eq!(session.server().product, "Qdrant");
    assert_eq!(session.server().version, "1.20.4");
    assert_eq!(session.server().tls, None);
    assert_eq!(
        session.collections().await.unwrap(),
        ["a b#", "products", "z"]
    );
    let info = session.collection("a b#").await.unwrap();
    assert_eq!(info.points, Some(2_500));
    let form = PointFilter::Form(FormFilter {
        any: false,
        conditions: vec![condition(
            "rank",
            ValueKind::Integer,
            FilterOp::Equals("1".into()),
        )],
    });
    assert_eq!(session.count("a b#", Some(&form)).await.unwrap(), 2_500);
    let written = PointFilter::Json(r#"{"must":[],"with_vector":true}"#.into());
    session.count("a b#", Some(&written)).await.unwrap();
    let all = PointQuery::default();
    assert_eq!(
        read_all(&mut *session, &info, &all).await.unwrap().len(),
        2_500
    );
    let sorted = PointQuery {
        order: Some(PointOrder {
            key: "rank".into(),
            descending: true,
        }),
        filter: Some(form.clone()),
        with_vectors: true,
        ..PointQuery::default()
    };
    assert_eq!(session.left_out(&info, &sorted).await.unwrap(), 1_250);
    read_all(&mut *session, &info, &sorted).await.unwrap();
    let similar = PointQuery {
        similar: Some(Similar {
            to: PointId::Number(1),
            vector: Some("image".into()),
            limit: 20,
            exact: true,
        }),
        ..PointQuery::default()
    };
    let rows = read_all(&mut *session, &info, &similar).await.unwrap();
    assert_eq!(rows[0][..2], [Value::UInt(2), Value::Float64(0.9)]);
    let point = session
        .point("a b#", &PointId::Number(8), true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(point.keys, 3);
    assert_eq!(point.vectors.len(), 1);
    let bare = session
        .point("a b#", &PointId::Number(8), false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((bare.id, bare.keys), (PointId::Number(8), 3));
    assert!(bare.vectors.is_empty());
    for with_vectors in [true, false] {
        assert_eq!(
            session
                .point("a b#", &PointId::Number(99_999), with_vectors)
                .await
                .unwrap(),
            None
        );
    }
    let map = MapQuery {
        collection: "a b#".into(),
        vector: Some("image".into()),
        points: 500,
        filter: Some(form.clone()),
    };
    let near = session.neighbours(&info, &map, 15).await.unwrap();
    assert_eq!((near.ids.len(), near.rows.len()), (500, 500 * 15));
    assert_eq!(session.missing_vector(&map).await.unwrap(), Some(12));
    let payloads = session
        .payloads("a b#", &near.ids[..3], 1_000)
        .await
        .unwrap();
    assert_eq!(payloads.len(), 3);
    session.close().await.unwrap();

    let seen = fake.seen();
    assert_only_reads(&seen);
    assert!(seen.iter().all(|request| request.headers["api-key"] == KEY));
    assert!(
        seen.iter()
            .any(|request| request.path == "/collections/a%20b%23/points/scroll")
    );
    let bare = seen
        .iter()
        .find(|request| request.body.contains("[{\"has_id\":[8]}]"))
        .expect("the point without its vectors was asked for");
    assert_eq!(
        (bare.path.as_str(), bare.json()),
        (
            "/collections/a%20b%23/points/scroll",
            json!({
                "limit": 1,
                "filter": { "must": [{ "has_id": [8] }] },
                "with_payload": true,
                "with_vector": false
            })
        ),
        "a point without its vectors is one of the eight reads"
    );
    let written = seen
        .iter()
        .find(|request| request.body.contains("with_vector\":true}"))
        .expect("the written filter went out");
    assert_eq!(
        written.json()["filter"],
        json!({ "must": [], "with_vector": true }),
        "what the user wrote stays inside `filter`"
    );
}

#[tokio::test]
async fn pages_are_200_then_1000_within_the_limit_of_the_collection_and_the_query() {
    let fake = fake(Data::new(2_500)).await;
    let mut session = connect(&fake, None).await.unwrap();
    let info = session.collection("products").await.unwrap();
    let limited = PointQuery {
        limit: Some(1_250),
        ..PointQuery::default()
    };
    let rows = read_all(&mut *session, &info, &limited).await.unwrap();
    assert_eq!(rows.len(), 1_250);
    assert_eq!(rows[1_249][0], Value::UInt(1_250));
    assert_eq!(limits(&fake), [200, 1_000, 50]);

    let strict = fake_with(|data| data.max_limit = Some(150)).await;
    let mut session = connect(&strict, None).await.unwrap();
    let info = session.collection("products").await.unwrap();
    assert_eq!(info.max_limit, Some(150));
    let rows = read_all(&mut *session, &info, &PointQuery::default())
        .await
        .unwrap();
    assert_eq!(rows.len(), 2_500);
    assert!(limits(&strict).iter().all(|limit| *limit == 150));
}

async fn fake_with(change: impl FnOnce(&mut Data)) -> Fake {
    let mut data = Data::new(2_500);
    change(&mut data);
    fake(data).await
}

fn limits(fake: &Fake) -> Vec<u64> {
    fake.seen()
        .iter()
        .filter(|request| request.path.ends_with("/scroll"))
        .map(|request| request.json()["limit"].as_u64().unwrap())
        .collect()
}

#[tokio::test]
async fn an_answer_over_8_mb_halves_the_next_page() {
    let fake = fake_with(|data| data.padding = 9_000).await;
    let mut session = connect(&fake, None).await.unwrap();
    let info = session.collection("products").await.unwrap();
    let rows = read_all(&mut *session, &info, &PointQuery::default())
        .await
        .unwrap();
    assert_eq!(rows.len(), 2_500);
    assert_eq!(limits(&fake), [200, 1_000, 500, 500, 500]);
}

#[tokio::test]
async fn sorted_pages_skip_the_points_read_with_the_last_value() {
    let fake = fake(Data::new(5_000)).await;
    let mut session = connect(&fake, None).await.unwrap();
    let info = session.collection("products").await.unwrap();
    for descending in [false, true] {
        let query = PointQuery {
            order: Some(PointOrder {
                key: "rank".into(),
                descending,
            }),
            ..PointQuery::default()
        };
        let rows = read_all(&mut *session, &info, &query).await.unwrap();
        let ids: Vec<u64> = rows
            .iter()
            .map(|row| match row[0] {
                Value::UInt(id) => id,
                ref other => panic!("{other:?}"),
            })
            .collect();
        let mut expected: Vec<(u64, u64)> = (1..=5_000)
            .filter(|id| id % 2 == 0)
            .map(|id| (id / 1000, id))
            .collect();
        expected.sort_by(|a, b| {
            if descending {
                b.0.cmp(&a.0).then(a.1.cmp(&b.1))
            } else {
                a.cmp(b)
            }
        });
        let expected: Vec<u64> = expected.into_iter().map(|(_, id)| id).collect();
        assert_eq!(ids, expected, "descending {descending}");
    }
    let second = fake
        .seen()
        .into_iter()
        .filter(|request| request.path.ends_with("/scroll"))
        .nth(1)
        .unwrap()
        .json();
    assert_eq!(second["order_by"]["start_from"], json!(0));
    let skipped = skipped_ids(&second["filter"]);
    assert_eq!(
        skipped.len(),
        200,
        "the first page is ids 2 to 400, all of rank 0"
    );
}

#[tokio::test]
async fn reading_stops_past_50000_points_of_one_value() {
    let fake = fake_with(|data| {
        data.count = 52_000;
        data.rank = |_| Some(7);
    })
    .await;
    let mut session = connect(&fake, None).await.unwrap();
    let info = session.collection("products").await.unwrap();
    let query = PointQuery {
        order: Some(PointOrder {
            key: "rank".into(),
            descending: false,
        }),
        ..PointQuery::default()
    };
    let mut execution = session.read(&info, &query).await.unwrap();
    let mut read = 0;
    let error = loop {
        match execution.next_batch(1_000).await {
            Ok(rows) if rows.is_empty() => panic!("read to the end"),
            Ok(rows) => read += rows.len(),
            Err(error) => break error,
        }
    };
    assert!(read > MOST_TIES, "{read}");
    assert_eq!(
        error,
        Error::TooManyTies {
            key: "rank".into(),
            most: MOST_TIES
        }
    );
    assert_eq!(
        error.to_string(),
        "more than 50000 points have the same `rank`; add a condition to the filter to read past \
         them"
    );
}

#[tokio::test]
async fn a_key_is_named_wrong_or_missing_and_never_shown() {
    let fake = Fake::start(
        |seen| match seen.headers.get("api-key").map(String::as_str) {
            _ if seen.path == "/" => Reply::Json(200, VERSION.into()),
            Some("right") => ok(r#"{"collections":[]}"#),
            Some(_) => Reply::Json(401, "Invalid API key or JWT".into()),
            None => Reply::Json(
                401,
                "Must provide an API key or an Authorization header".into(),
            ),
        },
    )
    .await;
    let wrong = connect(&fake, Some(KEY)).await.err().unwrap();
    assert_eq!(
        wrong,
        Error::Connect {
            kind: ConnectErrorKind::Auth,
            message: "Qdrant did not accept the API key".into()
        }
    );
    assert!(!format!("{wrong} {wrong:?}").contains(KEY));
    let missing = connect(&fake, None).await.err().unwrap();
    assert_eq!(
        missing.to_string(),
        "authentication failed: this server needs an API key"
    );
    assert!(connect(&fake, Some("right")).await.is_ok());
}

#[tokio::test]
async fn what_answers_on_the_port_is_named() {
    let tls_alert = b"\x15\x03\x03\x00\x02\x02\x32".to_vec();
    let grpc = b"\x00\x00\x12\x04\x00\x00\x00\x00\x00\x00\x04\x00\x10\x00\x00\x00\x05\x00".to_vec();
    let cases = [
        (
            tls_alert,
            "cannot connect: the server does not speak plain HTTP on this port; it may need TLS",
        ),
        (
            grpc,
            "cannot connect: {port} is the gRPC port of Qdrant; querydo uses the HTTP port, \
             usually 6333",
        ),
        (
            b"SSH-2.0-OpenSSH_9.6\r\n".to_vec(),
            "cannot connect: the server at 127.0.0.1:{port} does not answer as HTTP/1.1",
        ),
    ];
    for (bytes, expected) in cases {
        let fake = Fake::start(move |_| Reply::Raw(bytes.clone())).await;
        let error = connect(&fake, None).await.err().unwrap();
        assert_eq!(
            error.to_string(),
            expected.replace("{port}", &fake.port.to_string())
        );
    }
    let other = Fake::start(|_| Reply::Json(200, r#"{"hello":"world"}"#.into())).await;
    assert_eq!(
        connect(&other, None).await.err().unwrap().to_string(),
        format!(
            "cannot connect: the server at port {} answers HTTP but is not Qdrant",
            other.port
        )
    );
    let old =
        Fake::start(|_| Reply::Json(200, r#"{"title":"qdrant","version":"1.9.7"}"#.into())).await;
    assert_eq!(
        connect(&old, None).await.err().unwrap().to_string(),
        "cannot connect: this server runs Qdrant 1.9.7; querydo needs 1.10 or newer"
    );
    let moved = Fake::start(|seen| match seen.path.as_str() {
        "/" => Reply::Json(200, VERSION.into()),
        _ => Reply::Json(301, String::new()),
    })
    .await;
    let error = connect(&moved, None).await.err().unwrap();
    assert!(
        error
            .to_string()
            .starts_with("the server answered with a redirect (301"),
        "{error}"
    );
    assert_eq!(moved.seen().len(), 2, "the redirect is not followed");
}

#[tokio::test]
async fn a_connection_the_server_closed_is_opened_again() {
    let fake = Fake::start(|seen| match seen.path.as_str() {
        "/" => Reply::JsonThenClose(200, VERSION.into()),
        _ => match ok(r#"{"collections":[]}"#) {
            Reply::Json(status, body) => Reply::JsonThenClose(status, body),
            _ => unreachable!(),
        },
    })
    .await;
    let mut session = connect(&fake, None).await.unwrap();
    for _ in 0..3 {
        session.collections().await.unwrap();
    }
    let connections: Vec<usize> = fake.seen().iter().map(|seen| seen.connection).collect();
    assert_eq!(connections, [0, 1, 2, 3, 4]);
}

#[tokio::test]
async fn a_request_the_server_dropped_unanswered_is_sent_once_more() {
    let fake = Fake::start(
        |seen| match (seen.connection, seen.nth, seen.path.as_str()) {
            (_, _, "/") => Reply::Json(200, VERSION.into()),
            (0, 1, _) => ok(r#"{"collections":[]}"#),
            (0, _, _) => Reply::Close,
            (1, 0 | 1, _) => ok(r#"{"collections":[{"name":"again"}]}"#),
            _ => Reply::Close,
        },
    )
    .await;
    let mut session = connect(&fake, None).await.unwrap();
    assert_eq!(session.collections().await.unwrap(), ["again"]);
    assert_eq!(session.collections().await.unwrap(), ["again"]);
    let lost = session.collections().await.err().unwrap();
    assert_eq!(
        lost,
        Error::ConnectionLost {
            message: "the server closed the connection".into()
        }
    );
    let tries: Vec<(usize, usize)> = fake
        .seen()
        .iter()
        .map(|seen| (seen.connection, seen.nth))
        .collect();
    assert_eq!(
        tries,
        [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2), (2, 0)],
        "once more on a new connection, and no more"
    );
}

#[tokio::test]
async fn a_cancel_closes_the_connection_and_the_next_request_opens_one() {
    let fake = Fake::start(|seen| match seen.path.as_str() {
        "/" => Reply::Json(200, VERSION.into()),
        "/collections" => ok(r#"{"collections":[]}"#),
        _ => Reply::Hang,
    })
    .await;
    let mut session = connect(&fake, None).await.unwrap();
    let canceller = session.canceller();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        canceller.cancel().await.unwrap();
    });
    let started = Instant::now();
    let error = session.count("products", None).await.err().unwrap();
    assert_eq!(error, Error::Cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    for _ in 0..50 {
        if fake.closed_by_client() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(fake.closed_by_client(), 1, "the connection was closed");
    session.collections().await.unwrap();
    assert_eq!(fake.seen().last().unwrap().connection, 1);
}

#[tokio::test]
async fn filters_that_are_not_one_json_object_send_nothing() {
    let fake = fake(Data::new(10)).await;
    let mut session = connect(&fake, None).await.unwrap();
    let before = fake.seen().len();
    for (text, expected) in [
        (
            r#"{"must": [{"key": "country" "match" : {"value": "VN"}}]}"#,
            "the filter is not valid JSON: expected `,` or `}` at line 1, character 29; \
             nothing was sent to the server",
        ),
        (
            "[1, 2]",
            "the filter is not a JSON object; nothing was sent to the server",
        ),
    ] {
        let filter = PointFilter::Json(text.into());
        let error = session
            .count("products", Some(&filter))
            .await
            .err()
            .unwrap();
        assert_eq!(error.to_string(), expected);
    }
    assert_eq!(fake.seen().len(), before);
}

#[tokio::test]
async fn options_and_kinds_the_driver_does_not_know_are_refused() {
    let config = ConnectionConfig::from_url("qdrant://localhost?sslcompression=1")
        .unwrap()
        .0;
    let error = QdrantDriver.connect(&config, None).await.err().unwrap();
    assert_eq!(
        error,
        Error::InvalidConfig("unknown Qdrant option `sslcompression`".into())
    );
    let unsorted = PointQuery {
        order: Some(PointOrder {
            key: "name".into(),
            descending: false,
        }),
        ..PointQuery::default()
    };
    let fake = fake(Data::new(10)).await;
    let mut session = connect(&fake, None).await.unwrap();
    let info = session.collection("products").await.unwrap();
    let error = session.read(&info, &unsorted).await.err().unwrap();
    assert_eq!(
        error.to_string(),
        "not supported: sorting by `name`: Qdrant sorts by a key with an integer, float or \
         datetime index only"
    );
}

fn map_query(vector: Option<&str>, points: usize, filter: Option<PointFilter>) -> MapQuery {
    MapQuery {
        collection: "a b#".into(),
        vector: vector.map(str::to_owned),
        points,
        filter,
    }
}

fn matrix_bodies(fake: &Fake) -> Vec<serde_json::Value> {
    fake.seen()
        .iter()
        .filter(|request| request.path == "/collections/a%20b%23/points/search/matrix/offsets")
        .map(|request| request.json())
        .collect()
}

#[tokio::test]
async fn the_matrix_asks_for_the_sample_the_limit_the_filter_and_the_vector() {
    let fake = fake(Data::new(2_500)).await;
    let mut session = connect(&fake, None).await.unwrap();
    let info = session.collection("a b#").await.unwrap();
    let written = PointFilter::Json(r#" {"must":[{"key":"rank","match":{"value":1}}]} "#.into());
    let near = session
        .neighbours(&info, &map_query(Some("image"), 1_000, Some(written)), 15)
        .await
        .unwrap();
    assert_eq!(near.ids.len(), 1_000);
    assert_eq!(near.ids[0], PointId::Number(2_500));
    assert!(near.higher_is_nearer, "the collection's vector is Cosine");
    assert_eq!(&near.rows[..16], [[0; 15].as_slice(), &[1]].concat());
    assert_eq!(near.columns[..3], [1, 2, 3], "nearest first");
    assert_eq!(near.scores[..2], [0.99, 0.98]);
    let empty = PointFilter::Form(FormFilter::default());
    session
        .neighbours(&info, &map_query(None, 5_000, Some(empty)), 15)
        .await
        .unwrap();
    let few = session
        .neighbours(&info, &map_query(None, 3, None), 15)
        .await
        .unwrap();
    assert_eq!(
        (few.ids.len(), few.rows.len()),
        (3, 6),
        "each point near the other two"
    );
    assert_eq!(
        matrix_bodies(&fake),
        [
            json!({
                "sample": 1_000,
                "limit": 15,
                "filter": { "must": [{ "key": "rank", "match": { "value": 1 } }] },
                "using": "image"
            }),
            json!({ "sample": 5_000, "limit": 15 }),
            json!({ "sample": 3, "limit": 15 }),
        ]
    );
    let broken = PointFilter::Json(r#"{"must": ["#.into());
    let refused = session
        .neighbours(&info, &map_query(None, 500, Some(broken.clone())), 15)
        .await
        .err()
        .unwrap();
    assert!(matches!(refused, Error::FilterJson(_)), "{refused:?}");
    let refused = session
        .missing_vector(&map_query(None, 500, Some(broken)))
        .await
        .err()
        .unwrap();
    assert!(matches!(refused, Error::FilterJson(_)), "{refused:?}");
    assert_eq!(
        matrix_bodies(&fake).len(),
        3,
        "a filter that is not JSON is not sent"
    );
    assert_only_reads(&fake.seen());
}

#[tokio::test]
async fn points_without_the_vector_are_counted_with_the_filter() {
    let fake = fake(Data::new(2_500)).await;
    let mut session = connect(&fake, None).await.unwrap();
    let form = PointFilter::Form(FormFilter {
        any: false,
        conditions: vec![condition(
            "rank",
            ValueKind::Integer,
            FilterOp::Equals("1".into()),
        )],
    });
    session
        .missing_vector(&map_query(Some("image"), 500, Some(form)))
        .await
        .unwrap();
    session
        .missing_vector(&map_query(None, 500, None))
        .await
        .unwrap();
    let counts: Vec<serde_json::Value> = fake
        .seen()
        .iter()
        .filter(|request| request.path.ends_with("/points/count"))
        .map(|request| request.json())
        .collect();
    assert_eq!(
        counts,
        [
            json!({
                "filter": { "must": [
                    { "must": [{ "key": "rank", "match": { "value": 1 } }] },
                    { "must_not": [{ "has_vector": "image" }] }
                ] },
                "exact": true
            }),
            json!({
                "filter": { "must": [{ "must_not": [{ "has_vector": "" }] }] },
                "exact": true
            }),
        ]
    );
}

#[tokio::test]
async fn servers_before_1_12_get_no_matrix_and_before_1_13_no_count_of_missing_vectors() {
    for (version, matrix) in [("1.10.1", false), ("1.11.7", false), ("1.12.6", true)] {
        let answer =
            format!(r#"{{"title":"qdrant - vector search engine","version":"{version}"}}"#);
        let data = Data::new(100);
        let fake = Fake::start(move |seen| {
            if seen.path == "/" {
                Reply::Json(200, answer.clone())
            } else {
                data.answer(seen)
            }
        })
        .await;
        let mut session = connect(&fake, None).await.unwrap();
        let info = session.collection("a b#").await.unwrap();
        let query = map_query(None, 500, None);
        let near = session.neighbours(&info, &query, 15).await;
        if matrix {
            assert_eq!(near.unwrap().ids.len(), 100, "{version}");
        } else {
            let refused = near.err().unwrap();
            assert_eq!(
                refused,
                Error::ServerTooOld {
                    needs: "Qdrant 1.12".into()
                },
                "{version}"
            );
            assert_eq!(refused.to_string(), "this needs Qdrant 1.12 or later");
        }
        assert_eq!(
            session.missing_vector(&query).await.unwrap(),
            None,
            "{version}"
        );
        let sent: Vec<String> = fake
            .seen()
            .iter()
            .filter(|request| request.method == "POST")
            .map(|request| request.path.clone())
            .collect();
        let expected: Vec<String> = if matrix {
            vec!["/collections/a%20b%23/points/search/matrix/offsets".into()]
        } else {
            vec![]
        };
        assert_eq!(sent, expected, "{version}");
    }
}

#[tokio::test]
async fn payloads_come_a_page_at_a_time_in_the_order_asked() {
    let fake = fake(Data::new(2_500)).await;
    let mut session = connect(&fake, None).await.unwrap();
    let ids: Vec<PointId> = [7, 3, 99_999, 2_500, 1]
        .into_iter()
        .map(PointId::Number)
        .collect();
    let payloads = session.payloads("a b#", &ids, 2).await.unwrap();
    let names: Vec<serde_json::Value> = payloads
        .iter()
        .map(|payload| serde_json::from_str::<serde_json::Value>(payload).unwrap()["name"].clone())
        .collect();
    assert_eq!(
        names,
        [
            json!("p7"),
            json!("p3"),
            json!(null),
            json!("p2500"),
            json!("p1")
        ]
    );
    assert_eq!(payloads[2], "{}", "a point no longer there");
    let scrolls: Vec<serde_json::Value> = fake
        .seen()
        .iter()
        .filter(|request| request.path.ends_with("/points/scroll"))
        .map(|request| request.json())
        .collect();
    assert_eq!(
        scrolls,
        [
            json!({
                "limit": 2,
                "filter": { "must": [{ "has_id": [7, 3] }] },
                "with_payload": true,
                "with_vector": false
            }),
            json!({
                "limit": 2,
                "filter": { "must": [{ "has_id": [99_999, 2_500] }] },
                "with_payload": true,
                "with_vector": false
            }),
            json!({
                "limit": 1,
                "filter": { "must": [{ "has_id": [1] }] },
                "with_payload": true,
                "with_vector": false
            }),
        ]
    );
    assert!(
        session
            .payloads("a b#", &[], 1_000)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        fake.seen()
            .iter()
            .filter(|r| r.path.ends_with("/scroll"))
            .count(),
        3
    );
}

#[tokio::test]
async fn a_matrix_the_server_refuses_keeps_its_words() {
    let data = Data::new(100);
    let fake = Fake::start(move |seen| {
        if seen.path.ends_with("/matrix/offsets") {
            common::fake::refused(
                400,
                "Bad request: Limit exceeded 1500 > 50 for \"limit\". Help: Reduce the \"limit\" parameter to or below 50.",
            )
        } else {
            data.answer(seen)
        }
    })
    .await;
    let mut session = connect(&fake, None).await.unwrap();
    let info = session.collection("a b#").await.unwrap();
    let refused = session
        .neighbours(&info, &map_query(None, 100, None), 15)
        .await
        .err()
        .unwrap();
    assert_eq!(
        refused.to_string(),
        "Bad request: Limit exceeded 1500 > 50 for \"limit\". Help: Reduce the \"limit\" \
         parameter to or below 50. (400)"
    );
}
