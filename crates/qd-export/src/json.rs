use std::collections::HashSet;
use std::io::{self, BufWriter, Write};

use qd_core::{Column, Row, Value};
use qd_engine::RowSink;

use qd_core::value_text;

/// Both layouts put one row on one line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JsonLayout {
    /// One JSON array: `[`, then one row object per line, then `]`.
    #[default]
    Array,
    /// One row object per line and nothing else (JSON Lines), for `jq` and line-by-line readers.
    Lines,
}

/// Writes each row as an object keyed by column name. Values:
/// - `NULL`, booleans, integers: JSON `null`, `true`/`false`, numbers;
/// - floats and decimals: numbers in [`value_text`](crate::value_text) form; `NaN` and
///   `Infinity`, which JSON has no number for, as strings, like PostgreSQL's `to_json`;
/// - `json`, `jsonb`: embedded as JSON, line breaks between tokens dropped; text that is not
///   valid JSON is written as a string instead;
/// - arrays: JSON arrays;
/// - everything else: strings of the server's text; `bytea` as `\x00ff`.
///
/// A repeated column name gets a suffix (`a`, `a_2`), so no value is lost to a duplicate key.
pub struct JsonSink<W: Write> {
    out: BufWriter<W>,
    layout: JsonLayout,
    /// Each row is one document already written as JSON.
    documents: bool,
    /// `"name":`, escaped once per export.
    keys: Vec<Vec<u8>>,
    rows: u64,
    scratch: String,
}

impl<W: Write> JsonSink<W> {
    pub fn new(writer: W, layout: JsonLayout) -> Self {
        Self {
            out: BufWriter::with_capacity(64 << 10, writer),
            layout,
            documents: false,
            keys: Vec::new(),
            rows: 0,
            scratch: String::new(),
        }
    }

    /// For the documents of [`DocumentShape::Whole`](qd_engine::DocumentShape::Whole): one cell a
    /// row, written as it is and not under the name of its column.
    pub fn documents(writer: W, layout: JsonLayout) -> Self {
        Self {
            documents: true,
            ..Self::new(writer, layout)
        }
    }

    fn row(&mut self, row: &Row) -> io::Result<()> {
        if self.documents
            && let [Value::Json(document)] = &row[..]
        {
            return self.out.write_all(document.as_bytes());
        }
        self.out.write_all(b"{")?;
        for (i, (key, value)) in self.keys.iter().zip(row).enumerate() {
            if i > 0 {
                self.out.write_all(b",")?;
            }
            self.out.write_all(key)?;
            write_value(&mut self.out, value, &mut self.scratch)?;
        }
        self.out.write_all(b"}")
    }
}

impl<W: Write + Send> RowSink for JsonSink<W> {
    fn begin(&mut self, columns: &[Column]) -> io::Result<()> {
        self.keys = unique_keys(columns)
            .iter()
            .map(|key| {
                let mut escaped = Vec::with_capacity(key.len() + 3);
                write_string(&mut escaped, key)?;
                escaped.push(b':');
                Ok(escaped)
            })
            .collect::<io::Result<_>>()?;
        if self.layout == JsonLayout::Array {
            self.out.write_all(b"[")?;
        }
        Ok(())
    }

    fn rows(&mut self, rows: &[Row]) -> io::Result<()> {
        for row in rows {
            match self.layout {
                JsonLayout::Array if self.rows == 0 => self.out.write_all(b"\n")?,
                JsonLayout::Array => self.out.write_all(b",\n")?,
                JsonLayout::Lines => {}
            }
            self.row(row)?;
            if self.layout == JsonLayout::Lines {
                self.out.write_all(b"\n")?;
            }
            self.rows += 1;
        }
        self.out.flush()
    }

    fn finish(&mut self) -> io::Result<()> {
        if self.layout == JsonLayout::Array {
            self.out
                .write_all(if self.rows == 0 { b"]\n" } else { b"\n]\n" })?;
        }
        self.out.flush()
    }
}

fn unique_keys(columns: &[Column]) -> Vec<String> {
    let names: HashSet<&str> = columns.iter().map(|column| column.name.as_str()).collect();
    let mut used = HashSet::new();
    columns
        .iter()
        .map(|column| {
            let mut key = column.name.clone();
            let mut n = 2;
            // A suffixed key must not take the name of a later column.
            while used.contains(&key) || (key != column.name && names.contains(key.as_str())) {
                key = format!("{}_{n}", column.name);
                n += 1;
            }
            used.insert(key.clone());
            key
        })
        .collect()
}

fn write_value(out: &mut impl Write, value: &Value, scratch: &mut String) -> io::Result<()> {
    match value {
        Value::Null => out.write_all(b"null"),
        Value::Bool(true) => out.write_all(b"true"),
        Value::Bool(false) => out.write_all(b"false"),
        Value::Int(_) | Value::UInt(_) => out.write_all(value_text(value, scratch).as_bytes()),
        Value::Float32(_) | Value::Float64(_) | Value::Decimal(_) => {
            let text = value_text(value, scratch);
            if is_number(text.as_bytes()) {
                out.write_all(text.as_bytes())
            } else {
                write_string(out, text)
            }
        }
        Value::Json(text) if is_json(text) => {
            for part in text.split(['\n', '\r']) {
                out.write_all(part.as_bytes())?;
            }
            Ok(())
        }
        Value::Array(items) => {
            out.write_all(b"[")?;
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.write_all(b",")?;
                }
                write_value(out, item, scratch)?;
            }
            out.write_all(b"]")
        }
        Value::Text(_)
        | Value::Bytes(_)
        | Value::Date(_)
        | Value::Time(_)
        | Value::Timestamp(_)
        | Value::TimestampTz(_)
        | Value::Uuid(_)
        | Value::Json(_)
        | Value::Other(_) => write_string(out, value_text(value, scratch)),
    }
}

fn write_string(out: &mut impl Write, text: &str) -> io::Result<()> {
    out.write_all(b"\"")?;
    let bytes = text.as_bytes();
    let mut start = 0;
    for (i, &byte) in bytes.iter().enumerate() {
        let escape: &[u8] = match byte {
            b'"' => b"\\\"",
            b'\\' => b"\\\\",
            b'\n' => b"\\n",
            b'\r' => b"\\r",
            b'\t' => b"\\t",
            0x08 => b"\\b",
            0x0c => b"\\f",
            0x00..=0x1f => &[
                b'\\',
                b'u',
                b'0',
                b'0',
                HEX[usize::from(byte >> 4)],
                HEX[usize::from(byte & 0xf)],
            ],
            _ => continue,
        };
        out.write_all(&bytes[start..i])?;
        out.write_all(escape)?;
        start = i + 1;
    }
    out.write_all(&bytes[start..])?;
    out.write_all(b"\"")
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// A whole JSON number: `-?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?`.
fn is_number(bytes: &[u8]) -> bool {
    number_end(bytes, 0) == Some(bytes.len())
}

fn number_end(bytes: &[u8], mut i: usize) -> Option<usize> {
    let digits = |i: usize| bytes[i..].iter().take_while(|b| b.is_ascii_digit()).count();
    if bytes.get(i) == Some(&b'-') {
        i += 1;
    }
    match bytes.get(i) {
        Some(b'0') => i += 1,
        Some(b'1'..=b'9') => i += digits(i),
        _ => return None,
    }
    if bytes.get(i) == Some(&b'.') {
        let count = digits(i + 1);
        if count == 0 {
            return None;
        }
        i += 1 + count;
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let count = digits(i);
        if count == 0 {
            return None;
        }
        i += count;
    }
    Some(i)
}

/// Whether `text` is exactly one JSON value. Iterative, so nesting depth is only bounded by
/// memory: `jsonb` allows far deeper nesting than a recursive parser's stack would.
fn is_json(text: &str) -> bool {
    #[derive(Clone, Copy, PartialEq)]
    enum Want {
        Value,
        ValueOrClose,
        Key,
        KeyOrClose,
        Colon,
        CommaOrClose,
        End,
    }

    let bytes = text.as_bytes();
    let mut open: Vec<u8> = Vec::new();
    let mut want = Want::Value;
    let mut i = 0;
    loop {
        while matches!(bytes.get(i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            i += 1;
        }
        let Some(&byte) = bytes.get(i) else {
            return want == Want::End;
        };
        let closed = match (want, byte) {
            (Want::End, _) => return false,
            (Want::ValueOrClose, b']') | (Want::KeyOrClose, b'}') => {
                open.pop();
                i += 1;
                true
            }
            (Want::Value | Want::ValueOrClose, b'{') => {
                open.push(b'}');
                want = Want::KeyOrClose;
                i += 1;
                false
            }
            (Want::Value | Want::ValueOrClose, b'[') => {
                open.push(b']');
                want = Want::ValueOrClose;
                i += 1;
                false
            }
            (Want::Value | Want::ValueOrClose, b'"') => match string_end(bytes, i) {
                Some(end) => {
                    i = end;
                    true
                }
                None => return false,
            },
            (Want::Value | Want::ValueOrClose, _) => {
                let end = [&b"true"[..], b"false", b"null"]
                    .into_iter()
                    .find(|word| bytes[i..].starts_with(word))
                    .map(|word| i + word.len())
                    .or_else(|| number_end(bytes, i));
                match end {
                    Some(end) => {
                        i = end;
                        true
                    }
                    None => return false,
                }
            }
            (Want::Key | Want::KeyOrClose, b'"') => match string_end(bytes, i) {
                Some(end) => {
                    i = end;
                    want = Want::Colon;
                    false
                }
                None => return false,
            },
            (Want::Colon, b':') => {
                want = Want::Value;
                i += 1;
                false
            }
            (Want::CommaOrClose, b',') => {
                want = if open.last() == Some(&b'}') {
                    Want::Key
                } else {
                    Want::Value
                };
                i += 1;
                false
            }
            (Want::CommaOrClose, b']' | b'}') if open.last() == Some(&byte) => {
                open.pop();
                i += 1;
                true
            }
            _ => return false,
        };
        if closed {
            want = if open.is_empty() {
                Want::End
            } else {
                Want::CommaOrClose
            };
        }
    }
}

/// The index after the closing quote of the string starting at `start`.
fn string_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    loop {
        match *bytes.get(i)? {
            b'"' => return Some(i + 1),
            b'\\' => match *bytes.get(i + 1)? {
                b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => i += 2,
                b'u' => {
                    let hex = bytes.get(i + 2..i + 6)?;
                    if !hex.iter().all(u8::is_ascii_hexdigit) {
                        return None;
                    }
                    i += 6;
                }
                _ => return None,
            },
            0x00..=0x1f => return None,
            _ => i += 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use qd_core::OtherValue;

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

    fn json(layout: JsonLayout, names: &[&str], batches: &[Vec<Row>]) -> String {
        let mut out = Vec::new();
        {
            let mut sink = JsonSink::new(&mut out, layout);
            sink.begin(&columns(names)).unwrap();
            for batch in batches {
                sink.rows(batch).unwrap();
            }
            sink.finish().unwrap();
        }
        String::from_utf8(out).unwrap()
    }

    fn one(value: Value) -> String {
        let mut out = Vec::new();
        write_value(&mut out, &value, &mut String::new()).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn layouts() {
        let batch = |from: i64| -> Vec<Row> {
            (from..from + 2)
                .map(|n| vec![Value::Int(n), Value::Text(format!("r{n}"))])
                .collect()
        };
        assert_eq!(
            json(JsonLayout::Array, &["n", "s"], &[batch(1), batch(3)]),
            "[\n{\"n\":1,\"s\":\"r1\"},\n{\"n\":2,\"s\":\"r2\"},\n\
             {\"n\":3,\"s\":\"r3\"},\n{\"n\":4,\"s\":\"r4\"}\n]\n"
        );
        assert_eq!(
            json(JsonLayout::Lines, &["n", "s"], &[batch(1)]),
            "{\"n\":1,\"s\":\"r1\"}\n{\"n\":2,\"s\":\"r2\"}\n"
        );
        assert_eq!(json(JsonLayout::Array, &["n"], &[]), "[]\n");
        assert_eq!(json(JsonLayout::Array, &["n"], &[Vec::new()]), "[]\n");
        assert_eq!(json(JsonLayout::Lines, &["n"], &[]), "");
    }

    #[test]
    fn a_document_is_written_as_it_is() {
        let document = |text: &str| vec![Value::Json(text.to_owned())];
        let rows = [
            document(r#"{"_id":{"$oid":"66"},"n":1E+06}"#),
            document("{}"),
        ];
        for (layout, text) in [
            (
                JsonLayout::Array,
                "[\n{\"_id\":{\"$oid\":\"66\"},\"n\":1E+06},\n{}\n]\n",
            ),
            (
                JsonLayout::Lines,
                "{\"_id\":{\"$oid\":\"66\"},\"n\":1E+06}\n{}\n",
            ),
        ] {
            let mut out = Vec::new();
            let mut sink = JsonSink::documents(&mut out, layout);
            sink.begin(&columns(&["document"])).unwrap();
            sink.rows(&rows).unwrap();
            sink.finish().unwrap();
            drop(sink);
            assert_eq!(String::from_utf8(out).unwrap(), text);
        }
    }

    #[test]
    fn repeated_names_get_a_suffix() {
        let names = ["a", "a", "a_2", "a", "b\"c"];
        let row = (1..=5).map(Value::Int).collect();
        assert_eq!(
            json(JsonLayout::Lines, &names, &[vec![row]]),
            "{\"a\":1,\"a_3\":2,\"a_2\":3,\"a_4\":4,\"b\\\"c\":5}\n"
        );
    }

    #[test]
    fn values() {
        assert_eq!(one(Value::Null), "null");
        assert_eq!(one(Value::Bool(false)), "false");
        assert_eq!(one(Value::Int(-7)), "-7");
        assert_eq!(one(Value::UInt(u64::MAX)), "18446744073709551615");
        assert_eq!(one(Value::Float32(0.1)), "0.1");
        assert_eq!(one(Value::Float64(1e15)), "1e+15");
        assert_eq!(one(Value::Float64(-0.0)), "-0");
        assert_eq!(one(Value::Float64(f64::NAN)), "\"NaN\"");
        assert_eq!(one(Value::Float64(f64::NEG_INFINITY)), "\"-Infinity\"");
        assert_eq!(one(Value::Decimal("12.50".into())), "12.50");
        assert_eq!(
            one(Value::Decimal("123456789012345678901234567890.123".into())),
            "123456789012345678901234567890.123"
        );
        assert_eq!(one(Value::Decimal("NaN".into())), "\"NaN\"");
        assert_eq!(one(Value::Decimal("Infinity".into())), "\"Infinity\"");
        assert_eq!(one(Value::Bytes(vec![0, 255])), "\"\\\\x00ff\"");
        assert_eq!(
            one(Value::TimestampTz("2026-11-24 03:00:00+00".into())),
            "\"2026-11-24 03:00:00+00\""
        );
        let other = Value::Other(Box::new(OtherValue {
            type_name: "point".into(),
            text: "(1,2)".into(),
        }));
        assert_eq!(one(other), "\"(1,2)\"");
        let nested = Value::Array(vec![
            Value::Array(vec![Value::Int(1), Value::Null]),
            Value::Array(vec![Value::Text("x".into())]),
        ]);
        assert_eq!(one(nested), "[[1,null],[\"x\"]]");
    }

    #[test]
    fn strings_are_escaped() {
        assert_eq!(
            one(Value::Text(
                "q\" b\\ n\n r\r t\t \u{8}\u{c}\u{1}\u{1f} é 😀".into()
            )),
            "\"q\\\" b\\\\ n\\n r\\r t\\t \\b\\f\\u0001\\u001f é 😀\""
        );
    }

    #[test]
    fn json_columns_are_embedded_on_one_line() {
        assert_eq!(
            one(Value::Json("{\"a\": [1, 2]}".into())),
            "{\"a\": [1, 2]}"
        );
        assert_eq!(
            one(Value::Json("{\r\n  \"a\": \"x\\ny\"\n}".into())),
            "{  \"a\": \"x\\ny\"}"
        );
        assert_eq!(one(Value::Json("{\"a\": }".into())), "\"{\\\"a\\\": }\"");
    }

    #[test]
    fn validates_json() {
        let valid = [
            "0",
            "-0.5e+10",
            "\"\"",
            "\"\\u00e9\\n\"",
            "true",
            "null",
            "[]",
            "{}",
            " [1, \"a\", {\"b\": [null, false]}, -2E3] ",
            "{\"a\":{\"b\":{}},\"c\":[[]]}",
            "1e400",
        ];
        for text in valid {
            assert!(is_json(text), "{text}");
        }
        let invalid = [
            "",
            " ",
            "01",
            "1.",
            ".5",
            "+1",
            "1e",
            "tru",
            "nul",
            "\"a",
            "\"\\x\"",
            "\"\\u12\"",
            "\"a\nb\"",
            "[1,]",
            "[,1]",
            "{\"a\"}",
            "{\"a\":1,}",
            "{a:1}",
            "{\"a\":1]",
            "[1}",
            "[1] 2",
            "[[]",
            "]",
            "NaN",
        ];
        for text in invalid {
            assert!(!is_json(text), "{text:?}");
        }
    }

    #[test]
    fn deep_nesting_is_fine() {
        let depth = 100_000;
        let text = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        assert!(is_json(&text));
        assert!(!is_json(&text[1..]));
    }

    #[test]
    fn numbers() {
        for text in ["0", "-0", "12.50", "1e+15", "1.5e-07", "5e-324", "10"] {
            assert!(is_number(text.as_bytes()), "{text}");
        }
        for text in [
            "NaN",
            "Infinity",
            "-Infinity",
            "",
            "-",
            "01",
            "1.",
            "1e",
            " 1",
        ] {
            assert!(!is_number(text.as_bytes()), "{text:?}");
        }
    }
}
