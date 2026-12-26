use std::borrow::{Borrow, Cow};
use std::fmt::Write as _;
use std::io::{self, Write};

use qd_core::{Column, Row, Value};
use qd_export::value_text;
use unicode_width::UnicodeWidthStr;

/// Writes `rows` as psql's aligned table: names centered, numbers right, the rest left, every
/// column as wide as its widest value. Control characters show escaped so each row stays on
/// one line, and a value cannot send escape sequences to the terminal. `rows` is called twice:
/// once to measure, once to write. Returns `false` when `stop` asked to quit before the last row.
pub fn write_table<R: Borrow<Row>, I: Iterator<Item = R>>(
    out: &mut impl Write,
    columns: &[Column],
    rows: impl Fn() -> I,
    null: &str,
    stop: impl Fn() -> bool,
) -> io::Result<bool> {
    let mut scratch = String::new();
    let mut widths: Vec<usize> = columns
        .iter()
        .map(|column| escape(&column.name).width())
        .collect();
    let mut right = vec![false; columns.len()];
    for row in rows() {
        for (i, value) in row.borrow().iter().enumerate() {
            right[i] |= is_number(value);
            widths[i] = widths[i].max(cell(value, null, &mut scratch).width());
        }
    }

    let mut line = String::new();
    for (i, column) in columns.iter().enumerate() {
        if i > 0 {
            line.push('|');
        }
        let name = escape(&column.name);
        let pad = widths[i] - name.width();
        push_spaces(&mut line, 1 + pad / 2);
        line.push_str(&name);
        push_spaces(&mut line, 1 + pad - pad / 2);
    }
    writeln!(out, "{line}")?;
    line.clear();
    for (i, width) in widths.iter().enumerate() {
        if i > 0 {
            line.push('+');
        }
        line.extend(std::iter::repeat_n('-', width + 2));
    }
    writeln!(out, "{line}")?;

    let last = columns.len().saturating_sub(1);
    for (n, row) in rows().enumerate() {
        if n % 1024 == 0 && stop() {
            return Ok(false);
        }
        line.clear();
        for (i, value) in row.borrow().iter().enumerate() {
            if i > 0 {
                line.push('|');
            }
            let text = cell(value, null, &mut scratch);
            let pad = widths[i] - text.width();
            line.push(' ');
            if right[i] {
                push_spaces(&mut line, pad);
                line.push_str(&text);
            } else {
                line.push_str(&text);
                // psql leaves no spaces at the end of a row.
                if i < last {
                    push_spaces(&mut line, pad);
                }
            }
            if i < last {
                line.push(' ');
            }
        }
        writeln!(out, "{line}")?;
    }
    Ok(true)
}

fn cell<'a>(value: &'a Value, null: &'a str, scratch: &'a mut String) -> Cow<'a, str> {
    match value {
        Value::Null => Cow::Borrowed(null),
        value => escape(value_text(value, scratch)),
    }
}

fn is_number(value: &Value) -> bool {
    matches!(
        value,
        Value::Int(_) | Value::UInt(_) | Value::Float32(_) | Value::Float64(_) | Value::Decimal(_)
    )
}

fn escape(text: &str) -> Cow<'_, str> {
    if !text.chars().any(char::is_control) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    Cow::Owned(out)
}

fn push_spaces(line: &mut String, n: usize) {
    line.extend(std::iter::repeat_n(' ', n));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn columns(names: &[&str]) -> Vec<Column> {
        names
            .iter()
            .map(|name| Column {
                name: (*name).to_owned(),
                type_name: "text".to_owned(),
                nullable: None,
                origin: None,
            })
            .collect()
    }

    fn table(names: &[&str], rows: &[Row]) -> String {
        let mut out = Vec::new();
        assert!(write_table(&mut out, &columns(names), || rows.iter(), "NULL", || false).unwrap());
        String::from_utf8(out).unwrap()
    }

    fn text(s: &str) -> Value {
        Value::Text(s.to_owned())
    }

    #[test]
    fn lays_out_like_psql() {
        let rows = vec![
            vec![Value::Int(1), text("Alice"), Value::Decimal("12.50".into())],
            vec![Value::Int(22), Value::Null, Value::Decimal("3".into())],
        ];
        assert_eq!(
            table(&["id", "name", "amount"], &rows),
            " id | name  | amount \n\
             ----+-------+--------\n\
             \x20 1 | Alice |  12.50\n\
             \x2022 | NULL  |      3\n"
        );
    }

    #[test]
    fn names_center_and_the_last_column_has_no_trailing_spaces() {
        let rows = vec![vec![text("abcdef"), text("Łódź plaża"), text("x")]];
        assert_eq!(
            table(&["a", "b", "c"], &rows),
            "   a    |     b      | c \n\
             --------+------------+---\n\
             \x20abcdef | Łódź plaża | x\n"
        );
    }

    #[test]
    fn an_empty_result_keeps_its_header() {
        assert_eq!(
            table(&["long_header_name", "n"], &[]),
            " long_header_name | n \n\
             ------------------+---\n"
        );
    }

    #[test]
    fn wide_characters_take_two_cells() {
        let rows = vec![
            vec![text("日本"), Value::Int(1)],
            vec![text("😀"), Value::Int(2)],
        ];
        assert_eq!(
            table(&["w", "n"], &rows),
            "  w   | n \n\
             ------+---\n\
             \x20日本 | 1\n\
             \x20😀   | 2\n"
        );
    }

    #[test]
    fn control_characters_show_escaped() {
        let rows = vec![vec![text("l1\nl2\tx\r"), text("\u{1b}[31mred")]];
        assert_eq!(
            table(&["a", "b"], &rows),
            "      a      |       b       \n\
             -------------+---------------\n\
             \x20l1\\nl2\\tx\\r | \\u{1b}[31mred\n"
        );
    }

    #[test]
    fn null_text_can_change() {
        let mut out = Vec::new();
        let rows = [vec![Value::Null]];
        write_table(&mut out, &columns(&["a"]), || rows.iter(), "∅", || false).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), " a \n---\n ∅\n");
    }

    #[test]
    fn stops_when_asked() {
        let rows: Vec<Row> = (0..5000).map(|n| vec![Value::Int(n)]).collect();
        let mut out = Vec::new();
        let printed = std::cell::Cell::new(0);
        let done = write_table(
            &mut out,
            &columns(&["n"]),
            || rows.iter(),
            "NULL",
            || {
                printed.set(printed.get() + 1);
                printed.get() > 2
            },
        )
        .unwrap();
        assert!(!done);
        assert_eq!(String::from_utf8(out).unwrap().lines().count(), 2 + 2048);
    }
}
