//! Columns and their values, from the text protocol or the binary one.

use mysql_async::consts::{ColumnFlags, ColumnType};
use qd_core::{Column, ColumnOrigin, OtherValue, Value};

/// The `binary` pseudo charset: the bytes are not text.
const BINARY: u16 = 63;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Decoder {
    Int,
    UInt,
    Bit,
    Decimal,
    Float32,
    Float64,
    Date,
    /// With the digits after the seconds the column has.
    Time(u8),
    Timestamp(u8),
    Json,
    Text,
    Bytes,
    Other(String),
}

pub(crate) fn column(column: &mysql_async::Column) -> (Column, Decoder) {
    let (type_name, decoder) = describe(
        column.column_type(),
        column.flags(),
        column.character_set(),
        column.decimals(),
    );
    (
        Column {
            name: column.name_str().into_owned(),
            type_name: type_name.clone(),
            nullable: Some(!column.flags().contains(ColumnFlags::NOT_NULL_FLAG)),
            origin: origin(column),
        },
        match decoder {
            Some(decoder) => decoder,
            None => Decoder::Other(type_name),
        },
    )
}

/// The table column the server names; MariaDB names a CTE or a derived table as if it were a table.
fn origin(column: &mysql_async::Column) -> Option<ColumnOrigin> {
    let relation = column.org_table_str();
    let name = column.org_name_str();
    if relation.is_empty() || name.is_empty() {
        return None;
    }
    Some(ColumnOrigin::Named {
        namespace: column.schema_str().into_owned(),
        relation: relation.into_owned(),
        column: name.into_owned(),
    })
}

/// The type name as the server would write it, without length or precision (the column
/// definition does not carry the declared type), and how to decode its values.
fn describe(
    ty: ColumnType,
    flags: ColumnFlags,
    charset: u16,
    decimals: u8,
) -> (String, Option<Decoder>) {
    use ColumnType::*;
    let binary = charset == BINARY;
    let unsigned = flags.contains(ColumnFlags::UNSIGNED_FLAG);
    let integer = |name: &str| {
        if unsigned {
            (format!("{name} unsigned"), Some(Decoder::UInt))
        } else {
            (name.to_owned(), Some(Decoder::Int))
        }
    };
    let string = |text: &str, bytes: &str| {
        if binary {
            (bytes.to_owned(), Some(Decoder::Bytes))
        } else {
            (text.to_owned(), Some(Decoder::Text))
        }
    };
    match ty {
        MYSQL_TYPE_TINY => integer("tinyint"),
        MYSQL_TYPE_SHORT => integer("smallint"),
        MYSQL_TYPE_INT24 => integer("mediumint"),
        MYSQL_TYPE_LONG => integer("int"),
        MYSQL_TYPE_LONGLONG => integer("bigint"),
        MYSQL_TYPE_YEAR => ("year".to_owned(), Some(Decoder::Int)),
        MYSQL_TYPE_BIT => ("bit".to_owned(), Some(Decoder::Bit)),
        MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => {
            ("decimal".to_owned(), Some(Decoder::Decimal))
        }
        MYSQL_TYPE_FLOAT => ("float".to_owned(), Some(Decoder::Float32)),
        MYSQL_TYPE_DOUBLE => ("double".to_owned(), Some(Decoder::Float64)),
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => ("date".to_owned(), Some(Decoder::Date)),
        MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => ("time".to_owned(), Some(Decoder::Time(decimals))),
        MYSQL_TYPE_DATETIME | MYSQL_TYPE_DATETIME2 => {
            ("datetime".to_owned(), Some(Decoder::Timestamp(decimals)))
        }
        MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_TIMESTAMP2 => {
            ("timestamp".to_owned(), Some(Decoder::Timestamp(decimals)))
        }
        MYSQL_TYPE_JSON => ("json".to_owned(), Some(Decoder::Json)),
        MYSQL_TYPE_NULL => ("null".to_owned(), Some(Decoder::Text)),
        MYSQL_TYPE_GEOMETRY => ("geometry".to_owned(), Some(Decoder::Bytes)),
        // ENUM and SET columns arrive as STRING with a flag.
        _ if flags.contains(ColumnFlags::ENUM_FLAG) => ("enum".to_owned(), Some(Decoder::Text)),
        _ if flags.contains(ColumnFlags::SET_FLAG) => ("set".to_owned(), Some(Decoder::Text)),
        MYSQL_TYPE_ENUM => ("enum".to_owned(), Some(Decoder::Text)),
        MYSQL_TYPE_SET => ("set".to_owned(), Some(Decoder::Text)),
        MYSQL_TYPE_STRING => string("char", "binary"),
        MYSQL_TYPE_VAR_STRING | MYSQL_TYPE_VARCHAR => string("varchar", "varbinary"),
        MYSQL_TYPE_TINY_BLOB => string("tinytext", "tinyblob"),
        MYSQL_TYPE_BLOB => string("text", "blob"),
        MYSQL_TYPE_MEDIUM_BLOB => string("mediumtext", "mediumblob"),
        MYSQL_TYPE_LONG_BLOB => string("longtext", "longblob"),
        MYSQL_TYPE_VECTOR => ("vector".to_owned(), None),
        MYSQL_TYPE_TYPED_ARRAY | MYSQL_TYPE_UNKNOWN => (format!("type {}", ty as u8), None),
    }
}

impl Decoder {
    /// Never fails: a value that does not parse becomes [`Value::Other`] with the text as sent.
    pub(crate) fn decode(&self, value: mysql_async::Value) -> Value {
        use mysql_async::Value as Sent;
        // The text protocol sends every value as bytes; the others come from the binary one,
        // which sends `YEAR` as unsigned and `FLOAT` in full.
        let bytes = match value {
            Sent::NULL => return Value::Null,
            Sent::Bytes(bytes) => bytes,
            Sent::Int(n) if *self == Self::UInt => {
                return u64::try_from(n).map_or(Value::Int(n), Value::UInt);
            }
            Sent::Int(n) => return Value::Int(n),
            Sent::UInt(n) if *self == Self::Int => {
                return i64::try_from(n).map_or(Value::UInt(n), Value::Int);
            }
            Sent::UInt(n) => return Value::UInt(n),
            Sent::Float(n) => return Value::Float32(n),
            Sent::Double(n) => return Value::Float64(n),
            Sent::Date(year, month, day, hour, minute, second, micros) => {
                let date = format!("{year:04}-{month:02}-{day:02}");
                return match self {
                    Self::Date => Value::Date(date),
                    Self::Timestamp(decimals) => Value::Timestamp(format!(
                        "{date} {hour:02}:{minute:02}:{second:02}{}",
                        fraction(micros, *decimals)
                    )),
                    _ => other(
                        self.name(),
                        format!(
                            "{date} {hour:02}:{minute:02}:{second:02}{}",
                            fraction(micros, 6)
                        ),
                    ),
                };
            }
            Sent::Time(negative, days, hours, minutes, seconds, micros) => {
                let decimals = match self {
                    Self::Time(decimals) => *decimals,
                    _ => 6,
                };
                let text = format!(
                    "{}{:02}:{minutes:02}:{seconds:02}{}",
                    if negative { "-" } else { "" },
                    days * 24 + u32::from(hours),
                    fraction(micros, decimals)
                );
                return match self {
                    Self::Time(_) => Value::Time(text),
                    _ => other(self.name(), text),
                };
            }
        };
        match self {
            Self::Bytes => Value::Bytes(bytes),
            Self::Bit => match bit(&bytes) {
                Some(n) => Value::UInt(n),
                None => other("bit", hex(&bytes)),
            },
            Self::Other(name) => other(name, hex(&bytes)),
            Self::Text => text(bytes, Value::Text),
            Self::Json => text(bytes, Value::Json),
            _ => match String::from_utf8(bytes) {
                Ok(text) => self.parse(text),
                Err(error) => other(self.name(), hex(error.as_bytes())),
            },
        }
    }

    fn parse(&self, text: String) -> Value {
        let parsed = match self {
            Self::Int => text.parse().ok().map(Value::Int),
            Self::UInt => text.parse().ok().map(Value::UInt),
            Self::Float32 => text.parse().ok().map(Value::Float32),
            Self::Float64 => text.parse().ok().map(Value::Float64),
            Self::Decimal => return Value::Decimal(text),
            Self::Date => return Value::Date(text),
            Self::Time(_) => return Value::Time(text),
            Self::Timestamp(_) => return Value::Timestamp(text),
            _ => None,
        };
        parsed.unwrap_or_else(|| other(self.name(), text))
    }

    fn name(&self) -> &str {
        match self {
            Self::Int => "integer",
            Self::UInt => "unsigned integer",
            Self::Bit => "bit",
            Self::Decimal => "decimal",
            Self::Float32 => "float",
            Self::Float64 => "double",
            Self::Date => "date",
            Self::Time(_) => "time",
            Self::Timestamp(_) => "datetime",
            Self::Json => "json",
            Self::Text => "text",
            Self::Bytes => "bytes",
            Self::Other(name) => name,
        }
    }
}

/// Text in a column whose charset is not `binary`. While the session's charsets stay `utf8mb4` the
/// server never sends invalid UTF-8; keep the bytes if it ever does.
fn text(bytes: Vec<u8>, make: fn(String) -> Value) -> Value {
    match String::from_utf8(bytes) {
        Ok(text) => make(text),
        Err(error) => Value::Bytes(error.into_bytes()),
    }
}

/// The digits after the seconds, as many as the column has: the server writes no more in text.
/// Past 6, the column does not say how many (an expression): those of the value, as the server
/// writes them.
fn fraction(micros: u32, decimals: u8) -> String {
    match decimals {
        0 => String::new(),
        1..=6 => format!(".{micros:06}")[..=usize::from(decimals)].to_owned(),
        _ if micros == 0 => String::new(),
        _ => format!(".{micros:06}"),
    }
}

/// `BIT(n)` arrives as big-endian bytes, up to 8 of them.
fn bit(bytes: &[u8]) -> Option<u64> {
    (bytes.len() <= 8).then(|| bytes.iter().fold(0, |n, byte| (n << 8) | u64::from(*byte)))
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(2 + bytes.len() * 2);
    text.push_str("\\x");
    for byte in bytes {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

fn other(type_name: &str, text: String) -> Value {
    Value::Other(Box::new(OtherValue {
        type_name: type_name.to_owned(),
        text,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(text: &[u8]) -> mysql_async::Value {
        mysql_async::Value::Bytes(text.to_vec())
    }

    #[test]
    fn type_names_follow_type_flags_and_charset() {
        use ColumnType::*;
        use Decoder::*;
        let check = |ty, flags, charset, name: &str, decoder| {
            let (type_name, found) = describe(ty, flags, charset, 0);
            assert_eq!((type_name.as_str(), found), (name, Some(decoder)), "{name}");
        };
        let none = ColumnFlags::empty();
        check(MYSQL_TYPE_LONG, none, BINARY, "int", Int);
        check(
            MYSQL_TYPE_LONGLONG,
            ColumnFlags::UNSIGNED_FLAG,
            BINARY,
            "bigint unsigned",
            UInt,
        );
        check(MYSQL_TYPE_VAR_STRING, none, 45, "varchar", Text);
        check(MYSQL_TYPE_VAR_STRING, none, BINARY, "varbinary", Bytes);
        check(MYSQL_TYPE_BLOB, none, 224, "text", Text);
        check(MYSQL_TYPE_BLOB, none, BINARY, "blob", Bytes);
        check(MYSQL_TYPE_STRING, ColumnFlags::ENUM_FLAG, 45, "enum", Text);
        check(MYSQL_TYPE_STRING, ColumnFlags::SET_FLAG, 45, "set", Text);
        check(MYSQL_TYPE_STRING, none, BINARY, "binary", Bytes);
        check(
            MYSQL_TYPE_TIMESTAMP,
            none,
            BINARY,
            "timestamp",
            Timestamp(0),
        );
        check(MYSQL_TYPE_NEWDECIMAL, none, BINARY, "decimal", Decimal);
        check(MYSQL_TYPE_JSON, none, BINARY, "json", Json);
        assert_eq!(
            describe(MYSQL_TYPE_VECTOR, none, BINARY, 0),
            ("vector".to_owned(), None)
        );
    }

    #[test]
    fn values_keep_the_server_text() {
        assert_eq!(Decoder::Int.decode(bytes(b"-128")), Value::Int(-128));
        assert_eq!(
            Decoder::UInt.decode(bytes(b"18446744073709551615")),
            Value::UInt(u64::MAX)
        );
        assert_eq!(
            Decoder::Decimal.decode(bytes(b"12.50")),
            Value::Decimal("12.50".into())
        );
        assert_eq!(Decoder::Float32.decode(bytes(b"0.1")), Value::Float32(0.1));
        assert_eq!(
            Decoder::Float64.decode(bytes(b"1e308")),
            Value::Float64(1e308)
        );
        assert_eq!(
            Decoder::Date.decode(bytes(b"0000-00-00")),
            Value::Date("0000-00-00".into())
        );
        assert_eq!(
            Decoder::Time(0).decode(bytes(b"-838:59:59")),
            Value::Time("-838:59:59".into())
        );
        assert_eq!(Decoder::Bit.decode(bytes(&[0x02, 0xaa])), Value::UInt(682));
        assert_eq!(
            Decoder::Text.decode(bytes(&[0x61, 0xff])),
            Value::Bytes(vec![0x61, 0xff])
        );
        assert_eq!(Decoder::Int.decode(mysql_async::Value::NULL), Value::Null);
        assert_eq!(
            Decoder::Int.decode(bytes(b"x")),
            other("integer", "x".to_owned())
        );
        assert_eq!(
            Decoder::Other("vector".into()).decode(bytes(&[0, 0, 0x80, 0x3f])),
            other("vector", "\\x0000803f".to_owned())
        );
    }

    #[test]
    fn binary_values_read_as_the_server_writes_them() {
        use mysql_async::Value::{Date, Float, Int, Time, UInt};
        assert_eq!(Decoder::Int.decode(UInt(2024)), Value::Int(2024));
        assert_eq!(Decoder::Int.decode(UInt(u64::MAX)), Value::UInt(u64::MAX));
        assert_eq!(Decoder::UInt.decode(Int(7)), Value::UInt(7));
        assert_eq!(Decoder::UInt.decode(Int(-1)), Value::Int(-1));
        assert_eq!(
            Decoder::Float32.decode(Float(16_777_216.0)),
            Value::Float32(16_777_216.0)
        );
        let datetime = Date(2024, 2, 30, 3, 4, 5, 120_000);
        assert_eq!(
            Decoder::Date.decode(Date(0, 0, 0, 0, 0, 0, 0)),
            Value::Date("0000-00-00".into())
        );
        assert_eq!(
            Decoder::Timestamp(0).decode(datetime.clone()),
            Value::Timestamp("2024-02-30 03:04:05".into())
        );
        assert_eq!(
            Decoder::Timestamp(3).decode(datetime.clone()),
            Value::Timestamp("2024-02-30 03:04:05.120".into())
        );
        assert_eq!(
            Decoder::Timestamp(6).decode(Date(2024, 1, 2, 0, 0, 0, 0)),
            Value::Timestamp("2024-01-02 00:00:00.000000".into())
        );
        assert_eq!(
            Decoder::Timestamp(31).decode(datetime),
            Value::Timestamp("2024-02-30 03:04:05.120000".into())
        );
        assert_eq!(
            Decoder::Time(0).decode(Time(true, 34, 22, 59, 59, 0)),
            Value::Time("-838:59:59".into())
        );
        assert_eq!(
            Decoder::Time(2).decode(Time(false, 0, 1, 2, 3, 450_000)),
            Value::Time("01:02:03.45".into())
        );
        assert_eq!(
            Decoder::Text.decode(Time(false, 0, 1, 2, 3, 0)),
            other("text", "01:02:03.000000".into())
        );
    }
}
