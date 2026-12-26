//! One document as a tree, asked for a level at a time: a document may hold a million values, and
//! the panel shows those of the branches opened.

use std::ops::Range;

use bson::raw::RawElement;
use bson::{RawArray, RawBsonRef, RawDocument};
use qd_core::{DocumentNode, DocumentNodes, NodeClass, Value, value_text};

use crate::notation::typed::push_element;
use crate::value::{CUT_OFF, cell, kind};

/// The most characters an object or array shows of itself.
const START: usize = 500;

#[derive(Clone, Copy)]
enum Branch<'a> {
    Object(&'a RawDocument),
    Array(&'a RawArray),
}

impl<'a> Branch<'a> {
    fn of(element: &RawElement<'a>) -> Option<Self> {
        match element.value().ok()? {
            RawBsonRef::Document(inner) => Some(Self::Object(inner)),
            RawBsonRef::Array(items) => Some(Self::Array(items)),
            _ => None,
        }
    }

    /// `None` once, at the end, when the rest cannot be read.
    fn elements(self) -> Box<dyn Iterator<Item = Option<RawElement<'a>>> + 'a> {
        match self {
            Self::Object(inner) => Box::new(inner.iter_elements().map(Result::ok)),
            Self::Array(items) => Box::new(items.iter_elements().map(Result::ok)),
        }
    }
}

pub(crate) fn nodes(document: &[u8], at: &[usize], range: Range<usize>) -> DocumentNodes {
    let Some(branch) = branch(document, at) else {
        return DocumentNodes::default();
    };
    let mut found = DocumentNodes::default();
    for element in branch.elements() {
        if range.contains(&found.total) {
            found.nodes.push(match &element {
                Some(element) => node(element, matches!(branch, Branch::Object(_))),
                None => DocumentNode {
                    key: Some(CUT_OFF.to_owned()),
                    kind: "",
                    class: NodeClass::Other,
                    text: "the rest of this document cannot be read".to_owned(),
                    inside: None,
                },
            });
        }
        found.total += 1;
    }
    found
}

pub(crate) fn value(document: &[u8], at: &[usize]) -> Option<Value> {
    Some(cell(&element(document, at)?))
}

/// In the notation of a filter.
pub(crate) fn typed(document: &[u8], at: &[usize]) -> Option<String> {
    let mut out = String::new();
    push_element(&mut out, &element(document, at)?, 0);
    Some(out)
}

fn element<'a>(document: &'a [u8], at: &[usize]) -> Option<RawElement<'a>> {
    let (last, before) = at.split_last()?;
    branch(document, before)?.elements().nth(*last)?
}

fn branch<'a>(document: &'a [u8], at: &[usize]) -> Option<Branch<'a>> {
    let mut branch = Branch::Object(RawDocument::from_bytes(document).ok()?);
    for place in at {
        branch = Branch::of(&branch.elements().nth(*place)??)?;
    }
    Some(branch)
}

fn class(element: &RawElement<'_>) -> NodeClass {
    match element.value() {
        Ok(RawBsonRef::String(_) | RawBsonRef::Symbol(_)) => NodeClass::Text,
        Ok(
            RawBsonRef::Int32(_)
            | RawBsonRef::Int64(_)
            | RawBsonRef::Double(_)
            | RawBsonRef::Decimal128(_),
        ) => NodeClass::Number,
        Ok(RawBsonRef::Null | RawBsonRef::Undefined) => NodeClass::Null,
        Ok(RawBsonRef::Document(_)) => NodeClass::Object,
        Ok(RawBsonRef::Array(_)) => NodeClass::Array,
        _ => NodeClass::Other,
    }
}

fn node(element: &RawElement<'_>, named: bool) -> DocumentNode {
    let inside = Branch::of(element).map(|branch| branch.elements().count());
    let cell = cell(element);
    let mut scratch = String::new();
    let text = value_text(&cell, &mut scratch);
    let cut = inside.and_then(|_| text.char_indices().nth(START));
    DocumentNode {
        key: named.then(|| element.key().as_str().to_owned()),
        kind: kind(element),
        class: class(element),
        text: match cut {
            Some((at, _)) => format!("{}{CUT_OFF}", &text[..at]),
            None => text.to_owned(),
        },
        inside,
    }
}

#[cfg(test)]
mod tests {
    use bson::{RawDocumentBuf, doc, rawdoc};

    use super::*;

    fn shown(found: &DocumentNodes) -> Vec<String> {
        let words = |node: &DocumentNode| {
            let key = node.key.as_deref().unwrap_or("·");
            let inside = node.inside.map_or(String::new(), |n| format!(" ({n})"));
            format!("{key} = {} {}{inside}", node.text, node.kind)
        };
        found.nodes.iter().map(words).collect()
    }

    #[test]
    fn a_branch_shows_what_it_holds() {
        let document = RawDocumentBuf::try_from(&doc! {
            "_id": 7, "address": { "city": "Hue", "geo": { "lat": 1.5 } },
            "items": [{ "sku": "S1", "n": 2_i64 }, 3, [], bson::Bson::Null], "a.b": "x",
        })
        .unwrap();
        let at = |at: &[usize]| nodes(document.as_bytes(), at, 0..usize::MAX);
        assert_eq!(
            shown(&at(&[])),
            [
                "_id = 7 int",
                r#"address = {"city":"Hue","geo":{"lat":1.5}} object (2)"#,
                r#"items = [{"sku":"S1","n":2},3,[],null] array (4)"#,
                "a.b = x string",
            ]
        );
        assert_eq!(shown(&at(&[1, 1])), ["lat = 1.5 double"]);
        assert_eq!(
            shown(&at(&[2])),
            [
                r#"· = {"sku":"S1","n":2} object (2)"#,
                "· = 3 int",
                "· = [] array (0)",
                "· = NULL null",
            ]
        );
        assert_eq!(shown(&at(&[2, 0])), ["sku = S1 string", "n = 2 long"]);
        for nothing in [&[0][..], &[9], &[2, 1], &[1, 1, 0]] {
            assert_eq!(at(nothing), DocumentNodes::default(), "{nothing:?}");
        }
    }

    #[test]
    fn a_value_says_what_it_is_whatever_its_type() {
        let decimal: bson::Decimal128 = "5".parse().unwrap();
        let document = doc! {
            "s": "7", "i": 7, "l": 7_i64, "d": 7.5, "m": decimal, "n": bson::Bson::Null,
            "o": {}, "a": [], "b": true, "id": bson::oid::ObjectId::from_bytes([7; 12]),
        };
        let document = RawDocumentBuf::try_from(&document).unwrap();
        let found = nodes(document.as_bytes(), &[], 0..20).nodes;
        let classes: Vec<_> = found.iter().map(|node| node.class).collect();
        use NodeClass::*;
        assert_eq!(
            classes,
            [
                Text, Number, Number, Number, Number, Null, Object, Array, Other, Other
            ]
        );
    }

    #[test]
    fn a_value_is_found_by_its_place() {
        let document = doc! {
            "_id": 7, "items": [{ "sku": "S1" }, 3], "coupon": bson::Bson::Null,
        };
        let document = RawDocumentBuf::try_from(&document).unwrap();
        let at = |at: &[usize]| value(document.as_bytes(), at);
        assert_eq!(at(&[0]), Some(Value::Int(7)));
        assert_eq!(at(&[1, 0, 0]), Some(Value::Text("S1".into())));
        assert_eq!(at(&[1, 0]), Some(Value::Json(r#"{"sku":"S1"}"#.into())));
        assert_eq!(at(&[2]), Some(Value::Null));
        for nothing in [&[][..], &[3], &[0, 0], &[1, 2], &[2, 0]] {
            assert_eq!(at(nothing), None, "{nothing:?}");
            assert_eq!(typed(document.as_bytes(), nothing), None, "{nothing:?}");
        }
        let typed = |at: &[usize]| typed(document.as_bytes(), at).unwrap();
        assert_eq!(typed(&[0]), "7");
        assert_eq!(typed(&[1]), "[{sku: 'S1'}, 3]");
        assert_eq!(typed(&[1, 0, 0]), "'S1'");
        assert_eq!(typed(&[2]), "null");
    }

    #[test]
    fn a_long_branch_comes_in_parts_and_shows_its_start() {
        let items: Vec<i32> = (0..5_000).collect();
        let document = doc! { "items": items, "text": "x".repeat(2_000) };
        let document = RawDocumentBuf::try_from(&document).unwrap();
        let top = nodes(document.as_bytes(), &[], 0..10);
        assert_eq!(top.nodes[0].text.chars().count(), START + 1);
        assert!(top.nodes[0].text.starts_with("[0,1,2,") && top.nodes[0].text.ends_with('…'));
        assert_eq!(top.nodes[1].text.len(), 2_000);
        let whole = value(document.as_bytes(), &[0]).unwrap();
        assert!(value_text(&whole, &mut String::new()).ends_with(",4998,4999]"));
        let part = nodes(document.as_bytes(), &[0], 4_998..6_000);
        assert_eq!((part.nodes.len(), part.total), (2, 5_000));
        assert_eq!(part.nodes[1].text, "4999");
    }

    #[test]
    fn a_document_that_breaks_off_says_so() {
        let mut bytes = rawdoc! { "a": 1, "k9": 2 }.into_bytes();
        let at = bytes.iter().position(|byte| *byte == b'9').unwrap();
        bytes[at] = 0xff;
        let found = nodes(&bytes, &[], 0..10);
        assert_eq!(found.total, 2);
        assert_eq!(
            shown(&found)[1],
            "… = the rest of this document cannot be read "
        );
        assert_eq!(nodes(b"\x01", &[], 0..10), DocumentNodes::default());
    }
}
