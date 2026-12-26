//! One BSON value as a cell of the grid. What has no cell type of its own is written as `mongosh`
//! writes it; an object or an array is one line of JSON.

use std::fmt::Write;

use bson::raw::RawElement;
use bson::spec::{BinarySubtype, ElementType};
use bson::{RawArray, RawBsonRef, RawDocument};
use data_encoding::HEXLOWER;
use qd_core::{OtherValue, Value, value_text};

use crate::date::date_text;

/// MongoDB takes 100 levels. Deeper ones are cut off, so that no answer can use up the stack.
pub(crate) const MOST_LEVELS: usize = 200;
pub(crate) const CUT_OFF: &str = "…";

/// The kind of a value by the server's own name (`$type`), with `uuid` apart from the rest of
/// `binData`.
pub(crate) fn kind(element: &RawElement<'_>) -> &'static str {
    match element.element_type() {
        ElementType::Double => "double",
        ElementType::String => "string",
        ElementType::EmbeddedDocument => "object",
        ElementType::Array => "array",
        ElementType::Binary => match element.value() {
            Ok(RawBsonRef::Binary(binary)) if uuid(binary.subtype, binary.bytes).is_some() => {
                "uuid"
            }
            _ => "binData",
        },
        ElementType::Undefined => "undefined",
        ElementType::ObjectId => "objectId",
        ElementType::Boolean => "bool",
        ElementType::DateTime => "date",
        ElementType::Null => "null",
        ElementType::RegularExpression => "regex",
        ElementType::DbPointer => "dbPointer",
        ElementType::JavaScriptCode => "javascript",
        ElementType::Symbol => "symbol",
        ElementType::JavaScriptCodeWithScope => "javascriptWithScope",
        ElementType::Int32 => "int",
        ElementType::Timestamp => "timestamp",
        ElementType::Int64 => "long",
        ElementType::Decimal128 => "decimal",
        ElementType::MinKey => "minKey",
        ElementType::MaxKey => "maxKey",
    }
}

pub(crate) fn cell(element: &RawElement<'_>) -> Value {
    read(element, |value| cell_of(value, 0))
}

/// Text with bytes that are not UTF-8, which the server takes and keeps, gets `�` for them.
pub(crate) fn read<T>(element: &RawElement<'_>, with: impl FnOnce(RawBsonRef<'_>) -> T) -> T {
    if let Ok(value) = element.value() {
        return with(value);
    }
    match element.value_utf8_lossy() {
        Ok(value) => with(value.as_raw_bson_ref()),
        Err(_) => with(RawBsonRef::String("�")),
    }
}

fn cell_of(value: RawBsonRef<'_>, level: usize) -> Value {
    match value {
        RawBsonRef::Null => Value::Null,
        RawBsonRef::Boolean(value) => Value::Bool(value),
        RawBsonRef::Int32(value) => Value::Int(value.into()),
        RawBsonRef::Int64(value) => Value::Int(value),
        RawBsonRef::Double(value) => Value::Float64(value),
        RawBsonRef::Decimal128(value) => Value::Decimal(value.to_string()),
        RawBsonRef::String(text) => Value::Text(text.to_owned()),
        RawBsonRef::DateTime(at) => Value::TimestampTz(date_text(at.timestamp_millis())),
        RawBsonRef::Document(document) => Value::Json(line(|out| object(out, document, level))),
        RawBsonRef::Array(items) => Value::Json(line(|out| array(out, items, level))),
        RawBsonRef::ObjectId(id) => other("ObjectId", id.to_hex()),
        RawBsonRef::Binary(binary) => match binary.subtype {
            _ if uuid(binary.subtype, binary.bytes).is_some() => {
                Value::Uuid(uuid(binary.subtype, binary.bytes).unwrap_or_default())
            }
            BinarySubtype::Generic => Value::Bytes(binary.bytes.to_vec()),
            subtype => other(
                "binData",
                format!(
                    "{} (subtype {})",
                    HEXLOWER.encode(binary.bytes),
                    u8::from(subtype)
                ),
            ),
        },
        RawBsonRef::RegularExpression(regex) => other(
            "regex",
            format!("/{}/{}", regex.pattern.as_str(), regex.options.as_str()),
        ),
        RawBsonRef::Timestamp(at) => other(
            "timestamp",
            format!("Timestamp({{ t: {}, i: {} }})", at.time, at.increment),
        ),
        RawBsonRef::JavaScriptCode(code) => other("javascript", format!("Code({})", quoted(code))),
        RawBsonRef::JavaScriptCodeWithScope(code) => other(
            "javascriptWithScope",
            format!(
                "Code({}, {})",
                quoted(code.code),
                line(|out| object(out, code.scope, level))
            ),
        ),
        RawBsonRef::Symbol(text) => other("symbol", format!("BSONSymbol({})", quoted(text))),
        RawBsonRef::Undefined => other("undefined", "undefined".to_owned()),
        RawBsonRef::DbPointer(_) => other("dbPointer", pointer(value)),
        RawBsonRef::MinKey => other("minKey", "MinKey()".to_owned()),
        RawBsonRef::MaxKey => other("maxKey", "MaxKey()".to_owned()),
    }
}

fn other(type_name: &str, text: String) -> Value {
    Value::Other(Box::new(OtherValue {
        type_name: type_name.to_owned(),
        text,
    }))
}

fn pointer(value: RawBsonRef<'_>) -> String {
    match pointer_parts(value) {
        Some((name, id)) => format!("DBPointer({}, ObjectId({}))", quoted(&name), quoted(&id)),
        None => "DBPointer()".to_owned(),
    }
}

/// The collection and the id. The parts of this old type are private to the crate `bson`, which
/// writes them as `DbPointer(shop.orders, 6500…)`.
pub(crate) fn pointer_parts(value: RawBsonRef<'_>) -> Option<(String, String)> {
    let text = bson::Bson::try_from(value).ok()?.to_string();
    let parts = text.strip_prefix("DbPointer(")?.strip_suffix(')')?;
    let (name, id) = parts.rsplit_once(", ")?;
    Some((name.to_owned(), id.to_owned()))
}

pub(crate) fn uuid(subtype: BinarySubtype, bytes: &[u8]) -> Option<String> {
    if subtype != BinarySubtype::Uuid || bytes.len() != 16 {
        return None;
    }
    let hex = HEXLOWER.encode(bytes);
    let parts = [
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..],
    ];
    Some(parts.join("-"))
}

fn line(write: impl FnOnce(&mut String)) -> String {
    let mut out = String::new();
    write(&mut out);
    out
}

fn object(out: &mut String, document: &RawDocument, level: usize) {
    out.push('{');
    for (at, element) in document.iter_elements().enumerate() {
        if at > 0 {
            out.push(',');
        }
        entry(out, element.ok().as_ref(), level);
    }
    out.push('}');
}

/// `"key":value`. `None` stands for the rest of a document that cannot be read.
pub(crate) fn entry(out: &mut String, element: Option<&RawElement<'_>>, level: usize) {
    match element {
        Some(element) => {
            push_quoted(out, element.key().as_str());
            out.push(':');
            json(out, element, level + 1);
        }
        None => out.push_str(UNREADABLE),
    }
}

/// The names of keys are UTF-8 for every driver, and a server may hold others all the same. Such
/// a key ends what can be read of its document.
pub(crate) const UNREADABLE: &str = r#""…":"the rest of this document cannot be read""#;

fn array(out: &mut String, items: &RawArray, level: usize) {
    out.push('[');
    for (at, item) in items.iter_elements().flatten().enumerate() {
        if at > 0 {
            out.push(',');
        }
        json(out, &item, level + 1);
    }
    out.push(']');
}

/// Numbers, `true`, `false`, `null`, objects and arrays as JSON has them; everything else as the
/// text of its cell, in quotes.
pub(crate) fn json(out: &mut String, element: &RawElement<'_>, level: usize) {
    if level > MOST_LEVELS {
        push_quoted(out, CUT_OFF);
        return;
    }
    read(element, |value| match value {
        RawBsonRef::Document(document) => object(out, document, level),
        RawBsonRef::Array(items) => array(out, items, level),
        RawBsonRef::Null => out.push_str("null"),
        RawBsonRef::String(text) => push_quoted(out, text),
        value => {
            let bare = match value {
                RawBsonRef::Int32(_) | RawBsonRef::Int64(_) | RawBsonRef::Boolean(_) => true,
                RawBsonRef::Double(value) => value.is_finite(),
                _ => false,
            };
            let cell = cell_of(value, level);
            let mut scratch = String::new();
            let text = value_text(&cell, &mut scratch);
            if bare {
                out.push_str(text);
            } else {
                push_quoted(out, text);
            }
        }
    });
}

fn quoted(text: &str) -> String {
    line(|out| push_quoted(out, text))
}

pub(crate) fn push_quoted(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < ' ' => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use bson::oid::ObjectId;
    use bson::{Binary, Bson, DateTime, RawDocumentBuf, Timestamp, doc, rawdoc};

    use super::*;

    fn of(value: impl Into<Bson>) -> (&'static str, String) {
        let document = RawDocumentBuf::try_from(&doc! { "v": value.into() }).unwrap();
        let element = document.iter_elements().next().unwrap().unwrap();
        let mut scratch = String::new();
        let text = value_text(&cell(&element), &mut scratch).to_owned();
        (kind(&element), text)
    }

    #[test]
    fn every_kind_has_a_name_and_a_cell() {
        let id = ObjectId::parse_str("650000000000000000007919").unwrap();
        let binary = |subtype: u8, bytes: &[u8]| {
            Bson::Binary(Binary {
                subtype: subtype.into(),
                bytes: bytes.to_vec(),
            })
        };
        let regex = Bson::RegularExpression(bson::Regex {
            pattern: "^an/x".try_into().unwrap(),
            options: "i".try_into().unwrap(),
        });
        let scoped = Bson::JavaScriptCodeWithScope(bson::JavaScriptCodeWithScope {
            code: "x".into(),
            scope: doc! { "x": 1 },
        });
        for (value, name, text) in [
            (Bson::Null, "null", "NULL"),
            (true.into(), "bool", "true"),
            (7_i32.into(), "int", "7"),
            (9_007_199_254_740_993_i64.into(), "long", "9007199254740993"),
            (0.1.into(), "double", "0.1"),
            ((-0.0).into(), "double", "-0"),
            (f64::NAN.into(), "double", "NaN"),
            (
                Bson::Decimal128("12.3400".parse().unwrap()),
                "decimal",
                "12.3400",
            ),
            ("Ann".into(), "string", "Ann"),
            (id.into(), "objectId", "650000000000000000007919"),
            (
                DateTime::from_millis(1_798_074_123_004).into(),
                "date",
                "2026-12-24T01:02:03.004Z",
            ),
            (binary(0, b"\x01\xff"), "binData", "\\x01ff"),
            (binary(3, b"\x01\xff"), "binData", "01ff (subtype 3)"),
            (binary(4, b"\x01\xff"), "binData", "01ff (subtype 4)"),
            (binary(0x80, b"a"), "binData", "61 (subtype 128)"),
            (
                binary(
                    4,
                    b"\x12\x34\x56\x78\x9a\xbc\x4d\xef\x81\x23\x45\x67\x89\xab\xcd\xef",
                ),
                "uuid",
                "12345678-9abc-4def-8123-456789abcdef",
            ),
            (doc! {}.into(), "object", "{}"),
            (Bson::Array(Vec::new()), "array", "[]"),
            (regex, "regex", "/^an/x/i"),
            (
                Bson::Timestamp(Timestamp {
                    time: 1,
                    increment: 2,
                }),
                "timestamp",
                "Timestamp({ t: 1, i: 2 })",
            ),
            (Bson::MinKey, "minKey", "MinKey()"),
            (Bson::MaxKey, "maxKey", "MaxKey()"),
            (Bson::Undefined, "undefined", "undefined"),
            (Bson::Symbol("s".into()), "symbol", r#"BSONSymbol("s")"#),
            (
                Bson::JavaScriptCode("f(\"a\")".into()),
                "javascript",
                r#"Code("f(\"a\")")"#,
            ),
            (scoped, "javascriptWithScope", r#"Code("x", {"x":1})"#),
        ] {
            assert_eq!(of(value.clone()), (name, text.to_owned()), "{value:?}");
        }
    }

    #[test]
    fn an_object_is_one_line_with_the_text_of_its_cells() {
        let value = doc! {
            "sku": "SKU-1\n\"x\"", "price": Bson::Decimal128("476.14".parse().unwrap()),
            "n": [1, 2.5, 1e300, f64::INFINITY, Bson::Null, [true]],
            "at": DateTime::from_millis(0), "u": { "": "\u{1}" },
        };
        assert_eq!(
            of(value).1,
            r#"{"sku":"SKU-1\n\"x\"","price":"476.14","n":[1,2.5,1e+300,"Infinity",null,[true]],"at":"1970-01-01T00:00:00Z","u":{"":"\u0001"}}"#
        );
    }

    #[test]
    fn a_pointer_of_old_databases_shows_its_parts() {
        let mut bytes = rawdoc! { "v": "shop.o" }.into_bytes();
        bytes.truncate(bytes.len() - 1);
        bytes.extend_from_slice(&[7; 12]);
        bytes.push(0);
        bytes[4] = 0x0c;
        bytes[0] = bytes.len() as u8;
        let document = RawDocument::from_bytes(&bytes).unwrap();
        let element = document.iter_elements().next().unwrap().unwrap();
        assert_eq!(kind(&element), "dbPointer");
        assert_eq!(
            value_text(&cell(&element), &mut String::new()),
            r#"DBPointer("shop.o", ObjectId("070707070707070707070707"))"#
        );
    }

    #[test]
    fn text_that_is_not_utf_8_shows_where_it_breaks() {
        let mut bytes = rawdoc! { "v": "a1b", "o": { "x": "a2b" } }.into_bytes();
        for digit in *b"12" {
            let at = bytes.iter().position(|byte| *byte == digit).unwrap();
            bytes[at] = 0xff;
        }
        let document = RawDocument::from_bytes(&bytes).unwrap();
        let cells: Vec<_> = document
            .iter_elements()
            .flatten()
            .map(|e| cell(&e))
            .collect();
        assert_eq!(
            cells,
            [
                Value::Text("a�b".into()),
                Value::Json(r#"{"x":"a�b"}"#.into())
            ]
        );
    }

    #[test]
    fn a_key_that_is_not_utf_8_does_not_go_unsaid() {
        let mut bytes = rawdoc! { "v": { "a": 1, "k9": 2, "c": 3 } }.into_bytes();
        let at = bytes.iter().position(|byte| *byte == b'9').unwrap();
        bytes[at] = 0xff;
        let document = RawDocument::from_bytes(&bytes).unwrap();
        let element = document.iter_elements().next().unwrap().unwrap();
        assert_eq!(
            cell(&element),
            Value::Json(r#"{"a":1,"…":"the rest of this document cannot be read"}"#.into())
        );
    }

    #[test]
    fn a_document_nested_without_end_is_cut_off() {
        let mut inner = rawdoc! {};
        for _ in 0..50_000 {
            let mut outer = RawDocumentBuf::new();
            outer.append(bson::cstr!("a"), inner);
            inner = outer;
            if inner.as_bytes().len() > 20_000 {
                break;
            }
        }
        let document = rawdoc! { "v": inner };
        let element = document.iter_elements().next().unwrap().unwrap();
        let Value::Json(text) = cell(&element) else {
            panic!("no JSON");
        };
        assert!(text.contains(CUT_OFF));
        assert!(text.ends_with(&"}".repeat(MOST_LEVELS)));
    }
}
