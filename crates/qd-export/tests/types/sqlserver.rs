//! SQL Server 2022, and SQL Server 2019 and 2025 of the version matrix. A temporary table starts
//! with `#`.

use std::env;

use super::Suite;

pub const SUITE: Suite = Suite {
    setup: &[
        "create table #qd_types (id int primary key,
            i1 tinyint, i2 smallint, i4 int, i8 bigint, b bit,
            num decimal(38, 10), nm numeric(5, 0), m money, sm smallmoney, f4 real, f8 float,
            ch char(4), vc varchar(20), vu varchar(40) collate Latin1_General_100_CI_AS_SC_UTF8,
            nc nchar(4), nv nvarchar(40), t text, nt ntext,
            bn binary(4), vb varbinary(8), im image,
            d date, tm time(7), dt datetime, sdt smalldatetime, dt2 datetime2(7),
            dto datetimeoffset(7), g uniqueidentifier, x xml, sv sql_variant, h hierarchyid)",
        "insert into #qd_types values
            (1, 0, -32768, -2147483648, -9223372036854775808, 0,
             -9999999999999999999999999999.9999999999, -99999, -922337203685477.5808,
             -214748.3648, -3.4028235e38, -1.7976931348623157e308,
             '', '', '', N'', N'', '', N'', 0x00000000, 0x, 0x,
             '0001-01-01', '00:00:00', '1753-01-01 00:00:00', '1900-01-01 00:00',
             '0001-01-01 00:00:00', '0001-01-01 00:00:00 -14:00',
             '00000000-0000-0000-0000-000000000000', N'<a/>', cast(1 as sql_variant),
             hierarchyid::GetRoot()),
            (2, 255, 32767, 2147483647, 9223372036854775807, 1,
             9999999999999999999999999999.9999999999, 99999, 922337203685477.5807,
             214748.3647, 3.4028235e38, 1.7976931348623157e308,
             'é', 'x\"y,z', N'Łódź plaża 😀 漢字 «»', N'ẅ', N'Łódź plaża 😀 漢字 «»',
             'line1' + char(10) + 'line2' + char(9) + 'tab' + char(13) + char(10), N'漢字',
             0x00ff7f80, 0x00ff, 0xf09f9880,
             '9999-12-31', '23:59:59.9999999', '9999-12-31 23:59:59.997', '2079-06-06 23:59',
             '9999-12-31 23:59:59.9999999', '9999-12-31 23:59:59.9999999 +14:00',
             'FFFFFFFF-FFFF-FFFF-FFFF-FFFFFFFFFFFF', N'<a b=\"x&quot;y\">ẅ<c/></a>',
             cast(N'ẅ' as sql_variant), hierarchyid::Parse('/1/2.5/-3/')),
            (3, 1, 0, 0, 0, null,
             0.0000000001, 0, 0.0001, 0, 1.1754944e-38, 2.2250738585072014e-308,
             ' sp ', 'line1' + char(10) + 'line2', 'é', N'a', N'\"x\",y', 'é', N'ẅ',
             0x61, 0x61ff62, 0x00,
             '2000-02-29', '12:00:00.0000001', '2000-02-29 12:00:00.003', '2000-02-29 12:00',
             '2000-02-29 12:00:00.0000001', '2000-02-29 12:00:00.0000001 +07:00',
             '6F9619FF-8B86-D011-B42D-00C04FC964FF', N'<r>x &lt; y</r>',
             cast(cast(1.50 as decimal(5, 2)) as sql_variant), null),
            (4, null, null, null, null, null, null, null, null, null, null, null, null, null,
             null, null, null, null, null, null, null, null, null, null, null, null, null, null,
             null, null, null, null)",
        // Numbers the engine writes another way than the server.
        "insert into #qd_types (id, f4, f8) values
            (5, 0.00001, 0.00001), (6, -0.000012345, -0.000012345), (7, 1234567, 1234567),
            (8, 16777217, 16777217), (9, 0.1234567, 0.1234567)",
    ],
    table: "#qd_types",
    columns: &[
        "i1", "i2", "i4", "i8", "b", "num", "nm", "m", "sm", "f4", "f8", "ch", "vc", "vu", "nc",
        "nv", "t", "nt", "bn", "vb", "im", "d", "tm", "dt", "sdt", "dt2", "dto", "g", "x", "sv",
        "h",
    ],
    // The style of `convert` the server's own tools write each type in: `datetime` as ODBC
    // canonical, `money` with its 4 digits, bytes as `0x…`.
    as_text: |column| match column {
        "m" | "sm" => format!("convert(nvarchar(max), {column}, 2)"),
        "dt" => format!("convert(nvarchar(max), {column}, 121)"),
        "sdt" => format!("convert(nvarchar(max), {column}, 120)"),
        "bn" | "vb" | "im" => {
            format!("convert(nvarchar(max), cast({column} as varbinary(max)), 1)")
        }
        "h" => format!("{column}.ToString()"),
        _ => format!("cast({column} as nvarchar(max))"),
    },
    differs: &[
        (
            "b",
            "bit is a Bool, written true and false as PostgreSQL's boolean; the server writes 1 \
             and 0",
        ),
        (
            "f4",
            "qd-export writes floats as PostgreSQL does, with every digit that tells the number \
             apart; the server writes 6 digits and a 3-digit exponent",
        ),
        ("f8", "as f4"),
        (
            "bn",
            "binary is \\x hex, as bytea; the server writes 0x and upper case",
        ),
        ("vb", "as bn; the server writes no bytes as an empty string"),
        ("im", "as vb"),
        (
            "h",
            "a CLR type is its bytes in hex; the server's text comes \
             from ToString()",
        ),
    ],
};

/// Test-only defaults of `docker/compose.yml`.
fn url(var: &str, port: u16) -> String {
    env::var(var).unwrap_or_else(|_| format!("sqlserver://qd:qd_test@127.0.0.1:{port}/qd_test"))
}

pub fn url_2022() -> String {
    url("QD_TEST_SQLSERVER_URL", 51433)
}

pub fn url_2019() -> String {
    url("QD_TEST_SQLSERVER_2019_URL", 51419)
}

pub fn url_2025() -> String {
    url("QD_TEST_SQLSERVER_2025_URL", 51425)
}
