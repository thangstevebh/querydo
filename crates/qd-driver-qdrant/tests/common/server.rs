//! The Qdrant servers of `docker/compose.yml`, and the collections the tests read. Only the setup
//! writes, with its own HTTP client: the driver cannot.

use std::env;

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use qd_core::{
    CollectionInfo, ConnectionConfig, PointFilter, PointQuery, Result, Row, TlsMode, Value,
};
use qd_driver::{PointDriver, PointSession};
use qd_driver_qdrant::QdrantDriver;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value as Json, json};
use tokio::net::TcpStream;
use tokio::sync::OnceCell;

use super::clusters;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Server {
    /// TLS with the test CA, keys `qd_test` and `qd_test_read`.
    Qdrant120,
    /// Version matrix: plain HTTP, off unless started with `--profile matrix`.
    Qdrant110,
}

impl Server {
    pub fn url(self) -> String {
        match self {
            Self::Qdrant120 => env::var("QD_TEST_QDRANT_URL").unwrap_or_else(|_| {
                let ca = qd_driver::tls::testing::cert("ca.pem");
                format!(
                    "qdrant://:qd_test@localhost:56333?sslmode=verify-full&sslrootcert={}",
                    percent(&ca.to_string_lossy())
                )
            }),
            Self::Qdrant110 => env::var("QD_TEST_QDRANT_110_URL")
                .unwrap_or_else(|_| "qdrant://:qd_test@localhost:56310".into()),
        }
    }

    pub fn settings(self) -> (ConnectionConfig, Option<SecretString>) {
        ConnectionConfig::from_url(&self.url()).expect("a test URL")
    }

    pub async fn connect(self) -> Box<dyn PointSession> {
        let (config, secret) = self.settings();
        QdrantDriver
            .connect(&config, secret.as_ref())
            .await
            .unwrap_or_else(|error| panic!("{self:?}: {error}; start it with docker compose"))
    }

    /// A request of the setup, which writes.
    pub async fn admin(self, method: &str, path: &str, body: Option<Json>) -> (u16, Json) {
        let (config, secret) = self.settings();
        let host = config.host.clone().unwrap_or_else(|| "localhost".into());
        let port = config.port.unwrap_or(6333);
        let tcp = TcpStream::connect((host.as_str(), port)).await.unwrap();
        let mut request = hyper::Request::builder()
            .method(method)
            .uri(path)
            .header("host", format!("{host}:{port}"))
            .header("content-type", "application/json");
        if let Some(key) = &secret {
            request = request.header("api-key", key.expose_secret());
        }
        let body = body.map(|body| body.to_string()).unwrap_or_default();
        let request = request.body(Full::new(Bytes::from(body))).unwrap();
        let response = if config.tls.mode() == TlsMode::Disable {
            let io = hyper_util::rt::TokioIo::new(tcp);
            let (mut sender, connection) = hyper::client::conn::http1::handshake(io).await.unwrap();
            tokio::spawn(connection);
            sender.send_request(request).await.unwrap()
        } else {
            let client = qd_driver::tls::client_config(&config.tls).unwrap().unwrap();
            let name = qd_driver::tls::server_name(&config).unwrap();
            let tls = tokio_rustls::TlsConnector::from(client)
                .connect(name, tcp)
                .await
                .unwrap();
            let io = hyper_util::rt::TokioIo::new(tls);
            let (mut sender, connection) = hyper::client::conn::http1::handshake(io).await.unwrap();
            tokio::spawn(connection);
            sender.send_request(request).await.unwrap()
        };
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes)
                .unwrap_or(Json::String(String::from_utf8_lossy(&bytes).into_owned())),
        )
    }

    async fn ok(self, method: &str, path: &str, body: Json) {
        let (status, answer) = self.admin(method, path, Some(body)).await;
        assert!(status < 300, "{method} {path}: {status} {answer}");
    }

    /// Makes `collection` again unless it already holds `points` with point 1 marked `setup`.
    async fn ensure(self, collection: &Collection) {
        let path = format!("/collections/{}", segment(collection.name));
        let (status, info) = self.admin("GET", &path, None).await;
        if status == 200 && info["result"]["points_count"] == json!(collection.points.len()) {
            let (_, one) = self.admin("GET", &format!("{path}/points/1"), None).await;
            if one["result"]["payload"]["setup"] == collection.setup {
                return;
            }
        }
        self.admin("DELETE", &path, None).await;
        let mut create = json!({ "vectors": collection.vectors });
        if let Some(sparse) = &collection.sparse {
            create["sparse_vectors"] = sparse.clone();
        }
        if let Some(most) = collection.max_limit {
            create["strict_mode_config"] = json!({ "enabled": true, "max_query_limit": most });
        }
        self.ok("PUT", &path, create).await;
        for (key, kind) in collection.indexes {
            let index = json!({ "field_name": key, "field_schema": kind });
            self.ok("PUT", &format!("{path}/index?wait=true"), index)
                .await;
        }
        for batch in collection.points.chunks(2_000) {
            let points = json!({ "points": batch });
            self.ok("PUT", &format!("{path}/points?wait=true"), points)
                .await;
        }
    }

    /// The collection, made once per test run.
    pub async fn collection(self, which: Which) -> CollectionInfo {
        static MADE: [[OnceCell<()>; 9]; 2] = [const { [const { OnceCell::const_new() }; 9] }; 2];
        let collection = which.collection();
        MADE[self as usize][which as usize]
            .get_or_init(|| self.ensure(&collection))
            .await;
        let mut session = self.connect().await;
        session.collection(collection.name).await.unwrap()
    }
}

/// Bumped when the data of a collection changes, so the next run makes it again.
const SETUP: u32 = 2;

fn percent(path: &str) -> String {
    path.replace('%', "%25").replace(' ', "%20")
}

fn segment(name: &str) -> String {
    percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC).to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    /// 50,000 points; point 1's price has every digit of an f64.
    Points = 0,
    /// Ten points made for the filter operations.
    Filter,
    /// 3,000 points: `rank` with three values, ties of 900; 150 without it, 150 with text.
    Sort,
    /// 51,000 points with one `rank`.
    Ties,
    /// 120 points, at most 50 a request.
    Strict,
    /// Four named vectors of the three kinds.
    Vectors,
    /// A name with a space, `#`, `%` and accents.
    Odd,
    /// Five groups that a map should place apart.
    Clusters,
}

struct Collection {
    name: &'static str,
    /// What point 1 holds as `setup` once this setup made the collection.
    setup: Json,
    vectors: Json,
    sparse: Option<Json>,
    max_limit: Option<usize>,
    indexes: &'static [(&'static str, &'static str)],
    points: Vec<Json>,
}

fn point(id: u64, vector: Json, mut payload: Json) -> Json {
    if id == 1 {
        payload["setup"] = json!(SETUP);
    }
    json!({ "id": id, "vector": vector, "payload": payload })
}

fn small(name: &'static str, count: u64, payload: impl Fn(u64) -> Json) -> Collection {
    Collection {
        name,
        setup: json!(SETUP),
        vectors: json!({ "size": 4, "distance": "Cosine" }),
        sparse: None,
        max_limit: None,
        indexes: &[],
        points: (1..=count)
            .map(|id| {
                let id_f = id as f64;
                point(id, json!([1.0, id_f % 7.0, id_f % 11.0, 0.5]), payload(id))
            })
            .collect(),
    }
}

impl Which {
    fn collection(self) -> Collection {
        match self {
            Self::Points => Collection {
                indexes: &[("country", "keyword"), ("price", "float")],
                ..small("qd_test_points", 50_000, |id| {
                    let price = if id == 1 {
                        json!(907.3038322028689)
                    } else {
                        json!((id * 37 % 100_000) as f64 / 100.0)
                    };
                    let country = ["VN", "JP", "US", "FR", "DE"][id as usize % 5];
                    json!({
                        "country": country,
                        "name": format!("Žlutý kůň {id}"),
                        "price": price,
                        "qty": id % 1_000,
                    })
                })
            },
            Self::Filter => Collection {
                indexes: &[
                    ("country", "keyword"),
                    ("price", "float"),
                    ("qty", "integer"),
                    ("created", "datetime"),
                ],
                ..small("qd_test_filter", 10, filter_payload)
            },
            Self::Sort => Collection {
                indexes: &[
                    ("rank", "integer"),
                    ("multi", "integer"),
                    ("when", "datetime"),
                ],
                ..small("qd_test_sort", 3_000, |id| {
                    let mut payload = json!({ "n": id });
                    match id {
                        ..=2_700 => payload["rank"] = json!(id % 3),
                        2_701..=2_850 => {}
                        _ => payload["rank"] = json!("x"),
                    }
                    if id <= 100 {
                        payload["multi"] = json!([id + 2_000, id, id + 1_000]);
                    }
                    if id <= 1_000 {
                        payload["when"] = json!(format!("2026-06-0{}T10:00:00Z", 1 + id % 3));
                    }
                    payload
                })
            },
            Self::Ties => Collection {
                indexes: &[("rank", "integer")],
                ..small("qd_test_ties", 51_000, |_| json!({ "rank": 1 }))
            },
            Self::Strict => Collection {
                max_limit: Some(50),
                ..small("qd_test_strict", 120, |id| json!({ "n": id }))
            },
            Self::Vectors => Collection {
                name: "qd_test_vectors",
                setup: json!(SETUP),
                vectors: json!({
                    "text": { "size": 4, "distance": "Dot" },
                    "image": { "size": 3, "distance": "Euclid" },
                    "colbert": {
                        "size": 2,
                        "distance": "Cosine",
                        "multivector_config": { "comparator": "max_sim" }
                    }
                }),
                sparse: Some(json!({ "words": {} })),
                max_limit: None,
                indexes: &[],
                points: (1..=30)
                    .map(|id| {
                        let id_f = id as f64;
                        let mut vector = json!({
                            "text": [1.0, id_f, 0.5, id_f % 3.0],
                            "colbert": [[1.0, id_f], [id_f, 1.0]],
                            "words": { "indices": [7, 20 + id], "values": [1.5, 0.5] }
                        });
                        if id != 30 {
                            vector["image"] = json!([id_f, 1.0, 2.0]);
                        }
                        point(id, vector, json!({ "n": id }))
                    })
                    .collect(),
            },
            Self::Odd => small("qd_test_žlutý kůň #1 50%", 3, |id| json!({ "n": id })),
            Self::Clusters => Collection {
                name: clusters::NAME,
                setup: json!(clusters::SETUP),
                vectors: serde_json::from_str(clusters::VECTORS).unwrap(),
                sparse: None,
                max_limit: None,
                indexes: clusters::INDEXES,
                points: (1..=clusters::POINTS)
                    .map(|id| serde_json::from_str(&clusters::point(id)).unwrap())
                    .collect(),
            },
        }
    }
}

fn filter_payload(id: u64) -> Json {
    match id {
        1 => json!({
            "country": "VN", "price": 500.0, "qty": 5, "created": "2026-06-01T00:00:00Z",
            "tags": ["new"], "size": { "w": 20, "h": 40 }, "words": "Red apple",
            "día hábil": 100, "a.b": true
        }),
        2 => json!({
            "country": "VN", "price": 499.99, "qty": 3, "created": "2026-06-15T12:30:00Z",
            "tags": ["new", "sale"], "words": "Green Apple pie"
        }),
        3 => json!({
            "country": "JP", "price": 907.3038322028689, "qty": 10,
            "created": "2026-06-30T23:59:00Z", "tags": ["sale"], "size": { "w": 30, "h": 10 },
            "words": "pineapple"
        }),
        4 => json!({
            "country": "US", "price": 1000, "qty": 0, "created": "2026-07-01T00:00:00Z",
            "tags": [], "words": "apple"
        }),
        5 => json!({
            "country": "FR", "price": 12.5, "created": "2026-05-31T23:59:59Z", "día hábil": 200
        }),
        6 => json!({ "country": null, "price": 5, "qty": 5 }),
        7 => json!({}),
        8 => json!({
            "country": "vn", "qty": 7, "tags": ["NEW"], "size": { "w": 20, "h": 10 },
            "words": "APPLE Red"
        }),
        9 => json!({ "country": "VN", "price": "500", "qty": 5 }),
        _ => json!({
            "country": "DE", "price": 700, "qty": 12, "created": "2026-06-10T08:00:00+07:00",
            "a.b": false
        }),
    }
}

pub async fn read_all(
    session: &mut dyn PointSession,
    info: &CollectionInfo,
    query: &PointQuery,
) -> Result<Vec<Row>> {
    let mut execution = session.read(info, query).await?;
    let mut rows = Vec::new();
    loop {
        let batch = execution.next_batch(500).await?;
        if batch.is_empty() {
            return Ok(rows);
        }
        rows.extend(batch);
    }
}

pub fn ids(rows: &[Row]) -> Vec<u64> {
    rows.iter()
        .map(|row| match &row[0] {
            Value::UInt(id) => *id,
            other => panic!("an id: {other:?}"),
        })
        .collect()
}

/// The ids `filter` finds, sorted, after checking that a count finds as many.
pub async fn found(
    session: &mut dyn PointSession,
    info: &CollectionInfo,
    filter: PointFilter,
) -> Result<Vec<u64>> {
    let query = PointQuery {
        filter: Some(filter.clone()),
        ..PointQuery::default()
    };
    let mut found = ids(&read_all(session, info, &query).await?);
    found.sort_unstable();
    let counted = session.count(&info.name, Some(&filter)).await?;
    assert_eq!(counted, found.len() as u64, "count and read agree");
    Ok(found)
}
