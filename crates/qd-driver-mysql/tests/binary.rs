//! Statements that read rows go over the binary protocol, which carries `FLOAT` in full;
//! `exact_floats=off` keeps the text one.

mod common;

use common::{Server, connect_with, exec, int, parse, run};
use qd_core::{Error, Value};
use qd_driver::{Outcome, Session};

/// The same server with `exact_floats=off`: every statement over the text protocol.
async fn text_only(server: Server) -> Box<dyn Session> {
    let (mut config, secret) = parse(&server.url());
    config
        .options
        .insert("exact_floats".to_owned(), "off".to_owned());
    connect_with(&config, secret.as_ref()).await
}

async fn rows(session: &mut dyn Session, sql: &str) -> (Vec<String>, Vec<Vec<Value>>) {
    let (outcome, rows) = run(session, sql).await.unwrap_or_else(|error| {
        panic!("{sql}: {error}");
    });
    let Outcome::Rows { columns } = outcome else {
        panic!("{sql}: expected rows");
    };
    let columns = columns
        .iter()
        .map(|column| format!("{} {}", column.name, column.type_name))
        .collect();
    (columns, rows)
}

async fn float(session: &mut dyn Session, sql: &str) -> f32 {
    match rows(session, sql).await.1.as_slice() {
        [row] => match row.as_slice() {
            [Value::Float32(n)] => *n,
            other => panic!("{sql}: expected one Float32, got {other:?}"),
        },
        other => panic!("{sql}: expected one row, got {other:?}"),
    }
}

/// What the server writes in text: 6 significant digits.
fn six_digits(n: f32) -> f32 {
    format!("{n:.5e}").parse().unwrap()
}

const TABLE: &str = "qd_two_protocols";

/// Every value the text protocol reads, the binary one reads the same, but `FLOAT`: in full,
/// and the text one is that number in 6 digits. `exact` is the `FLOAT` as a `DOUBLE`, which
/// both write in full.
#[tokio::test(flavor = "multi_thread")]
async fn both_protocols_read_the_same_values() {
    for server in Server::ALL {
        let mut binary = server.connect().await;
        let mut text = text_only(server).await;
        let session = binary.as_mut();
        exec(session, &format!("drop table if exists {TABLE}")).await;
        exec(
            session,
            &format!(
                "create table {TABLE} (
                    id int primary key, f float, exact double, f74 float(7,4),
                    d102 double(10,2), d double, i_tiny tinyint, u_big bigint unsigned,
                    i_big bigint, dec_wide decimal(30,10), t_date date, t_datetime datetime,
                    t_datetime6 datetime(6), t_stamp3 timestamp(3) null, t_time time,
                    t_time3 time(3), t_year year, b_one bit(1), b_64 bit(64), s_text text,
                    s_latin1 varchar(10) character set latin1, e_enum enum('a','b'),
                    e_set set('x','y'), y_blob blob, j_json json, g_point point)"
            ),
        )
        .await;
        exec(session, "set session sql_mode = 'ALLOW_INVALID_DATES'").await;
        for (id, value) in [
            "0.1",
            "-0e0",
            "16777216",
            "0.123456789",
            "105.854444",
            "3.4028234e38",
            "-3.4028234e38",
            "1.175494351e-38",
            "1e-45",
            "123456.789",
        ]
        .into_iter()
        .enumerate()
        {
            exec(
                session,
                &format!(
                    "insert into {TABLE} (id, f, f74, d102, d) values \
                     ({id}, {value}, {value} / 1e30 + 12.34567, {value} / 1e30 + 1.005, \
                     {value})"
                ),
            )
            .await;
        }
        exec(session, &format!("update {TABLE} set exact = f")).await;
        exec(
            session,
            &format!(
                "insert into {TABLE} values (
                    100, null, null, null, null, null, -128, 18446744073709551615,
                    -9223372036854775808, -12345678901234567890.0123456789, '0000-00-00',
                    '2024-02-30 03:04:05', '2026-11-25 10:00:00.000001', '2026-11-25 10:00:00.120',
                    '-838:59:59', '-00:00:00.5', 0, b'1', b'1111111111111111111111111111111111111111111111111111111111111111',
                    'line\\nbreak', 'café', 'b', 'x,y', x'00ff', '{{\"k\": [1, 2.5, null]}}',
                    ST_GeomFromText('POINT(1 2)')),
                    (101, null, null, null, null, null, null, null, null, null, '2024-02-30',
                    '0000-00-00 00:00:00', '2026-11-25 10:00:00', null, '838:59:59',
                    '12:00:00', 2155, b'0', b'0', '', null, null, '', null, null, null),
                    (102, null, null, null, null, null, null, null, null, null, null, null,
                    null, null, null, null, null, null, null, null, null, null, null, null,
                    null, null)"
            ),
        )
        .await;
        let sql = format!("select * from {TABLE} order by id");
        let (columns, binary_rows) = rows(binary.as_mut(), &sql).await;
        let (text_columns, text_rows) = rows(text.as_mut(), &sql).await;
        assert_eq!(columns, text_columns, "{}", server.name());
        assert_eq!(binary_rows.len(), 13);
        for (binary_row, text_row) in binary_rows.iter().zip(&text_rows) {
            for (index, (binary_value, text_value)) in binary_row.iter().zip(text_row).enumerate() {
                let at = format!(
                    "{} {} row {:?}",
                    server.name(),
                    columns[index],
                    binary_row[0]
                );
                match (index, binary_value) {
                    (1, Value::Float32(n)) => {
                        assert_eq!(binary_row[2], Value::Float64(f64::from(*n)), "{at}");
                        assert_eq!(text_value, &Value::Float32(six_digits(*n)), "{at}");
                        let Value::Float64(exact) = binary_row[2] else {
                            panic!("{at}: {:?}", binary_row[2]);
                        };
                        assert_eq!(n.is_sign_negative(), exact.is_sign_negative(), "{at}");
                    }
                    _ => assert_eq!(binary_value, text_value, "{at}"),
                }
            }
        }
        exec(binary.as_mut(), &format!("drop table {TABLE}")).await;
        binary.close().await.unwrap();
        text.close().await.unwrap();
    }
}

/// Dates and times written from the numbers the binary protocol sends, as the server writes them.
#[tokio::test(flavor = "multi_thread")]
async fn date_and_time_expressions_read_the_same() {
    let sql = "select timestamp '2024-01-02 03:04:05.123' as ts3, \
               timestamp('2024-01-02 03:04:05.5') as ts1, \
               cast('2024-01-02 03:04:05.123456' as datetime(6)) as dt6, \
               cast('2024-01-02 03:04:05.9' as datetime) as dt0, \
               date_add('2024-01-01', interval 1 microsecond) as plus_micro, \
               from_unixtime(1700000000.123456) as unix6, from_unixtime(1700000000) as unix0, \
               str_to_date('2024-01-02 03:04:05.000123', '%Y-%m-%d %H:%i:%s.%f') as parsed, \
               sec_to_time(-3020399) as most_negative, sec_to_time(1.5) as one_and_half, \
               maketime(100, 2, 3.25) as made, cast('-00:00:00.5' as time(1)) as tiny_negative, \
               timediff('2024-01-02 00:00:00', '2024-01-01 00:00:00.000001') as diff, \
               addtime('2024-01-01 23:59:59', '00:00:01.5') as added, \
               date '2024-02-29' as leap, last_day('2024-02-01') as last, \
               cast(null as datetime(6)) as nothing, cast(20240102 as date) as from_number";
    for server in Server::ALL {
        let mut binary = server.connect().await;
        let mut text = text_only(server).await;
        let (columns, binary_rows) = rows(binary.as_mut(), sql).await;
        let (_, text_rows) = rows(text.as_mut(), sql).await;
        for (index, (binary_value, text_value)) in
            binary_rows[0].iter().zip(&text_rows[0]).enumerate()
        {
            assert_eq!(
                binary_value,
                text_value,
                "{} {}",
                server.name(),
                columns[index]
            );
        }
        binary.close().await.unwrap();
        text.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn exact_floats_off_reads_six_digits() {
    for server in Server::ALL {
        let sql = "select cast(16777216 as float)";
        let mut binary = server.connect().await;
        let mut text = text_only(server).await;
        assert_eq!(float(binary.as_mut(), sql).await, 16_777_216.0);
        assert_eq!(float(text.as_mut(), sql).await, 16_777_200.0);
        binary.close().await.unwrap();
        text.close().await.unwrap();
    }
}

/// Preparing in between would change what these read.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_statement_before_did_reads_the_same() {
    for server in Server::ALL {
        let mut session = server.connect().await;
        let session = session.as_mut();
        exec(session, "create temporary table qd_counted (n int)").await;
        exec(session, "insert into qd_counted values (1), (2), (3)").await;
        assert_eq!(
            int(session, "select row_count()").await,
            3,
            "{}",
            server.name()
        );
        exec(
            session,
            "select sql_calc_found_rows * from qd_counted limit 1",
        )
        .await;
        assert_eq!(
            int(session, "select found_rows()").await,
            3,
            "{}",
            server.name()
        );
        exec(session, "set session sql_mode = ''").await;
        exec(session, "insert into qd_counted values ('x')").await;
        let (_, warnings) = rows(session, "show warnings").await;
        assert_eq!(warnings.len(), 1, "{} {warnings:?}", server.name());
        exec(session, "insert into qd_counted values ('x'), ('y')").await;
        assert_eq!(
            rows(session, "select @@warning_count").await.1,
            vec![vec![Value::UInt(2)]],
            "{}",
            server.name()
        );
        // The warnings of a statement that went over the binary protocol.
        exec(session, "select cast('x' as signed)").await;
        let (_, warnings) = rows(session, "show warnings").await;
        assert_eq!(warnings.len(), 1, "{} {warnings:?}", server.name());
    }
}

/// Statements with parameters go over the text protocol, so the server refuses them as before.
#[tokio::test(flavor = "multi_thread")]
async fn parameters_and_errors_read_as_over_text() {
    for server in Server::ALL {
        let mut binary = server.connect().await;
        let mut text = text_only(server).await;
        for sql in [
            "select ?",
            "select :a",
            "select 1 frm dual where",
            "select * from qd_no_such_table",
            "select no_such_column",
            "select ? -- :a",
        ] {
            let binary_error = run(binary.as_mut(), sql).await.unwrap_err();
            let text_error = run(text.as_mut(), sql).await.unwrap_err();
            assert!(
                matches!(binary_error, Error::Database(_)),
                "{sql}: {binary_error}"
            );
            assert_eq!(
                binary_error.to_string(),
                text_error.to_string(),
                "{} {sql}",
                server.name()
            );
        }
        assert_eq!(
            rows(
                binary.as_mut(),
                "select '?', ':a', `:b`.x from (select 1 x) `:b` -- ?"
            )
            .await
            .1,
            vec![vec![
                Value::Text("?".into()),
                Value::Text(":a".into()),
                Value::Int(1)
            ]]
        );
        binary.close().await.unwrap();
        text.close().await.unwrap();
    }
}

/// A read run again uses the statement prepared the first time. The server runs a prepared
/// statement in the database it was prepared in, even after `USE`: like every statement over the
/// text protocol, `USE` makes the session forget them all. It keeps at most 32 and closes the one
/// run least recently; one the server fails to run is prepared anew.
#[tokio::test(flavor = "multi_thread")]
async fn statements_are_kept_until_a_text_statement() {
    for server in Server::ALL {
        let name = server.name();
        let mut session = server.connect().await;
        let session = session.as_mut();
        let one = |rows: Vec<Vec<Value>>| match rows.as_slice() {
            [row] => row[0].clone(),
            other => panic!("expected one row, got {other:?}"),
        };
        let sql = "select database()";
        assert_eq!(
            one(rows(session, sql).await.1),
            Value::Text("qd_test".into())
        );
        assert_eq!(
            one(rows(session, sql).await.1),
            Value::Text("qd_test".into())
        );
        exec(session, "use information_schema").await;
        assert_eq!(
            one(rows(session, sql).await.1),
            Value::Text("information_schema".into()),
            "{name}"
        );
        exec(session, "use qd_test").await;

        let before = status(session).await;
        for _ in 0..5 {
            exec(session, "select 1").await;
        }
        let after = status(session).await;
        assert_eq!(after.0 - before.0, 1, "{name} prepared");
        assert_eq!(after.1 - before.1, 1, "{name} closed by SHOW");

        for n in 0..40 {
            assert_eq!(int(session, &format!("select {n}")).await, n);
        }
        assert_eq!(int(session, "select 0").await, 0);
        assert_eq!(int(session, "select 39").await, 39);
        let end = status(session).await;
        assert_eq!(end.0 - after.0, 41, "{name}: 40, and `select 0` pushed out");
        assert_eq!(
            end.1 - after.1,
            41,
            "{name}: 9 pushed out, 32 forgotten by SHOW"
        );

        let table = format!("qd_kept_{name}");
        let mut other = server.connect().await;
        exec(other.as_mut(), &format!("drop table if exists {table}")).await;
        exec(other.as_mut(), &format!("create table {table} (n int)")).await;
        exec(other.as_mut(), &format!("insert into {table} values (1)")).await;
        let read = format!("select n from {table}");
        let before = status(session).await;
        assert_eq!(int(session, &read).await, 1);
        exec(other.as_mut(), &format!("drop table {table}")).await;
        match run(session, &read).await {
            Err(Error::Database(db)) => assert_eq!(db.code.as_deref(), Some("1146")),
            other => panic!("{name}: expected 1146, got {other:?}"),
        }
        exec(other.as_mut(), &format!("create table {table} (n int)")).await;
        exec(other.as_mut(), &format!("insert into {table} values (2)")).await;
        assert_eq!(int(session, &read).await, 2);
        let after = status(session).await;
        assert_eq!(
            after.0 - before.0,
            2,
            "{name}: by the session, then by it or the server"
        );
        assert_eq!(
            after.1 - before.1,
            2,
            "{name}: the one that failed, then the new one by SHOW"
        );
        exec(other.as_mut(), &format!("drop table {table}")).await;
        other.close().await.unwrap();

        let mut text = text_only(server).await;
        let before = status(text.as_mut()).await;
        for _ in 0..3 {
            exec(text.as_mut(), "select 1").await;
        }
        assert_eq!(
            status(text.as_mut()).await,
            before,
            "{name}: nothing prepared"
        );
        text.close().await.unwrap();
    }
}

/// `Com_stmt_prepare` and `Com_stmt_close` of the session; `SHOW` goes over the text protocol.
async fn status(session: &mut dyn Session) -> (i64, i64) {
    let (_, rows) = rows(session, "show session status like 'Com_stmt_%'").await;
    let count = |name: &str| {
        rows.iter()
            .find(|row| row[0] == Value::Text(name.into()))
            .and_then(|row| match &row[1] {
                Value::Text(n) => n.parse().ok(),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no {name} in {rows:?}"))
    };
    (count("Com_stmt_prepare"), count("Com_stmt_close"))
}

#[tokio::test(flavor = "multi_thread")]
async fn edge_results_over_the_binary_protocol() {
    for server in Server::ALL {
        let mut session = server.connect().await;
        let session = session.as_mut();
        let long = format!("select '{}' as long_text", "a".repeat(1 << 20));
        let (_, found) = rows(session, &long).await;
        assert_eq!(found, vec![vec![Value::Text("a".repeat(1 << 20))]]);
        let (columns, found) = rows(session, "select 1 as n from dual where false").await;
        assert_eq!((columns.len(), found.len()), (1, 0));
        let (_, found) = rows(
            session,
            "select null, cast(null as float), cast(null as datetime(6)), cast(null as time)",
        )
        .await;
        assert_eq!(found, vec![vec![Value::Null; 4]]);
        // An abandoned binary result is stopped and read to its end before the next statement.
        let digits = "(select 0 d union all select 1 union all select 2 union all select 3 \
                      union all select 4 union all select 5 union all select 6 \
                      union all select 7 union all select 8 union all select 9)";
        let many = format!(
            "select cast(a.d as float) from {digits} a, {digits} b, {digits} c, {digits} d, \
             {digits} e"
        );
        {
            let mut execution = session.execute(&many).await.unwrap();
            assert_eq!(execution.next_batch(10).await.unwrap().len(), 10);
        }
        assert_eq!(int(session, "select 7").await, 7, "{}", server.name());
    }
}
