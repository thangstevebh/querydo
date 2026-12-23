//! Values follow the storage class of each cell; the column keeps its declared type.

mod common;

use std::fmt::Write;

use qd_driver::Outcome;

const SETUP: &str = "create table t(i integer, r real, t text, b blob, n numeric, d date, \
    bo boolean, dec decimal(10,2), j json, v varchar(20), c qd_custom, u, dt datetime)";

const ROWS: &[&str] = &[
    "insert into t values (1, 0.1, 'héllo 日本', x'00ff', '12.50', '2026-11-25', 1, 1.10, \
     '{\"a\":1}', 'x', 'custom', 7, '2026-11-25 10:00:00')",
    // Each cell of another storage class than the column declares.
    "insert into t values ('abc', 'xyz', 12, 'text in blob', 1e400, 3.5, 'yes', '1.1', 2, 3, \
     x'01', null, 1764064800)",
];

/// A view column keeps the declared type of the table column it reads; an expression has none.
const VIEW: &str = "create view vw as select i, t, dt, i + 1 as e from t";

const EXPRESSIONS: &str = "select 1 + 1 as sum, 1 / 3.0 as third, -0.0 as negzero, \
    9223372036854775807 as max, -9223372036854775808 as min, -1e308 * 10 as neginf, \
    null as nul, cast(x'61ff62' as text) as not_utf8, x'' as empty_blob, '' as empty_text, \
    json('{\"a\": [1, 2]}') as js";

#[tokio::test]
async fn values_follow_the_storage_class() {
    let dir = common::TempDir::new("values");
    let mut session = common::create(&dir).await;
    common::run(session.as_mut(), SETUP).await.expect(SETUP);
    for sql in ROWS.iter().chain([&VIEW]) {
        common::run(session.as_mut(), sql).await.expect(sql);
    }
    let mut out = String::new();
    for sql in ["select * from t", "select * from vw", EXPRESSIONS] {
        let (outcome, rows) = common::run(session.as_mut(), sql).await.expect(sql);
        let Outcome::Rows { columns } = outcome else {
            panic!("expected rows, got {outcome:?}");
        };
        for (n, row) in rows.iter().enumerate() {
            writeln!(out, "-- row {}", n + 1).unwrap();
            for (column, value) in columns.iter().zip(row) {
                let type_name = if column.type_name.is_empty() {
                    "-"
                } else {
                    &column.type_name
                };
                writeln!(out, "{:10} {:15} {value:?}", column.name, type_name).unwrap();
            }
        }
    }
    insta::assert_snapshot!(out);
    session.close().await.unwrap();
}
