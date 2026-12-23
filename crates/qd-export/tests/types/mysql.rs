//! MySQL 8.4 and MariaDB 11.8, and MySQL 8.0 and MariaDB 10.11 of the version matrix.

use std::env;

use super::Suite;

pub const SUITE: Suite = Suite {
    setup: &[
        // Fixed session settings, so the text does not depend on the server's defaults.
        "set time_zone = '+00:00'",
        "set sql_mode = 'STRICT_TRANS_TABLES,NO_ENGINE_SUBSTITUTION'",
        "create temporary table qd_types (id int primary key,
            i1 tinyint, i2 smallint, i3 mediumint, i4 int, i8 bigint, u8 bigint unsigned,
            num decimal(65, 30), f4 float, f8 double, bt bit(64), b boolean,
            ch char(4), vc varchar(20), t text, en enum('a', 'b'), st set('x', 'y'),
            bn binary(4), vb varbinary(8), bl blob,
            d date, dt datetime(6), ts timestamp(6) null, tm time(6), y year, js json)
            character set utf8mb4",
        r#"insert into qd_types values
            (1, -128, -32768, -8388608, -2147483648, -9223372036854775808, 0,
             -99999999999999999999999999999999999.999999999999999999999999999999, -3.40282e38, -1.7976931348623157e308, b'0', false,
             '', '', '', 'a', '', x'00000000', x'', x'',
             '0001-01-01', '0001-01-01 00:00:00', '1970-01-01 00:00:01', '-838:59:59', 1901,
             '{}'),
            (2, 127, 32767, 8388607, 2147483647, 9223372036854775807, 18446744073709551615,
             99999999999999999999999999999999999.999999999999999999999999999999, 3.40282e38, 1.7976931348623157e308, b'1111111111111111111111111111111111111111111111111111111111111111', true,
             'ẅ', 'x"y,z', 'Łódź plaża 😀 漢字 «»', 'b', 'x,y', x'00ff7f80', x'00ff', x'f09f9880',
             '9999-12-31', '9999-12-31 23:59:59.999999', '2038-01-19 03:14:07.999999',
             '838:59:59', 2155,
             '{"a": {"b": {"c": [1, [2, [3, {"d": null, "e": "x\\"y"}]]]}}}'),
            (3, 0, 0, 0, 0, 0, 1, 0.000000000000000000000000000001, 1.17549e-38, 2.2250738585072014e-308, b'1', null,
             'é', ' sp ', 'line1\nline2\ttab\r\n', null, '', x'61', x'61ff62', x'00',
             '2000-02-29', '2000-02-29 12:00:00.000001', '2000-02-29 12:00:00.000001',
             '00:00:00.000001', 0, '"x"'),
            (4, null, null, null, null, null, null, null, null, null, null, null, null, null,
             null, null, null, null, null, null, null, null, null, null, null, null)"#,
        // Numbers the engine writes another way than the server: `1e-05` for `0.00001`.
        "insert into qd_types (id, f4, f8) values
            (5, 0.00001, 0.00001), (6, -0.000012345, -0.000012345), (7, 1234567, 1234567),
            (8, 16777217, 16777217), (9, 0.1234567, 0.1234567)",
    ],
    table: "qd_types",
    columns: &[
        "i1", "i2", "i3", "i4", "i8", "u8", "num", "f4", "f8", "bt", "b", "ch", "vc", "t", "en",
        "st", "bn", "vb", "bl", "d", "dt", "ts", "tm", "y", "js",
    ],
    as_text: |column| format!("cast({column} as char)"),
    differs: &[
        (
            "f4",
            "qd-export writes floats as PostgreSQL does, with e+38 where MySQL writes e38; \
             same digits",
        ),
        ("f8", "as f4"),
        ("bt", "BIT is a number; the server's text is raw bytes"),
        (
            "bn",
            "binary is \\x hex, as bytea; the server's text is raw bytes",
        ),
        ("vb", "as bn"),
        ("bl", "as bn"),
        ("y", "YEAR is a number; the server writes year 0 as 0000"),
    ],
};

/// Test-only defaults of `docker/compose.yml`.
fn url(var: &str, port: u16) -> String {
    env::var(var).unwrap_or_else(|_| format!("mysql://qd:qd_test@127.0.0.1:{port}/qd_test"))
}

pub fn mysql_url() -> String {
    url("QD_TEST_MYSQL_URL", 53306)
}

pub fn mariadb_url() -> String {
    url("QD_TEST_MARIADB_URL", 53307)
}

pub fn mysql_80_url() -> String {
    url("QD_TEST_MYSQL_80_URL", 53308)
}

pub fn mariadb_1011_url() -> String {
    url("QD_TEST_MARIADB_1011_URL", 53309)
}
