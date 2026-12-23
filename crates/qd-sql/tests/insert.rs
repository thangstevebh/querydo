//! The multi-row `INSERT`s of an import, by dialect.

use std::fmt::Write;

use qd_core::DbKind;
use qd_sql::{
    INSERT_BYTES, INSERT_ROWS, InsertTarget, SQLSERVER_INSERT_VALUES, classify, insert_statements,
    rows_per_insert, split, value_literal,
};

fn target(schema: Option<&str>, table: &str, columns: &[&str]) -> InsertTarget {
    InsertTarget {
        schema: schema.map(str::to_owned),
        table: table.to_owned(),
        columns: columns.iter().map(|column| (*column).to_owned()).collect(),
    }
}

fn row(cells: &[Option<&str>]) -> Vec<Option<String>> {
    cells.iter().map(|cell| cell.map(str::to_owned)).collect()
}

fn numbered(count: usize) -> Vec<Vec<Option<String>>> {
    (1..=count).map(|n| vec![Some(n.to_string())]).collect()
}

fn sample() -> Vec<Vec<Option<String>>> {
    vec![
        row(&[Some("1"), Some("paid"), Some("64.50")]),
        row(&[Some("2"), None, Some("")]),
        row(&[Some("3"), Some("it's"), Some("a\\b")]),
        row(&[Some("4"), Some("line\nnext"), Some("😀 ẁ")]),
    ]
}

#[test]
fn every_dialect_writes_rows_in_order() {
    let target = target(Some("public"), "orders", &["id", "status", "note"]);
    let mut out = String::new();
    for kind in DbKind::ALL {
        let statements = insert_statements(&target, &sample(), kind);
        assert_eq!(statements.len(), 1, "{kind:?}");
        assert_eq!(statements[0].rows, 4, "{kind:?}");
        let _ = writeln!(out, "-- {kind:?}\n{}\n", statements[0].sql);
    }
    insta::assert_snapshot!("dialects", out);
}

#[test]
fn names_are_quoted_and_escaped() {
    let cases = [
        (
            DbKind::Postgres,
            "insert into \"a\"\"b\".\"t x\" (\"c\"\"d\")\nvalues ('1')",
        ),
        (
            DbKind::MySql,
            "insert into `a\"b`.`t x` (`c\"d`)\nvalues ('1')",
        ),
        (
            DbKind::Sqlite,
            "insert into \"a\"\"b\".\"t x\" (\"c\"\"d\")\nvalues ('1')",
        ),
        (
            DbKind::SqlServer,
            "insert into [a\"b].[t x] ([c\"d])\nvalues (N'1')",
        ),
    ];
    let target = target(Some("a\"b"), "t x", &["c\"d"]);
    for (kind, expected) in cases {
        let statements = insert_statements(&target, &[row(&[Some("1")])], kind);
        assert_eq!(statements[0].sql, expected, "{kind:?}");
    }
    let brackets = target_without_schema("a]b", &["`x`"]);
    let sql = &insert_statements(&brackets, &[row(&[None])], DbKind::SqlServer)[0].sql;
    assert_eq!(sql, "insert into [a]]b] ([`x`])\nvalues (NULL)");
    let sql = &insert_statements(&brackets, &[row(&[None])], DbKind::MySql)[0].sql;
    assert_eq!(sql, "insert into `a]b` (```x```)\nvalues (NULL)");
}

fn target_without_schema(table: &str, columns: &[&str]) -> InsertTarget {
    target(None, table, columns)
}

#[test]
fn null_and_empty_text_differ() {
    let target = target_without_schema("t", &["a", "b"]);
    for kind in DbKind::ALL {
        let sql = &insert_statements(&target, &[row(&[None, Some("")])], kind)[0].sql;
        let empty = value_literal("", kind);
        assert!(
            sql.ends_with(&format!("values (NULL, {empty})")),
            "{kind:?}: {sql}"
        );
    }
}

#[test]
fn the_text_null_is_a_string() {
    let target = target_without_schema("t", &["a"]);
    for kind in DbKind::ALL {
        let sql = &insert_statements(&target, &[row(&[Some("NULL")])], kind)[0].sql;
        let literal = value_literal("NULL", kind);
        assert!(sql.ends_with(&format!("({literal})")), "{kind:?}: {sql}");
    }
}

#[test]
fn no_rows_no_statement() {
    let target = target_without_schema("t", &["a"]);
    for kind in DbKind::ALL {
        assert!(insert_statements(&target, &[], kind).is_empty(), "{kind:?}");
    }
}

#[test]
fn a_thousand_rows_per_statement() {
    let target = target_without_schema("t", &["n"]);
    for kind in DbKind::ALL {
        for (count, expected) in [
            (1, vec![1]),
            (999, vec![999]),
            (INSERT_ROWS, vec![INSERT_ROWS]),
            (INSERT_ROWS + 1, vec![INSERT_ROWS, 1]),
            (2_500, vec![1_000, 1_000, 500]),
        ] {
            let statements = insert_statements(&target, &numbered(count), kind);
            let sizes: Vec<usize> = statements.iter().map(|insert| insert.rows).collect();
            assert_eq!(sizes, expected, "{kind:?}, {count} rows");
        }
    }
}

#[test]
fn sql_server_statements_hold_a_thousand_values() {
    for (columns, rows) in [
        (1, 1_000),
        (2, 500),
        (3, 333),
        (5, 200),
        (7, 142),
        (20, 50),
        (999, 1),
        (1_000, 1),
        (1_001, 1),
        (4_096, 1),
    ] {
        assert_eq!(
            rows_per_insert(DbKind::SqlServer, columns),
            rows,
            "{columns} columns"
        );
        assert!(rows * columns <= SQLSERVER_INSERT_VALUES || rows == 1);
    }
    assert_eq!(rows_per_insert(DbKind::SqlServer, 0), INSERT_ROWS);
    for kind in DbKind::ALL {
        if kind != DbKind::SqlServer {
            for columns in [1, 5, 1_001] {
                assert_eq!(rows_per_insert(kind, columns), INSERT_ROWS, "{kind:?}");
            }
        }
    }

    let names: Vec<String> = (0..5).map(|n| format!("c{n}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let five = target_without_schema("t", &names);
    let rows: Vec<Vec<Option<String>>> = (0..1_001).map(|n| vec![Some(n.to_string()); 5]).collect();
    let sizes = |kind| -> Vec<usize> {
        insert_statements(&five, &rows, kind)
            .iter()
            .map(|insert| insert.rows)
            .collect()
    };
    assert_eq!(sizes(DbKind::SqlServer), [200, 200, 200, 200, 200, 1]);
    assert_eq!(sizes(DbKind::MySql), [1_000, 1]);
}

#[test]
fn rows_keep_their_order_across_statements() {
    let target = target_without_schema("t", &["n"]);
    let statements = insert_statements(&target, &numbered(2_001), DbKind::Postgres);
    let numbers: Vec<Vec<usize>> = statements
        .iter()
        .map(|insert| {
            let values = insert.sql.split_once("values ").unwrap().1;
            values
                .split(",\n")
                .map(|value| value.trim_matches(['(', ')', '\'']).parse().unwrap())
                .collect()
        })
        .collect();
    let expected: Vec<Vec<usize>> = vec![
        (1..=1_000).collect(),
        (1_001..=2_000).collect(),
        vec![2_001],
    ];
    assert_eq!(numbers, expected);
}

#[test]
fn long_rows_start_a_new_statement_before_the_byte_limit() {
    let target = target_without_schema("t", &["text"]);
    let cell = "x".repeat(INSERT_BYTES / 3);
    let rows: Vec<_> = (0..7).map(|_| vec![Some(cell.clone())]).collect();
    for kind in DbKind::ALL {
        let statements = insert_statements(&target, &rows, kind);
        let sizes: Vec<usize> = statements.iter().map(|insert| insert.rows).collect();
        assert_eq!(sizes, [2, 2, 2, 1], "{kind:?}");
        for insert in &statements {
            assert!(insert.sql.len() <= INSERT_BYTES, "{kind:?}");
        }
    }
}

#[test]
fn a_row_longer_than_the_limit_goes_alone() {
    let target = target_without_schema("t", &["text"]);
    let rows = vec![
        vec![Some("a".to_owned())],
        vec![Some("x".repeat(INSERT_BYTES + 10))],
        vec![Some("b".to_owned())],
    ];
    let statements = insert_statements(&target, &rows, DbKind::MySql);
    let sizes: Vec<usize> = statements.iter().map(|insert| insert.rows).collect();
    assert_eq!(sizes, [1, 1, 1]);
    assert!(statements[1].sql.len() > INSERT_BYTES);
}

#[test]
fn each_statement_is_one_insert() {
    let target = target(Some("s"), "t;x", &["a;", "b"]);
    let rows = vec![
        row(&[Some("1; drop table t"), Some("'); delete from t; --")]),
        row(&[Some("/*"), Some("*/ --")]),
        row(&[Some("$$"), Some("GO")]),
    ];
    for kind in DbKind::ALL {
        let statements = insert_statements(&target, &rows, kind);
        for insert in &statements {
            let pieces = split(&insert.sql, kind);
            assert_eq!(pieces.len(), 1, "{kind:?}: {}", insert.sql);
            let class = classify(&insert.sql, kind);
            assert_eq!(class.verb, "INSERT", "{kind:?}");
            assert!(class.danger.is_none(), "{kind:?}");
        }
    }
}
