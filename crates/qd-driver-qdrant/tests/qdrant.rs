//! The driver against Qdrant 1.20 of `docker/compose.yml`, TLS with the test CA.

mod common;

use std::time::{Duration, Instant};

use common::clusters;
use common::server::{Server, Which, found, ids, read_all};
use qd_core::{
    Condition, ConnectErrorKind, Error, FilterKey, FilterOp, FormFilter, IndexKind, MapQuery,
    Neighbours, PointFilter, PointId, PointOrder, PointQuery, Range, Similar, TextMatch, TlsMode,
    TlsProblem, Value, ValueKind, VectorValues,
};
use qd_driver::{PointDriver, PointSession};
use qd_driver_qdrant::{MOST_TIES, QdrantDriver};
use secrecy::SecretString;

const SERVER: Server = Server::Qdrant120;

fn when(path: &str, kind: ValueKind, op: FilterOp) -> Condition {
    Condition {
        key: FilterKey::Payload {
            path: path.split('/').map(str::to_owned).collect(),
            kind,
        },
        op,
    }
}

fn all(conditions: Vec<Condition>) -> PointFilter {
    PointFilter::Form(FormFilter {
        any: false,
        conditions,
    })
}

fn range(gt: Option<&str>, gte: Option<&str>, lt: Option<&str>, lte: Option<&str>) -> FilterOp {
    let own = |end: Option<&str>| end.map(str::to_owned);
    FilterOp::Range(Range {
        gt: own(gt),
        gte: own(gte),
        lt: own(lt),
        lte: own(lte),
    })
}

fn list(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[tokio::test]
async fn connects_with_verified_tls_and_lists_collections_by_name() {
    let info = SERVER.collection(Which::Odd).await;
    let mut session = SERVER.connect().await;
    let server = session.server().clone();
    assert_eq!(server.product, "Qdrant");
    assert!(server.version.starts_with("1.20."), "{}", server.version);
    let tls = server.tls.expect("TLS");
    assert!(tls.verified);
    let names = session.collections().await.unwrap();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted);
    assert!(names.contains(&"qd_test_žlutý kůň #1 50%".to_owned()));
    let rows = read_all(&mut *session, &info, &PointQuery::default())
        .await
        .unwrap();
    assert_eq!(ids(&rows), [1, 2, 3]);
    let missing = session.collection("qd_test_nope").await.err().unwrap();
    assert_eq!(
        missing.to_string(),
        "Not found: Collection `qd_test_nope` doesn't exist! (404)"
    );
}

#[tokio::test]
async fn reads_50000_points_by_pages_with_every_digit() {
    let info = SERVER.collection(Which::Points).await;
    assert_eq!(info.points, Some(50_000));
    assert_eq!(info.vectors[0].size, Some(4));
    assert_eq!(info.vectors[0].distance.as_deref(), Some("Cosine"));
    assert_eq!(info.index("price").unwrap().kind, IndexKind::Float);
    let mut session = SERVER.connect().await;
    let query = PointQuery::default();
    let mut execution = session.read(&info, &query).await.unwrap();
    // The order met: Qdrant keeps the keys of a payload as they were sent.
    let columns: Vec<(String, String)> = match execution.outcome() {
        qd_driver::Outcome::Rows { columns } => columns
            .iter()
            .map(|column| (column.name.clone(), column.type_name.clone()))
            .collect(),
        other => panic!("{other:?}"),
    };
    let named = |name: &str, kind: &str| (name.to_owned(), kind.to_owned());
    assert_eq!(
        columns,
        [
            named("id", "integer"),
            named("country", "keyword · index"),
            named("name", "text"),
            named("price", "float · index"),
            named("qty", "integer"),
            named("setup", "integer"),
            named("other keys", "json"),
        ]
    );
    let mut rows = Vec::new();
    loop {
        let batch = execution.next_batch(10_000).await.unwrap();
        if batch.is_empty() {
            break;
        }
        rows.extend(batch);
    }
    drop(execution);
    assert_eq!(ids(&rows), (1..=50_000).collect::<Vec<u64>>());
    // Qdrant itself stores the 907.3038322028689 it was sent as …688; the driver keeps every
    // digit the server writes.
    assert_eq!(
        rows[0][3],
        Value::Float64("907.3038322028688".parse().unwrap())
    );
    assert_eq!(rows[1][2], Value::Text("Žlutý kůň 2".into()));
    assert_eq!(rows[1][5], Value::Null);
    assert_eq!(session.count(&info.name, None).await.unwrap(), 50_000);
}

#[tokio::test]
async fn every_filter_operation_finds_its_points() {
    let info = SERVER.collection(Which::Filter).await;
    let mut session = SERVER.connect().await;
    let text = ValueKind::Text;
    let float = ValueKind::Float;
    let int = ValueKind::Integer;
    let date = ValueKind::Datetime;
    let one = |value: &str| value.to_owned();
    let cases: Vec<(&str, Vec<Condition>, Vec<u64>)> = vec![
        (
            "text equals",
            vec![when("country", text, FilterOp::Equals(one("VN")))],
            vec![1, 2, 9],
        ),
        (
            "text does not equal, points without it too",
            vec![when("country", text, FilterOp::NotEquals(one("VN")))],
            vec![3, 4, 5, 6, 7, 8, 10],
        ),
        (
            "is one of",
            vec![when("country", text, FilterOp::OneOf(list(&["VN", "JP"])))],
            vec![1, 2, 3, 9],
        ),
        (
            "is none of",
            vec![when("country", text, FilterOp::NoneOf(list(&["VN", "JP"])))],
            vec![4, 5, 6, 7, 8, 10],
        ),
        (
            "contains words, any case",
            vec![when("words", text, FilterOp::Contains(one("apple")))],
            vec![1, 2, 4, 8],
        ),
        (
            "contains words in any order",
            vec![when("words", text, FilterOp::Contains(one("red APPLE")))],
            vec![1, 8],
        ),
        (
            "is empty: null or missing",
            vec![when("country", text, FilterOp::Empty)],
            vec![6, 7],
        ),
        (
            "is not empty",
            vec![when("country", text, FilterOp::NotEmpty)],
            vec![1, 2, 3, 4, 5, 8, 9, 10],
        ),
        (
            "float equals, text \"500\" is not 500",
            vec![when("price", float, FilterOp::Equals(one("500")))],
            vec![1],
        ),
        (
            "float equals every digit",
            vec![when(
                "price",
                float,
                FilterOp::Equals(one("907.3038322028689")),
            )],
            vec![3],
        ),
        (
            "float does not equal",
            vec![when("price", float, FilterOp::NotEquals(one("500")))],
            vec![2, 3, 4, 5, 6, 7, 8, 9, 10],
        ),
        (
            "greater than",
            vec![when("price", float, range(Some("500"), None, None, None))],
            vec![3, 4, 10],
        ),
        (
            "at least",
            vec![when("price", float, range(None, Some("500"), None, None))],
            vec![1, 3, 4, 10],
        ),
        (
            "less than",
            vec![when("price", float, range(None, None, Some("500"), None))],
            vec![2, 5, 6],
        ),
        (
            "at most",
            vec![when(
                "price",
                float,
                range(None, None, None, Some("499.99")),
            )],
            vec![2, 5, 6],
        ),
        (
            "is between, both ends",
            vec![when(
                "price",
                float,
                range(None, Some("12.5"), None, Some("700")),
            )],
            vec![1, 2, 5, 10],
        ),
        (
            "number is empty",
            vec![when("price", float, FilterOp::Empty)],
            vec![7, 8],
        ),
        (
            "integer equals",
            vec![when("qty", int, FilterOp::Equals(one("5")))],
            vec![1, 6, 9],
        ),
        (
            "integer is one of",
            vec![when("qty", int, FilterOp::OneOf(list(&["3", "10"])))],
            vec![2, 3],
        ),
        (
            "integer greater than",
            vec![when("qty", int, range(Some("5"), None, None, None))],
            vec![3, 8, 10],
        ),
        (
            "a date alone is 00:00 UTC",
            vec![when(
                "created",
                date,
                range(None, Some("2026-06-01"), None, Some("2026-06-30")),
            )],
            vec![1, 2, 10],
        ),
        (
            "date and time with a space",
            vec![when(
                "created",
                date,
                range(None, Some("2026-06-01"), None, Some("2026-06-30 23:59")),
            )],
            vec![1, 2, 3, 10],
        ),
        (
            "datetime equals across zones",
            vec![when(
                "created",
                date,
                FilterOp::Equals(one("2026-06-10T01:00:00Z")),
            )],
            vec![10],
        ),
        (
            "datetime before",
            vec![when(
                "created",
                date,
                range(None, None, Some("2026-06-01"), None),
            )],
            vec![5],
        ),
        (
            "array has",
            vec![when("tags", text, FilterOp::Equals(one("new")))],
            vec![1, 2],
        ),
        (
            "array does not have",
            vec![when("tags", text, FilterOp::NotEquals(one("new")))],
            vec![3, 4, 5, 6, 7, 8, 9, 10],
        ),
        (
            "array has any of",
            vec![when("tags", text, FilterOp::OneOf(list(&["sale", "NEW"])))],
            vec![2, 3, 8],
        ),
        (
            "array is empty",
            vec![when("tags", text, FilterOp::Empty)],
            vec![4, 5, 6, 7, 9, 10],
        ),
        (
            "array is not empty",
            vec![when("tags", text, FilterOp::NotEmpty)],
            vec![1, 2, 3, 8],
        ),
        (
            "id is one of",
            vec![Condition {
                key: FilterKey::Id,
                op: FilterOp::OneOf(list(&["1", "3", "99"])),
            }],
            vec![1, 3],
        ),
        (
            "nested key",
            vec![when("size/w", int, FilterOp::Equals(one("20")))],
            vec![1, 8],
        ),
        (
            "nested key range",
            vec![when("size/h", int, range(Some("10"), None, None, None))],
            vec![1],
        ),
        (
            "key with a space and accents",
            vec![when("día hábil", int, range(None, Some("150"), None, None))],
            vec![5],
        ),
        (
            "key with a dot",
            vec![when("a.b", ValueKind::Bool, FilterOp::Equals(one("true")))],
            vec![1],
        ),
        (
            "all of",
            vec![
                when("country", text, FilterOp::Equals(one("VN"))),
                when("price", float, range(None, Some("500"), None, None)),
            ],
            vec![1],
        ),
    ];
    for (name, conditions, expected) in cases {
        let ids = found(&mut *session, &info, all(conditions)).await.unwrap();
        assert_eq!(ids, expected, "{name}");
    }
    let any = PointFilter::Form(FormFilter {
        any: true,
        conditions: vec![
            when("country", text, FilterOp::Equals(one("JP"))),
            when("qty", int, range(Some("10"), None, None, None)),
        ],
    });
    assert_eq!(found(&mut *session, &info, any).await.unwrap(), [3, 10]);
}

#[tokio::test]
async fn json_filters_go_as_written_and_refusals_come_back_word_for_word() {
    let info = SERVER.collection(Which::Filter).await;
    let mut session = SERVER.connect().await;
    let sample = r#"{"must":[{"key":"country","match":{"value":"VN"}},{"key":"price","range":{"gte":500}}]}"#;
    let ids = found(&mut *session, &info, PointFilter::Json(sample.into()))
        .await
        .unwrap();
    assert_eq!(ids, [1]);
    let nested = r#"{"should":[{"must":[{"key":"qty","match":{"value":5}},{"is_empty":{"key":"tags"}}]},{"key":"country","match":{"value":"JP"}}]}"#;
    let ids = found(&mut *session, &info, PointFilter::Json(nested.into()))
        .await
        .unwrap();
    assert_eq!(ids, [3, 6, 9]);
    let typo = PointFilter::Json(r#"{"musst":[]}"#.into());
    let refused = session.count(&info.name, Some(&typo)).await.err().unwrap();
    let Error::Database(refused) = refused else {
        panic!("{refused}");
    };
    assert_eq!(refused.code.as_deref(), Some("400"));
    assert!(
        refused.message.contains("unknown field `musst`"),
        "{}",
        refused.message
    );
    assert_eq!(
        QdrantDriver.text_match(session.server(), &info, "words"),
        TextMatch::Words
    );
}

fn sorted(key: &str, descending: bool) -> PointQuery {
    PointQuery {
        order: Some(PointOrder {
            key: key.into(),
            descending,
        }),
        ..PointQuery::default()
    }
}

#[tokio::test]
async fn sorting_with_ties_gives_every_point_once_and_counts_the_ones_left_out() {
    let info = SERVER.collection(Which::Sort).await;
    let mut session = SERVER.connect().await;
    for descending in [false, true] {
        let query = sorted("rank", descending);
        let rows = read_all(&mut *session, &info, &query).await.unwrap();
        let mut ranks: Vec<(u64, u64)> = rows
            .iter()
            .map(|row| {
                let Value::UInt(id) = row[0] else {
                    panic!("{row:?}")
                };
                (id % 3, id)
            })
            .collect();
        assert_eq!(rows.len(), 2_700, "descending {descending}");
        let read: Vec<u64> = ranks.iter().map(|(rank, _)| *rank).collect();
        let mut expected = read.clone();
        expected.sort_unstable();
        if descending {
            expected.reverse();
        }
        assert_eq!(read, expected, "in order, descending {descending}");
        ranks.sort_unstable();
        ranks.dedup();
        assert_eq!(ranks.len(), 2_700, "each point once");
        assert_eq!(session.left_out(&info, &query).await.unwrap(), 300);
    }
    let when = sorted("when", false);
    let rows = read_all(&mut *session, &info, &when).await.unwrap();
    assert_eq!(rows.len(), 1_000);
    assert_eq!(session.left_out(&info, &when).await.unwrap(), 2_000);
    let filtered = PointQuery {
        filter: Some(all(vec![when_condition()])),
        ..sorted("rank", false)
    };
    assert_eq!(session.left_out(&info, &filtered).await.unwrap(), 300);
}

/// `n` above 2,700: the 150 without `rank`, the 150 with text.
fn when_condition() -> Condition {
    when(
        "n",
        ValueKind::Integer,
        range(Some("2700"), None, None, None),
    )
}

#[tokio::test]
async fn a_key_holding_an_array_gives_each_point_once() {
    let info = SERVER.collection(Which::Sort).await;
    let mut session = SERVER.connect().await;
    let up = read_all(&mut *session, &info, &sorted("multi", false))
        .await
        .unwrap();
    assert_eq!(ids(&up), (1..=100).collect::<Vec<u64>>());
    let down = read_all(&mut *session, &info, &sorted("multi", true))
        .await
        .unwrap();
    assert_eq!(ids(&down), (1..=100).rev().collect::<Vec<u64>>());
}

#[tokio::test]
async fn reading_stops_past_50000_points_of_one_value() {
    let info = SERVER.collection(Which::Ties).await;
    let mut session = SERVER.connect().await;
    let query = sorted("rank", false);
    let mut execution = session.read(&info, &query).await.unwrap();
    let mut seen = std::collections::HashSet::new();
    let error = loop {
        match execution.next_batch(5_000).await {
            Ok(rows) if rows.is_empty() => panic!("read to the end"),
            Ok(rows) => seen.extend(ids(&rows)),
            Err(error) => break error,
        }
    };
    assert!(seen.len() > MOST_TIES, "{} points, none twice", seen.len());
    assert_eq!(
        error,
        Error::TooManyTies {
            key: "rank".into(),
            most: MOST_TIES
        }
    );
}

#[tokio::test]
async fn similar_points_have_a_score_and_leave_the_point_out() {
    let info = SERVER.collection(Which::Points).await;
    let mut session = SERVER.connect().await;
    for exact in [false, true] {
        let query = PointQuery {
            similar: Some(Similar {
                to: PointId::Number(8),
                vector: None,
                limit: 20,
                exact,
            }),
            ..PointQuery::default()
        };
        let rows = read_all(&mut *session, &info, &query).await.unwrap();
        assert_eq!(rows.len(), 20);
        assert!(!ids(&rows).contains(&8));
        let scores: Vec<f64> = rows
            .iter()
            .map(|row| match row[1] {
                Value::Float64(score) => score,
                ref other => panic!("{other:?}"),
            })
            .collect();
        assert!(
            scores.windows(2).all(|pair| pair[0] >= pair[1]),
            "{scores:?}"
        );
    }
    let named = SERVER.collection(Which::Vectors).await;
    let near = |vector: &str, to: u64| PointQuery {
        similar: Some(Similar {
            to: PointId::Number(to),
            vector: Some(vector.into()),
            limit: 5,
            exact: true,
        }),
        ..PointQuery::default()
    };
    let rows = read_all(&mut *session, &named, &near("image", 1))
        .await
        .unwrap();
    assert_eq!(rows.len(), 5);
    let missing = read_all(&mut *session, &named, &near("image", 30))
        .await
        .err()
        .unwrap();
    assert_eq!(
        missing,
        Error::NoSuchVector {
            point: PointId::Number(30),
            vector: Some("image".into())
        }
    );
    let gone = read_all(&mut *session, &named, &near("image", 999_999))
        .await
        .err()
        .unwrap();
    assert_eq!(gone, Error::NoSuchPoint(PointId::Number(999_999)));
    for index in &info.indexes {
        assert!(index.points.is_some(), "{index:?}");
    }
    assert_eq!(info.status.as_deref(), Some("green"));
    assert!(info.created.as_deref().is_some_and(|at| at.ends_with('Z')));
}

#[tokio::test]
async fn one_point_comes_with_every_kind_of_vector() {
    let info = SERVER.collection(Which::Vectors).await;
    let kinds: Vec<(Option<&str>, bool, bool)> = info
        .vectors
        .iter()
        .map(|vector| (vector.name.as_deref(), vector.multi, vector.sparse))
        .collect();
    assert!(kinds.contains(&(Some("colbert"), true, false)));
    assert!(kinds.contains(&(Some("words"), false, true)));
    let mut session = SERVER.connect().await;
    let point = session
        .point(&info.name, &PointId::Number(2), true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(point.id, PointId::Number(2));
    assert_eq!(point.keys, 1);
    assert_eq!(point.payload, r#"{"n":2}"#);
    let named = |name: &str| {
        point
            .vectors
            .iter()
            .find(|vector| vector.name.as_deref() == Some(name))
            .map(|vector| &vector.values)
            .unwrap_or_else(|| panic!("{name}"))
    };
    assert!(matches!(named("text"), VectorValues::Dense(values) if values.len() == 4));
    assert!(matches!(named("colbert"), VectorValues::Multi(values) if values.len() == 2));
    assert_eq!(
        *named("words"),
        VectorValues::Sparse {
            indices: vec![7, 22],
            values: vec!["1.5".into(), "0.5".into()]
        }
    );
    let bare = session
        .point(&info.name, &PointId::Number(2), false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (bare.id, bare.keys, bare.payload.as_str()),
        (PointId::Number(2), 1, r#"{"n":2}"#)
    );
    assert!(bare.vectors.is_empty(), "{:?}", bare.vectors);
    for with_vectors in [true, false] {
        assert_eq!(
            session
                .point(&info.name, &PointId::Number(9_999), with_vectors)
                .await
                .unwrap(),
            None
        );
        let error = session
            .point("qd_test_nope", &PointId::Number(1), with_vectors)
            .await
            .err()
            .unwrap();
        assert_eq!(
            error.to_string(),
            "Not found: Collection `qd_test_nope` doesn't exist! (404)"
        );
    }
}

#[tokio::test]
async fn pages_stay_within_the_limit_of_a_strict_collection() {
    let info = SERVER.collection(Which::Strict).await;
    assert_eq!(info.max_limit, Some(50));
    let mut session = SERVER.connect().await;
    let rows = read_all(&mut *session, &info, &PointQuery::default())
        .await
        .unwrap();
    assert_eq!(ids(&rows), (1..=120).collect::<Vec<u64>>());
}

#[tokio::test]
async fn a_cancel_stops_the_wait_within_a_second() {
    let info = SERVER.collection(Which::Points).await;
    let mut session = SERVER.connect().await;
    let words: Vec<String> = (0..200)
        .map(|n| format!(r#"{{"key":"name","match":{{"text":"word{n}"}}}}"#))
        .collect();
    let heavy = PointFilter::Json(format!(r#"{{"should":[{}]}}"#, words.join(",")));
    let canceller = session.canceller();
    let cancelled = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        canceller.cancel().await.unwrap();
        Instant::now()
    });
    let result = session.count(&info.name, Some(&heavy)).await;
    let stopped = Instant::now();
    let at = cancelled.await.unwrap();
    assert_eq!(result, Err(Error::Cancelled), "the count took under 300 ms");
    assert!(stopped.duration_since(at) < Duration::from_secs(1));
    assert_eq!(session.count(&info.name, None).await.unwrap(), 50_000);
}

#[tokio::test]
async fn a_connection_left_idle_past_5_seconds_is_opened_again() {
    let mut session = SERVER.connect().await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    session.collections().await.unwrap();
    tokio::time::sleep(Duration::from_secs(6)).await;
    session.collections().await.unwrap();
}

async fn connect_with(
    change: impl FnOnce(&mut qd_core::ConnectionConfig, &mut Option<SecretString>),
) -> qd_core::Result<Box<dyn PointSession>> {
    let (mut config, mut secret) = SERVER.settings();
    change(&mut config, &mut secret);
    QdrantDriver.connect(&config, secret.as_ref()).await
}

#[tokio::test]
async fn keys_wrong_missing_and_read_only() {
    let wrong = connect_with(|_, secret| *secret = Some(SecretString::from("nope")))
        .await
        .err()
        .unwrap();
    assert_eq!(
        wrong,
        Error::Connect {
            kind: ConnectErrorKind::Auth,
            message: "Qdrant did not accept the API key".into()
        }
    );
    let missing = connect_with(|_, secret| *secret = None)
        .await
        .err()
        .unwrap();
    assert_eq!(
        missing.to_string(),
        "authentication failed: this server needs an API key"
    );
    let info = SERVER.collection(Which::Strict).await;
    let mut reader = connect_with(|_, secret| *secret = Some(SecretString::from("qd_test_read")))
        .await
        .unwrap();
    let rows = read_all(&mut *reader, &info, &PointQuery::default())
        .await
        .unwrap();
    assert_eq!(rows.len(), 120);
}

#[tokio::test]
async fn tls_modes_check_what_they_say() {
    let require = connect_with(|config, _| {
        config.tls.mode = Some(TlsMode::Require);
        config.tls.ca_file = None;
    })
    .await
    .unwrap();
    assert!(!require.server().tls.as_ref().unwrap().verified);
    let unknown_ca = connect_with(|config, _| config.tls.ca_file = None)
        .await
        .err()
        .unwrap();
    assert!(
        matches!(
            unknown_ca,
            Error::Tls {
                problem: TlsProblem::UnknownCa,
                ..
            }
        ),
        "{unknown_ca}"
    );
    let wrong_name = connect_with(|config, _| config.host = Some("127.0.0.1".into()))
        .await
        .err()
        .unwrap();
    assert!(
        matches!(
            wrong_name,
            Error::Tls {
                problem: TlsProblem::WrongName,
                ..
            }
        ),
        "{wrong_name}"
    );
    let any_name = connect_with(|config, _| {
        config.host = Some("127.0.0.1".into());
        config.tls.mode = Some(TlsMode::VerifyCa);
    })
    .await
    .unwrap();
    assert!(any_name.server().tls.as_ref().unwrap().verified);
    let plain = connect_with(|config, _| config.tls.mode = Some(TlsMode::Disable))
        .await
        .err()
        .unwrap();
    assert_eq!(
        plain.to_string(),
        "cannot connect: the server does not speak plain HTTP on this port; it may need TLS"
    );
}

#[tokio::test]
async fn the_grpc_port_is_named() {
    let grpc = connect_with(|config, _| config.port = Some(56334))
        .await
        .err()
        .unwrap();
    assert_eq!(
        grpc.to_string(),
        "cannot connect: 56334 is the gRPC port of Qdrant; querydo uses the HTTP port, usually \
         6333"
    );
}

#[tokio::test]
async fn reads_through_an_ssh_tunnel() {
    let info = SERVER.collection(Which::Strict).await;
    let dir = qd_tunnel::testing::TempDir::new("qdrant-tunnel");
    let target = qd_tunnel::Target {
        host: "qdrant".into(),
        port: 6333,
    };
    let tunnel = qd_tunnel::testing::tunnel(dir.path(), target).await;
    let mut session = connect_with(|config, _| {
        config.host = Some(tunnel.local_addr().ip().to_string());
        config.port = Some(tunnel.local_addr().port());
        config.tls.server_name = Some("qdrant".into());
    })
    .await
    .unwrap();
    assert!(session.server().tls.as_ref().unwrap().verified);
    let rows = read_all(&mut *session, &info, &PointQuery::default())
        .await
        .unwrap();
    assert_eq!(rows.len(), 120);
}

fn map_query(collection: &str, vector: Option<&str>, points: usize) -> MapQuery {
    MapQuery {
        collection: collection.into(),
        vector: vector.map(str::to_owned),
        points,
        filter: None,
    }
}

fn number(id: &PointId) -> u64 {
    match id {
        PointId::Number(number) => *number,
        other => panic!("{other:?}"),
    }
}

/// Every entry names two points of the sample, and each row is nearest first.
fn assert_rows_hold(near: &Neighbours, each: usize) {
    assert_eq!(near.rows.len(), near.ids.len() * each);
    for (entry, (row, column)) in near.rows.iter().zip(&near.columns).enumerate() {
        assert_ne!(row, column, "a point is not its own neighbour");
        assert_eq!(*row as usize, entry / each);
    }
    for entry in 1..near.rows.len() {
        if near.rows[entry] == near.rows[entry - 1] {
            assert!(near.distance(entry - 1) <= near.distance(entry));
        }
    }
}

#[tokio::test]
async fn the_distance_matrix_reads_every_kind_of_vector() {
    let info = SERVER.collection(Which::Vectors).await;
    let mut session = SERVER.connect().await;
    for (vector, points, higher_is_nearer) in [
        ("text", 30, true),
        ("image", 29, false),
        ("colbert", 30, true),
        ("words", 30, true),
    ] {
        let near = session
            .neighbours(&info, &map_query(&info.name, Some(vector), 100), 5)
            .await
            .unwrap();
        assert_eq!(near.ids.len(), points, "{vector}");
        assert_eq!(near.higher_is_nearer, higher_is_nearer, "{vector}");
        assert_rows_hold(&near, 5);
        let first = &near.scores[..5];
        let nearest_first = first.windows(2).all(|pair| {
            if higher_is_nearer {
                pair[0] >= pair[1]
            } else {
                pair[0] <= pair[1]
            }
        });
        assert!(nearest_first, "{vector}: {first:?}");
        if vector == "words" {
            assert!(
                near.scores.iter().all(|score| *score == 2.25),
                "every pair shares index 7 alone"
            );
        } else {
            assert_ne!(first[0], first[4], "{vector}");
        }
        if vector == "image" {
            assert!(
                !near.ids.contains(&PointId::Number(30)),
                "point 30 has no image"
            );
        }
    }
    let missing = session
        .neighbours(&info, &map_query(&info.name, Some("nope"), 100), 5)
        .await
        .err()
        .unwrap();
    assert!(
        missing.to_string().contains("nope"),
        "the server names the vector: {missing}"
    );
}

#[tokio::test]
async fn clusters_stay_together_in_the_matrix_and_points_without_the_vector_are_counted() {
    let info = SERVER.collection(Which::Clusters).await;
    let mut session = SERVER.connect().await;
    let dense = session
        .neighbours(&info, &map_query(clusters::NAME, Some("dense"), 5_000), 15)
        .await
        .unwrap();
    assert_eq!(
        dense.ids.len(),
        600,
        "a sample over the count gives every point"
    );
    assert_rows_hold(&dense, 15);
    let same = (0..dense.rows.len())
        .filter(|&e| {
            let group = |index: u32| clusters::group(number(&dense.ids[index as usize]));
            group(dense.rows[e]) == group(dense.columns[e])
        })
        .count();
    assert!(
        same * 100 >= dense.rows.len() * 95,
        "{same} of {} neighbours in the same group",
        dense.rows.len()
    );
    let manhattan = session
        .neighbours(
            &info,
            &map_query(clusters::NAME, Some("manhattan"), 600),
            15,
        )
        .await
        .unwrap();
    assert_eq!(manhattan.ids.len(), 588);
    assert!(!manhattan.higher_is_nearer);
    assert_rows_hold(&manhattan, 15);
    assert!(
        manhattan
            .ids
            .iter()
            .all(|id| clusters::has_manhattan(number(id)))
    );
    assert!(
        manhattan.scores[..15]
            .windows(2)
            .all(|pair| pair[0] <= pair[1])
    );
    let sampled = session
        .neighbours(&info, &map_query(clusters::NAME, Some("dense"), 100), 15)
        .await
        .unwrap();
    assert_eq!(sampled.ids.len(), 100);
    assert_rows_hold(&sampled, 15);

    assert_eq!(
        session
            .missing_vector(&map_query(clusters::NAME, Some("dense"), 600))
            .await
            .unwrap(),
        Some(0)
    );
    let mut query = map_query(clusters::NAME, Some("manhattan"), 600);
    assert_eq!(
        session.missing_vector(&query).await.unwrap(),
        Some(clusters::WITHOUT_MANHATTAN)
    );
    query.filter = Some(PointFilter::Json(
        r#"{"must":[{"key":"group","match":{"value":0}}]}"#.into(),
    ));
    assert_eq!(
        session.missing_vector(&query).await.unwrap(),
        Some(2),
        "points 50 and 100"
    );
}

#[tokio::test]
async fn a_filter_of_three_points_gives_three_and_of_none_gives_none() {
    let info = SERVER.collection(Which::Clusters).await;
    let mut session = SERVER.connect().await;
    let mut query = map_query(clusters::NAME, Some("dense"), 500);
    query.filter = Some(PointFilter::Json(
        r#"{"must":[{"has_id":[1,200,599]}]}"#.into(),
    ));
    let three = session.neighbours(&info, &query, 15).await.unwrap();
    let mut found: Vec<u64> = three.ids.iter().map(number).collect();
    found.sort_unstable();
    assert_eq!(found, [1, 200, 599]);
    assert_rows_hold(&three, 2);
    query.filter = Some(all(vec![when(
        "group",
        ValueKind::Integer,
        FilterOp::Equals("99".into()),
    )]));
    let none = session.neighbours(&info, &query, 15).await.unwrap();
    assert_eq!(
        none,
        Neighbours {
            higher_is_nearer: true,
            ..Neighbours::default()
        }
    );
    assert_eq!(session.missing_vector(&query).await.unwrap(), Some(0));
}

#[tokio::test]
async fn payloads_come_in_the_order_asked() {
    SERVER.collection(Which::Clusters).await;
    let mut session = SERVER.connect().await;
    let ids: Vec<PointId> = [600, 1, 99_999, 2, 481]
        .into_iter()
        .map(PointId::Number)
        .collect();
    let payloads = session.payloads(clusters::NAME, &ids, 2).await.unwrap();
    assert_eq!(
        payloads,
        [
            r#"{"group":4,"n":600,"sub":"b"}"#.to_owned(),
            format!(r#"{{"group":0,"n":1,"setup":"{}"}}"#, clusters::SETUP),
            "{}".to_owned(),
            r#"{"group":0,"n":2}"#.to_owned(),
            r#"{"group":4,"n":481,"sub":"a"}"#.to_owned(),
        ]
    );
}

#[tokio::test]
async fn the_matrix_of_a_strict_collection_counts_sample_times_limit() {
    let info = SERVER.collection(Which::Strict).await;
    let mut session = SERVER.connect().await;
    let refused = session
        .neighbours(&info, &map_query(&info.name, None, 120), 15)
        .await
        .err()
        .unwrap();
    assert_eq!(
        refused.to_string(),
        "Bad request: Limit exceeded 1800 > 50 for \"limit\". Help: Reduce the \"limit\" \
         parameter to or below 50. (400)"
    );
    let fits = session
        .neighbours(&info, &map_query(&info.name, None, 3), 16)
        .await
        .unwrap();
    assert_eq!(fits.ids.len(), 3, "3 × 16 is within 50");
    let mut reader = connect_with(|_, secret| *secret = Some(SecretString::from("qd_test_read")))
        .await
        .unwrap();
    let read = reader
        .neighbours(&info, &map_query(&info.name, None, 3), 15)
        .await
        .unwrap();
    assert_eq!(read.ids.len(), 3, "the read-only key reads the matrix");
}
