//! The values that have a name: `ObjectId('…')` of `mongosh`, and `{$oid: '…'}` of Extended JSON.

use std::ops::Range;

use bson::raw::{CString, RawJavaScriptCodeWithScope};
use bson::spec::BinarySubtype;
use bson::{Binary, DateTime, RawBson, RawDocumentBuf, Regex, Timestamp};
use data_encoding::{BASE64, HEXLOWER_PERMISSIVE};

use super::{Entry, Node, Read, Tree, document, is_number, problem};
use crate::date::read_date;
use crate::stages;

const KNOWN: [&str; 25] = [
    "BSONRegExp",
    "BSONSymbol",
    "BinData",
    "Binary.createFromBase64",
    "Code",
    "Date",
    "Decimal128",
    "Double",
    "HexData",
    "ISODate",
    "Int32",
    "Long",
    "MaxKey",
    "MinKey",
    "NumberDecimal",
    "NumberInt",
    "NumberLong",
    "ObjectId",
    "RegExp",
    "Timestamp",
    "UUID",
    "Binary.createFromHexString",
    "Decimal128.fromString",
    "Long.fromString",
    "ObjectId.createFromHexString",
];

const NOT_AN_ID: &str = "an ObjectId is 24 digits, 0–9 and a–f";
const NOT_A_DATE: &str = "this is not a date; write one such as 2026-12-23 or 2026-12-23T10:30:00Z";
const NOT_A_UUID: &str = "a UUID is 32 digits, 0–9 and a–f, in groups of 8, 4, 4, 4 and 12";
const NOT_AN_INT: &str = "this is not a whole number of 32 bits";
const NOT_A_LONG: &str = "this is not a whole number of 64 bits";
const NOT_A_DECIMAL: &str = "this is not a decimal number of up to 34 digits";
const NOT_A_DOUBLE: &str = "this is not a number";
const NOT_BASE64: &str = "this is not Base64";
const NOT_A_SUBTYPE: &str = "a kind of binary data is a number from 0 to 255";
const NOT_A_TIMESTAMP: &str = "a Timestamp is two whole numbers, such as Timestamp({t: 1, i: 2})";
const NOT_TEXT: &str = "text in quotes belongs here";

pub(crate) fn known(name: &str) -> bool {
    KNOWN.contains(&name)
}

pub(super) fn near(name: &str) -> Option<&'static str> {
    stages::near(name, &KNOWN)
}

/// `new Name(args)`, already read.
pub(super) struct Call<'a> {
    pub text: &'a str,
    pub name: &'a str,
    pub new: bool,
    pub at: Range<usize>,
    pub args: &'a [Node],
}

impl Call<'_> {
    pub fn made(&self) -> Read<RawBson> {
        let made = match self.name {
            "ObjectId" | "ObjectId.createFromHexString" => {
                let id = self.one("the 24 digits of the id")?;
                RawBson::ObjectId(of_text(id, NOT_AN_ID, object_id)?)
            }
            "ISODate" => {
                let date = self.one("the date, for example ISODate(\"2026-12-23\")")?;
                of_text(date, NOT_A_DATE, date_value)?
            }
            "Date" => self.date()?,
            "NumberInt" | "Int32" => {
                let node = self.one("the number")?;
                let number = whole(node).and_then(|number| number.try_into().ok());
                RawBson::Int32(number.ok_or_else(|| wrong(node, NOT_AN_INT))?)
            }
            "NumberLong" | "Long" | "Long.fromString" => {
                let node = self.one("the number")?;
                RawBson::Int64(whole(node).ok_or_else(|| wrong(node, NOT_A_LONG))?)
            }
            "NumberDecimal" | "Decimal128" | "Decimal128.fromString" => {
                let node = self.one("the number")?;
                // The digits as they stand: a bare one is a double by now.
                let text = text(node).unwrap_or(&self.text[node.at.clone()]);
                decimal(text).ok_or_else(|| wrong(node, NOT_A_DECIMAL))?
            }
            "Double" => {
                let node = self.one("the number")?;
                RawBson::Double(double(node).ok_or_else(|| wrong(node, NOT_A_DOUBLE))?)
            }
            "UUID" => {
                let id = self.one("the UUID")?;
                of_text(id, NOT_A_UUID, uuid)?
            }
            "BinData" | "HexData" => {
                let [subtype, bytes] = self.args else {
                    return Err(self.lacks("two values: the kind, and the bytes as text"));
                };
                let hex = self.name == "HexData";
                binary(self.subtype(subtype)?, bytes, hex)?
            }
            "Binary.createFromBase64" | "Binary.createFromHexString" => {
                let (bytes, subtype) = self.one_or_two("the bytes as text")?;
                let subtype = subtype.map_or(Ok(0), |subtype| self.subtype(subtype))?;
                binary(subtype, bytes, self.name.ends_with("HexString"))?
            }
            "Timestamp" => {
                let (seconds, increment) = match self.args {
                    [node] => match &node.tree {
                        // `{t: …, i: …}` as `mongosh` prints it.
                        Tree::Object(entries) => match entries.as_slice() {
                            [t, i] if t.key == "t" && i.key == "i" => (&t.value, &i.value),
                            [i, t] if t.key == "t" && i.key == "i" => (&t.value, &i.value),
                            _ => return Err(wrong(node, NOT_A_TIMESTAMP)),
                        },
                        _ => return Err(wrong(node, NOT_A_TIMESTAMP)),
                    },
                    [seconds, increment] => (seconds, increment),
                    _ => return Err(problem(self.at.clone(), NOT_A_TIMESTAMP)),
                };
                timestamp(seconds, increment)?
            }
            "MinKey" | "MaxKey" => match self.args {
                [] if self.name == "MinKey" => RawBson::MinKey,
                [] => RawBson::MaxKey,
                [node, ..] => {
                    return Err(wrong(node, format!("`{}` takes no value", self.name)));
                }
            },
            "Code" => {
                let (code, scope) = self.one_or_two("the code as text")?;
                self::code(code, scope)?
            }
            "BSONSymbol" => {
                let node = self.one("the text")?;
                RawBson::Symbol(of_text(node, NOT_TEXT, |text| Some(text.to_owned()))?)
            }
            "BSONRegExp" | "RegExp" => {
                let (pattern, flags) = self.one_or_two("the pattern as text")?;
                pattern_and_flags(pattern, flags)?
            }
            _ => return Err(problem(self.at.clone(), "querydo does not know this name")),
        };
        Ok(made)
    }

    fn lacks(&self, what: &str) -> qd_core::TextProblem {
        let message = format!("`{}` needs {what}", self.name);
        problem(self.at.clone(), message)
    }

    fn one(&self, what: &str) -> Read<&Node> {
        match self.args {
            [node] => Ok(node),
            [] => Err(self.lacks(what)),
            [_, more, ..] => Err(wrong(more, format!("`{}` takes one value", self.name))),
        }
    }

    fn one_or_two(&self, what: &str) -> Read<(&Node, Option<&Node>)> {
        match self.args {
            [node] => Ok((node, None)),
            [node, second] => Ok((node, Some(second))),
            [] => Err(self.lacks(what)),
            [_, _, more, ..] => Err(wrong(more, format!("`{}` takes two values", self.name))),
        }
    }

    fn subtype(&self, node: &Node) -> Read<u8> {
        let number = whole(node).and_then(|number| number.try_into().ok());
        number.ok_or_else(|| wrong(node, NOT_A_SUBTYPE))
    }

    /// `new Date('…')`, or a number of milliseconds.
    fn date(&self) -> Read<RawBson> {
        const EXAMPLE: &str = "write the date itself, for example ISODate(\"2026-12-23\")";
        let node = match self.args {
            [node] if self.new => node,
            [_] => {
                return Err(problem(
                    self.at.clone(),
                    "`Date` needs `new` before it, or write ISODate(…)",
                ));
            }
            _ => return Err(problem(self.at.clone(), EXAMPLE)),
        };
        if let Some(millis) = whole(node).filter(|_| text(node).is_none()) {
            return Ok(RawBson::DateTime(DateTime::from_millis(millis)));
        }
        let date = of_text(node, NOT_A_DATE, read_date)?;
        if date.zone_unsaid {
            return Err(wrong(
                node,
                "this time has no zone, which `mongosh` takes from its computer; end it with Z for UTC, or with one such as +07:00",
            ));
        }
        Ok(RawBson::DateTime(DateTime::from_millis(date.millis)))
    }
}

/// The value that Extended JSON writes as an object with these keys and no other. Sent as it
/// stands, the server would take `$oid` for an operator it does not know.
pub(super) fn extended(entries: &[Entry], at: Range<usize>) -> Read<Option<RawBson>> {
    let keys: Vec<&str> = entries.iter().map(|entry| entry.key.as_str()).collect();
    let is_one = |entry: &Entry| match &entry.value.tree {
        Tree::Value(RawBson::Boolean(value)) => *value,
        _ => whole(&entry.value) == Some(1),
    };
    let value = match (keys.as_slice(), entries) {
        (["$oid"], [entry]) => RawBson::ObjectId(of_text(&entry.value, NOT_AN_ID, object_id)?),
        (["$date"], [entry]) => match &entry.value.tree {
            Tree::Value(RawBson::String(_)) => of_text(&entry.value, NOT_A_DATE, date_value)?,
            _ => {
                let millis = whole(&entry.value).ok_or_else(|| wrong(&entry.value, NOT_A_DATE))?;
                RawBson::DateTime(DateTime::from_millis(millis))
            }
        },
        (["$numberInt"], [entry]) => {
            let number = whole(&entry.value).and_then(|number| number.try_into().ok());
            RawBson::Int32(number.ok_or_else(|| wrong(&entry.value, NOT_AN_INT))?)
        }
        (["$numberLong"], [entry]) => {
            let number = whole(&entry.value);
            RawBson::Int64(number.ok_or_else(|| wrong(&entry.value, NOT_A_LONG))?)
        }
        (["$numberDouble"], [entry]) => {
            let number = double(&entry.value);
            RawBson::Double(number.ok_or_else(|| wrong(&entry.value, NOT_A_DOUBLE))?)
        }
        (["$numberDecimal"], [entry]) => of_text(&entry.value, NOT_A_DECIMAL, decimal)?,
        (["$binary"], [entry]) => match &entry.value.tree {
            Tree::Object(parts) => match parts.as_slice() {
                [bytes, subtype] if bytes.key == "base64" && subtype.key == "subType" => {
                    binary(hex_subtype(&subtype.value)?, &bytes.value, false)?
                }
                [subtype, bytes] if bytes.key == "base64" && subtype.key == "subType" => {
                    binary(hex_subtype(&subtype.value)?, &bytes.value, false)?
                }
                _ => return Err(wrong(&entry.value, NOT_BASE64)),
            },
            _ => return Err(wrong(&entry.value, NOT_BASE64)),
        },
        (["$binary", "$type"], [bytes, subtype]) | (["$type", "$binary"], [subtype, bytes]) => {
            binary(hex_subtype(&subtype.value)?, &bytes.value, false)?
        }
        (["$uuid"], [entry]) => of_text(&entry.value, NOT_A_UUID, uuid)?,
        (["$regularExpression"], [entry]) => match &entry.value.tree {
            Tree::Object(parts) => match parts.as_slice() {
                [pattern, flags] if pattern.key == "pattern" && flags.key == "options" => {
                    pattern_and_flags(&pattern.value, Some(&flags.value))?
                }
                [flags, pattern] if pattern.key == "pattern" && flags.key == "options" => {
                    pattern_and_flags(&pattern.value, Some(&flags.value))?
                }
                _ => return Err(wrong(&entry.value, NOT_TEXT)),
            },
            _ => return Err(wrong(&entry.value, NOT_TEXT)),
        },
        (["$timestamp"], [entry]) => match &entry.value.tree {
            Tree::Object(parts) => match parts.as_slice() {
                [t, i] if t.key == "t" && i.key == "i" => timestamp(&t.value, &i.value)?,
                [i, t] if t.key == "t" && i.key == "i" => timestamp(&t.value, &i.value)?,
                _ => return Err(wrong(&entry.value, NOT_A_TIMESTAMP)),
            },
            _ => return Err(wrong(&entry.value, NOT_A_TIMESTAMP)),
        },
        (["$symbol"], [entry]) => RawBson::Symbol(of_text(&entry.value, NOT_TEXT, |text| {
            Some(text.to_owned())
        })?),
        (["$code"], [entry]) => code(&entry.value, None)?,
        (["$code", "$scope"], [entry, scope]) | (["$scope", "$code"], [scope, entry]) => {
            code(&entry.value, Some(&scope.value))?
        }
        (["$dbPointer"], [entry]) => match &entry.value.tree {
            Tree::Object(parts) => pointer(parts),
            _ => None,
        }
        .ok_or_else(|| wrong(&entry.value, "a pointer is {$ref: '…', $id: ObjectId('…')}"))?,
        (["$minKey"], [entry]) if is_one(entry) => RawBson::MinKey,
        (["$maxKey"], [entry]) if is_one(entry) => RawBson::MaxKey,
        (["$undefined"], [entry]) if is_one(entry) => RawBson::Undefined,
        (["$minKey" | "$maxKey" | "$undefined"], _) => {
            return Err(problem(at, "this takes the value 1 or true"));
        }
        _ => return Ok(None),
    };
    Ok(Some(value))
}

/// The options MongoDB takes: `i`, `m`, `s`, `u`, `x`, in this order in BSON.
pub(super) fn regex(
    pattern: &str,
    pattern_at: Range<usize>,
    flags: &str,
    flags_at: Range<usize>,
) -> Read<RawBson> {
    let mut sorted: Vec<char> = flags.chars().collect();
    sorted.sort_unstable();
    if let Some(other) = sorted.iter().find(|flag| !"imsux".contains(**flag)) {
        return Err(problem(
            flags_at,
            format!(
                "a regular expression of MongoDB takes the flags i, m, s, u and x, not {other}"
            ),
        ));
    }
    let twice = sorted.windows(2).any(|pair| pair[0] == pair[1]);
    let flags: String = sorted.into_iter().collect();
    let (false, Ok(options)) = (twice, CString::try_from(flags)) else {
        return Err(problem(flags_at, "a flag is written twice"));
    };
    let Ok(pattern) = CString::try_from(pattern.to_owned()) else {
        return Err(problem(
            pattern_at,
            "a regular expression cannot hold the character \\0",
        ));
    };
    Ok(RawBson::RegularExpression(Regex { pattern, options }))
}

fn pattern_and_flags(pattern: &Node, flags: Option<&Node>) -> Read<RawBson> {
    let said = text(pattern).ok_or_else(|| wrong(pattern, NOT_TEXT))?;
    let (flags, flags_at) = match flags {
        Some(node) => (
            text(node).ok_or_else(|| wrong(node, NOT_TEXT))?,
            node.at.clone(),
        ),
        None => ("", pattern.at.clone()),
    };
    regex(said, pattern.at.clone(), flags, flags_at)
}

fn wrong(node: &Node, message: impl Into<String>) -> qd_core::TextProblem {
    problem(node.at.clone(), message)
}

fn text(node: &Node) -> Option<&str> {
    match &node.tree {
        Tree::Value(RawBson::String(text)) => Some(text),
        _ => None,
    }
}

fn of_text<T>(node: &Node, message: &str, read: impl Fn(&str) -> Option<T>) -> Read<T> {
    text(node)
        .and_then(read)
        .ok_or_else(|| wrong(node, message))
}

/// Also one written as text.
fn whole(node: &Node) -> Option<i64> {
    let Tree::Value(value) = &node.tree else {
        return None;
    };
    match value {
        RawBson::Int32(number) => Some((*number).into()),
        RawBson::Int64(number) => Some(*number),
        RawBson::Double(number) => {
            let whole = *number as i64;
            // The cast stops at the ends of the 64 bits, and the upper one is no double.
            (whole as f64 == *number && whole != i64::MAX).then_some(whole)
        }
        RawBson::String(text) => text.parse().ok(),
        _ => None,
    }
}

fn double(node: &Node) -> Option<f64> {
    let Tree::Value(value) = &node.tree else {
        return None;
    };
    match value {
        RawBson::Int32(number) => Some((*number).into()),
        RawBson::Int64(number) => Some(*number as f64),
        RawBson::Double(number) => Some(*number),
        RawBson::String(text) => match text.as_str() {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            text if is_number(text) => text.parse().ok().filter(|number: &f64| number.is_finite()),
            _ => None,
        },
        _ => None,
    }
}

/// The crate `bson` reads an empty text as 0.
pub(crate) fn decimal(text: &str) -> Option<RawBson> {
    let named = matches!(text, "NaN" | "Infinity" | "-Infinity");
    if !named && !is_number(text) {
        return None;
    }
    text.parse().ok().map(RawBson::Decimal128)
}

pub(crate) fn object_id(text: &str) -> Option<bson::oid::ObjectId> {
    bson::oid::ObjectId::parse_str(text).ok()
}

fn date_value(text: &str) -> Option<RawBson> {
    let date = read_date(text)?;
    Some(RawBson::DateTime(DateTime::from_millis(date.millis)))
}

/// With or without its hyphens.
pub(crate) fn uuid(text: &str) -> Option<RawBson> {
    let hex: String = match text.len() {
        36 => {
            let groups: Vec<&str> = text.split('-').collect();
            let lengths: Vec<usize> = groups.iter().map(|group| group.len()).collect();
            (lengths == [8, 4, 4, 4, 12]).then(|| groups.concat())?
        }
        32 => text.to_owned(),
        _ => return None,
    };
    Some(RawBson::Binary(Binary {
        subtype: BinarySubtype::Uuid,
        bytes: HEXLOWER_PERMISSIVE.decode(hex.as_bytes()).ok()?,
    }))
}

fn binary(subtype: u8, bytes: &Node, hex: bool) -> Read<RawBson> {
    let read = |text: &str| match hex {
        true => HEXLOWER_PERMISSIVE.decode(text.as_bytes()).ok(),
        false => BASE64.decode(text.as_bytes()).ok(),
    };
    let message = if hex { "this is not hex" } else { NOT_BASE64 };
    Ok(RawBson::Binary(Binary {
        subtype: subtype.into(),
        bytes: of_text(bytes, message, read)?,
    }))
}

/// Extended JSON writes the kind as text in hex, and once wrote it as a number.
fn hex_subtype(node: &Node) -> Read<u8> {
    let number = match text(node) {
        Some(text) => u8::from_str_radix(text, 16).ok(),
        None => whole(node).and_then(|number| number.try_into().ok()),
    };
    number.ok_or_else(|| wrong(node, NOT_A_SUBTYPE))
}

fn timestamp(seconds: &Node, increment: &Node) -> Read<RawBson> {
    let part = |node: &Node| {
        let number = whole(node).and_then(|number| u32::try_from(number).ok());
        number.ok_or_else(|| wrong(node, "this is not a whole number from 0 to 4294967295"))
    };
    Ok(RawBson::Timestamp(Timestamp {
        time: part(seconds)?,
        increment: part(increment)?,
    }))
}

fn code(code: &Node, scope: Option<&Node>) -> Read<RawBson> {
    let code = of_text(code, NOT_TEXT, |text| Some(text.to_owned()))?;
    let Some(scope) = scope else {
        return Ok(RawBson::JavaScriptCode(code));
    };
    let Tree::Object(entries) = &scope.tree else {
        return Err(wrong(
            scope,
            "the values of the code are written as an object",
        ));
    };
    let scope = document(entries);
    Ok(RawBson::JavaScriptCodeWithScope(
        RawJavaScriptCodeWithScope { code, scope },
    ))
}

/// The parts of this old type are private to the crate `bson`, so it is made from its bytes.
fn pointer(parts: &[Entry]) -> Option<RawBson> {
    let [name, id] = parts else {
        return None;
    };
    if name.key != "$ref" || id.key != "$id" {
        return None;
    }
    let (name, Tree::Value(RawBson::ObjectId(id))) = (text(&name.value)?, &id.value.tree) else {
        return None;
    };
    let mut bytes = vec![0, 0, 0, 0, 0x0c, b'v', 0];
    bytes.extend(i32::try_from(name.len() + 1).ok()?.to_le_bytes());
    bytes.extend(name.as_bytes());
    bytes.push(0);
    bytes.extend(id.bytes());
    bytes.push(0);
    let len = i32::try_from(bytes.len()).ok()?.to_le_bytes();
    bytes[..4].copy_from_slice(&len);
    let document = RawDocumentBuf::from_bytes(bytes).ok()?;
    document.get("v").ok()?.map(RawBson::from)
}
