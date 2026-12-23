use qd_core::DbKind;

use crate::edit::{quoted, value_literal};

/// Rows one `INSERT` of [`insert_statements`] takes at most: SQL Server allows 1,000 rows in one
/// `VALUES`.
pub const INSERT_ROWS: usize = 1_000;

/// Values (rows times columns) one SQL Server `INSERT` of [`insert_statements`] holds at most. Past
/// this SQL Server takes 3 to 5 times longer per row.
pub const SQLSERVER_INSERT_VALUES: usize = 1_000;

/// Text one `INSERT` of [`insert_statements`] grows to before the next row starts another,
/// well under MariaDB's default `max_allowed_packet` of 16 MiB. A single row longer than this
/// still goes, alone.
pub const INSERT_BYTES: usize = 4 << 20;

/// The table and columns an import writes to; each row has one cell per column, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertTarget {
    pub schema: Option<String>,
    pub table: String,
    pub columns: Vec<String>,
}

/// One statement of [`insert_statements`] and the rows it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Insert {
    pub sql: String,
    pub rows: usize,
}

/// Multi-row `INSERT`s for `rows` in order, at most [`rows_per_insert`] rows and about
/// [`INSERT_BYTES`] each. Every cell is a [`value_literal`] the server converts to its column's
/// type; `None` is `NULL`. Names are always quoted. No trailing `;`. A row with fewer or more
/// cells than `target.columns` gives a statement the server refuses.
pub fn insert_statements(
    target: &InsertTarget,
    rows: &[Vec<Option<String>>],
    kind: DbKind,
) -> Vec<Insert> {
    let head = insert_head(target, kind);
    let most = rows_per_insert(kind, target.columns.len());
    let mut out = Vec::new();
    let mut current: Option<Insert> = None;
    for row in rows {
        let values = row_values(row, kind);
        if let Some(insert) = current.take_if(|insert| {
            insert.rows == most || insert.sql.len() + values.len() + 2 > INSERT_BYTES
        }) {
            out.push(insert);
        }
        match &mut current {
            Some(insert) => {
                insert.sql.push_str(",\n");
                insert.sql.push_str(&values);
                insert.rows += 1;
            }
            None => {
                let mut sql = String::with_capacity(head.len() + values.len() * rows.len());
                sql.push_str(&head);
                sql.push_str(&values);
                current = Some(Insert { sql, rows: 1 });
            }
        }
    }
    out.extend(current);
    out
}

/// Rows one `INSERT` of [`insert_statements`] takes at most for a table of `columns` columns:
/// [`INSERT_ROWS`], and on SQL Server no more than [`SQLSERVER_INSERT_VALUES`] values.
pub fn rows_per_insert(kind: DbKind, columns: usize) -> usize {
    match kind {
        DbKind::SqlServer => (SQLSERVER_INSERT_VALUES / columns.max(1)).clamp(1, INSERT_ROWS),
        _ => INSERT_ROWS,
    }
}

pub(crate) fn insert_head(target: &InsertTarget, kind: DbKind) -> String {
    let table = match &target.schema {
        Some(schema) => format!("{}.{}", quoted(schema, kind), quoted(&target.table, kind)),
        None => quoted(&target.table, kind),
    };
    let columns: Vec<String> = target
        .columns
        .iter()
        .map(|column| quoted(column, kind))
        .collect();
    format!("insert into {table} ({})\nvalues ", columns.join(", "))
}

fn row_values(row: &[Option<String>], kind: DbKind) -> String {
    let mut out = String::from("(");
    for (index, cell) in row.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        match cell {
            Some(text) => out.push_str(&value_literal(text, kind)),
            None => out.push_str("NULL"),
        }
    }
    out.push(')');
    out
}
