//! Values as the user types them, so that a copied one finds its document again.

use std::fmt::Write;

use bson::raw::RawElement;
use bson::spec::ElementType;
use bson::{RawArray, RawBson, RawBsonRef, RawDocument};
use data_encoding::BASE64;
use qd_core::{Value, value_text};

use super::{is_line_end, regex_end};
use crate::date::date_text;
use crate::value::{CUT_OFF, MOST_LEVELS, pointer_parts, read, uuid};

/// From this one on a double is written with an exponent, and is no whole number of 64 bits then.
const LONG_DOUBLE: f64 = 1e15;
/// The most bytes of an array that is edited on one line.
const ONE_LINE: usize = 80;

pub(crate) fn typed(value: &RawBson) -> String {
    let mut out = String::new();
    push(&mut out, value.as_raw_bson_ref(), 0);
    out
}

pub(crate) fn push_element(out: &mut String, element: &RawElement<'_>, level: usize) {
    if level > MOST_LEVELS {
        push_text(out, CUT_OFF);
        return;
    }
    read(element, |value| push(out, value, level));
}

/// A key a line, as a user edits an object; a short array of simple values stays on one line.
/// `level` is that of the element, whose first line is already begun.
pub(crate) fn push_laid(out: &mut String, element: &RawElement<'_>, level: usize) {
    let line = |out: &mut String, level: usize| {
        out.push('\n');
        out.extend(std::iter::repeat_n("  ", level));
    };
    match element.value() {
        Ok(RawBsonRef::Document(object)) if level <= MOST_LEVELS && !object.is_empty() => {
            out.push('{');
            for (at, element) in object.iter_elements().map_while(Result::ok).enumerate() {
                if at > 0 {
                    out.push(',');
                }
                line(out, level + 1);
                push_key(out, element.key().as_str());
                out.push_str(": ");
                push_laid(out, &element, level + 1);
            }
            line(out, level);
            out.push('}');
        }
        Ok(RawBsonRef::Array(items)) if level <= MOST_LEVELS && !fits_a_line(items) => {
            out.push('[');
            for (at, element) in items.iter_elements().map_while(Result::ok).enumerate() {
                if at > 0 {
                    out.push(',');
                }
                line(out, level + 1);
                push_laid(out, &element, level + 1);
            }
            line(out, level);
            out.push(']');
        }
        _ => push_element(out, element, level),
    }
}

fn fits_a_line(items: &RawArray) -> bool {
    let is_simple = |element: &RawElement<'_>| {
        let kind = element.element_type();
        !matches!(kind, ElementType::EmbeddedDocument | ElementType::Array)
    };
    if !items
        .iter_elements()
        .map_while(Result::ok)
        .all(|it| is_simple(&it))
    {
        return false;
    }
    let mut text = String::new();
    array(&mut text, items, 0);
    text.len() <= ONE_LINE
}

/// `{sku: 'S1', n: 2}`. `None` stands for the rest of a document that cannot be read.
pub(crate) fn push_entries<'a>(
    out: &mut String,
    entries: impl Iterator<Item = Option<RawElement<'a>>>,
    level: usize,
) {
    out.push('{');
    for (at, entry) in entries.enumerate() {
        if at > 0 {
            out.push_str(", ");
        }
        match entry {
            Some(element) => {
                push_key(out, element.key().as_str());
                out.push_str(": ");
                push_element(out, &element, level + 1);
            }
            None => out.push_str("/* the rest of this document cannot be read */"),
        }
    }
    out.push('}');
}

pub(crate) fn push_items<'a>(
    out: &mut String,
    items: impl Iterator<Item = RawElement<'a>>,
    level: usize,
) {
    out.push('[');
    for (at, item) in items.enumerate() {
        if at > 0 {
            out.push_str(", ");
        }
        push_element(out, &item, level + 1);
    }
    out.push(']');
}

fn object(out: &mut String, document: &RawDocument, level: usize) {
    push_entries(out, document.iter_elements().map(Result::ok), level);
}

fn array(out: &mut String, items: &RawArray, level: usize) {
    push_items(out, items.iter_elements().map_while(Result::ok), level);
}

fn push(out: &mut String, value: RawBsonRef<'_>, level: usize) {
    let _ = match value {
        RawBsonRef::Null => write!(out, "null"),
        RawBsonRef::Boolean(value) => write!(out, "{value}"),
        RawBsonRef::Int32(value) => write!(out, "{value}"),
        RawBsonRef::Int64(value) => write!(out, "NumberLong('{value}')"),
        RawBsonRef::Double(value) => return push_double(out, value),
        RawBsonRef::Decimal128(value) => write!(out, "NumberDecimal('{value}')"),
        RawBsonRef::String(text) => return push_text(out, text),
        RawBsonRef::DateTime(at) => return push_date(out, at.timestamp_millis()),
        RawBsonRef::Document(document) => return object(out, document, level),
        RawBsonRef::Array(items) => return array(out, items, level),
        RawBsonRef::ObjectId(id) => write!(out, "ObjectId('{}')", id.to_hex()),
        RawBsonRef::Binary(binary) => match uuid(binary.subtype, binary.bytes) {
            Some(uuid) => write!(out, "UUID('{uuid}')"),
            None => write!(
                out,
                "BinData({}, '{}')",
                u8::from(binary.subtype),
                BASE64.encode(binary.bytes)
            ),
        },
        RawBsonRef::RegularExpression(regex) => {
            return push_regex(out, regex.pattern.as_str(), regex.options.as_str());
        }
        RawBsonRef::Timestamp(at) => {
            write!(out, "Timestamp({{t: {}, i: {}}})", at.time, at.increment)
        }
        RawBsonRef::JavaScriptCode(code) => return push_call(out, "Code", code),
        RawBsonRef::JavaScriptCodeWithScope(code) => {
            push_call(out, "Code", code.code);
            out.pop();
            out.push_str(", ");
            object(out, code.scope, level);
            write!(out, ")")
        }
        RawBsonRef::Symbol(text) => return push_call(out, "BSONSymbol", text),
        // `mongosh` has no name for these two.
        RawBsonRef::Undefined => write!(out, "{{$undefined: true}}"),
        RawBsonRef::DbPointer(_) => match pointer_parts(value) {
            Some((name, id)) => {
                out.push_str("{$dbPointer: {$ref: ");
                push_text(out, &name);
                write!(out, ", $id: ObjectId('{id}')}}}}")
            }
            None => write!(out, "null"),
        },
        RawBsonRef::MinKey => write!(out, "MinKey()"),
        RawBsonRef::MaxKey => write!(out, "MaxKey()"),
    };
}

fn push_call(out: &mut String, name: &str, text: &str) {
    out.push_str(name);
    out.push('(');
    push_text(out, text);
    out.push(')');
}

fn push_double(out: &mut String, value: f64) {
    let cell = Value::Float64(value);
    let mut scratch = String::new();
    let text = value_text(&cell, &mut scratch);
    let whole = value.fract() == 0.0;
    let _ = if value == 0.0 && value.is_sign_negative() {
        write!(out, "-0")
    } else if whole && value.abs() < LONG_DOUBLE {
        write!(out, "Double({text})")
    } else if whole {
        write!(out, "{value:e}")
    } else {
        write!(out, "{text}")
    };
}

/// `mongosh` reads a year of more than four digits as a number only.
fn push_date(out: &mut String, millis: i64) {
    let text = date_text(millis);
    let _ = match text.starts_with(['+', '-']) {
        true => write!(out, "new Date({millis})"),
        false => write!(out, "ISODate('{text}')"),
    };
}

/// `/^an/i` when both `mongosh` and querydo read the same pattern from it.
fn push_regex(out: &mut String, pattern: &str, options: &str) {
    let between = format!("{pattern}/");
    let literal = !pattern.is_empty()
        && !pattern.starts_with('*')
        && !pattern.contains("(?")
        && regex_end(&between) == Some(pattern.len())
        && options.chars().all(|flag| "ims".contains(flag));
    if literal {
        let _ = write!(out, "/{pattern}/{options}");
        return;
    }
    push_call(out, "BSONRegExp", pattern);
    if !options.is_empty() {
        out.pop();
        out.push_str(", ");
        push_text(out, options);
        out.push(')');
    }
}

/// A key without quotes when it can do without.
pub(crate) fn push_key(out: &mut String, key: &str) {
    let bare = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '$');
    if key.chars().all(bare) && !key.is_empty() && !key.starts_with(|c: char| c.is_ascii_digit()) {
        out.push_str(key);
    } else {
        push_text(out, key);
    }
}

pub(crate) fn push_text(out: &mut String, text: &str) {
    out.push('\'');
    for c in text.chars() {
        let _ = match c {
            '\'' => write!(out, "\\'"),
            '\\' => write!(out, "\\\\"),
            '\n' => write!(out, "\\n"),
            '\r' => write!(out, "\\r"),
            '\t' => write!(out, "\\t"),
            c if c.is_control() || is_line_end(c) => write!(out, "\\u{:04x}", u32::from(c)),
            c => {
                out.push(c);
                Ok(())
            }
        };
    }
    out.push('\'');
}

#[cfg(test)]
mod tests {
    use bson::{RawDocumentBuf, rawdoc};

    use super::*;
    use crate::notation::value;

    #[test]
    fn every_kind_reads_back_as_the_same_value() {
        for (text, said) in [
            ("'paid'", "'paid'"),
            (
                r"'it\'s\n\\d\u0007\u2028é😀'",
                r"'it\'s\n\\d\u0007\u2028é😀'",
            ),
            ("5", "5"),
            ("-2147483649", "NumberLong('-2147483649')"),
            ("NumberLong(5)", "NumberLong('5')"),
            ("0.1", "0.1"),
            ("1e-7", "1e-07"),
            ("-0", "-0"),
            ("NaN", "NaN"),
            ("-Infinity", "-Infinity"),
            ("Double(21)", "Double(21)"),
            ("Double(-3000000000)", "Double(-3000000000)"),
            ("1e15", "1e15"),
            ("1.5e300", "1.5e300"),
            ("NumberDecimal('84.190')", "NumberDecimal('84.190')"),
            (
                "NumberDecimal('1E+6144')",
                "NumberDecimal('1.000000000000000000000000000000000E+6144')",
            ),
            ("ISODate('2026-12-24')", "ISODate('2026-12-24T00:00:00Z')"),
            ("new Date(-1)", "ISODate('1969-12-31T23:59:59.999Z')"),
            ("new Date(253402300800000)", "new Date(253402300800000)"),
            (
                "new Date(-9223372036854775808)",
                "new Date(-9223372036854775808)",
            ),
            (
                "ObjectId('650000000000000000007919')",
                "ObjectId('650000000000000000007919')",
            ),
            (
                "UUID('0123456789abcdef0123456789abcdef')",
                "UUID('01234567-89ab-cdef-0123-456789abcdef')",
            ),
            ("BinData(4, 'AAEC')", "BinData(4, 'AAEC')"),
            ("BinData(2, 'AAEC')", "BinData(2, 'AAEC')"),
            ("BinData(0, '')", "BinData(0, '')"),
            ("/^a\\/b[/]/ms", "/^a\\/b[/]/ms"),
            ("BSONRegExp('')", "BSONRegExp('')"),
            ("BSONRegExp('a/b')", "BSONRegExp('a/b')"),
            ("BSONRegExp('a\\\\')", "BSONRegExp('a\\\\')"),
            ("BSONRegExp('a[')", "BSONRegExp('a[')"),
            ("BSONRegExp('*a')", "BSONRegExp('*a')"),
            ("BSONRegExp('(?i)a', 'x')", "BSONRegExp('(?i)a', 'x')"),
            ("Timestamp(1, 2)", "Timestamp({t: 1, i: 2})"),
            ("Code('f(\"a\")')", "Code('f(\"a\")')"),
            ("Code('x', {b: [1]})", "Code('x', {b: [1]})"),
            ("BSONSymbol('s')", "BSONSymbol('s')"),
            ("MinKey", "MinKey()"),
            ("MaxKey()", "MaxKey()"),
            ("null", "null"),
            ("true", "true"),
            ("{$undefined: true}", "{$undefined: true}"),
            (
                "{$dbPointer: {$ref: 'shop.o', $id: ObjectId('650000000000000000007919')}}",
                "{$dbPointer: {$ref: 'shop.o', $id: ObjectId('650000000000000000007919')}}",
            ),
            ("{}", "{}"),
            ("[]", "[]"),
            (
                "{a_1: 1, $b: [1, {'c.d': 2}], '': 1, '2x': 1, 'é': 1}",
                "{a_1: 1, $b: [1, {'c.d': 2}], '': 1, '2x': 1, 'é': 1}",
            ),
        ] {
            let first = value(text).unwrap().to_bson();
            let written = typed(&first);
            assert_eq!(written, said, "{text}");
            let again = value(&written).unwrap().to_bson();
            // NaN is not equal to itself.
            assert_eq!(format!("{again:?}"), format!("{first:?}"), "{written}");
        }
    }

    #[test]
    fn any_text_reads_back_as_itself() {
        let letters: Vec<char> =
            "a'\"\\/[](){}^$.|?*+-, \n\r\t\0\u{7f}\u{85}\u{2028}\u{feff}é日😀x1n"
                .chars()
                .collect();
        let mut seed = 7_usize;
        for len in 0..2000 {
            let text: String = (0..len % 13)
                .map(|_| {
                    seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                    letters[(seed >> 33) % letters.len()]
                })
                .collect();
            let mut values = vec![RawBson::String(text.clone())];
            if let (Ok(pattern), Ok(options)) = (text.as_str().try_into(), "i".try_into()) {
                values.push(RawBson::RegularExpression(bson::Regex { pattern, options }));
            }
            for one in values {
                let written = typed(&one);
                let again = value(&written).unwrap_or_else(|it| panic!("{written}: {it}"));
                assert_eq!(again.to_bson(), one, "{written}");
                assert_eq!(written.lines().count(), 1, "{written:?}");
            }
        }
    }

    #[test]
    fn a_value_nested_without_end_is_cut_off() {
        let mut inner = rawdoc! {};
        for _ in 0..1000 {
            let mut outer = RawDocumentBuf::new();
            outer.append(bson::cstr!("a"), inner);
            inner = outer;
        }
        let text = typed(&RawBson::Document(inner));
        assert!(text.contains(CUT_OFF));
        assert!(text.ends_with(&"}".repeat(MOST_LEVELS)));
    }
}
