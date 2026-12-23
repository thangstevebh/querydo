//! The bundled SQLite. Values follow the storage class of each cell, not the declared type.

use super::Suite;

pub const SUITE: Suite = Suite {
    setup: &[
        "create temporary table qd_types (id integer primary key,
            i integer, r real, n numeric, dec decimal(10, 2), t text, bl blob, d date,
            ts datetime, js text, b boolean)",
        r#"insert into qd_types values
            (1, -9223372036854775808, -1.7976931348623157e308, -12.50, '0.00', '', x'',
             '0001-01-01', '0001-01-01 00:00:00', '{}', false),
            (2, 9223372036854775807, 1.7976931348623157e308, '123456789012345678901234567890',
             12.5, 'Łódź plaża 😀 漢字 «»', x'00ff7f80', '9999-12-31',
             '9999-12-31 23:59:59.999999',
             json('{"a": {"b": {"c": [1, [2, [3, {"d": null, "e": "x\"y"}]]]}}}'), true),
            (3, 0, 5e-324, 'abc', 0.1, 'line1' || char(10) || 'line2' || char(9) || 'tab'
             || char(13) || char(10), x'00', '2000-02-29', '2000-02-29 12:00:00.000001', '"x"',
             null),
            (4, null, 9e999, -0.0, -9e999, ' sp ', x'61', null, null, null, 2),
            (5, null, null, null, null, null, null, null, null, null, null)"#,
    ],
    table: "qd_types",
    columns: &["i", "r", "n", "dec", "t", "bl", "d", "ts", "js", "b"],
    as_text: |column| format!("cast({column} as text)"),
    differs: &[
        (
            "r",
            "qd-export writes floats as PostgreSQL does, the shortest digits that read back the \
             same and Infinity; SQLite writes up to 17 digits and Inf",
        ),
        ("dec", "as r: the cell holds -9e999 as a REAL"),
        (
            "bl",
            "binary is \\x hex, as bytea; the server's text is raw bytes",
        ),
    ],
};
