//! What a user types for a document database, once its driver has read it: a filter, the stages of a
//! pipeline, and the condition a filter has on one key.

use std::fmt;
use std::ops::Range;

use crate::points::Range as Bounds;
use crate::{DocumentBytes, StageProblemKind};

/// Why a text is no filter or no pipeline. Nothing of it was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextProblem {
    pub kind: TextProblemKind,
    /// The bytes of the text it is about.
    pub at: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextProblemKind {
    /// What cannot be read, in words.
    Syntax(String),
    Stage(StageProblemKind),
}

impl TextProblem {
    /// The line and the character it begins at in `text`, both from 1.
    pub fn place(&self, text: &str) -> (usize, usize) {
        let before = text.get(..self.at.start).unwrap_or(text);
        let line = before.rfind('\n').map_or(0, |at| at + 1);
        (
            before.matches('\n').count() + 1,
            before[line..].chars().count() + 1,
        )
    }
}

impl fmt::Display for TextProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            TextProblemKind::Syntax(message) => f.write_str(message),
            TextProblemKind::Stage(kind) => kind.fmt(f),
        }?;
        f.write_str("; nothing was sent to the server")
    }
}

/// A pipeline as typed: what can be run of it, from the start.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PipelineText {
    /// The stages before `problem`, all of them without one.
    pub stages: Vec<StageText>,
    pub problem: Option<TextProblem>,
    /// Where each stage of the text stands, those that cannot be read too.
    pub places: Vec<Range<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageText {
    /// `$match`.
    pub name: String,
    pub stage: DocumentBytes,
    /// Its bytes of the text, braces included.
    pub at: Range<usize>,
    /// The documents come out of it as they went in, though not all of them or in another order.
    pub keeps: bool,
}

/// What the values of a column are to Filter…, whatever the server calls them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterKind {
    Text,
    Number,
    Date,
    Bool,
    /// Another one is no less and no more: only equal or not.
    Id,
    /// Several kinds, objects, arrays, or none seen yet. A value is typed as in the text of the
    /// filter, and what is no such value is text.
    Any,
}

/// What Filter… asks of a key. The values are as typed: the driver writes each as the kind the
/// column has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentComparison {
    Equals(String),
    /// Documents without the key too, unlike `<>` of SQL.
    NotEquals(String),
    OneOf(Vec<String>),
    Text {
        op: DocumentTextOp,
        text: String,
        match_case: bool,
    },
    Range(Bounds),
    /// The key is there and holds `null`.
    Null,
    /// The key is there and holds something else than `null`.
    NotNull,
    Missing,
    /// The key is there, also with `null`.
    NotMissing,
    NullOrMissing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentTextOp {
    Contains,
    StartsWith,
    EndsWith,
}

/// What can go at the cursor of a filter or a pipeline being typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamesAt {
    /// What of the word there stands before the cursor, without its quote.
    pub typed: String,
    /// The bytes a chosen name takes the place of, quotes included; none where no word is typed yet.
    pub replace: Range<usize>,
    pub names: Vec<NameText>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameText {
    pub name: Name,
    /// `customer_id: ObjectId('')`, or the key alone when its value is there already.
    pub text: String,
    /// The bytes of `text` to select, for what the user types next.
    pub select: Range<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Name {
    /// Its place among the keys the driver was given.
    Key(usize),
    Stage {
        name: &'static str,
        /// In a few words: `one document for each _id`.
        does: &'static str,
    },
}

/// A change to a text being typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    pub replace: Range<usize>,
    pub text: String,
    /// Where in `text` the user goes on.
    pub cursor: usize,
}

/// A key the filter compares with text while it holds values of another kind: the server finds
/// nothing, and does not say why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MistakenKey {
    pub key: String,
    /// What its values are, as the user writes one: `ObjectId`.
    pub holds: &'static str,
    /// The filter with those values, when the text is one of them.
    pub fixed: Option<String>,
}

/// A filter whose white space was arranged again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaidOut {
    pub text: String,
    /// The bytes of its one object, braces included.
    pub object: Range<usize>,
}

/// The programs of a database that write its documents to a file and read that file back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileTools {
    pub writes: &'static str,
    pub reads: &'static str,
}

/// The most ids of an array that are followed to their documents.
pub const MOST_IDS: usize = 1_000;

/// Finds the documents a value names by their ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdFilter {
    /// As the user would type it.
    pub text: String,
    /// The same in a few words, for one line: `_id = ObjectId('6500…7919')`.
    pub said: String,
    /// The value is an array.
    pub many: bool,
}

/// Why a value names no document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoIds {
    /// The document does not have the key.
    Missing,
    Null,
    /// An array without an id.
    Empty,
    /// An array of this many ids, which is over [`MOST_IDS`].
    TooMany(usize),
    /// The server takes no such value as an id.
    NotAnId,
}

/// Why a condition was not written into a filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConditionProblem {
    /// The filter there is cannot be read.
    Filter(TextProblem),
    /// A value is not of the column's kind: the number of its field, from 0, and the words under
    /// it.
    Value { field: usize, message: &'static str },
    /// No filter can name this key.
    Key(String),
}

impl fmt::Display for ConditionProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Filter(problem) => problem.fmt(f),
            Self::Value { message, .. } => f.write_str(message),
            Self::Key(name) => write!(f, "no filter can name the key `{name}`"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_problem_has_a_line_and_a_character() {
        let text = "{\n  été: 'x',\n  y\n}";
        let place = |at: Range<usize>| {
            let kind = TextProblemKind::Syntax("x".into());
            TextProblem { kind, at }.place(text)
        };
        assert_eq!(place(0..1), (1, 1));
        let quote = text.find('\'').unwrap();
        assert_eq!(place(quote..quote + 1), (2, 8));
        assert_eq!(place(text.len()..text.len()), (4, 2));
        assert_eq!(place(99..99), (4, 2));
    }

    #[test]
    fn problems_say_that_nothing_was_sent() {
        let stage = TextProblem {
            kind: TextProblemKind::Stage(StageProblemKind::Unknown {
                stage: "$grop".into(),
                near: Some("$group"),
            }),
            at: 0..1,
        };
        assert_eq!(
            stage.to_string(),
            "querydo does not know $grop (did you mean $group?); nothing was sent to the server"
        );
        let syntax = TextProblem {
            kind: TextProblemKind::Syntax("the `{` is not closed".into()),
            at: 0..1,
        };
        assert_eq!(
            ConditionProblem::Filter(syntax).to_string(),
            "the `{` is not closed; nothing was sent to the server"
        );
    }
}
