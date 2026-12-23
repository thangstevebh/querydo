use std::fmt::Write as _;

use qd_core::{AutoKind, DbKind};

use crate::Dialect;
use crate::condition::compared;

/// `text` as a value literal of `kind` that the server reads back as exactly `text`, whatever the
/// session's settings:
/// - PostgreSQL: `'…'` with `'` doubled; text with `\` or NUL becomes `E'…'` with `\` doubled and
///   NUL as `\000`, which the server refuses: its text holds no NUL.
/// - MySQL, MariaDB: `'…'` with `'` doubled; text with `\` or NUL becomes `_utf8mb4 X'…'`, read the
///   same whether or not `sql_mode` has `NO_BACKSLASH_ESCAPES`.
/// - SQLite: `'…'` with `'` doubled; text with NUL becomes `CAST(X'…' AS TEXT)`.
/// - SQL Server: `N'…'` with `'` doubled, a Unicode string; a `\` before a line break is written
///   twice, and so is the break unless it is a lone CR.
pub fn value_literal(text: &str, kind: DbKind) -> String {
    match kind {
        DbKind::Postgres => {
            let escaped = text.contains(['\\', '\0']);
            let mut out = String::with_capacity(text.len() + 3);
            if escaped {
                out.push('E');
            }
            out.push('\'');
            for c in text.chars() {
                match c {
                    '\'' => out.push_str("''"),
                    '\\' => out.push_str("\\\\"),
                    '\0' => out.push_str("\\000"),
                    c => out.push(c),
                }
            }
            out.push('\'');
            out
        }
        DbKind::MySql if text.contains(['\\', '\0']) => mysql_hex_text(text),
        DbKind::Sqlite if text.contains('\0') => sqlite_hex_text(text),
        DbKind::MySql | DbKind::Sqlite => format!("'{}'", text.replace('\'', "''")),
        DbKind::SqlServer => format!("N{}", sqlserver_string(text)),
    }
}

pub(crate) fn mysql_hex_text(text: &str) -> String {
    format!("_utf8mb4 X'{}'", hex(text.as_bytes()))
}

pub(crate) fn sqlite_hex_text(text: &str) -> String {
    format!("CAST(X'{}' AS TEXT)", hex(text.as_bytes()))
}

/// `'…'`. SQL Server drops a `\` before a line break, with the break unless it is a lone CR, so
/// what it drops is written once more.
fn sqlserver_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for (at, c) in text.char_indices() {
        out.push(c);
        let after = &text[at + c.len_utf8()..];
        match c {
            '\'' => out.push('\''),
            '\\' if after.starts_with("\r\n") => out.push_str("\\\r\n"),
            '\\' if after.starts_with('\n') => out.push_str("\\\n"),
            '\\' if after.starts_with('\r') => out.push('\\'),
            _ => {}
        }
    }
    out.push('\'');
    out
}

/// One row of edited cells, for `update_statement` and `reread_statement`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowEdit {
    pub schema: Option<String>,
    pub table: String,
    /// The primary key, with the values the server returned for this row.
    pub key: Vec<KeyValue>,
    pub changes: Vec<CellChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyValue {
    pub column: String,
    /// The server's type name. MySQL and MariaDB compare a `float` key by its value when it was
    /// read in full ([`CellValue::Float`]), else as the server writes it.
    pub type_name: String,
    pub value: CellValue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellChange {
    pub column: String,
    /// The server's type name. PostgreSQL compares the types without `=` as text.
    pub type_name: String,
    /// What the server returned, compared in `WHERE` so a row changed since it was read matches
    /// nothing.
    pub old: CellValue,
    /// `Null` sets NULL. A `Number` is written bare on SQLite, so `9e999` stays a `REAL`.
    pub new: CellValue,
}

/// A value as the server returned it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CellValue {
    Null,
    /// The server's text for the value: what the grid shows and `qd_export::value_text` writes.
    Text(String),
    /// A number in the server's text. SQLite stores it as `INTEGER` or `REAL`, so it is written
    /// without quotes there; elsewhere it is quoted like text.
    Number(String),
    /// A MySQL or MariaDB `FLOAT` read with every digit: the shortest text that reads back as the
    /// same single float. A condition compares the value itself.
    Float(String),
    /// SQLite `BLOB`, PostgreSQL `bytea`, MySQL binary strings.
    Blob(Vec<u8>),
}

/// The `UPDATE` of one row: the new values, `WHERE` on the primary key and on the old value of
/// every edited cell. Names are always quoted. No trailing `;`.
///
/// Every database reads the row back with `reread_statement`: `RETURNING` gives the values before
/// an `AFTER` trigger changes them, and SQL Server's `OUTPUT` fails on a table with an enabled
/// trigger.
///
/// With no key the statement matches no row: a table without a primary key is not edited, and
/// MyISAM cannot roll back an `UPDATE` that matched many rows. With no change it is not valid SQL,
/// and the server refuses it.
pub fn update_statement(edit: &RowEdit, kind: DbKind) -> String {
    let mut out = format!("update {} set ", table(edit, kind));
    for (index, change) in edit.changes.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        let value = literal(&change.new, &change.type_name, kind);
        let _ = write!(out, "{} = {value}", quoted(&change.column, kind));
    }
    let mut conditions: Vec<String> = edit
        .key
        .iter()
        .map(|key| key_condition(key, kind))
        .collect();
    if !conditions.is_empty() {
        for change in &edit.changes {
            let condition = old_condition(change, kind);
            if !conditions.contains(&condition) {
                conditions.push(condition);
            }
        }
    }
    let _ = write!(out, "\nwhere {}", where_clause(&conditions));
    out
}

/// The `SELECT` that reads the edited columns back after `update_statement`, by the key the row has
/// after it, on every database. No trailing `;`.
pub fn reread_statement(edit: &RowEdit, kind: DbKind) -> String {
    let columns: Vec<String> = edit
        .changes
        .iter()
        .map(|change| quoted(&change.column, kind))
        .collect();
    let conditions: Vec<String> = edit
        .key
        .iter()
        .map(|key| {
            let changed = edit
                .changes
                .iter()
                .find(|change| change.column == key.column);
            match changed {
                // The user's text, as `SET` wrote it.
                Some(change) if is_float(&key.type_name, kind) && change.new != CellValue::Null => {
                    let column = quoted(&key.column, kind);
                    format!(
                        "{column} = cast({} as float)",
                        literal(&change.new, &change.type_name, kind)
                    )
                }
                Some(change) => key_condition(
                    &KeyValue {
                        value: change.new.clone(),
                        ..key.clone()
                    },
                    kind,
                ),
                None => key_condition(key, kind),
            }
        })
        .collect();
    format!(
        "select {} from {}\nwhere {}",
        columns.join(", "),
        table(edit, kind),
        where_clause(&conditions)
    )
}

fn where_clause(conditions: &[String]) -> String {
    if conditions.is_empty() {
        "1 = 0".to_owned()
    } else {
        conditions.join(" and ")
    }
}

fn table(edit: &RowEdit, kind: DbKind) -> String {
    table_name(edit.schema.as_deref(), &edit.table, kind)
}

fn table_name(schema: Option<&str>, table: &str, kind: DbKind) -> String {
    match schema {
        Some(schema) => format!("{}.{}", quoted(schema, kind), quoted(table, kind)),
        None => quoted(table, kind),
    }
}

/// The table new rows go into, and rows are deleted from or read back from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditTable {
    pub schema: Option<String>,
    pub table: String,
}

impl EditTable {
    fn name(&self, kind: DbKind) -> String {
        table_name(self.schema.as_deref(), &self.table, kind)
    }
}

/// Keys one `DELETE` of [`delete_rows`] takes at most: SQLite stops parsing an `or` of 1,000
/// conditions at its depth limit of 1,000.
pub const DELETE_GROUP: usize = 500;

/// One statement of [`delete_rows`] and the keys it holds, by their place in the keys given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delete {
    pub sql: String,
    pub rows: std::ops::Range<usize>,
}

/// The `DELETE`s of rows by primary key, [`DELETE_GROUP`] keys each. Each key has the key columns
/// in the same order. No trailing `;`.
pub fn delete_rows(table: &EditTable, keys: &[Vec<KeyValue>], kind: DbKind) -> Vec<Delete> {
    (0..keys.len())
        .step_by(DELETE_GROUP)
        .map(|start| {
            let rows = start..(start + DELETE_GROUP).min(keys.len());
            Delete {
                sql: delete_statement(table, &keys[rows.clone()], kind),
                rows,
            }
        })
        .collect()
}

/// One `DELETE` of every row in `keys`, however many.
pub fn delete_statement(table: &EditTable, keys: &[Vec<KeyValue>], kind: DbKind) -> String {
    format!(
        "delete from {}\nwhere {}",
        table.name(kind),
        keys_condition(keys, kind)
    )
}

/// `select <columns> from <table> where <keys>`: the rows of `keys` as they are now. With `filter`,
/// the WHERE text of a table tab, one more column says whether the row matches it: `1`, or `0` when
/// it does not or is `NULL`. The filter goes in as given; check it with
/// [`table_select`](crate::table_select) first.
pub fn read_rows(
    table: &EditTable,
    columns: &[String],
    keys: &[Vec<KeyValue>],
    filter: Option<&str>,
    kind: DbKind,
) -> String {
    format!(
        "select {} from {}\nwhere {}",
        select_list(columns, filter, kind),
        table.name(kind),
        keys_condition(keys, kind)
    )
}

fn select_list(columns: &[String], filter: Option<&str>, kind: DbKind) -> String {
    let mut list: Vec<String> = columns.iter().map(|c| quoted(c, kind)).collect();
    if let Some(filter) = filter {
        // A line comment at the end of the text would swallow the `)`.
        list.push(format!("case when ({}\n) then 1 else 0 end", filter.trim()));
    }
    if list.is_empty() {
        list.push("1".to_owned());
    }
    list.join(", ")
}

/// `"id" in (1, 2)` for a key of one column compared with `=`; else `("a" = 1 and "b" = 2) or
/// …`, each with the condition of an `UPDATE`'s key. Numbers are bare where the column is a
/// number, as the user reads them.
fn keys_condition(keys: &[Vec<KeyValue>], kind: DbKind) -> String {
    if keys.is_empty() {
        return "1 = 0".to_owned();
    }
    if keys.iter().all(|key| key.len() == 1) {
        let literals: Option<Vec<String>> =
            keys.iter().map(|key| key_literal(&key[0], kind)).collect();
        if let Some(literals) = literals {
            let column = quoted(&keys[0][0].column, kind);
            return match literals.as_slice() {
                [one] => format!("{column} = {one}"),
                _ => format!("{column} in ({})", literals.join(", ")),
            };
        }
    }
    let rows: Vec<String> = keys
        .iter()
        .map(|key| {
            let conditions: Vec<String> = key
                .iter()
                .map(|column| match key_literal(column, kind) {
                    Some(literal) => format!("{} = {literal}", quoted(&column.column, kind)),
                    None => key_condition(column, kind),
                })
                .collect();
            where_clause(&conditions)
        })
        .collect();
    match rows.as_slice() {
        [one] => one.clone(),
        _ => format!("({})", rows.join(")\nor (")),
    }
}

/// The literal a key column equals, when `=` finds its row; `None` where it needs a condition of
/// its own: `NULL`, a MySQL `FLOAT`, the SQL Server types `key_condition` casts.
fn key_literal(key: &KeyValue, kind: DbKind) -> Option<String> {
    match &key.value {
        CellValue::Null => None,
        _ if is_float(&key.type_name, kind) => None,
        value if kind == DbKind::SqlServer => {
            let literal = sqlserver_key_literal(value, &key.type_name);
            let column = quoted(&key.column, kind);
            (sqlserver_condition(&column, &key.type_name, &literal, true)
                == format!("{column} = {literal}"))
            .then_some(literal)
        }
        value @ CellValue::Number(_) if matches!(kind, DbKind::Postgres | DbKind::MySql) => {
            Some(compared(value, &key.type_name, kind))
        }
        value => Some(literal(value, &key.type_name, kind)),
    }
}

/// How to find a new row to read it back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewRowKey {
    /// The `INSERT` returns the key: `returning` of [`insert_row`].
    Returned,
    /// The batch of [`sqlserver_insert_read`] inserts the row and reads it back.
    Batch,
    /// The key as typed, and [`LAST_INSERT_ID`] for the column the server numbers.
    Typed,
}

/// MySQL: the number the last `INSERT` of the session took.
pub const LAST_INSERT_ID: &str = "select last_insert_id()";

pub fn new_row_key(dialect: Dialect) -> NewRowKey {
    match dialect {
        Dialect::Postgres | Dialect::Sqlite | Dialect::MariaDb => NewRowKey::Returned,
        Dialect::SqlServer => NewRowKey::Batch,
        Dialect::MySql => NewRowKey::Typed,
    }
}

/// A key typed as NULL in a new row becomes another value there, such as the next number: the
/// row cannot be found by what was typed.
pub fn replaces_null_key(kind: DbKind) -> bool {
    matches!(kind, DbKind::MySql | DbKind::Sqlite)
}

/// The default a key column was left to cannot be asked for after the `INSERT`: MySQL tells only
/// the number of an `AUTO_INCREMENT` column.
pub fn hides_default_key(kind: DbKind) -> bool {
    kind == DbKind::MySql
}

/// What the database calls a column it fills in by itself, in lower case.
pub fn auto_word(auto: AutoKind, kind: DbKind) -> &'static str {
    match auto {
        AutoKind::Identity { always: true } => "identity, always",
        AutoKind::Identity { always: false } if kind == DbKind::SqlServer => "identity",
        AutoKind::Identity { always: false } => "identity, by default",
        AutoKind::Serial => "serial",
        AutoKind::AutoIncrement if kind == DbKind::Sqlite => "autoincrement",
        AutoKind::AutoIncrement => "auto_increment",
        AutoKind::RowId => "rowid",
    }
}

/// A value typed into a new row, for [`insert_row`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellSet {
    pub column: String,
    /// The server's type name, as for [`CellChange`].
    pub type_name: String,
    pub value: CellValue,
}

/// The `INSERT` of one new row: only the columns given a value, so the server fills the others with
/// their defaults; with none, every column's default. `returning` names key columns for `RETURNING`
/// (PostgreSQL, SQLite, MariaDB). No trailing `;`.
pub fn insert_row(
    table: &EditTable,
    cells: &[CellSet],
    returning: &[String],
    kind: DbKind,
) -> String {
    let mut out = format!("insert into {}", table.name(kind));
    write_values(&mut out, cells, None, kind);
    if !returning.is_empty() {
        let columns: Vec<String> = returning.iter().map(|c| quoted(c, kind)).collect();
        let _ = write!(out, "\nreturning {}", columns.join(", "));
    }
    out
}

fn write_values(out: &mut String, cells: &[CellSet], output: Option<&str>, kind: DbKind) {
    if cells.is_empty() {
        if let Some(output) = output {
            out.push_str(output);
        }
        out.push_str(match kind {
            DbKind::MySql => " () values ()",
            _ => " default values",
        });
        return;
    }
    let columns: Vec<String> = cells.iter().map(|c| quoted(&c.column, kind)).collect();
    let values: Vec<String> = cells
        .iter()
        .map(|cell| literal(&cell.value, &cell.type_name, kind))
        .collect();
    let _ = write!(out, " ({})", columns.join(", "));
    if let Some(output) = output {
        out.push_str(output);
    }
    let _ = write!(out, "\nvalues ({})", values.join(", "));
}

/// A key column of a SQL Server table, for [`sqlserver_insert_read`]: its type as a definition
/// writes it (`nvarchar(40)`), and its collation when it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputKey {
    pub column: String,
    pub type_name: String,
    pub collation: Option<String>,
}

/// SQL Server: one batch that inserts the row, keeps its key with `OUTPUT … INTO`, which works on a
/// table with triggers where a bare `OUTPUT` fails, and reads the row back by that key as
/// [`read_rows`] does. `SET NOCOUNT ON` leaves the rows of the `SELECT` as the batch's only result.
/// The key is named by column and table in the `EXISTS`, so `filter` reads the table's columns.
pub fn sqlserver_insert_read(
    table: &EditTable,
    cells: &[CellSet],
    key: &[OutputKey],
    columns: &[String],
    filter: Option<&str>,
) -> String {
    let kind = DbKind::SqlServer;
    let name = table.name(kind);
    let declared: Vec<String> = key
        .iter()
        .map(|key| {
            let mut column = format!("{} {}", quoted(&key.column, kind), key.type_name);
            if let Some(collation) = &key.collation {
                let _ = write!(column, " collate {collation}");
            }
            column
        })
        .collect();
    let inserted: Vec<String> = key
        .iter()
        .map(|key| format!("inserted.{}", quoted(&key.column, kind)))
        .collect();
    let joined: Vec<String> = key
        .iter()
        .map(|key| {
            let column = quoted(&key.column, kind);
            format!("qd_k.{column} = {name}.{column}")
        })
        .collect();
    let mut out = format!(
        "set nocount on;\ndeclare @qd_k table ({});\ninsert into {name}",
        declared.join(", ")
    );
    let output = format!(" output {} into @qd_k", inserted.join(", "));
    write_values(&mut out, cells, Some(&output), kind);
    let _ = write!(
        out,
        ";\nselect {} from {name}\nwhere exists (select 1 from @qd_k qd_k where {})",
        select_list(columns, filter, kind),
        joined.join(" and ")
    );
    out
}

fn key_condition(key: &KeyValue, kind: DbKind) -> String {
    let column = quoted(&key.column, kind);
    match &key.value {
        CellValue::Null => format!("{column} is null"),
        value if is_float(&key.type_name, kind) => float_condition(&column, value, kind),
        value if kind == DbKind::SqlServer => {
            let value = sqlserver_key_literal(value, &key.type_name);
            sqlserver_condition(&column, &key.type_name, &value, true)
        }
        value => format!("{column} = {}", literal(value, &key.type_name, kind)),
    }
}

/// Beside an `N'…'`, a `varchar` column of a SQL collation is converted row by row, so the server
/// reads the whole table. Only ASCII is written without the `N`: such a literal has the database's
/// code page, where other text may become `?` and match another row.
fn sqlserver_key_literal(value: &CellValue, type_name: &str) -> String {
    match (value, base_type(type_name).as_str()) {
        (CellValue::Text(text), "char" | "varchar") if text.is_ascii() => sqlserver_string(text),
        _ => literal(value, type_name, DbKind::SqlServer),
    }
}

/// The `WHERE` text that finds the rows whose columns equal `key`: the row a foreign key points at,
/// or the rows that point at one. Each column is of the relation searched, its type and value of
/// the row at the other end. `None` when a value is `NULL`, which matches no row.
pub fn match_filter(key: &[KeyValue], kind: DbKind) -> Option<String> {
    if key.is_empty() || key.iter().any(|key| key.value == CellValue::Null) {
        return None;
    }
    let conditions: Vec<String> = key.iter().map(|key| match_condition(key, kind)).collect();
    Some(conditions.join(" and "))
}

/// Compares as a save does, with numbers bare: the user reads this text and may change it, and
/// MySQL compares a `DECIMAL` with a string as doubles.
fn match_condition(key: &KeyValue, kind: DbKind) -> String {
    let bare = matches!(kind, DbKind::Postgres | DbKind::MySql)
        && matches!(key.value, CellValue::Number(_))
        && !is_float(&key.type_name, kind);
    if bare {
        let column = quoted(&key.column, kind);
        return format!("{column} = {}", compared(&key.value, &key.type_name, kind));
    }
    key_condition(key, kind)
}

fn old_condition(change: &CellChange, kind: DbKind) -> String {
    let column = quoted(&change.column, kind);
    if change.old == CellValue::Null {
        return format!("{column} is null");
    }
    let value = literal(&change.old, &change.type_name, kind);
    match (kind, &change.old) {
        (DbKind::Sqlite, _) => format!("{column} is {value}"),
        (DbKind::SqlServer, _) => sqlserver_condition(&column, &change.type_name, &value, false),
        // Bytes compare exactly as they are; cast to utf8mb4 they need not be valid text.
        (_, CellValue::Blob(_)) => format!("{column} = {value}"),
        (DbKind::Postgres, _) if !has_equality(&change.type_name) => {
            format!("{column}::text = {value}")
        }
        (DbKind::Postgres, _) => format!("{column} = {value}"),
        (DbKind::MySql, old) if is_float(&change.type_name, kind) => {
            float_condition(&column, old, kind)
        }
        // The server's `DOUBLE` has every digit, so the number reads back exactly.
        (DbKind::MySql, _) if change.type_name.trim().eq_ignore_ascii_case("double") => {
            format!("{column} = {value}")
        }
        (DbKind::MySql, _) => format!("cast({column} as char) collate utf8mb4_bin = {value}"),
    }
}

/// A MySQL or MariaDB `FLOAT` column, by its type name in a result (`float`) or in a definition
/// (`float(7,4) unsigned`).
pub fn is_float_type(type_name: &str, kind: DbKind) -> bool {
    kind == DbKind::MySql && base_type(type_name).split(' ').next() == Some("float")
}

/// A MySQL or MariaDB `FLOAT`, which the server writes in 6 digits.
pub(crate) fn is_float(type_name: &str, kind: DbKind) -> bool {
    kind == DbKind::MySql && type_name.trim().eq_ignore_ascii_case("float")
}

/// A value read in full equals the `DOUBLE` the server makes of the column, written with every
/// digit: one row, by the key's index. Otherwise the server writes both sides: the engine writes
/// numbers as PostgreSQL does (`1e-05`), the server its own way (`0.00001`), and two rows whose
/// `FLOAT`s read the same both match.
pub(crate) fn float_condition(column: &str, value: &CellValue, kind: DbKind) -> String {
    if let CellValue::Float(text) = value
        && let Ok(float) = text.parse::<f32>()
        && float.is_finite()
    {
        return format!("{column} = {:e}", f64::from(float));
    }
    let value = literal(value, "float", kind);
    format!("cast({column} as char) collate utf8mb4_bin = cast(cast({value} as float) as char)")
}

/// SQL Server compares text in the column's collation, case-insensitive by default, so a
/// binary collation makes a change of case count. The text goes to `nvarchar` first: a `varchar`
/// of a UTF-8 collation, which arrives as `nvarchar`, would lose what code page 1252 lacks.
/// `text`, `ntext`, `xml`, `image` and `sql_variant` have no `=` with text. A number with an
/// exponent is a `float`, which a `real` does not equal. A key compares text in its own
/// collation, where it is unique, so its index finds the row.
fn sqlserver_condition(column: &str, type_name: &str, value: &str, key: bool) -> String {
    const BINARY: &str = "collate Latin1_General_100_BIN2";
    match base_type(type_name).as_str() {
        "real" => format!("{column} = cast({value} as real)"),
        "image" => format!("cast({column} as varbinary(max)) = {value}"),
        "text" | "ntext" | "xml" | "sql_variant" => {
            format!("cast({column} as nvarchar(max)) {BINARY} = {value}")
        }
        "char" | "varchar" | "nchar" | "nvarchar" | "sysname" if !key => {
            format!("cast({column} as nvarchar(max)) {BINARY} = {value}")
        }
        _ => format!("{column} = {value}"),
    }
}

/// `datetime2(7)` → `datetime2`, lower case.
pub(crate) fn base_type(type_name: &str) -> String {
    let name = type_name.trim().to_ascii_lowercase();
    name.split('(').next().unwrap_or(&name).trim().to_owned()
}

pub(crate) fn literal(value: &CellValue, type_name: &str, kind: DbKind) -> String {
    let plain_number =
        |text: &str| matches!(kind, DbKind::Sqlite | DbKind::SqlServer) && is_plain_number(text);
    match value {
        CellValue::Null => "null".to_owned(),
        CellValue::Text(text) => literal_text(text, type_name, kind),
        CellValue::Number(text) | CellValue::Float(text) if plain_number(text) => text.clone(),
        CellValue::Number(text) | CellValue::Float(text) => value_literal(text, kind),
        CellValue::Blob(bytes) => match kind {
            DbKind::Postgres => value_literal(&format!("\\x{}", hex(bytes)), kind),
            DbKind::MySql | DbKind::Sqlite => format!("X'{}'", hex(bytes)),
            DbKind::SqlServer => format!("0x{}", hex(bytes)),
        },
    }
}

pub(crate) fn literal_text(text: &str, type_name: &str, kind: DbKind) -> String {
    match kind {
        DbKind::SqlServer => value_literal(&sqlserver_date_text(text, type_name), kind),
        DbKind::MySql if is_float(type_name, kind) => {
            value_literal(mysql_float_text(text).unwrap_or(text), kind)
        }
        _ => value_literal(text, kind),
    }
}

/// The text to send for a MySQL or MariaDB `FLOAT` in place of `text`, when it needs one. The
/// server reads the text as a `DOUBLE` first: the largest `FLOAT` in its shortest digits,
/// `3.4028235e+38`, is past it as a `DOUBLE` and refused as out of range; with its last digit down
/// it reads back as the same `FLOAT`.
pub fn mysql_float_text(text: &str) -> Option<&'static str> {
    let text = text.trim();
    let largest = text.parse::<f32>().is_ok_and(|n| n.abs() == f32::MAX)
        && text
            .parse::<f64>()
            .is_ok_and(|n| n.abs() > f64::from(f32::MAX));
    match text.strip_prefix('-') {
        _ if !largest => None,
        Some(_) => Some("-3.4028234e+38"),
        None => Some("3.4028234e+38"),
    }
}

/// SQL Server reads `2024-01-02` in a `datetime` or `smalldatetime` by the session's
/// `DATEFORMAT`, so `SET LANGUAGE british` swaps day and month; `20240102` and
/// `2024-01-02T10:00:00` read the same in every language. The other date types read the dashed
/// form as ISO 8601 always.
fn sqlserver_date_text(text: &str, type_name: &str) -> String {
    if !matches!(base_type(type_name).as_str(), "datetime" | "smalldatetime") {
        return text.to_owned();
    }
    let bytes = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| {
        bytes
            .get(range)
            .is_some_and(|part| part.iter().all(u8::is_ascii_digit))
    };
    let dashed = digits(0..4)
        && bytes.get(4) == Some(&b'-')
        && digits(5..7)
        && bytes.get(7) == Some(&b'-')
        && digits(8..10);
    if !dashed {
        return text.to_owned();
    }
    match bytes.get(10) {
        None => text.replace('-', ""),
        Some(b' ' | b'T') => format!("{}T{}", &text[..10], text[11..].trim_start()),
        Some(_) => text.to_owned(),
    }
}

/// PostgreSQL types without an `=` operator, arrays of them included: the built-in ones, even
/// through an implicit cast, as the catalog of PostgreSQL 18 lists them. Any other type compares by
/// its own `=`; a user type without one makes the server refuse the save.
fn has_equality(type_name: &str) -> bool {
    const WITHOUT: [&str; 13] = [
        "json",
        "xml",
        "point",
        "line",
        "lseg",
        "box",
        "path",
        "polygon",
        "circle",
        "jsonpath",
        "pg_snapshot",
        "txid_snapshot",
        "refcursor",
    ];
    let name = type_name.trim().to_ascii_lowercase();
    let name = name.strip_prefix("pg_catalog.").unwrap_or(&name);
    let name = name.split('(').next().unwrap_or(name).trim();
    let name = name.trim_end_matches("[]").trim_start_matches('_');
    !WITHOUT.contains(&name)
}

/// `-12`, `3.5`, `1e-7`: digits SQLite reads as a number.
pub(crate) fn is_plain_number(text: &str) -> bool {
    let rest = text.strip_prefix('-').unwrap_or(text);
    let (mantissa, exponent) = match rest.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, Some(exponent)),
        None => (rest, None),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
    let exponent_ok = exponent.is_none_or(|exponent| {
        let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
        !exponent.is_empty() && digits(exponent)
    });
    !(whole.is_empty() && fraction.is_empty()) && digits(whole) && digits(fraction) && exponent_ok
}

/// `name` in the dialect's quotes, quotes inside doubled.
pub(crate) fn quoted(name: &str, kind: DbKind) -> String {
    let (open, quote) = match kind {
        DbKind::MySql => ('`', '`'),
        DbKind::Postgres | DbKind::Sqlite => ('"', '"'),
        DbKind::SqlServer => ('[', ']'),
    };
    let mut out = String::with_capacity(name.len() + 2);
    out.push(open);
    for c in name.chars() {
        if c == quote {
            out.push(quote);
        }
        out.push(c);
    }
    out.push(quote);
    out
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02X}");
    }
    out
}
