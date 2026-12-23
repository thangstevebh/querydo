//! What the statement text says before the server runs it: whether there is anything to send, and
//! the verb its tag takes.

use mysql_common::named_params::ParsedNamedParams;
use qd_core::DbKind;
use qd_sql::{Token, TokenKind, tokenize};

/// Only whitespace, comments or delimiters: the server would answer 1065 `Query was empty`.
pub(crate) fn is_empty(sql: &str) -> bool {
    tokenize(sql, DbKind::MySql)
        .iter()
        .all(|token| token.kind.is_trivia() || token.kind == TokenKind::Delimiter)
}

/// `INSERT`, `REPLACE`, `UPDATE` or `DELETE` when the statement is one, so its rows affected
/// become a tag such as `UPDATE 3`. The server sends only the count.
pub(crate) fn tag_verb(sql: &str) -> Option<&'static str> {
    let tokens: Vec<Token> = tokenize(sql, DbKind::MySql)
        .into_iter()
        .filter(|token| !token.kind.is_trivia())
        .collect();
    let first = tokens.first()?;
    if first.kind != TokenKind::Word {
        return None;
    }
    let word = &sql[first.range.clone()];
    if !word.eq_ignore_ascii_case("with") {
        return verb(word);
    }
    // The statement after the CTE list: the first verb outside every parenthesis.
    let mut depth = 0_usize;
    for token in &tokens[1..] {
        let text = &sql[token.range.clone()];
        match token.kind {
            TokenKind::Other if text == "(" => depth += 1,
            TokenKind::Other if text == ")" => depth = depth.saturating_sub(1),
            TokenKind::Word if depth == 0 => {
                if let Some(verb) = verb(text) {
                    return Some(verb);
                }
                if ["select", "table", "values"]
                    .iter()
                    .any(|other| text.eq_ignore_ascii_case(other))
                {
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

/// `CALL`, or `EXECUTE` of a prepared statement that may be one.
pub(crate) fn may_return_sets(sql: &str) -> bool {
    tokenize(sql, DbKind::MySql)
        .iter()
        .find(|token| !token.kind.is_trivia())
        .is_some_and(|token| {
            token.kind == TokenKind::Word
                && ["call", "execute"]
                    .iter()
                    .any(|verb| sql[token.range.clone()].eq_ignore_ascii_case(verb))
        })
}

/// Whether the statement goes over the binary protocol, which carries `FLOAT` in full: only one
/// that reads rows, since preparing it costs a round trip. Not one that reads how the statement
/// before it went: preparing in between changes `ROW_COUNT()` and the warnings.
pub(crate) fn reads_binary(sql: &str, mariadb: bool) -> bool {
    let tokens: Vec<Token> = tokenize(sql, DbKind::MySql)
        .into_iter()
        .filter(|token| !token.kind.is_trivia())
        .collect();
    let text = |index: usize| tokens.get(index).map(|token| &sql[token.range.clone()]);
    let word = |index: usize, words: &[&str]| {
        tokens.get(index).is_some_and(|token| {
            token.kind == TokenKind::Word
                && words
                    .iter()
                    .any(|word| sql[token.range.clone()].eq_ignore_ascii_case(word))
        })
    };
    let reads = match tokens.first() {
        Some(first) if first.kind == TokenKind::Other => text(0) == Some("("),
        Some(_) if word(0, &["with"]) => tag_verb(sql).is_none(),
        Some(_) => {
            word(0, &["select", "values", "table", "call"])
                || (mariadb && (1..tokens.len()).any(|index| word(index, &["returning"])))
        }
        None => false,
    };
    reads
        && !(0..tokens.len()).any(|index| {
            (word(index, &["row_count", "found_rows"]) && text(index + 1) == Some("("))
                || (word(index, &["warning_count", "error_count"])
                    && index > 0
                    && (text(index - 1) == Some("@")
                        || (text(index - 1) == Some(".")
                            && index > 2
                            && word(index - 2, &["session", "local"])
                            && text(index - 3) == Some("@"))))
        })
}

/// `mysql_async` turns `:name` outside strings and comments into a `?` before preparing, by rules
/// of its own: such a statement goes over the text protocol, as one with `?` does, and so runs as
/// written.
pub(crate) fn has_named_params(sql: &str) -> bool {
    ParsedNamedParams::parse(sql.as_bytes()).map_or(true, |parsed| !parsed.params().is_empty())
}

fn verb(word: &str) -> Option<&'static str> {
    ["INSERT", "REPLACE", "UPDATE", "DELETE"]
        .into_iter()
        .find(|verb| word.eq_ignore_ascii_case(verb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_statements() {
        assert!(is_empty(""));
        assert!(is_empty("  -- note\n/* block */ # hash\n"));
        assert!(is_empty(";"));
        assert!(!is_empty("/*!40101 SET NAMES utf8mb4 */"));
        assert!(!is_empty("do 1"));
    }

    #[test]
    fn statements_that_may_return_sets() {
        assert!(may_return_sets("call p()"));
        assert!(may_return_sets("  -- c\n CALL p"));
        assert!(may_return_sets("execute stmt using @a"));
        assert!(!may_return_sets("select 1"));
        assert!(!may_return_sets("select call from t"));
        assert!(!may_return_sets("`call` "));
        assert!(!may_return_sets(""));
    }

    #[test]
    fn statements_that_read_binary() {
        for sql in [
            "select 1",
            "  -- note\n SELECT f4 FROM t",
            "(select 1) union (select 2)",
            "with d as (select 1) select * from d",
            "values row(1, 2)",
            "table t",
            "call p()",
            "select row_count from t",
            "select warning_count from t",
            "select ':x', '?'",
        ] {
            assert!(reads_binary(sql, false), "{sql}");
            assert!(reads_binary(sql, true), "{sql}");
        }
        for sql in [
            "",
            "insert into t values (1)",
            "update t set x = 1",
            "with d as (select 1) delete t from t join d",
            "show tables",
            "explain select 1",
            "describe t",
            "set @a = 1",
            "use db",
            "begin",
            "/*!40101 SET NAMES utf8mb4 */",
            "select row_count()",
            "SELECT ROW_COUNT ( )",
            "select found_rows()",
            "select @@warning_count",
            "select @@session.error_count",
            "select 1; select @@LOCAL.warning_count",
            "insert into t values (1) returning id",
        ] {
            assert!(!reads_binary(sql, false), "{sql}");
        }
        assert!(reads_binary("insert into t values (1) returning id", true));
        assert!(reads_binary("DELETE FROM t RETURNING *", true));
        assert!(!reads_binary("insert into t values ('returning')", true));
        assert!(!reads_binary(
            "insert into t (`returning`) values (1)",
            true
        ));
    }

    #[test]
    fn named_params() {
        assert!(has_named_params("select :a"));
        assert!(has_named_params("select ? -- :a\n , :b"));
        assert!(!has_named_params(
            "select ':a', `:b`, @x := 1 /* :c */ # :d"
        ));
        assert!(!has_named_params("select :A"));
    }

    #[test]
    fn verbs() {
        for (sql, verb) in [
            ("insert into t values (1)", Some("INSERT")),
            ("  /* c */ Update t set x = 1", Some("UPDATE")),
            ("replace into t values (1)", Some("REPLACE")),
            ("delete from t", Some("DELETE")),
            (
                "with d as (select 1) delete t from t join d",
                Some("DELETE"),
            ),
            (
                "WITH RECURSIVE d (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM d WHERE n < 3) \
                 UPDATE t JOIN d ON t.x = d.n SET t.y = 0",
                Some("UPDATE"),
            ),
            (
                "with d as (delete from t returning x) select * from d",
                None,
            ),
            ("with d as (select 1) select * from d", None),
            ("select 1", None),
            ("create table t2 as select * from t", None),
            ("/*!40101 SET NAMES utf8mb4 */", None),
            ("call p()", None),
            ("`update`", None),
        ] {
            assert_eq!(tag_verb(sql), verb, "{sql}");
        }
    }
}
