//! The statements of a copy of tables, by dialect.

use std::fmt::Write;

use qd_core::{DbKind, Row, Value};
use qd_sql::{
    INSERT_BYTES, INSERT_ROWS, InsertTarget, ReadCheck, TokenKind, ValueInserts, advance_sequence,
    advance_sequences, classify, copy_select, copy_settings, identity_writes, rows_in, split,
    tokenize,
};

fn target(columns: &[&str]) -> InsertTarget {
    InsertTarget {
        schema: Some("my \"s]`".to_owned()),
        table: "t".to_owned(),
        columns: columns.iter().map(|&column| column.to_owned()).collect(),
    }
}

fn inserts(columns: &[&str], types: &[&str], rows: &[Row], kind: DbKind) -> Vec<(String, usize)> {
    let types: Vec<String> = types.iter().map(|&name| name.to_owned()).collect();
    ValueInserts::new(&target(columns), &types, rows, kind)
        .map(|insert| (insert.sql, insert.rows))
        .collect()
}

#[test]
fn statements_by_dialect() {
    let mut out = String::new();
    let columns = [
        ("id", "int"),
        ("a\"b`c]d", "float unsigned"),
        ("f", "FLOAT(7,3)"),
        ("d", "double"),
    ];
    for kind in DbKind::ALL {
        writeln!(out, "── {kind:?}").unwrap();
        for setting in copy_settings(kind) {
            writeln!(out, "{setting}").unwrap();
        }
        writeln!(out, "{}", copy_select("my \"s]`", "t", &columns, kind)).unwrap();
        writeln!(out, "{}", rows_in("s", &["a", "b\"`]"], kind)).unwrap();
    }
    writeln!(out, "{}", advance_sequence(&target(&[]), "it's \"id\"")).unwrap();
    insta::assert_snapshot!(out);
}

#[test]
fn each_is_one_statement() {
    for kind in DbKind::ALL {
        for setting in copy_settings(kind) {
            assert_eq!(split(setting, kind).len(), 1, "{setting}");
        }
        let select = copy_select("s;", "t--", &[("a;", "int")], kind);
        assert_eq!(split(&select, kind).len(), 1, "{select}");
        assert_eq!(classify(&select, kind).read, ReadCheck::Reads, "{select}");
        let rows = rows_in("s;", &["t/*", "';"], kind);
        assert_eq!(split(&rows, kind).len(), 1, "{rows}");
        assert_eq!(classify(&rows, kind).read, ReadCheck::Reads, "{rows}");
    }
}

#[test]
fn values_keep_their_kind() {
    let row = vec![
        Value::Int(1),
        Value::Bytes(vec![0, 255, 16]),
        Value::Null,
        Value::Text("it's \\ ok".to_owned()),
    ];
    let mut out = String::new();
    for kind in [DbKind::MySql, DbKind::Sqlite, DbKind::SqlServer] {
        for (sql, rows) in inserts(
            &["id", "photo", "n", "note"],
            &["int", "varbinary", "int", "varchar"],
            &[row.clone(), row.clone()],
            kind,
        ) {
            writeln!(out, "{kind:?}, {rows} rows: {sql}").unwrap();
        }
    }
    insta::assert_snapshot!(out);
}

#[test]
fn rows_are_split_by_count() {
    let rows: Vec<Row> = (0..2_500)
        .map(|n| vec![Value::Int(n), Value::Null])
        .collect();
    let counts = |kind| -> Vec<usize> {
        inserts(&["a", "b"], &["int", "int"], &rows, kind)
            .iter()
            .map(|(_, rows)| *rows)
            .collect()
    };
    assert_eq!(counts(DbKind::MySql), [INSERT_ROWS, INSERT_ROWS, 500]);
    assert_eq!(counts(DbKind::SqlServer), [500; 5]);
    assert!(inserts(&["a"], &["int"], &[], DbKind::MySql).is_empty());
}

#[test]
fn rows_are_split_by_size_and_none_is_lost() {
    let wide = INSERT_BYTES / 3;
    let rows: Vec<Row> = (0..7)
        .map(|n| vec![Value::Int(n), Value::Text("x".repeat(wide))])
        .chain([vec![
            Value::Int(7),
            Value::Text("x".repeat(INSERT_BYTES * 2)),
        ]])
        .collect();
    let sent = inserts(&["id", "note"], &["int", "text"], &rows, DbKind::MySql);
    let counts: Vec<usize> = sent.iter().map(|(_, rows)| *rows).collect();
    assert_eq!(counts, [2, 2, 2, 1, 1]);
    let mut ids = Vec::new();
    for (sql, _) in &sent {
        assert!(sql.len() <= INSERT_BYTES || sql.matches("),\n(").count() == 0);
        ids.extend(
            tokenize(sql, DbKind::MySql)
                .into_iter()
                .filter(|token| token.kind == TokenKind::Number)
                .map(|token| sql[token.range].parse::<i64>().unwrap()),
        );
    }
    assert_eq!(ids, (0..8).collect::<Vec<_>>());
}

#[test]
fn only_postgres_moves_sequences_and_only_of_numbers() {
    let target = target(&[]);
    let columns = [
        ("id", "bigint"),
        ("small", "smallint"),
        ("exact", "numeric(10,0)"),
        ("label", "text"),
        ("at", "timestamp with time zone"),
        ("ratio", "double precision"),
    ];
    let moved: Vec<String> = ["id", "small", "exact"]
        .map(|name| advance_sequence(&target, name))
        .to_vec();
    for kind in DbKind::ALL {
        let expected = if kind == DbKind::Postgres {
            moved.clone()
        } else {
            Vec::new()
        };
        assert_eq!(
            advance_sequences(&target, &columns, kind),
            expected,
            "{kind:?}"
        );
        assert!(advance_sequences(&target, &[], kind).is_empty());
    }
}

#[test]
fn only_sqlserver_is_told_before_identity_values() {
    for kind in DbKind::ALL {
        let writes = identity_writes(&target(&["id"]), kind);
        if kind == DbKind::SqlServer {
            let table = "[my \"s]]`].[t]";
            assert_eq!(
                writes,
                Some(["ON", "OFF"].map(|to| format!("SET IDENTITY_INSERT {table} {to}")))
            );
        } else {
            assert_eq!(writes, None, "{kind:?}");
        }
    }
}
