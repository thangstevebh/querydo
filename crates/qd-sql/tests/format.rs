//! Formatting: the layout rules, snapshots, and the token check on every SQL text the repo's
//! tests use.

use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use qd_core::DbKind;
use qd_sql::{
    FormatOptions, Formatted, TokenKind, format, format_with, is_keyword, is_reserved, tokenize,
};

const KINDS: [DbKind; 4] = DbKind::ALL;

#[test]
fn sample_with_joins() {
    let before = "select o.id, c.email, sum(i.qty * i.price) as total from orders o join customers c on c.id = o.customer_id join order_items i on i.order_id = o.id where o.created_at > now() - interval '7 days' group by o.id, c.email having sum(i.qty * i.price) > 100 order by total desc";
    let after = "\
SELECT o.id, c.email, sum(i.qty * i.price) AS total
FROM orders o
JOIN customers c ON c.id = o.customer_id
JOIN order_items i ON i.order_id = o.id
WHERE o.created_at > now() - INTERVAL '7 days'
GROUP BY o.id, c.email
HAVING sum(i.qty * i.price) > 100
ORDER BY total DESC";
    let formatted = format(before, DbKind::Postgres);
    assert_eq!(formatted.text, after);
    assert_eq!(formatted.statements, 1);
    assert!(formatted.kept.is_empty());
}

/// What the crate `sqlformat` 0.5.0 broke.
#[test]
fn what_sqlformat_broke() {
    let cases = [
        (
            DbKind::Postgres,
            "select $q$ two   spaces  and 'quote' $q$",
            "SELECT $q$ two   spaces  and 'quote' $q$",
        ),
        (
            DbKind::MySql,
            "select group_concat(x), ifnull(a, 0) from t",
            "SELECT group_concat(x), ifnull(a, 0)\nFROM t",
        ),
        (
            DbKind::Postgres,
            "select doc #> '{a,b}' as v, x from t",
            "SELECT doc #> '{a,b}' AS v, x\nFROM t",
        ),
        (
            DbKind::Postgres,
            "select extract(year from now()) from t",
            "SELECT EXTRACT(YEAR FROM now())\nFROM t",
        ),
        (
            DbKind::MySql,
            "insert into t (a, b) values (1, 2) on duplicate key update b = values(b)",
            "INSERT INTO t (a, b)\nVALUES (1, 2)\nON duplicate KEY UPDATE b = VALUES(b)",
        ),
    ];
    for (kind, before, after) in cases {
        let formatted = format(before, kind);
        assert_eq!(formatted.text, after, "{before}");
        assert!(formatted.kept.is_empty());
    }
}

const POSTGRES: &[&str] = &[
    "insert into t (a, b) values (1, 2), (3, 4)",
    "insert into t select * from u",
    "insert into t (a) values (1) on conflict (a) do update set b = excluded.b where t.c > 0",
    "insert into t default values returning id",
    "update orders set status = 'x', total = 0 where id = 1",
    "update orders o set total = s.total from sums s where s.id = o.id",
    "delete from orders where id in (select order_id from items where qty = 0)",
    "select * from orders o left join customers c on c.id = o.customer_id and c.active where (o.a = 1 or o.b = 2) and o.c between 1 and 5",
    "select * from a natural join b cross join c full outer join d using (id)",
    "with recent as (select * from orders), totals as (select id, sum(x) from recent group by id) select id from totals",
    "select case when a = 1 then 'x' when a = 2 then 'y' else 'z' end as k, case b when 1 then 'one' end from t limit 10",
    "select a from t union all select b from u except select c from v",
    "select * from t where id in (select a from u union select b from v)",
    "select * from (select id from items) i",
    "select * from t where a = 1 and b in (1, 2, 3) and not exists (select 1 from u where u.id = t.id)",
    "select count(*) filter (where x > 1 and y > 2) over (partition by a order by b), string_agg(c, ',' order by c) from t",
    "select row_number() over w from t window w as (partition by a order by b)",
    "select name, type, value from settings",
    "select a is distinct from b, x::int, y::timestamptz at time zone 'utc', arr[1:2], doc->>'k', doc @> '{}' from t where id = $1",
    "select a from t order by a desc nulls last limit 10 offset 20 for update",
    "select \"Order\".id, t.select, t.\"From\" from \"Order\" join t on t.id = \"Order\".id",
    "select a+1, b*2, c||'x', d>=1, e<>2, f!=3, g-1, -h, i/2 from t where a=1",
    "select*from t where a=-1",
    "create table t (id int primary key, name text not null, check (id > 0 and id < 10))",
    "create table t (\n  id int primary key,\n  name text not null\n)",
    "create view v as select a from t where b = 1",
    "create or replace view v as select a from t",
    "create index i on t using btree (a, b) where a > 0",
    "create function f() returns int language sql as $$ select   1 $$",
    "create procedure p() language sql begin atomic insert into t values (1); select 1; end",
    "alter table t add column c int, alter column d set default 0",
    "grant select, insert on t to u",
    "set search_path = a, b",
    "select a, -- first\nb /* second */ from t -- end",
    "-- header\nselect /* columns */ a\nfrom t",
    "select a,\n       b\n  from t\n where a = 1\n   and b = 2",
    "select 'a'\n'b' from t",
    "select 1; select 2;\nselect 3",
    "select a, from where",
    "select 'unterminated",
    "select (select max(a) from u) as m, coalesce((select 1), 0) from t",
    "select e'a\\'b', b'0101', u&'d\\0061t' from t",
    "explain analyze select * from t",
    "table t",
    "values (1, 'a'), (2, 'b')",
];

const MYSQL: &[&str] = &[
    "insert into t (a, b) values (1, 2) on duplicate key update b = values(b), c = c + 1",
    "insert ignore into t values (1,'a'),(2,'b')",
    "insert into t set a = 1, b = 2",
    "replace into t (a) values (1)",
    "select replace(a, 'x', 'y') from t",
    "select ifnull(a, 0), status, `order`, t.order from t where status = 'x'",
    "select * from t where a = 1 limit 10, 20",
    "select doc->>'$.a', doc->'$.b' from t",
    "select @a:=1, @@sql_mode, @@global.max_connections, _utf8mb4'x' collate utf8mb4_bin, n'y', x'ff', 0x1f",
    "select 5--1, a-- b\nfrom t",
    "select 1 # hash\nfrom t",
    "select 1 -- dash\nfrom t",
    "/*!40101 SET NAMES utf8mb4 */",
    "create /*!32312 if not exists*/ db",
    "DELIMITER //\ncreate procedure p() begin select 1; select 2; end//\nDELIMITER ;\nselect 3;",
    "update t set a = 1 order by id limit 5",
    "delete from t where a = 1 limit 1",
    "select a from t1 straight_join t2 on t1.id = t2.id",
    "select * from t for update",
    "alter table t add column c int after b, add index i (c)",
    "create table t (id int not null auto_increment, ts timestamp default current_timestamp on update current_timestamp, primary key (id)) engine=InnoDB default charset=utf8mb4",
    "select a from t where b = 'x' collate utf8mb4_bin and c like 'a\\%' and d regexp '^a'",
    "set @a = 1, @b = 2",
    "show create table t",
];

const SQLITE: &[&str] = &[
    "insert or replace into t (a, b) values (1, 2)",
    "update or rollback t set a = 1",
    "select [a b], `c`, \"d\" from t where x glob 'a*'",
    "create trigger tr after insert on t begin update u set a = 1; end",
    "select * from t where id = ?1 or name = :name or v = @v or w = $w",
    "pragma table_info(t)",
    "select a from t where b like 'x%' escape '\\' limit 5 offset 1",
    "insert into t (a) values (1) on conflict (a) do nothing",
];

const SQLSERVER: &[&str] = &[
    "select top (10) with ties o.id, o.total from dbo.orders o with (nolock) where o.total > 0 order by o.total desc",
    "select o.id, x.note from orders o cross apply (select top 1 note from notes n where n.order_id = o.id order by n.created_at desc) x outer apply (select 1 as n) y",
    "select id, [Order Total] from orders order by id offset 10 rows fetch next 20 rows only",
    "insert into orders (id, total) output inserted.id values (1, 2), (3, 4)",
    "update o set o.total = s.total output deleted.total from orders o inner join sums s on s.id = o.id where o.id > 5",
    "delete from o from orders o join customers c on c.id = o.customer_id where c.active = 0",
    "delete top (5) from orders where total=0 option (maxdop 1)",
    "select * into #big from orders where total > 100",
    "select id, total from orders for json path",
    "select a from t\nupdate t set a = 1 where b=2",
    "select 1\n\nselect 2",
    "declare @x int = 1\nif @x=1\nbegin\n  select   1\nend",
    "merge into t using s on t.id=s.id\nwhen matched then update set a=s.a;",
    "with a as (select 1 as n) update t set n=a.n from a",
    "create or alter view v as select a from t where b = 1;",
    "create table dbo.orders (id int identity(1,1) not null, note nvarchar(max) null)",
];

/// PostgreSQL statements that do not fit on their lines, and where comments go.
const LONG: &[&str] = &[
    "select o.id from orders o left join customers c on c.id = o.customer_id and c.created_at > now() - interval '1 year' and c.country = 'VN' where o.status in ('new', 'paid')",
    "select o.id from orders o where (o.status = 'paid' and o.total > 100000 or o.status = 'refunded' and o.total > 5000) and o.customer_id is not null",
    "select a from t where exists (select 1 from a_long_table_name v where v.id = t.id and v.kind in (select kind from kinds where active and created_at > '2026-01-01'))",
    "select id from (select id, row_number() over (partition by customer_id order by created_at desc) as rn from orders where status = 'paid') ranked where rn = 1",
    "select sum(total) over (partition by customer_id, region order by created_at desc, id rows between 2 preceding and current row) as moving from orders",
    "select id, case when total > 1000 then 'big' when total > 100 then 'medium' else 'small' end as size from orders",
    "select sum(case when status = 'paid' then total when status = 'refunded' then -total else 0 end) as net, count(*) from orders",
    "update customers set first_name = 'a rather long first name', last_name = 'a rather long last name', email = null where id = 1",
    "insert into customers (id, first_name, last_name, email, phone, address_line_1, address_line_2, city) values (1, 'Ann', 'Lee', 'ann@example.com', '555-0100', '1 Main Street', null, 'Springfield')",
    "select * from t where id in (100001, 100002, 100003, 100004, 100005, 100006, 100007, 100008, 100009, 100010, -100011)",
    "select 'a long piece of text that does not fit on one line, since a string has no place to break' as note from t",
    "select coalesce(first_name, '') || ' ' || coalesce(last_name, '') || ' <' || coalesce(email, 'no email') || '>' as display_name from customers",
    "select price * quantity * (1 - discount) + shipping_cost + handling_cost - loyalty_credit - gift_card_amount as due from orders",
    "select distinct on (customer_id) customer_id, total, status, created_at, updated_at, note from orders",
    "create table orders (id bigint primary key, note text, -- free text\n status text not null default 'new' check (status in ('new', 'paid', 'shipped', 'refunded', 'cancelled')))",
    "create table paid as select * from orders where status = 'paid'",
    "with recursive tree (id, parent_id) as (select id, parent_id from nodes where parent_id is null union all select n.id, n.parent_id from nodes n join tree t on t.id = n.parent_id) select * from tree",
    "(select 1) union all (select 2) order by 1",
    "select a from (x join y on x.id = y.id) left join lateral (select max(b) from z where z.id = x.id) w on true",
    "delete from orders using customers c where c.id = orders.customer_id returning orders.id",
    "select\n  -- the id\n  a\n     , b -- the second\n     , /* third */ c\nfrom t\n-- only paid\nwhere a = 1\n-- and recent\nand b = 2\n-- end",
    "select a from t where ( a = 1 ) and b in ( 1 , 2 ) and c=-1 and d>=-2 and e - 1 = 0 and f -1 = 0",
];

const SNAPSHOTS: [(&[&str], DbKind); 5] = [
    (POSTGRES, DbKind::Postgres),
    (MYSQL, DbKind::MySql),
    (SQLITE, DbKind::Sqlite),
    (SQLSERVER, DbKind::SqlServer),
    (LONG, DbKind::Postgres),
];

fn render(cases: &[&str], kind: DbKind) -> String {
    let mut out = String::new();
    for case in cases {
        let formatted = check(case, kind);
        writeln!(out, "── {case:?}").unwrap();
        for kept in &formatted.kept {
            writeln!(out, "   kept at line {}", kept.line).unwrap();
        }
        writeln!(out, "{}\n", formatted.text).unwrap();
    }
    out
}

#[test]
fn postgres() {
    insta::assert_snapshot!(render(POSTGRES, DbKind::Postgres));
}

#[test]
fn mysql() {
    insta::assert_snapshot!(render(MYSQL, DbKind::MySql));
}

#[test]
fn sqlite() {
    insta::assert_snapshot!(render(SQLITE, DbKind::Sqlite));
}

#[test]
fn sqlserver() {
    insta::assert_snapshot!(render(SQLSERVER, DbKind::SqlServer));
}

#[test]
fn long_statements() {
    insta::assert_snapshot!(render(LONG, DbKind::Postgres));
}

/// Where the lines broke before does not matter. T-SQL is left out: there a new line can start
/// another statement.
#[test]
fn old_line_breaks_do_not_count() {
    const LAID_OUT: &[&str] = &[
        "select ",
        "select*",
        "with ",
        "insert ",
        "update ",
        "delete ",
        "replace ",
        "values ",
        "create table ",
        "create view ",
        "(select ",
    ];
    let mut compared = 0;
    for (cases, kind) in SNAPSHOTS {
        for case in cases {
            let tokens = tokenize(case, kind);
            let plain = tokens.iter().all(|token| {
                token.kind == TokenKind::Whitespace
                    || !token.kind.is_trivia() && token.kind != TokenKind::Delimiter
            });
            if kind == DbKind::SqlServer
                || !plain
                || case.contains("'\n'")
                || !LAID_OUT.iter().any(|start| case.starts_with(start))
            {
                continue;
            }
            let broken: String = tokens
                .iter()
                .map(|token| match token.kind {
                    TokenKind::Whitespace => "\n      ",
                    _ => &case[token.range.clone()],
                })
                .collect();
            assert_eq!(format(&broken, kind).text, format(case, kind).text);
            compared += 1;
        }
    }
    assert!(compared > 50, "only {compared} compared");
}

/// Any order of words and symbols keeps its tokens and formats to itself, at any width.
#[test]
fn random_tokens() {
    const PIECES: &[&str] = &[
        "select",
        "from",
        "where",
        "and",
        "or",
        "(",
        ")",
        "(",
        ")",
        ",",
        ",",
        "case",
        "when",
        "then",
        "else",
        "end",
        "join",
        "left",
        "on",
        "a",
        "b",
        "t.c",
        "1",
        "'x'",
        "=",
        "-",
        "+",
        "*",
        "||",
        "<",
        "between",
        "in",
        "union",
        "all",
        "order by",
        "group by",
        "limit",
        "offset",
        "insert into",
        "values",
        "update",
        "set",
        "delete",
        "with",
        "as",
        "returning",
        "-- c\n",
        "/* d */",
        "/* e\n f */",
        "having",
        "distinct",
        "over",
        "partition by",
        "rows between",
        "[",
        "]",
        "create table",
        "create view",
        "for update",
        "using",
        "on conflict",
        "do update set",
        "->",
        "->>",
        "::",
        "@v",
        ":n",
        "$1",
        "window",
        "top",
        "default values",
        "exists",
        "not",
        "is distinct from",
        "null",
        "go",
        "into",
        "output",
        "while",
        "begin",
        ";",
    ];
    const SPACES: &[&str] = &["", " ", " ", " ", "\n", "\n  ", "  "];
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = |count: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % count as u64) as usize
    };
    for _ in 0..1_500 {
        let mut text = [
            "select ",
            "with a as (select 1) ",
            "insert into t ",
            "create table t (",
        ][next(4)]
        .to_owned();
        for _ in 0..next(40) {
            text.push_str(PIECES[next(PIECES.len())]);
            text.push_str(SPACES[next(SPACES.len())]);
        }
        for kind in KINDS {
            check(&text, kind);
            check_width(&text, kind, 20);
        }
    }
}

/// Bracket inside bracket, as many as a generated text may have.
#[test]
fn deep_brackets() {
    let deep = 20_000;
    for (open, close) in [
        ("(", ")"),
        ("(select ", ")"),
        ("((select 1) union ", ")"),
        ("(", ") union select 1"),
        ("case when ", " end"),
        ("(", ""),
        ("[", "]"),
    ] {
        let text = format!("select {}1{}", open.repeat(deep), close.repeat(deep));
        assert_eq!(format(&text, DbKind::Postgres).statements, 1);
    }
}

#[test]
fn keywords_keep_their_case_where_the_dialect_needs_it() {
    let formatted = format(
        "select status, `select`, t.from, name from t",
        DbKind::MySql,
    );
    assert_eq!(
        formatted.text,
        "SELECT status, `select`, t.from, name\nFROM t"
    );
    let formatted = format("select status, t.from, name from t", DbKind::Postgres);
    assert_eq!(formatted.text, "SELECT status, t.from, NAME\nFROM t");
}

#[test]
fn kept_statements_are_reported_by_line() {
    // Alone on its line, the second statement would turn into a `DELIMITER` command.
    let text = "select 1; delimiter x;\nselect 3";
    let formatted = format(text, DbKind::MySql);
    assert_eq!(formatted.statements, 3);
    assert_eq!(formatted.text, "SELECT 1; delimiter x;\nSELECT 3");
    assert_eq!(formatted.kept.len(), 1);
    let kept = &formatted.kept[0];
    assert_eq!(&formatted.text[kept.range.clone()], "delimiter x");
    assert_eq!(kept.line, 1);

    let formatted = format("select 1;\nselect 2;\nselect", DbKind::Postgres);
    assert_eq!(formatted.statements, 3);
    assert!(formatted.kept.is_empty());
    assert_eq!(formatted.text, "SELECT 1;\nSELECT 2;\nSELECT");
}

#[test]
fn line_endings_follow_the_text() {
    let formatted = format("select a,\r\nb from t", DbKind::Postgres);
    assert_eq!(formatted.text, "SELECT a, b\r\nFROM t");
}

/// The tokens of the whole text, apart from whitespace and the case of keywords, are the same
/// before and after; the output formats to itself. Panics otherwise.
fn check(text: &str, kind: DbKind) -> Formatted {
    check_width(text, kind, FormatOptions::default().line_width)
}

fn check_width(text: &str, kind: DbKind, line_width: usize) -> Formatted {
    let options = FormatOptions {
        line_width,
        ..FormatOptions::default()
    };
    let format = |text: &str| format_with(text, kind, &options);
    let formatted = format(text);
    let significant = |text: &str| -> Vec<(TokenKind, String)> {
        tokenize(text, kind)
            .into_iter()
            .filter(|token| token.kind != TokenKind::Whitespace)
            .map(|token| (token.kind, text[token.range].to_owned()))
            .collect()
    };
    let (before, after) = (significant(text), significant(&formatted.text));
    assert_eq!(before.len(), after.len(), "{kind:?} {text:?}");
    for ((kind_before, old), (kind_after, new)) in before.iter().zip(&after) {
        assert_eq!(kind_before, kind_after, "{text:?}");
        if old != new {
            let keyword = match kind {
                DbKind::MySql => is_reserved(old, kind),
                DbKind::Postgres | DbKind::Sqlite | DbKind::SqlServer => is_keyword(old, kind),
            };
            assert!(
                *kind_before == TokenKind::Word && keyword && old.eq_ignore_ascii_case(new),
                "{old:?} became {new:?} in {kind:?} {text:?}"
            );
        }
    }
    let again = format(&formatted.text);
    assert_eq!(
        again.text, formatted.text,
        "not idempotent: {kind:?} {text:?}"
    );
    formatted
}

/// A column named `go` never lands on a line of its own, where it would end the batch.
#[test]
fn sqlserver_go_column() {
    let ms = DbKind::SqlServer;
    for (text, expected) in [
        ("select a, go from t", "SELECT a, go\nFROM t"),
        ("select a, Go", "SELECT a, Go"),
        ("select go, a from t", "SELECT go, a\nFROM t"),
        (
            "select a_rather_long_column_name, another_rather_long_column_name, a_third_column, go",
            "SELECT\n  a_rather_long_column_name,\n  another_rather_long_column_name,\n  a_third_column, go",
        ),
    ] {
        let formatted = check(text, ms);
        assert!(formatted.kept.is_empty(), "{text:?}");
        assert_eq!(formatted.text, expected, "{text:?}");
    }
    assert_eq!(check("select 1\ngo", ms).text, "SELECT 1\ngo");
}

/// Every sample file formats, and nothing is kept.
#[test]
fn sample_files() {
    insta::glob!("cases/**/*.sql", |path| {
        let text = std::fs::read_to_string(path).unwrap();
        let kind = dialect(path);
        let formatted = check(&text, kind);
        assert!(formatted.kept.is_empty(), "{path:?}: {:?}", formatted.kept);
    });
}

/// Half-written SQL: every prefix of the samples and of the snapshot cases formats without changing
/// its tokens, and formats to itself again.
#[test]
fn every_prefix() {
    let mut texts: Vec<(String, DbKind)> = Vec::new();
    insta::glob!("cases/**/*.sql", |path| {
        texts.push((std::fs::read_to_string(path).unwrap(), dialect(path)));
    });
    for (cases, kind) in SNAPSHOTS {
        texts.extend(cases.iter().map(|case| (case.to_string(), kind)));
    }
    for (text, kind) in &texts {
        for end in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
            check(&text[..end], *kind);
        }
    }
}

fn dialect(path: &Path) -> DbKind {
    match path
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
    {
        Some("postgres") => DbKind::Postgres,
        Some("mysql") => DbKind::MySql,
        Some("sqlite") => DbKind::Sqlite,
        Some("sqlserver") => DbKind::SqlServer,
        other => panic!("no dialect for folder {other:?}"),
    }
}

/// Files with statements meant to be kept; this one also has its own checks.
const MEANT_TO_BE_KEPT: [&str; 4] = [
    "qd-sql/tests/format.rs",
    "cli/src/sql_format.rs",
    "cli/tests/format.rs",
    "desktop/tests/history.rs",
];

/// SQL in string literals across the workspace's Rust code, in every dialect.
#[test]
fn sql_from_the_workspace() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for dir in ["crates", "apps"] {
        rust_files(&root.join(dir), &mut files);
    }
    files.retain(|file| !MEANT_TO_BE_KEPT.iter().any(|end| file.ends_with(end)));
    let mut texts: Vec<String> = files
        .iter()
        .flat_map(|file| string_literals(&std::fs::read_to_string(file).unwrap()))
        .filter(|text| looks_like_sql(text))
        .collect();
    texts.sort();
    texts.dedup();
    assert!(texts.len() > 300, "only {} SQL texts found", texts.len());
    let mut kept = Vec::new();
    for text in &texts {
        for kind in KINDS {
            check_width(text, kind, 30);
            if !check(text, kind).kept.is_empty() {
                kept.push(format!("{kind:?} {text:?}"));
            }
        }
    }
    assert!(kept.is_empty(), "kept:\n{}", kept.join("\n"));
    eprintln!("{} SQL texts", texts.len());
}

fn rust_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "target") {
                rust_files(&path, files);
            }
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
}

fn looks_like_sql(text: &str) -> bool {
    const STARTS: &[&str] = &[
        "select ",
        "insert ",
        "update ",
        "delete ",
        "create ",
        "with ",
        "drop ",
        "alter ",
        "explain ",
        "values ",
        "replace ",
        "grant ",
        "pragma ",
        "set ",
        "show ",
        "begin",
        "call ",
        "do ",
        "truncate ",
        "comment ",
        "table ",
        "(select",
    ];
    let lower = text.trim_start().to_ascii_lowercase();
    STARTS.iter().any(|start| lower.starts_with(start))
}

/// String literals of Rust source, escapes resolved; good enough for test files.
fn string_literals(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i += 2;
            }
            b'\'' => {
                // A char literal ('x', '\n', '"'); otherwise a lifetime.
                if bytes.get(i + 1) == Some(&b'\\') {
                    i += 2;
                    while i < bytes.len() && bytes[i] != b'\'' {
                        i += 1;
                    }
                    i += 1;
                } else if let Some(end) = source[i + 1..].char_indices().nth(1)
                    && source[i + 1 + end.0..].starts_with('\'')
                {
                    i += 1 + end.0 + 1;
                } else {
                    i += 1;
                }
            }
            b'r' if matches!(bytes.get(i + 1), Some(b'"' | b'#'))
                && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_') =>
            {
                let hashes = bytes[i + 1..].iter().take_while(|&&b| b == b'#').count();
                let open = i + 1 + hashes;
                if bytes.get(open) != Some(&b'"') {
                    i += 1;
                    continue;
                }
                let close = format!("\"{}", "#".repeat(hashes));
                let body_start = open + 1;
                let end = source[body_start..]
                    .find(&close)
                    .map_or(source.len(), |n| body_start + n);
                out.push(source[body_start..end].to_owned());
                i = end + close.len();
            }
            b'"' => {
                let mut text = String::new();
                let mut chars = source[i + 1..].char_indices();
                let mut end = source.len();
                while let Some((n, c)) = chars.next() {
                    match c {
                        '"' => {
                            end = i + 1 + n + 1;
                            break;
                        }
                        '\\' => match chars.next().map(|(_, c)| c) {
                            Some('n') => text.push('\n'),
                            Some('t') => text.push('\t'),
                            Some('r') => text.push('\r'),
                            Some('0') => text.push('\0'),
                            Some('\n') => {
                                while chars.clone().next().is_some_and(|(_, c)| c.is_whitespace()) {
                                    chars.next();
                                }
                            }
                            Some('u') => {
                                let mut hex = String::new();
                                for (_, c) in chars.by_ref() {
                                    match c {
                                        '{' => {}
                                        '}' => break,
                                        c => hex.push(c),
                                    }
                                }
                                if let Some(c) =
                                    u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
                                {
                                    text.push(c);
                                }
                            }
                            Some(c) => text.push(c),
                            None => {}
                        },
                        c => text.push(c),
                    }
                }
                out.push(text);
                i = end;
            }
            _ => i += 1,
        }
    }
    out
}

/// `cargo test --release -p qd-sql --test format -- --ignored --nocapture`
#[test]
#[ignore = "timing; run in release"]
fn time_on_large_text() {
    let mut file = String::new();
    let statements = 60_000;
    for n in 1..=statements {
        writeln!(
            file,
            "insert into orders (id, customer_id, status, total, note) values ({n}, {}, 'paid', {}.50, 'order note {n}');",
            n % 1000,
            n % 500
        )
        .unwrap();
    }
    let mut big = String::from("insert into orders (id, customer_id, status, total) values ");
    let mut m = 0;
    while big.len() < 229_000 {
        m += 1;
        if m > 1 {
            big.push_str(", ");
        }
        write!(big, "({m}, {}, 'paid', {}.50)", m % 1000, m % 500).unwrap();
    }
    for (name, text, count) in [("file", &file, statements), ("one insert", &big, 1)] {
        let mut best = f64::MAX;
        for _ in 0..3 {
            let started = Instant::now();
            let formatted = format(text, DbKind::MySql);
            best = best.min(started.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(formatted.statements, count);
            assert!(formatted.kept.is_empty());
        }
        eprintln!(
            "{name}: {} KB, {count} statements: {best:.0} ms",
            text.len() / 1000
        );
    }
}
