//! What a user changes in documents and what became of it, for the driver that writes them and the
//! engine that saves. No I/O here; values stay in the server's own binary form.

use std::fmt;

use crate::{DocumentBytes, TextProblem};

/// One step from a document to a value inside it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DocumentStep {
    /// A key of an object.
    Key(String),
    /// The place of an item in an array, from 0.
    Item(usize),
}

/// `items.0.sku`.
pub fn steps_name(at: &[DocumentStep]) -> String {
    let steps: Vec<String> = at
        .iter()
        .map(|step| match step {
            DocumentStep::Key(key) => key.clone(),
            DocumentStep::Item(place) => place.to_string(),
        })
        .collect();
    steps.join(".")
}

/// One value: a document with one key, which stands for nothing. What reads a document at a place
/// reads this one at the place 0.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DocumentValue(pub DocumentBytes);

/// A value as an editor starts with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditedText {
    /// By the server's name, as in [`DocumentNode::kind`](crate::DocumentNode::kind).
    pub kind: &'static str,
    /// Read back as `kind` it is the same value. Empty for `null`.
    pub text: String,
}

/// A kind that a value typed can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypedKind {
    /// By the server's name, or a word of the database's shell for all the rest together.
    pub name: &'static str,
    /// What is typed for it, in a few words.
    pub note: &'static str,
}

/// Why a text is no value of a kind. The words go under the cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueProblem {
    Value(String),
    /// Of a kind typed in the database's notation, with the place in the text.
    Notation(TextProblem),
}

impl fmt::Display for ValueProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Value(message) => f.write_str(message),
            Self::Notation(problem) => problem.fmt(f),
        }
    }
}

/// One edit in a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentChange {
    pub at: Vec<DocumentStep>,
    /// `None` takes the key out of the document, which is not the same as `null`.
    pub to: Option<DocumentValue>,
}

/// Why a place in a document cannot be edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoDocumentEdit {
    /// `_id`, or a key inside it.
    Id,
    /// The document has no `_id`, which is what an edit finds it by.
    NoId,
    /// An object on the way has two keys of this name.
    TwoKeys(String),
    /// The server reads this name of a key as something else.
    KeyName(String),
    /// The values of this path are those of an array's items.
    FromArray(String),
    /// One item cannot be taken out of an array.
    Item,
    /// `key` holds a value of the kind `kind`, which has no keys.
    NoObject { key: String, kind: &'static str },
    /// There is no such place.
    Nowhere(String),
    /// Edited as a whole, and inside it too.
    Twice(String),
    /// A part of the document cannot be read.
    Unreadable,
}

impl fmt::Display for NoDocumentEdit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id => {
                f.write_str("_id can't be changed. Duplicate the document to give it another one.")
            }
            Self::NoId => f.write_str("This document has no _id, so querydo can't edit it."),
            Self::TwoKeys(key) => write!(
                f,
                "This document has two keys named {key}, so querydo can't edit it."
            ),
            Self::KeyName(key) if key.is_empty() => {
                f.write_str("This key has an empty name. querydo can't edit it yet.")
            }
            Self::KeyName(key) if key.contains('.') => write!(
                f,
                "The key {key} has a dot in its name. querydo can't edit it yet."
            ),
            Self::KeyName(key) if key.starts_with('$') => write!(
                f,
                "The name of the key {key} starts with $. querydo can't edit it yet."
            ),
            Self::KeyName(key) => write!(f, "{key:?} is no name for a key."),
            Self::FromArray(path) => {
                write!(f, "{path} comes from an array. Edit it in the panel.")
            }
            Self::Item => f.write_str("To add or remove an element, edit the whole array."),
            Self::NoObject { key, kind } => write!(
                f,
                "{key} holds a value of type {kind} here, not an object, so it can't have a key."
            ),
            Self::Nowhere(path) => write!(f, "There is no {path} in this document."),
            Self::Twice(path) => write!(f, "{path} is changed twice, as a whole and inside it."),
            Self::Unreadable => {
                f.write_str("A part of this document can't be read, so querydo can't edit it.")
            }
        }
    }
}

/// The command that saves the changes of one document.
#[derive(Clone, PartialEq, Eq)]
pub struct DocumentUpdate {
    /// Which document, and what the changed keys held.
    pub filter: DocumentBytes,
    /// Only the keys that changed.
    pub update: DocumentBytes,
    /// The two above as the user reads them before the save, in the database's notation.
    pub text: String,
}

/// The sizes only: the text holds the user's data.
impl fmt::Debug for DocumentUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DocumentUpdate({:?}, {:?})", self.filter, self.update)
    }
}

/// A document made here and not saved yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDocument {
    /// Its `_id` unless another one is typed. It comes with the document and not with the save, so
    /// that saving again after an unknown end cannot make a second document.
    pub id: DocumentValue,
    /// The document it is a duplicate of, whose `_id` is left out.
    pub from: Option<DocumentBytes>,
    pub changes: Vec<DocumentChange>,
}

/// The command that saves a new document.
#[derive(Clone, PartialEq, Eq)]
pub struct DocumentInsert {
    pub id: DocumentValue,
    pub document: DocumentBytes,
    /// As the user reads it before the save, in the database's notation.
    pub text: String,
}

/// The size only: the text holds the user's data.
impl fmt::Debug for DocumentInsert {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DocumentInsert({:?})", self.document)
    }
}

/// A key edited here that another program changed meanwhile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedKey {
    pub name: String,
    /// What it holds now, in the database's notation and cut when long; `None` when it is gone.
    pub now: Option<String>,
}

impl fmt::Display for ChangedKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.now {
            Some(now) => write!(f, "{} is now {now}", self.name),
            None => write!(f, "{} is no longer there", self.name),
        }
    }
}

/// What the server answered to a write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Written {
    Saved,
    /// No document is as the command says it was.
    NotFound,
    Refused(WriteRefusal),
}

/// Why the server refused a write. Nothing of that write is saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteRefusal {
    /// Another program is changing the same document at this moment.
    pub busy: bool,
    /// The keys it is about, as [`steps_name`] writes them; empty when the server names none.
    pub keys: Vec<String>,
    /// Why, in words that go after "Row 3: ", without a period.
    pub said: String,
}

/// What the server did not take of writes sent together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedWrites {
    /// The place of the first of them; `None` when it refuses the whole and does not say for which.
    pub from: Option<usize>,
    pub refusal: WriteRefusal,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_reads_as_a_sentence() {
        let key = |key: &str| NoDocumentEdit::KeyName(key.into()).to_string();
        assert_eq!(
            key("a.b"),
            "The key a.b has a dot in its name. querydo can't edit it yet."
        );
        assert_eq!(
            key("$ref"),
            "The name of the key $ref starts with $. querydo can't edit it yet."
        );
        assert_eq!(
            key(""),
            "This key has an empty name. querydo can't edit it yet."
        );
        assert_eq!(key("a\0"), r#""a\0" is no name for a key."#);
        let within = NoDocumentEdit::NoObject {
            key: "address".into(),
            kind: "null",
        };
        assert_eq!(
            within.to_string(),
            "address holds a value of type null here, not an object, so it can't have a key."
        );
    }

    #[test]
    fn a_path_has_the_places_of_an_array_in_it() {
        let at = [
            DocumentStep::Key("items".into()),
            DocumentStep::Item(0),
            DocumentStep::Key("sku".into()),
        ];
        assert_eq!(steps_name(&at), "items.0.sku");
    }

    #[test]
    fn debug_text_of_a_change_holds_no_data() {
        let change = DocumentChange {
            at: vec![DocumentStep::Key("name".into())],
            to: Some(DocumentValue(DocumentBytes(b"secret".to_vec()))),
        };
        let text = format!("{change:?}");
        assert!(text.contains("name") && text.contains("6 B"), "{text}");
        let update = DocumentUpdate {
            filter: DocumentBytes(vec![0; 3]),
            update: DocumentBytes(vec![0; 4]),
            text: "secret".into(),
        };
        let text = format!("{update:?}");
        assert_eq!(
            text,
            "DocumentUpdate(DocumentBytes(3 B), DocumentBytes(4 B))"
        );
        let insert = DocumentInsert {
            id: DocumentValue(DocumentBytes(vec![0; 2])),
            document: DocumentBytes(vec![0; 5]),
            text: "secret".into(),
        };
        assert_eq!(format!("{insert:?}"), "DocumentInsert(DocumentBytes(5 B))");
    }
}
