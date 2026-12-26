//! The keys of some documents, for one who may not see the values: an AI agent.

use std::collections::{HashMap, HashSet};

use bson::raw::RawElement;
use bson::{RawBsonRef, RawDocument};
use qd_core::{DocumentBatch, SeenKey, SeenKeys, may_be_data};

use crate::value::{MOST_LEVELS, kind};

/// An object with more different keys than this has data for keys: a user, a day, a product each.
const MOST_IN_ONE: usize = 50;

pub(crate) fn keys(read: &[DocumentBatch]) -> SeenKeys {
    let mut different = HashSet::new();
    let mut all = Keys::default();
    for bytes in read.iter().flat_map(DocumentBatch::iter) {
        if different.insert(bytes)
            && let Ok(document) = RawDocument::from_bytes(bytes)
        {
            all.add(document, different.len(), 0);
        }
    }
    let documents = different.len();
    // A document may have many keys of its own, where data for keys differs from one to the next.
    if all.named.len() > MOST_IN_ONE {
        all.hide(|key| key.documents * 2 < documents);
    }
    SeenKeys {
        documents,
        keys: all.told(true),
    }
}

/// Those of the objects at one place of the documents.
#[derive(Default)]
struct Keys {
    named: Vec<(String, Key)>,
    at: HashMap<String, usize>,
    /// The keys whose names are not told, as one.
    hidden: Option<Box<Key>>,
    /// No name here is told any more.
    all_hidden: bool,
}

#[derive(Default)]
struct Key {
    kinds: Vec<&'static str>,
    items: Vec<&'static str>,
    documents: usize,
    /// The number of the last document that has it.
    last: usize,
    inside: Keys,
}

impl Keys {
    fn add(&mut self, object: &RawDocument, number: usize, level: usize) {
        for element in object.iter_elements().map_while(Result::ok) {
            let name = element.key().as_str();
            // No filter can name the ones with a dollar.
            let key = if level == 0 && name.starts_with('$') {
                self.hidden()
            } else {
                self.key(name, level == 0)
            };
            key.add(&element, number, level);
        }
    }

    fn key(&mut self, name: &str, of_the_document: bool) -> &mut Key {
        if self.all_hidden || may_be_data(name) {
            return self.hidden();
        }
        let at = match self.at.get(name) {
            Some(at) => *at,
            None if self.named.len() == MOST_IN_ONE && !of_the_document => {
                self.all_hidden = true;
                self.hide(|_| true);
                return self.hidden();
            }
            None => {
                self.named.push((name.to_owned(), Key::default()));
                self.at.insert(name.to_owned(), self.named.len() - 1);
                self.named.len() - 1
            }
        };
        &mut self.named[at].1
    }

    fn hidden(&mut self) -> &mut Key {
        self.hidden.get_or_insert_default()
    }

    fn hide(&mut self, which: impl Fn(&Key) -> bool) {
        self.at.clear();
        for (name, key) in std::mem::take(&mut self.named) {
            if which(&key) {
                self.hidden().join(key);
            } else {
                self.at.insert(name.clone(), self.named.len());
                self.named.push((name, key));
            }
        }
    }

    fn join(&mut self, other: Self) {
        for (name, key) in other.named {
            self.key(&name, false).join(key);
        }
        if let Some(key) = other.hidden {
            self.hidden().join(*key);
        }
        if other.all_hidden && !self.all_hidden {
            self.all_hidden = true;
            self.hide(|_| true);
        }
    }

    fn told(self, counted: bool) -> Vec<SeenKey> {
        let named = self.named.into_iter();
        let named = named.map(|(name, key)| key.told(Some(name), counted));
        let hidden = self.hidden.map(|key| key.told(None, false));
        named.chain(hidden).collect()
    }
}

impl Key {
    fn add(&mut self, element: &RawElement<'_>, number: usize, level: usize) {
        if self.last != number {
            self.last = number;
            self.documents += 1;
        }
        note(&mut self.kinds, kind(element));
        if level == MOST_LEVELS {
            return;
        }
        match element.value() {
            Ok(RawBsonRef::Document(object)) => self.inside.add(object, number, level + 1),
            // The way of a key goes into the objects of an array.
            Ok(RawBsonRef::Array(items)) => {
                for item in items.iter_elements().map_while(Result::ok) {
                    note(&mut self.items, kind(&item));
                    if let Ok(RawBsonRef::Document(object)) = item.value() {
                        self.inside.add(object, number, level + 1);
                    }
                }
            }
            _ => {}
        }
    }

    fn join(&mut self, other: Self) {
        for kind in other.kinds {
            note(&mut self.kinds, kind);
        }
        for kind in other.items {
            note(&mut self.items, kind);
        }
        self.inside.join(other.inside);
    }

    fn told(self, name: Option<String>, counted: bool) -> SeenKey {
        SeenKey {
            name,
            kinds: self.kinds,
            items: self.items,
            documents: counted.then_some(self.documents),
            inside: self.inside.told(counted),
        }
    }
}

fn note(kinds: &mut Vec<&'static str>, kind: &'static str) {
    if !kinds.contains(&kind) {
        kinds.push(kind);
    }
}

#[cfg(test)]
mod tests {
    use bson::{Bson, Document, doc};

    use super::*;

    fn batch(documents: &[Document]) -> DocumentBatch {
        let (mut bytes, mut at) = (Vec::new(), Vec::new());
        for document in documents {
            let start = bytes.len() as u32;
            bytes.extend(document.to_vec().unwrap());
            at.push(start..bytes.len() as u32);
        }
        DocumentBatch::new(bytes, at).unwrap()
    }

    /// `a.b: int|null 3`, with `*` for the keys not named.
    fn seen(documents: &[Document]) -> Vec<String> {
        fn write(keys: &[SeenKey], outer: &str, out: &mut Vec<String>) {
            for key in keys {
                let name = format!("{outer}{}", key.name.as_deref().unwrap_or("*"));
                let mut line = format!("{name}: {}", key.kinds.join("|"));
                if !key.items.is_empty() {
                    line.push_str(&format!(" of {}", key.items.join("|")));
                }
                if let Some(documents) = key.documents {
                    line.push_str(&format!(" {documents}"));
                }
                out.push(line);
                write(&key.inside, &format!("{name}."), out);
            }
        }
        let mut out = Vec::new();
        write(&keys(&[batch(documents)]).keys, "", &mut out);
        out
    }

    #[test]
    fn keys_have_their_kinds_and_how_many_documents_have_them() {
        let documents = [
            doc! { "_id": 1, "total": 5, "address": { "city": "Hue", "geo": { "lat": 1.5 } } },
            doc! { "_id": 2, "total": "five", "coupon": Bson::Null, "tags": ["a", 1],
            "items": [{ "sku": "x" }, { "sku": 7, "gift": true }, { "sku": "y" }, [{ "no": 1 }]] },
            doc! { "_id": 3, "coupon": "TET", "tags": [], "address": "Hue" },
        ];
        assert_eq!(
            seen(&documents),
            [
                "_id: int 3",
                "total: int|string 2",
                "address: object|string 2",
                "address.city: string 1",
                "address.geo: object 1",
                "address.geo.lat: double 1",
                "coupon: null|string 2",
                "tags: array of string|int 2",
                "items: array of object|array 1",
                "items.sku: string|int 1",
                "items.gift: bool 1",
            ]
        );
    }

    #[test]
    fn a_document_read_from_both_ends_counts_once() {
        let documents: Vec<_> = (0..3).map(|n| doc! { "_id": n, "n": n }).collect();
        let first = batch(&documents);
        let last = batch(&[documents[2].clone(), documents[1].clone()]);
        let seen = keys(&[first, last]);
        assert_eq!(seen.documents, 3);
        assert_eq!(seen.keys[1].documents, Some(3));
        assert_eq!(keys(&[]), SeenKeys::default());
        assert_eq!(keys(&[DocumentBatch::default()]), SeenKeys::default());
    }

    #[test]
    fn a_name_that_may_be_a_value_is_not_told() {
        let documents = [
            doc! { "_id": 1, "balances": { "an@shop.example": 120, "note": "x" } },
            doc! { "_id": 2, "balances": { "binh@shop.example": { "due": 1.5 }, "0901234567": 7_i64 },
            "2026-12-25": { "open": true }, "$odd": 1 },
        ];
        assert_eq!(
            seen(&documents),
            [
                "_id: int 2",
                "balances: object 2",
                "balances.note: string 1",
                "balances.*: int|object|long",
                "balances.*.due: double",
                "*: object|int",
                "*.open: bool",
            ]
        );
        let told = format!("{:?}", keys(&[batch(&documents)]));
        for hidden in ["an@", "binh", "0901", "2026", "odd"] {
            assert!(!told.contains(hidden), "{told}");
        }
    }

    #[test]
    fn an_object_with_a_key_for_each_customer_tells_none_of_them() {
        let person = |n: usize| format!("{}{}", ["An", "Binh", "Chi"][n % 3], "a".repeat(n / 3));
        let documents = |people: usize| -> Vec<Document> {
            let paid = |n| doc! { "paid": n as i32, "by": { person(n): "cash" } };
            (0..people)
                .map(|n| doc! { "_id": n as i32, "shop": { "people": { person(n): paid(n) } } })
                .collect()
        };
        let few = seen(&documents(MOST_IN_ONE));
        assert!(few.contains(&"shop.people.Binh.paid: int 1".to_owned()));
        assert_eq!(
            seen(&documents(MOST_IN_ONE + 1)),
            [
                "_id: int 51",
                "shop: object 51",
                "shop.people: object 51",
                "shop.people.*: object",
                "shop.people.*.paid: int",
                "shop.people.*.by: object",
                "shop.people.*.by.*: string",
            ]
        );
    }

    #[test]
    fn a_wide_document_keeps_the_keys_that_most_have() {
        let wide = |n: i32| {
            let mut document = doc! { "_id": n };
            for column in 0..80 {
                document.insert(format!("column_{column}"), column);
            }
            document.insert(format!("only{}", "x".repeat(n as usize)), "x");
            document
        };
        let told = seen(&(0..4).map(wide).collect::<Vec<_>>());
        assert_eq!(told.len(), 82);
        assert!(told.contains(&"column_79: int 4".to_owned()));
        assert_eq!(told.last().unwrap(), "*: string");
        assert!(!told.iter().any(|line| line.starts_with("only")));
    }

    #[test]
    fn what_cannot_be_read_ends_a_document_and_nothing_else() {
        let mut broken = doc! { "_id": 1, "next": 1 }.to_vec().unwrap();
        let at = broken.len() - 9;
        broken[at - 4] = 0x7e;
        let good = batch(&[doc! { "_id": 2 }]);
        let end = broken.len() as u32;
        let broken = DocumentBatch::new(broken, vec![0..end, 0..3]).unwrap();
        let seen = keys(&[broken, good]);
        assert_eq!(seen.keys[0].documents, Some(2));
    }
}
