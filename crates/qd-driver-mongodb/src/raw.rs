//! Documents put together from the bytes of others. The crate `bson` takes no text that is not
//! UTF-8, which servers keep, and a value read and written again must stay the same bytes.

use bson::raw::RawElement;
use bson::spec::ElementType;
use bson::{RawBsonRef, RawDocument};
use qd_core::{DocumentBytes, DocumentIds, DocumentValue, IdBatch};

/// The key of the one value in a [`DocumentValue`].
const ONLY: &str = "v";

/// A value where it stands in a document. Equal means the same kind and the same bytes: `5` is not
/// `5.0`, and objects have their keys in the same order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Slice<'a> {
    kind: ElementType,
    pub bytes: &'a [u8],
}

impl<'a> Slice<'a> {
    /// Of an element of `document`, or of an object or array inside it.
    pub fn of(document: &'a [u8], element: &RawElement<'a>) -> Self {
        let key = element.key().as_str();
        let start = key.as_ptr() as usize - document.as_ptr() as usize + key.len() + 1;
        Self {
            kind: element.element_type(),
            bytes: &document[start..start + element.size()],
        }
    }

    pub fn only(value: &'a DocumentValue) -> Option<Self> {
        let DocumentBytes(document) = &value.0;
        let element = only(value)?;
        Some(Self::of(document, &element))
    }

    pub fn into_value(self) -> DocumentValue {
        let mut document = Raw::default();
        document.put(ONLY, self);
        DocumentValue(DocumentBytes(document.finish()))
    }

    /// Among the ids of many documents: its kind, then its bytes.
    pub fn keep_in(self, ids: &mut IdBatch) {
        ids.push(&[&[self.kind as u8], self.bytes]);
    }

    /// One of the ids that [`keep_in`](Self::keep_in) kept.
    pub fn kept(ids: &'a DocumentIds, at: usize) -> Option<Self> {
        let (kind, bytes) = ids.get(at)?.split_first()?;
        let kind = ElementType::from(*kind)?;
        Some(Self { kind, bytes })
    }

    pub fn kind(self) -> ElementType {
        self.kind
    }
}

pub(crate) fn only(value: &DocumentValue) -> Option<RawElement<'_>> {
    let document = RawDocument::from_bytes(&value.0.0).ok()?;
    document.iter_elements().next()?.ok()
}

pub(crate) fn value_of(value: RawBsonRef<'_>) -> DocumentValue {
    let mut document = bson::RawDocumentBuf::new();
    document.append(bson::cstr!("v"), value);
    DocumentValue(DocumentBytes(document.into_bytes()))
}

/// A document or an array under construction.
#[derive(Default)]
pub(crate) struct Raw(Vec<u8>);

impl Raw {
    /// `key` has no zero byte.
    pub fn put(&mut self, key: &str, value: Slice<'_>) {
        self.0.push(value.kind as u8);
        self.0.extend_from_slice(key.as_bytes());
        self.0.push(0);
        self.0.extend_from_slice(value.bytes);
    }

    pub fn put_document(&mut self, key: &str, document: &[u8]) {
        let kind = ElementType::EmbeddedDocument;
        self.put(
            key,
            Slice {
                kind,
                bytes: document,
            },
        );
    }

    pub fn put_array(&mut self, key: &str, array: &[u8]) {
        let kind = ElementType::Array;
        self.put(key, Slice { kind, bytes: array });
    }

    pub fn put_text(&mut self, key: &str, text: &str) {
        let mut bytes = (text.len() as i32 + 1).to_le_bytes().to_vec();
        bytes.extend_from_slice(text.as_bytes());
        bytes.push(0);
        let kind = ElementType::String;
        self.put(
            key,
            Slice {
                kind,
                bytes: &bytes,
            },
        );
    }

    pub fn put_bool(&mut self, key: &str, value: bool) {
        let kind = ElementType::Boolean;
        self.put(
            key,
            Slice {
                kind,
                bytes: &[value.into()],
            },
        );
    }

    /// The keys of a finished document, after those there are.
    pub fn put_all(&mut self, document: &[u8]) {
        let end = document.len().saturating_sub(1);
        self.0
            .extend_from_slice(document.get(4..end).unwrap_or_default());
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn finish(self) -> Vec<u8> {
        let mut document = (self.0.len() as i32 + 5).to_le_bytes().to_vec();
        document.extend_from_slice(&self.0);
        document.push(0);
        document
    }
}

/// `{_id: {$in: […]}}`, and `filter` too when there is one.
pub(crate) fn with_ids(ids: &[DocumentValue], filter: Option<&DocumentBytes>) -> Vec<u8> {
    both(one_of(ids.iter().filter_map(Slice::only)), filter)
}

/// `ids` and `filter` when there is one.
pub(crate) fn both(ids: Vec<u8>, filter: Option<&DocumentBytes>) -> Vec<u8> {
    let Some(DocumentBytes(filter)) = filter else {
        return ids;
    };
    let mut both = Raw::default();
    both.put_document("0", &ids);
    both.put_document("1", filter);
    let mut all = Raw::default();
    all.put_array("$and", &both.finish());
    all.finish()
}

pub(crate) fn one_of<'a>(ids: impl Iterator<Item = Slice<'a>>) -> Vec<u8> {
    let mut list = Raw::default();
    for (at, id) in ids.enumerate() {
        list.put(&at.to_string(), id);
    }
    let mut one_of = Raw::default();
    one_of.put_array("$in", &list.finish());
    let mut filter = Raw::default();
    filter.put_document("_id", &one_of.finish());
    filter.finish()
}

#[cfg(test)]
mod tests {
    use bson::{RawDocumentBuf, rawdoc};

    use super::*;

    #[test]
    fn a_document_is_what_the_crate_would_make() {
        let from = rawdoc! {
            "a": 1, "b": [1, { "c": 2.5 }], "text": "é", "none": null, "empty": {},
        };
        let mut made = Raw::default();
        for element in from.iter_elements() {
            let element = element.unwrap();
            made.put(element.key().as_str(), Slice::of(from.as_bytes(), &element));
        }
        assert!(!made.is_empty());
        assert_eq!(made.finish(), from.as_bytes());

        let mut made = Raw::default();
        made.put_text("text", "é");
        made.put_bool("yes", true);
        made.put_document("in", from.as_bytes());
        made.put_array("list", rawdoc! { "0": 7 }.as_bytes());
        let same = rawdoc! { "text": "é", "yes": true, "in": from.clone(), "list": [7] };
        assert_eq!(made.finish(), same.as_bytes());
        assert_eq!(Raw::default().finish(), RawDocumentBuf::new().as_bytes());
    }

    #[test]
    fn a_filter_of_ids_has_each_in_its_own_kind() {
        let ids = [RawBsonRef::Int32(1), RawBsonRef::String("x")].map(value_of);
        let same = rawdoc! { "_id": { "$in": [1, "x"] } };
        assert_eq!(with_ids(&ids, None), same.as_bytes());
        assert_eq!(
            with_ids(&[], None),
            rawdoc! { "_id": { "$in": [] } }.as_bytes()
        );
        // The filter may ask for an `_id` itself.
        let filter = rawdoc! { "_id": { "$gt": 0 }, "status": "paid" };
        let both = rawdoc! { "$and": [{ "_id": { "$in": [1, "x"] } }, filter.clone()] };
        let filter = DocumentBytes(filter.into_bytes());
        assert_eq!(with_ids(&ids, Some(&filter)), both.as_bytes());
    }

    #[test]
    fn a_value_inside_keeps_its_bytes_and_its_kind() {
        let from = rawdoc! { "deep": [{ "a": 5, "b": 5.0, "c": 5_i64 }, "x"] };
        let deep = from.get_array("deep").unwrap();
        let first = deep.iter_elements().next().unwrap().unwrap();
        let slice = Slice::of(from.as_bytes(), &first);
        assert_eq!(
            slice.bytes,
            rawdoc! { "a": 5, "b": 5.0, "c": 5_i64 }.as_bytes()
        );
        let value = slice.into_value();
        assert_eq!(Slice::only(&value), Some(slice));
        let object = first.value().unwrap();
        let of: Vec<_> = object
            .as_document()
            .unwrap()
            .iter_elements()
            .flatten()
            .collect();
        let slices: Vec<_> = of.iter().map(|it| Slice::of(from.as_bytes(), it)).collect();
        assert!(slices[0] != slices[1] && slices[0] != slices[2]);
        assert_eq!(
            Slice::only(&value_of(RawBsonRef::Int32(5))),
            Some(slices[0])
        );
    }
}
