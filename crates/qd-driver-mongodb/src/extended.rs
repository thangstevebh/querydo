//! Documents as `mongoexport` writes them, byte for byte: Extended JSON in its relaxed form, which
//! `mongoimport` reads back.

use std::fmt::Write;

use bson::raw::RawElement;
use bson::{RawBsonRef, RawDocument};
use data_encoding::BASE64;
use qd_core::JsonForm;

use crate::date::date_text;
use crate::value::{CUT_OFF, MOST_LEVELS, UNREADABLE, pointer_parts, read};

/// 9999-12-31T23:59:59.999Z, the last date written as text.
const LAST_DATE: i64 = 253_402_300_799_999;

pub(crate) fn extended_json(document: &[u8], form: JsonForm, out: &mut String) {
    let mut writer = Writer {
        out,
        indented: form == JsonForm::Indented,
    };
    match RawDocument::from_bytes(document) {
        Ok(document) => writer.object(document, 0),
        Err(_) => {
            let _ = write!(writer.out, "{{{UNREADABLE}}}");
        }
    }
}

struct Writer<'o> {
    out: &'o mut String,
    /// An object or array of the document on lines of its own; what stands for one value is one
    /// line all the same.
    indented: bool,
}

impl Writer<'_> {
    fn object(&mut self, document: &RawDocument, level: usize) {
        self.out.push('{');
        let mut empty = true;
        for element in document.iter_elements() {
            self.next(&mut empty, level);
            match element {
                Ok(element) => {
                    push_json(self.out, element.key().as_str());
                    self.out.push(':');
                    if self.indented {
                        self.out.push(' ');
                    }
                    self.value(&element, level + 1);
                }
                Err(_) => self.out.push_str(UNREADABLE),
            }
        }
        self.end(empty, level);
        self.out.push('}');
    }

    fn next(&mut self, empty: &mut bool, level: usize) {
        if !std::mem::replace(empty, false) {
            self.out.push(',');
        }
        self.line(level + 1);
    }

    fn end(&mut self, empty: bool, level: usize) {
        if !empty {
            self.line(level);
        }
    }

    fn line(&mut self, level: usize) {
        if self.indented {
            self.out.push('\n');
            self.out.extend(std::iter::repeat_n("  ", level));
        }
    }

    fn value(&mut self, element: &RawElement<'_>, level: usize) {
        if level > MOST_LEVELS {
            push_json(self.out, CUT_OFF);
            return;
        }
        read(element, |value| self.push(value, level));
    }

    fn push(&mut self, value: RawBsonRef<'_>, level: usize) {
        let out = &mut *self.out;
        let _ = match value {
            RawBsonRef::Null => write!(out, "null"),
            RawBsonRef::Boolean(value) => write!(out, "{value}"),
            RawBsonRef::Int32(value) => write!(out, "{value}"),
            RawBsonRef::Int64(value) => write!(out, "{value}"),
            RawBsonRef::Double(value) if value.is_finite() => return push_double(out, value),
            RawBsonRef::Double(value) => {
                let name = match value {
                    f64::INFINITY => "Infinity",
                    f64::NEG_INFINITY => "-Infinity",
                    _ => "NaN",
                };
                write!(out, r#"{{"$numberDouble":"{name}"}}"#)
            }
            RawBsonRef::Decimal128(value) => write!(out, r#"{{"$numberDecimal":"{value}"}}"#),
            RawBsonRef::String(text) => return push_json(out, text),
            RawBsonRef::DateTime(at) => return push_date(out, at.timestamp_millis()),
            RawBsonRef::Document(document) => return self.object(document, level),
            RawBsonRef::Array(items) => {
                self.out.push('[');
                let mut empty = true;
                for item in items.iter_elements().flatten() {
                    self.next(&mut empty, level);
                    self.value(&item, level + 1);
                }
                self.end(empty, level);
                self.out.push(']');
                return;
            }
            RawBsonRef::ObjectId(id) => write!(out, r#"{{"$oid":"{}"}}"#, id.to_hex()),
            RawBsonRef::Binary(binary) => write!(
                out,
                r#"{{"$binary":{{"base64":"{}","subType":"{:02x}"}}}}"#,
                BASE64.encode(binary.bytes),
                u8::from(binary.subtype)
            ),
            RawBsonRef::RegularExpression(regex) => {
                out.push_str(r#"{"$regularExpression":{"pattern":"#);
                push_json(out, regex.pattern.as_str());
                out.push_str(r#","options":"#);
                push_json(out, regex.options.as_str());
                write!(out, "}}}}")
            }
            RawBsonRef::Timestamp(at) => write!(
                out,
                r#"{{"$timestamp":{{"t":{},"i":{}}}}}"#,
                at.time, at.increment
            ),
            RawBsonRef::JavaScriptCode(code) => {
                out.push_str(r#"{"$code":"#);
                push_json(out, code);
                write!(out, "}}")
            }
            RawBsonRef::JavaScriptCodeWithScope(code) => {
                out.push_str(r#"{"$code":"#);
                push_json(out, code.code);
                out.push_str(r#","$scope":"#);
                let mut scope = Writer {
                    out,
                    indented: false,
                };
                scope.object(code.scope, level);
                write!(out, "}}")
            }
            RawBsonRef::Symbol(text) => {
                out.push_str(r#"{"$symbol":"#);
                push_json(out, text);
                write!(out, "}}")
            }
            RawBsonRef::Undefined => write!(out, r#"{{"$undefined":true}}"#),
            RawBsonRef::DbPointer(_) => {
                let (name, id) = pointer_parts(value).unwrap_or_default();
                out.push_str(r#"{"$dbPointer":{"$ref":"#);
                push_json(out, &name);
                write!(out, r#","$id":{{"$oid":"{id}"}}}}}}"#)
            }
            RawBsonRef::MinKey => write!(out, r#"{{"$minKey":1}}"#),
            RawBsonRef::MaxKey => write!(out, r#"{{"$maxKey":1}}"#),
        };
    }
}

/// The shortest digits that read back as the same number, with an exponent from 1E+06 up and from
/// 1E-05 down. A whole number gets `.0`, which keeps it a double.
fn push_double(out: &mut String, value: f64) {
    let scientific = format!("{value:e}");
    let (digits, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or_default();
    let _ = if (-4..6).contains(&exponent) {
        let fraction = if value.fract() == 0.0 { ".0" } else { "" };
        write!(out, "{value}{fraction}")
    } else {
        write!(out, "{digits}E{exponent:+03}")
    };
}

/// Text from 1970 to the year 9999, and milliseconds outside, as the format has it.
fn push_date(out: &mut String, millis: i64) {
    let _ = if (0..=LAST_DATE).contains(&millis) {
        let text = date_text(millis);
        match text.strip_suffix('Z').filter(|text| text.contains('.')) {
            Some(text) => write!(out, r#"{{"$date":"{}Z"}}"#, text.trim_end_matches('0')),
            None => write!(out, r#"{{"$date":"{text}"}}"#),
        }
    } else {
        write!(out, r#"{{"$date":{{"$numberLong":"{millis}"}}}}"#)
    };
}

fn push_json(out: &mut String, text: &str) {
    out.push('"');
    let mut from = 0;
    for (at, c) in text.char_indices() {
        let short = match c {
            '"' => "\\\"",
            '\\' => "\\\\",
            '\n' => "\\n",
            '\r' => "\\r",
            '\t' => "\\t",
            '\u{8}' => "\\b",
            '\u{c}' => "\\f",
            '\0'..='\u{1f}' | '\u{2028}' | '\u{2029}' => "",
            _ => continue,
        };
        out.push_str(&text[from..at]);
        from = at + c.len_utf8();
        match short {
            "" => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            short => out.push_str(short),
        }
    }
    out.push_str(&text[from..]);
    out.push('"');
}

#[cfg(test)]
mod tests {
    use bson::oid::ObjectId;
    use bson::{Binary, Bson, DateTime, Document, RawDocumentBuf, Timestamp, doc, rawdoc};

    use super::*;

    fn written(document: &Document, form: JsonForm) -> String {
        let document = RawDocumentBuf::try_from(document).unwrap();
        let mut out = String::new();
        extended_json(document.as_bytes(), form, &mut out);
        out
    }

    fn of(value: impl Into<Bson>) -> String {
        let text = written(&doc! { "v": value.into() }, JsonForm::Line);
        let inner = text
            .strip_prefix(r#"{"v":"#)
            .and_then(|it| it.strip_suffix('}'));
        inner.unwrap().to_owned()
    }

    /// Each answer is what `mongoexport` 100.20.1 wrote for the same value.
    #[test]
    fn numbers_and_dates_are_written_as_mongoexport_does() {
        for (value, text) in [
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (21.0, "21.0"),
            (999_999.0, "999999.0"),
            (1e6, "1E+06"),
            (123_456.5, "123456.5"),
            (1_234_567.5, "1.2345675E+06"),
            (0.0001, "0.0001"),
            (0.000_123_45, "0.00012345"),
            (0.00001, "1E-05"),
            (5e-324, "5E-324"),
            (f64::MAX, "1.7976931348623157E+308"),
            (123_456_789_012.0, "1.23456789012E+11"),
            (f64::NAN, r#"{"$numberDouble":"NaN"}"#),
            (f64::INFINITY, r#"{"$numberDouble":"Infinity"}"#),
            (f64::NEG_INFINITY, r#"{"$numberDouble":"-Infinity"}"#),
        ] {
            assert_eq!(of(value), text);
        }
        assert_eq!(of(5_i64), "5");
        assert_eq!(of(i64::MAX), "9223372036854775807");
        for (millis, text) in [
            (0, r#"{"$date":"1970-01-01T00:00:00Z"}"#),
            (100, r#"{"$date":"1970-01-01T00:00:00.1Z"}"#),
            (120, r#"{"$date":"1970-01-01T00:00:00.12Z"}"#),
            (1_798_074_123_004, r#"{"$date":"2026-12-24T01:02:03.004Z"}"#),
            (LAST_DATE, r#"{"$date":"9999-12-31T23:59:59.999Z"}"#),
            (
                LAST_DATE + 1,
                r#"{"$date":{"$numberLong":"253402300800000"}}"#,
            ),
            (-1, r#"{"$date":{"$numberLong":"-1"}}"#),
        ] {
            assert_eq!(of(DateTime::from_millis(millis)), text);
        }
    }

    #[test]
    fn every_other_kind_is_written_as_mongoexport_does() {
        let id = ObjectId::parse_str("650000000000000000007919").unwrap();
        let binary = Bson::Binary(Binary {
            subtype: 0x80.into(),
            bytes: b"a".to_vec(),
        });
        let regex = Bson::RegularExpression(bson::Regex {
            pattern: "a/\"b".try_into().unwrap(),
            options: "ix".try_into().unwrap(),
        });
        let scoped = Bson::JavaScriptCodeWithScope(bson::JavaScriptCodeWithScope {
            code: "f(\"a\")".into(),
            scope: doc! { "x": 1, "y": { "z": 3_i64 } },
        });
        for (value, text) in [
            (Bson::Null, "null"),
            (true.into(), "true"),
            (
                "a\"b\\c/d\n\r\t\u{8}\u{c}\u{1}\u{2028}é<".into(),
                r#""a\"b\\c/d\n\r\t\b\f\u0001\u2028é<""#,
            ),
            (id.into(), r#"{"$oid":"650000000000000000007919"}"#),
            (
                Bson::Decimal128("12.3400".parse().unwrap()),
                r#"{"$numberDecimal":"12.3400"}"#,
            ),
            (binary, r#"{"$binary":{"base64":"YQ==","subType":"80"}}"#),
            (
                regex,
                r#"{"$regularExpression":{"pattern":"a/\"b","options":"ix"}}"#,
            ),
            (
                Bson::Timestamp(Timestamp {
                    time: 1,
                    increment: 2,
                }),
                r#"{"$timestamp":{"t":1,"i":2}}"#,
            ),
            (Bson::Symbol("x".into()), r#"{"$symbol":"x"}"#),
            (Bson::JavaScriptCode("f".into()), r#"{"$code":"f"}"#),
            (
                scoped,
                r#"{"$code":"f(\"a\")","$scope":{"x":1,"y":{"z":3}}}"#,
            ),
            (Bson::Undefined, r#"{"$undefined":true}"#),
            (Bson::MinKey, r#"{"$minKey":1}"#),
            (Bson::MaxKey, r#"{"$maxKey":1}"#),
            (
                Bson::Array(vec![
                    Bson::Array(Vec::new()),
                    doc! {}.into(),
                    doc! { "": 1 }.into(),
                ]),
                r#"[[],{},{"":1}]"#,
            ),
        ] {
            assert_eq!(of(value), text);
        }
    }

    #[test]
    fn the_indented_form_keeps_one_value_on_one_line() {
        let id = ObjectId::parse_str("650000000000000000007919").unwrap();
        let document = doc! {
            "_id": id, "items": [{ "n": 1 }, []], "address": {}, "at": DateTime::from_millis(0),
        };
        assert_eq!(
            written(&document, JsonForm::Indented),
            r#"{
  "_id": {"$oid":"650000000000000000007919"},
  "items": [
    {
      "n": 1
    },
    []
  ],
  "address": {},
  "at": {"$date":"1970-01-01T00:00:00Z"}
}"#
        );
        assert_eq!(written(&doc! {}, JsonForm::Indented), "{}");
    }

    #[test]
    fn a_document_that_breaks_off_says_so() {
        let mut bytes = rawdoc! { "a": 1, "k9": 2 }.into_bytes();
        let at = bytes.iter().position(|byte| *byte == b'9').unwrap();
        bytes[at] = 0xff;
        let mut out = String::new();
        extended_json(&bytes, JsonForm::Line, &mut out);
        assert_eq!(
            out,
            r#"{"a":1,"…":"the rest of this document cannot be read"}"#
        );
        out.clear();
        extended_json(b"\x01", JsonForm::Line, &mut out);
        assert_eq!(out, r#"{"…":"the rest of this document cannot be read"}"#);
    }
}
