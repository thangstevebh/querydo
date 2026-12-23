use std::io::{self, BufWriter, Write};

use qd_core::{Column, Row, Value};
use qd_engine::RowSink;

use qd_core::value_text;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvOptions {
    /// One ASCII byte other than `"`, CR and LF. `,` by default.
    pub delimiter: u8,
    /// A first line with the column names. On by default.
    pub header: bool,
    /// Written for `NULL`; empty by default. A value equal to it is quoted, so an empty string
    /// comes out as `""` and stays apart from `NULL`, as in PostgreSQL's `COPY … CSV`.
    pub null: String,
    /// Starts the file with a UTF-8 byte order mark, without which Excel misreads non-ASCII text.
    /// Off by default: other tools read the mark as part of the first column name.
    pub bom: bool,
}

impl Default for CsvOptions {
    fn default() -> Self {
        Self {
            delimiter: b',',
            header: true,
            null: String::new(),
            bom: false,
        }
    }
}

/// Writes CSV the way PostgreSQL's `COPY (…) TO STDOUT (FORMAT csv)` does: a field is quoted
/// only when it holds the delimiter, `"`, CR or LF, or equals the `NULL` text; lines end in LF.
/// Values are [`value_text`].
pub struct CsvSink<W: Write> {
    out: BufWriter<W>,
    options: CsvOptions,
    single_column: bool,
    scratch: String,
}

impl<W: Write> CsvSink<W> {
    /// Fails with `InvalidInput` when the delimiter is not ASCII, is `"`, CR or LF, or appears in
    /// the `NULL` text, since the file could not be read back.
    pub fn new(writer: W, options: CsvOptions) -> io::Result<Self> {
        let delimiter = options.delimiter;
        if !delimiter.is_ascii() || matches!(delimiter, b'"' | b'\r' | b'\n') {
            return Err(invalid(format!(
                "the CSV delimiter cannot be {:?}",
                char::from(delimiter)
            )));
        }
        if options
            .null
            .bytes()
            .any(|b| b == delimiter || matches!(b, b'"' | b'\r' | b'\n'))
        {
            return Err(invalid(format!(
                "the CSV NULL text {:?} cannot hold the delimiter, a quote or a line break",
                options.null
            )));
        }
        Ok(Self {
            out: BufWriter::with_capacity(64 << 10, writer),
            options,
            single_column: false,
            scratch: String::new(),
        })
    }
}

impl<W: Write + Send> RowSink for CsvSink<W> {
    fn begin(&mut self, columns: &[Column]) -> io::Result<()> {
        self.single_column = columns.len() == 1;
        if self.options.bom {
            self.out.write_all("\u{feff}".as_bytes())?;
        }
        if self.options.header {
            for (i, column) in columns.iter().enumerate() {
                if i > 0 {
                    self.out.write_all(&[self.options.delimiter])?;
                }
                write_field(
                    &mut self.out,
                    &column.name,
                    &self.options,
                    self.single_column,
                )?;
            }
            self.out.write_all(b"\n")?;
        }
        Ok(())
    }

    fn rows(&mut self, rows: &[Row]) -> io::Result<()> {
        for row in rows {
            for (i, value) in row.iter().enumerate() {
                if i > 0 {
                    self.out.write_all(&[self.options.delimiter])?;
                }
                if let Value::Null = value {
                    self.out.write_all(self.options.null.as_bytes())?;
                    continue;
                }
                let text = value_text(value, &mut self.scratch);
                write_field(&mut self.out, text, &self.options, self.single_column)?;
            }
            self.out.write_all(b"\n")?;
        }
        // Once per batch, so a reader at the other end of a pipe sees rows as they arrive.
        self.out.flush()
    }

    fn finish(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

fn write_field(
    out: &mut impl Write,
    text: &str,
    options: &CsvOptions,
    single_column: bool,
) -> io::Result<()> {
    // `\.` alone on a line ends the data for `COPY FROM` before PostgreSQL 18; `COPY TO` quotes
    // it for the same reason.
    let quote = text == options.null
        || (single_column && text == "\\.")
        || text
            .bytes()
            .any(|b| b == options.delimiter || matches!(b, b'"' | b'\r' | b'\n'));
    if !quote {
        return out.write_all(text.as_bytes());
    }
    out.write_all(b"\"")?;
    for (i, part) in text.split('"').enumerate() {
        if i > 0 {
            out.write_all(b"\"\"")?;
        }
        out.write_all(part.as_bytes())?;
    }
    out.write_all(b"\"")
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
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

    fn csv(options: CsvOptions, names: &[&str], batches: &[Vec<Row>]) -> String {
        let mut out = Vec::new();
        {
            let mut sink = CsvSink::new(&mut out, options).unwrap();
            sink.begin(&columns(names)).unwrap();
            for batch in batches {
                sink.rows(batch).unwrap();
            }
            sink.finish().unwrap();
        }
        String::from_utf8(out).unwrap()
    }

    fn text(s: &str) -> Value {
        Value::Text(s.to_owned())
    }

    #[test]
    fn null_and_empty_string_stay_apart() {
        let rows = vec![vec![Value::Null, text(""), text("NULL")]];
        assert_eq!(
            csv(
                CsvOptions::default(),
                &["a", "b", "c"],
                std::slice::from_ref(&rows)
            ),
            "a,b,c\n,\"\",NULL\n"
        );
        let options = CsvOptions {
            null: "NULL".into(),
            ..CsvOptions::default()
        };
        assert_eq!(
            csv(options, &["a", "b", "c"], &[rows]),
            "a,b,c\nNULL,,\"NULL\"\n"
        );
    }

    #[test]
    fn quotes_only_when_needed() {
        let rows = vec![vec![
            text("plain"),
            text("a,b"),
            text("x\"y"),
            text("l1\nl2"),
            text("cr\r"),
            text(" sp "),
            text("a;b"),
            text("\\."),
            text("Łódź plaża 😀"),
        ]];
        assert_eq!(
            csv(
                CsvOptions::default(),
                &["p", "c", "q", "nl", "cr", "sp", "sc", "dot", "u"],
                &[rows]
            ),
            "p,c,q,nl,cr,sp,sc,dot,u\n\
             plain,\"a,b\",\"x\"\"y\",\"l1\nl2\",\"cr\r\", sp ,a;b,\\.,Łódź plaża 😀\n"
        );
    }

    #[test]
    fn a_lone_backslash_dot_is_quoted_in_a_single_column() {
        let rows = vec![vec![text("\\.")]];
        assert_eq!(
            csv(CsvOptions::default(), &["\\."], &[rows]),
            "\"\\.\"\n\"\\.\"\n"
        );
    }

    #[test]
    fn options() {
        let rows = vec![vec![text("a;b"), text("a,b"), Value::Int(1)]];
        let options = CsvOptions {
            delimiter: b';',
            header: false,
            bom: true,
            ..CsvOptions::default()
        };
        assert_eq!(
            csv(options, &["x", "y", "z"], &[rows]),
            "\u{feff}\"a;b\";a,b;1\n"
        );
    }

    #[test]
    fn header_names_are_quoted_like_values() {
        assert_eq!(
            csv(CsvOptions::default(), &["a,b", "say \"hi\""], &[]),
            "\"a,b\",\"say \"\"hi\"\"\"\n"
        );
    }

    #[test]
    fn rows_continue_across_batches() {
        let batch = |from: i64| (from..from + 2).map(|n| vec![Value::Int(n)]).collect();
        assert_eq!(
            csv(CsvOptions::default(), &["n"], &[batch(1), batch(3)]),
            "n\n1\n2\n3\n4\n"
        );
    }

    #[test]
    fn rejects_options_that_cannot_be_read_back() {
        for delimiter in [b'"', b'\n', b'\r', 0xe9] {
            let options = CsvOptions {
                delimiter,
                ..CsvOptions::default()
            };
            let error = CsvSink::new(Vec::new(), options).err().unwrap();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
        let options = CsvOptions {
            null: "a,b".into(),
            ..CsvOptions::default()
        };
        assert!(CsvSink::new(Vec::new(), options).is_err());
    }
}
