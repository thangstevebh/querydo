use qd_core::DbKind;

use crate::token::{TokenKind, tokens};

/// The name a `-- name: <name>` line gives a statement: the last such line among the comments
/// before its first word, trimmed; a line with no name is passed over. Only `--` comments name a
/// statement, so a script keeps its names on every database: not MySQL's `#`, nor `--name:` on
/// MySQL, which is no comment there.
pub fn statement_name(statement: &str, kind: DbKind) -> Option<&str> {
    tokens(statement, kind)
        .take_while(|token| token.kind.is_trivia())
        .filter(|token| token.kind == TokenKind::LineComment)
        .filter_map(|token| name_in(&statement[token.range]))
        .last()
}

/// The statement from its first word, without the comments before it, as Messages shows it: empty
/// when it is only comments and whitespace. Read only up to that word.
pub fn statement_body(statement: &str, kind: DbKind) -> &str {
    let start = tokens(statement, kind)
        .find(|token| !token.kind.is_trivia())
        .map_or(statement.len(), |token| token.range.start);
    &statement[start..]
}

fn name_in(comment: &str) -> Option<&str> {
    let rest = comment.strip_prefix("--")?.trim_start();
    let (word, name) = rest.split_at_checked("name:".len())?;
    if !word.eq_ignore_ascii_case("name:") {
        return None;
    }
    Some(name.trim()).filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::split;

    const KINDS: [DbKind; 4] = [
        DbKind::Postgres,
        DbKind::MySql,
        DbKind::Sqlite,
        DbKind::SqlServer,
    ];

    fn names(text: &str, kind: DbKind) -> Vec<Option<&str>> {
        split(text, kind)
            .iter()
            .map(|statement| statement_name(statement.text(text), kind))
            .collect()
    }

    #[test]
    fn a_name_line_names_the_statement_on_every_database() {
        for kind in KINDS {
            for (text, name) in [
                (
                    "-- name: Revenue by country\nselect 1",
                    "Revenue by country",
                ),
                ("-- NAME: Top products\nselect 1", "Top products"),
                ("--   Name:Top products   \nselect 1", "Top products"),
                ("--\tname:\tTop products\nselect 1", "Top products"),
                ("-- name: a: b\nselect 1", "a: b"),
                ("-- name: Tržby podle zemí\nselect 1", "Tržby podle zemí"),
                ("-- name: Windows\r\nselect 1", "Windows"),
            ] {
                assert_eq!(statement_name(text, kind), Some(name), "{kind:?}: {text:?}");
            }
        }
    }

    #[test]
    fn no_space_after_the_dashes_names_it_where_that_is_a_comment() {
        let text = "--name: Top products\nselect 1";
        for kind in [DbKind::Postgres, DbKind::Sqlite, DbKind::SqlServer] {
            assert_eq!(statement_name(text, kind), Some("Top products"), "{kind:?}");
        }
        // MySQL sends `--name:` to the server, which refuses it (ERROR 1064).
        assert_eq!(statement_name(text, DbKind::MySql), None);
    }

    #[test]
    fn other_comments_give_no_name() {
        for kind in KINDS {
            for text in [
                "-- name : Top products\nselect 1",
                "-- names: Top products\nselect 1",
                "-- the name: Top products\nselect 1",
                "-- name Top products\nselect 1",
                "-- ñame: Top products\nselect 1",
                "/* name: Top products */\nselect 1",
                "/*\n-- name: Top products\n*/\nselect 1",
                "-- name:\nselect 1",
                "-- name:   \nselect 1",
                "--\nselect 1",
                "select 1",
                "",
            ] {
                assert_eq!(statement_name(text, kind), None, "{kind:?}: {text:?}");
            }
        }
        assert_eq!(
            statement_name("# name: Top products\nselect 1", DbKind::MySql),
            None
        );
    }

    #[test]
    fn the_last_line_with_a_name_wins() {
        let text = "-- name: First\n-- the report of the week\n\n-- name: Second\n-- name:\n\
                    /* checked by hand */\nselect 1";
        for kind in KINDS {
            assert_eq!(statement_name(text, kind), Some("Second"), "{kind:?}");
        }
    }

    #[test]
    fn only_comments_before_the_first_word_count() {
        for kind in KINDS {
            for text in [
                "select 1 -- name: Top products",
                "select\n-- name: Top products\n1",
                "select '-- name: Top products'",
            ] {
                assert_eq!(statement_name(text, kind), None, "{kind:?}: {text:?}");
            }
            assert_eq!(
                statement_name("-- name: First\nselect 1\n-- name: Second", kind),
                Some("First"),
                "{kind:?}"
            );
        }
        assert_eq!(
            statement_name("select $$\n-- name: Top products\n$$", DbKind::Postgres),
            None
        );
        assert_eq!(
            statement_name(
                "-- name: Dump\n/*!40101 SET NAMES utf8mb4 */",
                DbKind::MySql
            ),
            Some("Dump")
        );
    }

    #[test]
    fn each_statement_of_a_script_takes_the_name_above_it() {
        let text = "-- name: Revenue by country\nselect 1;\n\
                    select 2; -- name: On the line of the semicolon\n\
                    -- name: Top products\n\nselect 3;\n\
                    -- name: Top products\nselect 4;\n";
        for kind in [DbKind::Postgres, DbKind::MySql, DbKind::Sqlite] {
            assert_eq!(
                names(text, kind),
                [
                    Some("Revenue by country"),
                    None,
                    Some("Top products"),
                    Some("Top products"),
                ],
                "{kind:?}"
            );
        }
    }

    #[test]
    fn a_sqlserver_batch_without_semicolons_has_one_name() {
        let text = "-- name: Customers\nselect 1\n-- name: Orders\nselect 2\nGO\n\
                    -- name: Products\nselect 3;\n-- name: Stock\nselect 4\n";
        assert_eq!(
            names(text, DbKind::SqlServer),
            [Some("Customers"), Some("Products"), Some("Stock")]
        );
    }

    #[test]
    fn the_body_starts_at_the_first_word() {
        for kind in KINDS {
            for (text, body) in [
                ("-- name: Revenue by country\nselect 1", "select 1"),
                (
                    "-- for the board\n/* checked */\n\n  select 1 -- why\n",
                    "select 1 -- why\n",
                ),
                ("select '-- name: x'", "select '-- name: x'"),
                ("(select 1)", "(select 1)"),
                ("-- only a comment\n", ""),
                ("", ""),
            ] {
                assert_eq!(statement_body(text, kind), body, "{kind:?}: {text:?}");
            }
        }
        assert_eq!(
            statement_body("# name: x\nselect 1", DbKind::MySql),
            "select 1"
        );
        // The server sees `--name:` on MySQL, and runs what is inside `/*! */`.
        assert_eq!(
            statement_body("--name: x\nselect 1", DbKind::MySql),
            "--name: x\nselect 1"
        );
        assert_eq!(
            statement_body("-- dump\n/*!40101 SET NAMES utf8mb4 */", DbKind::MySql),
            "/*!40101 SET NAMES utf8mb4 */"
        );
    }

    #[test]
    fn a_long_statement_is_read_only_up_to_its_first_word() {
        let long = format!(
            "-- name: Bulk\ninsert into t values {}",
            "(1, 'a'), ".repeat(200_000)
        );
        let started = std::time::Instant::now();
        for _ in 0..1_000 {
            assert_eq!(statement_name(&long, DbKind::Postgres), Some("Bulk"));
            assert!(statement_body(&long, DbKind::Postgres).starts_with("insert"));
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
    }
}
