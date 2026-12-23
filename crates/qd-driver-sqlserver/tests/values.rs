//! Values of every SQL Server type as the driver hands them over, in snapshots.

mod common;

use common::{Server, exec, run};
use qd_core::Value;
use qd_driver::Outcome;

const TABLE: &str = "create table #qd_values (
    i_bit bit, i_tiny tinyint, i_small smallint, i_int int, i_big bigint,
    d_money money, d_small smallmoney, d_dec decimal(10,2), d_wide decimal(38,10),
    d_num numeric(5,0), f_real real, f_float float,
    t_date date, t_time time(7), t_time0 time(0), t_datetime datetime,
    t_small smalldatetime, t_dt2 datetime2(7), t_dt2_3 datetime2(3),
    t_offset datetimeoffset(7), t_offset0 datetimeoffset(0),
    s_char char(3), s_varchar varchar(20), s_max varchar(max), s_nchar nchar(3),
    s_nvarchar nvarchar(20), s_nmax nvarchar(max), s_text text, s_ntext ntext,
    s_utf8 varchar(40) collate Latin1_General_100_CI_AS_SC_UTF8,
    s_chinese varchar(10) collate Chinese_PRC_CI_AS,
    y_binary binary(2), y_varbinary varbinary(4), y_max varbinary(max), y_image image,
    u_guid uniqueidentifier, x_xml xml, v_variant sql_variant, h_node hierarchyid,
    g_point geography)";

const ROW: &str = "insert into #qd_values values (
    1, 255, -32768, -2147483648, -9223372036854775808,
    -922337203685477.5808, -214748.3648, 12.50, -1234567890123456789012345678.0123456789,
    99999, 0.1, 0.30000000000000004,
    '0001-01-01', '23:59:59.9999999', '00:00:00', '1753-01-01 00:00:00.003',
    '2079-06-06 23:59', '9999-12-31 23:59:59.9999999', '2026-11-25 10:00:00.123',
    '2026-11-25 10:00:00.1234567 +07:00', '0001-01-01 00:00:00 -14:00',
    'é', 'Café', 'line' + char(10) + 'break', N'ẅ',
    N'Café 漢字 😀', N'ẅ', 'text', N'ntext ẅ',
    N'Café 漢字 😀', N'漢字',
    0x00ff, 0x61ff62, 0xf09f9880, 0x01,
    '123e4567-e89b-12d3-a456-426614174000', N'<a b=\"1\">ẅ</a>', cast(5 as int), '/1/2/',
    geography::Point(1, 2, 4326))";

fn shown(outcome: &Outcome) -> Vec<String> {
    let Outcome::Rows { columns } = outcome else {
        panic!("expected rows, got {outcome:?}");
    };
    columns
        .iter()
        .map(|c| format!("{} {} nullable={:?}", c.name, c.type_name, c.nullable))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn columns_and_values() {
    let mut session = Server::SqlServer2022.connect().await;
    exec(session.as_mut(), TABLE).await;
    exec(session.as_mut(), ROW).await;
    exec(session.as_mut(), "insert into #qd_values default values").await;
    let (outcome, rows) = run(session.as_mut(), "select * from #qd_values")
        .await
        .unwrap();
    insta::assert_debug_snapshot!("table", (shown(&outcome), rows));
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn expressions() {
    let mut session = Server::SqlServer2022.connect().await;
    let (outcome, rows) = run(
        session.as_mut(),
        "select null as nothing, cast(null as int) as no_int, 1.5e0 as dbl, 1.50 as dec_lit, \
         cast(1 as bit) as yes, N'ẅ' as n, 'a' as v, cast('2026-11-25' as date) as day, \
         2147483647 + cast(1 as bigint) as big, cast(0x61 as varbinary(1)) as bytes, \
         cast(-0.0001 as money) as cent, cast(1 as decimal(38,0)) * 10 as wide, \
         cast('12:34:56.5' as time(1)) as clock, cast(N'x' as nvarchar(max)) as nmax, \
         1 as [weird \"name]",
    )
    .await
    .unwrap();
    insta::assert_debug_snapshot!("expressions", (shown(&outcome), rows));
    session.close().await.unwrap();
}

/// `rowversion` changes with every write; only its shape is fixed. A result names it by its
/// wire type: only the catalog knows it as `timestamp`.
#[tokio::test(flavor = "multi_thread")]
async fn rowversion_is_eight_bytes() {
    let mut session = Server::SqlServer2022.connect().await;
    exec(
        session.as_mut(),
        "create table #qd_version (n int, v rowversion)",
    )
    .await;
    exec(session.as_mut(), "insert into #qd_version (n) values (1)").await;
    let (outcome, rows) = run(session.as_mut(), "select v from #qd_version")
        .await
        .unwrap();
    assert_eq!(shown(&outcome), ["v binary(8) nullable=Some(false)"]);
    match rows.as_slice() {
        [row] => match row.as_slice() {
            [Value::Bytes(bytes)] => assert_eq!(bytes.len(), 8),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
    session.close().await.unwrap();
}

/// A value larger than one TDS packet, and one larger than a chunk of the driver, arrive whole.
#[tokio::test(flavor = "multi_thread")]
async fn large_values_arrive_whole() {
    let mut session = Server::SqlServer2022.connect().await;
    let (_, rows) = run(
        session.as_mut(),
        "select replicate(cast(N'ẅ' as nvarchar(max)), 1000000) as text, \
         cast(replicate(cast('x' as varchar(max)), 3000000) as varbinary(max)) as bytes",
    )
    .await
    .unwrap();
    match rows.as_slice() {
        [row] => match row.as_slice() {
            [Value::Text(text), Value::Bytes(bytes)] => {
                assert_eq!(text.chars().count(), 1_000_000);
                assert!(text.chars().all(|c| c == 'ẅ'));
                assert_eq!(bytes.len(), 3_000_000);
                assert!(bytes.iter().all(|b| *b == b'x'));
            }
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
    session.close().await.unwrap();
}
