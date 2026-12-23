//! A table exported as `INSERT`s, the file run into an empty copy of the table, and every cell of
//! the copy read back.

use std::num::NonZeroUsize;

use qd_core::{Column, DbKind, Row, Value, value_text};
use qd_engine::{Metadata, OnError, RunState, SessionHandle};
use qd_export::{InsertOptions, InsertSink};

use super::Suite;
use super::literals::{exec, open, read, real_table, same};
use crate::common::Shared;

pub struct Tables {
    /// Before the tables are made, and after a failed test left its own.
    pub before: &'static [&'static str],
    /// `create table {t} (id …)`; once for the source, once for its copy.
    pub create: &'static str,
    /// The rows of the source: `insert into {t} …`.
    pub fill: &'static [&'static str],
    pub after: &'static [&'static str],
}

/// The namespace the test tables are in.
fn namespace(kind: DbKind) -> &'static str {
    match kind {
        DbKind::Postgres => "public",
        DbKind::MySql => "qd_test",
        DbKind::Sqlite => "main",
        DbKind::SqlServer => "dbo",
    }
}

/// The file of the rows of the table `from`, for the table `to`.
pub async fn dump(
    session: &SessionHandle,
    metadata: &Metadata,
    from: &str,
    to: &str,
    rows: Option<usize>,
) -> String {
    let kind = session.kind();
    let namespace = namespace(kind);
    metadata.invalidate();
    let found = metadata.columns(namespace, &[from]).await.unwrap();
    let options = InsertOptions {
        table_columns: Some(found[from].to_vec()),
        rows: rows.and_then(NonZeroUsize::new),
        heading: Some(format!("{from}, every type")),
        ..InsertOptions::new(kind, Some(namespace.to_owned()), to.to_owned())
    };
    let out = Shared::default();
    let sink = InsertSink::new(out.clone(), options);
    let sql = format!("select * from {} order by id", quoted(from, kind));
    session.export(&sql, Box::new(sink)).await.expect(&sql);
    out.text()
}

/// Runs a file, statement by statement.
pub async fn load(session: &SessionHandle, file: &str) {
    let mut script = session.script(file, OnError::Stop);
    while let Some(run) = script.next().await {
        let mut run = run.unwrap_or_else(|error| panic!("{error}\n{}", start(file)));
        run.load_all();
        let status = run.finished().await;
        assert_eq!(
            status.state,
            RunState::Done,
            "statement {} of\n{}",
            script.started(),
            start(file)
        );
    }
}

fn start(file: &str) -> &str {
    let end = file.floor_char_boundary(20_000);
    &file[..end]
}

fn assert_same(what: &str, a: &(Vec<Column>, Vec<Row>), b: &(Vec<Column>, Vec<Row>)) {
    let ((columns, rows), (_, copied)) = (a, b);
    assert_eq!(rows.len(), copied.len(), "{what}: rows");
    let mut differ = Vec::new();
    for (row, copy) in rows.iter().zip(copied) {
        for (column, (old, new)) in columns.iter().zip(row.iter().zip(copy)) {
            if !same(old, new) {
                differ.push(format!(
                    "{} of id {:?}: {old:?} came back as {new:?}",
                    column.name, row[0]
                ));
            }
        }
    }
    assert!(differ.is_empty(), "{what}: {differ:#?}");
}

/// Exports and loads `create`'s table, as many rows in a statement as the server takes, then one.
async fn round_trip(
    session: &SessionHandle,
    metadata: &Metadata,
    name: &str,
    create: &str,
    fill: &[String],
) {
    let copy = format!("{name}_copy");
    for table in [name, &copy] {
        exec(session, &format!("drop table if exists {table}")).await;
    }
    exec(session, &create.replace("{t}", name)).await;
    for sql in fill {
        exec(session, &sql.replace("{t}", name)).await;
    }
    let source = read(session, name).await;
    assert!(!source.1.is_empty(), "{name} has rows");
    for rows in [None, Some(1)] {
        exec(session, &create.replace("{t}", &copy)).await;
        let file = dump(session, metadata, name, &copy, rows).await;
        load(session, &file).await;
        let what = format!("{:?} {name}, rows {rows:?}", session.kind());
        assert_same(&what, &source, &read(session, &copy).await);
        exec(session, &format!("drop table {copy}")).await;
    }
    exec(session, &format!("drop table {name}")).await;
}

/// The table of a type suite.
pub async fn check_suite(url: &str, suite: &Suite) {
    let (session, metadata) = open(url).await;
    let statements: Vec<String> = suite
        .setup
        .iter()
        .map(|sql| real_table(sql, "{t}"))
        .collect();
    let at = statements
        .iter()
        .position(|sql| sql.starts_with("create table"))
        .unwrap();
    for sql in &statements[..at] {
        exec(&session, sql).await;
    }
    round_trip(
        &session,
        &metadata,
        "qd_dump_types",
        &statements[at],
        &statements[at + 1..],
    )
    .await;
    session.close().await.unwrap();
    metadata.close().await.unwrap();
}

pub async fn check_tables(url: &str, name: &str, tables: &Tables) {
    let (session, metadata) = open(url).await;
    for sql in tables.before {
        exec(&session, sql).await;
    }
    let fill: Vec<String> = tables.fill.iter().map(|&sql| sql.to_owned()).collect();
    round_trip(&session, &metadata, name, tables.create, &fill).await;
    for sql in tables.after {
        exec(&session, sql).await;
    }
    session.close().await.unwrap();
    metadata.close().await.unwrap();
}

fn quoted(name: &str, kind: DbKind) -> String {
    match kind {
        DbKind::Postgres | DbKind::Sqlite => format!("\"{}\"", name.replace('"', "\"\"")),
        DbKind::MySql => format!("`{}`", name.replace('`', "``")),
        DbKind::SqlServer => format!("[{}]", name.replace(']', "]]")),
    }
}

/// A table whose columns the database fills: the copy has the same rows, and the next row of it
/// gets the next number.
pub struct Filled {
    /// `create table {t} (id …, n int, …)`.
    pub create: &'static str,
    /// Rows of `{t}`, with numbers the database would not hand out next.
    pub fill: &'static [&'static str],
    /// The columns the database computes, which the copy fills itself: not in the file.
    pub computed: &'static [&'static str],
    /// The columns not compared, as each table has its own.
    pub own: &'static [&'static str],
    /// `id` of a row inserted into the copy without one.
    pub next: &'static str,
}

pub async fn check_filled(url: &str, name: &str, filled: &Filled, rows: Option<usize>) -> String {
    let (session, metadata) = open(url).await;
    let kind = session.kind();
    let copy = format!("{name}_copy");
    for table in [name, &copy] {
        let quoted = quoted(table, kind);
        exec(&session, &format!("drop table if exists {quoted}")).await;
        exec(&session, &filled.create.replace("{t}", &quoted)).await;
    }
    let (from, to) = (quoted(name, kind), quoted(&copy, kind));
    for sql in filled.fill {
        exec(&session, &sql.replace("{t}", &from)).await;
    }
    let file = dump(&session, &metadata, name, &copy, rows).await;
    for column in filled.computed {
        let column = quoted(column, kind);
        assert!(!file.contains(&column), "{column} in\n{file}");
    }
    load(&session, &file).await;

    let blank = |(columns, mut rows): (Vec<Column>, Vec<Row>)| {
        for (index, column) in columns.iter().enumerate() {
            if filled.own.contains(&column.name.as_str()) {
                rows.iter_mut().for_each(|row| row[index] = Value::Null);
            }
        }
        (columns, rows)
    };
    let source = blank(read(&session, &from).await);
    let what = format!("{kind:?} {name}, rows {rows:?}\n{file}");
    assert_same(&what, &source, &blank(read(&session, &to).await));

    exec(&session, &format!("insert into {to} (n) values (-1)")).await;
    let next = read(&session, &format!("{to} where n = -1")).await.1;
    let mut scratch = String::new();
    assert_eq!(value_text(&next[0][0], &mut scratch), filled.next, "{what}");
    for table in [&from, &to] {
        exec(&session, &format!("drop table {table}")).await;
    }
    session.close().await.unwrap();
    metadata.close().await.unwrap();
    file
}
