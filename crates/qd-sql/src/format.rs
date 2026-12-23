//! Formatting changes only the whitespace between tokens and the case of keywords. `layout`
//! decides where lines break. Each statement is lexed again afterwards and compared with the
//! original; a statement that would change is kept as it was.

mod layout;

use std::ops::Range;

use qd_core::DbKind;

use crate::keywords::{is_keyword, is_reserved};
use crate::split::split_tokens;
use crate::token::{Token, TokenKind, delimiter_argument, tokenize, tokenize_with_delimiter};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatOptions {
    /// Spaces per indent level.
    pub indent_width: usize,
    /// Columns a line may take before it breaks, where it has a place to.
    pub line_width: usize,
    /// Off: keywords stay as typed.
    pub uppercase_keywords: bool,
}

impl Default for FormatOptions {
    fn default() -> Self {
        Self {
            indent_width: 2,
            line_width: 80,
            uppercase_keywords: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Formatted {
    pub text: String,
    /// Statements in the text, formatted or kept.
    pub statements: usize,
    /// Statements left as they were, because formatting them would have changed their tokens.
    pub kept: Vec<Kept>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    /// Where the statement is in `Formatted::text`.
    pub range: Range<usize>,
    /// 1-based line of `Formatted::text` the statement starts on.
    pub line: usize,
}

pub fn format(text: &str, kind: DbKind) -> Formatted {
    format_with(text, kind, &FormatOptions::default())
}

/// Text between statements stays as it is, except that a statement sharing a line with the
/// one before moves to its own line.
pub fn format_with(text: &str, kind: DbKind, options: &FormatOptions) -> Formatted {
    let tokens = tokenize(text, kind);
    let statements = split_tokens(text, &tokens, kind);
    let style = Style {
        newline: if text.contains("\r\n") { "\r\n" } else { "\n" },
        indent_width: options.indent_width,
        line_width: options.line_width,
        uppercase: options.uppercase_keywords,
    };
    let mut out = Output::with_capacity(text.len() + text.len() / 4);
    let mut kept = Vec::new();
    let mut delimiter = ";";
    let mut next = 0;
    let mut last = 0;
    for statement in &statements {
        let range = statement.range.clone();
        while next < tokens.len() && tokens[next].range.end <= range.start {
            let token = &tokens[next];
            if token.kind == TokenKind::DelimiterCommand
                && let Some(argument) = delimiter_argument(&text[token.range.clone()])
            {
                delimiter = argument;
            }
            next += 1;
        }
        let first = next;
        while next < tokens.len() && tokens[next].range.start < range.end {
            next += 1;
        }
        let own: Vec<Token> = tokens[first..next]
            .iter()
            .map(|token| Token {
                kind: token.kind,
                range: token.range.start..token.range.end.min(range.end),
            })
            .collect();
        let gap = &text[last..range.start];
        let formatted = Some(layout::layout(text, &own, kind, &style))
            .filter(|formatted| unchanged(text, &own, formatted, kind, delimiter));
        match formatted {
            Some(formatted) => {
                if last > 0 && !gap.contains(['\n', '\r']) {
                    out.push(gap.trim_end());
                    out.push(style.newline);
                } else {
                    out.push(gap);
                }
                out.push(&formatted);
            }
            None => {
                out.push(gap);
                let start = out.text.len();
                let line = out.line;
                out.push(&text[range.clone()]);
                kept.push(Kept {
                    range: start..out.text.len(),
                    line,
                });
            }
        }
        last = range.end;
    }
    out.push(&text[last..]);
    Formatted {
        text: out.text,
        statements: statements.len(),
        kept,
    }
}

struct Output {
    text: String,
    line: usize,
}

impl Output {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            text: String::with_capacity(capacity),
            line: 1,
        }
    }

    fn push(&mut self, piece: &str) {
        self.line += piece.bytes().filter(|&b| b == b'\n').count();
        self.text.push_str(piece);
    }
}

struct Style {
    newline: &'static str,
    indent_width: usize,
    line_width: usize,
    uppercase: bool,
}

// ── Atoms ────────────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AtomKind {
    Keyword,
    /// Names, `a.b.c` chains, `@var`, `:name`, `$1`, executable comments.
    Name,
    /// Strings and numbers.
    Value,
    /// Brackets, commas and operators; glued operator characters are one symbol (`->>`).
    Symbol,
    Delimiter,
    LineComment,
    BlockComment,
}

/// What the formatter places: one token, or tokens that stay glued together.
struct Atom {
    kind: AtomKind,
    /// Token indexes.
    first: usize,
    last: usize,
    /// The whitespace token before it, if any.
    space: Option<usize>,
    /// A `.` or a sigil at its end takes the next glued token.
    open: bool,
}

/// Characters that glue into one operator symbol.
const OPERATOR: &str = "=<>!+-*/%|~^&#@?:";
/// Operators made only of these may get whitespace around them: the others can be prefixes
/// (`U&'…'`, `@var`, `:name`, `?1`) or need care (`#>`, `@>`).
const SPACEABLE: &str = "=<>!+-*/%|~^";

fn token_text<'a>(text: &'a str, token: &Token) -> &'a str {
    &text[token.range.clone()]
}

/// Whether a keyword is written in upper case. Table names depend on case in MySQL on Linux, so
/// there only words that cannot be a bare name change.
fn upper_cased(word: &str, kind: DbKind) -> bool {
    match kind {
        DbKind::MySql => is_reserved(word, kind),
        DbKind::Postgres | DbKind::Sqlite | DbKind::SqlServer => is_keyword(word, kind),
    }
}

fn has_line_break(text: &str, tokens: &[Token]) -> bool {
    tokens
        .iter()
        .any(|token| token_text(text, token).contains(['\n', '\r']))
}

fn is_operator(text: &str, token: &Token) -> bool {
    token.kind == TokenKind::Other && {
        let s = token_text(text, token);
        s.len() == 1 && OPERATOR.contains(s)
    }
}

fn is_other(text: &str, token: &Token, s: &str) -> bool {
    token.kind == TokenKind::Other && token_text(text, token) == s
}

fn is_operand(token: &Token) -> bool {
    matches!(
        token.kind,
        TokenKind::Word | TokenKind::Number | TokenKind::String | TokenKind::QuotedIdentifier
    )
}

/// `@`, `?` and a lone `:` glued to a name or value start a name: `@var`, `?1`, `:name`.
fn is_sigil(text: &str, tokens: &[Token], i: usize) -> bool {
    let token = &tokens[i];
    let s = token_text(text, token);
    if token.kind != TokenKind::Other || !matches!(s, "@" | "?" | ":") {
        return false;
    }
    if s == ":" && i > 0 && is_other(text, &tokens[i - 1], ":") {
        return false;
    }
    tokens.get(i + 1).is_some_and(|next| {
        is_operand(next) && !(s == ":" && next.kind == TokenKind::String)
            || (s == "@" && is_other(text, next, "@"))
    })
}

/// The `-` of `a=-1`: no server reads `=-` as one operator. PostgreSQL would with `!` or `%` in it.
fn starts_sign(text: &str, tokens: &[Token], i: usize) -> bool {
    let is_sign = is_other(text, &tokens[i], "-") || is_other(text, &tokens[i], "+");
    is_sign
        && tokens
            .get(i + 1)
            .is_some_and(|next| is_operand(next) || is_other(text, next, "("))
        && tokens[..i]
            .iter()
            .rev()
            .take_while(|token| is_operator(text, token))
            .all(|token| matches!(token_text(text, token), "=" | "<" | ">" | "*" | "/"))
}

/// Whether whitespace may go between `tokens[i - 1]` and `tokens[i]`, two glued tokens,
/// without changing how the text lexes or what it means.
fn separable(text: &str, tokens: &[Token], i: usize) -> bool {
    use TokenKind::{BlockComment, Delimiter, LineComment, Number, QuotedIdentifier, Word};
    let (a, b) = (&tokens[i - 1], &tokens[i]);
    if matches!(a.kind, LineComment | BlockComment) || matches!(b.kind, LineComment | BlockComment)
    {
        return true;
    }
    if a.kind == Delimiter
        || is_other(text, a, ",")
        || is_other(text, a, "(")
        || is_other(text, a, ";")
        || is_other(text, b, ")")
    {
        return true;
    }
    if is_other(text, a, ")") && matches!(b.kind, Word | Number | QuotedIdentifier) {
        return true;
    }
    let (a_op, b_op) = (is_operator(text, a), is_operator(text, b));
    if a_op == b_op {
        return a_op && starts_sign(text, tokens, i);
    }
    let run = |range: Range<usize>| -> String {
        tokens[range]
            .iter()
            .map(|token| token_text(text, token))
            .collect()
    };
    if a_op {
        let start = (0..i)
            .rev()
            .take_while(|&j| is_operator(text, &tokens[j]))
            .last()
            .unwrap_or(i - 1);
        let operator = run(start..i);
        // MySQL takes `--` followed by whitespace as a comment.
        operator.chars().all(|c| SPACEABLE.contains(c))
            && !operator.contains("--")
            && (is_operand(b) || is_other(text, b, "("))
    } else {
        let end = (i..tokens.len())
            .take_while(|&j| is_operator(text, &tokens[j]))
            .last()
            .unwrap_or(i);
        let operator = run(i..end + 1);
        operator.chars().all(|c| SPACEABLE.contains(c)) && (is_operand(a) || is_other(text, a, ")"))
    }
}

fn atoms(text: &str, tokens: &[Token], kind: DbKind) -> Vec<Atom> {
    let mut atoms: Vec<Atom> = Vec::with_capacity(tokens.len() / 2 + 1);
    let mut space = None;
    for (i, token) in tokens.iter().enumerate() {
        let s = token_text(text, token);
        if token.kind == TokenKind::Whitespace {
            space = Some(i);
            continue;
        }
        let glued = space.is_none();
        let space = space.take();
        if glued && let Some(previous) = atoms.last_mut() {
            let joins = if previous.open {
                is_operand(token) || is_other(text, token, "*") || is_sigil(text, tokens, i)
            } else if token.kind == TokenKind::Other && s == "." {
                matches!(previous.kind, AtomKind::Name | AtomKind::Keyword)
            } else {
                previous.kind == AtomKind::Symbol
                    && is_operator(text, token)
                    && is_operator(text, &tokens[previous.last])
                    && !starts_sign(text, tokens, i)
            };
            if joins {
                previous.last = i;
                if previous.kind == AtomKind::Keyword || token.kind == TokenKind::Other && s == "."
                {
                    previous.kind = AtomKind::Name;
                }
                previous.open =
                    (token.kind == TokenKind::Other && s == ".") || is_sigil(text, tokens, i);
                continue;
            }
        }
        let (kind, open) = match token.kind {
            TokenKind::Whitespace => unreachable!("skipped above"),
            TokenKind::LineComment => (AtomKind::LineComment, false),
            TokenKind::BlockComment => (AtomKind::BlockComment, false),
            TokenKind::String | TokenKind::Number => (AtomKind::Value, false),
            TokenKind::Delimiter => (AtomKind::Delimiter, false),
            TokenKind::Word if is_keyword(s, kind) => (AtomKind::Keyword, false),
            TokenKind::Word
            | TokenKind::QuotedIdentifier
            | TokenKind::ExecutableComment
            | TokenKind::DelimiterCommand
            | TokenKind::BatchSeparator => (AtomKind::Name, false),
            TokenKind::Other if s == ";" => (AtomKind::Delimiter, false),
            TokenKind::Other if s == "." => (AtomKind::Name, true),
            TokenKind::Other if is_sigil(text, tokens, i) => (AtomKind::Name, true),
            TokenKind::Other if s.len() > 1 => (AtomKind::Name, false),
            TokenKind::Other => (AtomKind::Symbol, false),
        };
        atoms.push(Atom {
            kind,
            first: i,
            last: i,
            space,
            open,
        });
    }
    atoms
}

// ── Check ────────────────────────────────────────────────────────────────────────────────────

/// The formatted statement lexes to the same tokens, apart from the case of keywords; tokens
/// glued in the original stay glued unless `separable`, and tokens apart stay apart except
/// inside brackets and before a comma.
fn unchanged(
    text: &str,
    before: &[Token],
    after_text: &str,
    kind: DbKind,
    delimiter: &str,
) -> bool {
    let after = tokenize_with_delimiter(after_text, kind, delimiter);
    let significant = |tokens: &[Token]| -> Vec<usize> {
        (0..tokens.len())
            .filter(|&i| tokens[i].kind != TokenKind::Whitespace)
            .collect()
    };
    let (b, a) = (significant(before), significant(&after));
    if b.len() != a.len() {
        return false;
    }
    for (n, (&i, &j)) in b.iter().zip(&a).enumerate() {
        let (old, new) = (&before[i], &after[j]);
        if old.kind != new.kind {
            return false;
        }
        let (old_text, new_text) = (token_text(text, old), token_text(after_text, new));
        if old_text != new_text {
            let keyword_case = old.kind == TokenKind::Word
                && old_text.eq_ignore_ascii_case(new_text)
                && upper_cased(old_text, kind);
            if !keyword_case {
                return false;
            }
        }
        if n == 0 {
            continue;
        }
        let (old_before, new_before) = (b[n - 1], a[n - 1]);
        let fine = match (i > old_before + 1, j > new_before + 1) {
            (false, false) => true,
            (false, true) => separable(text, before, i),
            (true, false) => {
                is_other(text, &before[old_before], "(")
                    || is_other(text, old, ")")
                    || is_other(text, old, ",")
            }
            // PostgreSQL joins two strings only across a line break.
            (true, true) if old.kind == TokenKind::String => {
                before[old_before].kind != TokenKind::String
                    || has_line_break(text, &before[old_before + 1..i])
                        == has_line_break(after_text, &after[new_before + 1..j])
            }
            (true, true) => true,
        };
        if !fine {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pg(text: &str) -> String {
        format(text, DbKind::Postgres).text
    }

    #[test]
    fn keeps_strings_comments_and_glue() {
        let text = "select $q$ two   spaces $q$, doc->>'k', x::int, f(a) from t -- c\nwhere a=1";
        assert_eq!(
            pg(text),
            "SELECT $q$ two   spaces $q$, doc->>'k', x::INT, f(a)\nFROM t -- c\nWHERE a = 1"
        );
    }

    #[test]
    fn separable_pairs() {
        let cases = [
            ("a=1", DbKind::Postgres, [true, true].as_slice()),
            ("a->>'k'", DbKind::Postgres, &[true, false, false, true]),
            ("U&'x'", DbKind::Postgres, &[false, false]),
            ("@a:=1", DbKind::MySql, &[false, false, false, false]),
            ("5--1", DbKind::MySql, &[true, false, false]),
            ("f(x)", DbKind::Postgres, &[false, true, true]),
            ("t.a", DbKind::Postgres, &[false, false]),
            ("a>=-1", DbKind::Postgres, &[true, false, true, true]),
            ("a!=-1", DbKind::Postgres, &[true, false, false, true]),
        ];
        for (text, kind, expected) in cases {
            let tokens = tokenize(text, kind);
            let got: Vec<bool> = (1..tokens.len())
                .map(|i| separable(text, &tokens, i))
                .collect();
            assert_eq!(got, expected, "{text}");
        }
    }

    #[test]
    fn a_statement_that_would_change_is_kept() {
        let text = "select 1";
        let tokens = tokenize(text, DbKind::Postgres);
        assert!(unchanged(text, &tokens, "SELECT 1", DbKind::Postgres, ";"));
        assert!(!unchanged(text, &tokens, "SELECT 2", DbKind::Postgres, ";"));
        assert!(!unchanged(text, &tokens, "SELECT1", DbKind::Postgres, ";"));
        let text = "select f(x)";
        let tokens = tokenize(text, DbKind::Postgres);
        assert!(!unchanged(
            text,
            &tokens,
            "select f (x)",
            DbKind::Postgres,
            ";"
        ));
        let text = "select 'a'\n'b'";
        let tokens = tokenize(text, DbKind::Postgres);
        assert!(!unchanged(
            text,
            &tokens,
            "select 'a' 'b'",
            DbKind::Postgres,
            ";"
        ));
        let text = "select status from t";
        let tokens = tokenize(text, DbKind::MySql);
        assert!(!unchanged(
            text,
            &tokens,
            "SELECT STATUS FROM t",
            DbKind::MySql,
            ";"
        ));
    }
}
