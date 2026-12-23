//! What a check of a statement before it runs found.

use crate::DbError;

/// The answer of a check: the server read the statement without running it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checked {
    /// The server found nothing wrong.
    Fine,
    /// The server's error, as a run would report it. `missing_name`: it names a table, column,
    /// function, procedure or schema the server does not have, which the tab's own session may
    /// have.
    Problem {
        error: DbError,
        missing_name: bool,
    },
    Unchecked(Unchecked),
}

/// Why a statement was not checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Unchecked {
    /// The server cannot check this kind of statement without running it: MySQL `USE`,
    /// `BEGIN`, `CREATE PROCEDURE` and others (errors 1295, 1461).
    NotPreparable,
    /// The metadata connection is not open; a check never opens it.
    NotConnected,
    /// The server took longer than the check's limit.
    TimedOut,
    /// Longer than the check sends.
    TooLong,
    /// The statement contains a password, so it is not sent before it runs.
    Password,
    /// Empty, or comments only.
    Empty,
    /// The driver cannot check statements.
    Unsupported,
    /// The metadata connection went while the check ran.
    ConnectionLost,
    /// A newer check from the same place took its turn before it ran.
    Replaced,
    /// The check failed in a way that says nothing about the statement.
    Failed,
}
