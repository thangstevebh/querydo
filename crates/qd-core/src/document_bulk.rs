//! One change of every document that a filter keeps, for the driver that writes it and the engine
//! that runs it. No I/O here; values stay in the server's own binary form.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::ops::Range;

use crate::{CollectionName, DocumentBytes, DocumentNode, DocumentValue, WriteRefusal};

/// The ids of many documents, close together: a write keeps those of every document it is about.
/// Only the driver that made them knows what the bytes of one say.
#[derive(Default)]
pub struct DocumentIds {
    parts: Vec<Part>,
    len: usize,
}

struct Part {
    /// How many ids come before it.
    first: usize,
    ids: IdBatch,
}

/// The ids of one answer of the server.
#[derive(Default)]
pub struct IdBatch {
    bytes: Vec<u8>,
    ends: Vec<u32>,
}

impl IdBatch {
    pub fn push(&mut self, id: &[&[u8]]) {
        for bytes in id {
            self.bytes.extend_from_slice(bytes);
        }
        let end = u32::try_from(self.bytes.len()).expect("one answer is far below 4 GB");
        self.ends.push(end);
    }

    fn get(&self, at: usize) -> Option<&[u8]> {
        let end = *self.ends.get(at)? as usize;
        let start = at.checked_sub(1).map_or(0, |at| self.ends[at] as usize);
        Some(&self.bytes[start..end])
    }
}

impl DocumentIds {
    pub fn append(&mut self, mut ids: IdBatch) {
        if ids.ends.is_empty() {
            return;
        }
        ids.bytes.shrink_to_fit();
        ids.ends.shrink_to_fit();
        let first = self.len;
        self.len += ids.ends.len();
        self.parts.push(Part { first, ids });
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, at: usize) -> Option<&[u8]> {
        let part = self.parts.partition_point(|part| part.first <= at);
        let part = &self.parts[part.checked_sub(1)?];
        part.ids.get(at - part.first)
    }

    pub fn iter(&self, range: Range<usize>) -> impl Iterator<Item = &[u8]> {
        range.map_while(|at| self.get(at))
    }

    pub fn heap_bytes(&self) -> usize {
        let of = |part: &Part| part.ids.bytes.capacity() + part.ids.ends.capacity() * 4;
        self.parts.iter().map(of).sum()
    }

    /// Without the second of two that are the same: a document that another program moves in the
    /// index being read is found twice, and must not be changed twice.
    pub fn without_twins(self) -> Self {
        let hasher = RandomState::new();
        let hashes = || self.iter(0..self.len).map(|id| hasher.hash_one(id));
        let mut sorted: Vec<u64> = hashes().collect();
        sorted.sort_unstable();
        let alike: HashSet<u64> = sorted
            .windows(2)
            .filter(|two| two[0] == two[1])
            .map(|two| two[0])
            .collect();
        drop(sorted);
        if alike.is_empty() {
            return self;
        }
        let mut met: HashMap<&[u8], ()> = HashMap::new();
        let twins: HashSet<usize> = hashes()
            .enumerate()
            .filter(|(_, hash)| alike.contains(hash))
            .filter_map(|(at, _)| met.insert(self.get(at)?, ()).map(|()| at))
            .collect();
        let mut left = Self::default();
        for part in &self.parts {
            let mut ids = IdBatch::default();
            for at in 0..part.ids.ends.len() {
                if let Some(id) = part.ids.get(at)
                    && !twins.contains(&(part.first + at))
                {
                    ids.push(&[id]);
                }
            }
            left.append(ids);
        }
        left
    }
}

/// How many only: an id is the user's data.
impl fmt::Debug for DocumentIds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DocumentIds({})", self.len)
    }
}

/// What an update does to each document. Made from a text by the driver, which refuses what cannot
/// be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkChange {
    pub update: DocumentBytes,
    /// `update` is a list of stages, not an object of operators.
    pub stages: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BulkWork {
    Update(BulkChange),
    Delete,
}

/// Why a text is no change of documents. Nothing of it was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeProblem {
    /// The bytes of the text it is about.
    pub at: Range<usize>,
    /// It names nothing to change, as the text that the user starts from.
    pub empty: bool,
    /// A sentence.
    pub said: String,
}

impl fmt::Display for ChangeProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.said)
    }
}

/// What tells a collection from another one that has its name later; `None` when the server does
/// not tell this user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollectionId(pub Option<[u8; 16]>);

/// What a write of many documents sends with each group of ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkCommand {
    pub name: CollectionName,
    pub id: CollectionId,
    /// A document that it no longer keeps is left alone.
    pub filter: Option<DocumentBytes>,
    pub work: BulkWork,
}

/// What became of the documents of one command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupWritten {
    /// How many of the ids went with it: fewer than given when they would not fit.
    pub sent: usize,
    /// Those that the filter still kept, up to a refusal.
    pub matched: u64,
    /// Those of `matched` that are other than before, or deleted.
    pub changed: u64,
    pub refused: Option<GroupRefusal>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupRefusal {
    /// The collection was dropped, and another one may have its name.
    Replaced,
    /// This user may not write there.
    NotAllowed,
    /// For one of the documents; `at` counts from the first of the group, when the server says it.
    Document {
        at: Option<usize>,
        refusal: WriteRefusal,
    },
    /// The command as a whole.
    Command(WriteRefusal),
}

/// One of the first documents a change is about, before the change and after it. Nothing was
/// written to find that out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkSample {
    pub id: DocumentValue,
    /// As it was read.
    pub document: DocumentBytes,
    /// The keys that the change names, or that come out of its stages as another value; none for
    /// a delete.
    pub keys: Vec<SampledKey>,
    /// How many more keys there are.
    pub more: usize,
    /// Why the server would not take the document as a whole.
    pub refused: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SampledKey {
    /// `address.city`.
    pub path: String,
    /// `None` for no such key.
    pub before: Option<DocumentNode>,
    pub after: SampledAfter,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SampledAfter {
    /// `None` for no such key.
    Is(Option<DocumentNode>),
    /// The server would refuse the document. `here` goes into the cell, `why` into a sentence,
    /// without a period.
    Refused { here: String, why: String },
    /// Only the server knows, once it has done it.
    NotShown,
}

impl BulkSample {
    /// Why the server would refuse it, without a period.
    pub fn refusal(&self) -> Option<&str> {
        let of_a_key = self.keys.iter().find_map(|key| match &key.after {
            SampledAfter::Refused { why, .. } => Some(why.as_str()),
            _ => None,
        });
        self.refused.as_deref().or(of_a_key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(batches: &[&[&str]]) -> DocumentIds {
        let mut all = DocumentIds::default();
        for batch in batches {
            let mut ids = IdBatch::default();
            for id in *batch {
                ids.push(&[id.as_bytes()]);
            }
            all.append(ids);
        }
        all
    }

    fn text(ids: &DocumentIds, range: Range<usize>) -> Vec<&str> {
        let ids = ids.iter(range);
        ids.map(|id| std::str::from_utf8(id).unwrap()).collect()
    }

    #[test]
    fn ids_are_found_across_the_answers_they_came_in() {
        let all = ids(&[&["a", "bb"], &[], &["", "c"], &["dd"]]);
        assert_eq!(all.len(), 5);
        assert_eq!(text(&all, 0..5), ["a", "bb", "", "c", "dd"]);
        assert_eq!(text(&all, 1..4), ["bb", "", "c"]);
        assert_eq!(text(&all, 4..9), ["dd"]);
        assert_eq!(all.get(5), None);
        assert!(ids(&[&[]]).is_empty());
        assert_eq!(ids(&[]).get(0), None);
    }

    #[test]
    fn an_id_found_twice_is_kept_once() {
        let all = ids(&[&["a", "b", "c"], &["b", "d", "b"], &["a"]]).without_twins();
        assert_eq!(text(&all, 0..all.len()), ["a", "b", "c", "d"]);
        assert_eq!(all.len(), 4);
        let all = ids(&[&["a"], &["b"]]).without_twins();
        assert_eq!(text(&all, 0..2), ["a", "b"]);
        assert!(ids(&[]).without_twins().is_empty());
    }

    #[test]
    fn debug_text_of_ids_holds_none() {
        assert_eq!(format!("{:?}", ids(&[&["secret"]])), "DocumentIds(1)");
    }

    #[test]
    fn a_sample_is_refused_for_its_first_key_that_is() {
        let key = |after| SampledKey {
            path: "total".into(),
            before: None,
            after,
        };
        let refused = SampledAfter::Refused {
            here: "not a number".into(),
            why: "$inc needs a number".into(),
        };
        let mut sample = BulkSample {
            id: DocumentValue(DocumentBytes(Vec::new())),
            document: DocumentBytes(Vec::new()),
            keys: vec![key(SampledAfter::NotShown), key(refused)],
            more: 0,
            refused: None,
        };
        assert_eq!(sample.refusal(), Some("$inc needs a number"));
        sample.keys.pop();
        assert_eq!(sample.refusal(), None);
        sample.refused = Some("_id can't be changed".into());
        assert_eq!(sample.refusal(), Some("_id can't be changed"));
    }
}
