use std::io::{self, BufWriter, Write};

use qd_core::{Column, Row, Value};
use qd_engine::RowSink;

use qd_core::value_text;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TsvOptions {
    /// A first line with the column names. On by default.
    pub header: bool,
    /// Written for `NULL`; `\N` by default, as in `COPY`, which keeps `NULL` apart from an empty
    /// string and from the text `NULL`.
    pub null: String,
}

impl Default for TsvOptions {
    fn default() -> Self {
        Self {
            header: true,
            null: "\\N".to_owned(),
        }
    }
}

/// Writes tab-separated values the way PostgreSQL's `COPY (…) TO STDOUT (FORMAT text, HEADER)`
/// does: one line per row, ending in LF; backslash, tab, LF, CR, backspace, form feed and
/// vertical tab are written as `\\`, `\t`, `\n`, `\r`, `\b`, `\f`, `\v`. Values are
/// [`value_text`].
pub struct TsvSink<W: Write> {
    out: BufWriter<W>,
    options: TsvOptions,
    scratch: String,
}

impl<W: Write> TsvSink<W> {
    /// Fails with `InvalidInput` when the `NULL` text holds a tab or a line break, since rows
    /// could not be told apart.
    pub fn new(writer: W, options: TsvOptions) -> io::Result<Self> {
        if options
            .null
            .bytes()
            .any(|b| matches!(b, b'\t' | b'\r' | b'\n'))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "the TSV NULL text {:?} cannot hold a tab or a line break",
                    options.null
                ),
            ));
        }
        Ok(Self {
            out: BufWriter::with_capacity(64 << 10, writer),
            options,
            scratch: String::new(),
        })
    }
}

impl<W: Write + Send> RowSink for TsvSink<W> {
    fn begin(&mut self, columns: &[Column]) -> io::Result<()> {
        if self.options.header {
            for (i, column) in columns.iter().enumerate() {
                if i > 0 {
                    self.out.write_all(b"\t")?;
                }
                write_field(&mut self.out, &column.name)?;
            }
            self.out.write_all(b"\n")?;
        }
        Ok(())
    }

    fn rows(&mut self, rows: &[Row]) -> io::Result<()> {
        for row in rows {
            for (i, value) in row.iter().enumerate() {
                if i > 0 {
                    self.out.write_all(b"\t")?;
                }
                if let Value::Null = value {
                    self.out.write_all(self.options.null.as_bytes())?;
                    continue;
                }
                write_field(&mut self.out, value_text(value, &mut self.scratch))?;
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

fn write_field(out: &mut impl Write, text: &str) -> io::Result<()> {
    let bytes = text.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let escaped: &[u8] = match b {
            b'\\' => b"\\\\",
            b'\t' => b"\\t",
            b'\n' => b"\\n",
            b'\r' => b"\\r",
            0x08 => b"\\b",
            0x0c => b"\\f",
            0x0b => b"\\v",
            _ => continue,
        };
        out.write_all(&bytes[start..i])?;
        out.write_all(escaped)?;
        start = i + 1;
    }
    out.write_all(&bytes[start..])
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

    fn tsv(options: TsvOptions, names: &[&str], batches: &[Vec<Row>]) -> String {
        let mut out = Vec::new();
        {
            let mut sink = TsvSink::new(&mut out, options).unwrap();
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
    fn null_empty_string_and_the_text_null_stay_apart() {
        let rows = vec![vec![Value::Null, text(""), text("NULL"), text("\\N")]];
        assert_eq!(
            tsv(TsvOptions::default(), &["a", "b", "c", "d"], &[rows]),
            "a\tb\tc\td\n\\N\t\tNULL\t\\\\N\n"
        );
    }

    #[test]
    fn escapes_like_copy_text() {
        let rows = vec![vec![
            text("a\tb"),
            text("l1\nl2\r"),
            text("back\\slash"),
            text("\u{8}\u{c}\u{b}"),
            text("\u{1}\u{1f}"),
            text("Łódź plaża 😀, \"q\";"),
        ]];
        assert_eq!(
            tsv(
                TsvOptions::default(),
                &["tab", "nl", "bs", "ctl", "raw", "u"],
                &[rows]
            ),
            "tab\tnl\tbs\tctl\traw\tu\n\
             a\\tb\tl1\\nl2\\r\tback\\\\slash\t\\b\\f\\v\t\u{1}\u{1f}\tŁódź plaża 😀, \"q\";\n"
        );
    }

    #[test]
    fn header_names_are_escaped_like_values() {
        assert_eq!(
            tsv(TsvOptions::default(), &["a\tb", "c\\d"], &[]),
            "a\\tb\tc\\\\d\n"
        );
    }

    #[test]
    fn options() {
        let rows = vec![vec![Value::Null, Value::Int(1), Value::Bool(true)]];
        let options = TsvOptions {
            header: false,
            null: String::new(),
        };
        assert_eq!(tsv(options, &["a", "b", "c"], &[rows]), "\t1\ttrue\n");
    }

    #[test]
    fn rows_continue_across_batches() {
        let batch = |from: i64| (from..from + 2).map(|n| vec![Value::Int(n)]).collect();
        assert_eq!(
            tsv(TsvOptions::default(), &["n"], &[batch(1), batch(3)]),
            "n\n1\n2\n3\n4\n"
        );
    }

    #[test]
    fn rejects_a_null_text_with_a_tab_or_a_line_break() {
        for null in ["a\tb", "a\nb", "\r"] {
            let options = TsvOptions {
                null: null.into(),
                ..TsvOptions::default()
            };
            let error = TsvSink::new(Vec::new(), options).err().unwrap();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
    }
}
