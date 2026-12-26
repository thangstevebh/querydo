//! Documents to columns: `_id`, a column per top-level key of the first batch, the keys chosen
//! inside an object, `other keys` last.

use std::collections::HashMap;
use std::sync::Arc;

use bson::raw::RawElement;
use bson::{RawBsonRef, RawDocument};
use qd_core::{DocumentBatch, DocumentColumn, DocumentIndex, Value};

use crate::notation::typed::{push_element, push_entries, push_items};
use crate::value::{MOST_LEVELS, cell, entry, json, kind};

/// The most key columns; the rest go into `other keys`.
const MOST_KEYS: usize = 100;
const ID: &str = "_id";
/// Enough documents to know the keys, and the most keys told: some collections have a key for each
/// user or day.
const LOOKED_AT: usize = 200;
const MOST_NAMED: usize = 1_000;

#[derive(Default)]
struct Met {
    key: String,
    times: usize,
    kinds: Vec<&'static str>,
}

/// From the first batch. The keys of an index always have a column, seen or not.
pub(crate) fn columns(first: &DocumentBatch, indexes: &[DocumentIndex]) -> Vec<DocumentColumn> {
    let mut met: Vec<Met> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut find = |met: &mut Vec<Met>, key: &str| match at.get(key) {
        Some(at) => *at,
        None => {
            met.push(Met {
                key: key.to_owned(),
                ..Met::default()
            });
            at.insert(key.to_owned(), met.len() - 1);
            met.len() - 1
        }
    };
    for document in first.iter() {
        for element in elements(document) {
            let at = find(&mut met, element.key().as_str());
            met[at].times += 1;
            note(&mut met[at].kinds, kind(&element));
        }
    }
    let keys = indexes.iter().flat_map(|index| &index.keys);
    let indexed: Vec<usize> = keys
        .filter(|key| !key.path.contains(['.', '$']))
        .map(|key| find(&mut met, &key.path))
        .collect();

    let always = |at: usize| met[at].key == ID || indexed.contains(&at);
    let mut kept: Vec<usize> = (0..met.len()).collect();
    // The most frequent first, and those met first among equals.
    kept.sort_by_key(|at| (!always(*at), std::cmp::Reverse(met[*at].times)));
    let room = MOST_KEYS.max(kept.iter().filter(|at| always(**at)).count());
    kept.truncate(room);
    kept.sort_by_key(|at| (met[*at].key != ID, *at));

    let mut columns: Vec<_> = kept
        .into_iter()
        .map(|at| made(vec![met[at].key.clone()], &met[at].kinds, indexes))
        .collect();
    columns.push(DocumentColumn {
        path: None,
        type_name: "object".to_owned(),
        indexed: false,
    });
    columns
}

/// The keys a filter can name, those inside objects after the key of the object, in the order the
/// documents have them; then the keys of an index not met.
pub(crate) fn keys(read: &[Arc<DocumentBatch>], indexes: &[DocumentIndex]) -> Vec<DocumentColumn> {
    let mut met = Named::default();
    let documents = read.iter().flat_map(|batch| batch.iter());
    for document in documents.take(LOOKED_AT) {
        if let Ok(document) = RawDocument::from_bytes(document) {
            met.document(document, "", 0);
        }
    }
    let of_indexes = indexes.iter().flat_map(|index| &index.keys);
    for key in of_indexes.filter(|key| !key.path.contains('$')) {
        met.at(&key.path);
    }
    let path = |name: &str| name.split('.').map(str::to_owned).collect();
    let keys = met.keys.iter();
    keys.map(|met| made(path(&met.key), &met.kinds, indexes))
        .collect()
}

#[derive(Default)]
struct Named {
    keys: Vec<Met>,
    at: HashMap<String, usize>,
}

impl Named {
    fn at(&mut self, name: &str) -> Option<&mut Met> {
        let at = match self.at.get(name) {
            Some(at) => *at,
            None if self.keys.len() == MOST_NAMED => return None,
            None => {
                self.keys.push(Met {
                    key: name.to_owned(),
                    ..Met::default()
                });
                self.at.insert(name.to_owned(), self.keys.len() - 1);
                self.keys.len() - 1
            }
        };
        self.keys.get_mut(at)
    }

    /// `outer` is the name of the object with its dot.
    fn document(&mut self, document: &RawDocument, outer: &str, level: usize) {
        for element in document.iter_elements().map_while(Result::ok) {
            let key = element.key().as_str();
            // No filter can name these.
            if key.is_empty() || key.contains('.') || (level == 0 && key.starts_with('$')) {
                continue;
            }
            let name = format!("{outer}{key}");
            let Some(met) = self.at(&name) else {
                continue;
            };
            note(&mut met.kinds, kind(&element));
            if level == MOST_LEVELS {
                continue;
            }
            match element.value() {
                Ok(RawBsonRef::Document(inner)) => {
                    self.document(inner, &format!("{name}."), level + 1);
                }
                // The way of a key goes into the objects of an array.
                Ok(RawBsonRef::Array(items)) => {
                    for item in items.iter_elements().map_while(Result::ok) {
                        if let Ok(RawBsonRef::Document(inner)) = item.value() {
                            self.document(inner, &format!("{name}."), level + 1);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// A column for one key, also one inside an object, from the documents of `read`.
pub(crate) fn column(
    read: &[Arc<DocumentBatch>],
    path: &[String],
    indexes: &[DocumentIndex],
) -> DocumentColumn {
    let mut kinds = Vec::new();
    for document in read.iter().flat_map(|batch| batch.iter()) {
        match find(document, path) {
            Some(Found::One(element)) => note(&mut kinds, kind(&element)),
            Some(Found::Many(_)) => note(&mut kinds, "array"),
            None => {}
        }
    }
    made(path.to_vec(), &kinds, indexes)
}

fn made(path: Vec<String>, kinds: &[&str], indexes: &[DocumentIndex]) -> DocumentColumn {
    // An index names a path with dots, so a key with one in its own name has none.
    let name = (!path.iter().any(|key| key.contains('.'))).then(|| path.join("."));
    let indexed = name.is_some_and(|name| {
        indexes
            .iter()
            .filter(|index| !index.hidden)
            .any(|index| index.keys.first().is_some_and(|key| key.path == name))
    });
    DocumentColumn {
        path: Some(path),
        type_name: kinds_name(kinds).to_owned(),
        indexed,
    }
}

fn note(kinds: &mut Vec<&'static str>, kind: &'static str) {
    if !kinds.contains(&kind) {
        kinds.push(kind);
    }
}

/// `null` counts only when nothing else was seen, and numbers of several sizes are the widest.
fn kinds_name<'a>(kinds: &[&'a str]) -> &'a str {
    let values: Vec<&str> = kinds
        .iter()
        .filter(|kind| **kind != "null")
        .copied()
        .collect();
    let all = |of: &[&str]| values.iter().all(|kind| of.contains(kind));
    match values[..] {
        [] => kinds.first().copied().unwrap_or_default(),
        [kind] => kind,
        _ if all(&["int", "long"]) => "long",
        _ if all(&["int", "long", "double"]) => "double",
        // It holds every whole number, and not every double.
        _ if all(&["int", "long", "decimal"]) => "decimal",
        _ => "mixed",
    }
}

/// The cells of `document`, in the order of `columns`.
pub(crate) fn row(document: &[u8], columns: &[DocumentColumn]) -> Vec<Option<Value>> {
    let object = |entries: Vec<Option<RawElement<'_>>>| {
        let mut out = String::from("{");
        for (at, element) in entries.iter().enumerate() {
            if at > 0 {
                out.push(',');
            }
            entry(&mut out, element.as_ref(), 0);
        }
        out.push('}');
        Value::Json(out)
    };
    row_of(document, columns, cell, object, |found| {
        Value::Json(list(&found))
    })
}

/// The same cells in the notation of a filter.
pub(crate) fn typed_row(document: &[u8], columns: &[DocumentColumn]) -> Vec<Option<String>> {
    let written = |write: &dyn Fn(&mut String)| {
        let mut out = String::new();
        write(&mut out);
        out
    };
    row_of(
        document,
        columns,
        |element| written(&|out| push_element(out, element, 0)),
        |entries| written(&|out| push_entries(out, entries.iter().cloned(), 0)),
        |found| written(&|out| push_items(out, found.iter().cloned(), 0)),
    )
}

fn row_of<'a, T: Clone>(
    document: &'a [u8],
    columns: &[DocumentColumn],
    one: impl Fn(&RawElement<'a>) -> T,
    object: impl Fn(Vec<Option<RawElement<'a>>>) -> T,
    list: impl Fn(Vec<RawElement<'a>>) -> T,
) -> Vec<Option<T>> {
    let mut row = vec![None; columns.len()];
    let mut rest = Vec::new();
    let mut next = 0;
    let own =
        |at: usize, key: &str| matches!(columns[at].path.as_deref(), Some([own]) if own == key);
    for element in entries(document) {
        // Documents of one collection mostly have their keys in one order.
        let at = element.as_ref().and_then(|element| {
            let key = element.key().as_str();
            let ahead = next..columns.len();
            ahead.chain(0..next).find(|at| own(*at, key))
        });
        match (at, &element) {
            // A key may be there twice, and the second one is shown with the others.
            (Some(at), Some(element)) if row[at].is_none() => {
                row[at] = Some(one(element));
                next = at + 1;
            }
            _ => rest.push(element),
        }
    }
    let mut rest = (!rest.is_empty()).then_some(rest);
    for (at, column) in columns.iter().enumerate() {
        match column.path.as_deref() {
            None => row[at] = rest.take().map(&object),
            Some([_]) => {}
            Some(path) => {
                row[at] = find(document, path).map(|found| match found {
                    Found::One(element) => one(&element),
                    Found::Many(elements) => list(elements),
                });
            }
        }
    }
    row
}

fn list(elements: &[RawElement<'_>]) -> String {
    let mut out = String::from("[");
    for (at, element) in elements.iter().enumerate() {
        if at > 0 {
            out.push(',');
        }
        json(&mut out, element, 1);
    }
    out.push(']');
    out
}

pub(crate) enum Found<'a> {
    One(RawElement<'a>),
    /// Inside an array: those of its objects that have the key.
    Many(Vec<RawElement<'a>>),
}

pub(crate) fn find<'a>(document: &'a [u8], path: &[String]) -> Option<Found<'a>> {
    let document = RawDocument::from_bytes(document).ok()?;
    let mut found = Vec::new();
    let many = walk(document, path, &mut found);
    match many {
        _ if found.is_empty() => None,
        true => Some(Found::Many(found)),
        false => found.pop().map(Found::One),
    }
}

/// Whether the way went through an array, as the server's own paths do: into the objects of an
/// array, not into arrays inside it.
fn walk<'a>(document: &'a RawDocument, path: &[String], found: &mut Vec<RawElement<'a>>) -> bool {
    let Some((key, rest)) = path.split_first() else {
        return false;
    };
    let elements = document.iter_elements().map_while(Result::ok);
    let Some(element) = elements.into_iter().find(|it| it.key().as_str() == key) else {
        return false;
    };
    if rest.is_empty() {
        found.push(element);
        return false;
    }
    match element.value() {
        Ok(RawBsonRef::Document(inner)) => walk(inner, rest, found),
        Ok(RawBsonRef::Array(items)) => {
            for item in items.iter_elements().flatten() {
                if let Ok(RawBsonRef::Document(item)) = item.value() {
                    walk(item, rest, found);
                }
            }
            true
        }
        _ => false,
    }
}

fn elements(document: &[u8]) -> impl Iterator<Item = RawElement<'_>> {
    entries(document).flatten()
}

/// `None` once, at the end, when the rest of the document cannot be read.
fn entries(document: &[u8]) -> impl Iterator<Item = Option<RawElement<'_>>> {
    let document = RawDocument::from_bytes(document).ok();
    document
        .into_iter()
        .flat_map(|document| document.iter_elements().map(Result::ok))
}

#[cfg(test)]
mod tests {
    use bson::{Document, RawDocumentBuf, doc};
    use qd_core::{DocumentBytes, IndexKey, KeyOrder};

    use super::*;

    fn batch(documents: &[Document]) -> DocumentBatch {
        let mut bytes = Vec::new();
        let mut at = Vec::new();
        for document in documents {
            let start = bytes.len() as u32;
            bytes.extend(RawDocumentBuf::try_from(document).unwrap().into_bytes());
            at.push(start..bytes.len() as u32);
        }
        DocumentBatch::new(bytes, at).unwrap()
    }

    fn index(keys: &[&str]) -> DocumentIndex {
        DocumentIndex {
            name: keys.join("_"),
            keys: keys
                .iter()
                .map(|path| IndexKey {
                    path: (*path).to_owned(),
                    order: KeyOrder::Ascending,
                })
                .collect(),
            unique: false,
            sparse: false,
            hidden: false,
            partial: false,
            expires_after_seconds: None,
            raw: DocumentBytes(Vec::new()),
        }
    }

    fn path(keys: &[&str]) -> Vec<String> {
        keys.iter().map(|key| (*key).to_owned()).collect()
    }

    fn described(columns: &[DocumentColumn]) -> Vec<String> {
        let words = |column: &DocumentColumn| {
            let index = if column.indexed { " · index" } else { "" };
            format!("{} {}{index}", column.name(), column.type_name)
        };
        columns.iter().map(words).collect()
    }

    fn cells(document: Document, columns: &[DocumentColumn]) -> Vec<String> {
        let all = batch(&[document]);
        row(all.get(0).unwrap(), columns)
            .iter()
            .map(|cell| match cell {
                None => "-".to_owned(),
                Some(value) => qd_core::value_text(value, &mut String::new()).to_owned(),
            })
            .collect()
    }

    #[test]
    fn columns_are_the_keys_met_then_those_of_an_index() {
        let first = batch(&[
            doc! { "n": 1, "_id": 1, "coupon": null, "x": "a" },
            doc! { "_id": 2_i64, "n": 2_i64, "coupon": null, "x": true },
            doc! { "_id": 2, "n": 2.5, "late": null },
            doc! { "late": "yes" },
        ]);
        let mut hidden = index(&["n"]);
        hidden.hidden = true;
        let indexes = [
            index(&["_id"]),
            index(&["late", "n"]),
            hidden,
            index(&["unseen"]),
            index(&["address.city"]),
            index(&["$**"]),
        ];
        assert_eq!(
            described(&columns(&first, &indexes)),
            [
                "_id long · index",
                "n double",
                "coupon null",
                "x mixed",
                "late string · index",
                "unseen  · index",
                "other keys object",
            ]
        );
        assert_eq!(
            described(&columns(&DocumentBatch::default(), &[])),
            ["other keys object"]
        );
    }

    #[test]
    fn at_most_100_keys_and_the_frequent_ones_stay() {
        let mut wide = Document::new();
        for at in 0..150 {
            wide.insert(format!("k{at}"), at);
        }
        wide.insert("_id", 1);
        let first = batch(&[wide.clone(), doc! { "k149": 1 }]);
        let found = columns(&first, &[index(&["k140"])]);
        assert_eq!(found.len(), MOST_KEYS + 1);
        let names: Vec<_> = found.iter().map(DocumentColumn::name).collect();
        assert_eq!(names[..3], ["_id", "k0", "k1"]);
        assert_eq!(names[97..], ["k96", "k140", "k149", "other keys"]);
        let row = cells(wide, &found);
        assert_eq!(row[99], "149");
        assert!(
            row[100].starts_with(r#"{"k97":97,"k98":98,"#),
            "{}",
            row[100]
        );
    }

    #[test]
    fn a_missing_key_is_not_a_null() {
        let first = batch(&[doc! { "_id": 1, "a": 1, "b": 2 }]);
        let all = columns(&first, &[]);
        assert_eq!(
            cells(doc! { "_id": 1, "b": null }, &all),
            ["1", "-", "NULL", "-"]
        );
        assert_eq!(
            cells(doc! { "z": [1], "b": "", "_id": 3, "y": null }, &all),
            ["3", "-", "", r#"{"z":[1],"y":null}"#]
        );
        assert_eq!(cells(doc! {}, &all), ["-", "-", "-", "-"]);
    }

    #[test]
    fn a_key_there_twice_loses_neither_value() {
        let all = columns(&batch(&[doc! { "a": 1 }]), &[]);
        let mut twice = RawDocumentBuf::new();
        twice.append(bson::cstr!("a"), 1);
        twice.append(bson::cstr!("a"), 2);
        let row = row(twice.as_bytes(), &all);
        assert_eq!(
            row,
            [Some(Value::Int(1)), Some(Value::Json(r#"{"a":2}"#.into()))]
        );
    }

    #[test]
    fn a_key_inside_is_a_column_and_arrays_give_all_they_hold() {
        let one = doc! {
            "_id": 1, "address": { "city": "Hue", "a.b": 1 }, "a.b": 2,
            "items": [{ "sku": "S1", "n": 1 }, { "n": 2 }, [{ "sku": "no" }], { "sku": "S3" }],
        };
        let other = doc! { "_id": 2, "address": "none", "items": [] };
        // The key may be in a later batch only.
        let read = [&other, &one].map(|document| Arc::new(batch(std::slice::from_ref(document))));
        let indexes = [index(&["address.city"]), index(&["a.b"])];
        let all: Vec<_> = [
            &["address", "city"][..],
            &["items", "sku"],
            &["address", "a.b"],
            &["a.b"],
            &["a", "b"],
            &["address", "city", "deeper"],
        ]
        .iter()
        .map(|keys| column(&read, &path(keys), &indexes))
        .collect();
        assert_eq!(
            described(&all),
            [
                "address.city string · index",
                "items.sku array",
                "address › a.b int",
                "a.b int",
                "a.b  · index",
                "address.city.deeper ",
            ]
        );
        assert_eq!(
            cells(one, &all),
            ["Hue", r#"["S1","S3"]"#, "1", "2", "-", "-"]
        );
        assert_eq!(cells(other, &all), ["-"; 6]);
    }

    #[test]
    fn the_keys_a_filter_names_go_into_objects_and_arrays() {
        let read = [
            doc! {
                "_id": 1, "address": { "city": "Hue", "geo": { "lat": 1.5 }, "a.b": 1 }, "a.b": 2,
                "$x": 1, "": 1,
                "items": [{ "sku": "S1", "n": 1 }, 5, { "n": 2.5, "$x": 1 }],
            },
            doc! { "_id": 2, "address": null, "tags": ["new"], "coupon": null },
        ]
        .map(|document| Arc::new(batch(&[document])));
        let indexes = [
            index(&["_id"]),
            index(&["address.city"]),
            index(&["seen.never"]),
            index(&["$**"]),
        ];
        assert_eq!(
            described(&keys(&read, &indexes)),
            [
                "_id int · index",
                "address object",
                "address.city string · index",
                "address.geo object",
                "address.geo.lat double",
                "items array",
                "items.sku string",
                "items.n double",
                "items.$x int",
                "tags array",
                "coupon null",
                "seen.never  · index",
            ]
        );
        assert_eq!(keys(&[], &[]), []);
        assert_eq!(keys(&[Arc::default()], &[]), []);
    }

    #[test]
    fn a_collection_with_a_key_for_each_user_names_some() {
        let document = |of: usize| {
            let users = (0..600).map(|at| (format!("u{of}_{at}"), 1.into()));
            Arc::new(batch(&[doc! { "users": Document::from_iter(users) }]))
        };
        let read: Vec<_> = (0..300).map(document).collect();
        let started = std::time::Instant::now();
        assert_eq!(keys(&read, &[index(&["late"])]).len(), MOST_NAMED);
        assert!(started.elapsed().as_secs() < 2);
    }

    #[test]
    fn bytes_that_are_no_document_have_no_cells() {
        let all = columns(&batch(&[doc! { "a": 1 }]), &[]);
        assert_eq!(row(b"", &all), [None, None]);
        assert_eq!(row(&[9; 40], &all), [None, None]);
    }
}
