use crate::DbKind;

/// What a database can do, for the engine and the shells to ask instead of comparing [`DbKind`]. It
/// has a field only where the databases differ and code asks. How a statement is written is not
/// here: that is the dialect, in `qd-sql`. How a connection gets there is
/// [`Database::reach`](crate::Database::reach).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    /// The database itself refuses writes on a read-only connection. Where it does not, only the
    /// check of the statement's text holds.
    pub enforces_read_only: bool,
    /// What users of the database call a group of tables.
    pub namespace: NamespaceKind,
    /// A connection sees more than one namespace, so tables copy between two of them.
    pub several_namespaces: bool,
    /// Several sessions can write at once.
    pub parallel_writes: bool,
    /// `CREATE TABLE` is undone with the transaction it runs in.
    pub transactional_ddl: bool,
    /// Foreign keys are checked only when the connection's `foreign_keys` option is `on`.
    pub foreign_keys_by_option: bool,
    /// Reading `FLOAT` in full can be turned off with [`EXACT_FLOATS`](crate::EXACT_FLOATS).
    pub exact_floats_option: bool,
    /// Reading the schema may wait for a lock a running `ALTER TABLE` holds.
    pub metadata_waits_for_locks: bool,
    /// What the database calls a key or a check it does not enforce: disabled.
    pub unenforced_is_disabled: bool,
    /// Triggers are listed only to accounts with a privilege on the table.
    pub triggers_need_privilege: bool,
    /// A table has an estimated number of rows only after `ANALYZE`.
    pub estimate_needs_analyze: bool,
    /// The size of a table can be read only from some builds of the database.
    pub sizes_need_build_option: bool,
    /// A result names the table column behind each of its columns. Where it does not, the server is
    /// asked about the statement.
    pub results_name_origins: bool,
    /// The column behind a column of a view is named as the one of the table under the view.
    pub origins_skip_views: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamespaceKind {
    Schema,
    Database,
}

const POSTGRES: Capabilities = Capabilities {
    enforces_read_only: true,
    namespace: NamespaceKind::Schema,
    several_namespaces: true,
    parallel_writes: true,
    transactional_ddl: true,
    foreign_keys_by_option: false,
    exact_floats_option: false,
    metadata_waits_for_locks: false,
    unenforced_is_disabled: false,
    triggers_need_privilege: false,
    estimate_needs_analyze: false,
    sizes_need_build_option: false,
    results_name_origins: true,
    origins_skip_views: false,
};

const MYSQL: Capabilities = Capabilities {
    enforces_read_only: true,
    namespace: NamespaceKind::Database,
    several_namespaces: true,
    parallel_writes: true,
    transactional_ddl: false,
    foreign_keys_by_option: false,
    exact_floats_option: true,
    metadata_waits_for_locks: true,
    unenforced_is_disabled: false,
    triggers_need_privilege: true,
    estimate_needs_analyze: false,
    sizes_need_build_option: false,
    results_name_origins: true,
    origins_skip_views: false,
};

const SQLITE: Capabilities = Capabilities {
    enforces_read_only: true,
    namespace: NamespaceKind::Database,
    several_namespaces: false,
    parallel_writes: false,
    transactional_ddl: true,
    foreign_keys_by_option: true,
    exact_floats_option: false,
    metadata_waits_for_locks: false,
    unenforced_is_disabled: false,
    triggers_need_privilege: false,
    estimate_needs_analyze: true,
    sizes_need_build_option: true,
    results_name_origins: true,
    origins_skip_views: true,
};

const SQL_SERVER: Capabilities = Capabilities {
    enforces_read_only: false,
    namespace: NamespaceKind::Schema,
    several_namespaces: true,
    parallel_writes: true,
    transactional_ddl: true,
    foreign_keys_by_option: false,
    exact_floats_option: false,
    metadata_waits_for_locks: false,
    unenforced_is_disabled: true,
    triggers_need_privilege: false,
    estimate_needs_analyze: false,
    sizes_need_build_option: false,
    results_name_origins: false,
    origins_skip_views: true,
};

impl DbKind {
    /// MySQL and MariaDB share a row: what differs between them is how statements are written.
    pub fn capabilities(self) -> Capabilities {
        match self {
            Self::Postgres => POSTGRES,
            Self::MySql => MYSQL,
            Self::Sqlite => SQLITE,
            Self::SqlServer => SQL_SERVER,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConnectionConfig, EXACT_FLOATS};

    /// Each field for PostgreSQL, MySQL and MariaDB, SQLite, SQL Server, written out by hand.
    #[test]
    fn the_table_is_what_each_database_does() {
        fn row<T>(field: impl Fn(Capabilities) -> T) -> [T; 4] {
            DbKind::ALL.map(|kind| field(kind.capabilities()))
        }
        use NamespaceKind::{Database, Schema};

        assert_eq!(
            DbKind::ALL,
            [
                DbKind::Postgres,
                DbKind::MySql,
                DbKind::Sqlite,
                DbKind::SqlServer
            ]
        );
        assert_eq!(
            row(|can| can.unenforced_is_disabled),
            [false, false, false, true]
        );
        assert_eq!(row(|can| can.enforces_read_only), [true, true, true, false]);
        assert_eq!(
            row(|can| can.namespace),
            [Schema, Database, Database, Schema]
        );
        assert_eq!(row(|can| can.several_namespaces), [true, true, false, true]);
        assert_eq!(row(|can| can.parallel_writes), [true, true, false, true]);
        assert_eq!(row(|can| can.transactional_ddl), [true, false, true, true]);
        assert_eq!(
            row(|can| can.foreign_keys_by_option),
            [false, false, true, false]
        );
        assert_eq!(
            row(|can| can.exact_floats_option),
            [false, true, false, false]
        );
        assert_eq!(
            row(|can| can.metadata_waits_for_locks),
            [false, true, false, false]
        );
        assert_eq!(
            row(|can| can.triggers_need_privilege),
            [false, true, false, false]
        );
        assert_eq!(
            row(|can| can.estimate_needs_analyze),
            [false, false, true, false]
        );
        assert_eq!(
            row(|can| can.sizes_need_build_option),
            [false, false, true, false]
        );
        assert_eq!(
            row(|can| can.results_name_origins),
            [true, true, true, false]
        );
        assert_eq!(
            row(|can| can.origins_skip_views),
            [false, false, true, true]
        );
    }

    #[test]
    fn only_a_database_with_the_option_turns_exact_floats_off() {
        for kind in DbKind::ALL {
            let mut config = ConnectionConfig::new(kind);
            assert!(config.exact_floats(), "{kind:?}");
            config.options.insert(EXACT_FLOATS.into(), "off".into());
            assert_eq!(
                config.exact_floats(),
                !kind.capabilities().exact_floats_option,
                "{kind:?}"
            );
        }
    }

    #[test]
    fn names_are_the_products() {
        assert_eq!(
            DbKind::ALL.map(DbKind::name),
            ["PostgreSQL", "MySQL", "SQLite", "SQL Server"]
        );
    }
}
