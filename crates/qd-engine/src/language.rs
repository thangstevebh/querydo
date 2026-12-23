//! The one door to the language of a query: how a text splits, what a statement does, what is worth
//! sending. It is SQL for every database today; a database that is not SQL picks its language here,
//! by its connection, and the rest of the engine stays as it is. Nothing else in the engine reads
//! the text of a query.

use std::ops::Range;

use qd_core::DbKind;
use qd_sql::{Class, SelectShape, Statement, TokenKind};

pub(crate) fn split(text: &str, kind: DbKind) -> Vec<Statement> {
    qd_sql::split(text, kind)
}

pub(crate) fn classify(statement: &str, kind: DbKind) -> Class {
    qd_sql::classify(statement, kind)
}

pub(crate) fn repeated_batch(text: &str, kind: DbKind) -> Option<Range<usize>> {
    qd_sql::repeated_batch(text, kind)
}

pub(crate) fn changes_session_view(statement: &str, kind: DbKind) -> bool {
    qd_sql::changes_session_view(statement, kind)
}

pub(crate) fn changes_schema(statement: &str, kind: DbKind) -> bool {
    qd_sql::changes_schema(statement, kind)
}

pub(crate) fn contains_password(text: &str, kind: DbKind) -> bool {
    qd_sql::contains_password(text, kind)
}

pub(crate) fn leading_words(statement: &str, kind: DbKind) -> Option<String> {
    qd_sql::leading_words(statement, kind)
}

pub(crate) fn select_shape(statement: &str, kind: DbKind) -> SelectShape {
    qd_sql::select_shape(statement, kind)
}

/// Something for the server: not only whitespace, comments and delimiters.
pub(crate) fn has_content(text: &str, kind: DbKind) -> bool {
    qd_sql::tokenize(text, kind).iter().any(|token| {
        !token.kind.is_trivia()
            && !matches!(
                token.kind,
                TokenKind::Delimiter | TokenKind::DelimiterCommand | TokenKind::BatchSeparator
            )
    })
}

/// Where the first word of `statement` starts, or the MySQL `/*! … */` that holds it: comments
/// before a statement are sent with it, and the line the user means is that of its first word.
pub(crate) fn first_word(statement: &str, kind: DbKind) -> usize {
    qd_sql::tokenize(statement, kind)
        .into_iter()
        .find(|token| {
            !matches!(
                token.kind,
                TokenKind::Whitespace | TokenKind::LineComment | TokenKind::BlockComment
            )
        })
        .map_or(0, |token| token.range.start)
}
