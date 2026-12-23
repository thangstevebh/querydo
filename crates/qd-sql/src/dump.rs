use std::fmt::Write as _;

use qd_core::{DbKind, Value, value_text};

use crate::InsertTarget;
use crate::edit::{
    base_type, hex, is_plain_number, literal_text, mysql_float_text, mysql_hex_text, quoted,
    sqlite_hex_text, value_literal,
};

/// `INSERT INTO "public"."orders" ("id", "status") VALUES`, for rows written by
/// [`push_dump_value`]. `overriding` lets PostgreSQL take values for a
/// `GENERATED ALWAYS AS IDENTITY` column.
pub fn dump_head(target: &InsertTarget, overriding: bool, kind: DbKind) -> String {
    let columns: Vec<String> = target
        .columns
        .iter()
        .map(|column| quoted(column, kind))
        .collect();
    format!(
        "INSERT INTO {} ({}) {}VALUES",
        table(target, kind),
        columns.join(", "),
        if overriding {
            "OVERRIDING SYSTEM VALUE "
        } else {
            ""
        }
    )
}

/// SQL Server: lets `INSERT`s give values for the table's identity column, or no longer. No
/// trailing `;`.
pub fn identity_insert(target: &InsertTarget, on: bool) -> String {
    format!(
        "SET IDENTITY_INSERT {} {}",
        table(target, DbKind::SqlServer),
        if on { "ON" } else { "OFF" }
    )
}

/// PostgreSQL: moves the sequence of an identity or serial `column` past the largest value in the
/// table, as `INSERT`s that give values leave it behind. A sequence starts at 1 unless told
/// otherwise, so it goes no lower. No trailing `;`.
pub fn move_sequence(target: &InsertTarget, column: &str) -> String {
    let kind = DbKind::Postgres;
    let table = table(target, kind);
    let max = format!("max({})", quoted(column, kind));
    format!(
        "SELECT setval(pg_get_serial_sequence({}, {}), greatest({max}, 1), \
         coalesce({max}, 0) > 0) FROM {table}",
        value_literal(&table, kind),
        value_literal(column, kind),
    )
}

/// Adds `value` to `out` as the `INSERT` of an export writes it: a column of type `type_name`, the
/// server's name for it, stores the same value again.
pub fn push_dump_value(out: &mut String, value: &Value, type_name: &str, kind: DbKind) {
    match value {
        Value::Null => out.push_str("NULL"),
        Value::Bool(true) if kind == DbKind::Postgres => out.push_str("true"),
        Value::Bool(false) if kind == DbKind::Postgres => out.push_str("false"),
        Value::Bool(yes) => out.push(if *yes { '1' } else { '0' }),
        Value::Int(number) => {
            let _ = write!(out, "{number}");
        }
        Value::UInt(number) => {
            let _ = write!(out, "{number}");
        }
        Value::Decimal(text) if is_plain_number(text) => out.push_str(text),
        Value::Float32(_) | Value::Float64(_) => push_float(out, value, kind),
        Value::Bytes(bytes) => push_bytes(out, bytes, kind),
        Value::Other(other) => match binary(&other.text, type_name, kind) {
            Some(digits) if kind == DbKind::MySql => {
                let _ = write!(out, "X'{digits}'");
            }
            Some(digits) => {
                let _ = write!(out, "0x{digits}");
            }
            None => out.push_str(&text_literal(&other.text, type_name, kind)),
        },
        value => {
            let mut scratch = String::new();
            let text = value_text(value, &mut scratch);
            out.push_str(&text_literal(text, type_name, kind));
        }
    }
}

/// `mysql`, `mariadb` and `sqlite3` read CR LF in a file as LF, in a string too.
fn text_literal(text: &str, type_name: &str, kind: DbKind) -> String {
    match kind {
        DbKind::MySql if text.contains("\r\n") => mysql_hex_text(text),
        DbKind::Sqlite if text.contains("\r\n") => sqlite_hex_text(text),
        _ => literal_text(text, type_name, kind),
    }
}

fn push_float(out: &mut String, value: &Value, kind: DbKind) {
    let mut scratch = String::new();
    let text = value_text(value, &mut scratch);
    let whole = !text.contains(['.', 'e']);
    match (kind, text) {
        (DbKind::Sqlite, "Infinity") => out.push_str("9e999"),
        (DbKind::Sqlite, "-Infinity") => out.push_str("-9e999"),
        (DbKind::Sqlite, "NaN") => out.push_str("NULL"),
        (_, "Infinity" | "-Infinity" | "NaN") => out.push_str(&value_literal(text, kind)),
        // Bare, it is the integer 0.
        (DbKind::Postgres, "-0") => out.push_str("'-0'"),
        (DbKind::MySql, "-0") => out.push_str("-0e0"),
        (DbKind::MySql, text) if matches!(value, Value::Float32(_)) => {
            out.push_str(mysql_float_text(text).unwrap_or(text));
        }
        // Without an exponent it is a decimal, which the server converts, and `-0` the integer 0.
        (DbKind::SqlServer, text) if !text.contains('e') => {
            let _ = write!(out, "{text}e0");
        }
        // A column without a type would keep an integer.
        (DbKind::Sqlite, text) if whole => {
            let _ = write!(out, "{text}.0");
        }
        (_, text) => out.push_str(text),
    }
}

fn push_bytes(out: &mut String, bytes: &[u8], kind: DbKind) {
    let digits = hex(bytes);
    let _ = match kind {
        DbKind::Postgres => write!(
            out,
            "{}::bytea",
            value_literal(&format!("\\x{digits}"), kind)
        ),
        DbKind::MySql | DbKind::Sqlite => write!(out, "X'{digits}'"),
        DbKind::SqlServer => write!(out, "0x{digits}"),
    };
}

/// The hex digits of a value that came as bytes: SQL Server's CLR types, MySQL types without a
/// decoder.
fn binary<'a>(text: &'a str, type_name: &str, kind: DbKind) -> Option<&'a str> {
    let digits = match kind {
        DbKind::SqlServer if base_type(type_name) != "sql_variant" => text.strip_prefix("0x")?,
        DbKind::MySql => text.strip_prefix("\\x")?,
        _ => return None,
    };
    let hex = digits.len().is_multiple_of(2) && digits.bytes().all(|b| b.is_ascii_hexdigit());
    hex.then_some(digits)
}

pub(crate) fn table(target: &InsertTarget, kind: DbKind) -> String {
    match &target.schema {
        Some(schema) => format!("{}.{}", quoted(schema, kind), quoted(&target.table, kind)),
        None => quoted(&target.table, kind),
    }
}
