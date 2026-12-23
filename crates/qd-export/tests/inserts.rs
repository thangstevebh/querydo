//! Tables exported as `INSERT`s and loaded back on the main version of each database
//! (`types/inserts.rs`).

mod common;
mod types;

use std::env;
use std::fs;
use std::path::PathBuf;

use types::inserts::{self, Filled, Tables};
use types::{mysql, postgres, sqlite, sqlserver};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("qd-inserts-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn url(&self) -> String {
        format!("sqlite://{}?mode=rwc", self.0.join("inserts.db").display())
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn postgres_types() {
    inserts::check_suite(&postgres::url(), &postgres::SUITE).await;
}

#[tokio::test]
async fn mysql_types() {
    inserts::check_suite(&mysql::mysql_url(), &mysql::SUITE).await;
}

#[tokio::test]
async fn mariadb_types() {
    inserts::check_suite(&mysql::mariadb_url(), &mysql::SUITE).await;
}

#[tokio::test]
async fn sqlserver_types() {
    inserts::check_suite(&sqlserver::url_2022(), &sqlserver::SUITE).await;
}

#[tokio::test]
async fn sqlite_types() {
    let dir = Dir::new("types");
    inserts::check_suite(&dir.url(), &sqlite::SUITE).await;
}

/// What the type suites leave out: types read as text or bytes, text that looks like SQL, floats
/// of every size in one statement.
#[tokio::test]
async fn postgres_odd_values() {
    let tables = Tables {
        before: &[
            "drop table if exists qd_dump_odd, qd_dump_odd_copy",
            "drop type if exists qd_dump_mood, qd_dump_pair",
            "create type qd_dump_mood as enum ('so so', 'it''s')",
            "create type qd_dump_pair as (a int, b text)",
        ],
        create: "create table {t} (id int primary key, mood qd_dump_mood, pair qd_dump_pair,
            bits bit(5), vbits bit varying, m money, x xml, v tsvector, p point, r int4range,
            mr numrange, bys bytea[], bs bool[], ds date[], js json[], o oid, n name, c \"char\",
            f double precision, f4 real, num numeric, t text, moods qd_dump_mood[])",
        fill: &[r#"insert into {t} values
            (1, 'it''s', row(1, 'a "b" \ c'), b'10110', b'', 1234.5, '<a b="c">x</a>', 'a:1 b:2',
             '(1.5,-2)', '[1,10)', '(,1.5]', array['\x00ff'::bytea, null], '{t,f,null}',
             '{2024-01-02,infinity}', array['{"a": "\""}'::json], 4294967295, 'a"b', 'x',
             1e300, 1e30, 1e-20, E'a\nGO\n''; drop table x; --', '{so so,"it''s"}'),
            (2, 'so so', row(null, ''), b'00000', b'1', -0.01, '', '', '(0,0)', 'empty',
             null, '{}', '{}', '{}', '{}', 0, '', '',
             1e-300, 1e-30, 1e20, E'\\x00 \\'' $$ $tag$ /* -- ', '{}'),
            (3, null, null, null, null, null, null, null, null, null, null, null, null, null,
             null, null, null, null, 0.1, 0.1, 'NaN', E'\u2028\u0085\u00a0', null),
            (4, null, null, null, null, null, null, null, null, null, null, null, null, null,
             null, null, null, null, 'NaN', '-Infinity', 'Infinity', null, null)"#],
        after: &["drop type qd_dump_mood, qd_dump_pair"],
    };
    inserts::check_tables(&postgres::url(), "qd_dump_odd", &tables).await;
}

const MYSQL_TEXT: &str = r##"insert into {t} (id, f, t) values
    (3, 1e300, 'a\nGO\n\'; drop table x; -- '),
    (4, 1e-300, '\\\' \0 \Z `"# /* '),
    (5, 123456789012345680, 'DELIMITER $$\n')"##;

#[tokio::test]
async fn mysql_odd_values() {
    let tables = Tables {
        before: &[],
        create: "create table {t} (id int primary key, f double, t text, g geometry, p point,
            vb varbinary(20), b1 bit(1), e enum('it''s', 'a\\\\b'), j json, zf int(6) zerofill)
            character set utf8mb4",
        fill: &[
            r#"insert into {t} (id, f, t, g, p, vb, b1, e, j, zf) values
            (1, -0e0, '', st_geomfromtext('linestring(0 0, 1.5 -2)', 4326), point(1, 2),
             x'275C00', b'1', 'it''s', '{"a": "it\'s \\\\ \\" x"}', 7),
            (2, 0.1, ' ', null, null, x'', b'0', 'a\\b', 'null', 123456)"#,
            MYSQL_TEXT,
        ],
        after: &[],
    };
    inserts::check_tables(&mysql::mysql_url(), "qd_dump_odd", &tables).await;
}

#[tokio::test]
async fn mariadb_odd_values() {
    let tables = Tables {
        before: &[],
        create: "create table {t} (id int primary key, f double, t text, g geometry, u uuid,
            i6 inet6, v vector(3), j json) character set utf8mb4",
        fill: &[
            r#"insert into {t} (id, f, t, g, u, i6, v, j) values
            (1, 0.1, '', st_geomfromtext('point(1.5 -2)'),
             '123e4567-e89b-12d3-a456-426655440000', '2001:db8::1', vec_fromtext('[1,-2.5,0]'),
             '{"a": "it\'s \\\\"}'),
            (2, 0.2, '', null, null, null, null, null)"#,
            MYSQL_TEXT,
        ],
        after: &[],
    };
    inserts::check_tables(&mysql::mariadb_url(), "qd_dump_odd", &tables).await;
}

#[tokio::test]
async fn sqlserver_odd_values() {
    let tables = Tables {
        before: &[],
        create: "create table {t} (id int primary key, f float, f4 real, n decimal(38, 20),
            t nvarchar(max), vb varbinary(max), geo geography, sn sysname, dt datetime,
            v sql_variant)",
        fill: &["insert into {t} values
            (1, 1.7976931348623157e308, 3.4e38, 999999999999999999.99999999999999999999,
             N'a' + nchar(10) + N'GO' + nchar(10) + N'''; drop table x; --', 0x2700,
             geography::Point(47.6, -122.3, 4326), N'a]b', '2024-01-02T10:00:00.997',
             cast(N'0x58' as sql_variant)),
            (2, 0.00012345678901234567, 0.1, 0.00000000000000000001,
             replicate(cast(N'ẅ' as nvarchar(max)), 9000), null, null, N'', null, cast(0x58 as sql_variant)),
            (3, 123456789012345680, 16777216, -1, N'c:\\' + nchar(10) + N'x\\' + nchar(13)
             + nchar(10) + N'y\\' + nchar(13) + N'z\\', 0x, null, N'', null, null),
            (4, 5e-300, -1e-30, 0, N'$(x) %s', cast(replicate(cast('x' as varchar(max)), 9000) as
             varbinary(max)), null, N'', '1753-01-01',
             cast(-1.50 as sql_variant)),
            (5, -0e0, -0e0, 0, N'', null, null, N'', null, cast(cast('2024-01-02' as date) as sql_variant))"],
        after: &[],
    };
    inserts::check_tables(&sqlserver::url_2022(), "qd_dump_odd", &tables).await;
}

/// SQLite keeps the kind of each value, whatever the column says.
#[tokio::test]
async fn sqlite_odd_values() {
    let tables = Tables {
        before: &[],
        create: "create table {t} (id integer primary key, a, b blob, i integer, t text)",
        fill: &["insert into {t} values
            (1, 5, 5.0, 'abc', 5), (2, 5.0, 5, x'00', '5.0'), (3, '5', '5', 1.5, x'ff'),
            (4, x'35', x'', 9e999, char(97, 0, 98)), (5, -9e999, -0.0, '', 'a' || char(10) || 'GO'
             || char(10) || '''; drop table x; --'), (6, 1e300, 1e-300, 123456789012345680.0, '')"],
        after: &[],
    };
    let dir = Dir::new("odd");
    inserts::check_tables(&dir.url(), "qd_dump_odd", &tables).await;
}

/// Both ways of writing the rows; the file with as many rows in a statement as the server takes.
async fn check_filled(url: &str, name: &str, filled: &Filled) -> String {
    inserts::check_filled(url, name, filled, Some(1)).await;
    inserts::check_filled(url, name, filled, None).await
}

/// A name that has to be quoted, also inside the literal of `pg_get_serial_sequence`.
const ODD_NAME: &str = "qd dump'\"`]A";

#[tokio::test]
async fn postgres_numbers_and_computed_columns() {
    let filled = Filled {
        create: "create table {t} (id bigint generated always as identity primary key,
            n int, twice int generated always as (n * 2) stored)",
        fill: &["insert into {t} (id, n) overriding system value values (7, 1), (40, 2), (-3, 3)"],
        computed: &["twice"],
        own: &[],
        next: "41",
    };
    let file = check_filled(&postgres::url(), ODD_NAME, &filled).await;
    assert!(file.contains(" OVERRIDING SYSTEM VALUE "), "{file}");

    let filled = Filled {
        create: "create table {t} (id int generated by default as identity primary key, n int)",
        fill: &["insert into {t} (id, n) values (12, 1)"],
        computed: &[],
        own: &[],
        next: "13",
    };
    check_filled(&postgres::url(), "qd_dump_identity", &filled).await;

    let filled = Filled {
        create: "create table {t} (id smallserial primary key, n int, \"N'2\" bigserial)",
        fill: &["insert into {t} (id, n, \"N'2\") values (12, 1, 900), (3, 4, 5)"],
        computed: &[],
        own: &[],
        next: "13",
    };
    let file = check_filled(&postgres::url(), "qd_dump_serial", &filled).await;
    assert_eq!(file.matches("setval").count(), 2, "{file}");

    // A sequence goes no lower than 1, and nothing is left to move.
    let filled = Filled {
        create: "create table {t} (id int generated always as identity primary key, n int)",
        fill: &["insert into {t} (id, n) overriding system value values (-5, 1)"],
        computed: &[],
        own: &[],
        next: "1",
    };
    check_filled(&postgres::url(), "qd_dump_below", &filled).await;

    // A default taken from a sequence the column does not own: the file loads, and moves nothing.
    let filled = Filled {
        create: "create table {t} (id int primary key default nextval('qd_dump_numbers'), n int)",
        fill: &["insert into {t} (id, n) values (700, 1)"],
        computed: &[],
        own: &[],
        next: "1",
    };
    let (session, _metadata) = types::literals::open(&postgres::url()).await;
    let exec = types::literals::exec;
    exec(
        &session,
        "drop table if exists qd_dump_shared, qd_dump_shared_copy",
    )
    .await;
    exec(&session, "drop sequence if exists qd_dump_numbers").await;
    exec(&session, "create sequence qd_dump_numbers").await;
    inserts::check_filled(&postgres::url(), "qd_dump_shared", &filled, None).await;
    exec(&session, "drop sequence qd_dump_numbers").await;
}

const MYSQL_FILLED: Filled = Filled {
    create: "create table {t} (id int auto_increment primary key, n int,
        twice int generated always as (n * 2) stored, half double generated always as (n / 2)
        virtual)",
    fill: &[
        "insert into {t} (id, n) values (7, 1), (40, 2), (-3, 3)",
        "update {t} set id = 0 where id = 7",
    ],
    computed: &["twice", "half"],
    own: &[],
    next: "41",
};

#[tokio::test]
async fn mysql_numbers_and_computed_columns() {
    for url in [mysql::mysql_url(), mysql::mariadb_url()] {
        let file = check_filled(&url, ODD_NAME, &MYSQL_FILLED).await;
        assert!(file.contains("NO_AUTO_VALUE_ON_ZERO"), "{file}");
        // The session is left as it was, with no mode set at all too.
        let session = types::open(&url).await;
        for mode in ["STRICT_TRANS_TABLES,NO_ZERO_DATE", ""] {
            let set = format!("set sql_mode = '{mode}'");
            types::literals::exec(&session, &set).await;
            let before = types::csv(&session, "select @@sql_mode").await;
            let only_settings: String = file
                .lines()
                .filter(|line| line.starts_with("SET ") && line.contains("sql_mode"))
                .map(|line| format!("{line}\n"))
                .collect();
            assert_eq!(only_settings.lines().count(), 3, "{file}");
            inserts::load(&session, &only_settings).await;
            assert_eq!(types::csv(&session, "select @@sql_mode").await, before);
        }
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn sqlite_numbers_and_computed_columns() {
    let dir = Dir::new("filled");
    let mut filled = Filled {
        create: "create table {t} (id integer primary key autoincrement, n int,
            twice int generated always as (n * 2) stored,
            half real generated always as (n / 2.0) virtual)",
        fill: &["insert into {t} (id, n) values (7, 1), (40, 2), (-3, 3), (0, 4)"],
        computed: &["twice", "half"],
        own: &[],
        next: "41",
    };
    check_filled(&dir.url(), ODD_NAME, &filled).await;
    filled.create = "create table {t} (id integer primary key, n int,
        twice int generated always as (n * 2), half)";
    filled.computed = &["twice"];
    check_filled(&dir.url(), "qd_dump_rowid", &filled).await;
}

#[tokio::test]
async fn sqlserver_numbers_and_computed_columns() {
    let filled = Filled {
        create: "create table {t} (id int identity primary key, n int, v rowversion,
            twice as n * 2, half as n / 2.0 persisted)",
        fill: &[
            "set identity_insert {t} on",
            "insert into {t} (id, n) values (7, 1), (40, 2), (-3, 3), (0, 4)",
            "set identity_insert {t} off",
        ],
        computed: &["v", "twice", "half"],
        own: &["v"],
        next: "41",
    };
    let file = check_filled(&sqlserver::url_2022(), ODD_NAME, &filled).await;
    assert!(
        file.contains(" ON;\nGO\n") && file.contains(" OFF;\nGO\n"),
        "{file}"
    );
}

/// More rows than one statement takes, on each database.
#[tokio::test]
async fn many_rows() {
    let dir = Dir::new("many");
    let digits = "(select 0 d union all select 1 union all select 2 union all select 3 union all \
                  select 4 union all select 5 union all select 6 union all select 7 union all \
                  select 8 union all select 9)";
    let fill = format!(
        "insert into {{t}} (id, n, t) select a.d + 10 * b.d + 100 * c.d + 1000 * d.d, a.d, \
         'it''s a row' from {digits} a, {digits} b, {digits} c, \
         (select 0 d union all select 1) d where 100 * c.d + 1000 * d.d < 1100"
    );
    let fill: &'static str = fill.leak();
    let tables = Tables {
        before: &[],
        create: "create table {t} (id int primary key, n int, t varchar(20))",
        fill: vec![fill].leak(),
        after: &[],
    };
    for url in [
        postgres::url(),
        mysql::mysql_url(),
        mysql::mariadb_url(),
        sqlserver::url_2022(),
        dir.url(),
    ] {
        inserts::check_tables(&url, "qd_dump_many", &tables).await;
    }
}
