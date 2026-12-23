//! What the Visualize part reads: the distance matrix of a sample, the points without the vector,
//! and the payloads of the sample.

use std::collections::HashMap;

use qd_core::{CollectionInfo, Error, MapQuery, Neighbours, PointId, Result, ServerInfo};

use crate::answer::{self, parse};
use crate::body;
use crate::http::{Http, Request};
use crate::read::{and, filter_text, id_json, raw};

/// The first Qdrant with the distance matrix.
const MATRIX: (u64, u64, u64) = (1, 12, 0);
/// The first Qdrant with the `has_vector` condition.
const HAS_VECTOR: (u64, u64, u64) = (1, 13, 0);

/// A version that cannot be read is taken as new, as when connecting.
fn at_least(server: &ServerInfo, version: (u64, u64, u64)) -> bool {
    crate::version(&server.version).is_none_or(|found| found >= version)
}

/// Euclid and Manhattan scores are distances, for single vectors and multivectors alike;
/// every other score grows as points get nearer (tried on 1.20.4).
fn higher_is_nearer(info: &CollectionInfo, vector: Option<&str>) -> bool {
    info.vectors
        .iter()
        .find(|found| found.name.as_deref() == vector)
        .and_then(|found| found.distance.as_deref())
        .is_none_or(|distance| !matches!(distance, "Euclid" | "Manhattan"))
}

pub(crate) async fn neighbours(
    http: &mut Http,
    server: &ServerInfo,
    info: &CollectionInfo,
    query: &MapQuery,
    limit: usize,
) -> Result<Neighbours> {
    if !at_least(server, MATRIX) {
        return Err(Error::ServerTooOld {
            needs: "Qdrant 1.12".into(),
        });
    }
    let filter = filter_text(query.filter.as_ref())?
        .as_deref()
        .map(raw)
        .transpose()?;
    let request = body::Matrix {
        sample: query.points,
        limit,
        filter: filter.as_deref(),
        using: query.vector.as_deref(),
    };
    let found = http
        .send(Request::Matrix(&query.collection, &request))
        .await?;
    answer::neighbours(
        answer::result(&found, http.keyed())?,
        higher_is_nearer(info, query.vector.as_deref()),
    )
}

pub(crate) async fn missing_vector(
    http: &mut Http,
    server: &ServerInfo,
    query: &MapQuery,
) -> Result<Option<u64>> {
    #[derive(serde::Deserialize)]
    struct Counted {
        count: u64,
    }
    if !at_least(server, HAS_VECTOR) {
        return Ok(None);
    }
    let filter = filter_text(query.filter.as_ref())?;
    let name = crate::json::string(query.vector.as_deref().unwrap_or(""));
    let missing = format!("{{\"must_not\":[{{\"has_vector\":{name}}}]}}");
    let filter = raw(&and(filter.as_deref(), &missing))?;
    let request = body::Count {
        filter: Some(&filter),
        exact: true,
    };
    let found = http
        .send(Request::Count(&query.collection, &request))
        .await?;
    let counted: Counted = parse(answer::result(&found, http.keyed())?.get())?;
    Ok(Some(counted.count))
}

pub(crate) async fn payloads(
    http: &mut Http,
    collection: &str,
    ids: &[PointId],
    page: usize,
) -> Result<Vec<String>> {
    let mut found: HashMap<PointId, String> = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(page.max(1)) {
        let listed: Vec<String> = chunk.iter().map(id_json).collect();
        let filter = raw(&and(
            None,
            &format!("{{\"has_id\":[{}]}}", listed.join(",")),
        ))?;
        let request = body::Scroll {
            limit: chunk.len(),
            offset: None,
            filter: Some(&filter),
            with_payload: true,
            with_vector: false,
            order_by: None,
        };
        let answer = http.send(Request::Scroll(collection, &request)).await?;
        found.extend(answer::payloads(answer::result(&answer, http.keyed())?)?);
    }
    Ok(ids
        .iter()
        .map(|id| found.remove(id).unwrap_or_else(|| "{}".to_owned()))
        .collect())
}

#[cfg(test)]
mod tests {
    use qd_core::VectorInfo;

    use super::*;

    fn vector(name: Option<&str>, distance: Option<&str>, multi: bool, sparse: bool) -> VectorInfo {
        VectorInfo {
            name: name.map(str::to_owned),
            size: (!sparse).then_some(4),
            distance: distance.map(str::to_owned),
            multi,
            sparse,
        }
    }

    #[test]
    fn distances_say_which_way_scores_go() {
        let info = CollectionInfo {
            name: "c".into(),
            points: None,
            status: None,
            created: None,
            vectors: vec![
                vector(Some("cos"), Some("Cosine"), false, false),
                vector(Some("dot"), Some("Dot"), false, false),
                vector(Some("euclid"), Some("Euclid"), false, false),
                vector(Some("manhattan"), Some("Manhattan"), false, false),
                vector(Some("colbert"), Some("Cosine"), true, false),
                vector(Some("far"), Some("Euclid"), true, false),
                vector(Some("words"), None, false, true),
            ],
            indexes: vec![],
            max_limit: None,
            json: String::new(),
        };
        for (name, nearer) in [
            ("cos", true),
            ("dot", true),
            ("euclid", false),
            ("manhattan", false),
            ("colbert", true),
            ("far", false),
            ("words", true),
            ("unknown", true),
        ] {
            assert_eq!(higher_is_nearer(&info, Some(name)), nearer, "{name}");
        }
        let one = CollectionInfo {
            vectors: vec![vector(None, Some("Euclid"), false, false)],
            ..info
        };
        assert!(!higher_is_nearer(&one, None));
    }

    #[test]
    fn versions_decide_what_is_sent() {
        let server = |version: &str| ServerInfo {
            product: "Qdrant".into(),
            version: version.into(),
            tls: None,
        };
        assert!(!at_least(&server("1.11.9"), MATRIX));
        assert!(at_least(&server("1.12.0"), MATRIX));
        assert!(at_least(&server("v1.20.4-dev"), MATRIX));
        assert!(!at_least(&server("1.12.6"), HAS_VECTOR));
        assert!(at_least(&server("1.13.0"), HAS_VECTOR));
        assert!(at_least(&server("unknown"), MATRIX));
    }
}
