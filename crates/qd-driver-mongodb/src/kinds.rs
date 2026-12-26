//! Values as they are typed into a cell or the tree: the text says the value, and its kind stands
//! next to it.

use bson::raw::RawElement;
use bson::{DateTime, RawBson, RawBsonRef};
use qd_core::{DocumentValue, EditedText, TypedKind, ValueProblem, value_text};

use crate::date::read_date;
use crate::notation::names::{decimal, object_id, uuid};
use crate::notation::typed::push_laid;
use crate::notation::{self, Tree, is_number};
use crate::raw::{only, value_of};
use crate::value::{CUT_OFF, cell, kind};

/// The most characters of a wrong text that its message repeats.
const REPEATED: usize = 40;
const AS_TEXT: &str = "Change the type to keep it as text.";

pub(crate) const KINDS: &[TypedKind] = &[
    kind_of("string", "text"),
    kind_of("int", "32-bit whole number"),
    kind_of("long", "64-bit whole number"),
    kind_of("double", "floating point"),
    kind_of("decimal", "exact digits"),
    kind_of("bool", "true or false"),
    kind_of("date", "2026-12-25T09:30:00Z"),
    kind_of("objectId", "24 hex digits"),
    kind_of("Other", "typed as in mongosh"),
];

const fn kind_of(name: &'static str, note: &'static str) -> TypedKind {
    TypedKind { name, note }
}

/// The text of a value where there is nothing but the value to be typed: `84.19` and not
/// `NumberDecimal('84.19')`.
pub(crate) fn edited(element: &RawElement<'_>) -> EditedText {
    let kind = kind(element);
    let text = match kind {
        "null" => String::new(),
        "string" | "int" | "long" | "double" | "decimal" | "bool" | "objectId" | "uuid" => {
            shown_as(element)
        }
        // A year of more than four digits is shown and can't be typed.
        "date" if read_date(&shown_as(element)).is_some() => shown_as(element),
        _ => {
            let mut text = String::new();
            push_laid(&mut text, element, 0);
            text
        }
    };
    EditedText { kind, text }
}

fn shown_as(element: &RawElement<'_>) -> String {
    value_text(&cell(element), &mut String::new()).to_owned()
}

pub(crate) fn read(text: &str, kind: &str) -> Result<DocumentValue, ValueProblem> {
    let value = match kind {
        "string" => RawBson::String(text.to_owned()),
        "int" => int(text.trim())?,
        "long" => long(text.trim())?,
        "double" => double(text.trim())?,
        "decimal" => exact(text.trim())?,
        "bool" => bool(text.trim())?,
        "date" => date(text.trim())?,
        "objectId" => id(text.trim())?,
        "uuid" => unique(text.trim())?,
        _ => return noted(text, kind),
    };
    Ok(value_of(value.as_raw_bson_ref()))
}

/// In the notation of a filter: objects, arrays, and the kinds that are rarely typed.
fn noted(text: &str, wanted: &str) -> Result<DocumentValue, ValueProblem> {
    let node = notation::value(text).map_err(ValueProblem::Notation)?;
    let wrong = match (&node.tree, wanted) {
        (Tree::Object(_), "object") | (Tree::Array(_), "array") => None,
        (_, "object") => Some("Type an object, as in {city: 'Hanoi'}."),
        (_, "array") => Some("Type a list, as in ['a', 'b']."),
        _ => None,
    };
    match wrong {
        Some(message) => Err(ValueProblem::Value(message.into())),
        None => Ok(value_of(node.to_bson().as_raw_bson_ref())),
    }
}

/// What *Copy for mongosh* gives, pasted where only the value is typed.
fn pasted(text: &str, wanted: &str) -> Option<RawBson> {
    if !text.contains('(') {
        return None;
    }
    let value = notation::value(text).ok()?.to_bson();
    let there = value_of(value.as_raw_bson_ref());
    (kind(&only(&there)?) == wanted).then_some(value)
}

fn int(text: &str) -> Result<RawBson, ValueProblem> {
    if let Ok(number) = text.parse() {
        return Ok(RawBson::Int32(number));
    }
    pasted(text, "int").ok_or_else(|| {
        let bounds = ("2,147,483,647", "-2,147,483,648");
        not_whole(text, "int", bounds, "long")
    })
}

fn long(text: &str) -> Result<RawBson, ValueProblem> {
    if let Ok(number) = text.parse() {
        return Ok(RawBson::Int64(number));
    }
    pasted(text, "long").ok_or_else(|| {
        let bounds = ("9,223,372,036,854,775,807", "-9,223,372,036,854,775,808");
        not_whole(text, "long", bounds, "decimal")
    })
}

fn not_whole(text: &str, kind: &str, (most, least): (&str, &str), wider: &str) -> ValueProblem {
    let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
    let said = shown(text);
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        let bound = match text.starts_with('-') {
            true => format!("down to {least}"),
            false => format!("up to {most}"),
        };
        ValueProblem::Value(format!(
            "{said} does not fit in {kind} ({bound}). Change the type to {wider}."
        ))
    } else if is_number(text) {
        ValueProblem::Value(format!(
            "{said} is not a whole number. Change the type to double or decimal."
        ))
    } else {
        is_not(text, "a whole number")
    }
}

fn double(text: &str) -> Result<RawBson, ValueProblem> {
    if let "NaN" | "Infinity" | "-Infinity" = text {
        return Ok(RawBson::Double(text.parse().unwrap_or(f64::NAN)));
    }
    if !is_number(text) {
        return pasted(text, "double").ok_or_else(|| is_not(text, "a number"));
    }
    let number: f64 = text.parse().map_err(|_| is_not(text, "a number"))?;
    if !number.is_finite() {
        return Err(ValueProblem::Value(format!(
            "{} does not fit in double. Change the type to decimal.",
            shown(text)
        )));
    }
    // Typed as an id or a count, and stored as its neighbour.
    if let Ok(whole) = text.parse::<i128>()
        && number as i128 != whole
    {
        return Err(ValueProblem::Value(format!(
            "{} can't be kept exactly in double. Change the type to long or decimal.",
            shown(text)
        )));
    }
    Ok(RawBson::Double(number))
}

fn exact(text: &str) -> Result<RawBson, ValueProblem> {
    let found = decimal(text).or_else(|| pasted(text, "decimal"));
    found.ok_or_else(|| match is_number(text) {
        true => ValueProblem::Value(format!(
            "{} does not fit in decimal, which has 34 digits at most. {AS_TEXT}",
            shown(text)
        )),
        false => is_not(text, "a decimal number"),
    })
}

fn bool(text: &str) -> Result<RawBson, ValueProblem> {
    match text {
        "true" => Ok(RawBson::Boolean(true)),
        "false" => Ok(RawBson::Boolean(false)),
        _ => Err(is_not(text, "true or false")),
    }
}

fn date(text: &str) -> Result<RawBson, ValueProblem> {
    let read = read_date(text).map(|date| RawBson::DateTime(DateTime::from_millis(date.millis)));
    let found = read.or_else(|| pasted(text, "date"));
    found.ok_or_else(|| is_not(text, "a date and time, as in 2026-12-25T09:30:00Z"))
}

fn id(text: &str) -> Result<RawBson, ValueProblem> {
    let read = object_id(text).map(RawBson::ObjectId);
    let found = read.or_else(|| pasted(text, "objectId"));
    found.ok_or_else(|| is_not(text, "an ObjectId, which has 24 digits, 0–9 and a–f"))
}

fn unique(text: &str) -> Result<RawBson, ValueProblem> {
    let found = uuid(text).or_else(|| pasted(text, "uuid"));
    found.ok_or_else(|| is_not(text, "a UUID"))
}

fn is_not(text: &str, what: &str) -> ValueProblem {
    ValueProblem::Value(match text {
        "" => format!("Type {what}. For an empty text change the type to string."),
        _ => format!("{} is not {what}. {AS_TEXT}", shown(text)),
    })
}

fn shown(text: &str) -> String {
    match text.char_indices().nth(REPEATED) {
        Some((at, _)) => format!("{}{CUT_OFF}", &text[..at]),
        None => text.to_owned(),
    }
}

pub(crate) fn null() -> DocumentValue {
    value_of(RawBsonRef::Null)
}

#[cfg(test)]
mod tests {
    use bson::rawdoc;

    use super::*;

    fn message(text: &str, kind: &str) -> String {
        match read(text, kind) {
            Err(ValueProblem::Value(message)) => message,
            other => panic!("{text} as {kind}: {other:?}"),
        }
    }

    #[test]
    fn what_an_editor_starts_with_reads_back_as_the_same_bytes() {
        let texts = [
            "'paid'",
            "'it\\'s 5 '",
            "''",
            "5",
            "-2147483648",
            "NumberLong(5)",
            "NumberLong('-9223372036854775808')",
            "0.1",
            "5.5e-7",
            "Double(5)",
            "-0",
            "1e300",
            "NaN",
            "-Infinity",
            "NumberDecimal('84.190')",
            "NumberDecimal('420.00')",
            "NumberDecimal('1E+6144')",
            "NumberDecimal('NaN')",
            "NumberDecimal('-0E-3')",
            "true",
            "false",
            "ISODate('2026-12-24')",
            "new Date(-1)",
            "new Date(253402300800000)",
            "new Date(-9223372036854775808)",
            "ObjectId('650000000000000000007919')",
            "UUID('0123456789abcdef0123456789abcdef')",
            "BinData(0, 'AAEC')",
            "BinData(3, 'AAEC')",
            "/^a/i",
            "Timestamp(1, 2)",
            "Code('x')",
            "MinKey",
            "BSONSymbol('s')",
            "{a: 1, b: [NumberDecimal('1.0'), {'c.d': null}]}",
            "{}",
            "[]",
            "[1, '2', 3.5]",
        ];
        for text in texts {
            let value = value_of(notation::value(text).unwrap().to_bson().as_raw_bson_ref());
            let EditedText { kind, text } = edited(&only(&value).unwrap());
            let again = read(&text, kind).unwrap_or_else(|it| panic!("{kind} {text}: {it}"));
            assert!(again == value, "{kind} {text}");
        }
        let null = edited(&only(&null()).unwrap());
        assert_eq!((null.kind, null.text.as_str()), ("null", ""));
    }

    #[test]
    fn an_object_is_edited_a_key_a_line() {
        for (value, text) in [
            (
                "[{sku: 'S1', n: NumberDecimal('1')}]",
                "[\n  {\n    sku: 'S1',\n    n: NumberDecimal('1')\n  }\n]",
            ),
            (
                "{city: 'Hue', tags: ['a', 2], none: {}, 'a b': [[]]}",
                "{\n  city: 'Hue',\n  tags: ['a', 2],\n  none: {},\n  'a b': [\n    []\n  ]\n}",
            ),
            ("['a', 'b']", "['a', 'b']"),
            ("[]", "[]"),
            ("{}", "{}"),
        ] {
            let value = value_of(notation::value(value).unwrap().to_bson().as_raw_bson_ref());
            assert_eq!(edited(&only(&value).unwrap()).text, text);
        }
        let long = format!("['{}', 'b']", "a".repeat(90));
        let value = value_of(notation::value(&long).unwrap().to_bson().as_raw_bson_ref());
        let text = edited(&only(&value).unwrap()).text;
        assert_eq!(text.lines().count(), 4);
        assert_eq!(read(&text, "array").unwrap(), value);
    }

    #[test]
    fn a_value_typed_has_the_kind_asked_for() {
        for (text, kind, value) in [
            ("399", "decimal", "NumberDecimal('399')"),
            ("399", "double", "Double(399)"),
            ("399", "int", "399"),
            ("399", "long", "NumberLong(399)"),
            ("399", "string", "'399'"),
            (" +399 ", "int", "399"),
            ("007", "long", "NumberLong(7)"),
            (" paid ", "string", "' paid '"),
            ("'paid'", "string", "'\\'paid\\''"),
            ("NumberDecimal('1.50')", "decimal", "NumberDecimal('1.50')"),
            ("NumberLong(7)", "long", "NumberLong(7)"),
            (
                "ObjectId('650000000000000000007919')",
                "objectId",
                "ObjectId('650000000000000000007919')",
            ),
            ("2026-12-25", "date", "ISODate('2026-12-25T00:00:00Z')"),
            (
                "2026-12-25 09:30+07:00",
                "date",
                "ISODate('2026-12-25T02:30:00Z')",
            ),
            ("ISODate('2026-12-25')", "date", "ISODate('2026-12-25')"),
            ("9007199254740992", "double", "Double(9007199254740992)"),
            ("5", "regex", "5"),
            ("/x/", "binData", "/x/"),
            ("null", "mixed", "null"),
        ] {
            let wanted = value_of(notation::value(value).unwrap().to_bson().as_raw_bson_ref());
            let found = read(text, kind).unwrap_or_else(|it| panic!("{text} as {kind}: {it}"));
            assert!(found == wanted, "{text} as {kind}");
        }
    }

    #[test]
    fn a_kind_of_the_list_is_the_kind_a_value_gets() {
        let texts = [
            "x",
            "1",
            "1",
            "1",
            "1",
            "true",
            "2026-12-25T09:30:00Z",
            "650000000000000000007919",
        ];
        for (text, listed) in texts.iter().zip(KINDS) {
            let value = read(text, listed.name).unwrap();
            assert_eq!(kind(&only(&value).unwrap()), listed.name);
        }
        let other = KINDS.last().unwrap();
        for (text, wanted) in [("Timestamp(1, 2)", "timestamp"), ("[1]", "array")] {
            let value = read(text, other.name).unwrap();
            assert_eq!(kind(&only(&value).unwrap()), wanted);
        }
        assert_eq!(KINDS.len(), texts.len() + 1);
    }

    #[test]
    fn what_does_not_fit_says_which_kind_would() {
        assert_eq!(
            message("abc", "decimal"),
            "abc is not a decimal number. Change the type to keep it as text."
        );
        assert_eq!(
            message("3000000000", "int"),
            "3000000000 does not fit in int (up to 2,147,483,647). Change the type to long."
        );
        assert_eq!(
            message("-3000000000", "int"),
            "-3000000000 does not fit in int (down to -2,147,483,648). Change the type to long."
        );
        assert_eq!(
            message("9223372036854775808", "long"),
            "9223372036854775808 does not fit in long (up to 9,223,372,036,854,775,807). Change \
             the type to decimal."
        );
        assert_eq!(
            message("3.5", "int"),
            "3.5 is not a whole number. Change the type to double or decimal."
        );
        assert_eq!(
            message("9007199254740993", "double"),
            "9007199254740993 can't be kept exactly in double. Change the type to long or decimal."
        );
        assert_eq!(
            message("1e999", "double"),
            "1e999 does not fit in double. Change the type to decimal."
        );
        assert_eq!(
            message(&"9".repeat(35), "decimal"),
            format!(
                "{} does not fit in decimal, which has 34 digits at most. Change the type to keep \
                 it as text.",
                "9".repeat(35)
            )
        );
        assert_eq!(
            message("yes", "bool"),
            "yes is not true or false. Change the type to keep it as text."
        );
        assert_eq!(
            message("2026-02-30", "date"),
            "2026-02-30 is not a date and time, as in 2026-12-25T09:30:00Z. Change the type to \
             keep it as text."
        );
        assert_eq!(
            message("65", "objectId"),
            "65 is not an ObjectId, which has 24 digits, 0–9 and a–f. Change the type to keep it \
             as text."
        );
        assert_eq!(
            message("", "int"),
            "Type a whole number. For an empty text change the type to string."
        );
        let long = message(&"x".repeat(90), "bool");
        assert!(
            long.starts_with(&format!("{}… is not", "x".repeat(40))),
            "{long}"
        );
        // The name of another kind is no way around the kind shown.
        assert!(message("NumberLong(5)", "decimal").contains("is not a decimal number"));
        assert_eq!(message("{a: 1}", "array"), "Type a list, as in ['a', 'b'].");
        assert_eq!(
            message("5", "object"),
            "Type an object, as in {city: 'Hanoi'}."
        );
    }

    #[test]
    fn a_mistake_in_the_notation_has_its_place() {
        let text = "[\n  {\n    sku: 'SKU-0000',\n    quantity: two\n  }\n]";
        let Err(ValueProblem::Notation(problem)) = read(text, "array") else {
            panic!("read");
        };
        assert_eq!(problem.place(text), (4, 15));
    }

    #[test]
    fn a_text_that_is_no_utf8_is_shown_and_not_kept() {
        let mut bytes = rawdoc! { "v": "aXX" }.into_bytes();
        let at = bytes.windows(2).position(|two| two == b"XX").unwrap();
        bytes[at] = 0xff;
        let value = DocumentValue(qd_core::DocumentBytes(bytes));
        let found = edited(&only(&value).unwrap());
        assert_eq!((found.kind, found.text.as_str()), ("string", "a\u{fffd}X"));
    }
}
