//! Every value arrives as the server's text, decoded by column type. Compared with psql when
//! written.

mod common;

use std::fmt::Write;

use qd_driver::Outcome;

// Tests run at once: on a new database two of them can create the same object together. The one
// that loses gets unique_violation; or, when the other commits between two of its checks, the
// error of an object already there: duplicate_object, or duplicate_table for a composite type,
// which is a relation too (CI, 2026-12-08 and 2026-12-11).
const SETUP: &[&str] = &[
    "do $$ begin create extension if not exists hstore; \
     exception when duplicate_object or unique_violation then null; end $$",
    "do $$ begin create type qd_driver_mood as enum ('sad', 'happy'); \
     exception when duplicate_object or unique_violation then null; end $$",
    "do $$ begin create type qd_driver_pair as (a int, b text); \
     exception when duplicate_object or duplicate_table or unique_violation then null; end $$",
    // Fixed session settings, so the snapshot does not depend on the server's defaults.
    "set timezone = 'UTC'",
    "set datestyle = 'ISO, MDY'",
    "set intervalstyle = 'postgres'",
];

const TYPES: &str = r#"select 1::int2 as i2, 2::int4 as i4, 3::int8 as i8, 0.1::float4 as f4,
    0.1::float8 as f8, 12.50::numeric as num, 123456789012345678901234567890.123::numeric as big,
    'x;y'::text as txt, true as b, '\x00ff'::bytea as by, '2026-11-24'::date as d,
    '10:00:00.123456'::time as t, '2026-11-24 10:00:00.123456'::timestamp as ts,
    '2026-11-24 10:00:00+07'::timestamptz as tstz, '1 day 2 hours 3.5 seconds'::interval as iv,
    'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'::uuid as u, '{"a": 1}'::json as js,
    '{"a": 1}'::jsonb as jb, array[1, null, 3] as arr, array['a b', 'c'] as tarr,
    'happy'::qd_driver_mood as mood, row(1, 'x')::qd_driver_pair as pair,
    'a=>1, b=>NULL'::hstore as hs, point(1, 2) as pt, '10.0.0.1/8'::inet as ip,
    'a fat cat'::tsvector as tsv, int4range(1, 5) as rng, '12.5'::money as m,
    null::int as nul, array['happy'::qd_driver_mood] as moods,
    array[[1.5, 2], [3, 4]]::float8[] as grid, 'NaN'::float8 as nan, 'x'::"char" as ch,
    'infinity'::timestamptz as inf"#;

#[tokio::test]
async fn values_match_psql() {
    let mut session = common::connect().await;
    for sql in SETUP {
        common::run(session.as_mut(), sql).await.expect(sql);
    }
    let (outcome, rows) = common::run(session.as_mut(), TYPES).await.expect("types");
    let Outcome::Rows { columns } = outcome else {
        panic!("expected rows, got {outcome:?}");
    };
    assert_eq!(rows.len(), 1);
    let mut out = String::new();
    for (column, value) in columns.iter().zip(&rows[0]) {
        writeln!(out, "{:6} {:24} {value:?}", column.name, column.type_name).unwrap();
    }
    insta::assert_snapshot!(out);
}
