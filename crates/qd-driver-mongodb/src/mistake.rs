//! A filter that compares text with a key of ObjectIds: `{customer_id: '650…'}`. The server finds
//! nothing, and says nothing of it.

use std::ops::Range;

use bson::RawBson;
use qd_core::{DocumentColumn, MistakenKey};

use crate::condition::{GROUPS, Kind, key};
use crate::notation::names::object_id;
use crate::notation::{self, Entry, Node, Tree};

/// Of the kinds of `columns` only `objectId` is looked at.
pub(crate) fn mistaken_key(text: &str, columns: &[DocumentColumn]) -> Option<MistakenKey> {
    let ids: Vec<String> = columns
        .iter()
        .filter(|column| Kind::of(column) == Kind::ObjectId)
        .filter_map(key)
        .collect();
    let root = notation::filter(text).ok()?.root?;
    let mut found = Vec::new();
    look(&root.entries, &ids, &mut found);
    let (key, _) = found.first()?;
    let mut fixed = text.to_owned();
    // From the end, so that the places before stay true.
    for (_, text) in found.iter().rev() {
        if let Some((at, id)) = text {
            fixed.replace_range(at.clone(), &format!("ObjectId('{id}')"));
        }
    }
    Some(MistakenKey {
        key: (*key).to_owned(),
        holds: "ObjectId",
        fixed: (fixed != text).then_some(fixed),
    })
}

/// The key, and where its text stands with the id it is.
type Compared<'a> = (&'a str, Option<(Range<usize>, String)>);

fn look<'a>(entries: &'a [Entry], ids: &[String], found: &mut Vec<Compared<'a>>) {
    for entry in entries {
        if ids.contains(&entry.key) {
            compared(&entry.key, &entry.value, found);
        } else if GROUPS.contains(&entry.key.as_str())
            && let Tree::Array(items) = &entry.value.tree
        {
            for item in items {
                if let Tree::Object(entries) = &item.tree {
                    look(entries, ids, found);
                }
            }
        }
    }
}

fn compared<'a>(key: &'a str, value: &Node, found: &mut Vec<Compared<'a>>) {
    match &value.tree {
        Tree::Value(RawBson::String(text)) => {
            let id = object_id(text).map(|id| (value.at.clone(), id.to_hex()));
            found.push((key, id));
        }
        Tree::Value(RawBson::RegularExpression(_)) => found.push((key, None)),
        Tree::Object(entries) => {
            for entry in entries {
                match (entry.key.as_str(), &entry.value.tree) {
                    ("$in" | "$nin" | "$all", Tree::Array(items)) => {
                        items.iter().for_each(|item| compared(key, item, found));
                    }
                    ("$eq" | "$ne" | "$gt" | "$gte" | "$lt" | "$lte" | "$not", _) => {
                        compared(key, &entry.value, found);
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "650000000000000000007919";

    fn columns() -> Vec<DocumentColumn> {
        [
            ("_id", "objectId"),
            ("customer_id", "objectId"),
            ("shop.id", "objectId"),
            ("sku", "string"),
            ("ref", "mixed"),
        ]
        .map(|(path, type_name)| DocumentColumn {
            path: Some(path.split('.').map(str::to_owned).collect()),
            type_name: type_name.to_owned(),
            indexed: false,
        })
        .to_vec()
    }

    /// The key, and the filter with ObjectIds in it.
    fn found(text: &str) -> Option<(String, Option<String>)> {
        let found = mistaken_key(&text.replace("ID", ID), &columns())?;
        let fixed = found.fixed.map(|text| text.replace(ID, "ID"));
        Some((found.key, fixed))
    }

    #[test]
    fn an_id_written_as_text_is_found_and_put_right() {
        for (text, key, fixed) in [
            (
                "{customer_id: 'ID'}",
                "customer_id",
                "{customer_id: ObjectId('ID')}",
            ),
            (
                "{\n  sku: 'ID', // stays\n  _id: \"ID\"\n}",
                "_id",
                "{\n  sku: 'ID', // stays\n  _id: ObjectId('ID')\n}",
            ),
            (
                "{'shop.id': {$in: ['ID', ObjectId('ID'), 'ID']}}",
                "shop.id",
                "{'shop.id': {$in: [ObjectId('ID'), ObjectId('ID'), ObjectId('ID')]}}",
            ),
            (
                "{$or: [{_id: {$eq: 'ID'}}, {$and: [{customer_id: 'ID'}]}]}",
                "_id",
                "{$or: [{_id: {$eq: ObjectId('ID')}}, {$and: [{customer_id: ObjectId('ID')}]}]}",
            ),
        ] {
            assert_eq!(
                found(text),
                Some((key.into(), Some(fixed.into()))),
                "{text}"
            );
        }
        let upper = mistaken_key("{_id: '65000000000000000000ABCD'}", &columns()).unwrap();
        assert_eq!(
            upper.fixed.as_deref(),
            Some("{_id: ObjectId('65000000000000000000abcd')}")
        );
        assert_eq!(upper.holds, "ObjectId");
    }

    #[test]
    fn text_that_is_no_id_is_told_and_left() {
        for text in [
            "{_id: 'x'}",
            "{_id: ''}",
            "{_id: /^65/}",
            "{_id: {$gt: '65'}}",
        ] {
            assert_eq!(found(text), Some(("_id".into(), None)), "{text}");
        }
        assert_eq!(
            found("{_id: {$in: ['x', 'ID']}}"),
            Some((
                "_id".into(),
                Some("{_id: {$in: ['x', ObjectId('ID')]}}".into())
            ))
        );
    }

    #[test]
    fn other_filters_have_no_such_mistake() {
        for text in [
            "",
            "{}",
            "{customer_id: ObjectId('ID')}",
            "{customer_id: null}",
            "{customer_id: 5}",
            "{customer_id: {$type: 'string'}}",
            "{customer_id: {$exists: true}}",
            "{sku: 'ID'}",
            "{ref: 'ID'}",
            "{other: 'ID'}",
            "{shop: {id: 'ID'}}",
            "{customer_id: 'ID'",
        ] {
            assert_eq!(found(text), None, "{text}");
        }
    }
}
