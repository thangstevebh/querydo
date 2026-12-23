//! The oldest Qdrant querydo reads, 1.10, in the version matrix: off unless started with
//! `docker compose -f docker/compose.yml --profile matrix up -d qdrant-1.10`, run with
//! `cargo test --workspace --test matrix -- --ignored`.

mod common;

use common::clusters;
use common::server::{Server, Which, found, ids, read_all};
use qd_core::{
    Condition, Error, FilterKey, FilterOp, FormFilter, MapQuery, PointFilter, PointId, PointOrder,
    PointQuery, Range, Similar, TextMatch, ValueKind, VectorValues,
};
use qd_driver::PointDriver;
use qd_driver_qdrant::QdrantDriver;

const SERVER: Server = Server::Qdrant110;

fn when(path: &str, kind: ValueKind, op: FilterOp) -> PointFilter {
    PointFilter::Form(FormFilter {
        any: false,
        conditions: vec![Condition {
            key: FilterKey::Payload {
                path: path.split('/').map(str::to_owned).collect(),
                kind,
            },
            op,
        }],
    })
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
#[ignore = "version matrix: needs qdrant-1.10 of the matrix profile"]
async fn qdrant_1_10_connects_without_tls_and_filters() {
    let info = SERVER.collection(Which::Filter).await;
    let mut session = SERVER.connect().await;
    assert_eq!(session.server().version, "1.10.1");
    assert_eq!(session.server().tls, None);
    assert_eq!(
        QdrantDriver.text_match(session.server(), &info, "words"),
        TextMatch::Letters
    );
    let cases = [
        (
            "contains: the same letters, the same capitals",
            when("words", ValueKind::Text, FilterOp::Contains("apple".into())),
            vec![1, 3, 4],
        ),
        (
            "text equals",
            when("country", ValueKind::Text, FilterOp::Equals("VN".into())),
            vec![1, 2, 9],
        ),
        (
            "float equals",
            when("price", ValueKind::Float, FilterOp::Equals("500".into())),
            vec![1],
        ),
        (
            "a date alone is 00:00 UTC",
            when(
                "created",
                ValueKind::Datetime,
                FilterOp::Range(Range {
                    gte: Some("2026-06-01".into()),
                    lte: Some("2026-06-30".into()),
                    ..Range::default()
                }),
            ),
            vec![1, 2, 10],
        ),
        (
            "array has any of",
            when(
                "tags",
                ValueKind::Text,
                FilterOp::OneOf(vec!["sale".into(), "NEW".into()]),
            ),
            vec![2, 3, 8],
        ),
        (
            "nested key",
            when("size/w", ValueKind::Integer, FilterOp::Equals("20".into())),
            vec![1, 8],
        ),
        (
            "key with a space and accents",
            when(
                "día hábil",
                ValueKind::Integer,
                FilterOp::Range(Range {
                    gte: Some("150".into()),
                    ..Range::default()
                }),
            ),
            vec![5],
        ),
        (
            "is empty",
            when("tags", ValueKind::Text, FilterOp::Empty),
            vec![4, 5, 6, 7, 9, 10],
        ),
    ];
    for (name, filter, expected) in cases {
        assert_eq!(
            found(&mut *session, &info, filter).await.unwrap(),
            expected,
            "{name}"
        );
    }
}

#[tokio::test]
#[ignore = "version matrix: needs qdrant-1.10 of the matrix profile"]
async fn qdrant_1_10_sorts_with_ties_and_counts_the_points_left_out() {
    let info = SERVER.collection(Which::Sort).await;
    let mut session = SERVER.connect().await;
    let rows = read_all(&mut *session, &info, &sorted("rank", false))
        .await
        .unwrap();
    let mut read = ids(&rows);
    assert_eq!(read.len(), 2_700);
    let ranks: Vec<u64> = read.iter().map(|id| id % 3).collect();
    assert!(ranks.windows(2).all(|pair| pair[0] <= pair[1]));
    read.sort_unstable();
    read.dedup();
    assert_eq!(read.len(), 2_700, "each point once");
    assert_eq!(
        session
            .left_out(&info, &sorted("rank", false))
            .await
            .unwrap(),
        300
    );
    assert_eq!(
        session
            .left_out(&info, &sorted("when", true))
            .await
            .unwrap(),
        2_000,
        "a datetime key needs a bound: `range: {{}}` finds none on 1.10"
    );
    let multi = read_all(&mut *session, &info, &sorted("multi", false))
        .await
        .unwrap();
    assert_eq!(ids(&multi), (1..=100).collect::<Vec<u64>>());
}

#[tokio::test]
#[ignore = "version matrix: needs qdrant-1.10 of the matrix profile"]
async fn qdrant_1_10_finds_similar_points_and_opens_one() {
    let info = SERVER.collection(Which::Vectors).await;
    let mut session = SERVER.connect().await;
    let query = PointQuery {
        similar: Some(Similar {
            to: PointId::Number(1),
            vector: Some("text".into()),
            limit: 5,
            exact: true,
        }),
        ..PointQuery::default()
    };
    let rows = read_all(&mut *session, &info, &query).await.unwrap();
    assert_eq!(rows.len(), 5);
    assert!(!ids(&rows).contains(&1));
    let to = |id: u64| PointQuery {
        similar: Some(Similar {
            to: PointId::Number(id),
            vector: Some("image".into()),
            limit: 5,
            exact: false,
        }),
        ..PointQuery::default()
    };
    assert_eq!(
        read_all(&mut *session, &info, &to(999_999)).await.err(),
        Some(Error::NoSuchPoint(PointId::Number(999_999)))
    );
    // This version panics on a point without the vector, and closes the connection unanswered.
    let unanswered = read_all(&mut *session, &info, &to(30)).await.err();
    assert!(
        matches!(unanswered, Some(Error::ConnectionLost { .. })),
        "{unanswered:?}"
    );
    let point = session
        .point(&info.name, &PointId::Number(2), true)
        .await
        .unwrap()
        .unwrap();
    let colbert = point
        .vectors
        .iter()
        .find(|vector| vector.name.as_deref() == Some("colbert"))
        .unwrap();
    assert!(matches!(&colbert.values, VectorValues::Multi(values) if values.len() == 2));
    let all = read_all(
        &mut *session,
        &SERVER.collection(Which::Points).await,
        &PointQuery::default(),
    )
    .await
    .unwrap();
    assert_eq!(all.len(), 50_000);
}

#[tokio::test]
#[ignore = "version matrix: needs qdrant-1.10 of the matrix profile"]
async fn qdrant_1_10_gets_no_distance_matrix_and_gives_payloads() {
    let info = SERVER.collection(Which::Clusters).await;
    let mut session = SERVER.connect().await;
    let query = MapQuery {
        collection: clusters::NAME.into(),
        vector: Some("dense".into()),
        points: 500,
        filter: None,
    };
    assert_eq!(
        session.neighbours(&info, &query, 15).await.err().unwrap(),
        Error::ServerTooOld {
            needs: "Qdrant 1.12".into()
        }
    );
    assert_eq!(session.missing_vector(&query).await.unwrap(), None);
    let payloads = session
        .payloads(
            clusters::NAME,
            &[PointId::Number(481), PointId::Number(99_999)],
            1_000,
        )
        .await
        .unwrap();
    assert_eq!(payloads, [r#"{"group":4,"n":481,"sub":"a"}"#, "{}"]);
}
