//! Against PostgreSQL 18: the CSV and the TSV match what the server's own
//! `COPY … (FORMAT csv, HEADER)` and `COPY … (FORMAT text, HEADER)` write, byte for byte; the JSON
//! parses and keeps each value's kind.

mod common;

use common::Shared;
use qd_engine::SessionHandle;
use qd_export::{CsvOptions, CsvSink, JsonLayout, JsonSink, TsvOptions, TsvSink};

// Tests run at once: on a new database two of them can create the same object together. The one
// that loses gets unique_violation; or, when the other commits between two of its checks, the
// error of an object already there: duplicate_object, or duplicate_table for a composite type,
// which is a relation too (CI, 2026-12-08 and 2026-12-11).
const SETUP: &[&str] = &[
    "do $$ begin create extension if not exists hstore; \
     exception when duplicate_object or unique_violation then null; end $$",
    "do $$ begin create type qd_export_mood as enum ('sad', 'happy'); \
     exception when duplicate_object or unique_violation then null; end $$",
    "do $$ begin create type qd_export_pair as (a int, b text); \
     exception when duplicate_object or duplicate_table or unique_violation then null; end $$",
    // The same on both connections, so the text does not depend on the server's defaults.
    "set timezone = 'UTC'",
    "set datestyle = 'ISO, MDY'",
    "set intervalstyle = 'postgres'",
];

/// No `bool` here: `COPY` writes `t`/`f`, the export writes `true`/`false` on purpose.
const TYPES: &str = r#"select 1::int2 as i2, 2::int4 as i4, 3::int8 as i8,
    '-9223372036854775808'::int8 as i8min, 0.1::float4 as f4, 0.1::float8 as f8,
    'NaN'::float8 as nan, '-Infinity'::float4 as ninf, '-0'::float8 as negzero,
    12.50::numeric as num, 123456789012345678901234567890.123::numeric as big,
    'NaN'::numeric as nnum, 'x;y'::text as txt, ''::text as empty, null::text as nul,
    'NULL'::text as null_word, 'x"y' as quote, E'l1\nl2\r\n' as lines, 'a,b' as comma,
    ' sp ' as spaces, '\.' as dot, 'Łódź plaża 😀' as unicode, '\x00ff'::bytea as by,
    ''::bytea as by_empty, '0001-01-01'::date as dmin, '9999-12-31'::date as dmax,
    '10:00:00.123456'::time as t, '10:00:00+07'::timetz as ttz,
    '2026-11-24 10:00:00.123456'::timestamp as ts, '2026-11-24 10:00:00+07'::timestamptz as tstz,
    'infinity'::timestamptz as inf, '1 day 2 hours 3.5 seconds'::interval as iv,
    'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'::uuid as u, '{"a": 1, "b": "x,y"}'::json as js,
    E'{"a":\n 1}'::json as js_lines, '{"a": 1}'::jsonb as jb, array[1, null, 3] as arr,
    array['a b', '', 'NULL', 'x"y', 'c,d', E'b\\s']::text[] as tarr,
    array['\x00ff'::bytea] as barr, array[[1.5, 2], [3, 4]]::float8[] as grid,
    array['2026-11-24'::date] as darr, 'happy'::qd_export_mood as mood,
    array['happy'::qd_export_mood] as moods, row(1, 'x, "y"')::qd_export_pair as pair,
    'a=>1, b=>NULL'::hstore as hs, point(1, 2) as pt, '10.0.0.1/8'::inet as ip,
    'a fat cat'::tsvector as tsv, int4range(1, 5) as rng, '12.5'::money as m,
    'x'::"char" as ch, 1 as "a,b", 2 as "say ""hi""""#;

/// Floats across the whole exponent range, deterministic so both connections see the same.
const FLOATS: &str = "select n, 1 / (n * 3.7::float8) * 10 ^ (n % 40 - 20) as f8, \
    (1 / (n * 3.7::float8) * 10 ^ (n % 20 - 10))::float4 as f4, (n * 1.1::float8) ^ 7 as big, \
    array[n / 3.0::float8, -n * 1e-5::float8] as pair, \
    (n * 12345.678::float8)::float4 as f4big, n * 98765432109876.5::float8 as f8big \
    from generate_series(1, 20000) n";

async fn setup() -> SessionHandle {
    let session = common::open().await;
    for sql in SETUP {
        common::run(&session, sql).await;
    }
    session
}

async fn csv(session: &SessionHandle, sql: &str) -> String {
    let out = Shared::default();
    let sink = CsvSink::new(out.clone(), CsvOptions::default()).unwrap();
    session.export(sql, Box::new(sink)).await.unwrap();
    out.text()
}

async fn tsv(session: &SessionHandle, sql: &str) -> String {
    let out = Shared::default();
    let sink = TsvSink::new(out.clone(), TsvOptions::default()).unwrap();
    session.export(sql, Box::new(sink)).await.unwrap();
    out.text()
}

async fn json(session: &SessionHandle, sql: &str, layout: JsonLayout) -> String {
    let out = Shared::default();
    session
        .export(sql, Box::new(JsonSink::new(out.clone(), layout)))
        .await
        .unwrap();
    out.text()
}

#[tokio::test]
async fn csv_matches_copy_for_every_type() {
    let session = setup().await;
    let ours = csv(&session, TYPES).await;
    let copy = common::copy_csv(SETUP, TYPES).await;
    assert_eq!(ours, copy);
}

#[tokio::test]
async fn csv_matches_copy_for_floats() {
    let session = setup().await;
    let ours = csv(&session, FLOATS).await;
    let copy = common::copy_csv(SETUP, FLOATS).await;
    assert_eq!(ours.lines().count(), 20_001);
    for (line, (a, b)) in ours.lines().zip(copy.lines()).enumerate() {
        assert_eq!(a, b, "line {}", line + 1);
    }
    assert_eq!(ours, copy);
}

#[tokio::test]
async fn csv_matches_copy_for_one_column() {
    let session = setup().await;
    let sql = r"select x from (values ('\.'), (''), (null), ('a')) v(x)";
    assert_eq!(csv(&session, sql).await, common::copy_csv(SETUP, sql).await);
}

#[tokio::test]
async fn tsv_matches_copy_for_every_type() {
    let session = setup().await;
    let ours = tsv(&session, TYPES).await;
    let copy = common::copy_text(SETUP, TYPES).await;
    assert_eq!(ours, copy);
}

#[tokio::test]
async fn tsv_matches_copy_for_floats() {
    let session = setup().await;
    let ours = tsv(&session, FLOATS).await;
    let copy = common::copy_text(SETUP, FLOATS).await;
    assert_eq!(ours.lines().count(), 20_001);
    assert_eq!(ours, copy);
}

#[tokio::test]
async fn tsv_matches_copy_for_control_characters() {
    let session = setup().await;
    let sql =
        r"select x from (values (E'\b\f\v\x01\x1f'), (E'a\\b\tc'), ('\.'), (''), (null)) v(x)";
    assert_eq!(
        tsv(&session, sql).await,
        common::copy_text(SETUP, sql).await
    );
}

#[tokio::test]
async fn csv_writes_bool_as_words() {
    let session = setup().await;
    let sql = "select true as t, false as f, null::bool as n, array[true, false] as a";
    assert_eq!(
        csv(&session, sql).await,
        "t,f,n,a\ntrue,false,,\"{true,false}\"\n"
    );
}

#[tokio::test]
async fn json_keeps_the_kind_of_each_value() {
    let session = setup().await;
    let sql = r#"select 1 as i, 0.1::float4 as f4, 1e15::float8 as f8, 12.50::numeric as num,
        'NaN'::numeric as nnum, 'x"y' as t, true as b, '\x00ff'::bytea as by,
        '{"a": [1, 2]}'::json as js, E'{"a":\n 1}'::json as js_lines, '{"b": 1}'::jsonb as jb,
        array[1, null] as arr, array[[1, 2], [3, 4]] as md, null::int as nul,
        '2026-11-24 10:00:00+07'::timestamptz as tstz, point(1, 2) as pt, 2 as i"#;
    let line = r#"{"i":1,"f4":0.1,"f8":1e+15,"num":12.50,"nnum":"NaN","t":"x\"y","b":true,"by":"\\x00ff","js":{"a": [1, 2]},"js_lines":{"a": 1},"jb":{"b": 1},"arr":[1,null],"md":[[1,2],[3,4]],"nul":null,"tstz":"2026-11-24 03:00:00+00","pt":"(1,2)","i_2":2}"#;
    assert_eq!(
        json(&session, sql, JsonLayout::Lines).await,
        format!("{line}\n")
    );
    assert_eq!(
        json(&session, sql, JsonLayout::Array).await,
        format!("[\n{line}\n]\n")
    );
}

#[tokio::test]
async fn json_of_every_type_parses() {
    let session = setup().await;
    let sql = format!("{TYPES}, true as b");

    let array = json(&session, &sql, JsonLayout::Array).await;
    let parsed: serde_json::Value = serde_json::from_str(&array).expect("valid JSON");
    let rows = parsed.as_array().expect("an array");
    assert_eq!(rows.len(), 1);
    let row = rows[0].as_object().expect("an object");
    assert_eq!(row.len(), 54);
    assert_eq!(row["i8min"], serde_json::json!(i64::MIN));
    assert_eq!(row["nul"], serde_json::Value::Null);
    assert_eq!(row["empty"], "");
    assert_eq!(row["lines"], "l1\nl2\r\n");
    assert_eq!(row["js"], serde_json::json!({"a": 1, "b": "x,y"}));
    assert_eq!(row["arr"], serde_json::json!([1, null, 3]));
    assert_eq!(row["grid"], serde_json::json!([[1.5, 2], [3, 4]]));
    assert_eq!(row["nan"], "NaN");
    assert_eq!(row["b"], true);

    let lines = json(&session, &sql, JsonLayout::Lines).await;
    assert_eq!(lines.lines().count(), 1);
    let line: serde_json::Value = serde_json::from_str(&lines).expect("valid JSON line");
    assert_eq!(&line, &rows[0]);
}
