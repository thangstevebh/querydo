//! What a document database holds and what is asked of it, for its driver and the shells. No I/O
//! here, and no reading of the server's binary form: a document stays the bytes the server sent,
//! and only the driver looks inside.

use std::fmt;
use std::ops::Range;

/// One document in the server's own binary form (BSON).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct DocumentBytes(pub Vec<u8>);

/// The size only: a document holds the user's data.
impl fmt::Debug for DocumentBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DocumentBytes({} B)", self.0.len())
    }
}

/// Documents as they came: the server's answer in one piece, and where each document is in it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct DocumentBatch {
    bytes: Vec<u8>,
    at: Vec<Range<u32>>,
}

impl DocumentBatch {
    /// `None` when a range is not inside `bytes`.
    pub fn new(bytes: Vec<u8>, at: Vec<Range<u32>>) -> Option<Self> {
        let inside = at
            .iter()
            .all(|range| range.start <= range.end && range.end as usize <= bytes.len());
        inside.then_some(Self { bytes, at })
    }

    pub fn len(&self) -> usize {
        self.at.len()
    }

    pub fn is_empty(&self) -> bool {
        self.at.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&[u8]> {
        let range = self.at.get(index)?;
        Some(&self.bytes[range.start as usize..range.end as usize])
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = &[u8]> {
        self.at
            .iter()
            .map(|range| &self.bytes[range.start as usize..range.end as usize])
    }

    /// What the batch holds in memory.
    pub fn heap_bytes(&self) -> usize {
        self.bytes.capacity() + self.at.capacity() * size_of::<Range<u32>>()
    }

    /// Takes the first `count` documents out; the rest stay.
    pub fn split_to(&mut self, count: usize) -> Self {
        if count >= self.len() {
            return std::mem::take(self);
        }
        let mut taken = Self::default();
        for range in self.at.drain(..count) {
            let start = taken.bytes.len() as u32;
            let document = &self.bytes[range.start as usize..range.end as usize];
            taken.bytes.extend_from_slice(document);
            taken.at.push(start..taken.bytes.len() as u32);
        }
        taken
    }

    /// The same documents, but for those at the places given: these are `new` there.
    pub fn with(&self, new: &[(usize, &[u8])]) -> Self {
        let added: usize = new.iter().map(|(_, document)| document.len()).sum();
        let mut all = Self {
            bytes: Vec::with_capacity(self.bytes.len() + added),
            at: Vec::with_capacity(self.at.len()),
        };
        for (index, old) in self.iter().enumerate() {
            let new = new.iter().find(|(at, _)| *at == index);
            let document = new.map_or(old, |(_, new)| new);
            let start = all.bytes.len() as u32;
            all.bytes.extend_from_slice(document);
            all.at.push(start..all.bytes.len() as u32);
        }
        all
    }
}

impl fmt::Debug for DocumentBatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "DocumentBatch({} documents, {} B)",
            self.len(),
            self.bytes.len()
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CollectionName {
    pub database: String,
    pub collection: String,
}

impl CollectionName {
    pub fn new(database: impl Into<String>, collection: impl Into<String>) -> Self {
        Self {
            database: database.into(),
            collection: collection.into(),
        }
    }
}

impl fmt::Display for CollectionName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.database, self.collection)
    }
}

/// One collection, from what the server says of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentCollection {
    pub name: String,
    pub kind: CollectionKind,
    /// Keeps its last documents only, up to a size.
    pub capped: bool,
    /// The server's answer about it.
    pub raw: DocumentBytes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollectionKind {
    Collection,
    /// `on` is `None` for a user who may see the names only.
    View {
        on: Option<String>,
    },
    TimeSeries,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentIndex {
    pub name: String,
    pub keys: Vec<IndexKey>,
    pub unique: bool,
    /// Documents without the key are not in it.
    pub sparse: bool,
    /// Kept up to date, and not used for reading.
    pub hidden: bool,
    /// Holds only the documents that pass a condition.
    pub partial: bool,
    /// The server deletes a document this long after the date at the key.
    pub expires_after_seconds: Option<i64>,
    /// The server's answer about it.
    pub raw: DocumentBytes,
}

/// What a collection takes on the server's disk, compressed as it is there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollectionSizes {
    /// The number the server keeps; none for a time series.
    pub documents: Option<u64>,
    /// Of a document as it is sent, not as the disk holds it.
    pub average: Option<u64>,
    pub data: u64,
    pub indexes: u64,
    /// By the name of the index.
    pub of_each_index: Vec<(String, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexKey {
    /// As the index names it, `address.city` for a key inside an object.
    pub path: String,
    pub order: KeyOrder,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyOrder {
    Ascending,
    Descending,
    /// `text`, `2dsphere`, `hashed` and the like, by the server's name.
    Special(String),
}

/// What to read of one collection, a batch at a time, through `DocumentSession::read`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DocumentQuery {
    pub read: DocumentRead,
    /// The most documents read in all; `None` reads every one, as `select *` does.
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentRead {
    /// The documents that pass `filter`. Without an order they come as the server gives them.
    Find {
        filter: Option<DocumentBytes>,
        order: Vec<DocumentOrder>,
    },
    /// What the stages make of them.
    Pipeline(Vec<DocumentBytes>),
}

impl Default for DocumentRead {
    fn default() -> Self {
        Self::Find {
            filter: None,
            order: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentOrder {
    /// `["address", "city"]` for a key inside an object.
    pub path: Vec<String>,
    pub descending: bool,
}

/// How the server would read a query, without running it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DocumentPlan {
    /// The indexes it would use.
    pub indexes: Vec<String>,
    /// It would look at every document of a collection.
    pub reads_all: bool,
    /// It would put the documents in order itself, after reading all that pass.
    pub sorts: bool,
}

/// One column of the grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentColumn {
    /// `["address", "city"]` for a key inside an object, `None` for the keys without a column of
    /// their own.
    pub path: Option<Vec<String>>,
    /// The kind of the values seen, by the server's name; `mixed` for several, empty for none.
    pub type_name: String,
    /// The first key of an index: only that one is found and sorted by it.
    pub indexed: bool,
}

impl DocumentColumn {
    /// The words of its header.
    pub fn name(&self) -> String {
        match &self.path {
            Some(path) => path_name(path),
            None => "other keys".to_owned(),
        }
    }
}

/// How a document is written as JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonForm {
    /// On one line, as in a file.
    Line,
    /// A key or an item on each line, to be read.
    Indented,
}

/// One key of an object, or one item of an array, in a document shown as a tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentNode {
    /// `None` for an item of an array, which has its place only.
    pub key: Option<String>,
    /// By the server's name, as in [`DocumentColumn::type_name`].
    pub kind: &'static str,
    /// What the value is whatever the server calls its type, for the color it shows in.
    pub class: NodeClass,
    /// As its cell shows it, but only the start of a long object or array.
    pub text: String,
    /// How many keys or items an object or an array has; `None` for any other value.
    pub inside: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeClass {
    Text,
    Number,
    Null,
    Object,
    Array,
    /// A date, an id, `true`…
    Other,
}

/// Some of what one object or array holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentNodes {
    pub nodes: Vec<DocumentNode>,
    /// How many there are in all.
    pub total: usize,
}

/// The keys that some documents have, for one who may not see what is in them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeenKeys {
    /// How many documents were looked at.
    pub documents: usize,
    /// In the order they were met; the keys without a name last.
    pub keys: Vec<SeenKey>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeenKey {
    /// `None` stands for every key of its object whose name may be a value itself: see
    /// [`may_be_data`].
    pub name: Option<String>,
    /// The kinds of its values as the server names them, `null` too.
    pub kinds: Vec<&'static str>,
    /// The kinds of what its arrays hold.
    pub items: Vec<&'static str>,
    /// How many documents have it; `None` for a key without a name and for those inside it.
    pub documents: Option<usize>,
    /// The keys of its objects, and of the objects in its arrays.
    pub inside: Vec<SeenKey>,
}

/// Whether the name of a key looks like a value that someone made a key of: an email, a phone
/// number, a date, the code of a customer. The name of a person passes for a key.
pub fn may_be_data(name: &str) -> bool {
    /// `sha256` and `iso3166` are names, `KH00123` is not.
    const DIGITS: usize = 5;
    const LONGEST: usize = 64;
    let digits = name.chars().filter(char::is_ascii_digit).count();
    name.contains(['@', '.'])
        || name.contains("://")
        || digits >= DIGITS
        || digits == name.len()
        || name.chars().count() > LONGEST
}

/// `address.city`; `a › b.c` when a key has a dot in its own name, so that the two cannot be taken
/// for one another.
pub fn path_name(path: &[String]) -> String {
    let dotted = path.len() > 1 && path.iter().any(|key| key.contains('.'));
    path.join(if dotted { " › " } else { "." })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch(documents: &[&[u8]]) -> DocumentBatch {
        let mut bytes = vec![0xff; 5];
        let mut at = Vec::new();
        for document in documents {
            let start = bytes.len() as u32;
            bytes.extend_from_slice(document);
            at.push(start..bytes.len() as u32);
            bytes.push(0xff);
        }
        DocumentBatch::new(bytes, at).unwrap()
    }

    #[test]
    fn a_batch_gives_its_documents_and_splits() {
        let mut all = batch(&[b"one", b"", b"three", b"four"]);
        assert_eq!(all.len(), 4);
        assert_eq!(all.get(2), Some(&b"three"[..]));
        assert_eq!(all.get(4), None);
        let first = all.split_to(2);
        assert_eq!(first.iter().collect::<Vec<_>>(), [&b"one"[..], b""]);
        assert_eq!(all.iter().collect::<Vec<_>>(), [&b"three"[..], b"four"]);
        let rest = all.split_to(9);
        assert_eq!((rest.len(), all.len()), (2, 0));
        assert!(all.is_empty());
        assert_eq!(all.split_to(1).len(), 0);
    }

    #[test]
    fn documents_of_a_batch_are_replaced_where_they_stand() {
        let all = batch(&[b"one", b"two", b"", b"four"]);
        let new = all.with(&[(3, b"4"), (1, b"second"), (9, b"nowhere")]);
        let documents: Vec<_> = new.iter().collect();
        assert_eq!(documents, [&b"one"[..], b"second", b"", b"4"]);
        assert_eq!(all.get(1), Some(&b"two"[..]));
        assert_eq!(all.with(&[]).iter().count(), 4);
    }

    #[test]
    fn a_range_outside_the_bytes_makes_no_batch() {
        let make = |range: Range<u32>| DocumentBatch::new(vec![0; 4], vec![range]);
        assert!(make(0..4).is_some());
        assert!(make(0..5).is_none());
        assert!(make(9..10).is_none());
        #[allow(clippy::reversed_empty_ranges)]
        let backwards = make(3..2);
        assert!(backwards.is_none());
    }

    #[test]
    fn debug_text_holds_no_data() {
        let all = batch(&[b"secret"]);
        assert_eq!(format!("{all:?}"), "DocumentBatch(1 documents, 12 B)");
        let one = DocumentBytes(b"secret".to_vec());
        assert_eq!(format!("{one:?}"), "DocumentBytes(6 B)");
    }

    #[test]
    fn a_value_made_a_key_is_told_from_a_name() {
        for name in [
            "an@shop.example",
            "https://shop.example",
            "+84 901 234 567",
            "2026-12-25",
            "KH00123",
            "65f0c2a1b3d4e5f601234567",
            "5b0c1f5e-7c1a-4f6e-9a53-0d9b7f0a1c2e",
            "17",
            "shop.example",
            "",
            &"x".repeat(65),
        ] {
            assert!(may_be_data(name), "{name}");
        }
        for name in [
            "_id",
            "customer_id",
            "address_line_1",
            "sha256",
            "iso3166",
            "$ref",
            "Größe",
            "Jörg Müller",
            &"x".repeat(64),
        ] {
            assert!(!may_be_data(name), "{name}");
        }
    }

    #[test]
    fn a_key_with_a_dot_reads_apart_from_a_key_inside() {
        let name = |path: &[&str]| {
            path_name(&path.iter().map(|key| (*key).to_owned()).collect::<Vec<_>>())
        };
        assert_eq!(name(&["address", "city"]), "address.city");
        assert_eq!(name(&["a.b"]), "a.b");
        assert_eq!(name(&["a", "b.c"]), "a › b.c");
        let other = DocumentColumn {
            path: None,
            type_name: "object".into(),
            indexed: false,
        };
        assert_eq!(other.name(), "other keys");
    }
}
