//! The statements of a copy of tables from one connection to another of the same kind. Structure
//! comes from the driver; rows go through [`ValueInserts`], or PostgreSQL's `COPY`.

use std::fmt::Write as _;

use qd_core::{DbKind, Row};

use crate::InsertTarget;
use crate::dump::{identity_insert, push_dump_value, table};
use crate::edit::{is_float_type, quoted, value_literal};
use crate::insert::{INSERT_BYTES, Insert, insert_head, rows_per_insert};

/// What both connections of a copy are set to before anything else, so that a value written as
/// text at one reads the same at the other.
///
/// - PostgreSQL: floats in full, dates and intervals in one form, `money` without a locale.
/// - MySQL, MariaDB: a `TIMESTAMP` is text in the session's time zone; an id of 0 would become
///   the next number; `0000-00-00` goes in where the source has it; text too long is an error,
///   never cut; names in `SHOW CREATE TABLE` are in backticks.
/// - SQLite: a foreign key does not hold back a table copied before the one it points at.
pub fn copy_settings(kind: DbKind) -> &'static [&'static str] {
    match kind {
        DbKind::Postgres => &[
            "SET DateStyle TO ISO",
            "SET IntervalStyle TO postgres",
            "SET extra_float_digits TO 1",
            "SET lc_monetary TO 'C'",
            "SET bytea_output TO hex",
        ],
        DbKind::MySql => &[
            "SET SESSION time_zone = '+00:00', sql_quote_show_create = 1, \
             sql_mode = 'NO_AUTO_VALUE_ON_ZERO,STRICT_ALL_TABLES,STRICT_TRANS_TABLES,\
             ALLOW_INVALID_DATES,NO_ENGINE_SUBSTITUTION'",
        ],
        DbKind::Sqlite => &["PRAGMA foreign_keys = OFF"],
        DbKind::SqlServer => &[],
    }
}

/// `select` of every row of a table, `columns` in order as name and declared type. MySQL and
/// MariaDB write a `FLOAT` with six digits, or with every digit as a `DOUBLE`: cast, it keeps the
/// sign of `-0`, which adding `0e0` loses, whichever protocol the session reads.
pub fn copy_select(
    namespace: &str,
    relation: &str,
    columns: &[(&str, &str)],
    kind: DbKind,
) -> String {
    let mut out = String::from("select ");
    for (index, (name, type_name)) in columns.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        let name = quoted(name, kind);
        if is_float_type(type_name, kind) {
            let _ = write!(out, "cast({name} as double)");
        } else {
            out.push_str(&name);
        }
    }
    let _ = write!(
        out,
        " from {}.{}",
        quoted(namespace, kind),
        quoted(relation, kind)
    );
    out
}

/// One row for each of `tables`, its place in the list and whether the table has a row: 1 or 0.
pub fn rows_in(namespace: &str, tables: &[&str], kind: DbKind) -> String {
    let mut out = String::new();
    for (index, name) in tables.iter().enumerate() {
        if index > 0 {
            out.push_str(" union all ");
        }
        let _ = write!(
            out,
            "select {index}, case when exists (select 1 from {}.{}) then 1 else 0 end",
            quoted(namespace, kind),
            quoted(name, kind)
        );
    }
    out
}

/// PostgreSQL: moves the sequence that numbers `column` past the values in the table, which a
/// copy wrote without asking it. It never goes back, nor out of the sequence's own range; a
/// sequence that counts down goes by the smallest value. Without a sequence nothing happens. The
/// column must hold numbers. No trailing `;`.
pub fn advance_sequence(target: &InsertTarget, column: &str) -> String {
    let kind = DbKind::Postgres;
    let name = quoted(column, kind);
    let table = table(target, kind);
    let oid = format!("{}::pg_catalog.regclass", value_literal(&table, kind));
    let attribute = format!(
        "(select attnum from pg_catalog.pg_attribute where attrelid = {oid} and attname = {})",
        value_literal(column, kind)
    );
    format!(
        "select pg_catalog.setval(s.seqrelid::pg_catalog.regclass, n.value::pg_catalog.int8) \
         from pg_catalog.pg_sequence s \
         cross join (select min({name})::pg_catalog.numeric as low, \
           max({name})::pg_catalog.numeric as high from {table}) v \
         cross join lateral (select case when s.seqincrement > 0 then v.high else v.low end \
           as value) n \
         where s.seqrelid in ( \
             select d.objid from pg_catalog.pg_depend d \
             where d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass \
               and d.refclassid = 'pg_catalog.pg_class'::pg_catalog.regclass \
               and d.refobjid = {oid} and d.refobjsubid = {attribute} and d.deptype = 'i' \
             union all \
             select d.refobjid from pg_catalog.pg_attrdef a \
             join pg_catalog.pg_depend d \
               on d.classid = 'pg_catalog.pg_attrdef'::pg_catalog.regclass and d.objid = a.oid \
             where d.refclassid = 'pg_catalog.pg_class'::pg_catalog.regclass \
               and a.adrelid = {oid} and a.adnum = {attribute}) \
           and n.value between s.seqmin and s.seqmax \
           and case when s.seqincrement > 0 \
             then n.value >= coalesce(pg_catalog.pg_sequence_last_value(s.seqrelid), s.seqstart) \
             else n.value <= coalesce(pg_catalog.pg_sequence_last_value(s.seqrelid), s.seqstart) \
             end"
    )
}

/// After a copy wrote `columns`, each a name and a type, that the target numbers itself: the
/// [`advance_sequence`] of each that holds numbers. Only PostgreSQL has a sequence to move; the
/// others number past the values written.
pub fn advance_sequences(
    target: &InsertTarget,
    columns: &[(&str, &str)],
    kind: DbKind,
) -> Vec<String> {
    if kind != DbKind::Postgres {
        return Vec::new();
    }
    columns
        .iter()
        .filter(|(_, type_name)| holds_numbers(type_name))
        .map(|(name, _)| advance_sequence(target, name))
        .collect()
}

/// Of a PostgreSQL column whose sequence [`advance_sequence`] moves.
fn holds_numbers(type_name: &str) -> bool {
    let base = type_name.split('(').next().unwrap_or("").trim();
    matches!(
        base,
        "smallint" | "integer" | "bigint" | "numeric" | "decimal" | "int2" | "int4" | "int8"
    )
}

/// What goes before and after the rows of a copy that gives values for the target's identity
/// column: SQL Server takes them only between the two. `None` where nothing is needed.
pub fn identity_writes(target: &InsertTarget, kind: DbKind) -> Option<[String; 2]> {
    (kind == DbKind::SqlServer).then(|| [true, false].map(|on| identity_insert(target, on)))
}

/// Multi-row `INSERT`s that write `rows` as they were read, one statement at a time: at most
/// [`rows_per_insert`] rows and about [`INSERT_BYTES`] each. `types` are the server's names for
/// the types the values came with. No trailing `;`.
pub struct ValueInserts<'a> {
    head: String,
    types: &'a [String],
    rows: &'a [Row],
    kind: DbKind,
    most: usize,
}

impl<'a> ValueInserts<'a> {
    pub fn new(target: &InsertTarget, types: &'a [String], rows: &'a [Row], kind: DbKind) -> Self {
        Self {
            head: insert_head(target, kind),
            types,
            rows,
            kind,
            most: rows_per_insert(kind, target.columns.len()),
        }
    }
}

impl Iterator for ValueInserts<'_> {
    type Item = Insert;

    fn next(&mut self) -> Option<Insert> {
        if self.rows.is_empty() {
            return None;
        }
        let mut sql = self.head.clone();
        let mut rows = 0;
        for row in self.rows.iter().take(self.most) {
            let start = sql.len();
            sql.push_str(if rows == 0 { "(" } else { ",\n(" });
            for (index, value) in row.iter().enumerate() {
                if index > 0 {
                    sql.push_str(", ");
                }
                let type_name = self.types.get(index).map_or("", String::as_str);
                push_dump_value(&mut sql, value, type_name, self.kind);
            }
            sql.push(')');
            if rows > 0 && sql.len() > INSERT_BYTES {
                sql.truncate(start);
                break;
            }
            rows += 1;
        }
        self.rows = &self.rows[rows..];
        Some(Insert { sql, rows })
    }
}
