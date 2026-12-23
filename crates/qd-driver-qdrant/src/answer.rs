//! What the server answers, read: the collection list, a collection, one point, an error.

use qd_core::{
    CollectionInfo, ConnectErrorKind, DbError, Error, IndexKind, Neighbours, PayloadIndex, Point,
    PointId, PointVector, Result, Similar, VectorInfo, VectorValues,
};
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::http::Answer;
use crate::json::{Entries, Kind};

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(borrow)]
    result: &'a RawValue,
}

/// The `result` of a successful answer; anything else as the error it is.
pub(crate) fn result<'a>(answer: &'a Answer, keyed: bool) -> Result<&'a RawValue> {
    if !answer.status.is_success() {
        return Err(refused(answer, keyed));
    }
    let envelope: Envelope<'a> = parse(answer.text()?)?;
    Ok(envelope.result)
}

pub(crate) fn parse<'a, T: Deserialize<'a>>(text: &'a str) -> Result<T> {
    serde_json::from_str(text).map_err(|err| Error::ConnectionLost {
        message: format!("the server's answer cannot be read: {err}"),
    })
}

/// 401 is about the key: the message says whether one was sent. Anything else keeps the server's
/// words.
pub(crate) fn refused(answer: &Answer, keyed: bool) -> Error {
    let status = answer.status;
    if status.as_u16() == 401 {
        return Error::Connect {
            kind: ConnectErrorKind::Auth,
            message: if keyed {
                "Qdrant did not accept the API key"
            } else {
                "this server needs an API key"
            }
            .into(),
        };
    }
    let message = if status.is_redirection() {
        format!("the server answered with a redirect ({status}), which querydo does not follow")
    } else {
        server_words(answer).unwrap_or_else(|| status.to_string())
    };
    Error::Database(DbError {
        code: Some(status.as_u16().to_string()),
        message,
        detail: None,
        hint: None,
        position: None,
    })
}

/// Points like one asked for: the server answers 404 for a collection, a point and a vector it
/// does not have, and only its sentence tells them apart.
pub(crate) fn not_similar(error: Error, asked: &Similar) -> Error {
    let Error::Database(said) = &error else {
        return error;
    };
    if said.code.as_deref() != Some("404") {
        return error;
    }
    if said.message.contains("Vector with name") {
        return Error::NoSuchVector {
            point: asked.to.clone(),
            vector: asked.vector.clone(),
        };
    }
    if said.message.contains("No point with id") {
        return Error::NoSuchPoint(asked.to.clone());
    }
    error
}

fn server_words(answer: &Answer) -> Option<String> {
    #[derive(Deserialize)]
    struct Status {
        error: String,
    }
    #[derive(Deserialize)]
    struct Failed {
        status: Status,
    }
    let text = String::from_utf8_lossy(&answer.body);
    if let Ok(failed) = serde_json::from_str::<Failed>(&text) {
        return Some(failed.status.error);
    }
    let text = text.trim();
    (!text.is_empty()).then(|| text.chars().take(1000).collect())
}

/// The version of `GET /`, which every Qdrant answers, with a key or without.
pub(crate) fn version(answer: &Answer) -> Result<Option<String>> {
    #[derive(Deserialize)]
    struct Root {
        version: Option<String>,
    }
    if !answer.status.is_success() {
        return Ok(None);
    }
    Ok(serde_json::from_str::<Root>(answer.text()?)
        .ok()
        .and_then(|root| root.version))
}

pub(crate) fn collections(result: &RawValue) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    struct Named {
        name: String,
    }
    #[derive(Deserialize)]
    struct List {
        collections: Vec<Named>,
    }
    let list: List = parse(result.get())?;
    let mut names: Vec<String> = list.collections.into_iter().map(|c| c.name).collect();
    names.sort();
    Ok(names)
}

pub(crate) fn collection(name: &str, result: &RawValue) -> Result<CollectionInfo> {
    #[derive(Deserialize)]
    struct Info<'a> {
        points_count: Option<u64>,
        status: Option<String>,
        created_at: Option<String>,
        #[serde(borrow)]
        config: Config<'a>,
        #[serde(borrow, default)]
        payload_schema: Entries<'a>,
    }
    #[derive(Deserialize)]
    struct Config<'a> {
        #[serde(borrow)]
        params: Params<'a>,
        strict_mode_config: Option<Strict>,
    }
    #[derive(Deserialize)]
    struct Params<'a> {
        #[serde(borrow)]
        vectors: Option<&'a RawValue>,
        #[serde(borrow, default)]
        sparse_vectors: Option<Entries<'a>>,
    }
    #[derive(Deserialize)]
    struct Strict {
        enabled: Option<bool>,
        max_query_limit: Option<usize>,
    }
    #[derive(Deserialize)]
    struct Schema {
        data_type: String,
        points: Option<u64>,
    }
    let info: Info<'_> = parse(result.get())?;
    let mut vectors = Vec::new();
    if let Some(raw) = info.config.params.vectors {
        let entries: Entries<'_> = parse(raw.get())?;
        let unnamed = entries
            .get("size")
            .is_some_and(|size| Kind::of(size) == Kind::Integer);
        if unnamed {
            vectors.push(dense(None, raw)?);
        } else {
            for (name, raw) in entries.0 {
                vectors.push(dense(Some(name), raw)?);
            }
        }
    }
    for (name, _) in info.config.params.sparse_vectors.unwrap_or_default().0 {
        vectors.push(VectorInfo {
            name: Some(name),
            size: None,
            distance: None,
            multi: false,
            sparse: true,
        });
    }
    let mut indexes = Vec::new();
    for (key, raw) in info.payload_schema.0 {
        let schema: Schema = parse(raw.get())?;
        indexes.push(PayloadIndex {
            key,
            kind: IndexKind::from_name(&schema.data_type),
            points: schema.points,
        });
    }
    let max_limit = info
        .config
        .strict_mode_config
        .filter(|strict| strict.enabled == Some(true))
        .and_then(|strict| strict.max_query_limit);
    Ok(CollectionInfo {
        name: name.to_owned(),
        points: info.points_count,
        status: info.status,
        created: info.created_at,
        vectors,
        indexes,
        max_limit,
        json: result.get().to_owned(),
    })
}

fn dense(name: Option<String>, raw: &RawValue) -> Result<VectorInfo> {
    #[derive(Deserialize)]
    struct Params<'a> {
        size: Option<u64>,
        distance: Option<String>,
        #[serde(borrow)]
        multivector_config: Option<&'a RawValue>,
    }
    let params: Params<'_> = parse(raw.get())?;
    Ok(VectorInfo {
        name,
        size: params.size,
        distance: params.distance,
        multi: params
            .multivector_config
            .is_some_and(|config| Kind::of(config) != Kind::Null),
        sparse: false,
    })
}

/// A number or a UUID in quotes, as the server writes an id.
pub(crate) fn point_id(raw: &RawValue) -> Result<PointId> {
    let text = raw.get();
    serde_json::from_str::<String>(text)
        .ok()
        .and_then(|uuid| PointId::parse(&uuid))
        .or_else(|| PointId::parse(text))
        .ok_or_else(|| Error::ConnectionLost {
            message: format!("the server sent the id {text}"),
        })
}

/// The `offsets` form of the distance matrix, checked: every entry names a point of `ids`.
/// Each row comes out nearest first, whatever order the entries came in.
pub(crate) fn neighbours(result: &RawValue, higher_is_nearer: bool) -> Result<Neighbours> {
    #[derive(Deserialize)]
    struct Offsets<'a> {
        #[serde(borrow)]
        ids: Vec<&'a RawValue>,
        offsets_row: Vec<u32>,
        offsets_col: Vec<u32>,
        scores: Vec<f32>,
    }
    let found: Offsets<'_> = parse(result.get())?;
    let ids = found
        .ids
        .into_iter()
        .map(point_id)
        .collect::<Result<Vec<_>>>()?;
    let entries = found.scores.len();
    let names_a_point = |index: &u32| (*index as usize) < ids.len();
    if found.offsets_row.len() != entries
        || found.offsets_col.len() != entries
        || !found.offsets_row.iter().all(names_a_point)
        || !found.offsets_col.iter().all(names_a_point)
    {
        return Err(Error::ConnectionLost {
            message: "the server's distance matrix does not hold together".into(),
        });
    }
    let mut order: Vec<usize> = (0..entries).collect();
    let distance = |e: usize| {
        if higher_is_nearer {
            -found.scores[e]
        } else {
            found.scores[e]
        }
    };
    order.sort_by(|&a, &b| {
        found.offsets_row[a]
            .cmp(&found.offsets_row[b])
            .then(distance(a).total_cmp(&distance(b)))
    });
    Ok(Neighbours {
        ids,
        rows: order.iter().map(|&e| found.offsets_row[e]).collect(),
        columns: order.iter().map(|&e| found.offsets_col[e]).collect(),
        scores: order.iter().map(|&e| found.scores[e]).collect(),
        higher_is_nearer,
    })
}

/// Each point's id and its payload as written; `{}` when it has none.
pub(crate) fn payloads(result: &RawValue) -> Result<Vec<(PointId, String)>> {
    #[derive(Deserialize)]
    struct Bare<'a> {
        #[serde(borrow)]
        id: &'a RawValue,
        #[serde(borrow, default)]
        payload: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    struct Page<'a> {
        #[serde(borrow)]
        points: Vec<Bare<'a>>,
    }
    let page: Page<'_> = parse(result.get())?;
    page.points
        .into_iter()
        .map(|bare| {
            let payload = match bare.payload {
                Some(raw) if Kind::of(raw) == Kind::Object => raw.get().to_owned(),
                _ => "{}".to_owned(),
            };
            Ok((point_id(bare.id)?, payload))
        })
        .collect()
}

pub(crate) fn point(result: &RawValue) -> Result<Point> {
    #[derive(Deserialize)]
    struct Found<'a> {
        #[serde(borrow)]
        id: &'a RawValue,
        #[serde(borrow)]
        payload: Option<&'a RawValue>,
        #[serde(borrow)]
        vector: Option<&'a RawValue>,
    }
    let found: Found<'_> = parse(result.get())?;
    let id = point_id(found.id)?;
    let (payload, keys) = match found.payload {
        Some(raw) if Kind::of(raw) == Kind::Object => {
            let entries: Entries<'_> = parse(raw.get())?;
            (raw.get().to_owned(), entries.0.len())
        }
        _ => ("{}".to_owned(), 0),
    };
    let mut vectors = Vec::new();
    match found.vector {
        Some(raw) if Kind::of(raw) == Kind::Array => vectors.push(PointVector {
            name: None,
            values: values(raw)?,
        }),
        Some(raw) if Kind::of(raw) == Kind::Object => {
            let entries: Entries<'_> = parse(raw.get())?;
            for (name, raw) in entries.0 {
                vectors.push(PointVector {
                    name: Some(name),
                    values: values(raw)?,
                });
            }
        }
        _ => {}
    }
    Ok(Point {
        id,
        payload,
        keys,
        vectors,
    })
}

fn values(raw: &RawValue) -> Result<VectorValues> {
    let numbers = |raw: &RawValue| -> Result<Vec<String>> {
        let list: Vec<&RawValue> = parse(raw.get())?;
        Ok(list.iter().map(|n| n.get().trim().to_owned()).collect())
    };
    if Kind::of(raw) == Kind::Object {
        #[derive(Deserialize)]
        struct Sparse<'a> {
            indices: Vec<u32>,
            #[serde(borrow)]
            values: &'a RawValue,
        }
        let sparse: Sparse<'_> = parse(raw.get())?;
        return Ok(VectorValues::Sparse {
            indices: sparse.indices,
            values: numbers(sparse.values)?,
        });
    }
    let list: Vec<&RawValue> = parse(raw.get())?;
    if list
        .first()
        .is_some_and(|first| Kind::of(first) == Kind::Array)
    {
        return Ok(VectorValues::Multi(
            list.into_iter().map(numbers).collect::<Result<_>>()?,
        ));
    }
    Ok(VectorValues::Dense(
        list.iter().map(|n| n.get().trim().to_owned()).collect(),
    ))
}

#[cfg(test)]
mod tests {
    use hyper::StatusCode;
    use hyper::body::Bytes;

    use super::*;

    fn answer(status: u16, body: &str) -> Answer {
        Answer {
            status: StatusCode::from_u16(status).unwrap(),
            body: Bytes::copy_from_slice(body.as_bytes()),
        }
    }

    fn raw(text: &str) -> Box<RawValue> {
        RawValue::from_string(text.to_owned()).unwrap()
    }

    #[test]
    fn a_collection_with_every_kind_of_vector() {
        let text = r#"{"status":"green","points_count":4,"config":{"params":{"vectors":{"text":{"size":4,"distance":"Dot"},"colbert":{"size":2,"distance":"Cosine","multivector_config":{"comparator":"max_sim"}},"size":{"size":3,"distance":"Euclid"}},"sparse_vectors":{"words":{}}},"strict_mode_config":{"enabled":true,"max_query_limit":100}},"payload_schema":{"price":{"data_type":"float","points":4},"body":{"data_type":"text","params":{"type":"text"},"points":0}},"created_at":"2026-12-20T16:28:03.120Z"}"#;
        let info = collection("articles", &raw(text)).unwrap();
        assert_eq!(info.points, Some(4));
        assert_eq!(info.status.as_deref(), Some("green"));
        assert_eq!(info.created.as_deref(), Some("2026-12-20T16:28:03.120Z"));
        assert_eq!(info.max_limit, Some(100));
        let vectors: Vec<_> = info
            .vectors
            .iter()
            .map(|v| {
                (
                    v.name.as_deref(),
                    v.size,
                    v.distance.as_deref(),
                    v.multi,
                    v.sparse,
                )
            })
            .collect();
        assert_eq!(
            vectors,
            [
                (Some("text"), Some(4), Some("Dot"), false, false),
                (Some("colbert"), Some(2), Some("Cosine"), true, false),
                (Some("size"), Some(3), Some("Euclid"), false, false),
                (Some("words"), None, None, false, true),
            ]
        );
        assert_eq!(info.index("price").unwrap().kind, IndexKind::Float);
        assert_eq!(info.index("price").unwrap().points, Some(4));
        assert_eq!(info.index("body").unwrap().points, Some(0));
        assert_eq!(info.index("body").unwrap().kind, IndexKind::Text);
        assert_eq!(info.json, text);
    }

    #[test]
    fn one_unnamed_vector_and_no_strict_mode() {
        let text = r#"{"points_count":null,"config":{"params":{"vectors":{"size":128,"distance":"Cosine"}},"strict_mode_config":{"enabled":false,"max_query_limit":5}},"payload_schema":{}}"#;
        let info = collection("products", &raw(text)).unwrap();
        assert_eq!(info.points, None);
        assert_eq!(info.max_limit, None);
        assert_eq!(info.vectors[0].name, None);
        assert_eq!(info.vectors[0].size, Some(128));
        let old = r#"{"points_count":7,"config":{"params":{"vectors":{"size":4,"distance":"Dot"}}},"payload_schema":{"at":{"data_type":"datetime"}}}"#;
        let old = collection("x", &raw(old)).unwrap();
        assert_eq!(old.max_limit, None);
        assert_eq!(
            (old.status.as_deref(), old.created.as_deref()),
            (None, None)
        );
        assert_eq!(old.index("at").unwrap().points, None);
    }

    #[test]
    fn a_404_for_similar_points_is_the_vector_the_point_or_the_collection() {
        let asked = Similar {
            to: PointId::Number(30),
            vector: Some("image".into()),
            limit: 20,
            exact: false,
        };
        let said = |status, words: &str| {
            let words = words.replace('"', "\\\"");
            let body = format!(r#"{{"status":{{"error":"{words}"}},"time":0.1}}"#);
            not_similar(refused(&answer(status, &body), true), &asked)
        };
        assert_eq!(
            said(
                404,
                r#"Not found: Vector with name "image" for point not found"#
            ),
            Error::NoSuchVector {
                point: PointId::Number(30),
                vector: Some("image".into())
            }
        );
        assert_eq!(
            said(404, "Not found: No point with id 30 found"),
            Error::NoSuchPoint(PointId::Number(30))
        );
        for (status, words) in [
            (404, "Not found: Collection `articles` doesn't exist!"),
            (400, "Wrong input: Vector with name is wrong"),
        ] {
            let error = said(status, words);
            assert!(
                matches!(&error, Error::Database(db) if db.message == words),
                "{error:?}"
            );
        }
    }

    #[test]
    fn a_point_keeps_its_payload_and_numbers_as_written() {
        let text = r#"{"id":7,"payload":{"price":3.5,"name":"n7","tags":["a"],"rank":7},"vector":{"colbert":[[0.94868326,0.31622776],[0.06651901,0.99778515]],"text":[0.15075567,0.75377834,0.452267,0.452267],"words":{"indices":[7,20],"values":[1.5,0.5]}}}"#;
        let found = point(&raw(text)).unwrap();
        assert_eq!(found.id, PointId::Number(7));
        assert_eq!(found.keys, 4);
        assert_eq!(
            found.payload,
            r#"{"price":3.5,"name":"n7","tags":["a"],"rank":7}"#
        );
        assert_eq!(
            found.vectors[0].values,
            VectorValues::Multi(vec![
                vec!["0.94868326".into(), "0.31622776".into()],
                vec!["0.06651901".into(), "0.99778515".into()]
            ])
        );
        assert_eq!(
            found.vectors[1].values,
            VectorValues::Dense(vec![
                "0.15075567".into(),
                "0.75377834".into(),
                "0.452267".into(),
                "0.452267".into()
            ])
        );
        assert_eq!(
            found.vectors[2],
            PointVector {
                name: Some("words".into()),
                values: VectorValues::Sparse {
                    indices: vec![7, 20],
                    values: vec!["1.5".into(), "0.5".into()]
                }
            }
        );
        let bare = point(&raw(
            r#"{"id":"5c6f7a1e-2b3d-4c5e-8f90-a1b2c3d4e5f6","payload":null,"vector":[1,2]}"#,
        ))
        .unwrap();
        assert!(matches!(bare.id, PointId::Uuid(_)));
        assert_eq!((bare.payload.as_str(), bare.keys), ("{}", 0));
        assert_eq!(bare.vectors[0].name, None);
    }

    #[test]
    fn a_distance_matrix_comes_out_nearest_first_in_each_row() {
        let text = r#"{"offsets_row":[1,0,0,1,2,2],"offsets_col":[0,2,1,2,0,1],"scores":[0.5,0.2,0.9,0.7,-0.1,0.3],"ids":[3,"5c6f7a1e-2b3d-4c5e-8f90-a1b2c3d4e5f6",1]}"#;
        let near = neighbours(&raw(text), true).unwrap();
        assert_eq!(near.ids[0], PointId::Number(3));
        assert!(matches!(near.ids[1], PointId::Uuid(_)));
        assert_eq!(near.rows, [0, 0, 1, 1, 2, 2]);
        assert_eq!(near.columns, [1, 2, 2, 0, 1, 0]);
        assert_eq!(near.scores, [0.9, 0.2, 0.7, 0.5, 0.3, -0.1]);
        assert!(near.higher_is_nearer);
        let far = neighbours(&raw(text), false).unwrap();
        assert_eq!(far.scores, [0.2, 0.9, 0.5, 0.7, -0.1, 0.3]);
        assert!(!far.higher_is_nearer);
        let empty = neighbours(
            &raw(r#"{"offsets_row":[],"offsets_col":[],"scores":[],"ids":[]}"#),
            true,
        )
        .unwrap();
        assert_eq!(
            empty,
            Neighbours {
                higher_is_nearer: true,
                ..Neighbours::default()
            }
        );
    }

    #[test]
    fn a_distance_matrix_that_does_not_hold_together_is_refused() {
        for text in [
            r#"{"offsets_row":[0],"offsets_col":[1],"scores":[0.5,0.4],"ids":[1,2]}"#,
            r#"{"offsets_row":[0],"offsets_col":[2],"scores":[0.5],"ids":[1,2]}"#,
            r#"{"offsets_row":[2],"offsets_col":[0],"scores":[0.5],"ids":[1,2]}"#,
            r#"{"offsets_row":[0],"offsets_col":[1],"scores":[0.5],"ids":[1,true]}"#,
            r#"{"offsets_row":[0],"offsets_col":[1],"scores":[0.5]}"#,
            r#"{"offsets_row":[-1],"offsets_col":[1],"scores":[0.5],"ids":[1,2]}"#,
        ] {
            assert!(
                matches!(
                    neighbours(&raw(text), true),
                    Err(Error::ConnectionLost { .. })
                ),
                "{text}"
            );
        }
    }

    #[test]
    fn payloads_keep_what_the_server_wrote() {
        let text = r#"{"points":[{"id":2,"payload":{"price":3.50,"n":2}},{"id":"5c6f7a1e-2b3d-4c5e-8f90-a1b2c3d4e5f6","payload":null},{"id":4}],"next_page_offset":null}"#;
        let found = payloads(&raw(text)).unwrap();
        assert_eq!(
            found[0],
            (PointId::Number(2), r#"{"price":3.50,"n":2}"#.to_owned())
        );
        assert!(matches!(&found[1], (PointId::Uuid(_), payload) if payload == "{}"));
        assert_eq!(found[2], (PointId::Number(4), "{}".to_owned()));
    }

    #[test]
    fn refusals_keep_the_servers_words_and_never_the_key() {
        let found = refused(
            &answer(
                404,
                r#"{"status":{"error":"Not found: Collection `nope` doesn't exist!"},"time":0.0}"#,
            ),
            true,
        );
        assert_eq!(
            found.to_string(),
            "Not found: Collection `nope` doesn't exist! (404)"
        );
        assert_eq!(
            refused(&answer(401, "Invalid API key or JWT"), true).to_string(),
            "authentication failed: Qdrant did not accept the API key"
        );
        assert_eq!(
            refused(&answer(401, "Must provide an API key"), false).to_string(),
            "authentication failed: this server needs an API key"
        );
        assert!(
            refused(&answer(301, ""), true)
                .to_string()
                .contains("redirect (301 Moved Permanently), which querydo does not follow")
        );
        assert_eq!(
            refused(&answer(500, ""), true).to_string(),
            "500 Internal Server Error (500)"
        );
    }
}
