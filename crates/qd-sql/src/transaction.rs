use qd_core::{DbKind, TransactionStatus};

use crate::TxEffect;

/// Opens a transaction. T-SQL's `BEGIN` alone starts a block.
pub fn begin(kind: DbKind) -> &'static str {
    match kind {
        DbKind::SqlServer => "BEGIN TRANSACTION",
        DbKind::Postgres | DbKind::MySql | DbKind::Sqlite => "BEGIN",
    }
}

/// Opens a transaction that is sure to write. SQLite takes the lock to write at once, rather
/// than at the first row.
pub fn begin_to_write(kind: DbKind) -> &'static str {
    match kind {
        DbKind::Sqlite => "BEGIN IMMEDIATE",
        _ => begin(kind),
    }
}

/// Where the server opens a transaction by itself once told to: the statement that turns manual
/// commit on or off (`autocommit` of MySQL and MariaDB, `IMPLICIT_TRANSACTIONS` of SQL Server).
/// `None` where [`begin_before`] gives the `BEGIN` to send.
pub fn manual_commit(on: bool, kind: DbKind) -> Option<&'static str> {
    match (kind, on) {
        (DbKind::MySql, true) => Some("SET autocommit = 0"),
        (DbKind::MySql, false) => Some("SET autocommit = 1"),
        (DbKind::SqlServer, true) => Some("SET IMPLICIT_TRANSACTIONS ON"),
        (DbKind::SqlServer, false) => Some("SET IMPLICIT_TRANSACTIONS OFF"),
        (DbKind::Postgres | DbKind::Sqlite, _) => None,
    }
}

/// On a session that commits by hand, with no transaction open: what goes before a statement that
/// does `effect`. Nothing before `BEGIN`, `COMMIT`, savepoints or a statement that cannot run in a
/// transaction (`VACUUM`), nor where the server opens the transaction by itself
/// ([`manual_commit`]).
pub fn begin_before(effect: TxEffect, kind: DbKind) -> Option<&'static str> {
    let needs = match effect {
        TxEffect::Other => true,
        // PostgreSQL ignores it outside a transaction block.
        TxEffect::SetsNextTransaction => kind == DbKind::Postgres,
        _ => false,
    };
    (needs && manual_commit(true, kind).is_none()).then(|| begin(kind))
}

/// On a session that commits by hand: what opens the transaction of several statements to come.
/// With `IMPLICIT_TRANSACTIONS` on, SQL Server's first `UPDATE` opens it, where
/// `BEGIN TRANSACTION` would open a second one inside it.
pub fn begin_by_hand(kind: DbKind) -> Option<&'static str> {
    (kind != DbKind::SqlServer).then(|| begin(kind))
}

/// The statements of one savepoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Savepoint {
    pub set: String,
    pub back: String,
    /// Forgets the savepoint, after [`Savepoint::back`] too. SQL Server has none to forget.
    pub release: Option<String>,
}

impl Savepoint {
    /// What undoes everything since the savepoint and forgets it.
    pub fn undo(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.back.as_str()).chain(self.release.as_deref())
    }
}

/// `name` goes in unquoted.
pub fn savepoint(name: &str, kind: DbKind) -> Savepoint {
    match kind {
        DbKind::SqlServer => Savepoint {
            set: format!("SAVE TRANSACTION {name}"),
            back: format!("ROLLBACK TRANSACTION {name}"),
            release: None,
        },
        DbKind::Postgres | DbKind::MySql | DbKind::Sqlite => Savepoint {
            set: format!("SAVEPOINT {name}"),
            back: format!("ROLLBACK TO SAVEPOINT {name}"),
            release: Some(format!("RELEASE SAVEPOINT {name}")),
        },
    }
}

/// What goes around a `SELECT` so that a function in it cannot write.
#[derive(Debug, PartialEq, Eq)]
pub struct ReadGuard {
    pub open: &'static [&'static str],
    pub close: &'static [&'static str],
}

/// Inside the user's transaction. Rolling back to the savepoint turns writing on again, gives up
/// the locks of the read, and clears an error in it.
const POSTGRES_INSIDE: ReadGuard = ReadGuard {
    open: &["SAVEPOINT qd_read", "SET TRANSACTION READ ONLY"],
    close: &["ROLLBACK TO SAVEPOINT qd_read", "RELEASE SAVEPOINT qd_read"],
};

const POSTGRES: ReadGuard = ReadGuard {
    open: &["BEGIN READ ONLY"],
    close: &["COMMIT"],
};

const MYSQL: ReadGuard = ReadGuard {
    open: &["START TRANSACTION READ ONLY"],
    close: &["COMMIT"],
};

/// `None` where the text check alone holds. MySQL and MariaDB with a transaction open:
/// `START TRANSACTION` would commit it. SQLite: a `SELECT` cannot write. SQL Server: a function
/// cannot. A failed PostgreSQL transaction takes no statement at all, so the `SELECT` goes by
/// itself and gets the server's error.
pub fn read_guard(status: TransactionStatus, kind: DbKind) -> Option<&'static ReadGuard> {
    match (kind, status) {
        (DbKind::Postgres, TransactionStatus::Idle) => Some(&POSTGRES),
        (DbKind::Postgres, TransactionStatus::Active) => Some(&POSTGRES_INSIDE),
        (DbKind::MySql, TransactionStatus::Idle) => Some(&MYSQL),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_statement_by_hand_gets_a_begin_where_the_server_opens_nothing() {
        use TxEffect::{
            Begins, Ends, ImplicitCommit, NoTransaction, Other, Savepoint, SetsNextTransaction,
        };
        for kind in DbKind::ALL {
            let by_itself = manual_commit(true, kind).is_some();
            assert_eq!(by_itself, manual_commit(false, kind).is_some(), "{kind:?}");
            assert_eq!(begin_before(Other, kind).is_none(), by_itself, "{kind:?}");
            for effect in [Begins, Ends, Savepoint, ImplicitCommit, NoTransaction] {
                assert_eq!(begin_before(effect, kind), None, "{effect:?}, {kind:?}");
            }
        }
        assert_eq!(
            DbKind::ALL.map(|kind| begin_before(SetsNextTransaction, kind)),
            [Some("BEGIN"), None, None, None]
        );
    }

    #[test]
    fn going_back_to_a_savepoint_forgets_it_where_it_can() {
        let undo =
            |kind| -> Vec<String> { savepoint("a", kind).undo().map(str::to_owned).collect() };
        assert_eq!(undo(DbKind::SqlServer), ["ROLLBACK TRANSACTION a"]);
        for kind in [DbKind::Postgres, DbKind::MySql, DbKind::Sqlite] {
            assert_eq!(
                undo(kind),
                ["ROLLBACK TO SAVEPOINT a", "RELEASE SAVEPOINT a"],
                "{kind:?}"
            );
        }
    }
}
