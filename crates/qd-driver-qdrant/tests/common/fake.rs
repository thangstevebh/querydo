//! An HTTP/1.1 server that answers as a handler says and records every request it reads, and
//! [`Data`], a collection it can answer for as Qdrant does. `apps/cli/tests/qdrant.rs` takes this
//! file too, to see what `qd` sends.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value as Json, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

#[derive(Debug, Clone)]
pub struct Seen {
    /// Counts connections from 0, in the order they came.
    pub connection: usize,
    /// Counts requests on the connection from 0.
    pub nth: usize,
    pub method: String,
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: String,
}

impl Seen {
    pub fn json(&self) -> Json {
        serde_json::from_str(&self.body).unwrap_or(Json::Null)
    }
}

pub enum Reply {
    Json(u16, String),
    /// Answers, then closes the connection, as Qdrant does after 5 s without a request.
    JsonThenClose(u16, String),
    /// These bytes instead of an answer, then the connection closes.
    Raw(Vec<u8>),
    /// Closes the connection without a byte of answer.
    Close,
    /// Never answers; waits for the client to close.
    Hang,
}

type Handler = dyn Fn(&Seen) -> Reply + Send + Sync;

pub struct Fake {
    pub port: u16,
    log: Arc<Mutex<Vec<Seen>>>,
    closed: Arc<AtomicUsize>,
}

impl Fake {
    pub async fn start(handler: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let closed = Arc::new(AtomicUsize::new(0));
        let handler: Arc<Handler> = Arc::new(handler);
        let (accept_log, accept_closed) = (log.clone(), closed.clone());
        tokio::spawn(async move {
            let mut connection = 0;
            while let Ok((stream, _)) = listener.accept().await {
                let (log, closed, handler) =
                    (accept_log.clone(), accept_closed.clone(), handler.clone());
                tokio::spawn(serve(stream, connection, handler, log, closed));
                connection += 1;
            }
        });
        Self { port, log, closed }
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.log.lock().unwrap().clone()
    }

    /// Connections the client closed while the server waited for its next request.
    pub fn closed_by_client(&self) -> usize {
        self.closed.load(Ordering::SeqCst)
    }

    pub fn url(&self) -> String {
        format!("qdrant://:k3y@127.0.0.1:{}", self.port)
    }
}

async fn serve(
    stream: TcpStream,
    connection: usize,
    handler: Arc<Handler>,
    log: Arc<Mutex<Vec<Seen>>>,
    closed: Arc<AtomicUsize>,
) {
    let mut reader = BufReader::new(stream);
    let mut nth = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
            closed.fetch_add(1, Ordering::SeqCst);
            return;
        }
        let mut parts = line.split_whitespace();
        let method = parts.next().unwrap_or("").to_owned();
        let path = parts.next().unwrap_or("").to_owned();
        let mut headers = HashMap::new();
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).await.unwrap_or(0) == 0 {
                return;
            }
            let header = header.trim_end();
            if header.is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':') {
                headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
            }
        }
        let length: usize = headers
            .get("content-length")
            .and_then(|length| length.parse().ok())
            .unwrap_or(0);
        let mut body = vec![0; length];
        if reader.read_exact(&mut body).await.is_err() {
            return;
        }
        let seen = Seen {
            connection,
            nth,
            method,
            path,
            headers,
            body: String::from_utf8_lossy(&body).into_owned(),
        };
        log.lock().unwrap().push(seen.clone());
        nth += 1;
        let stream = reader.get_mut();
        // A handler may wait for its test, and must not hold the other connections meanwhile.
        let handler = handler.clone();
        let Ok(reply) = tokio::task::spawn_blocking(move || handler(&seen)).await else {
            return;
        };
        match reply {
            Reply::Json(status, body) => {
                if stream.write_all(&answer(status, &body)).await.is_err() {
                    return;
                }
            }
            Reply::JsonThenClose(status, body) => {
                let _ = stream.write_all(&answer(status, &body)).await;
                let _ = stream.shutdown().await;
                return;
            }
            Reply::Raw(bytes) => {
                let _ = stream.write_all(&bytes).await;
                let _ = stream.shutdown().await;
                return;
            }
            Reply::Close => return,
            Reply::Hang => {
                let mut rest = Vec::new();
                let _ = reader.read_to_end(&mut rest).await;
                closed.fetch_add(1, Ordering::SeqCst);
                return;
            }
        }
    }
}

fn answer(status: u16, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

/// `{"result": …, "status": "ok"}`, as Qdrant wraps every answer.
pub fn ok(result: &str) -> Reply {
    Reply::Json(
        200,
        format!(r#"{{"result":{result},"status":"ok","time":0.0}}"#),
    )
}

pub fn refused(status: u16, error: &str) -> Reply {
    Reply::Json(
        status,
        format!(
            r#"{{"status":{{"error":{}}},"time":0.0}}"#,
            serde_json::to_string(error).unwrap()
        ),
    )
}

pub const VERSION: &str = r#"{"title":"qdrant - vector search engine","version":"1.20.4"}"#;

/// Points 1 to `count`; the even ones have `rank`, `id / 1000` of them.
pub struct Data {
    pub count: u64,
    pub rank: fn(u64) -> Option<u64>,
    pub padding: usize,
    pub max_limit: Option<usize>,
    /// As the collection's `config.params` has it.
    pub vectors: Json,
    /// Points a count with `has_vector` finds without the vector.
    pub missing: u64,
    /// More keys of every payload, and their indexes as `payload_schema` has them.
    pub more: Json,
    pub indexes: Json,
}

impl Data {
    pub fn new(count: u64) -> Self {
        Self {
            count,
            rank: |id| (id % 2 == 0).then_some(id / 1000),
            padding: 0,
            max_limit: None,
            vectors: json!({ "size": 2, "distance": "Cosine" }),
            missing: 0,
            more: json!({}),
            indexes: json!({}),
        }
    }

    fn point(&self, id: u64, extra: Json) -> Json {
        let mut payload = json!({ "n": id, "name": format!("p{id}") });
        if let Some(rank) = (self.rank)(id) {
            payload["rank"] = json!(rank);
        }
        if self.padding > 0 {
            payload["text"] = json!("x".repeat(self.padding));
        }
        merge(&mut payload, &self.more);
        let mut point = json!({ "id": id, "version": 1, "payload": payload });
        if let Json::Object(extra) = extra {
            point.as_object_mut().unwrap().extend(extra);
        }
        point
    }

    pub fn answer(&self, seen: &Seen) -> Reply {
        let body = seen.json();
        match (seen.method.as_str(), seen.path.as_str()) {
            ("GET", "/") => Reply::Json(200, VERSION.into()),
            ("GET", "/collections") => {
                ok(r#"{"collections":[{"name":"z"},{"name":"a b#"},{"name":"products"}]}"#)
            }
            ("GET", path) if path.contains("/points/") => {
                let id: u64 = path.rsplit('/').next().unwrap().parse().unwrap_or(0);
                if id == 0 || id > self.count {
                    refused(404, &format!("Not found: No point with id {id} found"))
                } else {
                    ok(&self.point(id, json!({ "vector": [0.5, 0.25] })).to_string())
                }
            }
            ("GET", _) => ok(&self.info()),
            ("POST", path) if path.ends_with("/points/count") => {
                let filter = body["filter"].to_string();
                let count = if filter.contains("has_vector") {
                    self.missing
                } else if filter.contains("range") {
                    (1..=self.count)
                        .filter(|id| (self.rank)(*id).is_some())
                        .count() as u64
                } else {
                    self.count
                };
                ok(&json!({ "count": count }).to_string())
            }
            ("POST", path) if path.ends_with("/points/query") => {
                let points: Vec<Json> = (2..=4)
                    .map(|id| {
                        let score = [0.9, 0.8, 0.7][id as usize - 2];
                        self.point(id, json!({ "score": score }))
                    })
                    .collect();
                ok(&json!({ "points": points }).to_string())
            }
            ("POST", path) if path.ends_with("/points/scroll") => self.scroll(&body),
            ("POST", path) if path.ends_with("/points/search/matrix/offsets") => self.matrix(&body),
            _ => refused(404, "no such path"),
        }
    }

    /// Points `count` down to 1, at most `sample`; point `i` near the `limit` after it in that
    /// order, sent farthest first: the driver puts each row nearest first.
    fn matrix(&self, body: &Json) -> Reply {
        let sample = body["sample"].as_u64().unwrap().min(self.count) as usize;
        let limit = (body["limit"].as_u64().unwrap() as usize).min(sample.saturating_sub(1));
        let ids: Vec<u64> = (0..sample as u64).map(|i| self.count - i).collect();
        let (mut rows, mut columns, mut scores) = (vec![], vec![], vec![]);
        for row in 0..sample {
            for step in (1..=limit).rev() {
                rows.push(row);
                columns.push((row + step) % sample);
                scores.push(1.0 - step as f64 / 100.0);
            }
        }
        ok(&json!({
            "offsets_row": rows,
            "offsets_col": columns,
            "scores": scores,
            "ids": ids
        })
        .to_string())
    }

    fn info(&self) -> String {
        let strict = match self.max_limit {
            Some(most) => json!({ "enabled": true, "max_query_limit": most }),
            None => json!({ "enabled": false }),
        };
        let mut schema = json!({ "rank": { "data_type": "integer", "points": self.count / 2 } });
        merge(&mut schema, &self.indexes);
        json!({
            "points_count": self.count,
            "config": {
                "params": { "vectors": self.vectors },
                "strict_mode_config": strict
            },
            "payload_schema": schema
        })
        .to_string()
    }

    /// In id order from `offset`, or by `rank` from `start_from` without the ids the filter
    /// leaves out, as Qdrant does.
    fn scroll(&self, body: &Json) -> Reply {
        let limit = body["limit"].as_u64().unwrap() as usize;
        if let Some(order) = body.get("order_by") {
            let skipped = skipped_ids(&body["filter"]);
            let descending = order["direction"] == "desc";
            let from = order.get("start_from").and_then(Json::as_u64);
            let mut ranked: Vec<(u64, u64)> = (1..=self.count)
                .filter_map(|id| (self.rank)(id).map(|rank| (rank, id)))
                .filter(|(rank, id)| {
                    !skipped.contains(id)
                        && from.is_none_or(|from| {
                            if descending {
                                *rank <= from
                            } else {
                                *rank >= from
                            }
                        })
                })
                .collect();
            ranked.sort();
            if descending {
                ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            }
            let points: Vec<Json> = ranked
                .into_iter()
                .take(limit)
                .map(|(rank, id)| self.point(id, json!({ "order_value": rank })))
                .collect();
            return ok(&json!({ "points": points, "next_page_offset": null }).to_string());
        }
        if let Some(wanted) = body["filter"]["must"][0]["has_id"].as_array() {
            let points: Vec<Json> = wanted
                .iter()
                .filter_map(Json::as_u64)
                .filter(|id| (1..=self.count).contains(id))
                .take(limit)
                .map(|id| self.point(id, json!({})))
                .collect();
            return ok(&json!({ "points": points, "next_page_offset": null }).to_string());
        }
        let from = body.get("offset").and_then(Json::as_u64).unwrap_or(1);
        let ids: Vec<u64> = (from..=self.count).take(limit).collect();
        let next = ids
            .last()
            .map(|last| last + 1)
            .filter(|next| *next <= self.count);
        let vector = match body["with_vector"] == true {
            true => json!({ "vector": [0.5, 0.25] }),
            false => json!({}),
        };
        let points: Vec<Json> = ids
            .iter()
            .map(|id| self.point(*id, vector.clone()))
            .collect();
        ok(&json!({ "points": points, "next_page_offset": next }).to_string())
    }
}

fn merge(into: &mut Json, more: &Json) {
    if let (Json::Object(into), Json::Object(more)) = (into, more) {
        into.extend(more.clone());
    }
}

pub fn skipped_ids(filter: &Json) -> HashSet<u64> {
    let mut found = HashSet::new();
    fn walk(value: &Json, negated: bool, found: &mut HashSet<u64>) {
        match value {
            Json::Object(map) => {
                for (key, inner) in map {
                    if key == "has_id" && negated {
                        found.extend(inner.as_array().unwrap().iter().filter_map(Json::as_u64));
                    } else {
                        walk(inner, negated || key == "must_not", found);
                    }
                }
            }
            Json::Array(list) => list.iter().for_each(|inner| walk(inner, negated, found)),
            _ => {}
        }
    }
    walk(filter, false, &mut found);
    found
}

/// Every request is one of the eight reads, and the body of a `POST` holds only its fields.
pub fn assert_only_reads(seen: &[Seen]) {
    let segment = |text: &str| {
        !text.is_empty()
            && text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~%".contains(&b))
    };
    for request in seen {
        let parts: Vec<&str> = request.path.split('/').collect();
        let fields: &[&str] = match (request.method.as_str(), parts.as_slice()) {
            ("GET", ["", ""]) | ("GET", ["", "collections"]) => &[],
            ("GET", ["", "collections", name]) if segment(name) => &[],
            ("GET", ["", "collections", name, "points", id]) if segment(name) && segment(id) => &[],
            ("POST", ["", "collections", name, "points", "scroll"]) if segment(name) => &[
                "limit",
                "offset",
                "filter",
                "with_payload",
                "with_vector",
                "order_by",
            ],
            ("POST", ["", "collections", name, "points", "count"]) if segment(name) => {
                &["filter", "exact"]
            }
            ("POST", ["", "collections", name, "points", "query"]) if segment(name) => &[
                "query",
                "using",
                "limit",
                "filter",
                "params",
                "with_payload",
                "with_vector",
            ],
            (
                "POST",
                [
                    "",
                    "collections",
                    name,
                    "points",
                    "search",
                    "matrix",
                    "offsets",
                ],
            ) if segment(name) => &["sample", "limit", "filter", "using"],
            _ => panic!(
                "not one of the eight reads: {} {}",
                request.method, request.path
            ),
        };
        if request.method == "GET" {
            assert!(request.body.is_empty(), "{request:?}");
            continue;
        }
        let body = request.json();
        let keys: Vec<&String> = body.as_object().expect("an object").keys().collect();
        for key in keys {
            assert!(fields.contains(&key.as_str()), "`{key}` in {request:?}");
        }
    }
}

pub async fn fake(data: Data) -> Fake {
    Fake::start(move |seen| data.answer(seen)).await
}
