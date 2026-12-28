//! Editing cells of a result: whether a result can be edited, and the plan of `UPDATE`s that saves
//! the edited cells.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::time::Duration;

use qd_core::{Column, ColumnInfo, DbError, DbKind, Error, RelationKind, Row, Value, value_text};
use qd_sql::{
    CellChange, CellValue, Dialect, FalseOrigin, KeyValue, NewRowKey, RowEdit, Savepoint,
    cell_value, new_value, same_name,
};

use crate::language;
use crate::transaction::TransactionState;

/// What [`Metadata::editable`](crate::Metadata::editable) found for a result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Editable {
    Yes(EditTarget),
    No(NotEditable),
}

/// The table behind an editable result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditTarget {
    pub namespace: String,
    pub table: String,
    /// One per result column, in order.
    pub columns: Vec<ColumnEdit>,
    /// The primary key columns, in the table's column order.
    pub key: Vec<KeyColumn>,
    /// One per result column: how a new row fills it.
    pub insert: Vec<InsertColumn>,
    /// The table's columns a new row must give a value: `NOT NULL`, without a default, not filled
    /// by the server; shown in the result or not. A `BEFORE` trigger may fill one, so the server
    /// decides.
    pub required: Vec<String>,
    /// One per key column: its type as the table defines it. SQL Server keeps a new row's key in a
    /// table variable of these types.
    pub key_types: Vec<KeyType>,
}

/// How a new row fills one result column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InsertColumn {
    /// Takes the text typed; left empty, the server's default.
    Value { column: String },
    /// The server numbers it when left empty: identity, serial, auto-increment, rowid. With
    /// `typed` the server keeps a value typed instead; PostgreSQL `generated always` and SQL
    /// Server `identity` refuse one.
    Auto { column: String, typed: bool },
    /// The server computes it, or stamps it (SQL Server `rowversion`): no value goes in.
    Generated { column: String },
    /// No value goes in, for the reason the column is read-only; `column` is read back after
    /// the `INSERT` when the result column shows one.
    ReadOnly {
        column: Option<String>,
        reason: ReadOnlyColumn,
    },
}

impl InsertColumn {
    /// The table column the result column shows.
    pub fn column(&self) -> Option<&str> {
        match self {
            Self::Value { column } | Self::Auto { column, .. } | Self::Generated { column } => {
                Some(column)
            }
            Self::ReadOnly { column, .. } => column.as_deref(),
        }
    }

    /// A value typed into a new row goes into its `INSERT`.
    pub fn takes_value(&self) -> bool {
        matches!(self, Self::Value { .. } | Self::Auto { typed: true, .. })
    }
}

/// A key column's type as a definition writes it (`nvarchar(40)`), and its collation when the
/// server names one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyType {
    pub type_name: String,
    pub collation: Option<String>,
}

/// A primary key column: the result column that shows it, and its name in the table. A binary
/// key column is read-only, yet `WHERE` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyColumn {
    pub index: usize,
    pub column: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColumnEdit {
    /// The table column the result column shows.
    Editable {
        column: String,
    },
    ReadOnly(ReadOnlyColumn),
}

/// Why one column of an editable result is read-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadOnlyColumn {
    /// An expression: no table column behind it.
    Computed,
    /// `bytea`, `blob`, `binary`, `varbinary`, `bit`, geometry: not edited.
    Binary,
    /// A table column the result shows again; the first one is edited.
    Repeated,
    /// SQL Server's `sql_variant`: each value keeps a type of its own, which typed text can't
    /// carry.
    MixedTypes,
}

impl ReadOnlyColumn {
    /// The footer's text for column `name`.
    pub fn message(self, name: &str) -> String {
        match self {
            Self::Computed => format!("{name} is computed, so it can't be edited."),
            Self::Binary => format!("{name} is binary, so it can't be edited."),
            Self::Repeated => format!("{name} is shown twice; edit it in its first column."),
            Self::MixedTypes => {
                format!("{name} holds values of more than one type, so it can't be edited.")
            }
        }
    }
}

/// Why a result can't be edited; the footer shows "Read-only: " and this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotEditable {
    ReadOnlyConnection,
    NotASelect,
    /// `operator` is `UNION`, `INTERSECT` or `EXCEPT`, as the statement spells the first one.
    SetOperation {
        operator: String,
    },
    /// MariaDB reports a column of a CTE or of a derived table as a column of a table with the
    /// CTE's name or the alias, so a real table of that name would be written.
    MariaDbDerived {
        cte: bool,
    },
    NoTableColumn,
    SeveralTables {
        count: usize,
    },
    NotATable {
        table: String,
        kind: RelationKind,
    },
    /// SQLite reports the table under a view as the source; the statement names the view.
    NotNamed {
        table: String,
    },
    NoPrimaryKey {
        table: String,
    },
    MissingKey {
        table: String,
        columns: Vec<String>,
    },
    /// A temporary table, an attached database, a table created in a transaction not yet
    /// committed: the metadata connection does not see it.
    TableNotFound {
        table: String,
    },
    /// SQL Server could not describe the statement on the metadata connection, for the same
    /// reasons; `message` is the server's.
    Untraced {
        message: String,
    },
}

impl fmt::Display for NotEditable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadOnlyConnection => f.write_str("read-only connection"),
            Self::NotASelect => f.write_str("not a SELECT"),
            Self::SetOperation { operator } => write!(f, "{operator} result"),
            Self::MariaDbDerived { cte: true } => {
                f.write_str("MariaDB can't tell where columns of a CTE come from")
            }
            Self::MariaDbDerived { cte: false } => {
                f.write_str("MariaDB can't tell where columns of a subquery come from")
            }
            Self::NoTableColumn => f.write_str("no column comes from a table"),
            Self::SeveralTables { count } => write!(f, "columns come from {count} tables"),
            Self::NotATable { table, kind } => {
                let what = match kind {
                    RelationKind::Table => "a table",
                    RelationKind::View => "a view",
                    RelationKind::MaterializedView => "a materialized view",
                    RelationKind::ForeignTable => "a foreign table",
                };
                write!(f, "{table} is {what}")
            }
            Self::NotNamed { table } => {
                write!(
                    f,
                    "columns come from {table}, which the statement does not name"
                )
            }
            Self::NoPrimaryKey { table } => write!(f, "{table} has no primary key"),
            Self::MissingKey { table, columns } => {
                let columns = columns.join(", ");
                write!(f, "add {columns}, the primary key of {table}")
            }
            Self::TableNotFound { table } => write!(f, "can't find {table} in the schema"),
            Self::Untraced { message } => {
                write!(
                    f,
                    "the server can't tell where the columns come from: {message}"
                )
            }
        }
    }
}

/// Why the statement alone makes its result read-only.
pub(crate) fn statement_reason(statement: &str, dialect: Dialect) -> Option<NotEditable> {
    let shape = language::select_shape(statement, dialect.kind());
    if !shape.select {
        return Some(NotEditable::NotASelect);
    }
    let reason = match qd_sql::false_origin(&shape, statement, dialect)? {
        FalseOrigin::SetOperation { operator } => NotEditable::SetOperation { operator },
        FalseOrigin::Cte => NotEditable::MariaDbDerived { cte: true },
        FalseOrigin::DerivedTable => NotEditable::MariaDbDerived { cte: false },
    };
    Some(reason)
}

/// Where a result column comes from, once the metadata connection named it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Source {
    Expression,
    /// PostgreSQL: a table the metadata connection does not see, such as one created in a
    /// transaction not yet committed.
    Unseen {
        oid: u32,
    },
    Table {
        namespace: String,
        relation: String,
        column: String,
        /// PostgreSQL names the kind with the column; the others look it up.
        kind: Option<RelationKind>,
    },
}

/// The one table behind the result: its namespace, name and kind when known.
pub(crate) fn one_table(
    sources: &[Source],
) -> Result<(String, String, Option<RelationKind>), NotEditable> {
    let mut tables: Vec<&Source> = Vec::new();
    for source in sources {
        let seen = tables.iter().any(|table| match (table, source) {
            (Source::Unseen { oid: a }, Source::Unseen { oid: b }) => a == b,
            (
                Source::Table {
                    namespace: a,
                    relation: r,
                    ..
                },
                Source::Table {
                    namespace: b,
                    relation: s,
                    ..
                },
            ) => a == b && r == s,
            _ => false,
        });
        if !seen && *source != Source::Expression {
            tables.push(source);
        }
    }
    match tables.as_slice() {
        [] => Err(NotEditable::NoTableColumn),
        [Source::Unseen { oid }] => Err(NotEditable::TableNotFound {
            table: format!("table OID {oid}"),
        }),
        [
            Source::Table {
                namespace,
                relation,
                kind,
                ..
            },
        ] => Ok((namespace.clone(), relation.clone(), *kind)),
        tables => Err(NotEditable::SeveralTables {
            count: tables.len(),
        }),
    }
}

/// The statement names the table after `FROM` or `JOIN`. Through a view, SQLite and SQL Server
/// report the table under it.
pub(crate) fn names_table(statement: &str, namespace: &str, table: &str, kind: DbKind) -> bool {
    language::select_shape(statement, kind)
        .relations
        .iter()
        .any(|relation| {
            same_name(&relation.name, table, kind)
                && relation
                    .namespace
                    .as_deref()
                    .is_none_or(|name| same_name(name, namespace, kind))
        })
}

/// The result is from one table, a table: the key and each column decide the rest.
pub(crate) fn target(
    namespace: String,
    table: String,
    columns: &[Column],
    sources: &[Source],
    table_columns: &[ColumnInfo],
    kind: DbKind,
) -> Editable {
    let origin = |index: usize| match sources.get(index) {
        Some(Source::Table { column, .. }) => Some(column.as_str()),
        _ => None,
    };
    let primary: Vec<&ColumnInfo> = table_columns.iter().filter(|c| c.primary_key).collect();
    if primary.is_empty() {
        return Editable::No(NotEditable::NoPrimaryKey { table });
    }
    let mut key = Vec::with_capacity(primary.len());
    let mut missing = Vec::new();
    for column in primary {
        match (0..columns.len())
            .find(|&i| origin(i).is_some_and(|o| same_name(o, &column.name, kind)))
        {
            Some(index) => key.push(KeyColumn {
                index,
                column: column.name.clone(),
            }),
            None => missing.push(column.name.clone()),
        }
    }
    if !missing.is_empty() {
        return Editable::No(NotEditable::MissingKey {
            table,
            columns: missing,
        });
    }
    let mut seen: Vec<&str> = Vec::new();
    let edits = columns
        .iter()
        .enumerate()
        .map(|(index, column)| match origin(index) {
            None => ColumnEdit::ReadOnly(ReadOnlyColumn::Computed),
            Some(_) if qd_sql::is_binary_type(&column.type_name, kind) => {
                ColumnEdit::ReadOnly(ReadOnlyColumn::Binary)
            }
            Some(_) if qd_sql::is_mixed_type(&column.type_name, kind) => {
                ColumnEdit::ReadOnly(ReadOnlyColumn::MixedTypes)
            }
            Some(name) if seen.iter().any(|s| same_name(s, name, kind)) => {
                ColumnEdit::ReadOnly(ReadOnlyColumn::Repeated)
            }
            Some(name) => {
                seen.push(name);
                ColumnEdit::Editable {
                    column: name.to_owned(),
                }
            }
        })
        .collect::<Vec<_>>();
    let info = |name: &str| {
        table_columns
            .iter()
            .find(|c| same_name(&c.name, name, kind))
    };
    let insert = edits
        .iter()
        .enumerate()
        .map(|(index, edit)| insert_column(edit, origin(index), origin(index).and_then(info), kind))
        .collect();
    let required = table_columns
        .iter()
        .filter(|c| !c.nullable && c.default.is_none() && c.auto.is_none() && !c.is_computed(kind))
        .map(|c| c.name.clone())
        .collect();
    let key_types = key
        .iter()
        .map(|key| {
            let found = info(&key.column);
            KeyType {
                type_name: found.map_or_else(
                    || columns[key.index].type_name.clone(),
                    |c| c.type_name.clone(),
                ),
                collation: found.and_then(|c| c.collation.clone()),
            }
        })
        .collect();
    Editable::Yes(EditTarget {
        namespace,
        table,
        columns: edits,
        key,
        insert,
        required,
        key_types,
    })
}

/// What the table says of the column decides, then why the column is read-only.
fn insert_column(
    edit: &ColumnEdit,
    origin: Option<&str>,
    info: Option<&ColumnInfo>,
    kind: DbKind,
) -> InsertColumn {
    let Some(name) = origin else {
        return InsertColumn::ReadOnly {
            column: None,
            reason: ReadOnlyColumn::Computed,
        };
    };
    let column = name.to_owned();
    if let ColumnEdit::ReadOnly(reason @ ReadOnlyColumn::Repeated) = edit {
        return InsertColumn::ReadOnly {
            column: Some(column),
            reason: *reason,
        };
    }
    if let Some(info) = info {
        if info.is_computed(kind) {
            return InsertColumn::Generated { column };
        }
        if let Some(auto) = info.auto {
            return InsertColumn::Auto {
                column,
                typed: auto.takes_value(kind),
            };
        }
    }
    match edit {
        ColumnEdit::ReadOnly(reason) => InsertColumn::ReadOnly {
            column: Some(column),
            reason: *reason,
        },
        ColumnEdit::Editable { .. } => InsertColumn::Value { column },
    }
}

/// Rows one save deletes at most: 20 `DELETE`s. More is a `DELETE` statement in the editor.
pub const MOST_DELETED: usize = 10_000;

/// Edited cells, new rows and rows to delete of an editable result, for
/// [`SessionHandle::prepare_save`](crate::SessionHandle::prepare_save).
#[derive(Debug, Clone, PartialEq)]
pub struct Edits {
    pub target: EditTarget,
    /// The result's columns, as the run reported them.
    pub columns: Vec<Column>,
    pub rows: Vec<EditedRow>,
    /// New rows, in the order the grid numbers them: *New row 1* first.
    pub inserted: Vec<NewRow>,
    /// Rows to delete. A row also in `rows` is only deleted.
    pub deleted: Vec<DeletedRow>,
    /// The WHERE text of a table tab: each new row read back says whether it matches.
    pub filter: Option<String>,
}

/// A row to add: a result column and its text; `None` sets NULL. A column left out takes the
/// server's default.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NewRow {
    pub cells: Vec<(usize, Option<String>)>,
}

/// A row to delete, as it was loaded: read again before the `DELETE`, and nothing is saved when it
/// changed.
#[derive(Debug, Clone, PartialEq)]
pub struct DeletedRow {
    /// From 0, in the result.
    pub row: usize,
    /// One value per result column.
    pub values: Row,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EditedRow {
    /// From 0, in the result.
    pub row: usize,
    /// The row as it was loaded: one value per result column.
    pub values: Row,
    /// A result column and its new text; `None` sets NULL.
    pub cells: Vec<(usize, Option<String>)>,
}

/// How the plan opens and ends its transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Start {
    /// No transaction is open: `BEGIN`, then `COMMIT` unless the tab commits by hand
    /// ([`SavePlan::opening`] has the words of each dialect).
    Begin { commit: bool },
    /// Inside the user's transaction: `SAVEPOINT qd_edit`, then `RELEASE SAVEPOINT qd_edit`.
    Savepoint,
}

impl Start {
    /// Inside an open transaction a savepoint; else a transaction of its own, committed unless the
    /// tab commits by hand.
    pub(crate) fn for_state(state: &TransactionState) -> Self {
        if state.is_open() {
            Self::Savepoint
        } else {
            Self::Begin {
                commit: !state.manual_commit,
            }
        }
    }
}

/// The statements that save edited cells, new rows and deleted rows, exactly as they run; only
/// [`SessionHandle::save`](crate::SessionHandle::save) runs them. The `SELECT`s that read rows
/// again run too and are not shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavePlan {
    pub(crate) kind: DbKind,
    /// The session's `exact_floats`: how a `FLOAT` read back compares.
    pub(crate) exact_floats: bool,
    pub(crate) table: String,
    /// The table without its namespace, for the messages.
    pub(crate) name: String,
    pub(crate) start: Start,
    /// Of a save inside the user's transaction.
    pub(crate) savepoint: Savepoint,
    pub(crate) deleting: Option<Box<Deleting>>,
    pub(crate) rows: Vec<PlannedRow>,
    pub(crate) inserting: Option<Box<Inserting>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlannedRow {
    pub(crate) row: usize,
    /// `id 10481`, for the messages.
    pub(crate) key: String,
    pub(crate) update: String,
    /// Reads the edited cells back by the key the row has after the `UPDATE`.
    pub(crate) reread: String,
    /// The result columns edited, in the order the statements return them.
    pub(crate) columns: Vec<usize>,
}

/// The rows to delete: read again by key and compared, then deleted in groups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Deleting {
    pub(crate) table: qd_sql::EditTable,
    /// The result columns compared, in the order the reads return them.
    pub(crate) compared: Vec<usize>,
    /// The result's type of each column of `compared`.
    pub(crate) types: Vec<String>,
    /// Where each key column is among `compared`.
    pub(crate) key_at: Vec<usize>,
    pub(crate) rows: Vec<DeletingRow>,
    pub(crate) groups: Vec<DeleteGroup>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeletingRow {
    pub(crate) row: usize,
    pub(crate) key: String,
    pub(crate) key_values: Vec<KeyValue>,
    /// The loaded values of `compared`.
    pub(crate) values: Vec<CellValue>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeleteGroup {
    pub(crate) delete: String,
    /// Reads the group's rows by key, `compared` in order.
    pub(crate) read: String,
    /// In [`Deleting::rows`].
    pub(crate) rows: std::ops::Range<usize>,
}

/// The new rows, and how each is read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Inserting {
    pub(crate) table: qd_sql::EditTable,
    /// The result columns read back, in the order the reads return them, and their table
    /// columns.
    pub(crate) read: Vec<(usize, String)>,
    /// One per key column: its name and type in the result.
    pub(crate) key: Vec<(String, String)>,
    /// Checked as table data checks it.
    pub(crate) filter: Option<String>,
    pub(crate) rows: Vec<PlannedInsert>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlannedInsert {
    /// What the preview shows.
    pub(crate) insert: String,
    pub(crate) key: NewKey,
}

/// How the engine finds a new row to read it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NewKey {
    /// PostgreSQL, SQLite, MariaDB: the `INSERT` returns it.
    Returning,
    /// MySQL: the key the user typed; `None` for the key column `LAST_INSERT_ID()` names.
    Typed(Vec<Option<CellValue>>),
    /// SQL Server: this batch inserts the row and reads it back; it runs in place of the
    /// `INSERT` the preview shows.
    Batch(String),
    /// MySQL, a key left to a default expression; SQLite, a `NULL` key typed: the row is saved
    /// and not read back.
    Unknown,
}

impl Deleting {
    /// A row a read returned, as the loaded rows are compared.
    pub(crate) fn cell_values(&self, values: &Row, plan: &SavePlan) -> Vec<CellValue> {
        self.types
            .iter()
            .enumerate()
            .map(|(at, type_name)| {
                cell_value(values.get(at), type_name, plan.exact_floats, plan.kind)
            })
            .collect()
    }

    /// The key part of compared values. Empty when the result doesn't show the whole key.
    pub(crate) fn key_of(&self, values: &[CellValue]) -> Vec<CellValue> {
        self.key_at.iter().map(|&at| values[at].clone()).collect()
    }
}

impl Inserting {
    /// The `SELECT` that reads a new row back by its key: one value per key column, from
    /// `RETURNING`, the text typed or `LAST_INSERT_ID()`. `None` when a part of the key is
    /// missing.
    pub(crate) fn read_statement(
        &self,
        key: Vec<Option<CellValue>>,
        kind: DbKind,
    ) -> Option<String> {
        let key = self
            .key
            .iter()
            .zip(key)
            .map(|((column, type_name), value)| {
                Some(KeyValue {
                    column: column.clone(),
                    type_name: type_name.clone(),
                    value: value.filter(|value| *value != CellValue::Null)?,
                })
            })
            .collect::<Option<Vec<KeyValue>>>()?;
        let names: Vec<String> = self.read.iter().map(|(_, name)| name.clone()).collect();
        Some(qd_sql::read_rows(
            &self.table,
            &names,
            &[key],
            self.filter.as_deref(),
            kind,
        ))
    }

    /// The row a read back returned, if any: the values of [`Inserting::read`], then whether it
    /// matches the filter.
    pub(crate) fn stored(&self, row: Option<Row>) -> InsertedRow {
        let Some(mut row) = row else {
            return InsertedRow {
                values: None,
                outside_filter: false,
            };
        };
        let outside_filter = self.filter.is_some() && {
            let flag = row.get(self.read.len()).cloned().unwrap_or(Value::Null);
            let mut scratch = String::new();
            value_text(&flag, &mut scratch) != "1"
        };
        row.truncate(self.read.len());
        InsertedRow {
            values: Some(self.read.iter().map(|(index, _)| *index).zip(row).collect()),
            outside_filter,
        }
    }

    /// The result's type of key column `at`.
    pub(crate) fn key_type(&self, at: usize) -> &str {
        self.key
            .get(at)
            .map_or("", |(_, type_name)| type_name.as_str())
    }
}

impl SavePlan {
    /// What the preview shows and Copy SQL copies: every statement with its `;`, `DELETE`s, then
    /// `UPDATE`s, then `INSERT`s. The reads are not shown.
    pub fn statements(&self) -> Vec<String> {
        let shown = |sql: &str| format!("{};", sql.to_lowercase());
        let mut out = Vec::with_capacity(self.writes() + 2);
        out.extend(self.opening().map(shown));
        let deletes = self.deleting.iter().flat_map(|d| &d.groups);
        out.extend(deletes.map(|group| format!("{};", group.delete)));
        out.extend(self.rows.iter().map(|row| format!("{};", row.update)));
        let inserts = self.inserting.iter().flat_map(|i| &i.rows);
        out.extend(inserts.map(|insert| format!("{};", insert.insert)));
        out.extend(self.closing().map(shown));
        out
    }

    /// What opens the save's transaction, or its savepoint.
    pub(crate) fn opening(&self) -> Option<&str> {
        match self.start {
            Start::Begin { commit: true } => Some(qd_sql::begin(self.kind)),
            Start::Begin { commit: false } => qd_sql::begin_by_hand(self.kind),
            Start::Savepoint => Some(&self.savepoint.set),
        }
    }

    /// What ends it once every row saved.
    pub(crate) fn closing(&self) -> Option<&str> {
        match self.start {
            Start::Begin { commit: true } => Some("COMMIT"),
            Start::Begin { commit: false } => None,
            Start::Savepoint => self.savepoint.release.as_deref(),
        }
    }

    /// What undoes it after a row did not save.
    pub(crate) fn undo(&self) -> Vec<&str> {
        match self.start {
            Start::Begin { .. } => vec!["ROLLBACK"],
            Start::Savepoint => self.savepoint.undo().collect(),
        }
    }

    /// `UPDATE` statements: one per edited row.
    pub fn updates(&self) -> usize {
        self.rows.len()
    }

    /// Rows to delete, read again before the first `DELETE`.
    pub fn deletes(&self) -> usize {
        self.deleting.as_ref().map_or(0, |d| d.rows.len())
    }

    /// `INSERT` statements: one per new row.
    pub fn inserts(&self) -> usize {
        self.inserting.as_ref().map_or(0, |i| i.rows.len())
    }

    /// Statements that write: `DELETE`s, `UPDATE`s, `INSERT`s.
    pub fn writes(&self) -> usize {
        self.deleting.as_ref().map_or(0, |d| d.groups.len()) + self.updates() + self.inserts()
    }

    /// The first statement that writes, for the read-only check.
    pub(crate) fn first_write(&self) -> Option<&str> {
        let delete = self.deleting.iter().flat_map(|d| &d.groups).next();
        let insert = self.inserting.iter().flat_map(|i| &i.rows).next();
        delete
            .map(|group| group.delete.as_str())
            .or_else(|| self.rows.first().map(|row| row.update.as_str()))
            .or_else(|| insert.map(|insert| insert.insert.as_str()))
    }

    /// `public.orders`, as the messages name it.
    pub fn table(&self) -> &str {
        &self.table
    }

    /// The save commits: no transaction was open and the tab commits on its own.
    pub fn commits(&self) -> bool {
        self.start == (Start::Begin { commit: true })
    }

    /// The save opens a transaction and leaves it open for Commit.
    pub fn leaves_open(&self) -> bool {
        self.start == (Start::Begin { commit: false })
    }

    /// The save runs inside the transaction already open.
    pub fn in_open_transaction(&self) -> bool {
        self.start == Start::Savepoint
    }
}

/// What a save stored.
#[derive(Debug, Clone, PartialEq)]
pub struct Saved {
    pub rows: Vec<SavedRow>,
    /// One per new row, in [`Edits::inserted`] order.
    pub inserted: Vec<InsertedRow>,
    /// Rows deleted: the rows marked, whatever a cascade took with them.
    pub deleted: usize,
    pub elapsed: Duration,
    /// The engine sent `COMMIT`.
    pub committed: bool,
}

/// A new row as the server stored it.
#[derive(Debug, Clone, PartialEq)]
pub struct InsertedRow {
    /// Each result column that shows a table column, with the value read back. `None` when the
    /// row could not be read back: the grid keeps the text typed.
    pub values: Option<Vec<(usize, Value)>>,
    /// The row does not match the table tab's WHERE, so it leaves the grid at the next load.
    pub outside_filter: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SavedRow {
    /// From 0, in the result.
    pub row: usize,
    /// Each edited result column with the value the server stored: after triggers, generated
    /// columns, `'01'` read as `1`. Empty when the row could not be read back.
    pub values: Vec<(usize, Value)>,
}

/// Why nothing was saved. Rows count from 1 in the messages.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum SaveError {
    #[error(
        "Can't save: rows {} and {} are the same row of {table} ({key}). Edit only one of them.",
        first + 1,
        second + 1
    )]
    SameRow {
        first: usize,
        second: usize,
        table: String,
        key: String,
    },
    #[error("{}", changed_text(*row, key, table, *matched, *deleting))]
    Changed {
        row: usize,
        key: String,
        /// `orders`, for the message.
        table: String,
        matched: u64,
        /// A row to delete, read again.
        deleting: bool,
    },
    #[error("Nothing was saved. Row {} ({key}): {}. Your edits are kept.", row + 1, server_text(error))]
    Database {
        row: usize,
        key: String,
        error: Box<DbError>,
    },
    /// The server refused a new row; it has no key yet, so its number names it.
    #[error("Nothing was saved. New row {}: {}. Your edits are kept.", new_row + 1, server_text(error))]
    NewRow { new_row: usize, error: Box<DbError> },
    /// A `DELETE` of a group refused, and the rows of the group, deleted one half at a time, did
    /// not show which row.
    #[error(
        "Nothing was saved. Deleting {} of {table}: {}. Your edits are kept.",
        rows_text(*rows as u64),
        server_text(error)
    )]
    DeleteRefused {
        rows: usize,
        table: String,
        error: Box<DbError>,
    },
    /// The server deleted more rows than marked, or left some.
    #[error(
        "Nothing was saved. Deleting {} of {table} changed {}, so querydo rolled it back. Your \
         edits are kept.",
        rows_text(*rows as u64),
        rows_text(*deleted)
    )]
    DeleteCount {
        rows: usize,
        deleted: u64,
        table: String,
    },
    #[error(
        "Can't save: {} to delete. One save deletes up to 10,000: use a DELETE statement in the \
         editor for more.",
        rows_text(*rows as u64)
    )]
    TooManyDeletes { rows: usize },
    /// The transaction opened or ended since the preview: the statements would not be the
    /// ones the user read.
    #[error(
        "Nothing was saved: the transaction changed since the preview. Review the statements again."
    )]
    Stale,
    #[error("column {} of the result can't be edited", column + 1)]
    ReadOnlyColumn { column: usize },
    /// A lost connection, a cancel, a read-only connection.
    #[error("Nothing was saved: {0}")]
    Query(Error),
}

/// The message for a row that matched none. A primary key matches more than one row only when two
/// keys read the same (MySQL and MariaDB `FLOAT`): those rows have not changed.
fn changed_text(row: usize, key: &str, table: &str, matched: u64, deleting: bool) -> String {
    let row = row + 1;
    if matched > 1 {
        format!(
            "Nothing was saved. Row {row} ({key}) matches {matched} rows of {table}, and \
             querydo can't tell them apart. Your edits are kept."
        )
    } else if deleting {
        format!(
            "Nothing was saved. Row {row} ({key}) changed since it was read, so querydo did not \
             delete it. Your edits are kept."
        )
    } else {
        format!(
            "Nothing was saved. Row {row} ({key}) changed since it was read: its UPDATE matched \
             {matched} rows. Your edits are kept."
        )
    }
}

/// `1 row`, `12,400 rows`.
fn rows_text(rows: u64) -> String {
    counted(rows, "row")
}

/// `1 document`, `12,400 documents`.
pub(crate) fn counted(count: u64, thing: &str) -> String {
    let s = if count == 1 { "" } else { "s" };
    format!("{} {thing}{s}", grouped(count))
}

/// `214,000`.
pub(crate) fn grouped(count: u64) -> String {
    let digits = count.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// `ERROR 23514: new row for relation …`: without the server's own closing period: every message
/// that uses it ends in one.
fn server_text(error: &DbError) -> String {
    let message = error.message.trim_end();
    let message = message.strip_suffix('.').unwrap_or(message);
    match &error.code {
        Some(code) => format!("ERROR {code}: {message}"),
        None => message.to_owned(),
    }
}

pub(crate) fn plan(
    edits: &Edits,
    dialect: Dialect,
    exact_floats: bool,
    start: Start,
) -> Result<SavePlan, SaveError> {
    let kind = dialect.kind();
    let target = &edits.target;
    if edits.deleted.len() > MOST_DELETED {
        return Err(SaveError::TooManyDeletes {
            rows: edits.deleted.len(),
        });
    }
    let mut keys = Keys::default();
    let deleting = deleting(edits, kind, exact_floats, &mut keys)?.map(Box::new);
    let mut rows = Vec::with_capacity(edits.rows.len());
    let deleted: HashSet<usize> = edits.deleted.iter().map(|d| d.row).collect();
    for edited in edits.rows.iter().filter(|edited| !edited.cells.is_empty()) {
        if deleted.contains(&edited.row) {
            continue;
        }
        let key_values = key_values(target, &edits.columns, &edited.values, kind, exact_floats);
        let key = key_text(target, &edits.columns, &edited.values);
        keys.add(edited.row, &key_values, &target.table, &key)?;
        let mut changes = Vec::with_capacity(edited.cells.len());
        let mut columns = Vec::with_capacity(edited.cells.len());
        for (column, new) in &edited.cells {
            let Some(ColumnEdit::Editable { column: name }) = target.columns.get(*column) else {
                return Err(SaveError::ReadOnlyColumn { column: *column });
            };
            let old = edited.values.get(*column);
            let type_name = type_name(&edits.columns, *column);
            changes.push(CellChange {
                column: name.clone(),
                type_name: type_name.to_owned(),
                old: cell_value(old, type_name, exact_floats, kind),
                new: new_value(new.as_deref(), old, type_name, kind),
            });
            columns.push(*column);
        }
        let edit = RowEdit {
            schema: Some(target.namespace.clone()),
            table: target.table.clone(),
            key: key_values,
            changes,
        };
        rows.push(PlannedRow {
            row: edited.row,
            key,
            update: qd_sql::update_statement(&edit, kind),
            reread: qd_sql::reread_statement(&edit, kind),
            columns,
        });
    }
    Ok(SavePlan {
        kind,
        exact_floats,
        table: format!("{}.{}", target.namespace, target.table),
        name: target.table.clone(),
        start,
        savepoint: qd_sql::savepoint("qd_edit", kind),
        deleting,
        rows,
        inserting: inserting(edits, dialect)?.map(Box::new),
    })
}

/// The keys of the rows a save writes: two rows of one key are refused, as the second would
/// write what the first just wrote.
#[derive(Default)]
struct Keys(HashMap<Vec<KeyValue>, usize>);

impl Keys {
    fn add(
        &mut self,
        row: usize,
        values: &[KeyValue],
        table: &str,
        key: &str,
    ) -> Result<(), SaveError> {
        if let Some(&first) = self.0.get(values) {
            return Err(SaveError::SameRow {
                first: first.min(row),
                second: first.max(row),
                table: table.to_owned(),
                key: key.to_owned(),
            });
        }
        self.0.insert(values.to_vec(), row);
        Ok(())
    }
}

fn edit_table(target: &EditTarget) -> qd_sql::EditTable {
    qd_sql::EditTable {
        schema: Some(target.namespace.clone()),
        table: target.table.clone(),
    }
}

fn key_values(
    target: &EditTarget,
    columns: &[Column],
    values: &Row,
    kind: DbKind,
    exact_floats: bool,
) -> Vec<KeyValue> {
    target
        .key
        .iter()
        .map(|key| {
            let type_name = type_name(columns, key.index);
            KeyValue {
                column: key.column.clone(),
                type_name: type_name.to_owned(),
                value: cell_value(values.get(key.index), type_name, exact_floats, kind),
            }
        })
        .collect()
}

/// The table column result column `index` shows, if any.
fn table_column(target: &EditTarget, index: usize) -> Option<&str> {
    if let Some(insert) = target.insert.get(index) {
        return insert.column();
    }
    match target.columns.get(index) {
        Some(ColumnEdit::Editable { column }) => Some(column),
        _ => target
            .key
            .iter()
            .find(|key| key.index == index)
            .map(|key| key.column.as_str()),
    }
}

/// Every result column of the table is compared; groups of [`qd_sql::DELETE_GROUP`].
fn deleting(
    edits: &Edits,
    kind: DbKind,
    exact_floats: bool,
    keys: &mut Keys,
) -> Result<Option<Deleting>, SaveError> {
    if edits.deleted.is_empty() {
        return Ok(None);
    }
    let target = &edits.target;
    let table = edit_table(target);
    let (compared, names): (Vec<usize>, Vec<String>) = (0..edits.columns.len())
        .filter_map(|index| table_column(target, index).map(|name| (index, name.to_owned())))
        .unzip();
    let types = compared
        .iter()
        .map(|&index| type_name(&edits.columns, index).to_owned())
        .collect();
    let key_at = target
        .key
        .iter()
        .map(|key| compared.iter().position(|&index| index == key.index))
        .collect::<Option<Vec<usize>>>()
        .unwrap_or_default();
    let mut rows = Vec::with_capacity(edits.deleted.len());
    for deleted in &edits.deleted {
        let key_values = key_values(target, &edits.columns, &deleted.values, kind, exact_floats);
        let key = key_text(target, &edits.columns, &deleted.values);
        keys.add(deleted.row, &key_values, &target.table, &key)?;
        let values = compared
            .iter()
            .map(|&index| {
                cell_value(
                    deleted.values.get(index),
                    type_name(&edits.columns, index),
                    exact_floats,
                    kind,
                )
            })
            .collect();
        rows.push(DeletingRow {
            row: deleted.row,
            key,
            key_values,
            values,
        });
    }
    let all: Vec<Vec<KeyValue>> = rows.iter().map(|row| row.key_values.clone()).collect();
    let groups = qd_sql::delete_rows(&table, &all, kind)
        .into_iter()
        .map(|delete| DeleteGroup {
            read: qd_sql::read_rows(&table, &names, &all[delete.rows.clone()], None, kind),
            delete: delete.sql,
            rows: delete.rows,
        })
        .collect();
    Ok(Some(Deleting {
        table,
        compared,
        types,
        key_at,
        rows,
        groups,
    }))
}

/// One `INSERT` a row with the cells set, and the way to read it back.
fn inserting(edits: &Edits, dialect: Dialect) -> Result<Option<Inserting>, SaveError> {
    if edits.inserted.is_empty() {
        return Ok(None);
    }
    let kind = dialect.kind();
    let way = qd_sql::new_row_key(dialect);
    let target = &edits.target;
    let table = edit_table(target);
    let read: Vec<(usize, String)> = (0..edits.columns.len())
        .filter_map(|index| table_column(target, index).map(|name| (index, name.to_owned())))
        .collect();
    let names: Vec<String> = read.iter().map(|(_, name)| name.clone()).collect();
    let key_names: Vec<String> = target.key.iter().map(|key| key.column.clone()).collect();
    let filter = edits
        .filter
        .as_deref()
        .filter(|filter| !filter.trim().is_empty())
        .filter(|filter| {
            let query = qd_sql::TableQuery {
                namespace: Some(target.namespace.clone()),
                relation: target.table.clone(),
                filter: (*filter).to_owned(),
                order: String::new(),
            };
            qd_sql::table_select(&query, kind).is_ok()
        })
        .map(str::to_owned);
    let output: Vec<qd_sql::OutputKey> = target
        .key
        .iter()
        .enumerate()
        .map(|(at, key)| {
            let found = target.key_types.get(at);
            qd_sql::OutputKey {
                column: key.column.clone(),
                type_name: found.map_or_else(
                    || type_name(&edits.columns, key.index).to_owned(),
                    |found| found.type_name.clone(),
                ),
                collation: found.and_then(|found| found.collation.clone()),
            }
        })
        .collect();
    let mut rows = Vec::with_capacity(edits.inserted.len());
    for new_row in &edits.inserted {
        let mut cells: Vec<(usize, qd_sql::CellSet)> = Vec::with_capacity(new_row.cells.len());
        for (column, text) in &new_row.cells {
            let takes = match target.insert.get(*column) {
                Some(insert) => insert.takes_value(),
                None => matches!(
                    target.columns.get(*column),
                    Some(ColumnEdit::Editable { .. })
                ),
            };
            let name = table_column(target, *column).filter(|_| takes);
            let Some(name) = name else {
                return Err(SaveError::ReadOnlyColumn { column: *column });
            };
            let type_name = type_name(&edits.columns, *column);
            let cell = qd_sql::CellSet {
                column: name.to_owned(),
                type_name: type_name.to_owned(),
                value: new_value(text.as_deref(), None, type_name, kind),
            };
            match cells.iter_mut().find(|(seen, _)| seen == column) {
                Some((_, seen)) => *seen = cell,
                None => cells.push((*column, cell)),
            }
        }
        let cells: Vec<qd_sql::CellSet> = cells.into_iter().map(|(_, cell)| cell).collect();
        let returning: &[String] = match way {
            NewRowKey::Returned => &key_names,
            NewRowKey::Batch | NewRowKey::Typed => &[],
        };
        let insert = qd_sql::insert_row(&table, &cells, returning, kind);
        let key = match way {
            NewRowKey::Returned => NewKey::Returning,
            NewRowKey::Batch => NewKey::Batch(qd_sql::sqlserver_insert_read(
                &table,
                &cells,
                &output,
                &names,
                filter.as_deref(),
            )),
            NewRowKey::Typed => typed_key(target, &cells),
        };
        rows.push(PlannedInsert { insert, key });
    }
    Ok(Some(Inserting {
        table,
        read,
        key: target
            .key
            .iter()
            .map(|key| {
                let type_name = type_name(&edits.columns, key.index).to_owned();
                (key.column.clone(), type_name)
            })
            .collect(),
        filter,
        rows,
    }))
}

/// MySQL: each key column typed, or the `AUTO_INCREMENT` one left empty.
fn typed_key(target: &EditTarget, cells: &[qd_sql::CellSet]) -> NewKey {
    let mut values = Vec::with_capacity(target.key.len());
    let mut auto = false;
    for key in &target.key {
        match cells.iter().find(|cell| cell.column == key.column) {
            Some(cell) if cell.value == CellValue::Null => return NewKey::Unknown,
            Some(cell) => values.push(Some(cell.value.clone())),
            None if !auto
                && matches!(
                    target.insert.get(key.index),
                    Some(InsertColumn::Auto { .. })
                ) =>
            {
                auto = true;
                values.push(None);
            }
            None => return NewKey::Unknown,
        }
    }
    NewKey::Typed(values)
}

fn type_name(columns: &[Column], column: usize) -> &str {
    columns.get(column).map_or("", |c| c.type_name.as_str())
}

/// `id 10481`, or `a 1, b x` for a key of two columns.
fn key_text(target: &EditTarget, columns: &[Column], values: &Row) -> String {
    let mut scratch = String::new();
    target
        .key
        .iter()
        .map(|key| {
            let name = columns.get(key.index).map_or("", |c| c.name.as_str());
            let value = values.get(key.index).unwrap_or(&Value::Null);
            format!("{name} {}", value_text(value, &mut scratch))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use qd_core::AutoKind;

    use super::*;

    fn column(name: &str, type_name: &str) -> Column {
        Column {
            name: name.into(),
            type_name: type_name.into(),
            nullable: None,
            origin: None,
        }
    }

    fn orders() -> (EditTarget, Vec<Column>) {
        let target = EditTarget {
            namespace: "public".into(),
            table: "orders".into(),
            columns: vec![
                ColumnEdit::Editable {
                    column: "id".into(),
                },
                ColumnEdit::Editable {
                    column: "status".into(),
                },
                ColumnEdit::ReadOnly(ReadOnlyColumn::Computed),
            ],
            key: vec![KeyColumn {
                index: 0,
                column: "id".into(),
            }],
            insert: Vec::new(),
            required: Vec::new(),
            key_types: Vec::new(),
        };
        let columns = vec![
            column("id", "int8"),
            column("status", "text"),
            column("gross", "numeric"),
        ];
        (target, columns)
    }

    fn row(row: usize, id: i64, status: &str, new: Option<&str>) -> EditedRow {
        EditedRow {
            row,
            values: vec![
                Value::Int(id),
                Value::Text(status.into()),
                Value::Decimal("1.5".into()),
            ],
            cells: vec![(1, new.map(str::to_owned))],
        }
    }

    #[test]
    fn a_plan_follows_the_transaction() {
        let (target, columns) = orders();
        let edits = Edits {
            target,
            columns,
            rows: vec![
                row(1, 10481, "paid", Some("shipped")),
                row(3, 10478, "new", None),
            ],
            inserted: Vec::new(),
            deleted: Vec::new(),
            filter: None,
        };
        let plan = super::plan(
            &edits,
            Dialect::Postgres,
            true,
            Start::Begin { commit: true },
        )
        .unwrap();
        assert_eq!(
            plan.statements(),
            [
                "begin;",
                "update \"public\".\"orders\" set \"status\" = 'shipped'\nwhere \"id\" = '10481' \
                 and \"status\" = 'paid';",
                "update \"public\".\"orders\" set \"status\" = null\nwhere \"id\" = '10478' and \
                 \"status\" = 'new';",
                "commit;",
            ]
        );
        assert!(plan.commits() && !plan.leaves_open());
        assert_eq!((plan.updates(), plan.table()), (2, "public.orders"));
        assert_eq!(plan.rows[0].key, "id 10481");
        assert_eq!(
            plan.rows[0].reread,
            "select \"status\" from \"public\".\"orders\"\nwhere \"id\" = '10481'",
            "read back by SELECT, not RETURNING"
        );

        let manual = super::plan(
            &edits,
            Dialect::Postgres,
            true,
            Start::Begin { commit: false },
        )
        .unwrap();
        assert_eq!(manual.statements().len(), 3, "no COMMIT");
        assert!(manual.leaves_open());
        let inside = super::plan(&edits, Dialect::Postgres, true, Start::Savepoint).unwrap();
        let statements = inside.statements();
        assert_eq!(statements[0], "savepoint qd_edit;");
        assert_eq!(statements[3], "release savepoint qd_edit;");
        assert!(inside.in_open_transaction());

        let mysql = super::plan(&edits, Dialect::MySql, true, Start::Savepoint).unwrap();
        assert_eq!(
            mysql.rows[0].reread,
            ("select `status` from `public`.`orders`\nwhere `id` = '10481'")
        );
        assert!(!mysql.statements()[1].contains("returning"));
    }

    /// T-SQL's `BEGIN` alone opens a block; under `IMPLICIT_TRANSACTIONS` the first `UPDATE`
    /// opens the transaction; a savepoint has no release.
    #[test]
    fn sql_server_frames_a_save_in_its_own_words() {
        let (target, columns) = orders();
        let edits = Edits {
            target,
            columns,
            rows: vec![row(1, 10481, "paid", Some("shipped"))],
            inserted: Vec::new(),
            deleted: Vec::new(),
            filter: None,
        };
        // `status` is `text` here, which has no `=` on SQL Server.
        let update = "update [public].[orders] set [status] = N'shipped'\nwhere [id] = 10481 \
                      and cast([status] as nvarchar(max)) collate Latin1_General_100_BIN2 = \
                      N'paid';";
        let auto = super::plan(
            &edits,
            Dialect::SqlServer,
            true,
            Start::Begin { commit: true },
        )
        .unwrap();
        assert_eq!(auto.statements(), ["begin transaction;", update, "commit;"]);
        assert_eq!(auto.undo(), ["ROLLBACK"]);
        assert_eq!(
            auto.rows[0].reread,
            ("select [status] from [public].[orders]\nwhere [id] = 10481")
        );

        let manual = super::plan(
            &edits,
            Dialect::SqlServer,
            true,
            Start::Begin { commit: false },
        )
        .unwrap();
        assert_eq!(manual.statements(), [update]);
        assert_eq!(manual.opening(), None);
        assert!(manual.leaves_open());

        let inside = super::plan(&edits, Dialect::SqlServer, true, Start::Savepoint).unwrap();
        assert_eq!(inside.statements(), ["save transaction qd_edit;", update]);
        assert_eq!(inside.closing(), None);
        assert_eq!(inside.undo(), ["ROLLBACK TRANSACTION qd_edit"]);
    }

    #[test]
    fn two_rows_of_one_key_save_nothing() {
        let (target, columns) = orders();
        let edits = Edits {
            target,
            columns,
            rows: vec![
                row(0, 1, "a", Some("b")),
                row(2, 10479, "a", Some("b")),
                row(3, 10479, "a", Some("c")),
            ],
            inserted: Vec::new(),
            deleted: Vec::new(),
            filter: None,
        };
        let error = super::plan(&edits, Dialect::Postgres, true, Start::Savepoint).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Can't save: rows 3 and 4 are the same row of orders (id 10479). Edit only one of them."
        );
    }

    #[test]
    fn a_read_only_column_is_refused() {
        let (target, columns) = orders();
        let mut edited = row(0, 1, "a", None);
        edited.cells = vec![(2, Some("9".into()))];
        let edits = Edits {
            target,
            columns,
            rows: vec![edited],
            inserted: Vec::new(),
            deleted: Vec::new(),
            filter: None,
        };
        assert_eq!(
            super::plan(&edits, Dialect::Postgres, true, Start::Savepoint),
            Err(SaveError::ReadOnlyColumn { column: 2 })
        );
    }

    #[test]
    fn sql_server_keeps_clr_types_and_sql_variant_read_only() {
        let names = [
            ("id", "int"),
            ("h", "hierarchyid"),
            ("g", "geography"),
            ("p", "geometry"),
            ("u", "dbo.Money"),
            ("v", "sql_variant"),
            ("r", "binary(8)"),
            ("n", "nvarchar(10)"),
        ];
        let columns: Vec<Column> = names.iter().map(|(n, t)| column(n, t)).collect();
        let sources: Vec<Source> = names
            .iter()
            .map(|(name, _)| Source::Table {
                namespace: "dbo".into(),
                relation: "t".into(),
                column: (*name).into(),
                kind: None,
            })
            .collect();
        let table_columns: Vec<ColumnInfo> = names
            .iter()
            .map(|(name, type_name)| ColumnInfo {
                name: (*name).into(),
                type_name: (*type_name).into(),
                nullable: true,
                default: None,
                comment: None,
                primary_key: *name == "id",
                ..ColumnInfo::default()
            })
            .collect();
        let Editable::Yes(found) = target(
            "dbo".into(),
            "t".into(),
            &columns,
            &sources,
            &table_columns,
            DbKind::SqlServer,
        ) else {
            panic!("t is editable");
        };
        let binary = ColumnEdit::ReadOnly(ReadOnlyColumn::Binary);
        assert_eq!(
            found.columns,
            [
                ColumnEdit::Editable {
                    column: "id".into()
                },
                binary.clone(),
                binary.clone(),
                binary.clone(),
                binary.clone(),
                ColumnEdit::ReadOnly(ReadOnlyColumn::MixedTypes),
                binary,
                ColumnEdit::Editable { column: "n".into() },
            ]
        );
        assert_eq!(
            ReadOnlyColumn::MixedTypes.message("tag"),
            "tag holds values of more than one type, so it can't be edited."
        );
    }

    #[test]
    fn messages_name_the_row_and_the_reason() {
        let changed = SaveError::Changed {
            row: 1,
            key: "id 10481".into(),
            table: "orders".into(),
            matched: 0,
            deleting: false,
        };
        assert_eq!(
            changed.to_string(),
            "Nothing was saved. Row 2 (id 10481) changed since it was read: its UPDATE matched 0 \
             rows. Your edits are kept."
        );
        let twins = SaveError::Changed {
            row: 0,
            key: "at 3.40282e+38".into(),
            table: "readings".into(),
            matched: 2,
            deleting: false,
        };
        assert_eq!(
            twins.to_string(),
            "Nothing was saved. Row 1 (at 3.40282e+38) matches 2 rows of readings, and querydo \
             can't tell them apart. Your edits are kept."
        );
        let database = SaveError::Database {
            row: 3,
            key: "id 10478".into(),
            error: Box::new(DbError {
                code: Some("23514".into()),
                message: "new row for relation \"orders\" violates check constraint \
                          \"orders_amount_check\""
                    .into(),
                detail: None,
                hint: None,
                position: None,
            }),
        };
        assert_eq!(
            database.to_string(),
            "Nothing was saved. Row 4 (id 10478): ERROR 23514: new row for relation \"orders\" \
             violates check constraint \"orders_amount_check\". Your edits are kept."
        );
        let reasons = [
            (
                NotEditable::SeveralTables { count: 2 },
                "columns come from 2 tables",
            ),
            (
                NotEditable::NoPrimaryKey {
                    table: "import_rows".into(),
                },
                "import_rows has no primary key",
            ),
            (
                NotEditable::MissingKey {
                    table: "orders".into(),
                    columns: vec!["id".into()],
                },
                "add id, the primary key of orders",
            ),
            (
                NotEditable::NotATable {
                    table: "order_totals".into(),
                    kind: RelationKind::View,
                },
                "order_totals is a view",
            ),
            (
                NotEditable::SetOperation {
                    operator: "UNION".into(),
                },
                "UNION result",
            ),
            (NotEditable::NotASelect, "not a SELECT"),
            (
                NotEditable::TableNotFound {
                    table: "tmp_fix".into(),
                },
                "can't find tmp_fix in the schema",
            ),
            (NotEditable::ReadOnlyConnection, "read-only connection"),
            (
                NotEditable::MariaDbDerived { cte: true },
                "MariaDB can't tell where columns of a CTE come from",
            ),
        ];
        for (reason, text) in reasons {
            assert_eq!(reason.to_string(), text);
        }
        assert_eq!(
            ReadOnlyColumn::Computed.message("gross"),
            "gross is computed, so it can't be edited."
        );
    }

    fn table(names: &[(&str, &str)]) -> (Vec<Column>, Vec<Source>) {
        let columns = names.iter().map(|(n, t)| column(n, t)).collect();
        let sources = names
            .iter()
            .map(|(name, _)| Source::Table {
                namespace: "public".into(),
                relation: "orders".into(),
                column: (*name).into(),
                kind: None,
            })
            .collect();
        (columns, sources)
    }

    fn table_column(name: &str, f: impl FnOnce(&mut ColumnInfo)) -> ColumnInfo {
        let mut info = ColumnInfo {
            name: name.into(),
            type_name: "int4".into(),
            nullable: true,
            ..ColumnInfo::default()
        };
        f(&mut info);
        info
    }

    fn target_of(kind: DbKind, names: &[(&str, &str)], infos: &[ColumnInfo]) -> EditTarget {
        let (columns, sources) = table(names);
        match super::target(
            "public".into(),
            "orders".into(),
            &columns,
            &sources,
            infos,
            kind,
        ) {
            Editable::Yes(target) => target,
            Editable::No(reason) => panic!("{reason}"),
        }
    }

    /// What the table says of each column decides what a new row puts in it.
    #[test]
    fn a_new_row_fills_each_column_as_the_table_says() {
        let infos = [
            table_column("id", |c| {
                c.primary_key = true;
                c.nullable = false;
                c.auto = Some(AutoKind::Identity { always: true });
            }),
            table_column("number", |c| {
                c.nullable = false;
                c.auto = Some(AutoKind::Serial);
                c.default = Some("nextval('orders_number_seq'::regclass)".into());
            }),
            table_column("customer_id", |c| c.nullable = false),
            table_column("status", |c| {
                c.nullable = false;
                c.default = Some("'new'::text".into());
            }),
            table_column("total", |c| {
                c.generated = Some(qd_core::Generated {
                    expression: Some("subtotal * 2".into()),
                    stored: true,
                });
            }),
            table_column("receipt", |c| c.type_name = "bytea".into()),
            table_column("note", |_| {}),
            table_column("hidden", |c| c.nullable = false),
        ];
        let names = [
            ("id", "int4"),
            ("number", "int4"),
            ("customer_id", "int4"),
            ("status", "text"),
            ("total", "int4"),
            ("receipt", "bytea"),
            ("note", "text"),
            ("status", "text"),
        ];
        let target = target_of(DbKind::Postgres, &names, &infos);
        let value = |column: &str| InsertColumn::Value {
            column: column.into(),
        };
        assert_eq!(
            target.insert,
            [
                InsertColumn::Auto {
                    column: "id".into(),
                    typed: false
                },
                InsertColumn::Auto {
                    column: "number".into(),
                    typed: true
                },
                value("customer_id"),
                value("status"),
                InsertColumn::Generated {
                    column: "total".into()
                },
                InsertColumn::ReadOnly {
                    column: Some("receipt".into()),
                    reason: ReadOnlyColumn::Binary
                },
                value("note"),
                InsertColumn::ReadOnly {
                    column: Some("status".into()),
                    reason: ReadOnlyColumn::Repeated
                },
            ]
        );
        assert_eq!(
            target.required,
            ["customer_id", "hidden"],
            "a NOT NULL column without a default, shown or not"
        );
        assert_eq!(
            target.key_types,
            [KeyType {
                type_name: "int4".into(),
                collation: None
            }]
        );
        let takes: Vec<bool> = target
            .insert
            .iter()
            .map(InsertColumn::takes_value)
            .collect();
        assert_eq!(takes, [false, true, true, true, false, false, true, false]);

        // SQL Server refuses a value for an identity, and stamps a rowversion.
        let infos = [
            table_column("id", |c| {
                c.primary_key = true;
                c.nullable = false;
                c.auto = Some(AutoKind::Identity { always: false });
                c.type_name = "int".into();
            }),
            table_column("code", |c| {
                c.nullable = false;
                c.type_name = "varchar(10)".into();
                c.collation = Some("Latin1_General_100_CS_AS".into());
            }),
            table_column("version", |c| {
                c.nullable = false;
                c.type_name = "timestamp".into();
            }),
        ];
        let names = [("id", "int"), ("code", "varchar"), ("version", "binary(8)")];
        let target = target_of(DbKind::SqlServer, &names, &infos);
        assert_eq!(
            target.insert,
            [
                InsertColumn::Auto {
                    column: "id".into(),
                    typed: false
                },
                InsertColumn::Value {
                    column: "code".into()
                },
                InsertColumn::Generated {
                    column: "version".into()
                },
            ]
        );
        assert_eq!(target.required, ["code"]);
        assert_eq!(
            target.key_types[0].type_name, "int",
            "as the table defines it"
        );
    }

    /// `orders (id, status, gross)` with what a new row puts in each column.
    fn orders_with_inserts(id: InsertColumn) -> (EditTarget, Vec<Column>) {
        let (mut target, columns) = orders();
        target.insert = vec![
            id,
            InsertColumn::Value {
                column: "status".into(),
            },
            InsertColumn::Generated {
                column: "gross".into(),
            },
        ];
        (target, columns)
    }

    fn auto_id(typed: bool) -> InsertColumn {
        InsertColumn::Auto {
            column: "id".into(),
            typed,
        }
    }

    fn deleted(row: usize, id: i64, status: &str) -> DeletedRow {
        DeletedRow {
            row,
            values: vec![
                Value::Int(id),
                Value::Text(status.into()),
                Value::Decimal("1.5".into()),
            ],
        }
    }

    fn new_row(cells: &[(usize, Option<&str>)]) -> NewRow {
        NewRow {
            cells: cells
                .iter()
                .map(|(column, text)| (*column, text.map(str::to_owned)))
                .collect(),
        }
    }

    fn rows_edits(
        target: EditTarget,
        columns: Vec<Column>,
        rows: Vec<EditedRow>,
        inserted: Vec<NewRow>,
        deleted: Vec<DeletedRow>,
    ) -> Edits {
        Edits {
            target,
            columns,
            rows,
            inserted,
            deleted,
            filter: None,
        }
    }

    /// The `DELETE`s, then the `UPDATE`s, then the `INSERT`s; a row edited and deleted is only
    /// deleted.
    #[test]
    fn a_save_deletes_then_updates_then_inserts() {
        let (target, columns) = orders_with_inserts(auto_id(true));
        let mut edited_and_deleted = row(5, 10425, "paid", Some("x"));
        edited_and_deleted.values[0] = Value::Int(10425);
        let edits = rows_edits(
            target,
            columns,
            vec![
                row(1, 10422, "refunded", Some("shipped")),
                edited_and_deleted,
            ],
            vec![new_row(&[(1, Some("pending"))])],
            vec![deleted(5, 10425, "paid"), deleted(6, 10426, "paid")],
        );
        let plan = super::plan(
            &edits,
            Dialect::Postgres,
            true,
            Start::Begin { commit: true },
        )
        .unwrap();
        assert_eq!(
            plan.statements(),
            [
                "begin;",
                "delete from \"public\".\"orders\"\nwhere \"id\" in (10425, 10426);",
                "update \"public\".\"orders\" set \"status\" = 'shipped'\nwhere \"id\" = '10422' \
                 and \"status\" = 'refunded';",
                "insert into \"public\".\"orders\" (\"status\")\nvalues ('pending')\nreturning \"id\";",
                "commit;",
            ]
        );
        assert_eq!(
            (
                plan.deletes(),
                plan.updates(),
                plan.inserts(),
                plan.writes()
            ),
            (2, 1, 1, 3)
        );
        let deleting = plan.deleting.as_ref().unwrap();
        assert_eq!(deleting.compared, [0, 1, 2], "each column of the table");
        assert_eq!(
            deleting.groups[0].read,
            "select \"id\", \"status\", \"gross\" from \"public\".\"orders\"\nwhere \"id\" in \
             (10425, 10426)"
        );
        assert_eq!(deleting.rows[1].key, "id 10426");
        assert_eq!(plan.first_write(), Some(deleting.groups[0].delete.as_str()));
    }

    /// 10,000 rows go in 20 statements; one more is refused before anything is sent.
    #[test]
    fn one_save_deletes_up_to_10_000_rows() {
        let (target, columns) = orders();
        let many = |n: i64| -> Vec<DeletedRow> {
            (0..n).map(|id| deleted(id as usize, id, "a")).collect()
        };
        let edits = rows_edits(
            target.clone(),
            columns.clone(),
            Vec::new(),
            Vec::new(),
            many(10_000),
        );
        let plan = super::plan(&edits, Dialect::Sqlite, true, Start::Savepoint).unwrap();
        let groups = &plan.deleting.as_ref().unwrap().groups;
        assert_eq!(groups.len(), 20);
        assert!(groups.iter().all(|group| group.rows.len() == 500));
        assert_eq!(
            plan.statements().len(),
            22,
            "savepoint, 20 DELETEs, release"
        );

        let edits = rows_edits(target, columns, Vec::new(), Vec::new(), many(12_400));
        let error = super::plan(&edits, Dialect::Sqlite, true, Start::Savepoint).unwrap_err();
        assert_eq!(error, SaveError::TooManyDeletes { rows: 12_400 });
        assert_eq!(
            error.to_string(),
            "Can't save: 12,400 rows to delete. One save deletes up to 10,000: use a DELETE \
             statement in the editor for more."
        );
    }

    #[test]
    fn two_rows_of_one_key_are_refused_among_deleted_rows_too() {
        let (target, columns) = orders();
        let edits = rows_edits(
            target.clone(),
            columns.clone(),
            Vec::new(),
            Vec::new(),
            vec![deleted(2, 7, "a"), deleted(4, 7, "a")],
        );
        let error = super::plan(&edits, Dialect::Postgres, true, Start::Savepoint).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Can't save: rows 3 and 5 are the same row of orders (id 7). Edit only one of them."
        );
        let edits = rows_edits(
            target,
            columns,
            vec![row(1, 7, "a", Some("b"))],
            Vec::new(),
            vec![deleted(2, 7, "a")],
        );
        assert!(matches!(
            super::plan(&edits, Dialect::Postgres, true, Start::Savepoint),
            Err(SaveError::SameRow {
                first: 1,
                second: 2,
                ..
            })
        ));
    }

    /// No value goes where the server fills the column; a row with no value takes every default.
    #[test]
    fn a_new_row_puts_values_only_where_the_server_takes_one() {
        let (target, columns) = orders_with_inserts(auto_id(false));
        for (column, text) in [(0, "5"), (2, "9")] {
            let edits = rows_edits(
                target.clone(),
                columns.clone(),
                Vec::new(),
                vec![new_row(&[(column, Some(text))])],
                Vec::new(),
            );
            assert_eq!(
                super::plan(&edits, Dialect::Postgres, true, Start::Savepoint),
                Err(SaveError::ReadOnlyColumn { column })
            );
        }
        let edits = rows_edits(
            target,
            columns,
            Vec::new(),
            vec![NewRow::default(), new_row(&[(1, Some("a")), (1, None)])],
            Vec::new(),
        );
        let plan = super::plan(&edits, Dialect::MariaDb, true, Start::Savepoint).unwrap();
        assert_eq!(
            plan.statements()[1..3],
            [
                "insert into `public`.`orders` () values ()\nreturning `id`;",
                "insert into `public`.`orders` (`status`)\nvalues (null)\nreturning `id`;",
            ],
            "MariaDB returns the key; the last text of a cell wins"
        );
    }

    /// Each database finds a new row its own way.
    #[test]
    fn each_database_finds_a_new_row_its_way() {
        let key = |dialect: Dialect, id: InsertColumn, cells: &[(usize, Option<&str>)]| {
            let (target, columns) = orders_with_inserts(id);
            let edits = rows_edits(
                target,
                columns,
                Vec::new(),
                vec![new_row(cells)],
                Vec::new(),
            );
            let plan = super::plan(&edits, dialect, true, Start::Savepoint).unwrap();
            plan.inserting.unwrap().rows.remove(0).key
        };
        let status = [(1, Some("a"))];
        for dialect in [Dialect::Postgres, Dialect::Sqlite] {
            assert_eq!(key(dialect, auto_id(true), &status), NewKey::Returning);
        }
        assert_eq!(
            key(Dialect::MariaDb, auto_id(true), &status),
            NewKey::Returning
        );
        assert_eq!(
            key(Dialect::MySql, auto_id(true), &status),
            NewKey::Typed(vec![None]),
            "LAST_INSERT_ID() names an AUTO_INCREMENT key left empty"
        );
        assert_eq!(
            key(Dialect::MySql, auto_id(true), &[(0, Some("7"))]),
            NewKey::Typed(vec![Some(CellValue::Text("7".into()))])
        );
        let uuid = InsertColumn::Value {
            column: "id".into(),
        };
        assert_eq!(
            key(Dialect::MySql, uuid.clone(), &status),
            NewKey::Unknown,
            "a key from DEFAULT (uuid())"
        );
        assert_eq!(key(Dialect::MySql, uuid, &[(0, None)]), NewKey::Unknown);
        let NewKey::Batch(batch) = key(Dialect::SqlServer, auto_id(false), &status) else {
            panic!("SQL Server reads the row back in the batch of its INSERT");
        };
        assert!(batch.contains("output inserted.[id] into @qd_k"), "{batch}");
        assert!(batch.contains("declare @qd_k table ([id] int8)"), "{batch}");
    }

    /// The WHERE text of a table tab, checked as table data checks it.
    #[test]
    fn the_where_of_a_table_tab_reads_new_rows_back() {
        let (target, columns) = orders_with_inserts(auto_id(true));
        let filtered = |filter: &str| {
            let mut edits = rows_edits(
                target.clone(),
                columns.clone(),
                Vec::new(),
                vec![NewRow::default()],
                Vec::new(),
            );
            edits.filter = Some(filter.to_owned());
            let plan = super::plan(&edits, Dialect::Postgres, true, Start::Savepoint).unwrap();
            plan.inserting.unwrap().filter
        };
        assert_eq!(
            filtered("status = 'paid'").as_deref(),
            Some("status = 'paid'")
        );
        assert_eq!(filtered("  "), None);
        assert_eq!(filtered("1 = 1; delete from orders"), None, "not one read");
        let inserting = Inserting {
            table: qd_sql::EditTable {
                schema: None,
                table: "orders".into(),
            },
            read: vec![(0, "id".into()), (1, "status".into())],
            key: vec![("id".into(), "int8".into())],
            filter: Some("status = 'paid'".into()),
            rows: Vec::new(),
        };
        let read = inserting
            .read_statement(vec![Some(CellValue::Number("7".into()))], DbKind::Postgres)
            .unwrap();
        assert!(
            read.contains("case when (status = 'paid'\n) then 1 else 0 end"),
            "{read}"
        );
        assert_eq!(
            inserting.read_statement(vec![Some(CellValue::Null)], DbKind::Postgres),
            None
        );
        let stored = inserting.stored(Some(vec![
            Value::Int(7),
            Value::Text("new".into()),
            Value::Int(0),
        ]));
        assert_eq!(
            stored,
            InsertedRow {
                values: Some(vec![(0, Value::Int(7)), (1, Value::Text("new".into()))]),
                outside_filter: true,
            }
        );
        assert!(
            !inserting
                .stored(Some(vec![Value::Int(7), Value::Null, Value::Int(1)]))
                .outside_filter
        );
        assert_eq!(inserting.stored(None).values, None);
    }

    /// The messages of a save that adds and deletes rows.
    #[test]
    fn messages_of_new_and_deleted_rows() {
        let fk = Box::new(DbError {
            code: Some("23503".into()),
            message: "update or delete on table \"orders\" violates foreign key constraint".into(),
            detail: None,
            hint: None,
            position: None,
        });
        let cases = [
            (
                SaveError::Changed {
                    row: 5,
                    key: "id 10426".into(),
                    table: "orders".into(),
                    matched: 0,
                    deleting: true,
                },
                "Nothing was saved. Row 6 (id 10426) changed since it was read, so querydo did not \
                 delete it. Your edits are kept.",
            ),
            (
                SaveError::NewRow {
                    new_row: 0,
                    error: Box::new(DbError {
                        code: None,
                        message: "NOT NULL constraint failed: orders.customer_id".into(),
                        detail: None,
                        hint: None,
                        position: None,
                    }),
                },
                "Nothing was saved. New row 1: NOT NULL constraint failed: orders.customer_id. \
                 Your edits are kept.",
            ),
            (
                SaveError::DeleteCount {
                    rows: 2,
                    deleted: 3,
                    table: "orders".into(),
                },
                "Nothing was saved. Deleting 2 rows of orders changed 3 rows, so querydo rolled it \
                 back. Your edits are kept.",
            ),
            (
                SaveError::DeleteRefused {
                    rows: 500,
                    table: "orders".into(),
                    error: fk,
                },
                "Nothing was saved. Deleting 500 rows of orders: ERROR 23503: update or delete on \
                 table \"orders\" violates foreign key constraint. Your edits are kept.",
            ),
        ];
        for (error, text) in cases {
            assert_eq!(error.to_string(), text);
        }
        // SQL Server ends its messages with a period of its own.
        let null = SaveError::NewRow {
            new_row: 0,
            error: Box::new(DbError {
                code: Some("515".into()),
                message: "Cannot insert the value NULL into column 'customer_id'; column does \
                          not allow nulls. INSERT fails."
                    .into(),
                detail: None,
                hint: None,
                position: None,
            }),
        };
        assert_eq!(
            null.to_string(),
            "Nothing was saved. New row 1: ERROR 515: Cannot insert the value NULL into column \
             'customer_id'; column does not allow nulls. INSERT fails. Your edits are kept."
        );
        assert_eq!(rows_text(1), "1 row");
        assert_eq!(rows_text(0), "0 rows");
        assert_eq!(rows_text(999), "999 rows");
        assert_eq!(rows_text(1_000), "1,000 rows");
        assert_eq!(rows_text(1_234_567), "1,234,567 rows");
    }
}
