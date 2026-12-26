//! `qd schema` on a document database: its databases, the collections of one, or the indexes and
//! properties of a collection.

use std::sync::Arc;

use qd_core::{
    CollectionKind, CollectionName, DocumentCollection, DocumentIndex, KeyOrder, Row, Value,
};
use qd_engine::DocumentsHandle;

use crate::connect::{self, Target};
use crate::documents::no_collection;
use crate::exit::{Exit, Failure};
use crate::reading::failed;
use crate::schema::{Request, Shown, columns, part, text_or_null};

pub async fn show(request: &Request<'_>, target: Target<'_>) -> Result<Shown, Failure> {
    for (given, flag, why) in [
        (request.ddl, "--ddl", "a collection has no DDL"),
        (
            request.sizes,
            "--sizes",
            "qd does not read the size of a collection",
        ),
    ] {
        if given {
            let message = format!("{flag} is for tables: {why}");
            return Err(Failure::new(Exit::Usage, message));
        }
    }
    let asked = request.name.map(Asked::read).transpose()?;
    let warn = |message: &str| eprintln!("warning: {message}");
    let mut prepared = connect::prepare(target, &warn).await?;
    let documents = connect::connect_documents(&connect::engine(), &mut prepared).await?;
    let shown = match &asked {
        None => databases(&documents, prepared.config.database.as_deref()).await,
        Some(Asked::Database(name)) => collections(&documents, name).await,
        Some(Asked::Collection(name)) => collection(&documents, name).await,
    };
    let _ = documents.close().await;
    shown
}

enum Asked {
    Database(String),
    Collection(CollectionName),
}

impl Asked {
    /// The first dot ends the database, whose name can have none.
    fn read(name: &str) -> Result<Self, Failure> {
        match name.split_once('.') {
            None if !name.is_empty() => Ok(Self::Database(name.to_owned())),
            Some((database, collection)) if !database.is_empty() && !collection.is_empty() => {
                Ok(Self::Collection(CollectionName::new(database, collection)))
            }
            _ => Err(Failure::new(
                Exit::Usage,
                format!("cannot read the name {name:?}: give DATABASE or DATABASE.COLLECTION"),
            )),
        }
    }
}

/// `default` is the one a collection is looked for in when its name says none.
async fn databases(documents: &DocumentsHandle, default: Option<&str>) -> Result<Shown, Failure> {
    let names = documents.databases().await.map_err(failed)?;
    let rows = names
        .into_iter()
        .map(|name| {
            let is_default = default == Some(name.as_str());
            vec![Value::Text(name), Value::Bool(is_default)]
        })
        .collect();
    let columns = columns(&[("name", false), ("default", false)]);
    Ok(Shown::Sets(vec![(columns, rows)]))
}

async fn collections(documents: &DocumentsHandle, database: &str) -> Result<Shown, Failure> {
    let all = documents.collections(database).await.map_err(failed)?;
    // The server answers with none for a database that is not there.
    if all.is_empty() {
        let names = documents.databases().await.map_err(failed)?;
        if !names.iter().any(|name| name == database) {
            let message = format!("no database {database}");
            return Err(Failure::new(Exit::Failed, message));
        }
    }
    let rows = all
        .iter()
        .map(|collection| {
            vec![
                Value::Text(collection.name.clone()),
                Value::Text(kind_name(&collection.kind).to_owned()),
                text_or_null(viewed(&collection.kind)),
            ]
        })
        .collect();
    let columns = columns(&[("name", false), ("kind", false), ("view_on", true)]);
    Ok(Shown::Sets(vec![(columns, rows)]))
}

async fn collection(documents: &DocumentsHandle, name: &CollectionName) -> Result<Shown, Failure> {
    let all = documents.collections(&name.database).await;
    let all = all.map_err(failed)?;
    let found = all.iter().find(|found| found.name == name.collection);
    let found = found.ok_or_else(|| no_collection(name))?;
    let mut complete = true;
    let indexes = documents.indexes(name).await;
    let indexes = part(
        "indexes",
        indexes.map(|indexes| Some(Arc::new(indexes))),
        &mut complete,
    )?;
    // For a view the server would run its pipeline to the end.
    let estimated = match found.kind {
        CollectionKind::View { .. } => None,
        _ => {
            let about = documents.about(name).await;
            part(
                "number of documents",
                about.map(|count| Some(Arc::new(count))),
                &mut complete,
            )?
        }
    };
    let sets = vec![
        (
            columns(&[
                ("name", false),
                ("keys", false),
                ("unique", false),
                ("sparse", false),
                ("partial", false),
                ("hidden", false),
                ("expires_after_seconds", true),
            ]),
            indexes
                .iter()
                .flat_map(|indexes| indexes.iter())
                .map(index_row)
                .collect(),
        ),
        (
            columns(&[("name", false), ("value", false)]),
            property_rows(found, estimated.map(|count| *count)),
        ),
    ];
    Ok(if complete {
        Shown::Sets(sets)
    } else {
        Shown::Incomplete(sets)
    })
}

fn index_row(index: &DocumentIndex) -> Row {
    vec![
        Value::Text(index.name.clone()),
        Value::Text(keys_text(index)),
        Value::Bool(index.unique),
        Value::Bool(index.sparse),
        Value::Bool(index.partial),
        Value::Bool(index.hidden),
        index.expires_after_seconds.map_or(Value::Null, Value::Int),
    ]
}

/// `{customer_id: 1, "address.city": -1}`, as `createIndex` of mongosh takes it.
fn keys_text(index: &DocumentIndex) -> String {
    let keys: Vec<String> = index
        .keys
        .iter()
        .map(|key| {
            let order = match &key.order {
                KeyOrder::Ascending => "1".to_owned(),
                KeyOrder::Descending => "-1".to_owned(),
                KeyOrder::Special(kind) => format!("{kind:?}"),
            };
            match is_plain(&key.path) {
                true => format!("{}: {order}", key.path),
                false => format!("{:?}: {order}", key.path),
            }
        })
        .collect();
    format!("{{{}}}", keys.join(", "))
}

/// Needs no quotes as a key.
fn is_plain(key: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '_';
    key.chars().all(plain) && !key.starts_with(|c: char| c.is_ascii_digit())
}

fn property_rows(collection: &DocumentCollection, estimated: Option<u64>) -> Vec<Row> {
    let text = |text: &str| Some(Value::Text(text.to_owned()));
    let estimated = estimated.and_then(|count| text(&count.to_string()));
    [
        ("Kind", text(kind_name(&collection.kind))),
        ("View on", viewed(&collection.kind).and_then(text)),
        ("Capped", text("yes").filter(|_| collection.capped)),
        ("Estimated documents", estimated),
    ]
    .into_iter()
    .filter_map(|(name, value)| Some(vec![Value::Text(name.to_owned()), value?]))
    .collect()
}

fn kind_name(kind: &CollectionKind) -> &'static str {
    match kind {
        CollectionKind::Collection => "collection",
        CollectionKind::View { .. } => "view",
        CollectionKind::TimeSeries => "time series",
    }
}

fn viewed(kind: &CollectionKind) -> Option<&str> {
    match kind {
        CollectionKind::View { on } => on.as_deref(),
        _ => None,
    }
}
