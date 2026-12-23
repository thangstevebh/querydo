//! What a driver gives a copy of tables.

use qd_core::{ColumnInfo, Result, Row};
use qd_sql::{InsertTarget, ValueInserts};

use crate::Session;

/// The statements that make a table again in another schema, apart by when a copy runs them.
/// Each runs alone, and names the new schema where the dialect needs it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableScript {
    /// The columns of the new table. One the copy writes although the source computes it, as the
    /// period of a SQL Server temporal table, is a plain column here.
    pub columns: Vec<ColumnInfo>,
    /// For the session that runs the rest of the script.
    pub settings: Vec<String>,
    /// Types and sequences that other tables may use too, in the order they need each other.
    pub shared: Vec<SharedObject>,
    /// `CREATE TABLE` without foreign keys, and whatever belongs to the table alone.
    pub table: Vec<String>,
    /// Faster after the rows than before them, or refused before them.
    pub after_rows: Vec<AfterRows>,
    /// Once the table each points at has its rows.
    pub foreign_keys: Vec<KeyScript>,
    /// Names of indexes no statement is written for, each with the reason.
    pub missing: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedObject {
    /// Returns a row when the schema has something of this name already.
    pub exists: String,
    pub create: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AfterRows {
    pub kind: AfterRowsKind,
    pub name: String,
    pub sql: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterRowsKind {
    Index,
    /// A check the source holds only new rows to.
    Check,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyScript {
    pub name: String,
    /// The table it points at, in the new place when the source has it in the same schema.
    pub namespace: String,
    pub relation: String,
    pub sql: Vec<String>,
}

/// What a copy asks about a table before it starts ([`Introspector::table_facts`]).
///
/// [`Introspector::table_facts`]: crate::Introspector::table_facts
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableFacts {
    /// By name. Empty where the keys stay inside `CREATE TABLE` (SQLite).
    pub foreign_keys: Vec<KeyTarget>,
    /// What [`create_table`](crate::Introspector::create_table) leaves out of it.
    pub loses: Option<Loses>,
    /// Why the table cannot be made again elsewhere, as the end of `cannot be created: …`.
    pub refused: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyTarget {
    pub name: String,
    pub namespace: String,
    pub relation: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loses {
    /// The new table is one table with the rows of every partition.
    Partitions,
    /// SQL Server: the new table keeps no old versions of its rows.
    Versions,
}

/// [`Session::write_rows`] by the multi-row `INSERT`s of [`ValueInserts`], one after another.
pub async fn write_values<S: Session + ?Sized>(
    session: &mut S,
    target: &InsertTarget,
    types: &[String],
    rows: &[Row],
) -> Result<()> {
    let kind = session.kind();
    for insert in ValueInserts::new(target, types, rows, kind) {
        session.execute(&insert.sql).await?.close().await?;
    }
    Ok(())
}
