use std::fmt::Write;
use std::path::Path;

use qd_core::DbKind;
use qd_sql::{split, statement_at, tokenize};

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

fn render(text: &str, kind: DbKind) -> String {
    let mut out = String::new();
    for (n, statement) in split(text, kind).iter().enumerate() {
        writeln!(out, "── {} · bytes {:?}", n + 1, statement.range).unwrap();
        writeln!(out, "{}", statement.text(text)).unwrap();
    }
    out
}

fn check_tokens_cover(text: &str, kind: DbKind) {
    let mut pos = 0;
    for token in tokenize(text, kind) {
        assert_eq!(token.range.start, pos, "gap or overlap before {token:?}");
        assert!(token.range.end > pos, "empty token {token:?}");
        pos = token.range.end;
    }
    assert_eq!(pos, text.len(), "tokens stop before the end");
}

fn check_statements(text: &str, kind: DbKind) {
    let statements = split(text, kind);
    let mut last_end = 0;
    for statement in &statements {
        let body = statement.text(text);
        assert!(statement.range.start >= last_end, "statements overlap");
        assert!(!body.is_empty());
        assert_eq!(body, body.trim(), "whitespace around {body:?}");
        last_end = statement.range.end;
    }
    for cursor in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
        let chosen = statement_at(text, cursor, kind);
        assert_eq!(chosen.is_some(), !statements.is_empty());
        if let Some(chosen) = chosen {
            assert!(statements.contains(&chosen));
        }
    }
}

#[test]
fn sample_files() {
    insta::glob!("cases/**/*.sql", |path| {
        let text = std::fs::read_to_string(path).unwrap();
        let kind = dialect(path);
        check_tokens_cover(&text, kind);
        check_statements(&text, kind);
        insta::assert_snapshot!(render(&text, kind));
    });
}

/// Half-written SQL: every prefix of every sample still tokenizes and splits.
#[test]
fn every_prefix_of_the_samples() {
    insta::glob!("cases/**/*.sql", |path| {
        let text = std::fs::read_to_string(path).unwrap();
        let kind = dialect(path);
        for end in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
            let prefix = &text[..end];
            check_tokens_cover(prefix, kind);
            for statement in split(prefix, kind) {
                let body = statement.text(prefix);
                assert_eq!(body, body.trim());
            }
        }
    });
}

fn texts(text: &str, kind: DbKind) -> Vec<&str> {
    split(text, kind)
        .iter()
        .map(|statement| statement.text(text))
        .collect()
}

/// `;` and `GO` lines end a T-SQL statement; a `GO` elsewhere is a word.
#[test]
fn sqlserver_go_lines() {
    let ms = DbKind::SqlServer;
    for (text, expected) in [
        ("select 1\ngo\nselect 2", &["select 1", "select 2"][..]),
        ("select 1\r\nGo\r\nselect 2\r\n", &["select 1", "select 2"]),
        (
            "select 1\n  GO  -- end\nselect 2",
            &["select 1", "select 2"],
        ),
        ("select 1\n\tGO\t\nselect 2", &["select 1", "select 2"]),
        ("select 1 go\nselect 2", &["select 1 go\nselect 2"]),
        (
            "select 1\ngoto x\nselect 2",
            &["select 1\ngoto x\nselect 2"],
        ),
        (
            "select 1\ngo /* x */\nselect 2",
            &["select 1\ngo /* x */\nselect 2"],
        ),
        ("select 1\n[go]\nselect 2", &["select 1\n[go]\nselect 2"]),
        ("select 'a\ngo\nb'", &["select 'a\ngo\nb'"]),
        ("select 1 -- x\ngo", &["select 1 -- x"]),
        ("go\ngo\nselect 1\ngo\ngo", &["select 1"]),
        ("select 1\nGO 2\nselect 2", &["select 1", "select 2"]),
        ("select 1\nGO2\nselect 2", &["select 1\nGO2\nselect 2"]),
        (
            "begin\nselect 1;\ngo\nselect 2",
            &["begin\nselect 1;", "select 2"],
        ),
    ] {
        assert_eq!(texts(text, ms), expected, "{text:?}");
    }
    assert_eq!(texts("select 1\ngo\nselect 2", DbKind::Postgres).len(), 1);
}

/// `GO 5` would run a batch five times: the engine refuses it before sending anything.
#[test]
fn sqlserver_go_with_a_count() {
    let ms = DbKind::SqlServer;
    let text = "select 1\nGO\nselect 2\ngo  12 -- twelve\nselect 3\nGO 1";
    let range = qd_sql::repeated_batch(text, ms).unwrap();
    assert_eq!(&text[range], "go  12");
    for text in [
        "select 1\ngo\nselect 2",
        "select 'x\ngo 5\n'",
        "/*\ngo 5\n*/",
        "-- go 5",
        "select 1 go 5",
        "",
    ] {
        assert_eq!(qd_sql::repeated_batch(text, ms), None, "{text:?}");
        assert_eq!(qd_sql::repeated_batch(text, DbKind::MySql), None);
    }
}

/// Blocks hold their `;`, `BEGIN TRAN` opens none, a routine runs to the next `GO`.
#[test]
fn sqlserver_blocks() {
    let ms = DbKind::SqlServer;
    for (text, expected) in [
        (
            "begin tran; update t set a = 1; commit",
            &["begin tran", "update t set a = 1", "commit"][..],
        ),
        (
            "begin transaction t1; select 1",
            &["begin transaction t1", "select 1"],
        ),
        (
            "begin distributed tran; select 1",
            &["begin distributed tran", "select 1"],
        ),
        (
            "if 1 = 1 begin select 1; select 2; end; select 3",
            &["if 1 = 1 begin select 1; select 2; end", "select 3"],
        ),
        (
            "begin begin select 1; end; select 2; end; select 3",
            &["begin begin select 1; end; select 2; end", "select 3"],
        ),
        (
            "select case when a = 1 then 'x' end; select 2",
            &["select case when a = 1 then 'x' end", "select 2"],
        ),
        (
            "begin select case a when 1 then 2 end; end; select 3",
            &["begin select case a when 1 then 2 end; end", "select 3"],
        ),
        (
            "begin end conversation @h; select 1; end; select 2",
            &["begin end conversation @h; select 1; end", "select 2"],
        ),
        (
            "create proc p as select 1; select 2\ngo\nselect 3",
            &["create proc p as select 1; select 2", "select 3"],
        ),
        (
            "CREATE OR ALTER TRIGGER tr ON t AFTER INSERT AS BEGIN SELECT 1; END; SELECT 2",
            &["CREATE OR ALTER TRIGGER tr ON t AFTER INSERT AS BEGIN SELECT 1; END; SELECT 2"],
        ),
        (
            "alter function f() returns int as begin return 1; end",
            &["alter function f() returns int as begin return 1; end"],
        ),
        (
            "create table proc (a int); select 1",
            &["create table proc (a int)", "select 1"],
        ),
        ("end; select 1", &["end", "select 1"]),
        ("begin; select 1", &["begin; select 1"]),
    ] {
        assert_eq!(texts(text, ms), expected, "{text:?}");
    }
}
