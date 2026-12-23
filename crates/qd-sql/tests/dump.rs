//! The `INSERT`s of an export, by dialect.

use std::fmt::Write;

use qd_core::{DbKind, OtherValue, Value};
use qd_sql::{
    InsertTarget, classify, dump_head, identity_insert, move_sequence, push_dump_value, split,
};

fn dump(value: &Value, type_name: &str, kind: DbKind) -> String {
    let mut out = String::new();
    push_dump_value(&mut out, value, type_name, kind);
    out
}

fn other(type_name: &str, text: &str) -> Value {
    Value::Other(Box::new(OtherValue {
        type_name: type_name.to_owned(),
        text: text.to_owned(),
    }))
}

fn target(schema: Option<&str>, table: &str, columns: &[&str]) -> InsertTarget {
    InsertTarget {
        schema: schema.map(str::to_owned),
        table: table.to_owned(),
        columns: columns.iter().map(|&column| column.to_owned()).collect(),
    }
}

#[test]
fn values_by_dialect() {
    let text = |text: &str| Value::Text(text.to_owned());
    let cases = [
        ("null", Value::Null, "text"),
        ("true", Value::Bool(true), "bool"),
        ("false", Value::Bool(false), "bit"),
        ("least integer", Value::Int(i64::MIN), "bigint"),
        ("largest unsigned", Value::UInt(u64::MAX), "bigint unsigned"),
        ("year 0", Value::Int(0), "year"),
        ("year 0, unsigned", Value::UInt(0), "YEAR"),
        ("year 2024", Value::Int(2024), "year"),
        ("decimal", Value::Decimal("-12.50".to_owned()), "numeric"),
        ("decimal NaN", Value::Decimal("NaN".to_owned()), "numeric"),
        ("whole float", Value::Float64(5.0), "float8"),
        ("float", Value::Float64(0.1), "float8"),
        ("small float", Value::Float64(1e-5), "float8"),
        (
            "large float",
            Value::Float64(1.7976931348623157e308),
            "float8",
        ),
        ("zero", Value::Float64(0.0), "float8"),
        ("minus zero", Value::Float64(-0.0), "float8"),
        ("single float", Value::Float32(0.1), "real"),
        ("largest single float", Value::Float32(f32::MAX), "real"),
        ("least single float", Value::Float32(f32::MIN), "real"),
        ("infinity", Value::Float64(f64::INFINITY), "float8"),
        ("minus infinity", Value::Float32(f32::NEG_INFINITY), "real"),
        ("not a number", Value::Float64(f64::NAN), "float8"),
        ("text", text("it's"), "text"),
        ("empty text", text(""), "text"),
        ("the word NULL", text("NULL"), "text"),
        ("a backslash", text("c:\\x\\\ny"), "text"),
        ("CR LF", text("it's\r\n"), "text"),
        ("LF and a lone CR", text("a\n\rb"), "text"),
        ("CR LF of another type", other("xml", "<a>\r\n</a>"), "xml"),
        ("bytes", Value::Bytes(vec![0x00, 0xFF]), "bytea"),
        ("no bytes", Value::Bytes(Vec::new()), "bytea"),
        ("date", Value::Date("2024-01-02".to_owned()), "date"),
        (
            "datetime",
            Value::Timestamp("2024-01-02 10:00:00.123".to_owned()),
            "datetime",
        ),
        (
            "array",
            Value::Array(vec![Value::Int(1), Value::Null, text("a b")]),
            "text[]",
        ),
        (
            "json",
            Value::Json("{\"a\": \"x\\\"y\"}".to_owned()),
            "json",
        ),
        ("CLR type", other("hierarchyid", "0x58"), "hierarchyid"),
        ("odd hex", other("hierarchyid", "0x5"), "hierarchyid"),
        ("variant", other("sql_variant", "0x58"), "sql_variant"),
        ("vector", other("vector", "\\x0000803f"), "vector"),
    ];
    let mut out = String::new();
    for kind in DbKind::ALL {
        writeln!(out, "── {kind:?}").unwrap();
        for (name, value, type_name) in &cases {
            writeln!(out, "{name}: {}", dump(value, type_name, kind)).unwrap();
        }
    }
    insta::assert_snapshot!(out);
}

#[test]
fn statements_by_dialect() {
    let target = target(Some("my \"s]`"), "t", &["id", "a\"b`c]d"]);
    let mut out = String::new();
    for kind in DbKind::ALL {
        writeln!(out, "{kind:?}: {}", dump_head(&target, false, kind)).unwrap();
    }
    writeln!(out, "{}", dump_head(&target, true, DbKind::Postgres)).unwrap();
    writeln!(out, "{}", identity_insert(&target, true)).unwrap();
    writeln!(out, "{}", identity_insert(&target, false)).unwrap();
    writeln!(out, "{}", move_sequence(&target, "id")).unwrap();
    writeln!(out, "{}", move_sequence(&target, "it's")).unwrap();
    insta::assert_snapshot!(out);
}

/// Whatever the value, the statement holding it is one `INSERT`.
#[test]
fn a_value_never_ends_the_statement() {
    const TRICKY: [&str; 16] = [
        "';",
        "'; drop table t; --",
        "\\';",
        "\\",
        "\\\n';",
        "'",
        "*/;",
        "/*;",
        "--;",
        "$$;",
        "\0';",
        "`;\";]",
        "x\nGO\n",
        "0x58;",
        "\\x00';",
        "); delete from t; --",
    ];
    for kind in DbKind::ALL {
        let head = dump_head(&target(None, "t", &["a", "b"]), false, kind);
        for text in TRICKY {
            let owned = || text.to_owned();
            for value in [
                Value::Text(owned()),
                Value::Decimal(owned()),
                Value::Date(owned()),
                Value::Json(owned()),
                Value::Uuid(owned()),
                Value::Array(vec![Value::Text(owned())]),
                Value::Bytes(text.as_bytes().to_vec()),
                other("hierarchyid", text),
            ] {
                let value = dump(&value, "hierarchyid", kind);
                let sql = format!("{head}\n  ({value}, 1),\n  ({value}, 2);\nselect 1");
                let parts = split(&sql, kind);
                assert_eq!(parts.len(), 2, "{kind:?}: {sql}");
                let class = classify(parts[0].text(&sql), kind);
                assert_eq!(class.verb, "INSERT", "{kind:?}: {sql}");
            }
        }
    }
}
