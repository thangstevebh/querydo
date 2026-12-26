//! `qd schema` on a database of collections: their names, or the vectors, payload indexes and
//! properties of one.

use qd_core::{CollectionInfo, PayloadIndex, Row, Value, VectorInfo};

use crate::connect::{self, Target};
use crate::exit::{Exit, Failure};
use crate::reading::failed;
use crate::schema::{Request, Set, columns, count, text_or_null};

pub async fn sets(request: &Request<'_>, target: Target<'_>) -> Result<Vec<Set>, Failure> {
    for (given, flag, why) in [
        (request.ddl, "--ddl", "a collection has no DDL"),
        (
            request.sizes,
            "--sizes",
            "a collection does not tell its size on disk",
        ),
    ] {
        if given {
            let message = format!("{flag} is for tables: {why}");
            return Err(Failure::new(Exit::Usage, message));
        }
    }
    let warn = |message: &str| eprintln!("warning: {message}");
    let mut prepared = connect::prepare(target, &warn).await?;
    let handle = connect::connect_points(&connect::engine(), &mut prepared).await?;
    let sets = match request.name {
        Some(name) => handle.collection(name).await.map(|info| describe(&info)),
        None => handle.collections().await.map(|names| vec![list(names)]),
    };
    let _ = handle.close().await;
    sets.map_err(failed)
}

fn list(names: Vec<String>) -> Set {
    let rows = names
        .into_iter()
        .map(|name| vec![Value::Text(name)])
        .collect();
    (columns(&[("name", false)]), rows)
}

fn describe(info: &CollectionInfo) -> Vec<Set> {
    let properties = [
        ("Estimated points", info.points),
        (
            "Most points per request",
            info.max_limit.map(|most| most as u64),
        ),
    ];
    vec![
        (
            columns(&[
                ("name", true),
                ("size", true),
                ("distance", true),
                ("kind", false),
            ]),
            info.vectors.iter().map(vector_row).collect(),
        ),
        (
            columns(&[("key", false), ("type", false)]),
            info.indexes.iter().map(index_row).collect(),
        ),
        (
            columns(&[("name", false), ("value", false)]),
            properties
                .into_iter()
                .filter_map(|(name, value)| {
                    let value = Value::Text(value?.to_string());
                    Some(vec![Value::Text(name.to_owned()), value])
                })
                .collect(),
        ),
    ]
}

/// A vector without a name is NULL, not *default* as in the app's tree: another vector may be
/// named `default`, and `--vector` takes what this column prints.
fn vector_row(vector: &VectorInfo) -> Row {
    let kind = match vector {
        VectorInfo { sparse: true, .. } => "sparse",
        VectorInfo { multi: true, .. } => "multi",
        _ => "dense",
    };
    vec![
        text_or_null(vector.name.as_deref()),
        count(vector.size),
        text_or_null(vector.distance.as_deref()),
        Value::Text(kind.to_owned()),
    ]
}

fn index_row(index: &PayloadIndex) -> Row {
    vec![
        Value::Text(index.key.clone()),
        Value::Text(index.kind.name().to_owned()),
    ]
}
