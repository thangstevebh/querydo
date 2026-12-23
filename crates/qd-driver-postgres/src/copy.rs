//! `Session::insert_rows` by `COPY … FROM STDIN (FORMAT csv)`: one `COPY` per call.

use qd_core::{DbKind, Value, value_text};
use qd_driver::InsertTarget;
use qd_sql::quote_identifier;

/// Bytes of CSV handed to the connection at a time.
pub(crate) const COPY_CHUNK: usize = 1 << 20;

pub(crate) fn copy_statement(target: &InsertTarget) -> String {
    let name = |name: &str| quote_identifier(name, DbKind::Postgres).into_owned();
    let table = match &target.schema {
        Some(schema) => format!("{}.{}", name(schema), name(&target.table)),
        None => name(&target.table),
    };
    let columns: Vec<String> = target.columns.iter().map(|column| name(column)).collect();
    format!(
        "COPY {table} ({}) FROM STDIN (FORMAT csv)",
        columns.join(", ")
    )
}

/// One CSV line as `COPY` reads it: `NULL` is an unquoted empty cell, and every other cell is
/// quoted, so an empty string and a line of `\.` stay text.
pub(crate) fn csv_row(out: &mut Vec<u8>, row: &[Option<String>]) {
    for (index, cell) in row.iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        if let Some(text) = cell {
            push_quoted(out, text);
        }
    }
    out.push(b'\n');
}

/// [`csv_row`] of values as the driver read them from a table: the server's own text for each, and
/// `\x…` for bytes.
pub(crate) fn csv_values(out: &mut Vec<u8>, row: &[Value], scratch: &mut String) {
    for (index, value) in row.iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        if *value != Value::Null {
            push_quoted(out, value_text(value, scratch));
        }
    }
    out.push(b'\n');
}

fn push_quoted(out: &mut Vec<u8>, text: &str) {
    out.push(b'"');
    for byte in text.bytes() {
        if byte == b'"' {
            out.push(b'"');
        }
        out.push(byte);
    }
    out.push(b'"');
}

/// The line and column a `COPY` error's context names, such as `COPY t, line 3, column n:
/// "abc"`. The column is one of `columns`, the longest that fits when one name starts another.
pub(crate) fn copy_position(where_: &str, columns: &[String]) -> (Option<u64>, Option<String>) {
    let Some(line) = where_.lines().find(|line| line.starts_with("COPY ")) else {
        return (None, None);
    };
    let Some(at) = line.rfind(", line ") else {
        return (None, None);
    };
    let rest = &line[at + ", line ".len()..];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let number = rest[..digits].parse::<u64>().ok().filter(|line| *line > 0);
    let column = rest[digits..].strip_prefix(", column ").and_then(|named| {
        columns
            .iter()
            .filter(|column| {
                named
                    .strip_prefix(column.as_str())
                    .is_some_and(|after| after.starts_with(':'))
            })
            .max_by_key(|column| column.len())
            .cloned()
    });
    (number, column)
}

/// The row that spans `line` of the data [`csv_row`] wrote. `COPY` counts a line break inside a
/// quoted cell as a line, and which byte it counts depends on the line ends it has seen: `\r`
/// until the first row has ended, `\n` after (`CopyReadLineText`), since every row ends in
/// `\n`.
pub(crate) fn row_at_line(rows: &[Vec<Option<String>>], line: u64) -> Option<usize> {
    let mut end = 0;
    for (index, row) in rows.iter().enumerate() {
        let counted = if index == 0 { b'\r' } else { b'\n' };
        let inside: usize = row
            .iter()
            .flatten()
            .map(|cell| cell.bytes().filter(|byte| *byte == counted).count())
            .sum();
        let start = end + 1;
        end = start + inside as u64;
        if line < start {
            return None;
        }
        if line <= end {
            return Some(index);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(schema: Option<&str>, table: &str, columns: &[&str]) -> InsertTarget {
        InsertTarget {
            schema: schema.map(str::to_owned),
            table: table.to_owned(),
            columns: columns.iter().map(|column| (*column).to_owned()).collect(),
        }
    }

    #[test]
    fn statement_quotes_names_that_need_it() {
        assert_eq!(
            copy_statement(&target(Some("public"), "orders", &["id", "note"])),
            "COPY public.orders (id, note) FROM STDIN (FORMAT csv)"
        );
        assert_eq!(
            copy_statement(&target(None, "Order Lines", &["Qty", "user", "a\"b"])),
            "COPY \"Order Lines\" (\"Qty\", \"user\", \"a\"\"b\") FROM STDIN (FORMAT csv)"
        );
    }

    #[test]
    fn rows_as_csv() {
        let mut out = Vec::new();
        let rows: [&[Option<&str>]; 4] = [
            &[Some("1"), None, Some("")],
            &[Some("say \"hi\""), Some("a,b"), Some("line\r\nnext")],
            &[Some("\\."), Some("😀 ẁ"), Some("\\N")],
            &[None],
        ];
        for row in rows {
            let row: Vec<Option<String>> = row.iter().map(|cell| cell.map(str::to_owned)).collect();
            csv_row(&mut out, &row);
        }
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "\"1\",,\"\"\n\"say \"\"hi\"\"\",\"a,b\",\"line\r\nnext\"\n\"\\.\",\"😀 ẁ\",\"\\N\"\n\n"
        );
    }

    #[test]
    fn values_as_csv() {
        let mut out = Vec::new();
        let mut scratch = String::new();
        let text = |text: &str| Value::Text(text.to_owned());
        for row in [
            vec![Value::Int(-1), Value::Null, text(""), Value::Bool(true)],
            vec![
                Value::Bytes(vec![0, 255, 16]),
                Value::Bytes(Vec::new()),
                text("say \"hi\""),
                Value::Float64(f64::NAN),
            ],
            vec![
                Value::Float64(0.1),
                Value::Float32(0.1),
                text("\\."),
                text("\\x00"),
            ],
            vec![Value::Null],
        ] {
            csv_values(&mut out, &row, &mut scratch);
        }
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "\"-1\",,\"\",\"true\"\n\
             \"\\x00ff10\",\"\\x\",\"say \"\"hi\"\"\",\"NaN\"\n\
             \"0.1\",\"0.1\",\"\\.\",\"\\x00\"\n\n"
        );
    }

    #[test]
    fn positions_from_copy_context() {
        let columns: Vec<String> = ["id", "note", "note x", "amount"]
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        let cases = [
            (
                "COPY orders, line 3, column amount: \"12,50\"",
                Some(3),
                Some("amount"),
            ),
            (
                "COPY orders, line 1, column id: null input",
                Some(1),
                Some("id"),
            ),
            (
                "COPY orders, line 12, column note x: \"a: b\"",
                Some(12),
                Some("note x"),
            ),
            ("COPY orders, line 7: \"1,2,3\"", Some(7), None),
            ("COPY orders, line 2", Some(2), None),
            (
                "PL/pgSQL function check_row() line 3 at RAISE\nCOPY orders, line 4",
                Some(4),
                None,
            ),
            ("COPY orders, line 0", None, None),
            ("COPY orders", None, None),
            ("SQL statement \"select 1\"", None, None),
            ("COPY orders, line 5, column other: \"x\"", Some(5), None),
        ];
        for (where_, row, column) in cases {
            assert_eq!(
                copy_position(where_, &columns),
                (row, column.map(str::to_owned)),
                "{where_}"
            );
        }
    }

    fn rows(cells: &[&[Option<&str>]]) -> Vec<Vec<Option<String>>> {
        cells
            .iter()
            .map(|row| row.iter().map(|cell| cell.map(str::to_owned)).collect())
            .collect()
    }

    #[test]
    fn rows_from_lines() {
        let plain = rows(&[&[Some("a")], &[None], &[Some("b")]]);
        let found: Vec<Option<usize>> = (0..5).map(|line| row_at_line(&plain, line)).collect();
        assert_eq!(found, [None, Some(0), Some(1), Some(2), None]);

        // Row 0 counts `\r`, later rows count `\n`; NULL counts nothing.
        let broken = rows(&[
            &[Some("a\r\nb\rc"), None],
            &[Some("d\ne\r\nf"), Some("\r")],
            &[Some("g"), Some("h\n")],
            &[Some("i"), None],
        ]);
        let found: Vec<Option<usize>> = (1..10).map(|line| row_at_line(&broken, line)).collect();
        assert_eq!(
            found,
            [
                Some(0),
                Some(0),
                Some(0),
                Some(1),
                Some(1),
                Some(1),
                Some(2),
                Some(2),
                Some(3)
            ]
        );
        assert_eq!(row_at_line(&broken, 10), None);
        assert_eq!(row_at_line(&[], 1), None);
    }
}
