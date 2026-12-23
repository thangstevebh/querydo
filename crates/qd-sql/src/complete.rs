use std::ops::Range;

use qd_core::DbKind;

use crate::is_reserved;
use crate::token::{Token, TokenKind, tokenize};

/// What the cursor expects, and the word a suggestion replaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    pub context: Context,
    /// The word the cursor is in or right after, else empty at the cursor. What has been typed is
    /// `text[replace.start..cursor]`; a chosen suggestion replaces the whole range.
    pub replace: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Context {
    /// At the start of a statement (`start`), or after a complete name or expression.
    Keyword { start: bool },
    /// After `FROM`, `JOIN`, `STRAIGHT_JOIN`, `INTO`, `UPDATE`, `TABLE`, `DESCRIBE`, and after
    /// `namespace.` there.
    Relation { namespace: Option<String> },
    /// In a select list, after `WHERE`, `ON`, `AND`, `OR`, `BY`, `SET`, `HAVING`, `RETURNING`,
    /// an operator or `(`; after `qualifier.` outside the places of a relation.
    Column {
        /// The name before the dot: a relation or its alias.
        qualifier: Option<String>,
        /// The relations the statement reads or writes, before and after the cursor.
        relations: Vec<RelationRef>,
    },
    /// In a string, a comment, a quoted name or a number.
    None,
}

/// A relation named in the statement. Names are as the server reads them: unquoted, and for
/// PostgreSQL an unquoted name in lower case. SQLite compares names without case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationRef {
    pub namespace: Option<String>,
    pub name: String,
    pub alias: Option<String>,
}

/// What a suggestion at `cursor` (a byte offset) should offer. Reads the tokens of the statement
/// the cursor is in; never fails, whatever the text.
pub fn completion_context(text: &str, cursor: usize, kind: DbKind) -> Completion {
    let mut cursor = cursor.min(text.len());
    while !text.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let tokens = tokenize(text, kind);
    let mut replace = cursor..cursor;
    let mut before_end = tokens.partition_point(|token| token.range.end <= cursor);
    let at = tokens
        .iter()
        .position(|token| token.range.start < cursor && cursor <= token.range.end);
    if let Some(index) = at {
        let token = &tokens[index];
        let inside = cursor < token.range.end || !is_closed(token, text, kind);
        let none = match token.kind {
            TokenKind::Word => {
                replace = token.range.clone();
                before_end = index;
                false
            }
            TokenKind::LineComment
            | TokenKind::Number
            | TokenKind::DelimiterCommand
            | TokenKind::BatchSeparator => true,
            TokenKind::BlockComment
            | TokenKind::ExecutableComment
            | TokenKind::String
            | TokenKind::QuotedIdentifier => inside || token.kind == TokenKind::QuotedIdentifier,
            TokenKind::Whitespace | TokenKind::Delimiter | TokenKind::Other => false,
        };
        if none {
            return Completion {
                context: Context::None,
                replace,
            };
        }
    }

    let is_boundary = |token: &Token| {
        matches!(
            token.kind,
            TokenKind::Delimiter | TokenKind::DelimiterCommand | TokenKind::BatchSeparator
        )
    };
    let start = tokens[..before_end]
        .iter()
        .rposition(is_boundary)
        .map_or(0, |i| i + 1);
    let end = tokens[before_end..]
        .iter()
        .position(is_boundary)
        .map_or(tokens.len(), |i| before_end + i);
    let significant = |range: Range<usize>| -> Vec<&Token> {
        tokens[range]
            .iter()
            .filter(|token| !token.kind.is_trivia())
            .collect()
    };
    let before = significant(start..before_end);
    let reader = Reader { text, kind };

    let context = match reader.qualifier(&before, replace.start) {
        Some((chain_start, qualifier)) => match reader.classify(&before[..chain_start]) {
            Class::Relation => Context::Relation {
                namespace: Some(qualifier),
            },
            Class::Column | Class::Keyword => Context::Column {
                qualifier: Some(qualifier),
                relations: reader.relations(&significant(start..end)),
            },
        },
        None => match reader.classify(&before) {
            Class::Keyword => Context::Keyword {
                start: before.is_empty(),
            },
            Class::Relation => Context::Relation { namespace: None },
            Class::Column => Context::Column {
                qualifier: None,
                relations: reader.relations(&significant(start..end)),
            },
        },
    };
    Completion { context, replace }
}

/// Relations after `FROM`, `JOIN`, `UPDATE` and `INTO` anywhere in `statement`, with their
/// aliases, as the suggestions read them.
pub(crate) fn statement_relations(statement: &str, kind: DbKind) -> Vec<RelationRef> {
    let tokens = tokenize(statement, kind);
    let significant: Vec<&Token> = tokens
        .iter()
        .filter(|token| !token.kind.is_trivia())
        .collect();
    Reader {
        text: statement,
        kind,
    }
    .relations(&significant)
}

/// The token `text` as a name the server reads: unquoted, and for PostgreSQL an unquoted name in
/// lower case. `None` for a reserved word or a token that is no name.
pub(crate) fn name_value(text: &str, token: TokenKind, kind: DbKind) -> Option<String> {
    match token {
        TokenKind::Word if is_reserved(text, kind) => None,
        TokenKind::Word if kind == DbKind::Postgres => Some(text.to_ascii_lowercase()),
        TokenKind::Word => Some(text.to_owned()),
        TokenKind::QuotedIdentifier => {
            let (open, close) = match text.chars().next() {
                Some('[') => ('[', ']'),
                Some(quote) => (quote, quote),
                None => return None,
            };
            let inner = text.strip_prefix(open)?.strip_suffix(close)?;
            Some(match open {
                '[' if kind == DbKind::SqlServer => inner.replace("]]", "]"),
                '[' => inner.to_owned(),
                quote => inner.replace(&format!("{quote}{quote}"), &quote.to_string()),
            })
        }
        _ => None,
    }
}

/// Only the last token can run to the end of the text unclosed.
fn is_closed(token: &Token, text: &str, kind: DbKind) -> bool {
    if token.range.end < text.len() {
        return true;
    }
    let alone = format!("{} ", &text[token.range.clone()]);
    tokenize(&alone, kind)
        .first()
        .is_some_and(|first| first.range.end == token.range.len())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Keyword,
    Relation,
    Column,
}

/// Clauses after which relations are named.
const RELATION_CLAUSES: [&str; 7] = [
    "FROM",
    "JOIN",
    "STRAIGHT_JOIN",
    "INTO",
    "UPDATE",
    "TABLE",
    "DESCRIBE",
];
/// Clauses whose operands are expressions over columns.
const COLUMN_CLAUSES: [&str; 8] = [
    "SELECT",
    "WHERE",
    "ON",
    "BY",
    "SET",
    "HAVING",
    "RETURNING",
    "USING",
];
/// Clauses whose operands are values, not columns.
const VALUE_CLAUSES: [&str; 3] = ["VALUES", "LIMIT", "OFFSET"];
/// Words after which an operand comes, besides the column clauses.
const OPERAND_WORDS: [&str; 16] = [
    "AND", "OR", "NOT", "WHEN", "THEN", "ELSE", "CASE", "DISTINCT", "ALL", "IN", "LIKE", "ILIKE",
    "IS", "BETWEEN", "ANY", "SOME",
];
/// Words before `(` that open a subquery or a list of values rather than an expression.
const QUERY_OPENERS: [&str; 6] = ["FROM", "JOIN", "AS", "EXISTS", "LATERAL", "VALUES"];
/// Words that can follow a relation and are not reserved in every dialect.
const NOT_ALIASES: [&str; 2] = ["SET", "OVERRIDING"];

struct Reader<'a> {
    text: &'a str,
    kind: DbKind,
}

impl Reader<'_> {
    fn str(&self, token: &Token) -> &str {
        &self.text[token.range.clone()]
    }

    fn is_word(&self, token: &Token, words: &[&str]) -> bool {
        token.kind == TokenKind::Word
            && words
                .iter()
                .any(|word| word.eq_ignore_ascii_case(self.str(token)))
    }

    fn is_symbol(&self, token: &Token, symbol: &str) -> bool {
        token.kind == TokenKind::Other && self.str(token) == symbol
    }

    fn name(&self, token: &Token) -> Option<String> {
        name_value(self.str(token), token.kind, self.kind)
    }

    /// `a.b.` right before the word being typed: where the chain starts, and its last name.
    fn qualifier(&self, before: &[&Token], word_start: usize) -> Option<(usize, String)> {
        let dot = before.last()?;
        if !self.is_symbol(dot, ".") || dot.range.end != word_start {
            return None;
        }
        let mut start = before.len() - 1;
        let last = self.name(before.get(start.checked_sub(1)?)?)?;
        start -= 1;
        while start >= 2
            && self.is_symbol(before[start - 1], ".")
            && self.name(before[start - 2]).is_some()
        {
            start -= 2;
        }
        Some((start, last))
    }

    /// Walks back to the clause the cursor is in, skipping closed parentheses.
    fn classify(&self, before: &[&Token]) -> Class {
        let mut depth = 0usize;
        for index in (0..before.len()).rev() {
            let token = before[index];
            if self.is_symbol(token, ")") {
                depth += 1;
            } else if self.is_symbol(token, "(") {
                if depth == 0 {
                    return self.inside_parentheses(&before[..index], before);
                }
                depth -= 1;
            } else if depth == 0 && token.kind == TokenKind::Word {
                if self.is_word(token, &RELATION_CLAUSES)
                    || (index == 0 && self.is_word(token, &["DESC"]))
                {
                    let after = &before[index + 1..];
                    let words = |words: &[&str]| {
                        after.len() == words.len()
                            && after.iter().zip(words).all(|(t, w)| self.is_word(t, &[w]))
                    };
                    let next_name = after.is_empty()
                        || words(&["IF", "EXISTS"])
                        || words(&["IF", "NOT", "EXISTS"])
                        || (self.is_word(token, &["FROM"])
                            && after.last().is_some_and(|last| self.is_symbol(last, ",")));
                    return if next_name {
                        Class::Relation
                    } else {
                        Class::Keyword
                    };
                }
                if self.is_word(token, &COLUMN_CLAUSES) {
                    return self.operand_or_keyword(before);
                }
                if self.is_word(token, &VALUE_CLAUSES) {
                    return Class::Keyword;
                }
            }
        }
        Class::Keyword
    }

    /// Inside a `(` not closed before the cursor; `outside` is what comes before it.
    fn inside_parentheses(&self, outside: &[&Token], before: &[&Token]) -> Class {
        if let Some(opener) = outside.last() {
            if self.is_word(opener, &QUERY_OPENERS) {
                return Class::Keyword;
            }
            let mut name_start = outside.len();
            while name_start > 0 && self.name(outside[name_start - 1]).is_some() {
                name_start -= 1;
                if name_start > 0 && self.is_symbol(outside[name_start - 1], ".") {
                    name_start -= 1;
                } else {
                    break;
                }
            }
            if name_start < outside.len() && name_start > 0 {
                let clause = outside[name_start - 1];
                if self.is_word(clause, &["INTO"]) {
                    return Class::Column;
                }
                if self.is_word(clause, &["TABLE"]) {
                    return Class::Keyword;
                }
            }
        }
        self.operand_or_keyword(before)
    }

    fn operand_or_keyword(&self, before: &[&Token]) -> Class {
        let Some(&previous) = before.last() else {
            return Class::Keyword;
        };
        let operand = match previous.kind {
            TokenKind::Other => match self.str(previous) {
                "(" | "," | "=" | "<" | ">" | "+" | "-" | "/" | "%" | "|" | "!" | "^" | "~"
                | "&" => true,
                "*" => !before.len().checked_sub(2).is_some_and(|i| {
                    let star_follows = before[i];
                    self.is_symbol(star_follows, ",")
                        || self.is_symbol(star_follows, "(")
                        || self.is_symbol(star_follows, ".")
                        || self.is_word(star_follows, &["SELECT", "DISTINCT", "ALL"])
                }),
                _ => false,
            },
            TokenKind::Word => {
                self.is_word(previous, &COLUMN_CLAUSES) || self.is_word(previous, &OPERAND_WORDS)
            }
            _ => false,
        };
        if operand {
            Class::Column
        } else {
            Class::Keyword
        }
    }

    /// Relations after `FROM`, `JOIN`, `UPDATE` and `INTO`, with their aliases. `FROM` inside a
    /// function's parentheses (`extract(year from at)`) names no relation.
    fn relations(&self, statement: &[&Token]) -> Vec<RelationRef> {
        let mut out: Vec<RelationRef> = Vec::new();
        let mut in_function = Vec::new();
        let mut index = 0;
        while index < statement.len() {
            let token = statement[index];
            if self.is_symbol(token, "(") {
                let function = index
                    .checked_sub(1)
                    .map(|i| statement[i])
                    .is_some_and(|previous| {
                        previous.kind == TokenKind::Word
                            && !self.is_word(previous, &QUERY_OPENERS)
                            && !self.is_word(previous, &OPERAND_WORDS)
                            && !self.is_word(previous, &COLUMN_CLAUSES)
                            && !self.is_word(previous, &RELATION_CLAUSES)
                    });
                in_function.push(function);
            } else if self.is_symbol(token, ")") {
                in_function.pop();
            } else if self.is_word(token, &["FROM", "JOIN", "STRAIGHT_JOIN", "UPDATE", "INTO"])
                && !in_function.last().copied().unwrap_or(false)
            {
                let list = self.is_word(token, &["FROM"]);
                index = self.read_relations(statement, index + 1, list, &mut out);
                continue;
            }
            index += 1;
        }
        out
    }

    /// Reads `name [AS] [alias]`, and for a `FROM` list more after each `,`. Returns where it
    /// stopped.
    fn read_relations(
        &self,
        statement: &[&Token],
        mut index: usize,
        list: bool,
        out: &mut Vec<RelationRef>,
    ) -> usize {
        loop {
            while index < statement.len() && self.is_word(statement[index], &["ONLY", "LATERAL"]) {
                index += 1;
            }
            let mut parts = Vec::new();
            if index < statement.len() && self.is_symbol(statement[index], "(") {
                let after = self.skip_parentheses(statement, index);
                let inner_end = if self.is_symbol(statement[after - 1], ")") {
                    after - 1
                } else {
                    after
                };
                for relation in self.relations(&statement[index + 1..inner_end]) {
                    if !out.contains(&relation) {
                        out.push(relation);
                    }
                }
                index = after;
            } else {
                while let Some(name) = statement.get(index).and_then(|token| self.name(token)) {
                    parts.push(name);
                    index += 1;
                    if statement
                        .get(index)
                        .is_some_and(|token| self.is_symbol(token, "."))
                    {
                        index += 1;
                    } else {
                        break;
                    }
                }
                if parts.is_empty() {
                    return index;
                }
            }
            if statement
                .get(index)
                .is_some_and(|token| self.is_word(token, &["AS"]))
            {
                index += 1;
            }
            let alias = statement
                .get(index)
                .filter(|token| !self.is_word(token, &NOT_ALIASES))
                .and_then(|token| self.name(token));
            if alias.is_some() {
                index += 1;
            }
            if let Some(name) = parts.pop() {
                let relation = RelationRef {
                    namespace: parts.pop(),
                    name,
                    alias,
                };
                if !out.contains(&relation) {
                    out.push(relation);
                }
            }
            if list
                && statement
                    .get(index)
                    .is_some_and(|token| self.is_symbol(token, ","))
            {
                index += 1;
                continue;
            }
            return index;
        }
    }

    /// From a `(` to after its `)`, or to the end.
    fn skip_parentheses(&self, statement: &[&Token], mut index: usize) -> usize {
        let mut depth = 0;
        while let Some(token) = statement.get(index) {
            index += 1;
            if self.is_symbol(token, "(") {
                depth += 1;
            } else if self.is_symbol(token, ")") {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
        }
        index
    }
}
