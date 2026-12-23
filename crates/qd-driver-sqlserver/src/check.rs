//! A statement checked by `sys.dm_exec_describe_first_result_set`, which compiles the batch without
//! running it.

use qd_core::{Checked, DbError, DbKind, Result, Unchecked};
use qd_driver::{Cells, Session, read_rows};
use qd_sql::{TokenKind, tokenize};

use crate::introspect::literal;

/// Left out: an undeclared table variable (1087) may be declared by an earlier statement of the
/// batch. Errors 11500–11599 say the server cannot describe the result, not that the statement is
/// wrong: an undeclared variable that decides its type (11521), branches that return different
/// columns (11509), a temp table in a procedure (11526); 11501 and 11529 only repeat the error
/// before them.
const TABLE_VARIABLE: i64 = 1087;
const NOT_DESCRIBED: std::ops::RangeInclusive<i64> = 11500..=11599;
/// A name the server does not have: object, column, function, procedure.
const MISSING_NAME: [i64; 4] = [208, 207, 4121, 2812];
/// What `CREATE` makes in a statement that must start a batch: describe compiles the batch where it
/// cannot, and answers 156 as for a syntax error.
const CREATE_FIRST: [&str; 8] = [
    "VIEW",
    "PROCEDURE",
    "PROC",
    "FUNCTION",
    "TRIGGER",
    "SCHEMA",
    "DEFAULT",
    "RULE",
];
/// What `ALTER` and `CREATE OR ALTER` change in such a statement.
const ALTER_FIRST: [&str; 5] = ["VIEW", "PROCEDURE", "PROC", "FUNCTION", "TRIGGER"];
/// Where the message quotes the text it stopped at.
const QUOTED: [&str; 4] = [
    "near the keyword '",
    "near '",
    "Invalid object name '",
    "Invalid column name '",
];

pub(crate) async fn check(session: &mut dyn Session, sql: &str) -> Result<Checked> {
    if starts_batch(sql) {
        return Ok(Checked::Unchecked(Unchecked::NotPreparable));
    }
    let describe = format!(
        "select error_number, error_message \
         from sys.dm_exec_describe_first_result_set({}, null, 0) \
         where error_number is not null \
         order by column_ordinal",
        literal(sql)
    );
    for row in read_rows(session, &describe).await? {
        let mut cells = Cells::new(row);
        let code = cells.int()?;
        if code == TABLE_VARIABLE || NOT_DESCRIBED.contains(&code) {
            continue;
        }
        let message = cells.optional_text()?.unwrap_or_default();
        return Ok(Checked::Problem {
            error: DbError {
                code: Some(code.to_string()),
                position: position(sql, &message),
                message,
                detail: None,
                hint: None,
            },
            missing_name: MISSING_NAME.contains(&code),
        });
    }
    Ok(Checked::Fine)
}

/// The batch starts with a statement that must start it: `CREATE VIEW`, `ALTER PROCEDURE`,
/// `CREATE OR ALTER TRIGGER`, `CREATE SCHEMA` and the like.
fn starts_batch(sql: &str) -> bool {
    let tokens = tokenize(sql, DbKind::SqlServer);
    let mut words = tokens
        .iter()
        .filter(|token| !token.kind.is_trivia())
        .map(|token| (token.kind == TokenKind::Word).then(|| &sql[token.range.clone()]));
    let mut next = || words.next().flatten().unwrap_or("");
    let first = next();
    let mut object = next();
    let kinds: &[&str] = if first.eq_ignore_ascii_case("alter") {
        &ALTER_FIRST
    } else if !first.eq_ignore_ascii_case("create") {
        return false;
    } else if object.eq_ignore_ascii_case("or") {
        if !next().eq_ignore_ascii_case("alter") {
            return false;
        }
        object = next();
        &ALTER_FIRST
    } else {
        &CREATE_FIRST
    };
    kinds.iter().any(|kind| kind.eq_ignore_ascii_case(object))
}

/// SQL Server reports no position: the text its message quotes, found once in the statement as
/// a whole word, case ignored. Counts characters from 1, as `DbError::position` does.
fn position(sql: &str, message: &str) -> Option<u32> {
    let quoted = QUOTED.iter().find_map(|start| {
        let from = message.find(start)? + start.len();
        let length = message[from..].find('\'')?;
        Some(&message[from..from + length])
    })?;
    if quoted.is_empty() {
        return None;
    }
    let lower = sql.to_lowercase();
    if lower.len() != sql.len() {
        return None;
    }
    let wanted = quoted.to_lowercase();
    let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '@' | '#' | '$');
    let mut found = lower.match_indices(&wanted).filter(|(at, _)| {
        let before = sql[..*at].chars().next_back();
        let after = sql[at + wanted.len()..].chars().next();
        !before.is_some_and(word) && !after.is_some_and(word)
    });
    let (at, _) = found.next()?;
    if found.next().is_some() {
        return None;
    }
    u32::try_from(sql[..at].chars().count() + 1).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_found_once_gives_its_place() {
        let sql = "select id from dbo.customer where id = 1";
        let message = "Invalid object name 'dbo.customer'.";
        assert_eq!(position(sql, message), Some(16));
        let sql = "select o.amout from dbo.orders o";
        assert_eq!(position(sql, "Invalid column name 'amout'."), Some(10));
        assert_eq!(
            position("select amout from t", "Invalid column name 'amout'."),
            Some(8)
        );
    }

    #[test]
    fn keywords_match_in_any_case() {
        let sql = "select 1 FROM FROM t";
        assert_eq!(
            position(sql, "Incorrect syntax near the keyword 'from'."),
            None,
            "twice: no place"
        );
        let sql = "select * form t where";
        assert_eq!(
            position(sql, "Incorrect syntax near the keyword 'where'."),
            Some(17)
        );
        assert_eq!(
            position("selec 1", "Incorrect syntax near 'selec'."),
            Some(1)
        );
    }

    #[test]
    fn a_name_inside_another_word_is_not_counted() {
        let sql = "select total, t from t_orders";
        assert_eq!(position(sql, "Invalid column name 't'."), Some(15));
        let sql = "select t, t from x";
        assert_eq!(position(sql, "Invalid column name 't'."), None);
    }

    #[test]
    fn places_count_characters() {
        let sql = "select N'ẅ', nope from t";
        assert_eq!(position(sql, "Invalid column name 'nope'."), Some(14));
    }

    #[test]
    fn statements_that_must_start_a_batch() {
        for sql in [
            "create view v as select 1",
            "-- note\nCREATE PROCEDURE p AS SELECT 1",
            "create proc p as select 1",
            "create or alter function f() returns int as begin return 1 end",
            "alter trigger t on x after insert as select 1",
            "create schema s",
            "create default d as 0",
            "create rule r as @v > 0",
        ] {
            assert!(starts_batch(sql), "{sql}");
        }
        for sql in [
            "create table t (a int)",
            "create sequence s",
            "create type t from int",
            "alter table t add b int",
            "alter schema s transfer dbo.t",
            "select 1; create view v as select 1",
            "create or replace view v as select 1",
            "",
        ] {
            assert!(!starts_batch(sql), "{sql}");
        }
    }

    #[test]
    fn other_messages_give_no_place() {
        let sql = "exec nope_proc";
        assert_eq!(
            position(sql, "Could not find stored procedure 'nope_proc'."),
            None
        );
        assert_eq!(position(sql, "Incorrect syntax near ''."), None);
    }
}
