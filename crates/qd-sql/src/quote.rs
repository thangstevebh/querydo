use std::borrow::Cow;

use qd_core::DbKind;

use crate::{TokenKind, is_keyword, is_reserved, tokenize};

/// `text` as one string literal of `kind`, whatever it holds: a name read from the catalog goes
/// into catalog queries this way, never spliced in raw.
///
/// - PostgreSQL: `'…'` with `'` doubled; text with `\` becomes `E'…'` with `\` doubled, so it
///   reads the same whatever `standard_conforming_strings` is.
/// - MySQL, MariaDB: `'…'` with `'` and `\` doubled. Under `NO_BACKSLASH_ESCAPES` text with `\`
///   reads with the `\` doubled; the literal still ends where it should.
/// - SQLite: `'…'` with `'` doubled.
/// - SQL Server: `N'…'` with `'` doubled: a Unicode string, as catalog names are `nvarchar`.
pub fn quote_literal(text: &str, kind: DbKind) -> String {
    let backslash = match kind {
        DbKind::Postgres | DbKind::MySql => text.contains('\\'),
        DbKind::Sqlite | DbKind::SqlServer => false,
    };
    let mut out = String::with_capacity(text.len() + 3);
    if backslash && kind == DbKind::Postgres {
        out.push('E');
    }
    if kind == DbKind::SqlServer {
        out.push('N');
    }
    out.push('\'');
    for c in text.chars() {
        match c {
            '\'' => out.push_str("''"),
            '\\' if backslash => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// Whether two names the server gives are one: MySQL, MariaDB, SQLite and SQL Server compare
/// column names, and here table names too, without case.
pub fn same_name(a: &str, b: &str, kind: DbKind) -> bool {
    a == b || (kind != DbKind::Postgres && a.eq_ignore_ascii_case(b))
}

/// The name the server reads in `word`, written without quotes: PostgreSQL folds `A` to `Z` to
/// lower case, and no other letter in a UTF-8 database; the others take it as written.
pub fn unquoted_name(word: &str, kind: DbKind) -> Cow<'_, str> {
    match kind {
        DbKind::Postgres => Cow::Owned(word.to_ascii_lowercase()),
        _ => Cow::Borrowed(word),
    }
}

/// `NAME` or `NAMESPACE.NAME`, quoted as in the dialect's SQL; [`unquoted_name`] reads what has
/// no quotes. `None` for anything else.
pub fn parse_name(text: &str, kind: DbKind) -> Option<Vec<String>> {
    let mut parts = Vec::new();
    let mut want_name = true;
    for token in tokenize(text, kind) {
        let piece = &text[token.range.clone()];
        match (want_name, token.kind) {
            (true, TokenKind::Word) => parts.push(unquoted_name(piece, kind).into_owned()),
            (true, TokenKind::QuotedIdentifier) => parts.push(unquote(piece)?),
            (false, TokenKind::Other) if piece == "." => {}
            _ => return None,
        }
        want_name = !want_name;
    }
    (!parts.is_empty() && !want_name && parts.len() <= 2).then_some(parts)
}

/// A name with a dot and one with a space, quoted as the dialect quotes them.
pub fn name_example(kind: DbKind) -> &'static str {
    match kind {
        DbKind::MySql => "`my.db`.`my table`",
        DbKind::Postgres | DbKind::Sqlite => "\"my.schema\".\"my table\"",
        DbKind::SqlServer => "[my.schema].[my table]",
    }
}

/// `"a""b"`, `` `a``b` `` or `[a]]b]`; `None` when unterminated, or quoted another way
/// (PostgreSQL `U&"…"`). SQLite reads `[…]` as written, but its tokenizer ends the name at the
/// first `]`, so `]]` never reaches here from SQLite.
fn unquote(piece: &str) -> Option<String> {
    let open = piece.chars().next()?;
    let close = match open {
        '"' | '`' => open,
        '[' => ']',
        _ => return None,
    };
    let inner = piece.strip_prefix(open)?.strip_suffix(close)?;
    let mut name = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == close && chars.next() != Some(close) {
            return None;
        }
        name.push(c);
    }
    Some(name)
}

/// `name` as written in SQL of `kind`: unchanged when it reads back as itself unquoted, else in
/// the dialect's quotes with those quotes doubled.
///
/// - PostgreSQL, as `quote_ident`: unquoted only for `[a-z_][a-z0-9_]*` that is not a keyword
///   outside the unreserved ones; unquoted names fold to lower case.
/// - MySQL, MariaDB: unquoted only for `[A-Za-z_][A-Za-z0-9_$]*` that is not reserved. A name
///   starting with a digit is quoted: `1e3` and `0x1f` read as numbers. So is one starting with
///   `$`, which MySQL 8.4 warns is deprecated.
/// - SQLite: unquoted only for `[A-Za-z_][A-Za-z0-9_]*` that is not a keyword.
/// - SQL Server: unquoted only for `[A-Za-z_][A-Za-z0-9_]*` that is not reserved; else in `[…]`
///   with `]` doubled. Names starting with `@` or `#` are quoted too: unquoted they are a variable
///   or a temporary table.
pub fn quote_identifier(name: &str, kind: DbKind) -> Cow<'_, str> {
    let (open, quote) = match kind {
        DbKind::MySql => ('`', '`'),
        DbKind::Postgres | DbKind::Sqlite => ('"', '"'),
        DbKind::SqlServer => ('[', ']'),
    };
    let mut chars = name.chars();
    let unquoted = chars.next().is_some_and(|c| is_plain(c, true, kind))
        && chars.all(|c| is_plain(c, false, kind))
        && !is_reserved(name, kind);
    if unquoted {
        return Cow::Borrowed(name);
    }
    let mut out = String::with_capacity(name.len() + 2);
    out.push(open);
    for c in name.chars() {
        if c == quote {
            out.push(quote);
        }
        out.push(c);
    }
    out.push(quote);
    Cow::Owned(out)
}

/// Whether an unquoted name of `kind` may hold `c`, at its start when `first`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuoteReason {
    Keyword,
    /// The server would read another name: [`unquoted_name`].
    Capitals,
    /// A space, an accent, a digit in front.
    Characters,
}

/// Why [`quote_identifier`] quotes `name`; ask only of a name it quotes.
pub fn quote_reason(name: &str, kind: DbKind) -> QuoteReason {
    if is_keyword(name, kind) {
        QuoteReason::Keyword
    } else if kind == DbKind::Postgres && name.chars().any(char::is_uppercase) {
        QuoteReason::Capitals
    } else {
        QuoteReason::Characters
    }
}

fn is_plain(c: char, first: bool, kind: DbKind) -> bool {
    let digit = !first && c.is_ascii_digit();
    match kind {
        DbKind::Postgres => c.is_ascii_lowercase() || c == '_' || digit,
        DbKind::MySql => c.is_ascii_alphabetic() || c == '_' || digit || (!first && c == '$'),
        DbKind::Sqlite | DbKind::SqlServer => c.is_ascii_alphabetic() || c == '_' || digit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KINDS: [DbKind; 4] = DbKind::ALL;
    const TEXTS: [&str; 9] = [
        "",
        "orders",
        "it's",
        "''",
        r"a\b",
        r"ends with \",
        r"\'; drop table t; --",
        "two\nlines\tand \"double\" quotes",
        "Říz káva 注文 🧾",
    ];

    #[test]
    fn literals_by_dialect() {
        assert_eq!(quote_literal("it's", DbKind::Postgres), "'it''s'");
        assert_eq!(quote_literal(r"a\b", DbKind::Postgres), r"E'a\\b'");
        assert_eq!(quote_literal(r"a\'b", DbKind::MySql), r"'a\\''b'");
        assert_eq!(quote_literal(r"a\'b", DbKind::Sqlite), r"'a\''b'");
        assert_eq!(quote_literal("", DbKind::Sqlite), "''");
        assert_eq!(quote_literal(r"a\'b", DbKind::SqlServer), r"N'a\''b'");
        assert_eq!(quote_literal("Říz", DbKind::SqlServer), "N'Říz'");
        assert_eq!(quote_literal("", DbKind::SqlServer), "N''");
    }

    #[test]
    fn only_postgres_tells_names_apart_by_case() {
        for kind in KINDS {
            assert!(same_name("id", "id", kind), "{kind:?}");
            assert_eq!(same_name("Id", "iD", kind), kind != DbKind::Postgres);
            assert!(!same_name("id", "idx", kind), "{kind:?}");
            assert!(!same_name("Ø", "ø", kind), "{kind:?}: ASCII only");
        }
    }

    #[test]
    fn sqlserver_identifiers() {
        for (name, quoted) in [
            ("orders", "orders"),
            ("Orders", "Orders"),
            ("_x1", "_x1"),
            ("order", "[order]"),
            ("TRAN", "[TRAN]"),
            ("name", "name"),
            ("with space", "[with space]"),
            ("1e3", "[1e3]"),
            ("a$b", "[a$b]"),
            ("@x", "[@x]"),
            ("#t", "[#t]"),
            ("a]b", "[a]]b]"),
            ("[x]", "[[x]]]"),
            ("say \"hi\"", "[say \"hi\"]"),
            ("říz_káva", "[říz_káva]"),
            ("", "[]"),
        ] {
            assert_eq!(
                quote_identifier(name, DbKind::SqlServer),
                quoted,
                "{name:?}"
            );
        }
    }

    #[test]
    fn identifiers_by_dialect() {
        let cases = [
            ("orders", "orders", "orders", "orders"),
            ("Orders", "\"Orders\"", "Orders", "Orders"),
            ("order", "\"order\"", "`order`", "\"order\""),
            ("name", "name", "name", "name"),
            ("left", "\"left\"", "`left`", "\"left\""),
            ("a$b", "\"a$b\"", "a$b", "\"a$b\""),
            (
                "with space",
                "\"with space\"",
                "`with space`",
                "\"with space\"",
            ),
            ("1e3", "\"1e3\"", "`1e3`", "\"1e3\""),
            ("$x", "\"$x\"", "`$x`", "\"$x\""),
            ("_x1", "_x1", "_x1", "_x1"),
            (
                "say \"hi\"",
                "\"say \"\"hi\"\"\"",
                "`say \"hi\"`",
                "\"say \"\"hi\"\"\"",
            ),
            (
                "back`tick",
                "\"back`tick\"",
                "`back``tick`",
                "\"back`tick\"",
            ),
            ("říz_káva", "\"říz_káva\"", "`říz_káva`", "\"říz_káva\""),
            ("", "\"\"", "``", "\"\""),
        ];
        for (name, postgres, mysql, sqlite) in cases {
            assert_eq!(
                quote_identifier(name, DbKind::Postgres),
                postgres,
                "{name:?}"
            );
            assert_eq!(quote_identifier(name, DbKind::MySql), mysql, "{name:?}");
            assert_eq!(quote_identifier(name, DbKind::Sqlite), sqlite, "{name:?}");
        }
    }

    /// Every quoted name is one closed quoted identifier for the tokenizer of the same dialect.
    #[test]
    fn every_quoted_name_is_one_token() {
        for kind in KINDS {
            for name in TEXTS
                .iter()
                .chain(&["order", "select", "x`y", "x\"y", "x]y", "[x]", "@x", "#t"])
            {
                let quoted = quote_identifier(name, kind);
                if quoted == *name {
                    continue;
                }
                let sql = format!("select 1 as {quoted}");
                let tokens = tokenize(&sql, kind);
                let last = tokens.last().unwrap();
                assert_eq!(last.kind, TokenKind::QuotedIdentifier, "{kind:?} {name:?}");
                assert_eq!(&sql[last.range.clone()], quoted, "{kind:?} {name:?}");
            }
        }
    }

    /// Whatever the text, the tokenizer of the same dialect reads the literal as one closed string.
    #[test]
    fn every_literal_is_one_string_token() {
        for kind in KINDS {
            for text in TEXTS {
                let literal = quote_literal(text, kind);
                let sql = format!("select {literal} as x");
                let tokens = tokenize(&sql, kind);
                let strings: Vec<_> = tokens
                    .iter()
                    .filter(|token| token.kind == TokenKind::String)
                    .collect();
                assert_eq!(strings.len(), 1, "{kind:?} {text:?}: {tokens:?}");
                assert_eq!(&sql[strings[0].range.clone()], literal, "{kind:?} {text:?}");
                assert!(sql.ends_with(" as x"));
            }
        }
    }

    fn parts(text: &str, kind: DbKind) -> Vec<String> {
        parse_name(text, kind).unwrap()
    }

    #[test]
    fn names_are_read_as_the_dialect_reads_them() {
        assert_eq!(
            parts("Public.Orders", DbKind::Postgres),
            ["public", "orders"]
        );
        assert_eq!(parts("Shop.Orders", DbKind::MySql), ["Shop", "Orders"]);
        assert_eq!(parts("main.Orders", DbKind::Sqlite), ["main", "Orders"]);
        assert_eq!(
            parts(r#""My.Schema"."a ""b""""#, DbKind::Postgres),
            ["My.Schema", r#"a "b""#]
        );
        assert_eq!(parts("`my.db`.`a``b`", DbKind::MySql), ["my.db", "a`b"]);
        assert_eq!(
            parts("main.[my table]", DbKind::Sqlite),
            ["main", "my table"]
        );
        assert_eq!(parts("public", DbKind::Postgres), ["public"]);
        assert_eq!(
            parts("[my.schema].[a]]b]", DbKind::SqlServer),
            ["my.schema", "a]b"]
        );
        assert_eq!(parts("dbo.Orders", DbKind::SqlServer), ["dbo", "Orders"]);
        assert_eq!(parts(r#"dbo."a""b""#, DbKind::SqlServer), ["dbo", r#"a"b"#]);
    }

    #[test]
    fn other_names_are_refused() {
        for (text, kind) in [
            ("", DbKind::Postgres),
            ("a.", DbKind::Postgres),
            (".a", DbKind::Postgres),
            ("a.b.c", DbKind::Postgres),
            ("a b", DbKind::Postgres),
            ("a .b", DbKind::Postgres),
            (r#""unterminated"#, DbKind::Postgres),
            (r#""a"b""#, DbKind::Postgres),
            (r#"U&"d\0061t""#, DbKind::Postgres),
            (r#""db".t"#, DbKind::MySql),
            ("a;b", DbKind::Postgres),
            ("[a]]", DbKind::SqlServer),
            ("[a", DbKind::SqlServer),
        ] {
            assert_eq!(parse_name(text, kind), None, "{text}");
        }
    }

    #[test]
    fn the_example_of_a_name_reads_back() {
        for kind in KINDS {
            let parts = parse_name(name_example(kind), kind).unwrap();
            assert_eq!(parts.len(), 2, "{kind:?}");
            let written: Vec<_> = parts
                .iter()
                .map(|part| quote_identifier(part, kind))
                .collect();
            assert_eq!(written.join("."), name_example(kind));
        }
    }

    /// `select 1 as ŠÁLEK_Káva` names its column `ŠÁlek_káva` on PostgreSQL 18.
    #[test]
    fn postgres_folds_only_ascii_capitals() {
        assert_eq!(unquoted_name("ŠÁLEK_Káva", DbKind::Postgres), "ŠÁlek_káva");
        assert_eq!(
            parse_name("ŠÁLEK.ŘÍZ", DbKind::Postgres),
            Some(vec!["ŠÁlek".to_owned(), "ŘÍz".to_owned()])
        );
        for kind in [DbKind::MySql, DbKind::Sqlite, DbKind::SqlServer] {
            assert_eq!(unquoted_name("ŠÁLEK_Káva", kind), "ŠÁLEK_Káva", "{kind:?}");
        }
    }

    #[test]
    fn a_quoted_name_has_a_reason() {
        use QuoteReason::{Capitals, Characters, Keyword};
        for (name, reasons) in [
            ("Order", [Keyword; 4]),
            ("Total", [Capitals, Characters, Characters, Characters]),
            ("a b", [Characters; 4]),
        ] {
            assert_eq!(
                DbKind::ALL.map(|kind| quote_reason(name, kind)),
                reasons,
                "{name}"
            );
        }
    }
}
