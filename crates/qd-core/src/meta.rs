//! What the schema tree and completion show. Every name is the server's own spelling, unquoted.

use crate::DbKind;

/// A PostgreSQL schema, a MySQL or MariaDB database, a SQLite `main` or attached database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Namespace {
    pub name: String,
    /// The one unqualified names resolve to: the first schema of the search path, `DATABASE()`,
    /// `main`. At most one namespace has it.
    pub is_default: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RelationKind {
    /// Partitioned tables too; their partitions are not listed.
    Table,
    View,
    /// PostgreSQL only.
    MaterializedView,
    /// PostgreSQL only.
    ForeignTable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relation {
    pub name: String,
    pub kind: RelationKind,
    pub comment: Option<String>,
}

/// The table column behind a PostgreSQL [`ColumnOrigin::Oid`](crate::ColumnOrigin::Oid).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationColumn {
    pub namespace: String,
    pub relation: String,
    pub kind: RelationKind,
    pub column: String,
}

/// A column. The fields after `primary_key` are `None` where the database has no such thing or
/// keeps it from the user.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ColumnInfo {
    pub name: String,
    /// The server's text with modifiers, e.g. `character varying(40)`, `bigint unsigned`.
    pub type_name: String,
    pub nullable: bool,
    /// The default expression as the server writes it. `None` for identity, auto-increment and
    /// generated columns.
    pub default: Option<String>,
    pub comment: Option<String>,
    /// Part of the primary key, so a list of columns can mark it without reading the keys.
    pub primary_key: bool,
    /// The declared length of a text or binary type: characters for text, bytes for binary.
    /// `None` for `max`, for types without one, and on SQLite, which keeps only the type's text.
    pub length: Option<u32>,
    /// Digits of an exact number type, `numeric(10,2)` → 10.
    pub precision: Option<u32>,
    /// Digits after the point of an exact number type, `numeric(10,2)` → 2.
    pub scale: Option<i32>,
    /// How the database fills the column when an insert leaves it out.
    pub auto: Option<AutoKind>,
    pub generated: Option<Generated>,
    /// The collation text compares with, as the server names it. PostgreSQL names only one other
    /// than the type's default; SQLite only one the column declares (`BINARY` otherwise).
    pub collation: Option<String>,
}

impl ColumnInfo {
    /// The database fills the column itself and takes no value for it. SQL Server stamps a
    /// `rowversion`, `timestamp` in its catalog, on each write.
    pub fn is_computed(&self, kind: DbKind) -> bool {
        self.generated.is_some()
            || (kind == DbKind::SqlServer
                && matches!(self.type_name.as_str(), "timestamp" | "rowversion"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoKind {
    /// PostgreSQL `generated … as identity` (`always` or `by default`); SQL Server `identity`,
    /// with `always` false.
    Identity { always: bool },
    /// PostgreSQL: a default of `nextval(…)`.
    Serial,
    /// MySQL and MariaDB `auto_increment`; SQLite `autoincrement`.
    AutoIncrement,
    /// SQLite: the `integer primary key` of a rowid table, without `autoincrement`.
    RowId,
}

impl AutoKind {
    /// The server keeps a value given in place of the number. PostgreSQL `generated always` and
    /// SQL Server `identity` refuse one.
    pub fn takes_value(self, kind: DbKind) -> bool {
        kind != DbKind::SqlServer && self != (Self::Identity { always: true })
    }
}

/// A column the database computes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generated {
    /// `None` when the server keeps it from the user.
    pub expression: Option<String>,
    /// Kept on disk; otherwise computed when read.
    pub stored: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexInfo {
    pub name: String,
    /// Key columns in order; an expression stands in for a column where the index has one.
    pub columns: Vec<String>,
    pub unique: bool,
    pub primary: bool,
    /// The access method or kind as the server names it: `btree`, `gin`, `BTREE`, `FULLTEXT`,
    /// `NONCLUSTERED`. `None` on SQLite, which has one kind.
    pub method: Option<String>,
    /// One per key column: sorted descending.
    pub descending: Vec<bool>,
    /// Columns the index carries without sorting by them (`include`).
    pub include: Vec<String>,
    /// The `where` of a partial or filtered index.
    pub predicate: Option<String>,
    /// False when the server will not use it: PostgreSQL not valid, MySQL invisible, MariaDB
    /// ignored, SQL Server disabled.
    pub usable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyKind {
    Primary,
    Unique,
    Foreign {
        namespace: String,
        relation: String,
        columns: Vec<String>,
        /// `None` when the server does not say.
        on_delete: Option<FkAction>,
        on_update: Option<FkAction>,
        /// `None` when the key cannot be deferred, as on MySQL, MariaDB and SQL Server.
        deferrable: Option<Deferrable>,
        /// Whether the server checks writes against it: SQL Server not disabled, PostgreSQL 18
        /// enforced. `None` where it depends on the session (MySQL `foreign_key_checks`, SQLite
        /// `foreign_keys`).
        enforced: Option<bool>,
        /// Whether the rows already there were checked: PostgreSQL validated, SQL Server
        /// trusted. `None` where the database keeps no such mark.
        validated: Option<bool>,
    },
    Check {
        /// Empty when the server keeps it from the user.
        expression: String,
        /// Whether the server checks writes against it: SQL Server not disabled, PostgreSQL 18
        /// and MySQL enforced. `None` where it depends on the session (MariaDB
        /// `check_constraint_checks`, SQLite `ignore_check_constraints`).
        enforced: Option<bool>,
        /// As for a foreign key: PostgreSQL validated, SQL Server trusted.
        validated: Option<bool>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FkAction {
    NoAction,
    Restrict,
    Cascade,
    SetNull,
    SetDefault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deferrable {
    InitiallyImmediate,
    InitiallyDeferred,
}

/// A primary key, unique, foreign key or check constraint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyInfo {
    /// `None` when the database keeps no name: SQLite constraints written without `CONSTRAINT`.
    pub name: Option<String>,
    pub kind: KeyKind,
    /// The constrained columns; may be empty for a check when the server does not say.
    pub columns: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelationDetails {
    pub columns: Vec<ColumnInfo>,
    /// Primary key first, then by name.
    pub indexes: Vec<IndexInfo>,
    /// Primary key, unique, foreign, check; by name within each, unnamed last.
    pub keys: Vec<KeyInfo>,
}

/// A foreign key of another relation that points at this one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    /// `None` when the database keeps no name: SQLite constraints written without `CONSTRAINT`.
    pub name: Option<String>,
    /// Where the referencing relation lives; may differ from the referenced one's.
    pub namespace: String,
    pub relation: String,
    /// In the referencing relation.
    pub columns: Vec<String>,
    /// In this relation, in the same order.
    pub referenced: Vec<String>,
    /// `None` when the server does not say.
    pub on_delete: Option<FkAction>,
    pub on_update: Option<FkAction>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerInfo {
    pub name: String,
    pub timing: TriggerTiming,
    pub events: Vec<TriggerEvent>,
    /// Fires once per row; otherwise once per statement.
    pub row_level: bool,
    pub enabled: bool,
    /// `CREATE TRIGGER …` as the server writes it, or as querydo puts it together from the catalog
    /// on MySQL and MariaDB. `None` when the server keeps it from the user.
    pub definition: Option<String>,
    /// PostgreSQL: the function it runs, `schema.name`.
    pub function: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerTiming {
    Before,
    After,
    InsteadOf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TriggerEvent {
    Insert,
    Update,
    Delete,
    Truncate,
}

/// What Properties shows about a relation besides its columns, keys, references and triggers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelationProperties {
    /// The server's estimate, which may be far off until statistics are gathered.
    pub estimated_rows: Option<u64>,
    /// Data, indexes and the rest the relation takes on disk.
    pub total_bytes: Option<u64>,
    pub data_bytes: Option<u64>,
    pub index_bytes: Option<u64>,
    pub comment: Option<String>,
    /// ISO 8601, as the server keeps it: `2026-12-06 18:07:31`.
    pub created: Option<String>,
    pub modified: Option<String>,
    /// What only one database has, as label and value: `Owner`, `Tablespace`, `Engine`,
    /// `Next auto-increment` …
    pub extra: Vec<(String, String)>,
    /// What the server keeps from this user, so Properties can say so.
    pub limits: Vec<MetadataLimit>,
}

/// The size of one table on disk, from the same sources as [`RelationProperties`], so the tree and
/// Properties agree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TableSize {
    pub total_bytes: u64,
    pub data_bytes: u64,
    pub index_bytes: u64,
}

impl RelationProperties {
    /// The three sizes when the server gave all of them.
    pub fn size(&self) -> Option<TableSize> {
        Some(TableSize {
            total_bytes: self.total_bytes?,
            data_bytes: self.data_bytes?,
            index_bytes: self.index_bytes?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataLimit {
    /// SQL Server: definitions (triggers, computed columns, checks) are `None` without
    /// `VIEW DEFINITION`.
    DefinitionsHidden,
    /// MySQL, MariaDB: triggers are listed only with the `TRIGGER` privilege on the table, and this
    /// account does not have it.
    TriggersNeedPrivilege,
    /// MariaDB: the `ON DELETE`, `ON UPDATE` of a foreign key show only with more than `SELECT`.
    ForeignKeyRulesHidden,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_a_server_refuses_to_take() {
        for auto in [
            AutoKind::Identity { always: false },
            AutoKind::Serial,
            AutoKind::AutoIncrement,
            AutoKind::RowId,
        ] {
            for kind in DbKind::ALL {
                assert_eq!(
                    auto.takes_value(kind),
                    kind != DbKind::SqlServer,
                    "{auto:?} {kind:?}"
                );
            }
        }
        assert!(!AutoKind::Identity { always: true }.takes_value(DbKind::Postgres));
    }
}
