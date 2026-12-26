//! Having the server look at a query for mistakes, away from the documents. To choose between two
//! indexes the server tries both, also for `explain`, and an error it meets then quotes the
//! document: `{a: 1, b: 2, $expr: {$toInt: "$note"}}` would tell what `note` holds.

use bson::raw::CString;
use bson::{RawArrayBuf, RawBsonRef, RawDocument, RawDocumentBuf};
use qd_core::{DocumentBytes, DocumentOrder, DocumentQuery, DocumentRead, Error, Result};

use crate::stages::document;

/// A name no collection has: a query of it is read by the server and meets no document.
pub(crate) const NOWHERE: &str = "querydo.no-such-collection";
/// The server takes a document of at most 100 levels.
const MOST_LEVELS: usize = 200;

/// `read` with every collection it names replaced by [`NOWHERE`].
pub(crate) fn elsewhere(read: &DocumentRead) -> Result<DocumentRead> {
    let DocumentRead::Pipeline(stages) = read else {
        return Ok(read.clone());
    };
    let stages = stages.iter().map(|stage| {
        let stage = renamed(document(stage)?, None, 0);
        let stage = stage.ok_or_else(|| Error::InvalidConfig("a stage cannot be read".into()))?;
        Ok(DocumentBytes(stage.into_bytes()))
    });
    Ok(DocumentRead::Pipeline(stages.collect::<Result<_>>()?))
}

/// The key under which a stage names a collection. Looked for at any depth, so that a stage this
/// list knows is found inside one it does not.
fn names_a_collection(stage: &str) -> Option<&'static str> {
    match stage {
        "$lookup" | "$graphLookup" => Some("from"),
        "$unionWith" => Some("coll"),
        _ => None,
    }
}

/// `named` is the key whose value is the name of a collection here.
fn renamed(document: &RawDocument, named: Option<&str>, level: usize) -> Option<RawDocumentBuf> {
    if level > MOST_LEVELS {
        return None;
    }
    let mut copy = RawDocumentBuf::new();
    for entry in document {
        let (key, value) = entry.ok()?;
        let name = key.as_str();
        let is_the_name = named == Some(name) || name == "$unionWith";
        let key = CString::try_from(name).ok()?;
        match value {
            RawBsonRef::String(_) if is_the_name => copy.append(key, NOWHERE),
            RawBsonRef::Document(inner) => {
                // `{db: …, coll: …}` is a name as well.
                let named = names_a_collection(name).or(is_the_name.then_some("coll"));
                copy.append(key, renamed(inner, named, level + 1)?);
            }
            RawBsonRef::Array(items) => {
                let mut all = RawArrayBuf::new();
                for item in items {
                    match item.ok()? {
                        RawBsonRef::Document(inner) => all.push(renamed(inner, None, level + 1)?),
                        item => all.push(item),
                    }
                }
                copy.append(key, all);
            }
            value => copy.append(key, value),
        }
    }
    Some(copy)
}

/// See [`DocumentDriver::searched`](qd_driver::DocumentDriver::searched).
pub(crate) fn searched(read: &DocumentRead) -> Option<DocumentQuery> {
    let (filter, order) = match read {
        DocumentRead::Find { filter, order } => (filter.clone()?, order.clone()),
        DocumentRead::Pipeline(stages) => {
            let mut stages = stages.iter().map_while(|stage| {
                let (name, value) = document(stage).ok()?.iter().next()?.ok()?;
                Some((name.as_str(), value)).filter(|(name, _)| *name != "$group")
            });
            let (first, RawBsonRef::Document(filter)) = stages.next()? else {
                return None;
            };
            if first != "$match" {
                return None;
            }
            let mut order = Vec::new();
            for (at, (name, value)) in stages.enumerate() {
                match (name, value) {
                    ("$sort", RawBsonRef::Document(sort)) if at == 0 => order = sorts(sort)?,
                    // A first few are found without reading everything.
                    ("$limit", _) if order.is_empty() => return None,
                    // The server may move these to the start.
                    ("$match" | "$sort" | "$geoNear", _) => return None,
                    _ => {}
                }
            }
            (DocumentBytes(filter.as_bytes().to_vec()), order)
        }
    };
    let mut conditions = document(&filter).ok()?.iter().peekable();
    conditions.peek()?;
    let compares_a_key =
        conditions.all(|it| it.is_ok_and(|(key, _)| !key.as_str().starts_with('$')));
    compares_a_key.then_some(DocumentQuery {
        read: DocumentRead::Find {
            filter: Some(filter),
            order,
        },
        limit: None,
    })
}

fn sorts(sort: &RawDocument) -> Option<Vec<DocumentOrder>> {
    let order = sort.iter().map(|entry| {
        let (key, value) = entry.ok()?;
        let descending = match value {
            RawBsonRef::Int32(1) | RawBsonRef::Int64(1) | RawBsonRef::Double(1.0) => false,
            RawBsonRef::Int32(-1) | RawBsonRef::Int64(-1) | RawBsonRef::Double(-1.0) => true,
            _ => return None,
        };
        Some(DocumentOrder {
            path: key.as_str().split('.').map(str::to_owned).collect(),
            descending,
        })
    });
    order.collect()
}

#[cfg(test)]
mod tests {
    use bson::rawdoc;

    use super::*;

    fn pipeline(stages: &[RawDocumentBuf]) -> DocumentRead {
        let stages = stages
            .iter()
            .map(|it| DocumentBytes(it.as_bytes().to_vec()));
        DocumentRead::Pipeline(stages.collect())
    }

    #[test]
    fn no_collection_keeps_its_name() {
        let inner = rawdoc! { "$match": { "from": "kept", "coll": "kept" } };
        let read = pipeline(&[
            inner.clone(),
            rawdoc! { "$unionWith": "real" },
            rawdoc! { "$unionWith": { "coll": "real", "coll": "real", "pipeline": [
                inner.clone(), { "$unionWith": "real" }
            ] } },
            rawdoc! { "$lookup": { "from": "real", "as": "from", "localField": "a", "pipeline": [
                { "$lookup": { "from": { "db": "other", "coll": "real" }, "as": "x" } }
            ] } },
            rawdoc! { "$facet": { "a": [{ "$graphLookup": { "from": "real", "as": "x" } }],
            "b": [{ "$unionWith": { "coll": "real" } }] } },
            rawdoc! { "$rankFusion": { "input": { "pipelines": { "a": [
                { "$unionWith": "real" }, { "$laterStage": { "in": [{ "$unionWith": "real" }] } }
            ] } } } },
        ]);
        let DocumentRead::Pipeline(stages) = elsewhere(&read).unwrap() else {
            panic!("no pipeline");
        };
        // The display of a document leaves out a key that is there twice.
        let bytes: Vec<u8> = stages.iter().flat_map(|stage| stage.0.clone()).collect();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("real"), "{text}");
        assert_eq!(text.matches(NOWHERE).count(), 10, "{text}");
        assert_eq!(document(&stages[0]).unwrap(), &*inner);
        let lookup = document(&stages[3])
            .unwrap()
            .get_document("$lookup")
            .unwrap();
        assert_eq!(lookup.get_str("as").unwrap(), "from");

        let find = DocumentRead::Find {
            filter: Some(DocumentBytes(rawdoc! { "a": 1 }.into_bytes())),
            order: Vec::new(),
        };
        assert_eq!(elsewhere(&find).unwrap(), find);
        let broken = DocumentRead::Pipeline(vec![DocumentBytes(vec![1, 2, 3])]);
        assert!(elsewhere(&broken).is_err());
    }

    #[test]
    fn only_a_search_an_index_can_help_is_asked_about() {
        let filter = |filter: RawDocumentBuf| DocumentRead::Find {
            filter: Some(DocumentBytes(filter.into_bytes())),
            order: Vec::new(),
        };
        let paid = || rawdoc! { "$match": { "status": "paid" } };
        let by_total = || rawdoc! { "$sort": { "at.total": -1, "n": 1_i64 } };
        let limit = || rawdoc! { "$limit": 5 };
        let group = || rawdoc! { "$group": { "_id": "$a" } };
        let found = |read: &DocumentRead| {
            let DocumentQuery {
                read: DocumentRead::Find { filter, order },
                limit: None,
            } = searched(read)?
            else {
                panic!("a read of another kind");
            };
            let filter = document(filter.as_ref().unwrap()).unwrap().to_owned();
            Some((filter, order.len()))
        };
        let status = rawdoc! { "status": "paid" };
        for (read, order) in [
            (filter(status.clone()), 0),
            (pipeline(&[paid()]), 0),
            (pipeline(&[paid(), group(), paid(), limit()]), 0),
            (pipeline(&[paid(), by_total(), limit(), group()]), 2),
        ] {
            assert_eq!(found(&read), Some((status.clone(), order)), "{read:?}");
        }
        for read in [
            DocumentRead::default(),
            filter(rawdoc! {}),
            filter(rawdoc! { "a": 1, "$expr": { "$toInt": "$note" } }),
            filter(rawdoc! { "a": 1, "$or": [{ "_id": 1 }, { "_id": 2 }] }),
            filter(rawdoc! { "$where": "throw this.note" }),
            pipeline(&[]),
            pipeline(&[group()]),
            pipeline(&[by_total()]),
            pipeline(&[paid(), limit()]),
            pipeline(&[paid(), paid()]),
            pipeline(&[paid(), rawdoc! { "$unwind": "$items" }, by_total()]),
            pipeline(&[
                paid(),
                rawdoc! { "$sort": { "a": { "$meta": "textScore" } } },
            ]),
            pipeline(&[rawdoc! { "$match": { "$expr": true } }]),
            pipeline(&[rawdoc! { "$match": 5 }]),
        ] {
            assert_eq!(found(&read), None, "{read:?}");
        }
    }
}
