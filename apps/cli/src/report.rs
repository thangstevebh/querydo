use std::fmt::Write as _;
use std::ops::Range;
use std::time::Duration;

use qd_core::{DbKind, Error, TextProblem};
use qd_engine::{MemoryCap, Settings, Warning};
use qd_sql::{Statement, TokenKind};
use unicode_width::UnicodeWidthChar;

use crate::input::Input;

/// The status line of a statement that returned rows: `(3 rows, 12 ms)`.
pub fn rows_line(rows: u64, elapsed: Duration) -> String {
    format!("({}, {})", counted(rows, "row"), elapsed_text(elapsed))
}

/// As [`rows_line`], of a read of points or documents: `unit` is one of them.
pub fn read_line(count: u64, unit: &str, elapsed: Duration) -> String {
    format!("({}, {})", counted(count, unit), elapsed_text(elapsed))
}

/// `1 row`, `3 rows`
pub fn counted(count: u64, unit: &str) -> String {
    let s = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{s}")
}

/// A table ended at a memory cap after `loaded` of its `unit`s.
pub fn cap_line(cap: MemoryCap, settings: &Settings, loaded: usize, unit: &str) -> String {
    let limit = match cap {
        MemoryCap::Session => settings.memory_cap,
        MemoryCap::App => settings.app_memory_cap,
    };
    format!(
        "warning: stopped reading at the memory limit of {} MB after {loaded} {unit}s; use \
         --format csv to get every {unit}",
        limit >> 20
    )
}

/// The status line of a statement without rows: the server's tag, e.g. `UPDATE 3 (5 ms)`.
pub fn command_line(tag: Option<&str>, elapsed: Duration) -> String {
    format!("{} ({})", tag.unwrap_or("OK"), elapsed_text(elapsed))
}

/// From 1: the line of the statement's first word, past the comments sent with it, as the engine
/// counts lines for a refused statement.
pub fn first_word_line(text: &str, statement: &Statement, kind: DbKind) -> usize {
    let sql = statement.text(text);
    let offset = qd_sql::tokenize(sql, kind)
        .into_iter()
        .find(|token| {
            !matches!(
                token.kind,
                TokenKind::Whitespace | TokenKind::LineComment | TokenKind::BlockComment
            )
        })
        .map_or(0, |token| token.range.start);
    text[..statement.range.start + offset].matches('\n').count() + 1
}

pub fn warning_line(warning: Warning) -> String {
    format!("warning: {warning}")
}

/// Before the rows of a result or a table with a MySQL `FLOAT` go out, when the connection reads it
/// as the server writes it.
pub fn short_floats_line(table: Option<&str>) -> String {
    let table = table.map(|name| format!("{name}: ")).unwrap_or_default();
    format!("warning: {table}FLOAT columns have 6 digits: exact_floats is off for this connection")
}

pub fn elapsed_text(elapsed: Duration) -> String {
    let ms = elapsed.as_secs_f64() * 1000.0;
    if ms < 10.0 {
        format!("{ms:.1} ms")
    } else if ms < 1000.0 {
        format!("{ms:.0} ms")
    } else {
        format!("{:.1} s", ms / 1000.0)
    }
}

/// An error of the statement at `range` of the input. A database error is quoted word for word;
/// when the server gives a position, the line holding it follows with a `^` under the spot, as
/// psql prints it. With `-f`, the message starts with the file name and line number.
pub fn statement_error(input: &Input, range: Range<usize>, error: &Error) -> String {
    let text = &input.text;
    let database = match error {
        Error::Database(database) => Some(database),
        _ => None,
    };
    let at = database
        .and_then(|database| database.position)
        .and_then(|position| byte_at(text, range.clone(), position));
    let line_number = text[..at.unwrap_or(range.start)].matches('\n').count() + 1;
    let mut out = String::new();
    if let Some(label) = &input.label {
        let _ = write!(out, "{label}:{line_number}: ");
    }
    let Some(database) = database else {
        let _ = write!(out, "error: {error}");
        return out;
    };
    let _ = write!(out, "error: {}", database.message);
    if let Some(code) = &database.code {
        let _ = write!(out, " ({code})");
    }
    if let Some(at) = at {
        out.push_str(&spot(text, at));
    }
    if let Some(detail) = &database.detail {
        let _ = write!(out, "\nDETAIL: {detail}");
    }
    if let Some(hint) = &database.hint {
        let _ = write!(out, "\nHINT: {hint}");
    }
    out
}

/// The line of `text` that holds byte `at`, below what was said before, with a `^` under the spot.
fn spot(text: &str, at: usize) -> String {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    let prefix = format!("LINE {}: ", text[..at].matches('\n').count() + 1);
    let mut out = format!(
        "\n{prefix}{}\n{}",
        text[start..end].trim_end_matches('\r'),
        " ".repeat(prefix.len())
    );
    for c in text[start..at].chars() {
        if c == '\t' {
            out.push('\t');
        } else {
            out.extend(std::iter::repeat_n(' ', c.width().unwrap_or(0)));
        }
    }
    out.push('^');
    out
}

/// Why the text of `flag`, or of a file, is no filter or no pipeline, laid out as the error of a
/// statement is.
pub fn text_error(input: &Input, flag: &str, problem: &TextProblem) -> String {
    let text = &input.text;
    let at = problem.at.start.min(text.len());
    let said = match &input.label {
        Some(label) => format!("{label}:{}: error: {problem}", problem.place(text).0),
        None => format!("error: {flag}: {problem}"),
    };
    said + &spot(text, at)
}

/// What is wrong with the result of the statement at `range`, which the server ran.
pub fn result_error(input: &Input, range: Range<usize>, message: &str) -> String {
    match &input.label {
        Some(label) => {
            let line_number = input.text[..range.start].matches('\n').count() + 1;
            format!("{label}:{line_number}: error: {message}")
        }
        None => format!("error: {message}"),
    }
}

/// The byte offset in `text` of character `position` (1-based, as PostgreSQL counts) of the
/// statement at `range`.
fn byte_at(text: &str, range: Range<usize>, position: u32) -> Option<usize> {
    let index = usize::try_from(position).ok()?.checked_sub(1)?;
    let statement = &text[range.clone()];
    let offset = statement
        .char_indices()
        .nth(index)
        .map(|(offset, _)| offset)?;
    Some(range.start + offset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use qd_core::DbError;

    fn input(text: &str, label: Option<&str>) -> Input {
        Input {
            text: text.to_owned(),
            label: label.map(str::to_owned),
            bom: false,
        }
    }

    fn database(message: &str, position: Option<u32>) -> Error {
        Error::Database(DbError {
            code: Some("42P01".into()),
            message: message.into(),
            detail: None,
            hint: None,
            position,
        })
    }

    fn range_of(text: &str, statement: &str) -> Range<usize> {
        let start = text.find(statement).unwrap();
        start..start + statement.len()
    }

    #[test]
    fn status_lines() {
        assert_eq!(rows_line(1, Duration::from_micros(2500)), "(1 row, 2.5 ms)");
        assert_eq!(
            rows_line(1_000_000, Duration::from_millis(2140)),
            "(1000000 rows, 2.1 s)"
        );
        assert_eq!(
            command_line(Some("UPDATE 3"), Duration::from_millis(42)),
            "UPDATE 3 (42 ms)"
        );
        assert_eq!(command_line(None, Duration::ZERO), "OK (0.0 ms)");
        assert_eq!(read_line(1, "point", Duration::ZERO), "(1 point, 0.0 ms)");
        assert_eq!(read_line(0, "point", Duration::ZERO), "(0 points, 0.0 ms)");
    }

    #[test]
    fn points_at_the_line_of_the_file() {
        let text = "select 1;\n\nselect *\n  from nope;\n";
        let input = input(text, Some("script.sql"));
        let range = range_of(text, "select *\n  from nope");
        // `nope` is character 17 of the statement.
        let error = database(r#"relation "nope" does not exist"#, Some(17));
        assert_eq!(
            statement_error(&input, range, &error),
            "script.sql:4: error: relation \"nope\" does not exist (42P01)\n\
             LINE 4:   from nope;\n\
             \x20              ^"
        );
    }

    #[test]
    fn counts_characters_not_bytes() {
        let text = "select 'Łódź', 😀x";
        let input = input(text, None);
        let error = database("syntax error at or near \"x\"", Some(17));
        assert_eq!(
            statement_error(&input, 0..text.len(), &error),
            "error: syntax error at or near \"x\" (42P01)\n\
             LINE 1: select 'Łódź', 😀x\n\
             \x20                        ^"
        );
    }

    #[test]
    fn keeps_tabs_so_the_caret_lines_up() {
        let text = "select\tnope";
        let error = database("bad", Some(8));
        assert_eq!(
            statement_error(&input(text, None), 0..text.len(), &error),
            "error: bad (42P01)\nLINE 1: select\tnope\n              \t^"
        );
    }

    #[test]
    fn detail_and_hint_follow() {
        let error = Error::Database(DbError {
            code: Some("23505".into()),
            message: "duplicate key".into(),
            detail: Some("Key (id)=(1) already exists.".into()),
            hint: Some("Pick another id.".into()),
            position: None,
        });
        let text = "a;\ninsert";
        assert_eq!(
            statement_error(&input(text, Some("<stdin>")), 3..9, &error),
            "<stdin>:2: error: duplicate key (23505)\n\
             DETAIL: Key (id)=(1) already exists.\n\
             HINT: Pick another id."
        );
    }

    #[test]
    fn other_errors_and_positions_past_the_statement() {
        let text = "select 1";
        assert_eq!(
            statement_error(
                &input(text, Some("a.sql")),
                0..8,
                &Error::ConnectionLost {
                    message: "server closed the connection".into()
                }
            ),
            "a.sql:1: error: connection lost: server closed the connection"
        );
        assert_eq!(
            statement_error(&input(text, None), 0..8, &database("odd", Some(99))),
            "error: odd (42P01)"
        );
    }
}
