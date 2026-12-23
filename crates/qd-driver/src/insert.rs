use qd_core::{DbError, DbKind, Error};
use qd_sql::{InsertTarget, insert_statements};

use crate::{Outcome, Session};

/// Why [`Session::insert_rows`] stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertError {
    pub error: Error,
    /// The row of the batch the server named, from 0: PostgreSQL's `COPY` names it, and a
    /// statement of one row is that row. `None` leaves the engine to find it row by row.
    pub row: Option<usize>,
    /// A column of the target, when the error points at one ([`column_named`]).
    pub column: Option<String>,
}

impl From<Error> for InsertError {
    fn from(error: Error) -> Self {
        Self {
            error,
            row: None,
            column: None,
        }
    }
}

/// [`Session::insert_rows`] by the multi-row `INSERT`s of [`qd_sql::insert_statements`], one
/// after another. A server that reports no row count is taken to have inserted every row of a
/// statement that succeeded.
#[expect(
    clippy::result_large_err,
    reason = "one InsertError per statement of up to 1,000 rows; moving it costs nothing next to the round trip"
)]
pub async fn insert_values<S: Session + ?Sized>(
    session: &mut S,
    kind: DbKind,
    target: &InsertTarget,
    rows: &[Vec<Option<String>>],
) -> Result<u64, InsertError> {
    let mut inserted = 0;
    let mut first = 0;
    for insert in insert_statements(target, rows, kind) {
        let sent = &rows[first..first + insert.rows];
        let result = async {
            let mut execution = session.execute(&insert.sql).await?;
            let affected = match execution.outcome() {
                Outcome::Command {
                    rows_affected: Some(affected),
                    ..
                } => *affected,
                _ => insert.rows as u64,
            };
            execution.close().await?;
            Ok::<_, Error>(affected)
        }
        .await;
        match result {
            Ok(affected) => inserted += affected,
            Err(error) if insert.rows == 1 => {
                let column = match &error {
                    Error::Database(db) => column_named(db, &target.columns, Some(&sent[0])),
                    _ => None,
                };
                return Err(InsertError {
                    error,
                    row: Some(first),
                    column,
                });
            }
            Err(error) => return Err(error.into()),
        }
        first += insert.rows;
    }
    Ok(inserted)
}

/// The column of `columns` an error is about:
/// - the name after the word `column` in the message, its last dotted part, unquoted (MySQL
///   `for column 'n'`, MariaDB ``for column `db`.`t`.`n` ``, SQLite `column t.n`, SQL Server
///   `column 'n'`, PostgreSQL `column "n"`); SQLite's `NOT NULL constraint failed: t.n` too;
/// - else, given the row's cells, the one column whose text the message quotes (SQL Server's
///   `Conversion failed when converting the nvarchar value 'abc' to data type int.`).
///
/// Names match exactly first, then without regard to case. `None` when nothing matches one
/// column.
pub fn column_named(
    error: &DbError,
    columns: &[String],
    cells: Option<&[Option<String>]>,
) -> Option<String> {
    let message = &error.message;
    let named = named_in(message).and_then(|name| {
        columns
            .iter()
            .find(|column| **column == name)
            .or_else(|| {
                let mut found = columns.iter().filter(|c| c.eq_ignore_ascii_case(&name));
                found.next().filter(|_| found.next().is_none())
            })
            .cloned()
    });
    if named.is_some() {
        return named;
    }
    let cells = cells?;
    let mut quoted = columns.iter().zip(cells).filter_map(|(column, cell)| {
        let text = cell.as_deref().filter(|text| !text.is_empty())?;
        let found = [('\'', '\''), ('"', '"')]
            .iter()
            .any(|(open, close)| message.contains(&format!("{open}{text}{close}")));
        found.then(|| column.clone())
    });
    let column = quoted.next()?;
    quoted.next().is_none().then_some(column)
}

/// The name a message says is the column, still unmatched.
fn named_in(message: &str) -> Option<String> {
    let lower = message.to_ascii_lowercase();
    if let Some(at) = lower.find("not null constraint failed: ") {
        let rest = &message[at + "not null constraint failed: ".len()..];
        let path = rest.split([',', ' ']).next()?;
        return path.rsplit('.').next().map(str::to_owned);
    }
    let at = lower.find("column ")?;
    last_part(&message[at + "column ".len()..])
}

/// The last part of a name like `'n'`, `"n"`, `` `db`.`t`.`n` `` or `t.n` at the start of
/// `text`.
fn last_part(text: &str) -> Option<String> {
    let mut rest = text;
    let mut last = None;
    loop {
        let (part, after) = match rest.chars().next()? {
            quote @ ('\'' | '"' | '`') => {
                let end = rest[1..].find(quote)? + 1;
                (&rest[1..end], &rest[end + 1..])
            }
            _ => {
                let end = rest
                    .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
                    .unwrap_or(rest.len());
                (&rest[..end], &rest[end..])
            }
        };
        if part.is_empty() {
            return last;
        }
        last = Some(part.to_owned());
        match after.strip_prefix('.') {
            Some(next) => rest = next,
            None => return last,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db(message: &str) -> DbError {
        DbError {
            code: None,
            message: message.to_owned(),
            detail: None,
            hint: None,
            position: None,
        }
    }

    fn columns(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn names_from_each_server() {
        let columns = columns(&["id", "n", "Note", "created_at"]);
        let cases = [
            (
                "Incorrect integer value: 'abc' for column 'n' at row 1",
                "n",
            ),
            (
                "Incorrect integer value: 'abc' for column `qd_test`.`orders`.`n` at row 1",
                "n",
            ),
            ("Column 'id' cannot be null", "id"),
            ("Data too long for column 'Note' at row 3", "Note"),
            ("cannot store TEXT value in INTEGER column orders.n", "n"),
            (
                "NOT NULL constraint failed: orders.created_at",
                "created_at",
            ),
            (
                "Cannot insert the value NULL into column 'id', table 'qd_test.dbo.orders'; \
                 column does not allow nulls. INSERT fails.",
                "id",
            ),
            (
                "String or binary data would be truncated in table 'qd_test.dbo.orders', column \
                 'Note'. Truncated value: 'abc'.",
                "Note",
            ),
            (
                "null value in column \"n\" of relation \"orders\" violates not-null constraint",
                "n",
            ),
            (
                "Incorrect datetime value: 'x' for column 'CREATED_AT' at row 1",
                "created_at",
            ),
        ];
        for (message, expected) in cases {
            assert_eq!(
                column_named(&db(message), &columns, None).as_deref(),
                Some(expected),
                "{message}"
            );
        }
    }

    #[test]
    fn a_name_not_in_the_target_is_not_taken() {
        let columns = columns(&["id", "n"]);
        for message in [
            "Incorrect integer value: 'abc' for column 'other' at row 1",
            "Duplicate entry '1' for key 'orders.PRIMARY'",
            "UNIQUE constraint failed: orders.id",
            "column",
            "column ",
            "for column '' at row 1",
            "for column 'unterminated",
        ] {
            assert_eq!(
                column_named(&db(message), &columns, None),
                None,
                "{message}"
            );
        }
    }

    #[test]
    fn names_differing_only_in_case_need_an_exact_match() {
        let columns = columns(&["n", "N"]);
        let found = |message| column_named(&db(message), &columns, None);
        assert_eq!(found("for column 'N' at row 1").as_deref(), Some("N"));
        assert_eq!(found("for column 'n' at row 1").as_deref(), Some("n"));
        let columns_upper = ["A".to_owned(), "a".to_owned()];
        assert_eq!(
            column_named(&db("for column 'X' at row 1"), &columns_upper, None),
            None
        );
    }

    #[test]
    fn a_quoted_value_finds_its_column() {
        let columns = columns(&["id", "n", "note"]);
        let cells = [Some("7".to_owned()), Some("abc".to_owned()), None];
        let message =
            "Conversion failed when converting the nvarchar value 'abc' to data type int.";
        assert_eq!(
            column_named(&db(message), &columns, Some(&cells)).as_deref(),
            Some("n")
        );
        let message = "invalid input syntax for type integer: \"abc\"";
        assert_eq!(
            column_named(&db(message), &columns, Some(&cells)).as_deref(),
            Some("n")
        );
    }

    #[test]
    fn a_value_in_two_columns_names_neither() {
        let columns = columns(&["a", "b"]);
        let cells = [Some("x".to_owned()), Some("x".to_owned())];
        let message = "Conversion failed when converting the nvarchar value 'x' to data type int.";
        assert_eq!(column_named(&db(message), &columns, Some(&cells)), None);
    }

    #[test]
    fn an_unquoted_or_empty_value_names_nothing() {
        let columns = columns(&["a", "b"]);
        let cells = [Some(String::new()), Some("12".to_owned())];
        for message in [
            "Error converting data type nvarchar to numeric.",
            "value 12 is out of range",
            "Conversion failed when converting date and/or time from character string.",
        ] {
            assert_eq!(
                column_named(&db(message), &columns, Some(&cells)),
                None,
                "{message}"
            );
        }
    }
}
