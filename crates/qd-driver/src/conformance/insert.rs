//! `Session::insert_rows`: text and `NULL` arrive as sent, a refused row leaves the table as it
//! was, and the session goes on.

use qd_core::{Error, Value};

use super::{Target, connect, read_all};
use crate::InsertTarget;

/// A table only this session sees, with an integer column `n` and a text column `t` of at
/// least 2,000 characters.
pub struct Inserts {
    pub setup: Vec<String>,
    pub target: InsertTarget,
    /// `n` and `t` of every row, ordered by `n`.
    pub select: String,
}

impl Inserts {
    /// A temporary table `qd_insert`, as PostgreSQL, MySQL, MariaDB and SQLite write it.
    pub fn temporary() -> Self {
        Self {
            setup: vec!["create temporary table qd_insert (n int, t varchar(2000))".to_owned()],
            target: InsertTarget {
                schema: None,
                table: "qd_insert".to_owned(),
                columns: vec!["n".to_owned(), "t".to_owned()],
            },
            select: "select n, t from qd_insert order by n".to_owned(),
        }
    }
}

fn rows(cells: &[(&str, Option<&str>)]) -> Vec<Vec<Option<String>>> {
    cells
        .iter()
        .map(|(n, t)| vec![Some((*n).to_owned()), t.map(str::to_owned)])
        .collect()
}

pub async fn insert_rows_keeps_text_and_nulls(target: &dyn Target) {
    let Some(inserts) = target.inserts() else {
        return;
    };
    let mut session = connect(target).await;
    for sql in &inserts.setup {
        read_all(session.as_mut(), sql).await;
    }
    let long = "x".repeat(1_500);
    let sent = rows(&[
        ("1", Some("plain")),
        ("2", Some("")),
        ("3", None),
        ("4", Some("it's \\ \"q\" \t 😀 ẁ\nnext\r\nend")),
        ("5", Some("a,b;c|d")),
        ("6", Some("\\.")),
        ("7", Some("NULL")),
        ("8", Some(&long)),
        ("9", Some(" ")),
    ]);
    let inserted = session
        .insert_rows(&inserts.target, &[])
        .await
        .expect("no rows");
    assert_eq!(inserted, 0);
    let inserted = session
        .insert_rows(&inserts.target, &sent)
        .await
        .unwrap_or_else(|error| panic!("insert_rows: {error:?}"));
    assert_eq!(inserted, 9);
    let back = read_all(session.as_mut(), &inserts.select).await;
    let texts: Vec<Option<String>> = back
        .iter()
        .map(|row| match &row[1] {
            Value::Null => None,
            Value::Text(text) => Some(text.clone()),
            other => panic!("expected text, got {other:?}"),
        })
        .collect();
    let expected: Vec<Option<String>> = sent.iter().map(|row| row[1].clone()).collect();
    assert_eq!(texts, expected);

    // One statement or one COPY: a refused row leaves none of its batch. Line breaks in the
    // cells before it must not move the row a driver names.
    let bad = rows(&[
        ("10", Some("a\r\nb\rc")),
        ("11", Some("d\ne\r\nf")),
        ("abc", Some("b")),
        ("12", Some("c")),
    ]);
    let error = session
        .insert_rows(&inserts.target, &bad)
        .await
        .expect_err("abc is not an integer");
    assert!(
        matches!(error.error, Error::Database(_)),
        "{:?}",
        error.error
    );
    if let Some(row) = error.row {
        assert_eq!(row, 2, "the row the server named");
    }
    if let Some(column) = &error.column {
        assert_eq!(column, "n");
    }
    assert_eq!(read_all(session.as_mut(), &inserts.select).await.len(), 9);
    let alone = rows(&[("abc", Some("b"))]);
    let error = session
        .insert_rows(&inserts.target, &alone)
        .await
        .expect_err("abc is not an integer");
    assert_eq!(error.row, Some(0), "a single row is that row");

    let many: Vec<Vec<Option<String>>> = (100..1_101)
        .map(|n| vec![Some(n.to_string()), Some(format!("row {n}"))])
        .collect();
    let inserted = session
        .insert_rows(&inserts.target, &many)
        .await
        .unwrap_or_else(|error| panic!("insert_rows: {error:?}"));
    assert_eq!(inserted, 1_001);
    assert_eq!(
        read_all(session.as_mut(), &inserts.select).await.len(),
        9 + 1_001
    );
    session.close().await.expect("close");
}
