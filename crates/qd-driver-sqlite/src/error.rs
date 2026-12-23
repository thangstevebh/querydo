//! `rusqlite` errors as `qd-core` errors.

use std::os::raw::c_int;

use qd_core::{DbError, Error};
use rusqlite::ErrorCode;

pub fn convert(error: rusqlite::Error) -> Error {
    match error {
        // Only `interrupt()` makes SQLite return this code.
        rusqlite::Error::SqliteFailure(failure, _)
            if failure.code == ErrorCode::OperationInterrupted =>
        {
            Error::Cancelled
        }
        rusqlite::Error::SqliteFailure(failure, message) => database(
            Some(failure.extended_code),
            message.unwrap_or_else(|| failure.to_string()),
            None,
        ),
        rusqlite::Error::SqlInputError {
            error,
            msg,
            sql,
            offset,
        } => database(Some(error.extended_code), msg, position(&sql, offset)),
        rusqlite::Error::MultipleStatement => database(
            None,
            "several statements in one; run them one at a time".to_owned(),
            None,
        ),
        other => database(None, other.to_string(), None),
    }
}

/// SQLite's own message, without the code `rusqlite` adds around it.
pub fn text(error: &rusqlite::Error) -> String {
    match error {
        rusqlite::Error::SqliteFailure(_, Some(message)) => message.clone(),
        rusqlite::Error::SqlInputError { msg, .. } => msg.clone(),
        other => other.to_string(),
    }
}

fn database(code: Option<c_int>, message: String, position: Option<u32>) -> Error {
    Error::Database(DbError {
        code: code.map(|code| code.to_string()),
        message,
        detail: None,
        hint: None,
        position,
    })
}

/// SQLite reports a byte offset; `DbError::position` counts characters from 1, as PostgreSQL
/// does, so the CLI puts its `^` under the right character.
fn position(sql: &str, offset: c_int) -> Option<u32> {
    let before = sql.get(..usize::try_from(offset).ok()?)?;
    u32::try_from(before.chars().count() + 1).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_offsets_become_character_positions() {
        assert_eq!(position("selec 1", 0), Some(1));
        assert_eq!(position("select nope from u", 7), Some(8));
        assert_eq!(position("select 'ẅ', nope", 14), Some(13));
        assert_eq!(position("select 1", -1), None);
        assert_eq!(position("select 'ẅ'", 9), None);
    }
}
