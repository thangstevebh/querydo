use qd_core::DbKind;
use qd_sql::{split, statement_at};

const CURSOR: char = '‸';

/// The statement chosen when the cursor sits where `‸` is in `marked`.
fn chosen(marked: &str, kind: DbKind) -> Option<String> {
    let cursor = marked.find(CURSOR).expect("marked text has a cursor");
    let text = marked.replacen(CURSOR, "", 1);
    statement_at(&text, cursor, kind).map(|statement| statement.text(&text).to_owned())
}

fn pg(marked: &str) -> Option<String> {
    chosen(marked, DbKind::Postgres)
}

#[test]
fn inside_a_statement() {
    assert_eq!(
        pg("select 1;\nsel‸ect 2;\nselect 3;").as_deref(),
        Some("select 2")
    );
    assert_eq!(pg("‸select 1;\nselect 2;").as_deref(), Some("select 1"));
    assert_eq!(pg("select 1‸;\nselect 2;").as_deref(), Some("select 1"));
}

#[test]
fn right_after_the_semicolon() {
    assert_eq!(pg("select 1;‸\nselect 2;").as_deref(), Some("select 1"));
    assert_eq!(pg("select 1;‸select 2;").as_deref(), Some("select 1"));
    assert_eq!(pg("select 1;s‸elect 2;").as_deref(), Some("select 2"));
    assert_eq!(pg("select 1;   ‸\nselect 2;").as_deref(), Some("select 1"));
}

#[test]
fn blank_line_between_two_statements() {
    assert_eq!(pg("select 1;\n‸\nselect 2;").as_deref(), Some("select 1"));
    assert_eq!(
        pg("select 1;\n\n  ‸\n\nselect 2;").as_deref(),
        Some("select 1")
    );
}

#[test]
fn end_of_file() {
    assert_eq!(pg("select 1;\nselect 2;‸").as_deref(), Some("select 2"));
    assert_eq!(pg("select 1;\nselect 2;\n\n‸").as_deref(), Some("select 2"));
    assert_eq!(pg("select 1;\nselect 2‸").as_deref(), Some("select 2"));
    assert_eq!(
        pg("select 1;\nselect 'abc‸").as_deref(),
        Some("select 'abc")
    );
}

#[test]
fn above_the_first_statement() {
    assert_eq!(
        pg("\n‸\n\nselect 1;\nselect 2;").as_deref(),
        Some("select 1")
    );
}

#[test]
fn comments_around_statements() {
    let text = "select 1; -- about 1‸\n\n-- about 2\nselect 2;";
    assert_eq!(pg(text).as_deref(), Some("select 1"));
    let text = "select 1; -- about 1\n\n-- ab‸out 2\nselect 2;";
    assert_eq!(pg(text).as_deref(), Some("-- about 2\nselect 2"));
}

#[test]
fn nothing_to_run() {
    assert_eq!(pg("‸"), None);
    assert_eq!(pg("  \n‸ "), None);
    assert_eq!(pg("-- only a comment‸\n/* and another */;"), None);
}

#[test]
fn cursor_past_the_end_picks_the_last_statement() {
    let text = "select 1;\nselect 2;";
    let chosen = statement_at(text, text.len() + 10, DbKind::Postgres).unwrap();
    assert_eq!(chosen.text(text), "select 2");
}

#[test]
fn mysql_delimiter_lines_are_gaps() {
    let marked = "DELIMITER //\nselect 1//\nDELIM‸ITER ;\nselect 2;";
    assert_eq!(chosen(marked, DbKind::MySql).as_deref(), Some("select 1"));
}

#[test]
fn crlf_and_byte_order_mark() {
    let text = "\u{feff}select 1;\r\n-- next\r\nselect 2;\r\n";
    let texts: Vec<_> = split(text, DbKind::Postgres)
        .iter()
        .map(|statement| statement.text(text))
        .collect();
    assert_eq!(texts, ["select 1", "-- next\r\nselect 2"]);
}

fn ms(marked: &str) -> Option<String> {
    chosen(marked, DbKind::SqlServer)
}

#[test]
fn sqlserver_go_lines() {
    assert_eq!(ms("select 1\nGO‸\nselect 2").as_deref(), Some("select 1"));
    assert_eq!(ms("select 1\nG‸O\nselect 2").as_deref(), Some("select 1"));
    assert_eq!(ms("select 1\nGO\n‸select 2").as_deref(), Some("select 2"));
    assert_eq!(ms("select 1\nGO\n‸\nselect 2").as_deref(), Some("select 1"));
    assert_eq!(
        ms("create proc p as\nbegin\n  select 1;\n  sel‸ect 2;\nend\nGO\nselect 3").as_deref(),
        Some("create proc p as\nbegin\n  select 1;\n  select 2;\nend")
    );
    assert_eq!(
        ms("select 1\nselect 2‸\nGO").as_deref(),
        Some("select 1\nselect 2")
    );
}
