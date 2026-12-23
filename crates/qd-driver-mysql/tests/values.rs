//! Values over the text protocol, one snapshot per server.

mod common;

use common::{Server, exec, run};
use qd_driver::Outcome;

const TABLE: &str = "create temporary table qd_values (
    i_tiny tinyint, i_bool boolean, i_small smallint, i_medium mediumint, i_int int,
    i_big bigint, u_big bigint unsigned,
    d_money decimal(10,2), d_wide decimal(30,10), f_float float, f_double double,
    t_date date, t_datetime datetime(6), t_stamp timestamp(3) null, t_time time, t_year year,
    b_one bit(1), b_ten bit(10),
    s_char char(3), s_varchar varchar(20) not null default '', s_text text,
    s_latin1 varchar(10) character set latin1, e_enum enum('a','b'), e_set set('x','y'),
    y_binary binary(2), y_varbinary varbinary(4), y_blob blob,
    j_json json, g_point point)";

const ROW: &str = "insert into qd_values values (
    -128, 1, -32768, -8388608, -2147483648, -9223372036854775808, 18446744073709551615,
    12.50, -12345678901234567890.0123456789, 0.1, 0.30000000000000004,
    '0000-00-00', '2026-11-25 10:00:00.123456', '2026-11-25 10:00:00.123', '-838:59:59', 2026,
    b'1', b'1010101010',
    'ẅ', 'Café 漢字 😀', 'line\\nbreak', 'café', 'b', 'x,y',
    x'00ff', x'61ff62', x'f09f9880',
    '{\"k\": [1, 2.5, null]}', ST_GeomFromText('POINT(1 2)'))";

#[tokio::test(flavor = "multi_thread")]
async fn columns_and_values_per_server() {
    for server in Server::ALL {
        let mut session = server.connect().await;
        exec(session.as_mut(), "set session sql_mode = ''").await;
        exec(session.as_mut(), TABLE).await;
        exec(session.as_mut(), ROW).await;
        exec(session.as_mut(), "insert into qd_values () values ()").await;
        let (outcome, rows) = run(session.as_mut(), "select * from qd_values")
            .await
            .unwrap();
        let Outcome::Rows { columns } = outcome else {
            panic!("expected rows");
        };
        let columns: Vec<_> = columns
            .iter()
            .map(|c| format!("{} {} nullable={:?}", c.name, c.type_name, c.nullable))
            .collect();
        insta::assert_debug_snapshot!(format!("table_{}", server.name()), (columns, rows));
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn expressions_per_server() {
    for server in Server::ALL {
        let mut session = server.connect().await;
        let (outcome, rows) = run(
            session.as_mut(),
            "select 1/0 as div_zero, x'61ff62' as hex, convert(x'61ff62' using utf8mb4) as bad, \
             null as nothing, 9223372036854775807 + 0 as big, cast(1 as unsigned) as one, \
             1.5e0 as dbl, 1.50 as dec_lit, date '2026-11-25' as day, true as yes",
        )
        .await
        .unwrap();
        let Outcome::Rows { columns } = outcome else {
            panic!("expected rows");
        };
        let columns: Vec<_> = columns
            .iter()
            .map(|c| format!("{} {}", c.name, c.type_name))
            .collect();
        insta::assert_debug_snapshot!(format!("expressions_{}", server.name()), (columns, rows));
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn mariadb_types_are_text() {
    let mut session = Server::MariaDb.connect().await;
    exec(
        session.as_mut(),
        "create temporary table qd_mariadb_types (u uuid, a inet6, b inet4, j json)",
    )
    .await;
    exec(
        session.as_mut(),
        "insert into qd_mariadb_types values \
         ('123e4567-e89b-12d3-a456-426614174000', '::1', '10.0.0.1', '[1]')",
    )
    .await;
    let (outcome, rows) = run(session.as_mut(), "select * from qd_mariadb_types")
        .await
        .unwrap();
    let Outcome::Rows { columns } = outcome else {
        panic!("expected rows");
    };
    let columns: Vec<_> = columns
        .iter()
        .map(|c| format!("{} {}", c.name, c.type_name))
        .collect();
    insta::assert_debug_snapshot!((columns, rows));
    session.close().await.unwrap();
}
