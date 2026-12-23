use std::ops::Range;

use qd_core::{DbKind, FilterField, FilterProblem, FilterProblemKind};

use crate::edit::quoted;
use crate::quote::quote_identifier;
use crate::safety::{ReadCheck, classify, statement_count};
use crate::token::{Token, TokenKind, tokenize};

/// What to read of one table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableQuery {
    pub namespace: Option<String>,
    pub relation: String,
    /// The condition after `WHERE` as the user typed it; blank reads every row.
    pub filter: String,
    /// What goes after `ORDER BY` as the user typed it; blank leaves the order to the server.
    pub order: String,
}

/// The `SELECT` of a [`TableQuery`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableSelect {
    pub sql: String,
    /// The bytes of `sql` that hold each field's text, and how far into the field it starts.
    fields: Vec<(FilterField, Range<usize>, usize)>,
}

impl TableSelect {
    /// The field an error of the server points at, with the byte in that field's text.
    /// `position` is [`DbError::position`](qd_core::DbError::position). What follows a field,
    /// as the parenthesis that closes it, is its end.
    pub fn field_at(&self, position: u32) -> Option<(FilterField, usize)> {
        let characters = (position as usize).checked_sub(1)?;
        let byte = self
            .sql
            .char_indices()
            .nth(characters)
            .map_or(self.sql.len(), |(byte, _)| byte);
        let (field, range, offset) = self
            .fields
            .iter()
            .rev()
            .find(|(_, range, _)| range.start <= byte)?;
        Some((*field, byte.min(range.end) - range.start + offset))
    }
}

/// Words that start a clause other than the field's own. Inside parentheses they belong to a
/// subquery or a function (`substring(a from 1 for 2)`).
const CLAUSES: [&str; 18] = [
    "EXCEPT",
    "FETCH",
    "FOR",
    "GROUP",
    "HAVING",
    "INTERSECT",
    "INTO",
    "LIMIT",
    "LOCK",
    "MINUS",
    "OFFSET",
    "OPTION",
    "ORDER",
    "PROCEDURE",
    "QUALIFY",
    "RETURNING",
    "UNION",
    "WINDOW",
];

/// `select * from <table> [where (<filter>)] [order by <order>]` on one line, without a `;`. The
/// text of the fields goes in as typed once it is checked: it stays inside its place, and the
/// statement only reads.
pub fn table_select(query: &TableQuery, kind: DbKind) -> Result<TableSelect, FilterProblem> {
    let mut sql = "select * from ".to_owned();
    if let Some(namespace) = &query.namespace {
        sql.push_str(&quoted(namespace, kind));
        sql.push('.');
    }
    sql.push_str(&quoted(&query.relation, kind));
    let mut select = TableSelect {
        sql,
        fields: Vec::new(),
    };
    let fields = [
        (FilterField::Where, &query.filter, " where (", ")"),
        (FilterField::OrderBy, &query.order, " order by ", ""),
    ];
    for (field, text, open, close) in fields {
        let Some(ends_in_comment) = check(field, text, kind)? else {
            continue;
        };
        select.sql.push_str(open);
        let start = select.sql.len();
        select.sql.push_str(text.trim());
        let range = start..select.sql.len();
        if ends_in_comment && !close.is_empty() {
            select.sql.push('\n');
        }
        select.sql.push_str(close);
        let offset = text.len() - text.trim_start().len();
        select.fields.push((field, range, offset));
        if statement_count(&select.sql, kind) != 1
            || classify(&select.sql, kind).read != ReadCheck::Reads
        {
            return Err(FilterProblem {
                field,
                kind: FilterProblemKind::NotARead,
                at: offset..offset + text.trim().len(),
            });
        }
    }
    Ok(select)
}

/// Whether `text` ends in a comment that runs to the end of its line; `None` when it holds
/// nothing for the server.
fn check(field: FilterField, text: &str, kind: DbKind) -> Result<Option<bool>, FilterProblem> {
    let problem = |kind, at| FilterProblem { field, kind, at };
    let (tokens, closed) = field_tokens(text, kind);
    let mut open = Vec::new();
    // `t.offset` is a name.
    let mut in_name = false;
    let mut after_name = false;
    for token in &tokens {
        let word = &text[token.range.clone()];
        let at = token.range.clone();
        match token.kind {
            TokenKind::Delimiter | TokenKind::DelimiterCommand | TokenKind::BatchSeparator => {
                return Err(problem(FilterProblemKind::EndsStatement, at));
            }
            TokenKind::ExecutableComment => {
                return Err(problem(FilterProblemKind::ExecutableComment, at));
            }
            TokenKind::Other if word == "(" => open.push(at),
            TokenKind::Other if word == ")" => {
                if open.pop().is_none() {
                    return Err(problem(FilterProblemKind::ParenthesisNotOpened, at));
                }
            }
            TokenKind::Word if open.is_empty() && !in_name => {
                let word = word.to_ascii_uppercase();
                if CLAUSES.contains(&word.as_str()) {
                    return Err(problem(FilterProblemKind::Clause(word), at));
                }
            }
            _ => {}
        }
        if !token.kind.is_trivia() {
            in_name = after_name && word == ".";
            after_name = matches!(token.kind, TokenKind::Word | TokenKind::QuotedIdentifier);
        }
    }
    if let (false, Some(last)) = (closed, tokens.last()) {
        return Err(problem(FilterProblemKind::NotClosed, last.range.clone()));
    }
    if let Some(at) = open.pop() {
        return Err(problem(FilterProblemKind::ParenthesisNotClosed, at));
    }
    if tokens.iter().all(|token| token.kind.is_trivia()) {
        return Ok(None);
    }
    let last = tokens
        .iter()
        .rfind(|token| token.kind != TokenKind::Whitespace);
    Ok(Some(
        last.is_some_and(|token| token.kind == TokenKind::LineComment),
    ))
}

/// The tokens of `text` as it reads inside a statement, where `DELIMITER` is a name, with ranges
/// in `text`; and whether the last one is closed, so that what follows `text` stays out of it.
fn field_tokens(text: &str, kind: DbKind) -> (Vec<Token>, bool) {
    const BEFORE: &str = "select (";
    const AFTER: &str = "\n)";
    let whole = format!("{BEFORE}{text}{AFTER}");
    let mut tokens = tokenize(&whole, kind);
    let closed = tokens
        .last()
        .is_some_and(|token| token.range == (whole.len() - 1..whole.len()));
    tokens.retain_mut(|token| {
        token.range.start = token.range.start.saturating_sub(BEFORE.len());
        token.range.end = token.range.end.saturating_sub(BEFORE.len()).min(text.len());
        !token.range.is_empty()
    });
    (tokens, closed)
}

/// `column` or `column desc`: what a click on the head of a column writes after `ORDER BY`. Quoted
/// only when it has to be, as people type it.
pub fn order_text(column: &str, descending: bool, kind: DbKind) -> String {
    let name = if CLAUSES.contains(&column.to_ascii_uppercase().as_str()) {
        quoted(column, kind)
    } else {
        quote_identifier(column, kind).into_owned()
    };
    let direction = if descending { " desc" } else { "" };
    format!("{name}{direction}")
}

/// `order` with one more column of [`order_text`] at its end.
pub fn add_order(order: &str, column: &str, kind: DbKind) -> String {
    let (head, tail) = split_tail(order, kind);
    match head.trim_end_matches([',', ' ']) {
        "" => lead(column, tail),
        head => format!("{head}, {column}{tail}"),
    }
}

/// `filter` with `condition` that rows must meet too, as [`condition`](crate::condition) writes it.
pub fn add_condition(filter: &str, condition: &str, kind: DbKind) -> String {
    let (head, tail) = split_tail(filter, kind);
    if head.is_empty() {
        return lead(condition, tail);
    }
    if binds_looser_than_and(head, kind) {
        format!("({head}) and {condition}{tail}")
    } else {
        format!("{head} and {condition}{tail}")
    }
}

fn lead(text: &str, tail: &str) -> String {
    match tail.trim() {
        "" => text.to_owned(),
        comment => format!("{text} {comment}"),
    }
}

/// `text` without leading space, cut before the spaces and comments at its end: what is added
/// goes between, or a `--` there would swallow it.
fn split_tail(text: &str, kind: DbKind) -> (&str, &str) {
    let (tokens, _) = field_tokens(text, kind);
    let end = tokens
        .iter()
        .rfind(|token| !token.kind.is_trivia())
        .map_or(0, |token| token.range.end);
    let (head, tail) = text.split_at(end);
    let tail = if tail.trim().is_empty() {
        ""
    } else {
        tail.trim_end()
    };
    (head.trim_start(), tail)
}

fn binds_looser_than_and(text: &str, kind: DbKind) -> bool {
    let (tokens, _) = field_tokens(text, kind);
    let mut depth = 0usize;
    let mut previous = "";
    for token in tokens.iter().filter(|token| !token.kind.is_trivia()) {
        let word = &text[token.range.clone()];
        match (token.kind, word) {
            (TokenKind::Other, "(") => depth += 1,
            (TokenKind::Other, ")") => depth = depth.saturating_sub(1),
            (TokenKind::Word, word)
                if depth == 0
                    && (word.eq_ignore_ascii_case("or") || word.eq_ignore_ascii_case("xor")) =>
            {
                return true;
            }
            (TokenKind::Other, "|") if depth == 0 && previous == "|" && kind == DbKind::MySql => {
                return true;
            }
            _ => {}
        }
        previous = word;
    }
    false
}
