//! What the value panel shows of a value: its kind, the JSON formatted, a hex dump, and the first
//! part of a large value; a whole row as JSON. Nothing here touches the UI, so the panel runs it
//! off the UI thread.

use qd_core::{Column, Row, Value, value_text};
use qd_engine::RowSink as _;
use qd_export::{JsonLayout, JsonSink};

/// Text and JSON show this much at most; the rest is only copied.
pub const TEXT_SHOWN: usize = 256 * 1024;
pub const HEX_SHOWN: usize = 64 * 1024;
/// JSON over this is not formatted.
pub const JSON_FORMATTED: usize = 1024 * 1024;
/// An array of plain values this short, on one line, stays on it.
const SHORT_ARRAY: usize = 60;
/// A row shows objects and arrays this deep, the row's own object counted: a JSON column, two
/// levels inside it, and deeper ones as `{…}` and `[…]`.
pub const ROW_DEPTH: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum View {
    Text,
    Json,
    Hex,
    /// Of a document only.
    Tree,
}

impl View {
    pub const ALL: [View; 3] = [View::Text, View::Json, View::Hex];
}

/// The kind of a value, for the tab it opens on and for the tab the user picks for its kind.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Json,
    Binary,
    Plain,
    /// A whole row, which shows only as JSON.
    Row,
    /// A whole document: its tree, or its JSON.
    Document,
}

impl Kind {
    pub fn view(self) -> View {
        match self {
            Kind::Json | Kind::Row => View::Json,
            Kind::Binary => View::Hex,
            Kind::Plain => View::Text,
            Kind::Document => View::Tree,
        }
    }
}

/// Why a tab can't show the value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Off {
    NotJson,
    TooLarge(usize),
    NotBinary,
    /// A row shows as JSON only.
    Row,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Look {
    pub kind: Kind,
    /// Bytes: of the text, or of a binary value. `None` for NULL.
    pub size: Option<usize>,
    pub text: Result<(), Off>,
    pub json: Result<(), Off>,
    pub hex: Result<(), Off>,
}

impl Look {
    pub fn of(value: &Value, type_name: &str) -> Self {
        let size = match value {
            Value::Null => None,
            Value::Bytes(bytes) => Some(bytes.len()),
            value => Some(value_text(value, &mut String::new()).len()),
        };
        let typed_json = matches!(value, Value::Json(_)) || json_type(type_name);
        let (kind, json) = match value {
            Value::Json(text) | Value::Text(text) if typed_json || looks_like_json(text) => {
                if !is_json(text) {
                    (Kind::Plain, Err(Off::NotJson))
                } else if text.len() > JSON_FORMATTED {
                    (Kind::Json, Err(Off::TooLarge(text.len())))
                } else {
                    (Kind::Json, Ok(()))
                }
            }
            Value::Bytes(_) => (Kind::Binary, Err(Off::NotJson)),
            _ => (Kind::Plain, Err(Off::NotJson)),
        };
        let hex = match value {
            Value::Bytes(_) => Ok(()),
            _ => Err(Off::NotBinary),
        };
        Self {
            kind,
            size,
            text: Ok(()),
            json,
            hex,
        }
    }

    /// A row whose JSON, on one line, is `size` bytes.
    pub fn row(size: usize) -> Self {
        Self {
            kind: Kind::Row,
            size: Some(size),
            text: Err(Off::Row),
            json: Ok(()),
            hex: Err(Off::Row),
        }
    }

    /// A document of `size` bytes.
    pub fn document(size: usize) -> Self {
        Self {
            kind: Kind::Document,
            ..Self::row(size)
        }
    }

    pub fn allows(&self, view: View) -> bool {
        match view {
            View::Text => self.text.is_ok(),
            View::Json => self.json.is_ok(),
            View::Hex => self.hex.is_ok(),
            View::Tree => self.kind == Kind::Document,
        }
    }

    /// The tab a value opens on: the one picked for its kind, else the kind's own; Text when
    /// that one can't show it.
    pub fn view(&self, picked: Option<View>) -> View {
        let view = picked.unwrap_or(self.kind.view());
        if self.allows(view) {
            view
        } else if self.allows(View::Text) {
            View::Text
        } else {
            self.kind.view()
        }
    }
}

fn json_type(type_name: &str) -> bool {
    ["json", "jsonb"]
        .iter()
        .any(|name| type_name.eq_ignore_ascii_case(name))
}

/// Text in a column that is not typed JSON counts only when it holds an object or an array:
/// else every number and every `true` would open on JSON.
fn looks_like_json(text: &str) -> bool {
    matches!(text.trim_start().as_bytes().first(), Some(b'{' | b'['))
}

/// What a tab shows of a value.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Body {
    pub text: String,
    /// Lines of the whole text, or bytes of a binary value in Hex.
    pub count: usize,
    /// Bytes of the whole, when `text` is only its first part.
    pub cut: Option<usize>,
}

/// `per_line` is 8 or 16, for Hex.
pub fn body(value: &Value, view: View, per_line: usize) -> Body {
    match (view, value) {
        (View::Hex, Value::Bytes(bytes)) => {
            let shown = &bytes[..bytes.len().min(HEX_SHOWN)];
            Body {
                text: hex_dump(shown, per_line),
                count: bytes.len(),
                cut: (bytes.len() > HEX_SHOWN).then_some(bytes.len()),
            }
        }
        (View::Json, Value::Json(text) | Value::Text(text)) => match format_json(text) {
            Some(formatted) => cut(&formatted),
            None => cut(text),
        },
        _ => cut(value_text(value, &mut String::new())),
    }
}

/// The first part of a long text, and how many lines the whole has.
pub fn cut(text: &str) -> Body {
    let mut end = text.len().min(TEXT_SHOWN);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    Body {
        text: text[..end].to_owned(),
        count: lines(text),
        cut: (end < text.len()).then_some(text.len()),
    }
}

fn lines(text: &str) -> usize {
    text.bytes().filter(|byte| *byte == b'\n').count() + 1
}

/// What Copy puts on the clipboard: the whole value as the tab shows it. `None` for NULL.
pub fn copied(value: &Value, view: View) -> Option<String> {
    match (view, value) {
        (_, Value::Null) => None,
        (View::Hex, Value::Bytes(bytes)) => Some(hex_string(bytes)),
        (View::Json, Value::Json(text) | Value::Text(text)) => {
            Some(format_json(text).unwrap_or_else(|| text.clone()))
        }
        (_, value) => Some(value_text(value, &mut String::new()).to_owned()),
    }
}

/// `214 B`, `12.4 KB`, `4.2 MB`.
pub fn size_text(bytes: usize) -> String {
    const KB: f64 = 1024.;
    const MB: f64 = 1024. * 1024.;
    let size = bytes as f64;
    if size < KB {
        format!("{bytes} B")
    } else if size < MB {
        format!("{} KB", one_place(size / KB))
    } else {
        format!("{} MB", one_place(size / MB))
    }
}

/// `256`, not `256.0`.
fn one_place(size: f64) -> String {
    let text = format!("{size:.1}");
    text.strip_suffix(".0").map_or(text.clone(), str::to_owned)
}

const HEX: &[u8; 16] = b"0123456789ABCDEF";

fn hex_string(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0xF)] as char);
    }
    out
}

/// Where the printable characters start on a line of [`hex_dump`].
pub fn hex_text_column(per_line: usize) -> usize {
    8 + 2 + per_line * 3 - 1 + usize::from(per_line > 8) + 2
}

/// `00000000  89 50 4E 47 0D 0A 1A 0A  .PNG....`: the offset, the bytes, and the printable
/// ones, a dot for the others. Sixteen a line go in two groups of eight.
pub fn hex_dump(bytes: &[u8], per_line: usize) -> String {
    let column = hex_text_column(per_line);
    let mut out = String::with_capacity(bytes.len().div_ceil(per_line) * (column + per_line + 1));
    for (ix, line) in bytes.chunks(per_line).enumerate() {
        if ix > 0 {
            out.push('\n');
        }
        let start = out.len();
        out.push_str(&format!("{:08X} ", ix * per_line));
        for (at, byte) in line.iter().enumerate() {
            out.push(' ');
            if at == 8 {
                out.push(' ');
            }
            out.push(HEX[usize::from(byte >> 4)] as char);
            out.push(HEX[usize::from(byte & 0xF)] as char);
        }
        while out.len() - start < column {
            out.push(' ');
        }
        out.extend(line.iter().map(|byte| match byte {
            0x20..=0x7E => *byte as char,
            _ => '.',
        }));
    }
    out
}

pub fn is_json(text: &str) -> bool {
    walk_json(text, None, None)
}

/// The JSON indented by two spaces a level. Keys keep their order and numbers their text: the
/// tokens are copied, not read into values and written again. `None` when it is not JSON.
pub fn format_json(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len() + text.len() / 2);
    walk_json(text, Some(&mut out), None).then_some(out)
}

/// As [`format_json`], with objects and arrays deeper than `depth` written `{…}` and `[…]`; an
/// empty one stays `{}` or `[]`.
pub fn format_json_to(text: &str, depth: usize) -> Option<String> {
    let mut out = String::with_capacity(text.len() + text.len() / 2);
    walk_json(text, Some(&mut out), Some(depth)).then_some(out)
}

/// The row as one JSON object on one line, as Export writes a row to JSON: keys are the column
/// names, a repeated one with a suffix; values typed. Text in a `json` or `jsonb` column goes in as
/// JSON, as SQLite gives it as text.
pub fn row_json(columns: &[Column], values: &[Value]) -> String {
    let row: Row = values
        .iter()
        .zip(columns)
        .map(|(value, column)| match value {
            Value::Text(text) if json_type(&column.type_name) => Value::Json(text.clone()),
            value => value.clone(),
        })
        .collect();
    let mut out = Vec::new();
    let mut sink = JsonSink::new(&mut out, JsonLayout::Lines);
    let written = sink
        .begin(columns)
        .and_then(|()| sink.rows(&[row]))
        .and_then(|()| sink.finish());
    drop(sink);
    match (written, String::from_utf8(out)) {
        (Ok(()), Ok(mut text)) => {
            text.truncate(text.trim_end().len());
            text
        }
        _ => String::new(),
    }
}

/// What JSON shows of a row: formatted to [`ROW_DEPTH`]; on one line when over a megabyte, as a
/// JSON value is.
pub fn row_body(json: &str) -> Body {
    match (json.len() <= JSON_FORMATTED)
        .then(|| format_json_to(json, ROW_DEPTH))
        .flatten()
    {
        Some(formatted) => cut(&formatted),
        None => cut(json),
    }
}

/// What Copy puts on the clipboard for a row: every level, formatted up to a megabyte.
pub fn row_copied(json: &str) -> String {
    (json.len() <= JSON_FORMATTED)
        .then(|| format_json(json))
        .flatten()
        .unwrap_or_else(|| json.to_owned())
}

#[derive(PartialEq)]
enum Want {
    Value,
    Key,
    Colon,
    /// `,` or the end of the object or array.
    Next,
    End,
}

/// Reads `text` as JSON by its grammar, writing it formatted into `out` when given; with `depth`,
/// what is inside a non-empty object or array deeper than that is read but not written.
fn walk_json(text: &str, mut out: Option<&mut String>, depth: Option<usize>) -> bool {
    let bytes = text.as_bytes();
    let mut open: Vec<u8> = Vec::new();
    let mut want = Want::Value;
    let mut at = 0;
    // The depth of the object or array written `{…}` or `[…]`, while inside it.
    let mut folded: Option<usize> = None;
    let after = |open: &Vec<u8>| {
        if open.is_empty() {
            Want::End
        } else {
            Want::Next
        }
    };
    loop {
        at = skip_space(bytes, at);
        let Some(&byte) = bytes.get(at) else {
            break;
        };
        let mut out = if folded.is_some() {
            None
        } else {
            out.as_deref_mut()
        };
        match want {
            Want::Value => match byte {
                b'{' | b'[' => {
                    let close = if byte == b'{' { b'}' } else { b']' };
                    let next = skip_space(bytes, at + 1);
                    let fold = out.is_some() && depth.is_some_and(|depth| open.len() >= depth);
                    let short = (byte == b'[' && out.is_some() && !fold)
                        .then(|| short_array(text, at))
                        .flatten();
                    if let Some((line, end)) = short {
                        write(&mut out, &line);
                        at = end;
                        want = after(&open);
                    } else if bytes.get(next) == Some(&close) {
                        write(&mut out, &text[at..at + 1]);
                        write(&mut out, &text[next..next + 1]);
                        at = next + 1;
                        want = after(&open);
                    } else {
                        open.push(byte);
                        if fold {
                            write(&mut out, if byte == b'{' { "{…}" } else { "[…]" });
                            folded = Some(open.len());
                        } else {
                            write(&mut out, &text[at..at + 1]);
                            new_line(&mut out, open.len());
                        }
                        at += 1;
                        want = if byte == b'{' { Want::Key } else { Want::Value };
                    }
                }
                b'"' => {
                    let Some(end) = string_end(bytes, at) else {
                        return false;
                    };
                    write(&mut out, &text[at..end]);
                    at = end;
                    want = after(&open);
                }
                b'-' | b'0'..=b'9' => {
                    let Some(end) = number_end(bytes, at) else {
                        return false;
                    };
                    write(&mut out, &text[at..end]);
                    at = end;
                    want = after(&open);
                }
                _ => {
                    let Some(word) = [&b"true"[..], b"false", b"null"]
                        .into_iter()
                        .find(|word| bytes[at..].starts_with(word))
                    else {
                        return false;
                    };
                    write(&mut out, &text[at..at + word.len()]);
                    at += word.len();
                    want = after(&open);
                }
            },
            Want::Key => {
                if byte != b'"' {
                    return false;
                }
                let Some(end) = string_end(bytes, at) else {
                    return false;
                };
                write(&mut out, &text[at..end]);
                at = end;
                want = Want::Colon;
            }
            Want::Colon => {
                if byte != b':' {
                    return false;
                }
                write(&mut out, ": ");
                at += 1;
                want = Want::Value;
            }
            Want::Next => match (byte, open.last()) {
                (b',', Some(&top)) => {
                    write(&mut out, ",");
                    new_line(&mut out, open.len());
                    at += 1;
                    want = if top == b'{' { Want::Key } else { Want::Value };
                }
                (b'}', Some(b'{')) | (b']', Some(b'[')) => {
                    if folded == Some(open.len()) {
                        folded = None;
                    }
                    open.pop();
                    new_line(&mut out, open.len());
                    write(&mut out, &text[at..at + 1]);
                    at += 1;
                    want = after(&open);
                }
                _ => return false,
            },
            Want::End => return false,
        }
    }
    want == Want::End
}

/// The array that opens at `at`, on one line, and where it ends: when it holds only strings,
/// numbers, `true`, `false` and `null` and fits in `SHORT_ARRAY` characters.
fn short_array(text: &str, at: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut line = String::from("[");
    let mut chars = 1;
    let mut at = skip_space(bytes, at + 1);
    loop {
        let end = match *bytes.get(at)? {
            b'"' => string_end(bytes, at)?,
            b'-' | b'0'..=b'9' => number_end(bytes, at)?,
            _ => {
                let word = [&b"true"[..], b"false", b"null"]
                    .into_iter()
                    .find(|word| bytes[at..].starts_with(word))?;
                at + word.len()
            }
        };
        chars += text[at..end].chars().count();
        if chars > SHORT_ARRAY {
            return None;
        }
        line.push_str(&text[at..end]);
        at = skip_space(bytes, end);
        match *bytes.get(at)? {
            b',' => {
                line.push_str(", ");
                chars += 2;
                at = skip_space(bytes, at + 1);
            }
            b']' => {
                line.push(']');
                return (chars < SHORT_ARRAY).then_some((line, at + 1));
            }
            _ => return None,
        }
    }
}

fn write(out: &mut Option<&mut String>, text: &str) {
    if let Some(out) = out {
        out.push_str(text);
    }
}

fn new_line(out: &mut Option<&mut String>, depth: usize) {
    if let Some(out) = out {
        out.push('\n');
        for _ in 0..depth {
            out.push_str("  ");
        }
    }
}

fn skip_space(bytes: &[u8], mut at: usize) -> usize {
    while let Some(b' ' | b'\t' | b'\n' | b'\r') = bytes.get(at) {
        at += 1;
    }
    at
}

/// After the closing quote of the string that opens at `at`.
fn string_end(bytes: &[u8], at: usize) -> Option<usize> {
    let mut at = at + 1;
    loop {
        match *bytes.get(at)? {
            b'"' => return Some(at + 1),
            b'\\' => match *bytes.get(at + 1)? {
                b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => at += 2,
                b'u' => {
                    let digits = bytes.get(at + 2..at + 6)?;
                    if !digits.iter().all(u8::is_ascii_hexdigit) {
                        return None;
                    }
                    at += 6;
                }
                _ => return None,
            },
            0x00..=0x1F => return None,
            _ => at += 1,
        }
    }
}

/// After the number that starts at `at`: `-`, an integer part with no leading zero, then a
/// fraction and an exponent, each optional.
fn number_end(bytes: &[u8], mut at: usize) -> Option<usize> {
    let digits = |at: usize| {
        bytes[at.min(bytes.len())..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count()
    };
    if bytes.get(at) == Some(&b'-') {
        at += 1;
    }
    match bytes.get(at)? {
        b'0' => at += 1,
        b'1'..=b'9' => at += digits(at),
        _ => return None,
    }
    if bytes.get(at) == Some(&b'.') {
        let fraction = digits(at + 1);
        if fraction == 0 {
            return None;
        }
        at += 1 + fraction;
    }
    if let Some(b'e' | b'E') = bytes.get(at) {
        at += 1;
        if let Some(b'+' | b'-') = bytes.get(at) {
            at += 1;
        }
        let exponent = digits(at);
        if exponent == 0 {
            return None;
        }
        at += exponent;
    }
    Some(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_keeps_the_order_of_keys_and_the_text_of_numbers() {
        let text = r#"{"order_id":10421,"amount":"120.00","z":1.50,"a":1e400,"big":123456789012345678901234567890,"tags":["first-order"],"none":{},"list":[],"n":null,"t":true,"f":false}"#;
        assert_eq!(
            format_json(text).unwrap(),
            r#"{
  "order_id": 10421,
  "amount": "120.00",
  "z": 1.50,
  "a": 1e400,
  "big": 123456789012345678901234567890,
  "tags": ["first-order"],
  "none": {},
  "list": [],
  "n": null,
  "t": true,
  "f": false
}"#
        );
    }

    #[test]
    fn json_strings_keep_their_escapes_and_spaces() {
        let text = " [ \"a \\\"b\\\" \\u00e9 \\n\" , \"łódź plaża\" ,{ \"k\" :\t[ 1 , [ ] ] } ] ";
        assert_eq!(
            format_json(text).unwrap(),
            "[\n  \"a \\\"b\\\" \\u00e9 \\n\",\n  \"łódź plaża\",\n  {\n    \"k\": [\n      1,\n      []\n    ]\n  }\n]"
        );
        assert_eq!(format_json("5").unwrap(), "5");
        assert_eq!(format_json("\"x\"").unwrap(), "\"x\"");
        assert_eq!(format_json(" -0.5e-3 ").unwrap(), "-0.5e-3");
    }

    #[test]
    fn what_is_not_json_is_not_formatted() {
        for text in [
            "",
            "   ",
            "{",
            "[1,]",
            "{\"a\":1,}",
            "{\"a\" 1}",
            "{a:1}",
            "{\"a\":1}}",
            "[1}",
            "{\"a\":1]",
            "[01]",
            "[1.]",
            "[.5]",
            "[1e]",
            "[-]",
            "[+1]",
            "[tru]",
            "[True]",
            "[nulls]",
            "\"a",
            "\"tab\there\"",
            "\"bad \\x escape\"",
            "\"\\u12G4\"",
            "{} {}",
            "[1] x",
            "'single'",
            "NaN",
        ] {
            assert_eq!(format_json(text), None, "{text:?}");
            assert!(!is_json(text), "{text:?}");
        }
    }

    /// An array of strings, numbers, `true`, `false` and `null` that fits in 60 characters on a
    /// line stays on one; others go an item a line.
    #[test]
    fn a_short_array_of_plain_values_stays_on_a_line() {
        assert_eq!(format_json(" [1,\n 2 ,3] ").unwrap(), "[1, 2, 3]");
        assert_eq!(
            format_json(r#"{"t":[ "a\"b" , -1.50e3,true,false,null ]}"#).unwrap(),
            "{\n  \"t\": [\"a\\\"b\", -1.50e3, true, false, null]\n}"
        );
        let sixty = format!("[\"{}\"]", "x".repeat(56));
        assert_eq!(sixty.chars().count(), 60);
        assert_eq!(format_json(&sixty).unwrap(), sixty);
        let more = format!("[\"{}\"]", "x".repeat(57));
        assert_eq!(
            format_json(&more).unwrap(),
            format!("[\n  \"{}\"\n]", "x".repeat(57))
        );
        let wide = format!("[\"{}\"]", "é".repeat(56));
        assert_eq!(format_json(&wide).unwrap(), wide, "characters, not bytes");
        assert_eq!(
            format_json("[1, [2]]").unwrap(),
            "[\n  1,\n  [2]\n]",
            "an array inside goes on its own line"
        );
        assert_eq!(
            format_json(r#"[{"a":1}]"#).unwrap(),
            "[\n  {\n    \"a\": 1\n  }\n]"
        );
        assert_eq!(format_json("[[], 1]").unwrap(), "[\n  [],\n  1\n]");
        for text in ["[1,]", "[1 2]", "[tru]", "[1", "[\"a]"] {
            assert_eq!(format_json(text), None, "{text:?}");
        }
    }

    #[test]
    fn deep_json_is_formatted_without_a_limit() {
        let depth = 5_000;
        let text = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        let formatted = format_json(&text).unwrap();
        assert!(formatted.starts_with("[\n  [\n    ["));
        assert!(formatted.ends_with("\n  ]\n]"));
        assert_eq!(formatted.matches("[]").count(), 1);
        assert_eq!(formatted.lines().count(), 2 * depth - 1);
    }

    #[test]
    fn a_value_opens_on_the_tab_of_its_kind() {
        let json = Look::of(&Value::Json(r#"{"a":1}"#.into()), "jsonb");
        assert_eq!((json.kind, json.view(None)), (Kind::Json, View::Json));
        assert_eq!(json.size, Some(7));

        let text_json = Look::of(&Value::Text(r#"  [1, 2]"#.into()), "text");
        assert_eq!(text_json.view(None), View::Json);

        let number = Look::of(&Value::Text("123".into()), "text");
        assert_eq!((number.kind, number.view(None)), (Kind::Plain, View::Text));
        assert_eq!(number.json, Err(Off::NotJson));

        let typed = Look::of(&Value::Text("123".into()), "JSON");
        assert_eq!(typed.view(None), View::Json, "a json column takes any JSON");

        let broken = Look::of(&Value::Text("{not json".into()), "text");
        assert_eq!((broken.kind, broken.json), (Kind::Plain, Err(Off::NotJson)));

        let binary = Look::of(&Value::Bytes(vec![0x89, b'P']), "bytea");
        assert_eq!((binary.kind, binary.view(None)), (Kind::Binary, View::Hex));
        assert_eq!(binary.size, Some(2));
        assert_eq!(binary.json, Err(Off::NotJson));

        let plain = Look::of(&Value::Int(42), "int8");
        assert_eq!(plain.view(None), View::Text);
        assert_eq!(plain.hex, Err(Off::NotBinary));
        assert_eq!(plain.size, Some(2));
    }

    #[test]
    fn a_picked_tab_holds_while_the_value_allows_it() {
        let json = Look::of(&Value::Json("[1]".into()), "json");
        assert_eq!(json.view(Some(View::Text)), View::Text);
        assert_eq!(json.view(Some(View::Hex)), View::Text, "not binary");
        let binary = Look::of(&Value::Bytes(vec![1]), "blob");
        assert_eq!(binary.view(Some(View::Text)), View::Text);
    }

    #[test]
    fn null_and_an_empty_text_differ() {
        let null = Look::of(&Value::Null, "jsonb");
        assert_eq!(null.size, None);
        assert_eq!(null.view(None), View::Text);
        assert!(!null.allows(View::Json) && !null.allows(View::Hex));
        assert_eq!(copied(&Value::Null, View::Text), None);

        let empty = Look::of(&Value::Text(String::new()), "text");
        assert_eq!(empty.size, Some(0));
        assert_eq!(
            copied(&Value::Text(String::new()), View::Text),
            Some(String::new())
        );
        assert_eq!(body(&Value::Text(String::new()), View::Text, 8).text, "");
    }

    #[test]
    fn json_over_a_megabyte_is_not_formatted() {
        let mut text = String::from("[");
        while text.len() <= JSON_FORMATTED {
            text.push_str("1234567890,");
        }
        text.push_str("0]");
        let look = Look::of(&Value::Json(text.clone()), "json");
        assert_eq!(look.kind, Kind::Json);
        assert_eq!(look.json, Err(Off::TooLarge(text.len())));
        assert_eq!(look.view(None), View::Text);
        assert_eq!(look.view(Some(View::Json)), View::Text);
    }

    #[test]
    fn hex_has_eight_or_sixteen_bytes_a_line() {
        let png = [
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x7E, 0x20, 0x7F,
        ];
        assert_eq!(
            hex_dump(&png, 8),
            "00000000  89 50 4E 47 0D 0A 1A 0A  .PNG....\n\
             00000008  00 00 00 0D 49 48 44 52  ....IHDR\n\
             00000010  7E 20 7F                 ~ ."
        );
        assert_eq!(
            hex_dump(&png, 16),
            "00000000  89 50 4E 47 0D 0A 1A 0A  00 00 00 0D 49 48 44 52  .PNG........IHDR\n\
             00000010  7E 20 7F                                          ~ ."
        );
        for per_line in [8, 16] {
            let dump = hex_dump(&png, per_line);
            let column = hex_text_column(per_line);
            assert!(dump.lines().all(|line| line.len() > column));
            assert_eq!(&dump[column..column + 4], ".PNG");
        }
        assert_eq!(hex_dump(&[], 8), "");
        assert_eq!(
            copied(&Value::Bytes(png[..4].to_vec()), View::Hex).unwrap(),
            "89504E47"
        );
        assert_eq!(
            copied(&Value::Bytes(png[..2].to_vec()), View::Text).unwrap(),
            "\\x8950",
            "Text of a binary value is as the grid writes it"
        );
    }

    #[test]
    fn a_large_value_shows_its_first_part_and_copies_all_of_it() {
        let line = "2026-12-05 09:00:01 INFO  worker-3 picked job 88120 (order.created) é\n";
        let mut text = String::new();
        while text.len() < 4 * 1024 * 1024 {
            text.push_str(line);
        }
        let value = Value::Text(text.clone());
        let shown = body(&value, View::Text, 8);
        assert!(shown.text.len() <= TEXT_SHOWN && shown.text.len() > TEXT_SHOWN - 4);
        assert!(text.starts_with(&shown.text));
        assert_eq!(shown.cut, Some(text.len()));
        assert_eq!(shown.count, text.matches('\n').count() + 1);
        assert_eq!(copied(&value, View::Text).unwrap(), text);

        let bytes = vec![0xAB; 100 * 1024];
        let shown = body(&Value::Bytes(bytes.clone()), View::Hex, 16);
        assert_eq!(shown.text.lines().count(), HEX_SHOWN / 16);
        assert_eq!((shown.count, shown.cut), (bytes.len(), Some(bytes.len())));
        assert_eq!(
            copied(&Value::Bytes(bytes), View::Hex).unwrap().len(),
            200 * 1024
        );

        let small = body(&Value::Text("a\nb".into()), View::Text, 8);
        assert_eq!(
            small,
            Body {
                text: "a\nb".into(),
                count: 2,
                cut: None
            }
        );
    }

    #[test]
    fn json_copies_formatted_and_counts_its_lines() {
        let value = Value::Json(r#"{"a":[1,2],"b":{"c":3}}"#.into());
        let shown = body(&value, View::Json, 8);
        assert_eq!(
            shown.text,
            "{\n  \"a\": [1, 2],\n  \"b\": {\n    \"c\": 3\n  }\n}"
        );
        assert_eq!(shown.count, 6);
        assert_eq!(copied(&value, View::Json).unwrap(), shown.text);
        assert_eq!(
            copied(&value, View::Text).unwrap(),
            r#"{"a":[1,2],"b":{"c":3}}"#
        );
    }

    fn column(name: &str, type_name: &str) -> Column {
        Column {
            name: name.into(),
            type_name: type_name.into(),
            nullable: None,
            origin: None,
        }
    }

    /// Values keep their kind as Export writes them to JSON; a `json` column holding text, as
    /// SQLite gives it, goes in as JSON unless it is not JSON.
    #[test]
    fn a_row_is_one_object_of_typed_values() {
        let columns = [
            column("id", "int8"),
            column("paid", "bool"),
            column("total", "numeric"),
            column("ratio", "float8"),
            column("note", "text"),
            column("payload", "jsonb"),
            column("meta", "json"),
            column("broken", "json"),
            column("avatar", "bytea"),
            column("tags", "_text"),
            column("id", "int4"),
            column("gone", "text"),
            column("at", "timestamptz"),
        ];
        let values = [
            Value::Int(10421),
            Value::Bool(true),
            Value::Decimal("120.50".into()),
            Value::Float64(f64::NAN),
            Value::Text("Gate \"4471\"\nSecond floor".into()),
            Value::Json(r#"{"a": [1, 2]}"#.into()),
            Value::Text(r#"{"from":"sqlite"}"#.into()),
            Value::Text("{not json".into()),
            Value::Bytes(vec![0x89, 0x50]),
            Value::Array(vec![Value::Text("a".into()), Value::Null]),
            Value::Int(7),
            Value::Null,
            Value::TimestampTz("2026-12-08 09:00:00+07".into()),
        ];
        assert_eq!(
            row_json(&columns, &values),
            concat!(
                r#"{"id":10421,"paid":true,"total":120.50,"ratio":"NaN","#,
                r#""note":"Gate \"4471\"\nSecond floor","payload":{"a": [1, 2]},"#,
                r#""meta":{"from":"sqlite"},"broken":"{not json","avatar":"\\x8950","#,
                r#""tags":["a",null],"id_2":7,"gone":null,"at":"2026-12-08 09:00:00+07"}"#
            )
        );
        assert_eq!(row_json(&[], &[]), "{}");
    }

    /// Below the depth, a non-empty object or array is `{…}` or `[…]`, short or not; an empty
    /// one stays; strings with brackets in what is folded change nothing.
    #[test]
    fn json_deeper_than_the_depth_is_folded() {
        let text = r#"{"a":{"b":{"c":1,"d":[1,2],"e":{},"f":[]},"g":[[1],[]]},"h":"{[x"}"#;
        assert_eq!(
            format_json_to(text, 2).unwrap(),
            "{\n  \"a\": {\n    \"b\": {…},\n    \"g\": […]\n  },\n  \"h\": \"{[x\"\n}"
        );
        assert_eq!(
            format_json_to(text, 3).unwrap(),
            "{\n  \"a\": {\n    \"b\": {\n      \"c\": 1,\n      \"d\": […],\n      \"e\": {},\n      \"f\": []\n    },\n    \"g\": [\n      […],\n      []\n    ]\n  },\n  \"h\": \"{[x\"\n}"
        );
        assert_eq!(format_json_to(text, 9), format_json(text));
        let folded = r#"[{"x":"]}{[","y":[{"z":"}"}]}]"#;
        assert_eq!(format_json_to(folded, 1).unwrap(), "[\n  {…}\n]");
        assert_eq!(format_json_to("[1, 2]", 0).unwrap(), "[…]");
        assert_eq!(format_json_to("{}", 0).unwrap(), "{}");
        for broken in [
            r#"{"a":{"b":{"c":}}}"#,
            r#"{"a":{"b":[1,}}"#,
            r#"{"a":{"b":{}}"#,
        ] {
            assert_eq!(format_json_to(broken, 1), None, "{broken:?}");
        }
        let depth = 5_000;
        let deep = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        assert_eq!(format_json_to(&deep, 2).unwrap(), "[\n  [\n    […]\n  ]\n]");
    }

    /// A row shows a JSON column and two levels inside it; Copy has every level.
    #[test]
    fn a_row_shows_its_json_to_the_depth_and_copies_all_of_it() {
        let columns = [column("id", "int4"), column("payload", "jsonb")];
        let values = [
            Value::Int(1),
            Value::Json(
                r#"{"customer":{"address":{"city":"Hanoi","geo":{"lat":21.03,"lng":105.85}},"tags":["vip"]}}"#
                    .into(),
            ),
        ];
        let json = row_json(&columns, &values);
        let shown = row_body(&json);
        assert_eq!(
            shown.text,
            r#"{
  "id": 1,
  "payload": {
    "customer": {
      "address": {
        "city": "Hanoi",
        "geo": {…}
      },
      "tags": ["vip"]
    }
  }
}"#
        );
        assert_eq!((shown.count, shown.cut), (12, None));
        let copied = row_copied(&json);
        assert_eq!(copied, format_json(&json).unwrap());
        assert!(copied.contains("\"lat\": 21.03"));

        let mut big = String::from("[");
        while big.len() <= JSON_FORMATTED {
            big.push_str("[1234567890],");
        }
        big.push_str("0]");
        let json = row_json(&[column("big", "json")], &[Value::Json(big.clone())]);
        let shown = row_body(&json);
        assert!(
            shown.text.starts_with("{\"big\":[[1234567890],"),
            "not formatted"
        );
        assert_eq!(shown.cut, Some(json.len()));
        assert_eq!(row_copied(&json), json);
    }

    #[test]
    fn a_row_opens_on_json_only() {
        let row = Look::row(42);
        assert_eq!((row.kind, row.size), (Kind::Row, Some(42)));
        assert!(row.allows(View::Json) && !row.allows(View::Text) && !row.allows(View::Hex));
        assert_eq!(row.text, Err(Off::Row));
        assert_eq!(row.view(None), View::Json);
        assert_eq!(row.view(Some(View::Text)), View::Json);
        assert_eq!(row.view(Some(View::Hex)), View::Json);
    }

    #[test]
    fn sizes_read_in_the_largest_unit() {
        assert_eq!(size_text(0), "0 B");
        assert_eq!(size_text(214), "214 B");
        assert_eq!(size_text(12_698), "12.4 KB");
        assert_eq!(size_text(256 * 1024), "256 KB");
        assert_eq!(size_text(4_404_019), "4.2 MB");
    }
}
