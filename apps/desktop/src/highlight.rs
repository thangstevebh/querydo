//! Highlighting with the tokenizer of `qd-sql`, by the database of the tab: strings, comments, `$$`
//! and `DELIMITER` color the way the engine splits them.

use std::ops::Range;
use std::rc::Rc;
use std::sync::LazyLock;

use gpui_kit::component::input::{
    EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter,
    InputHighlighterFactory, Rope,
};
use gpui_kit::{Context, HighlightStyle, SharedString, Window};
use qd_core::DbKind;
use qd_sql::{TokenKind, is_keyword, tokenize};

/// Over this, a tab is plain text: tokenizing 1 MB takes about 10 ms a keystroke (5.6).
pub const PLAIN_TEXT_OVER: usize = 1024 * 1024;

/// The database whose SQL an editor without a connection is written in.
pub const NO_CONNECTION: DbKind = DbKind::Postgres;

/// The editor's names of the dialects: `qd-postgres`, `qd-mysql`.
static LANGUAGES: LazyLock<[(DbKind, String); DbKind::ALL.len()]> =
    LazyLock::new(|| DbKind::ALL.map(|kind| (kind, format!("qd-{}", kind.schemes()[0]))));

pub fn language(kind: DbKind) -> &'static str {
    let named = LANGUAGES.iter().find(|(of, _)| *of == kind);
    named.map_or("", |(_, name)| name)
}

fn kind_of(language: &str) -> Option<DbKind> {
    let named = LANGUAGES.iter().find(|(_, name)| name == language);
    named.map(|(kind, _)| *kind)
}

/// The value panel's JSON: keys, strings, numbers and `true`, `false`, `null`.
pub const JSON: &str = "qd-json";
/// The value panel's hex dump: the offsets and the printable characters in the second color.
pub const HEX: &str = "qd-hex";

#[derive(Clone, Copy)]
enum Language {
    Sql(DbKind),
    Json,
    Hex,
}

impl Language {
    fn of(name: &str) -> Option<Self> {
        match name {
            JSON => Some(Language::Json),
            HEX => Some(Language::Hex),
            name => kind_of(name).map(Language::Sql),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Language::Sql(kind) => language(kind),
            Language::Json => JSON,
            Language::Hex => HEX,
        }
    }

    fn runs(self, text: &str) -> Vec<(Range<usize>, &'static str)> {
        match self {
            Language::Sql(kind) => runs(text, kind),
            Language::Json => json_runs(text),
            Language::Hex => hex_runs(text),
        }
    }
}

pub fn factory() -> InputHighlighterFactory {
    Rc::new(|name| {
        let language = Language::of(name)?;
        Some(Box::new(Highlighter {
            language,
            runs: Vec::new(),
        }) as Box<dyn InputHighlighter>)
    })
}

struct Highlighter {
    language: Language,
    /// Styled token ranges, in order; text between them has no style.
    runs: Vec<(Range<usize>, &'static str)>,
}

impl InputHighlighter for Highlighter {
    fn language(&self) -> SharedString {
        self.language.name().into()
    }

    fn update(
        &mut self,
        _: Option<InputEdit>,
        text: &Rope,
        _: bool,
        _: &mut Window,
        _: &mut Context<EditorState>,
    ) {
        self.runs = if text.len() > PLAIN_TEXT_OVER {
            Vec::new()
        } else {
            self.language.runs(&text.to_string())
        };
    }

    fn styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let mut styles = Vec::new();
        let mut at = range.start;
        let first = self.runs.partition_point(|(run, _)| run.end <= range.start);
        for (run, name) in &self.runs[first..] {
            if run.start >= range.end {
                break;
            }
            let start = run.start.max(range.start);
            let end = run.end.min(range.end);
            if start > at {
                styles.push((at..start, HighlightStyle::default()));
            }
            styles.push((start..end, resolver.style(name).unwrap_or_default()));
            at = end;
        }
        if at < range.end {
            styles.push((at..range.end, HighlightStyle::default()));
        }
        styles
    }

    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }
}

/// The style name of each token that has one, by the names of the theme (`crate::theme`).
fn runs(text: &str, kind: DbKind) -> Vec<(Range<usize>, &'static str)> {
    let tokens = tokenize(text, kind);
    let mut runs = Vec::new();
    for (ix, token) in tokens.iter().enumerate() {
        let name = match token.kind {
            TokenKind::LineComment | TokenKind::BlockComment | TokenKind::ExecutableComment => {
                "comment"
            }
            TokenKind::String => "string",
            TokenKind::Number => "number",
            TokenKind::Delimiter => "punctuation.delimiter",
            TokenKind::DelimiterCommand | TokenKind::BatchSeparator => "keyword",
            TokenKind::Other => "operator",
            TokenKind::Word => {
                let word = &text[token.range.clone()];
                if is_keyword(word, kind) {
                    "keyword"
                } else if called(&tokens[ix + 1..], text) {
                    "function"
                } else {
                    continue;
                }
            }
            TokenKind::Whitespace | TokenKind::QuotedIdentifier => continue,
        };
        runs.push((token.range.clone(), name));
    }
    runs
}

/// Formatted JSON, or the first part of it: a string followed by `:` is a key.
fn json_runs(text: &str) -> Vec<(Range<usize>, &'static str)> {
    let bytes = text.as_bytes();
    let mut runs = Vec::new();
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let start = at;
        let name = match byte {
            b'"' => {
                at += 1;
                while let Some(&byte) = bytes.get(at) {
                    at += 1;
                    match byte {
                        b'\\' => at += 1,
                        b'"' => break,
                        _ => {}
                    }
                }
                at = at.min(bytes.len());
                let next = bytes[at..].iter().find(|byte| !byte.is_ascii_whitespace());
                if next == Some(&b':') {
                    "property"
                } else {
                    "string"
                }
            }
            b'-' | b'0'..=b'9' => {
                at += bytes[at..]
                    .iter()
                    .take_while(|byte| {
                        matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
                    })
                    .count();
                "number"
            }
            b'a'..=b'z' => {
                at += bytes[at..]
                    .iter()
                    .take_while(|byte| byte.is_ascii_lowercase())
                    .count();
                "keyword"
            }
            _ => {
                at += 1;
                continue;
            }
        };
        runs.push((start..at, name));
    }
    runs
}

/// A hex dump of `crate::value_format::hex_dump`: on each line, the offset and the printable
/// characters, where the line is long enough to have them.
fn hex_runs(text: &str) -> Vec<(Range<usize>, &'static str)> {
    let column = text.lines().next().map_or(0, |line| {
        let wide = crate::value_format::hex_text_column(16);
        crate::value_format::hex_text_column(if line.len() > wide { 16 } else { 8 })
    });
    let mut runs = Vec::new();
    let mut start = 0;
    for line in text.split('\n') {
        if line.len() >= 8 {
            runs.push((start..start + 8, "label"));
        }
        if line.len() > column {
            runs.push((start + column..start + line.len(), "label"));
        }
        start += line.len() + 1;
    }
    runs
}

/// A word with `(` right after it is a function name, as `count(*)`; with a space between, it
/// is more often a table being defined, as `create table t (x int)`.
fn called(after: &[qd_sql::Token], text: &str) -> bool {
    after
        .first()
        .is_some_and(|token| &text[token.range.clone()] == "(")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(text: &str, kind: DbKind) -> Vec<(&str, &'static str)> {
        runs(text, kind)
            .into_iter()
            .map(|(range, name)| (&text[range], name))
            .collect()
    }

    #[test]
    fn tokens_get_the_names_of_the_theme() {
        assert_eq!(
            named(
                "select count(*), 'a;b' -- note\nfrom t (n) where n = 1;",
                DbKind::Postgres
            ),
            [
                ("select", "keyword"),
                ("count", "function"),
                ("(", "operator"),
                ("*", "operator"),
                (")", "operator"),
                (",", "operator"),
                ("'a;b'", "string"),
                ("-- note", "comment"),
                ("from", "keyword"),
                ("(", "operator"),
                (")", "operator"),
                ("where", "keyword"),
                ("=", "operator"),
                ("1", "number"),
                (";", "punctuation.delimiter"),
            ]
        );
    }

    #[test]
    fn the_dialect_decides_what_a_comment_is() {
        let text = "select 1 # not a comment in PostgreSQL";
        assert!(named(text, DbKind::MySql).contains(&("# not a comment in PostgreSQL", "comment")));
        assert!(
            !named(text, DbKind::Postgres)
                .iter()
                .any(|(_, name)| *name == "comment")
        );
    }

    fn json_named(text: &str) -> Vec<(&str, &'static str)> {
        json_runs(text)
            .into_iter()
            .map(|(range, name)| (&text[range], name))
            .collect()
    }

    #[test]
    fn json_keys_differ_from_strings() {
        let text = "{\n  \"a \\\" b\": \"x:\",\n  \"n\": -1.5e3,\n  \"t\": [true, null]\n}";
        assert_eq!(
            json_named(text),
            [
                ("\"a \\\" b\"", "property"),
                ("\"x:\"", "string"),
                ("\"n\"", "property"),
                ("-1.5e3", "number"),
                ("\"t\"", "property"),
                ("true", "keyword"),
                ("null", "keyword"),
            ]
        );
        assert_eq!(
            json_named("[\"cut in the mid"),
            [("\"cut in the mid", "string")]
        );
    }

    #[test]
    fn hex_offsets_and_characters_take_the_second_color() {
        for per_line in [8, 16] {
            let dump = crate::value_format::hex_dump(b".PNG....IHDR~ \x7f.", per_line);
            let column = crate::value_format::hex_text_column(per_line);
            let runs = hex_runs(&dump);
            let mut start = 0;
            let mut expected = Vec::new();
            for line in dump.split('\n') {
                expected.push((start..start + 8, "label"));
                expected.push((start + column..start + line.len(), "label"));
                start += line.len() + 1;
            }
            assert_eq!(runs, expected, "{per_line}");
            assert_eq!(
                &dump[runs[1].0.clone()],
                &".PNG....IHDR~ .."[..per_line.min(16)]
            );
        }
    }

    #[test]
    fn languages_name_the_database() {
        for kind in [DbKind::Postgres, DbKind::MySql, DbKind::Sqlite] {
            assert_eq!(kind_of(language(kind)), Some(kind));
        }
        assert_eq!(kind_of("sql"), None);
    }

    #[test]
    fn each_database_has_its_language() {
        let mut seen = Vec::new();
        for kind in DbKind::ALL {
            let name = language(kind);
            assert!(name.starts_with("qd-"), "{name}");
            assert!(!seen.contains(&name), "{name}");
            assert_eq!(kind_of(name), Some(kind));
            seen.push(name);
        }
        assert_eq!(kind_of("sql"), None);
        assert_eq!(kind_of(JSON), None);
        assert_eq!(kind_of("qd-"), None);
    }
}
