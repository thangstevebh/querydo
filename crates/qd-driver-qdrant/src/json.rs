//! JSON as the server wrote it: objects keep their order, numbers keep their digits.

use std::fmt;

use qd_core::{JsonProblem, Value};
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;

/// An object's entries in the order written.
#[derive(Debug, Default)]
pub(crate) struct Entries<'a>(pub Vec<(String, &'a RawValue)>);

impl<'de: 'a, 'a> Deserialize<'de> for Entries<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Of<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for Of<'a> {
            type Value = Entries<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut entries = Vec::with_capacity(map.size_hint().unwrap_or(8));
                while let Some(entry) = map.next_entry::<String, &'a RawValue>()? {
                    entries.push(entry);
                }
                Ok(Entries(entries))
            }
        }
        deserializer.deserialize_map(Of(std::marker::PhantomData))
    }
}

impl<'a> Entries<'a> {
    pub fn get(&self, key: &str) -> Option<&'a RawValue> {
        self.0
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| *value)
    }
}

/// The text the user typed, when it is one JSON object.
pub(crate) fn object(text: &str) -> Result<Entries<'_>, JsonProblem> {
    let trimmed = text.trim();
    if !trimmed.starts_with('{') {
        return match serde_json::from_str::<&RawValue>(text) {
            Err(err) => Err(syntax(text, &err)),
            Ok(_) => Err(JsonProblem::NotObject),
        };
    }
    serde_json::from_str::<Entries<'_>>(text).map_err(|err| syntax(text, &err))
}

/// serde_json counts columns in bytes; the form counts characters.
fn syntax(text: &str, err: &serde_json::Error) -> JsonProblem {
    let full = err.to_string();
    let suffix = format!(" at line {} column {}", err.line(), err.column());
    let message = full.strip_suffix(&suffix).unwrap_or(&full).to_owned();
    let line = err.line().max(1);
    let row = text.split('\n').nth(line - 1).unwrap_or("");
    let bytes = err.column().min(row.len());
    let column = row
        .char_indices()
        .take_while(|(at, _)| *at < bytes)
        .count()
        .max(1);
    JsonProblem::Syntax {
        message,
        line,
        column,
    }
}

/// A value of the payload as the grid shows it.
pub(crate) fn value(raw: &RawValue) -> Value {
    let text = raw.get().trim();
    match text.as_bytes().first() {
        Some(b'"') => serde_json::from_str::<String>(text)
            .map(Value::Text)
            .unwrap_or_else(|_| Value::Json(text.to_owned())),
        Some(b't') => Value::Bool(true),
        Some(b'f') => Value::Bool(false),
        Some(b'n') | None => Value::Null,
        Some(b'{' | b'[') => Value::Json(text.to_owned()),
        Some(_) => number(text),
    }
}

/// With the standard library, which reads every digit right; serde_json's default reading of floats
/// gets the last digit of one in ten wrong.
pub(crate) fn number(text: &str) -> Value {
    if !text.contains(['.', 'e', 'E']) {
        if let Ok(int) = text.parse::<i64>() {
            return Value::Int(int);
        }
        if let Ok(uint) = text.parse::<u64>() {
            return Value::UInt(uint);
        }
        return Value::Decimal(text.to_owned());
    }
    match text.parse::<f64>() {
        Ok(float) if float.is_finite() => Value::Float64(float),
        _ => Value::Decimal(text.to_owned()),
    }
}

/// What kind of JSON a value is, as the grid names it under a column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Null,
    Text,
    Integer,
    Float,
    Bool,
    Array,
    Object,
}

impl Kind {
    pub fn of(raw: &RawValue) -> Self {
        let text = raw.get().trim();
        match text.as_bytes().first() {
            Some(b'"') => Self::Text,
            Some(b't' | b'f') => Self::Bool,
            Some(b'n') | None => Self::Null,
            Some(b'{') => Self::Object,
            Some(b'[') => Self::Array,
            Some(_) if text.contains(['.', 'e', 'E']) => Self::Float,
            Some(_) => Self::Integer,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Text => "text",
            Self::Integer => "integer",
            Self::Float => "float",
            Self::Bool => "bool",
            Self::Array => "array",
            Self::Object => "object",
        }
    }
}

/// A JSON string of `text`.
pub(crate) fn string(text: &str) -> String {
    serde_json::to_string(text).expect("a string always writes")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(text: &str) -> Box<RawValue> {
        RawValue::from_string(text.to_owned()).unwrap()
    }

    #[test]
    fn numbers_keep_their_digits() {
        assert_eq!(
            value(&raw("907.3038322028689")),
            Value::Float64(907.3038322028689)
        );
        assert_eq!(
            value(&raw("907.3038322028689")),
            Value::Float64("907.3038322028689".parse().unwrap())
        );
        assert_eq!(value(&raw("-5")), Value::Int(-5));
        assert_eq!(value(&raw("18446744073709551615")), Value::UInt(u64::MAX));
        assert_eq!(
            value(&raw("18446744073709551616")),
            Value::Decimal("18446744073709551616".into())
        );
        assert_eq!(value(&raw("1e400")), Value::Decimal("1e400".into()));
        assert_eq!(value(&raw("2.5e3")), Value::Float64(2500.0));
    }

    #[test]
    fn other_values_are_text_bool_null_or_json_as_written() {
        assert_eq!(
            value(&raw(r#""Žlutý kůň \"7\"""#)),
            Value::Text("Žlutý kůň \"7\"".into())
        );
        assert_eq!(value(&raw("true")), Value::Bool(true));
        assert_eq!(value(&raw("false")), Value::Bool(false));
        assert_eq!(value(&raw("null")), Value::Null);
        assert_eq!(
            value(&raw(r#"{"w":20,"h":40.10}"#)),
            Value::Json(r#"{"w":20,"h":40.10}"#.into())
        );
        assert_eq!(
            value(&raw(r#"["new","sale"]"#)),
            Value::Json(r#"["new","sale"]"#.into())
        );
    }

    #[test]
    fn objects_keep_their_order() {
        let entries: Entries<'_> =
            serde_json::from_str(r#"{"z":1,"a":{"q":[1,2]},"m":"x"}"#).unwrap();
        let keys: Vec<_> = entries
            .0
            .iter()
            .map(|(key, raw)| (key.as_str(), raw.get()))
            .collect();
        assert_eq!(keys, [("z", "1"), ("a", r#"{"q":[1,2]}"#), ("m", r#""x""#)]);
    }

    #[test]
    fn a_filter_is_one_object() {
        assert!(object(r#" {"must":[]} "#).is_ok());
        assert_eq!(object("[1]").unwrap_err(), JsonProblem::NotObject);
        assert_eq!(object("5").unwrap_err(), JsonProblem::NotObject);
        let typed = r#"{"must": [{"key": "country" "match": {"value": "VN"}}]}"#;
        assert_eq!(
            object(typed).unwrap_err(),
            JsonProblem::Syntax {
                message: "expected `,` or `}`".into(),
                line: 1,
                column: 29
            }
        );
        let accented = "{\n  \"día\": 1 2\n}";
        let JsonProblem::Syntax { line, column, .. } = object(accented).unwrap_err() else {
            panic!("a syntax error");
        };
        assert_eq!((line, column), (2, 12));
        assert!(matches!(object(""), Err(JsonProblem::Syntax { .. })));
        assert!(matches!(object("{} x"), Err(JsonProblem::Syntax { .. })));
    }
}
