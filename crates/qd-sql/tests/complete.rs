//! What the cursor expects (`completion_context`), the cursor marked with `‸`.

use std::fmt::Write;
use std::path::Path;
use std::time::Instant;

use qd_core::DbKind;
use qd_sql::{Completion, Context, RelationRef, completion_context};

const CURSOR: char = '‸';

fn at(marked: &str, kind: DbKind) -> (String, Completion) {
    let cursor = marked.find(CURSOR).expect("a ‸ in the case");
    let text = marked.replacen(CURSOR, "", 1);
    let completion = completion_context(&text, cursor, kind);
    (text, completion)
}

fn relation(relation: &RelationRef) -> String {
    let mut out = String::new();
    if let Some(namespace) = &relation.namespace {
        write!(out, "{namespace}.").unwrap();
    }
    out.push_str(&relation.name);
    if let Some(alias) = &relation.alias {
        write!(out, " {alias}").unwrap();
    }
    out
}

fn render(cases: &[&str], kind: DbKind) -> String {
    let mut out = String::new();
    for marked in cases {
        let (text, completion) = at(marked, kind);
        let context = match &completion.context {
            Context::Keyword { start: true } => "Keyword at the start".to_owned(),
            Context::Keyword { start: false } => "Keyword".to_owned(),
            Context::None => "None".to_owned(),
            Context::Relation { namespace } => match namespace {
                Some(namespace) => format!("Relation in {namespace}"),
                None => "Relation".to_owned(),
            },
            Context::Column {
                qualifier,
                relations,
            } => {
                let relations: Vec<_> = relations.iter().map(relation).collect();
                match qualifier {
                    Some(qualifier) => format!("Column of {qualifier} [{}]", relations.join(", ")),
                    None => format!("Column [{}]", relations.join(", ")),
                }
            }
        };
        let typed = &text[completion.replace.start..marked.find(CURSOR).unwrap()];
        writeln!(out, "{marked}\n    → {context}; typed {typed:?}").unwrap();
    }
    out
}

#[test]
fn postgres() {
    let cases = [
        "‸",
        "sel‸",
        "select ‸",
        "select na‸ from orders",
        "select id, ‸ from orders o join customers c on c.id = o.customer_id",
        "select * ‸",
        "select * fr‸",
        "select * from ‸",
        "select * from pub‸",
        "select * from public.‸",
        "select * from public.ord‸ o",
        "select * from orders o, ‸",
        "select * from orders o ‸",
        "select * from orders o left join ‸",
        "select * from orders o join customers c on ‸",
        "select o.‸ from orders o",
        "select o.tot‸ from public.orders as o",
        "select \"Order\".‸ from \"Order\"",
        "select * from orders where ‸",
        "select * from orders where status = ‸",
        "select * from orders where status = 'open' and ‸",
        "select * from orders where id in (‸",
        "select * from orders where id in (select ‸ from items)",
        "select count(‸) from orders",
        "select count(*‸) from orders",
        "select a * ‸ from t",
        "select * from orders order by ‸",
        "select * from orders group by status having ‸",
        "select * from orders limit ‸",
        "select * from (select ‸ from items) i",
        "select * from (‸",
        "with recent as (‸",
        "with recent as (select * from orders) select ‸ from recent r",
        "insert into orders (‸",
        "insert into public.orders (id, ‸) values (1, 2)",
        "insert into orders values (‸",
        "insert into ‸",
        "update orders set ‸",
        "update orders set status = 'x' where ‸",
        "delete from orders where ‸",
        "create table t (‸",
        "alter table ‸",
        "drop table if exists ‸",
        "select extract(year from created_at), ‸ from orders",
        "select case when ‸",
        "select x::‸ from t",
        "select 1; select ‸",
        "select 1;\n‸",
        "select * from orders; select * from ‸",
        "select 'it''s ‸",
        "select 'done'‸",
        "select 1 -- note ‸",
        "select /* note ‸ */ 1",
        "select \"Ord‸",
        "select 12‸",
        "select $$ body ‸ $$",
        "select ‸ from only orders o, lateral (select 1) x",
        "select ‸ from Orders O",
        "create function f() returns int begin atomic select 1; select * from ‸",
    ];
    insta::assert_snapshot!(render(&cases, DbKind::Postgres));
}

#[test]
fn mysql() {
    let cases = [
        "select * from `order` o where o.‸",
        "select * from shop.‸",
        "select ‸ from Orders O",
        "select * from t where a = 1 # note ‸",
        "select \"text ‸",
        "desc ‸",
        "describe ‸",
        "update t set a = 1, ‸",
        "insert into t set ‸",
        "select * from t1 straight_join ‸",
        "delimiter $$\ncreate procedure p() begin select * from ‸",
        "select * from t;\ndelimiter $$\nselect ‸ from u$$",
        "select ‸ from t partition (p1) x",
    ];
    insta::assert_snapshot!(render(&cases, DbKind::MySql));
}

#[test]
fn sqlite() {
    let cases = [
        "select ‸ from [Order Items] oi",
        "select * from main.‸",
        "select * from t indexed by i where ‸",
        "select `Weird`.‸ from `Weird`",
        "select [Ord‸",
        "create trigger tr after insert on t begin update u set ‸",
    ];
    insta::assert_snapshot!(render(&cases, DbKind::Sqlite));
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

fn check(text: &str, cursor: usize, kind: DbKind, file: &Path) {
    let completion = completion_context(text, cursor, kind);
    let replace = &completion.replace;
    assert!(
        replace.start <= cursor && cursor <= replace.end && replace.end <= text.len(),
        "{}: cursor {cursor}, replace {replace:?}",
        file.display()
    );
    assert!(text.is_char_boundary(replace.start) && text.is_char_boundary(replace.end));
}

/// Every cursor position of every sample file, and every prefix of it as half-written SQL with
/// the cursor at its end.
#[test]
fn every_cursor_of_every_sample_file() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/cases");
    let mut files = 0;
    for folder in std::fs::read_dir(root).unwrap() {
        for file in std::fs::read_dir(folder.unwrap().path()).unwrap() {
            let path = file.unwrap().path();
            let kind = dialect(&path);
            let text = std::fs::read_to_string(&path).unwrap();
            for (cursor, _) in text.char_indices().chain([(text.len(), ' ')]) {
                check(&text, cursor, kind, &path);
                check(&text[..cursor], cursor, kind, &path);
            }
            files += 1;
        }
    }
    assert!(files > 10, "{files} files");
}

/// The cursor past the end, or inside a character, moves back to a character boundary.
#[test]
fn any_offset_is_safe() {
    let text = "select říz from t";
    for cursor in 0..text.len() + 3 {
        let completion = completion_context(text, cursor, DbKind::Postgres);
        assert!(completion.replace.end <= text.len());
    }
}

/// `cargo test --release -p qd-sql --test complete -- --ignored --nocapture`
#[test]
#[ignore = "timing; run in release"]
fn time_on_large_text() {
    let statement = "select o.id, o.total, c.name from orders o join customers c on c.id = o.customer_id where o.status = 'open';\n";
    for target in [100_000, 1_000_000] {
        let mut text = statement.repeat(target / statement.len() + 1);
        text.push_str("select o.‸ from orders o");
        let cursor = text.find(CURSOR).unwrap();
        let text = text.replacen(CURSOR, "", 1);
        let mut best = f64::MAX;
        for _ in 0..5 {
            let started = Instant::now();
            let completion = completion_context(&text, cursor, DbKind::Postgres);
            best = best.min(started.elapsed().as_secs_f64() * 1000.0);
            assert!(matches!(completion.context, Context::Column { .. }));
        }
        eprintln!("{} KB: {best:.2} ms", text.len() / 1000);
    }
}
