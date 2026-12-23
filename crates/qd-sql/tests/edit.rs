//! Value literals, the `UPDATE` of an edited row, and the `INSERT` of a new row, the `DELETE` of
//! rows and the `SELECT` that reads rows back, by dialect.

use std::fmt::Write;

use qd_core::DbKind;
use qd_sql::{
    CellChange, CellSet, CellValue, DELETE_GROUP, EditTable, KeyValue, OutputKey, ReadCheck,
    RowEdit, TableQuery, classify, delete_rows, delete_statement, insert_row, match_filter,
    read_rows, reread_statement, split, sqlserver_insert_read, statement_count, table_select,
    update_statement, value_literal,
};

const KINDS: [DbKind; 4] = DbKind::ALL;

fn assert_literals(cases: &[(&str, &str)], kind: DbKind) {
    for (text, expected) in cases {
        assert_eq!(value_literal(text, kind), *expected, "{kind:?}: {text:?}");
    }
}

#[test]
fn postgres_literals() {
    assert_literals(
        &[
            ("", "''"),
            ("abc", "'abc'"),
            ("it's", "'it''s'"),
            ("''", "''''''"),
            ("a\\b", "E'a\\\\b'"),
            ("\\", "E'\\\\'"),
            ("it's \\", "E'it''s \\\\'"),
            ("\\'", "E'\\\\'''"),
            ("line\nnext", "'line\nnext'"),
            ("tab\tand\r\n", "'tab\tand\r\n'"),
            ("😀 ẁ", "'😀 ẁ'"),
            ("a\0b", "E'a\\000b'"),
            ("$$", "'$$'"),
            ("/* -- */", "'/* -- */'"),
            ("\"x\"", "'\"x\"'"),
        ],
        DbKind::Postgres,
    );
}

#[test]
fn mysql_literals() {
    assert_literals(
        &[
            ("", "''"),
            ("abc", "'abc'"),
            ("it's", "'it''s'"),
            ("''", "''''''"),
            ("a\\b", "_utf8mb4 X'615C62'"),
            ("\\", "_utf8mb4 X'5C'"),
            ("\\'", "_utf8mb4 X'5C27'"),
            ("line\nnext", "'line\nnext'"),
            ("tab\tand\r\n", "'tab\tand\r\n'"),
            ("😀 ẁ", "'😀 ẁ'"),
            ("a\0b", "_utf8mb4 X'610062'"),
            ("😀\\", "_utf8mb4 X'F09F98805C'"),
            ("\"x\"", "'\"x\"'"),
            ("`x`", "'`x`'"),
            ("/*! 1 */", "'/*! 1 */'"),
        ],
        DbKind::MySql,
    );
}

#[test]
fn sqlite_literals() {
    assert_literals(
        &[
            ("", "''"),
            ("abc", "'abc'"),
            ("it's", "'it''s'"),
            ("a\\b", "'a\\b'"),
            ("\\'", "'\\'''"),
            ("line\nnext", "'line\nnext'"),
            ("😀 ẁ", "'😀 ẁ'"),
            ("a\0b", "CAST(X'610062' AS TEXT)"),
            ("[x]", "'[x]'"),
        ],
        DbKind::Sqlite,
    );
}

#[test]
fn sqlserver_literals() {
    assert_literals(
        &[
            ("", "N''"),
            ("abc", "N'abc'"),
            ("it's", "N'it''s'"),
            ("a\\b", "N'a\\b'"),
            ("\\'", "N'\\'''"),
            ("line\nnext", "N'line\nnext'"),
            ("😀 ẁ", "N'😀 ẁ'"),
            ("a\0b", "N'a\0b'"),
            ("[x]", "N'[x]'"),
            ("GO", "N'GO'"),
            ("a\\\nb", "N'a\\\\\n\nb'"),
            ("a\\\r\nb", "N'a\\\\\r\n\r\nb'"),
            ("a\\\rb", "N'a\\\\\rb'"),
            ("\\\\\n", "N'\\\\\\\n\n'"),
            ("\\\n\\\n", "N'\\\\\n\n\\\\\n\n'"),
            ("\\\r\r\n", "N'\\\\\r\r\n'"),
            ("\n\\", "N'\n\\'"),
            ("\\ \n", "N'\\ \n'"),
        ],
        DbKind::SqlServer,
    );
}

const TRICKY: [&str; 18] = [
    "';",
    "'; drop table t; --",
    "\\';",
    "\\\\';",
    "\\",
    "'",
    "''';",
    "*/;",
    "/*;",
    "--;",
    "$$;",
    "$a$;",
    "\0';",
    "`;\";]",
    "x\nGO\n",
    "\\\n';",
    "\\\r\n';",
    "\\\r';",
];

/// A literal is one value: the statement holding it ends where it should, whatever the text.
#[test]
fn a_literal_never_ends_early() {
    for kind in KINDS {
        for text in TRICKY {
            let literal = value_literal(text, kind);
            let sql = format!("select {literal} as v; select 2");
            let parts: Vec<&str> = split(&sql, kind)
                .iter()
                .map(|statement| statement.text(&sql))
                .collect();
            assert_eq!(
                parts,
                [format!("select {literal} as v").as_str(), "select 2"],
                "{kind:?}: {text:?}"
            );
            assert_eq!(
                classify(parts[0], kind).verb,
                "SELECT",
                "{kind:?}: {text:?}"
            );
        }
    }
}

fn text(value: &str) -> CellValue {
    CellValue::Text(value.to_owned())
}

fn key(column: &str, type_name: &str, value: CellValue) -> KeyValue {
    KeyValue {
        column: column.to_owned(),
        type_name: type_name.to_owned(),
        value,
    }
}

fn change(column: &str, type_name: &str, old: CellValue, new: Option<&str>) -> CellChange {
    CellChange {
        column: column.to_owned(),
        type_name: type_name.to_owned(),
        old,
        new: new.map_or(CellValue::Null, text),
    }
}

fn row(schema: Option<&str>, table: &str, key: Vec<KeyValue>, changes: Vec<CellChange>) -> RowEdit {
    RowEdit {
        schema: schema.map(str::to_owned),
        table: table.to_owned(),
        key,
        changes,
    }
}

fn render(cases: &[(&str, RowEdit)], kind: DbKind) -> String {
    let mut out = String::new();
    for (name, edit) in cases {
        writeln!(out, "── {name}").unwrap();
        writeln!(out, "{}", update_statement(edit, kind)).unwrap();
        writeln!(out, "-- read back").unwrap();
        writeln!(out, "{}", reread_statement(edit, kind)).unwrap();
    }
    out
}

/// The edits every dialect gets: text and numbers, NULL both ways, a changed key, odd names.
fn common(schema: Option<&str>) -> Vec<(&'static str, RowEdit)> {
    vec![
        (
            "two cells, one was NULL",
            row(
                schema,
                "orders",
                vec![key("id", "integer", text("10481"))],
                vec![
                    change("status", "text", text("paid"), Some("shipped")),
                    change("note", "text", CellValue::Null, Some("left at reception")),
                ],
            ),
        ),
        (
            "a number",
            row(
                schema,
                "orders",
                vec![key("id", "integer", text("10478"))],
                vec![change(
                    "amount",
                    "numeric",
                    CellValue::Number("2057.40".to_owned()),
                    Some("2075.40"),
                )],
            ),
        ),
        (
            "set to NULL; empty text is not NULL",
            row(
                schema,
                "orders",
                vec![key("id", "integer", text("1"))],
                vec![
                    change("note", "text", text("x"), None),
                    change("tag", "text", CellValue::Null, Some("")),
                ],
            ),
        ),
        (
            "text that needs escaping",
            row(
                schema,
                "orders",
                vec![key("id", "integer", text("2"))],
                vec![change(
                    "note",
                    "text",
                    text("it's C:\\temp"),
                    Some("line 1\nline 2 😀"),
                )],
            ),
        ),
        (
            "the key edited: the WHERE has the old key, read back by the new",
            row(
                schema,
                "orders",
                vec![key("id", "integer", text("7"))],
                vec![change("id", "integer", text("7"), Some("8"))],
            ),
        ),
        (
            "two key columns, one edited",
            row(
                schema,
                "order_lines",
                vec![
                    key("order_id", "integer", text("10481")),
                    key("line", "integer", text("2")),
                ],
                vec![
                    change("line", "integer", text("2"), Some("3")),
                    change("qty", "integer", text("1"), Some("4")),
                ],
            ),
        ),
        (
            "names with quotes in them",
            row(
                schema,
                "we\"ird`name",
                vec![key("i\"d`", "integer", text("1"))],
                vec![change("co\"l`", "text", text("a"), Some("b"))],
            ),
        ),
        (
            "no key: matches no row",
            row(
                schema,
                "log",
                Vec::new(),
                vec![change("note", "text", CellValue::Null, Some("x"))],
            ),
        ),
    ]
}

#[test]
fn postgres_updates() {
    let mut cases = common(Some("public"));
    cases.extend([
        (
            "types without = compare as text",
            row(
                Some("public"),
                "docs",
                vec![key("id", "integer", text("1"))],
                vec![
                    change("body", "json", text("{\"a\": 1}"), Some("{\"a\": 2}")),
                    change("meta", "jsonb", text("{\"a\": 1}"), Some("{}")),
                    change("spot", "point", text("(1,2)"), Some("(2,3)")),
                    change("tags", "json[]", text("{}"), Some("{\"[]\"}")),
                    change("legacy", "pg_catalog.xml", text("<a/>"), Some("<b/>")),
                    change("rule", "jsonpath", text("$.\"a\""), Some("$.b")),
                    change("snap", "pg_snapshot", text("10:10:"), Some("11:11:")),
                ],
            ),
        ),
        (
            "types the driver cannot read compare by their own =",
            row(
                Some("public"),
                "hosts",
                vec![key("id", "integer", text("1"))],
                vec![
                    change("ip", "inet", text("0.0.0.0"), Some("::1")),
                    change("search", "tsvector", text("'a':1"), Some("b")),
                ],
            ),
        ),
        (
            "a bytea key; a bytea cell compares as bytes",
            row(
                None,
                "files",
                vec![key("hash", "bytea", CellValue::Blob(vec![0x01, 0xAB]))],
                vec![change(
                    "data",
                    "bytea",
                    CellValue::Blob(vec![0x00, 0xFF]),
                    Some("\\x01"),
                )],
            ),
        ),
    ]);
    insta::assert_snapshot!(render(&cases, DbKind::Postgres));
}

#[test]
fn mysql_updates() {
    let mut cases = common(Some("shop"));
    cases.push((
        "a varbinary key",
        row(
            None,
            "files",
            vec![key("hash", "varbinary", CellValue::Blob(vec![0x01, 0xAB]))],
            vec![change(
                "data",
                "varbinary",
                CellValue::Blob(vec![0x00, 0xFF]),
                Some("x"),
            )],
        ),
    ));
    let number = |text: &str| CellValue::Number(text.to_owned());
    cases.push((
        "a FLOAT key and a DOUBLE: the server writes the FLOAT, the DOUBLE is a number",
        row(
            None,
            "readings",
            vec![key("at", "float", number("1.67772e07"))],
            vec![
                change("at", "float", number("1.67772e07"), Some("16777300")),
                change("value", "double", number("1e-05"), Some("2e-05")),
            ],
        ),
    ));
    insta::assert_snapshot!(render(&cases, DbKind::MySql));
}

#[test]
fn sqlite_updates() {
    let mut cases = common(None);
    cases.extend([
        (
            "storage classes: numbers bare, blobs as X'…'",
            row(
                Some("main"),
                "items",
                vec![key("id", "INTEGER", CellValue::Number("3".to_owned()))],
                vec![
                    change(
                        "price",
                        "REAL",
                        CellValue::Number("-1.5e-3".to_owned()),
                        Some("2"),
                    ),
                    change(
                        "qty",
                        "INTEGER",
                        CellValue::Number("Inf".to_owned()),
                        Some("1"),
                    ),
                    change("img", "BLOB", CellValue::Blob(vec![0xCA, 0xFE]), Some("x")),
                    change("name", "", text("a\0b"), Some("c\0d")),
                ],
            ),
        ),
        (
            "a number set bare: infinity stays a REAL",
            row(
                None,
                "items",
                vec![key("id", "INTEGER", CellValue::Number("4".to_owned()))],
                vec![
                    CellChange {
                        new: CellValue::Number("9e999".to_owned()),
                        ..change("r", "REAL", CellValue::Number("-9e999".to_owned()), None)
                    },
                    change("label", "TEXT", text("Infinity"), Some("Infinity")),
                ],
            ),
        ),
        (
            "a blob key",
            row(
                None,
                "files",
                vec![key("hash", "BLOB", CellValue::Blob(Vec::new()))],
                vec![change("n", "", CellValue::Number("1".to_owned()), None)],
            ),
        ),
    ]);
    insta::assert_snapshot!(render(&cases, DbKind::Sqlite));
}

#[test]
fn sqlserver_updates() {
    let number = |text: &str| CellValue::Number(text.to_owned());
    let mut cases = common(Some("dbo"));
    cases.extend([
        (
            "text compares in a binary collation; text, ntext, xml, image through a cast",
            row(
                Some("dbo"),
                "docs",
                vec![key("code", "nvarchar(20)", text("A-1"))],
                vec![
                    change("title", "varchar(100)", text("Hello"), Some("hello")),
                    change("body", "ntext", text("x"), Some("y")),
                    change("old_body", "text", text("x"), Some("y")),
                    change("meta", "xml", text("<a/>"), Some("<b/>")),
                    change("scan", "image", CellValue::Blob(vec![0xCA, 0xFE]), None),
                    change("owner", "sysname", text("dbo"), Some("qd")),
                    change("letter", "nchar(1)", text("ä"), Some("Ä")),
                ],
            ),
        ),
        (
            "datetime and smalldatetime written as every language reads them",
            row(
                Some("dbo"),
                "events",
                vec![key("at", "datetime", text("2024-01-02 10:00:00.123"))],
                vec![
                    change("day", "datetime", text("2024-01-02"), Some("2024-02-01")),
                    change(
                        "slot",
                        "smalldatetime",
                        text("2024-01-02 10:00:00"),
                        Some("2024-01-02T11:30:00"),
                    ),
                    change(
                        "precise",
                        "datetime2(7)",
                        text("2024-01-02 10:00:00.1234567"),
                        Some("2024-01-03"),
                    ),
                    change("d", "date", text("2024-01-02"), Some("2024-01-03")),
                    change("odd", "datetime", text("02/01/2024"), Some("Jan 2 2024")),
                ],
            ),
        ),
        (
            "numbers bare, binary as 0x…, bit and uniqueidentifier",
            row(
                Some("dbo"),
                "items",
                vec![key("id", "bigint", number("-9223372036854775808"))],
                vec![
                    change("price", "decimal(10,2)", number("12.50"), Some("13")),
                    change("ratio", "float", number("1e-05"), Some("0.5")),
                    change(
                        "hash",
                        "varbinary(32)",
                        CellValue::Blob(vec![0, 0xFF]),
                        None,
                    ),
                    change("on", "bit", number("1"), Some("0")),
                    change(
                        "uid",
                        "uniqueidentifier",
                        text("6F9619FF-8B86-D011-B42D-00C04FC964FF"),
                        None,
                    ),
                ],
            ),
        ),
        (
            "a real compares as a real; a UTF-8 varchar as nvarchar; sql_variant as text",
            row(
                Some("dbo"),
                "readings",
                vec![
                    key("score", "real", number("-3.4028235e+38")),
                    key("tag", "sql_variant", text("1.50")),
                    key("code", "char(4)", text("é   ")),
                ],
                vec![
                    change("small", "real", number("1e-05"), Some("2")),
                    change("plain", "real", number("0.5"), Some("1.5e-07")),
                    change("name", "nvarchar(40)", text("漢字 😀"), Some("x")),
                    change("letter", "char(1)", text("é"), Some("e")),
                ],
            ),
        ),
        (
            "names with ] in them",
            row(
                Some("my]schema"),
                "[t]",
                vec![key("i]d", "int", number("1"))],
                vec![change("c]", "int", number("2"), Some("3"))],
            ),
        ),
    ]);
    insta::assert_snapshot!(render(&cases, DbKind::SqlServer));
}

#[test]
fn every_dialect_reads_back_by_the_new_key() {
    let edit = row(
        None,
        "t",
        vec![
            key("id", "integer", text("7")),
            key("part", "text", text("a")),
        ],
        vec![
            change("id", "integer", text("7"), Some("8")),
            change("note", "text", CellValue::Null, Some("x")),
        ],
    );
    assert_eq!(
        reread_statement(&edit, DbKind::Postgres),
        "select \"id\", \"note\" from \"t\"\nwhere \"id\" = '8' and \"part\" = 'a'"
    );
    assert_eq!(
        reread_statement(&edit, DbKind::MySql),
        "select `id`, `note` from `t`\nwhere `id` = '8' and `part` = 'a'"
    );
    assert_eq!(
        reread_statement(&edit, DbKind::SqlServer),
        "select [id], [note] from [t]\nwhere [id] = N'8' and cast([part] as nvarchar(max)) \
         collate Latin1_General_100_BIN2 = N'a'"
    );
    let no_key = row(None, "t", Vec::new(), edit.changes.clone());
    for kind in KINDS {
        assert!(reread_statement(&no_key, kind).ends_with("\nwhere 1 = 0"));
        assert!(update_statement(&no_key, kind).contains("\nwhere 1 = 0"));
    }
}

/// MySQL and MariaDB write a `FLOAT` in 6 digits and numbers their own way, so the server writes
/// both sides; a `DOUBLE` comes with all its digits and compares as a number.
#[test]
fn mysql_compares_floats_as_the_server_writes_them() {
    let number = |text: &str| CellValue::Number(text.to_owned());
    let float = |column: &str, text: &str| {
        format!(
            "cast(`{column}` as char) collate utf8mb4_bin = cast(cast('{text}' as float) as char)"
        )
    };
    let edit = row(
        None,
        "t",
        vec![
            key("f4", "float", number("1.67772e07")),
            key("f8", "double", number("1e-05")),
        ],
        vec![
            change("f4", "float", number("1.67772e07"), Some("0.2")),
            change("g4", "FLOAT", number("1e-05"), Some("1")),
            change("g8", "double", number("-1.2345e-05"), Some("1")),
        ],
    );
    assert_eq!(
        update_statement(&edit, DbKind::MySql),
        format!(
            "update `t` set `f4` = '0.2', `g4` = '1', `g8` = '1'\nwhere {} and `f8` = '1e-05' \
             and {} and `g8` = '-1.2345e-05'",
            float("f4", "1.67772e07"),
            float("g4", "1e-05"),
        )
    );
    // Read back by the new key, as the user typed it and `SET` wrote it.
    assert_eq!(
        reread_statement(&edit, DbKind::MySql),
        "select `f4`, `g4`, `g8` from `t`\nwhere `f4` = cast('0.2' as float) and `f8` = '1e-05'"
    );
    let kept = row(
        None,
        "t",
        vec![key("f4", "float", number("3.40282e38"))],
        vec![change("note", "text", CellValue::Null, Some("x"))],
    );
    assert_eq!(
        reread_statement(&kept, DbKind::MySql),
        format!(
            "select `note` from `t`\nwhere {}",
            float("f4", "3.40282e38")
        )
    );
    for kind in [DbKind::Postgres, DbKind::Sqlite, DbKind::SqlServer] {
        assert!(!update_statement(&edit, kind).contains("cast"), "{kind:?}");
        assert!(!reread_statement(&edit, kind).contains("cast"), "{kind:?}");
    }
}

/// A `FLOAT` read with every digit equals one value: the `DOUBLE` the server makes of the column is
/// that value exactly, written in full, and the key's index finds the row.
#[test]
fn mysql_compares_floats_read_in_full_by_value() {
    let full = |text: &str| CellValue::Float(text.to_owned());
    let edit = row(
        None,
        "t",
        vec![key("f4", "float", full("0.12345679"))],
        vec![
            change("g4", "float", full("1.6777216e7"), Some("1")),
            change("h4", "float", full("-0"), Some("1")),
            change("i4", "float", full("1e-45"), Some("1")),
            change("j4", "float", full("3.4028235e38"), Some("1")),
        ],
    );
    assert_eq!(
        update_statement(&edit, DbKind::MySql),
        "update `t` set `g4` = '1', `h4` = '1', `i4` = '1', `j4` = '1'\n\
         where `f4` = 1.2345679104328156e-1 and `g4` = 1.6777216e7 and `h4` = -0e0 \
         and `i4` = 1.401298464324817e-45 and `j4` = 3.4028234663852886e38"
    );
    assert_eq!(
        reread_statement(&edit, DbKind::MySql),
        "select `g4`, `h4`, `i4`, `j4` from `t`\nwhere `f4` = 1.2345679104328156e-1"
    );
    let keys = vec![
        vec![key("f4", "float", full("1.5"))],
        vec![key("f4", "float", full("0.1"))],
    ];
    assert_eq!(
        delete_statement(&edit_table(None, "t"), &keys, DbKind::MySql),
        "delete from `t`\nwhere (`f4` = 1.5e0)\nor (`f4` = 1.0000000149011612e-1)"
    );
    // The largest `FLOAT` as the grid writes it is past it as a `DOUBLE`, which the server reads
    // first; a value typed is written as typed otherwise.
    let largest = row(
        None,
        "t",
        vec![key("id", "int", number("1"))],
        vec![
            change("f4", "float", CellValue::Null, Some("3.4028235e+38")),
            change("g4", "float", CellValue::Null, Some(" -3.4028235E38")),
            change("h4", "float", CellValue::Null, Some("3.4028236e38")),
            change("i4", "float", CellValue::Null, Some("3.4028235e+38x")),
            change("f8", "double", CellValue::Null, Some("3.4028235e+38")),
        ],
    );
    assert!(
        update_statement(&largest, DbKind::MySql).starts_with(
            "update `t` set `f4` = '3.4028234e+38', `g4` = '-3.4028234e+38', \
             `h4` = '3.4028236e38', `i4` = '3.4028235e+38x', `f8` = '3.4028235e+38'\n"
        ),
        "{}",
        update_statement(&largest, DbKind::MySql)
    );
    // Not a number the server could read back: as the server writes it.
    assert_eq!(
        update_statement(
            &row(
                None,
                "t",
                vec![key("f4", "float", full("x"))],
                vec![change("n", "int", number("1"), Some("2"))]
            ),
            DbKind::MySql
        ),
        "update `t` set `n` = '2'\nwhere cast(`f4` as char) collate utf8mb4_bin = \
         cast(cast('x' as float) as char) and cast(`n` as char) collate utf8mb4_bin = '1'"
    );
}

/// What `update_statement` builds is one statement that writes, on its key, without danger.
#[test]
fn an_update_is_one_safe_write() {
    for kind in KINDS {
        for (name, edit) in common(Some("s")) {
            let sql = update_statement(&edit, kind);
            assert_eq!(split(&sql, kind).len(), 1, "{kind:?}: {name}");
            let class = classify(&sql, kind);
            assert_eq!(class.verb, "UPDATE", "{kind:?}: {name}");
            assert_eq!(class.danger, None, "{kind:?}: {name}");
            assert!(!sql.ends_with(';'), "{kind:?}: {name}");
        }
    }
}

fn number(value: &str) -> CellValue {
    CellValue::Number(value.to_owned())
}

/// Beside an `N'…'` the server reads every row of a `varchar` of a SQL collation. Text beyond ASCII
/// keeps the `N`: without it, it may turn into another row's `?`.
#[test]
fn sqlserver_finds_a_varchar_key_by_its_index() {
    let found = |type_name: &str, value: &str| {
        let edit = row(
            Some("dbo"),
            "t",
            vec![key("code", type_name, text(value))],
            vec![change("n", "int", number("1"), Some("2"))],
        );
        let update = update_statement(&edit, DbKind::SqlServer);
        let reread = reread_statement(&edit, DbKind::SqlServer);
        let of = |sql: &str| {
            let start = sql.find("[code] = ").unwrap() + "[code] = ".len();
            sql[start..].replace(" and [n] = 1", "")
        };
        assert_eq!(of(&update), of(&reread), "{type_name} {value:?}");
        let filter = match_filter(&edit.key, DbKind::SqlServer).unwrap();
        assert_eq!(of(&filter), of(&reread), "{type_name} {value:?}");
        of(&reread)
    };
    for type_name in [
        "varchar(20)",
        "varchar(max)",
        "char(8)",
        "VARCHAR(20)",
        " char (8) ",
    ] {
        for (value, expected) in [
            ("C150000", "'C150000'"),
            ("", "''"),
            ("it's", "'it''s'"),
            ("AB  ", "'AB  '"),
            ("a\\\nb", "'a\\\\\n\nb'"),
            ("\u{7f}", "'\u{7f}'"),
            ("\u{80}", "N'\u{80}'"),
            ("é", "N'é'"),
            ("日本", "N'日本'"),
            ("A-ẁ", "N'A-ẁ'"),
        ] {
            assert_eq!(found(type_name, value), expected, "{type_name}");
        }
    }
    for type_name in [
        "nvarchar(20)",
        "nchar(8)",
        "sysname",
        "uniqueidentifier",
        "date",
        "",
    ] {
        assert_eq!(found(type_name, "C150000"), "N'C150000'", "{type_name}");
    }
    assert_eq!(found("datetime", "2024-01-02"), "N'20240102'");
}

/// The key's own value, typed over: the row is read back by the new one.
#[test]
fn sqlserver_reads_back_by_a_changed_varchar_key() {
    for (new, expected) in [("A-2", "[code] = 'A-2'"), ("Ẅ", "[code] = N'Ẅ'")] {
        let edit = row(
            None,
            "t",
            vec![key("code", "varchar(20)", text("A-1"))],
            vec![change("code", "varchar(20)", text("A-1"), Some(new))],
        );
        let reread = reread_statement(&edit, DbKind::SqlServer);
        assert!(reread.ends_with(expected), "{reread}");
        let update = update_statement(&edit, DbKind::SqlServer);
        assert!(
            update.contains(&format!("set [code] = N'{new}'\nwhere [code] = 'A-1' and ")),
            "{update}"
        );
    }
}

#[test]
fn a_foreign_key_as_where_text() {
    let cases: Vec<(&str, Vec<KeyValue>)> = vec![
        ("a number", vec![key("id", "int8", number("42"))]),
        ("a negative one", vec![key("id", "int4", number("-7"))]),
        (
            "two columns",
            vec![
                key("customer_id", "bigint", number("42")),
                key("id", "bigint", number("3")),
            ],
        ),
        ("text", vec![key("code", "varchar(20)", text("it's A-1"))]),
        (
            "text of digits",
            vec![key("code", "varchar(10)", text("042"))],
        ),
        (
            "a decimal",
            vec![key("rate", "numeric(10,2)", number("12.50"))],
        ),
        ("a single float", vec![key("ratio", "real", number("0.1"))]),
        ("a float", vec![key("ratio", "float", number("1e-05"))]),
        ("not a number", vec![key("ratio", "float8", number("NaN"))]),
        (
            "a date",
            vec![key("day", "datetime", text("2024-01-02 10:00:00"))],
        ),
        (
            "bytes",
            vec![key("hash", "binary(2)", CellValue::Blob(vec![0x00, 0xFF]))],
        ),
        ("an odd name", vec![key("a\"b`c]d e", "int", number("1"))]),
    ];
    let mut out = String::new();
    for kind in KINDS {
        writeln!(out, "── {kind:?}").unwrap();
        for (name, key) in &cases {
            writeln!(out, "{name}: {}", match_filter(key, kind).unwrap()).unwrap();
        }
    }
    insta::assert_snapshot!(out);
}

/// `MATCH SIMPLE`: one `NULL` in the key, and it points at nothing.
#[test]
fn a_key_with_null_matches_nothing() {
    for kind in KINDS {
        assert_eq!(match_filter(&[], kind), None, "{kind:?}");
        let null = || key("b", "varchar(20)", CellValue::Null);
        let one = || key("a", "int", number("1"));
        assert_eq!(match_filter(&[null()], kind), None, "{kind:?}");
        assert_eq!(match_filter(&[one(), null()], kind), None, "{kind:?}");
        assert_eq!(match_filter(&[null(), one()], kind), None, "{kind:?}");
        let empty = key("b", "varchar(20)", text(""));
        assert!(match_filter(&[one(), empty], kind).is_some(), "{kind:?}");
        let word = key("b", "varchar(20)", text("NULL"));
        assert!(match_filter(&[word], kind).is_some(), "{kind:?}");
    }
}

/// The text goes into the WHERE field, which takes it whatever the value.
#[test]
fn the_where_field_takes_any_key() {
    for kind in KINDS {
        for value in TRICKY {
            for type_name in ["varchar(20)", "nvarchar(20)", "char(4)", "text"] {
                let key = [
                    key("a", type_name, text(value)),
                    key("b;--", "int", number("1")),
                ];
                let query = TableQuery {
                    namespace: Some("s".to_owned()),
                    relation: "t".to_owned(),
                    filter: match_filter(&key, kind).unwrap(),
                    order: String::new(),
                };
                let select = table_select(&query, kind)
                    .unwrap_or_else(|error| panic!("{kind:?} {type_name} {value:?}: {error:?}"));
                assert_eq!(split(&select.sql, kind).len(), 1, "{kind:?}: {value:?}");
            }
        }
    }
}

fn edit_table(schema: Option<&str>, table: &str) -> EditTable {
    EditTable {
        schema: schema.map(str::to_owned),
        table: table.to_owned(),
    }
}

fn set(column: &str, type_name: &str, value: CellValue) -> CellSet {
    CellSet {
        column: column.to_owned(),
        type_name: type_name.to_owned(),
        value,
    }
}

fn ids(type_name: &str, values: &[&str]) -> Vec<Vec<KeyValue>> {
    values
        .iter()
        .map(|value| vec![key("id", type_name, number(value))])
        .collect()
}

/// New rows, deleted rows and rows read back, as a save writes them on `kind`.
fn render_rows(kind: DbKind, schema: Option<&str>) -> String {
    let orders = edit_table(schema, "orders");
    let lines = edit_table(schema, "order_lines");
    let codes = edit_table(schema, "codes");
    let two = vec![
        vec![
            key("order_id", "integer", number("10481")),
            key("line", "integer", number("2")),
        ],
        vec![
            key("order_id", "integer", number("10481")),
            key("line", "integer", number("3")),
        ],
    ];
    let words = vec![
        vec![key("code", "varchar(10)", text("ab'c"))],
        vec![key("code", "varchar(10)", text("ẁ"))],
    ];
    let mut out = String::new();
    let mut put = |name: &str, sql: String| writeln!(out, "── {name}\n{sql}").unwrap();
    put(
        "delete one row",
        delete_statement(&orders, &ids("integer", &["10426"]), kind),
    );
    put(
        "delete rows by a key of one column",
        delete_statement(&orders, &ids("integer", &["10425", "10426"]), kind),
    );
    put(
        "delete rows by a key of two columns",
        delete_statement(&lines, &two, kind),
    );
    put(
        "delete rows by a text key",
        delete_statement(&codes, &words, kind),
    );
    put(
        "read rows back by key",
        read_rows(
            &orders,
            &["id".into(), "status".into()],
            &two[..1],
            None,
            kind,
        ),
    );
    put(
        "read a new row back with the WHERE of a table tab",
        read_rows(
            &orders,
            &["id".into(), "status".into()],
            &ids("integer", &["7"]),
            Some(" status = 'paid' -- only paid "),
            kind,
        ),
    );
    let cells = [
        set("customer_id", "integer", text("4")),
        set("subtotal", "numeric", text("120")),
        set("note", "text", CellValue::Null),
    ];
    put(
        "insert the cells set",
        insert_row(&orders, &cells, &[], kind),
    );
    // SQL Server keeps the key with `OUTPUT … INTO` (`sqlserver_rows`).
    let key: &[String] = match kind {
        DbKind::SqlServer => &[],
        _ => &["id".into()],
    };
    put(
        "insert with RETURNING the key",
        insert_row(&orders, &cells, key, kind),
    );
    put("insert every default", insert_row(&orders, &[], key, kind));
    out
}

#[test]
fn postgres_rows() {
    insta::assert_snapshot!(render_rows(DbKind::Postgres, Some("public")));
}

#[test]
fn mysql_rows() {
    let mut out = render_rows(DbKind::MySql, Some("shop"));
    let floats = vec![
        vec![key("id", "float", number("1.5"))],
        vec![key("id", "float", number("2.5"))],
    ];
    writeln!(
        out,
        "── a FLOAT key compares as the server writes it\n{}",
        delete_statement(&edit_table(None, "t"), &floats, DbKind::MySql)
    )
    .unwrap();
    insta::assert_snapshot!(out);
}

#[test]
fn sqlite_rows() {
    insta::assert_snapshot!(render_rows(DbKind::Sqlite, Some("main")));
}

#[test]
fn sqlserver_rows() {
    let mut out = render_rows(DbKind::SqlServer, Some("dbo"));
    let reals = vec![
        vec![key("id", "real", number("1.5"))],
        vec![key("id", "real", number("2.5"))],
    ];
    writeln!(
        out,
        "── a real key is cast\n{}",
        delete_statement(&edit_table(None, "t"), &reals, DbKind::SqlServer)
    )
    .unwrap();
    let key = [OutputKey {
        column: "id".into(),
        type_name: "int".into(),
        collation: None,
    }];
    let cells = [
        set("customer_id", "int", text("4")),
        set("note", "nvarchar(40)", text("gift")),
    ];
    let table = edit_table(Some("dbo"), "orders");
    let columns = ["id".to_owned(), "note".to_owned()];
    writeln!(
        out,
        "── insert, then read back by the key OUTPUT keeps\n{}",
        sqlserver_insert_read(&table, &cells, &key, &columns, Some("note <> 'x'"))
    )
    .unwrap();
    let two = [
        OutputKey {
            column: "code".into(),
            type_name: "varchar(10)".into(),
            collation: Some("Latin1_General_100_CS_AS".into()),
        },
        OutputKey {
            column: "line".into(),
            type_name: "int".into(),
            collation: None,
        },
    ];
    writeln!(
        out,
        "── every default; a key of two columns, one with its collation\n{}",
        sqlserver_insert_read(&table, &[], &two, &columns, None)
    )
    .unwrap();
    insta::assert_snapshot!(out);
}

#[test]
fn deletes_go_in_groups_of_500() {
    let values: Vec<String> = (1..=1_201).map(|id| id.to_string()).collect();
    let values: Vec<&str> = values.iter().map(String::as_str).collect();
    let keys = ids("bigint", &values);
    for kind in KINDS {
        let deletes = delete_rows(&edit_table(Some("s"), "t"), &keys, kind);
        let ranges: Vec<_> = deletes.iter().map(|delete| delete.rows.clone()).collect();
        assert_eq!(ranges, [0..500, 500..1_000, 1_000..1_201], "{kind:?}");
        assert_eq!(DELETE_GROUP, 500);
        assert!(deletes[0].sql.contains(" in (1, 2, 3, "), "{kind:?}");
        assert!(deletes[2].sql.ends_with(", 1201)"), "{kind:?}");
        for delete in &deletes {
            let class = classify(&delete.sql, kind);
            assert_eq!(class.read, ReadCheck::NotARead, "{kind:?}");
            assert_eq!(statement_count(&delete.sql, kind), 1, "{kind:?}");
        }
    }
    assert!(delete_rows(&edit_table(None, "t"), &[], DbKind::Postgres).is_empty());
}

/// Keys of any text, and a WHERE text ending in a comment, stay one statement.
#[test]
fn rows_of_any_key_stay_one_statement() {
    for kind in KINDS {
        let table = edit_table(Some("s;--"), "t]`\"");
        for value in TRICKY {
            let keys = vec![
                vec![key("a", "varchar(20)", text(value))],
                vec![key("a", "varchar(20)", text("x"))],
            ];
            let delete = delete_statement(&table, &keys, kind);
            assert_eq!(statement_count(&delete, kind), 1, "{kind:?}: {value:?}");
            let read = read_rows(&table, &["a".into()], &keys, Some("a <> 'b' --"), kind);
            assert_eq!(statement_count(&read, kind), 1, "{kind:?}: {value:?}");
            assert_eq!(classify(&read, kind).read, ReadCheck::Reads, "{kind:?}");
            let cells = [set("a", "varchar(20)", text(value))];
            let insert = insert_row(&table, &cells, &["a".into()], kind);
            assert_eq!(statement_count(&insert, kind), 1, "{kind:?}: {value:?}");
        }
    }
}
