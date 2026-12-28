//! What the server says of its collections and their indexes.

use bson::{RawBsonRef, RawDocument};
use qd_core::{
    CollectionFound, CollectionId, CollectionKind, CollectionSizes, CollectionUse, DocumentBatch,
    DocumentBytes, DocumentCollection, DocumentIndex, DocumentPlan, IndexKey, KeyOrder, Result,
};

use crate::notation::view::{options, stages};
use crate::views;
use crate::wire::{number, unreadable};

/// The server keeps these for itself: the definitions of views, the buckets of a time series.
pub(crate) const OF_THE_SERVER: &str = "system.";

/// Sorted by name, without the server's own.
pub(crate) fn collections(answer: &DocumentBatch) -> Result<Vec<DocumentCollection>> {
    let mut found = Vec::with_capacity(answer.len());
    for bytes in answer.iter() {
        let entry = document(bytes)?;
        let name = entry
            .get_str("name")
            .map_err(|_| unreadable("a collection without a name"))?;
        if !name.starts_with(OF_THE_SERVER) {
            found.push(collection(name, entry));
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

fn collection(name: &str, entry: &RawDocument) -> DocumentCollection {
    let options = entry.get_document("options").ok();
    let kind = match entry.get_str("type") {
        Ok("view") => CollectionKind::View {
            on: options
                .and_then(|options| options.get_str("viewOn").ok())
                .map(str::to_owned),
        },
        Ok("timeseries") => CollectionKind::TimeSeries,
        _ => CollectionKind::Collection,
    };
    DocumentCollection {
        name: name.to_owned(),
        kind,
        capped: options.is_some_and(|options| truth(options, "capped")),
        raw: DocumentBytes(entry.as_bytes().to_vec()),
    }
}

/// The one of this name in an answer about the collections of its database.
pub(crate) fn found(answer: &DocumentBatch, name: &str) -> Result<Option<CollectionFound>> {
    for bytes in answer.iter() {
        let entry = document(bytes)?;
        if entry.get_str("name").ok() != Some(name) {
            continue;
        }
        let info = entry.get_document("info").ok();
        let id = info.and_then(|info| info.get_binary("uuid").ok());
        return Ok(Some(CollectionFound {
            collection: collection(name, entry),
            id: CollectionId(id.and_then(|id| id.bytes.try_into().ok())),
        }));
    }
    Ok(None)
}

/// What `name` is to the others in `answers`. `names_only`: they are those that the user may see,
/// and nothing is said of them.
pub(crate) fn used(
    answers: &[DocumentBatch],
    names_only: bool,
    name: &str,
) -> Result<Option<CollectionUse>> {
    let mut found = None;
    for answer in answers {
        found = found.or(self::found(answer, name)?);
    }
    let on_nothing = match found.as_ref().map(|found| &found.collection.kind) {
        Some(CollectionKind::View { on: Some(on) }) if !names_only => !is_there(answers, on),
        _ => false,
    };
    // The definitions of the views are a collection too, which stays when the last view is gone.
    let others =
        answers.iter().map(DocumentBatch::len).sum::<usize>() - usize::from(found.is_some());
    Ok(found.map(|found| CollectionUse {
        found,
        views: (!names_only).then(|| views::on(name, answers)),
        last: !names_only && others == 0,
        on_nothing,
    }))
}

fn is_there(answers: &[DocumentBatch], name: &str) -> bool {
    let entries = answers.iter().flat_map(DocumentBatch::iter);
    let mut names = entries.filter_map(|bytes| document(bytes).ok()?.get_str("name").ok());
    names.any(|there| there == name)
}

pub(crate) fn indexes(answer: &DocumentBatch) -> Result<Vec<DocumentIndex>> {
    answer.iter().map(index).collect()
}

pub(crate) fn index(bytes: &[u8]) -> Result<DocumentIndex> {
    let entry = document(bytes)?;
    let strange = |_| unreadable("an index without its keys");
    let mut keys = Vec::new();
    for key in entry.get_document("key").map_err(strange)? {
        let (path, order) = key.map_err(strange)?;
        match path.as_str() {
            // A text index names two keys of its own, and the user's in `weights`.
            "_fts" => {
                let weights = entry.get_document("weights").ok();
                for (path, _) in weights.into_iter().flatten().flatten() {
                    keys.push(IndexKey {
                        path: path.as_str().to_owned(),
                        order: KeyOrder::Special("text".to_owned()),
                    });
                }
            }
            "_ftsx" => {}
            path => keys.push(IndexKey {
                path: path.to_owned(),
                order: key_order(order),
            }),
        }
    }
    let name = entry.get_str("name").unwrap_or_default();
    Ok(DocumentIndex {
        name: name.to_owned(),
        keys,
        // The server keeps this name for the index on `_id`, and does not say that it is unique.
        unique: truth(entry, "unique") || name == "_id_",
        sparse: truth(entry, "sparse"),
        hidden: truth(entry, "hidden"),
        partial: entry.get_document("partialFilterExpression").is_ok(),
        expires_after_seconds: number(entry, "expireAfterSeconds"),
        raw: DocumentBytes(bytes.to_vec()),
    })
}

/// Its stages, for a view the user may see more of than the name.
pub(crate) fn definition(view: &DocumentCollection) -> Option<String> {
    let entry = document(&view.raw.0).ok()?;
    let options = entry.get_document("options").ok()?;
    options.get_str("viewOn").ok()?;
    Some(stages(options.get_array("pipeline").ok()?))
}

pub(crate) fn index_options(index: &DocumentIndex) -> String {
    document(&index.raw.0).map(options).unwrap_or_default()
}

/// Those of all shards together: each answers for its own part.
pub(crate) fn sizes(answers: &[DocumentBatch]) -> Result<CollectionSizes> {
    let mut all = CollectionSizes::default();
    let mut sent = 0;
    let mut read = false;
    for bytes in answers.iter().flat_map(DocumentBatch::iter) {
        let Ok(stats) = document(bytes)?.get_document("storageStats") else {
            continue;
        };
        let size = |key| size(stats, key).unwrap_or_default();
        read = true;
        all.data += size("storageSize");
        all.indexes += size("totalIndexSize");
        sent += size("size");
        if let Some(documents) = self::size(stats, "count") {
            *all.documents.get_or_insert_default() += documents;
        }
        let Ok(indexes) = stats.get_document("indexSizes") else {
            continue;
        };
        for (name, _) in indexes.iter().flatten() {
            let name = name.as_str();
            let bytes = self::size(indexes, name).unwrap_or_default();
            match all
                .of_each_index
                .iter_mut()
                .find(|(known, _)| known == name)
            {
                Some((_, known)) => *known += bytes,
                None => all.of_each_index.push((name.to_owned(), bytes)),
            }
        }
    }
    if !read {
        return Err(unreadable("sizes without their numbers"));
    }
    let documents = all.documents.filter(|documents| *documents > 0);
    all.average = documents.map(|documents| sent / documents);
    Ok(all)
}

fn size(document: &RawDocument, key: &str) -> Option<u64> {
    number(document, key)?.try_into().ok()
}

fn key_order(order: RawBsonRef<'_>) -> KeyOrder {
    let descends = match order {
        RawBsonRef::String(kind) => return KeyOrder::Special(kind.to_owned()),
        RawBsonRef::Int32(order) => order < 0,
        RawBsonRef::Int64(order) => order < 0,
        RawBsonRef::Double(order) => order < 0.0,
        _ => false,
    };
    if descends {
        KeyOrder::Descending
    } else {
        KeyOrder::Ascending
    }
}

/// Options are `true`, or a number in databases that began long ago.
fn truth(document: &RawDocument, key: &str) -> bool {
    match document.get_bool(key) {
        Ok(value) => value,
        Err(_) => number(document, key).is_some_and(|number| number != 0),
    }
}

fn document(bytes: &[u8]) -> Result<&RawDocument> {
    RawDocument::from_bytes(bytes).map_err(|_| unreadable("a part of a list is no document"))
}

/// What an answer to `explain` says of the plan the server chose.
pub(crate) fn plan(answer: &RawDocument) -> DocumentPlan {
    let mut plan = DocumentPlan::default();
    look(answer, &mut plan, 0);
    plan
}

/// Parts of the answer that repeat the user's own words, or tell of plans not chosen.
const NOT_OF_THE_PLAN: [&str; 9] = [
    "command",
    "filter",
    "indexBounds",
    "keyPattern",
    "parsedQuery",
    "rejectedPlans",
    "serverInfo",
    "serverParameters",
    "slotBasedPlan",
];

fn look(document: &RawDocument, plan: &mut DocumentPlan, level: usize) {
    if level > 100 {
        return;
    }
    for (key, value) in document.iter().flatten() {
        match (key.as_str(), value) {
            ("stage", RawBsonRef::String(stage)) => match stage {
                "COLLSCAN" => plan.reads_all = true,
                "SORT" => plan.sorts = true,
                "IDHACK" => uses(plan, "_id_"),
                _ => {}
            },
            ("indexName", RawBsonRef::String(name)) => uses(plan, name),
            ("$sort", _) => plan.sorts = true,
            ("$cursor", RawBsonRef::Document(inner)) => look(inner, plan, level + 1),
            (key, _) if key.starts_with('$') || NOT_OF_THE_PLAN.contains(&key) => {}
            (_, RawBsonRef::Document(inner)) => look(inner, plan, level + 1),
            (_, RawBsonRef::Array(items)) => {
                for item in items.into_iter().flatten() {
                    if let RawBsonRef::Document(inner) = item {
                        look(inner, plan, level + 1);
                    }
                }
            }
            _ => {}
        }
    }
}

fn uses(plan: &mut DocumentPlan, index: &str) {
    if !plan.indexes.iter().any(|name| name == index) {
        plan.indexes.push(index.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use bson::{RawDocumentBuf, rawdoc};

    use super::*;

    fn batch(documents: &[RawDocumentBuf]) -> DocumentBatch {
        let mut bytes = Vec::new();
        let mut at = Vec::new();
        for document in documents {
            let start = bytes.len() as u32;
            bytes.extend_from_slice(document.as_bytes());
            at.push(start..bytes.len() as u32);
        }
        DocumentBatch::new(bytes, at).unwrap()
    }

    #[test]
    fn collections_have_a_kind_and_the_servers_own_are_left_out() {
        let found = collections(&batch(&[
            rawdoc! { "name": "paid", "type": "view", "options": { "viewOn": "orders" } },
            rawdoc! { "name": "Log", "type": "collection", "options": { "capped": true } },
            rawdoc! { "name": "system.views", "type": "collection" },
            rawdoc! { "name": "temps", "type": "timeseries", "options": {} },
            rawdoc! { "name": "old", "type": "collection", "options": { "capped": 1.0 } },
            rawdoc! { "name": "hidden", "type": "view" },
        ]))
        .unwrap();
        let seen: Vec<_> = found
            .iter()
            .map(|it| (it.name.as_str(), it.kind.clone(), it.capped))
            .collect();
        let view = |on: Option<&str>| CollectionKind::View {
            on: on.map(str::to_owned),
        };
        assert_eq!(
            seen,
            [
                ("Log", CollectionKind::Collection, true),
                ("hidden", view(None), false),
                ("old", CollectionKind::Collection, true),
                ("paid", view(Some("orders")), false),
                ("temps", CollectionKind::TimeSeries, false),
            ]
        );
        assert!(collections(&batch(&[rawdoc! { "type": "view" }])).is_err());
    }

    #[test]
    fn indexes_of_every_kind() {
        let found = indexes(&batch(&[
            rawdoc! { "v": 2, "key": { "_id": 1 }, "name": "_id_" },
            rawdoc! {
                "key": { "a.b": -1.0, "c": "2dsphere", "d": 1_i64 }, "name": "x",
                "unique": true, "sparse": true, "hidden": true,
                "partialFilterExpression": { "a": 1 }, "expireAfterSeconds": 3600.0,
            },
            rawdoc! {
                "key": { "shop": 1, "_fts": "text", "_ftsx": 1, "at": 1 }, "name": "t",
                "weights": { "body": 1, "title": 5 },
            },
        ]))
        .unwrap();
        let keys = |at: usize| {
            let words = |key: &IndexKey| {
                let order = match &key.order {
                    KeyOrder::Ascending => "1",
                    KeyOrder::Descending => "-1",
                    KeyOrder::Special(kind) => kind,
                };
                format!("{} {order}", key.path)
            };
            found[at].keys.iter().map(words).collect::<Vec<_>>()
        };
        assert_eq!(keys(0), ["_id 1"]);
        assert_eq!(keys(1), ["a.b -1", "c 2dsphere", "d 1"]);
        assert_eq!(keys(2), ["shop 1", "body text", "title text", "at 1"]);
        let two = &found[1];
        assert!(two.unique && two.sparse && two.hidden && two.partial);
        assert_eq!(two.expires_after_seconds, Some(3600));
        assert!(found[0].unique && !found[0].partial);
        assert!(!found[2].unique);
        assert!(indexes(&batch(&[rawdoc! { "name": "no keys" }])).is_err());
    }

    #[test]
    fn a_view_the_user_may_see_has_its_stages() {
        let found = collections(&batch(&[
            rawdoc! { "name": "a", "type": "view", "options": { "viewOn": "orders", "pipeline": [
                { "$match": { "status": "paid" } },
            ] } },
            rawdoc! { "name": "b", "type": "view" },
            rawdoc! { "name": "c", "type": "collection", "options": {} },
        ]))
        .unwrap();
        let written: Vec<_> = found.iter().map(definition).collect();
        let stages = "[\n  {$match: {status: 'paid'}},\n]".to_owned();
        assert_eq!(written, [Some(stages), None, None]);
    }

    #[test]
    fn sizes_are_those_of_all_shards_together() {
        let one = |count: i32, size: i64| {
            rawdoc! { "storageStats": {
                "size": size, "count": count, "storageSize": 4096.0, "totalIndexSize": 8192,
                "indexSizes": { "_id_": 4096, "at.city": 4096_i64 },
            } }
        };
        let of = |entries: &[_]| vec![(entries[0], 4096_u64), (entries[1], 4096)];
        let found = sizes(&[batch(&[one(3, 100)])]).unwrap();
        assert_eq!((found.documents, found.average), (Some(3), Some(33)));
        assert_eq!((found.data, found.indexes), (4096, 8192));
        let named: Vec<_> = found
            .of_each_index
            .iter()
            .map(|(n, b)| (n.as_str(), *b))
            .collect();
        assert_eq!(named, of(&["_id_", "at.city"]));

        let found = sizes(&[batch(&[one(3, 100)]), batch(&[one(1, 300)])]).unwrap();
        assert_eq!((found.documents, found.average), (Some(4), Some(100)));
        assert_eq!((found.data, found.indexes), (8192, 16_384));
        assert_eq!(found.of_each_index[1], ("at.city".to_owned(), 8192));

        // A time series, whose documents the server does not number, and nothing at all.
        let series = rawdoc! { "storageStats": { "size": 466, "storageSize": 4096 } };
        let found = sizes(&[batch(&[series])]).unwrap();
        assert_eq!(
            (found.documents, found.average, found.data),
            (None, None, 4096)
        );
        assert_eq!(sizes(&[batch(&[one(0, 0)])]).unwrap().average, None);
        assert!(sizes(&[batch(&[])]).is_err());
    }

    #[test]
    fn a_plan_is_the_one_chosen_and_not_the_words_of_the_user() {
        let answer = rawdoc! {
            "queryPlanner": {
                "parsedQuery": { "stage": { "$eq": "COLLSCAN" } },
                "winningPlan": {
                    "stage": "FETCH", "filter": { "stage": "SORT" },
                    "inputStage": { "stage": "IXSCAN", "indexName": "a_1", "keyPattern": { "a": 1 } },
                },
                "rejectedPlans": [{ "stage": "IXSCAN", "indexName": "b_1" }],
            },
            "command": { "find": "x", "filter": { "stage": "COLLSCAN" } },
        };
        let found = plan(&answer);
        assert_eq!(found.indexes, ["a_1"]);
        assert!(!found.reads_all && !found.sorts);

        let answer = rawdoc! {
            "stages": [
                { "$cursor": { "queryPlanner": { "winningPlan": { "stage": "COLLSCAN" } } } },
                { "$group": { "_id": "$stage", "stage": { "$first": "IDHACK" } } },
                { "$sort": { "sortKey": { "n": 1 } } },
            ],
        };
        let found = plan(&answer);
        assert!(found.reads_all && found.sorts && found.indexes.is_empty());

        let by_id = rawdoc! { "queryPlanner": { "winningPlan": { "stage": "IDHACK" } } };
        assert_eq!(plan(&by_id).indexes, ["_id_"]);
    }
}
