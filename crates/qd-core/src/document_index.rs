//! Making and dropping an index of a collection.

use std::fmt;
use std::time::Duration;

use crate::{DocumentBytes, IndexKey};

/// An index as the user asks for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewDocumentIndex {
    pub keys: Vec<IndexKey>,
    /// Empty for the name that the database itself would give it.
    pub name: String,
    /// No two documents may have the same values.
    pub unique: bool,
    /// Only the documents that this filter keeps are in it.
    pub filter: Option<DocumentBytes>,
    /// The server deletes a document this long after the date at the key.
    pub expires_after_seconds: Option<u64>,
}

/// What of a [`NewDocumentIndex`] is wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexPart {
    Keys,
    /// The one at this place.
    Key(usize),
    Name,
    Unique,
    Filter,
    Expiry,
}

/// Why no index can be made as asked, which the definition alone tells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexProblem {
    pub part: IndexPart,
    /// A sentence.
    pub said: String,
}

impl fmt::Display for IndexProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.said)
    }
}

/// The command that makes an index.
#[derive(Clone, PartialEq, Eq)]
pub struct IndexCommand {
    pub name: String,
    /// As it is sent.
    pub definition: DocumentBytes,
    /// As it is typed in the database's shell.
    pub text: String,
    /// The server deletes documents by it.
    pub expires: bool,
}

/// Without the condition, which holds the user's data.
impl fmt::Debug for IndexCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "IndexCommand({}, {:?})", self.name, self.definition)
    }
}

/// An index already there that leaves no room for a new one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexClash {
    /// The index of this name is on the same keys.
    SameKeys(String),
    /// Another index has the name asked for.
    SameName(String),
    /// The index of this name is of a kind that a collection has only one of: `text`.
    OnlyOne { name: String, kind: String },
}

/// The command that drops an index.
#[derive(Clone, PartialEq, Eq)]
pub struct IndexDrop {
    pub name: String,
    pub text: String,
    /// The command that makes the same one again, on one line.
    pub again: String,
}

/// Without the texts, as [`IndexCommand`].
impl fmt::Debug for IndexDrop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "IndexDrop({})", self.name)
    }
}

/// An index that the server is making now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexBuilding {
    pub name: String,
    /// How far it is, of the reading of the documents and the writing of the index together.
    /// `None` where the server does not say.
    pub percent: Option<u8>,
    pub running: Duration,
}

/// What the server answered to the command that makes an index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexMade {
    Made,
    Refused(IndexRefusal),
}

/// Why the server did not make or drop an index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexRefusal {
    /// It is to be unique, and two documents have the same values: `number: 17`.
    Duplicate {
        values: String,
        /// The filter that finds them.
        filter: String,
    },
    /// Someone dropped it while the server was making it.
    Stopped,
    /// The collection is gone, or another one has its name now.
    Replaced,
    NotAllowed,
    /// There is no index of this name.
    NotThere,
    /// In the words of the server, without a period.
    Other(String),
}
