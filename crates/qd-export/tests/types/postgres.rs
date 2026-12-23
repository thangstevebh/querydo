//! PostgreSQL: the main version, 18, and 13–17 of the version matrix.

use std::env;

use super::Suite;

pub const SUITE: Suite = Suite {
    setup: &[
        // Fixed session settings, so the text does not depend on the server's defaults.
        "set timezone = 'UTC'",
        "set datestyle = 'ISO, MDY'",
        "set intervalstyle = 'postgres'",
        "create temporary table qd_types (id int primary key,
            i2 smallint, i4 integer, i8 bigint, num numeric, num_s numeric(30, 10),
            f4 real, f8 double precision, b boolean, t text, vc varchar(20), ch char(4),
            by bytea, d date, tm time(6), ttz timetz(6), ts timestamp(6), tstz timestamptz(6),
            iv interval, u uuid, js json, jb jsonb, ai integer[], at text[], ip inet,
            mac macaddr)",
        r#"insert into qd_types values
            (1, -32768, -2147483648, -9223372036854775808,
             -123456789012345678901234567890.123456789, -99999999999999999999.9999999999,
             -3.4028235e38, -1.7976931348623157e308, false, '', '', '', '\x',
             '0001-01-01', '00:00:00', '00:00:00+15:59', '0001-01-01 00:00:00',
             '0001-01-01 00:00:00+00', '-178000000 years', '00000000-0000-0000-0000-000000000000',
             '{}', '[]', '{}', '{}', '0.0.0.0', '00:00:00:00:00:00'),
            (2, 32767, 2147483647, 9223372036854775807,
             123456789012345678901234567890.123456789, 99999999999999999999.9999999999,
             3.4028235e38, 1.7976931348623157e308, true, 'Łódź plaża 😀 漢字 «»', 'x"y,z', 'ab',
             '\x00ff7f80', '9999-12-31', '23:59:59.999999', '23:59:59.999999-15:59',
             '9999-12-31 23:59:59.999999', '9999-12-31 23:59:59.999999+00',
             '178000000 years 11 mons 23:59:59.999999', 'ffffffff-ffff-ffff-ffff-ffffffffffff',
             '{"a": {"b": {"c": [1, [2, [3, {"d": null, "e": "x\"y"}]]]}}}',
             '{"a": {"b": {"c": [1, [2, [3, {"d": null, "e": "x\"y"}]]]}}}',
             '{1,NULL,3}', '{"a b",NULL,"","x\"y","NULL"}', '::ffff:1.2.3.4', 'ff:ff:ff:ff:ff:ff'),
            (3, 0, 0, 0, 0.000000000000000000000000000001, 0.0000000001, 1.4e-45, 5e-324, null,
             E'line1\nline2\ttab\r\n', ' sp ', 'é', '\x00', '2000-02-29', '12:00:00.000001',
             '12:00:00.000001+05:30', '2000-02-29 12:00:00.000001',
             '2000-02-29 12:00:00.000001+07', '1 day -00:00:00.000001',
             'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '"x"', '1.5e300', '{{1,2},{3,4}}',
             '{"\\"}', '2001:db8::1/64', '08:00:2b:01:02:03'),
            (4, null, null, null, 'NaN', null, 'Infinity', '-0', null, null, null, null, null,
             '-infinity', null, null, 'infinity', '-infinity', null, null, 'null', 'null',
             '{NULL}', '{NULL}', null, null),
            (5, null, null, null, null, null, null, null, null, null, null, null, null, null,
             null, null, null, null, null, null, null, null, null, null, null, null)"#,
    ],
    table: "qd_types",
    columns: &[
        "i2", "i4", "i8", "num", "num_s", "f4", "f8", "b", "t", "vc", "ch", "by", "d", "tm", "ttz",
        "ts", "tstz", "iv", "u", "js", "jb", "ai", "at", "ip", "mac",
    ],
    as_text: |column| format!("cast({column} as text)"),
    differs: &[
        (
            "ch",
            "psql and COPY keep the padding of char(n); a cast to text drops it",
        ),
        (
            "ip",
            "psql and COPY leave out /32 and /128 for a host; a cast to text writes them",
        ),
    ],
};

/// Test-only defaults of `docker/compose.yml`.
pub fn url() -> String {
    env::var("QD_TEST_POSTGRES_URL")
        .unwrap_or_else(|_| "postgres://qd:qd_test@127.0.0.1:55432/qd_test".to_owned())
}

pub fn matrix_url(version: u32) -> String {
    env::var(format!("QD_TEST_POSTGRES_{version}_URL"))
        .unwrap_or_else(|_| format!("postgres://qd:qd_test@127.0.0.1:554{version}/qd_test"))
}
