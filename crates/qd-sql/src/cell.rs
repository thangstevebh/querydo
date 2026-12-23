//! Values of a result as a statement compares and sets them: the server's text, by its name for
//! the column's type.

use qd_core::{DbKind, Value, value_text};

use crate::CellValue;

/// `bytea`, `blob`, `binary`, `varbinary`, `bit`, geometry: shown as bytes, which typed text does
/// not give back.
pub fn is_binary_type(type_name: &str, kind: DbKind) -> bool {
    match kind {
        DbKind::Postgres => type_name == "bytea",
        DbKind::MySql => matches!(
            type_name,
            "bit"
                | "geometry"
                | "binary"
                | "varbinary"
                | "tinyblob"
                | "blob"
                | "mediumblob"
                | "longblob"
                | "vector"
        ),
        DbKind::Sqlite => type_name.to_ascii_uppercase().contains("BLOB"),
        // The driver names lengths: `varbinary(16)`, `binary(8)` for a `rowversion`.
        DbKind::SqlServer => {
            type_name == "image"
                || ["binary(", "varbinary("]
                    .iter()
                    .any(|prefix| type_name.starts_with(prefix))
                || is_clr(type_name, kind)
        }
    }
}

/// SQL Server's `sql_variant`: each value keeps a type of its own, which typed text cannot carry.
pub fn is_mixed_type(type_name: &str, kind: DbKind) -> bool {
    kind == DbKind::SqlServer && type_name == "sql_variant"
}

/// A SQL Server CLR type, which the driver shows as its bytes in hex: `hierarchyid`, `geometry`,
/// `geography`, or a user's `schema.type`.
fn is_clr(type_name: &str, kind: DbKind) -> bool {
    kind == DbKind::SqlServer
        && (matches!(type_name, "hierarchyid" | "geometry" | "geography")
            || type_name.contains('.'))
}

/// The server's text for a value, as `WHERE` compares it. With `exact_floats`, a MySQL `FLOAT` came
/// with every digit and compares by value.
pub fn cell_value(
    value: Option<&Value>,
    type_name: &str,
    exact_floats: bool,
    kind: DbKind,
) -> CellValue {
    let mut scratch = String::new();
    match value {
        None | Some(Value::Null) => CellValue::Null,
        Some(Value::Bytes(bytes)) => CellValue::Blob(bytes.clone()),
        Some(value @ Value::Float32(_)) if exact_floats && kind == DbKind::MySql => {
            CellValue::Float(float_text(value_text(value, &mut scratch), kind))
        }
        Some(value @ (Value::Float32(_) | Value::Float64(_))) => {
            CellValue::Number(float_text(value_text(value, &mut scratch), kind))
        }
        Some(Value::Int(year)) if is_year(type_name, kind) => {
            CellValue::Number(format!("{year:04}"))
        }
        Some(Value::UInt(year)) if is_year(type_name, kind) => {
            CellValue::Number(format!("{year:04}"))
        }
        Some(value @ (Value::Int(_) | Value::UInt(_) | Value::Decimal(_))) => {
            CellValue::Number(value_text(value, &mut scratch).to_owned())
        }
        // A `hierarchyid` key compares with its bytes.
        Some(Value::Other(other)) if is_clr(type_name, kind) => {
            match other.text.strip_prefix("0x").and_then(unhex) {
                Some(bytes) => CellValue::Blob(bytes),
                None => CellValue::Text(other.text.clone()),
            }
        }
        Some(value) => CellValue::Text(value_text(value, &mut scratch).to_owned()),
    }
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect()
}

/// The text typed into a cell, as `SET` writes it. The grid shows a SQLite `REAL` infinity as
/// `Infinity`, which SQLite would keep as text, and MySQL's year 0000 as `0`, which the server
/// reads as 2000. A new row has no old value: there the column's type decides.
pub fn new_value(
    new: Option<&str>,
    old: Option<&Value>,
    type_name: &str,
    kind: DbKind,
) -> CellValue {
    let old_float = match old {
        Some(old) => matches!(old, Value::Float32(_) | Value::Float64(_)),
        None => kind == DbKind::Sqlite && number_affinity(type_name),
    };
    match new {
        None => CellValue::Null,
        Some(text @ ("Infinity" | "-Infinity")) if kind == DbKind::Sqlite && old_float => {
            CellValue::Number(float_text(text, kind))
        }
        Some(text)
            if is_year(type_name, kind)
                && (1..4).contains(&text.len())
                && text.bytes().all(|b| b == b'0') =>
        {
            CellValue::Text("0000".to_owned())
        }
        Some(text) => CellValue::Text(text.to_owned()),
    }
}

/// A SQLite column whose declared type stores a number written as one: neither text nor blob
/// affinity, by SQLite's rules for the type's name.
fn number_affinity(type_name: &str) -> bool {
    let name = type_name.to_ascii_uppercase();
    let text = ["CHAR", "CLOB", "TEXT"]
        .iter()
        .any(|part| name.contains(part));
    let blob = name.trim().is_empty() || name.contains("BLOB");
    name.contains("INT") || !(text || blob)
}

/// A MySQL or MariaDB `YEAR`: written in four digits, since `'0'` is the year 2000.
fn is_year(type_name: &str, kind: DbKind) -> bool {
    kind == DbKind::MySql && type_name.eq_ignore_ascii_case("year")
}

/// `value_text` writes floats as PostgreSQL does. MySQL's own text, which `WHERE` compares
/// with, has no `+` in the exponent: `3.40282e38`. SQLite reads a number literal too large for a
/// `REAL` as infinity and has no name for it.
fn float_text(text: &str, kind: DbKind) -> String {
    match (kind, text) {
        (DbKind::MySql, text) => text.replace("e+", "e"),
        (DbKind::Sqlite, "Infinity") => "9e999".to_owned(),
        (DbKind::Sqlite, "-Infinity") => "-9e999".to_owned(),
        (DbKind::Postgres | DbKind::Sqlite | DbKind::SqlServer, text) => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_keep_the_servers_text() {
        let pg = DbKind::Postgres;
        assert_eq!(
            cell_value(Some(&Value::Null), "", true, pg),
            CellValue::Null
        );
        assert_eq!(cell_value(None, "", true, pg), CellValue::Null);
        assert_eq!(
            cell_value(Some(&Value::Bytes(vec![0, 255])), "", true, pg),
            CellValue::Blob(vec![0, 255])
        );
        assert_eq!(
            cell_value(Some(&Value::Int(-5)), "", true, DbKind::Sqlite),
            CellValue::Number("-5".into())
        );
        assert_eq!(
            cell_value(Some(&Value::Bool(true)), "", true, pg),
            CellValue::Text("true".into())
        );
        assert_eq!(
            cell_value(Some(&Value::Float32(3.40282e38)), "", true, pg),
            CellValue::Number("3.40282e+38".into())
        );
        assert_eq!(
            cell_value(Some(&Value::Float32(3.40282e38)), "", false, DbKind::MySql),
            CellValue::Number("3.40282e38".into())
        );
        assert_eq!(
            cell_value(Some(&Value::Float32(3.4028235e38)), "", true, DbKind::MySql),
            CellValue::Float("3.4028235e38".into())
        );
        assert_eq!(
            cell_value(Some(&Value::Float64(0.1)), "", true, DbKind::MySql),
            CellValue::Number("0.1".into())
        );
        assert_eq!(
            cell_value(
                Some(&Value::Float64(f64::NEG_INFINITY)),
                "",
                true,
                DbKind::Sqlite
            ),
            CellValue::Number("-9e999".into())
        );
        assert_eq!(
            cell_value(Some(&Value::Float64(f64::INFINITY)), "", true, pg),
            CellValue::Number("Infinity".into())
        );
    }

    /// A CLR value is its bytes in hex; a key compares with them, so `0x` stays a literal.
    #[test]
    fn a_clr_key_compares_by_its_bytes() {
        let other = |text: &str| {
            Value::Other(Box::new(qd_core::OtherValue {
                type_name: "hierarchyid".into(),
                text: text.into(),
            }))
        };
        let sql = DbKind::SqlServer;
        assert_eq!(
            cell_value(Some(&other("0x5BA33D80")), "hierarchyid", true, sql),
            CellValue::Blob(vec![0x5B, 0xA3, 0x3D, 0x80])
        );
        assert_eq!(
            cell_value(Some(&other("0x")), "hierarchyid", true, sql),
            CellValue::Blob(Vec::new())
        );
        for odd in ["0x5", "0xZZ", "5BA3", "0xé1"] {
            assert_eq!(
                cell_value(Some(&other(odd)), "hierarchyid", true, sql),
                CellValue::Text(odd.into()),
                "{odd}"
            );
        }
        assert_eq!(
            cell_value(Some(&other("1.50")), "sql_variant", true, sql),
            CellValue::Text("1.50".into())
        );
    }

    #[test]
    fn years_are_written_in_four_digits() {
        let mysql = DbKind::MySql;
        assert_eq!(
            cell_value(Some(&Value::Int(0)), "year", true, mysql),
            CellValue::Number("0000".into())
        );
        assert_eq!(
            cell_value(Some(&Value::UInt(2024)), "YEAR", true, mysql),
            CellValue::Number("2024".into())
        );
        assert_eq!(
            cell_value(Some(&Value::Int(0)), "int", true, mysql),
            CellValue::Number("0".into())
        );
        assert_eq!(
            cell_value(Some(&Value::Int(0)), "year", true, DbKind::Postgres),
            CellValue::Number("0".into())
        );
        let year = |text| new_value(Some(text), Some(&Value::Int(0)), "year", mysql);
        for zeros in ["0", "00", "000"] {
            assert_eq!(year(zeros), CellValue::Text("0000".into()), "{zeros}");
        }
        for text in ["0000", "5", "2024", "", "0x"] {
            assert_eq!(year(text), CellValue::Text(text.into()), "{text}");
        }
        assert_eq!(new_value(None, None, "year", mysql), CellValue::Null);
    }

    #[test]
    fn infinity_is_set_as_a_number_over_a_sqlite_float() {
        let sqlite = DbKind::Sqlite;
        let float = Value::Float64(1.5);
        assert_eq!(
            new_value(Some("Infinity"), Some(&float), "REAL", sqlite),
            CellValue::Number("9e999".into())
        );
        assert_eq!(
            new_value(Some("-Infinity"), Some(&Value::Float32(0.0)), "", sqlite),
            CellValue::Number("-9e999".into())
        );
        for old in [Value::Null, Value::Int(1), Value::Text("x".into())] {
            assert_eq!(
                new_value(Some("Infinity"), Some(&old), "REAL", sqlite),
                CellValue::Text("Infinity".into()),
                "{old:?}"
            );
        }
        assert_eq!(
            new_value(Some("infinity"), Some(&float), "REAL", sqlite),
            CellValue::Text("infinity".into())
        );
        assert_eq!(
            new_value(Some("Infinity"), Some(&float), "float8", DbKind::Postgres),
            CellValue::Text("Infinity".into())
        );
    }

    /// SQLite's type name says whether `Infinity` is a number.
    #[test]
    fn a_new_row_writes_infinity_by_the_columns_type() {
        let sqlite = DbKind::Sqlite;
        for type_name in [
            "REAL",
            "DOUBLE PRECISION",
            "DECIMAL(10,2)",
            "BIGINT",
            "date",
        ] {
            assert_eq!(
                new_value(Some("Infinity"), None, type_name, sqlite),
                CellValue::Number("9e999".into()),
                "{type_name}"
            );
        }
        for type_name in ["TEXT", "VARCHAR(10)", "BLOB", ""] {
            assert_eq!(
                new_value(Some("-Infinity"), None, type_name, sqlite),
                CellValue::Text("-Infinity".into()),
                "{type_name}"
            );
        }
        assert_eq!(
            new_value(Some("Infinity"), None, "float8", DbKind::Postgres),
            CellValue::Text("Infinity".into())
        );
    }

    #[test]
    fn a_dot_makes_a_clr_type_on_sql_server_alone() {
        assert!(is_binary_type("dbo.Money", DbKind::SqlServer));
        assert!(!is_binary_type("public.money", DbKind::Postgres));
    }
}
