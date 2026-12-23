//! Text-format values to [`Value`], by column type.

use std::iter::Peekable;
use std::str::Chars;

use qd_core::{Column, ColumnOrigin, OtherValue, Value};
use tokio_postgres::types::{Kind, Type};

/// How one column's text turns into a [`Value`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Decoder {
    Bool,
    Int,
    Float32,
    Float64,
    Decimal,
    Text,
    Bytes,
    Date,
    Time,
    Timestamp,
    TimestampTz,
    Uuid,
    Json,
    Array(Box<Decoder>),
    /// Kept as the server's text, under this type name.
    Other(String),
}

impl Decoder {
    pub(crate) fn for_type(ty: &Type) -> Self {
        match *ty {
            Type::BOOL => Self::Bool,
            Type::INT2 | Type::INT4 | Type::INT8 | Type::OID => Self::Int,
            Type::FLOAT4 => Self::Float32,
            Type::FLOAT8 => Self::Float64,
            Type::NUMERIC => Self::Decimal,
            Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::CHAR => Self::Text,
            Type::BYTEA => Self::Bytes,
            Type::DATE => Self::Date,
            Type::TIME | Type::TIMETZ => Self::Time,
            Type::TIMESTAMP => Self::Timestamp,
            Type::TIMESTAMPTZ => Self::TimestampTz,
            Type::UUID => Self::Uuid,
            Type::JSON | Type::JSONB => Self::Json,
            _ => match ty.kind() {
                Kind::Enum(_) => Self::Text,
                // Arrays of types kept as text stay whole: their element delimiter may not be `,`.
                Kind::Array(element) => match Self::for_type(element) {
                    Self::Other(_) => Self::Other(type_name(ty)),
                    element => Self::Array(Box::new(element)),
                },
                _ => Self::Other(type_name(ty)),
            },
        }
    }

    /// Never fails: text that does not parse becomes [`Value::Other`] with the text as sent.
    pub(crate) fn decode(&self, raw: Option<&[u8]>, type_name: &str) -> Value {
        let Some(raw) = raw else {
            return Value::Null;
        };
        let text = String::from_utf8_lossy(raw);
        self.decode_text(&text)
            .unwrap_or_else(|| other(type_name, text.into_owned()))
    }

    fn decode_text(&self, text: &str) -> Option<Value> {
        Some(match self {
            Self::Bool => match text {
                "t" => Value::Bool(true),
                "f" => Value::Bool(false),
                _ => return None,
            },
            Self::Int => Value::Int(text.parse().ok()?),
            Self::Float32 => Value::Float32(text.parse().ok()?),
            Self::Float64 => Value::Float64(text.parse().ok()?),
            Self::Decimal => Value::Decimal(text.to_owned()),
            Self::Text => Value::Text(text.to_owned()),
            Self::Bytes => Value::Bytes(hex(text.strip_prefix("\\x")?)?),
            Self::Date => Value::Date(text.to_owned()),
            Self::Time => Value::Time(text.to_owned()),
            Self::Timestamp => Value::Timestamp(text.to_owned()),
            Self::TimestampTz => Value::TimestampTz(text.to_owned()),
            Self::Uuid => Value::Uuid(text.to_owned()),
            Self::Json => Value::Json(text.to_owned()),
            Self::Array(element) => array(text, element)?,
            Self::Other(name) => other(name, text.to_owned()),
        })
    }
}

pub(crate) fn column(column: &tokio_postgres::Column) -> Column {
    Column {
        name: column.name().to_owned(),
        type_name: type_name(column.type_()),
        nullable: None,
        origin: match (column.table_oid(), column.column_id()) {
            (Some(table), Some(column)) => Some(ColumnOrigin::Oid { table, column }),
            _ => None,
        },
    }
}

/// `int4` for built-in types, `schema.name` for the rest, `[]` after an array's element type.
pub(crate) fn type_name(ty: &Type) -> String {
    match ty.kind() {
        Kind::Array(element) => format!("{}[]", type_name(element)),
        _ if ty.schema() == "pg_catalog" => ty.name().to_owned(),
        _ => format!("{}.{}", ty.schema(), ty.name()),
    }
}

/// The row count at the end of a command tag, for the commands that report one.
pub(crate) fn rows_affected(tag: &str) -> Option<u64> {
    let command = tag.split(' ').next()?;
    if !matches!(
        command,
        "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "SELECT" | "COPY" | "FETCH" | "MOVE"
    ) {
        return None;
    }
    tag.rsplit(' ').next()?.parse().ok()
}

fn other(type_name: &str, text: String) -> Value {
    Value::Other(Box::new(OtherValue {
        type_name: type_name.to_owned(),
        text,
    }))
}

fn hex(digits: &str) -> Option<Vec<u8>> {
    if !digits.len().is_multiple_of(2) {
        return None;
    }
    digits
        .as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

/// Parses `{1,NULL,"a b"}` and nested `{{1,2},{3,4}}`. Arrays with explicit bounds
/// (`[0:1]={…}`) return `None` and stay as text.
fn array(text: &str, element: &Decoder) -> Option<Value> {
    let mut chars = text.chars().peekable();
    let value = array_level(&mut chars, element)?;
    chars.next().is_none().then_some(value)
}

fn array_level(chars: &mut Peekable<Chars<'_>>, element: &Decoder) -> Option<Value> {
    if chars.next()? != '{' {
        return None;
    }
    let mut items = Vec::new();
    if chars.peek() == Some(&'}') {
        chars.next();
        return Some(Value::Array(items));
    }
    loop {
        let item = match chars.peek()? {
            '{' => array_level(chars, element)?,
            '"' => {
                chars.next();
                let mut text = String::new();
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => text.push(chars.next()?),
                        c => text.push(c),
                    }
                }
                element.decode_text(&text)?
            }
            _ => {
                let mut text = String::new();
                while let Some(&c) = chars.peek() {
                    if c == ',' || c == '}' {
                        break;
                    }
                    text.push(c);
                    chars.next();
                }
                if text.eq_ignore_ascii_case("NULL") {
                    Value::Null
                } else {
                    element.decode_text(&text)?
                }
            }
        };
        items.push(item);
        match chars.next()? {
            ',' => {}
            '}' => return Some(Value::Array(items)),
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(decoder: &Decoder, text: &str) -> Value {
        decoder.decode(Some(text.as_bytes()), "test_type")
    }

    #[test]
    fn floats_keep_special_values() {
        assert_eq!(decode(&Decoder::Float32, "0.1"), Value::Float32(0.1));
        assert!(matches!(decode(&Decoder::Float64, "NaN"), Value::Float64(f) if f.is_nan()));
        assert_eq!(
            decode(&Decoder::Float64, "-Infinity"),
            Value::Float64(f64::NEG_INFINITY)
        );
        assert_eq!(
            decode(&Decoder::Float32, "Infinity"),
            Value::Float32(f32::INFINITY)
        );
    }

    #[test]
    fn bytea_hex_and_escape_output() {
        assert_eq!(
            decode(&Decoder::Bytes, "\\x00ff"),
            Value::Bytes(vec![0, 255])
        );
        assert_eq!(decode(&Decoder::Bytes, "\\x"), Value::Bytes(Vec::new()));
        match decode(&Decoder::Bytes, "abc\\000") {
            Value::Other(other) => assert_eq!(other.text, "abc\\000"),
            value => panic!("expected Other, got {value:?}"),
        }
    }

    #[test]
    fn arrays_of_known_types() {
        let ints = Decoder::Array(Box::new(Decoder::Int));
        assert_eq!(
            decode(&ints, "{1,NULL,3}"),
            Value::Array(vec![Value::Int(1), Value::Null, Value::Int(3)])
        );
        assert_eq!(
            decode(&ints, "{{1,2},{3,4}}"),
            Value::Array(vec![
                Value::Array(vec![Value::Int(1), Value::Int(2)]),
                Value::Array(vec![Value::Int(3), Value::Int(4)]),
            ])
        );
        assert_eq!(decode(&ints, "{}"), Value::Array(Vec::new()));

        let texts = Decoder::Array(Box::new(Decoder::Text));
        assert_eq!(
            decode(&texts, r#"{"a b",c,"NULL","x\"y\\z",""}"#),
            Value::Array(vec![
                Value::Text("a b".into()),
                Value::Text("c".into()),
                Value::Text("NULL".into()),
                Value::Text("x\"y\\z".into()),
                Value::Text(String::new()),
            ])
        );
    }

    #[test]
    fn text_that_does_not_parse_stays_as_text() {
        let ints = Decoder::Array(Box::new(Decoder::Int));
        for text in ["[0:1]={1,2}", "{1,2", "{1,2}x"] {
            match decode(&ints, text) {
                Value::Other(other) => {
                    assert_eq!(other.type_name, "test_type");
                    assert_eq!(other.text, text);
                }
                value => panic!("{text}: expected Other, got {value:?}"),
            }
        }
        assert!(matches!(decode(&Decoder::Bool, "yes"), Value::Other(_)));
        assert_eq!(Decoder::Int.decode(None, "int4"), Value::Null);
    }

    #[test]
    fn type_names() {
        assert_eq!(type_name(&Type::INT4), "int4");
        assert_eq!(type_name(&Type::INT4_ARRAY), "int4[]");
        assert_eq!(type_name(&Type::TIMESTAMPTZ), "timestamptz");
    }

    #[test]
    fn rows_affected_only_for_counting_commands() {
        assert_eq!(rows_affected("INSERT 0 1000"), Some(1000));
        assert_eq!(rows_affected("UPDATE 3"), Some(3));
        assert_eq!(rows_affected("SELECT 5"), Some(5));
        assert_eq!(rows_affected("MERGE 2"), Some(2));
        assert_eq!(rows_affected("CREATE TABLE"), None);
        assert_eq!(rows_affected("VACUUM"), None);
        assert_eq!(rows_affected(""), None);
    }
}
