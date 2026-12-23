//! Which statements write rows, told by SQLite's authorizer. `changes()` alone keeps the count of
//! the last INSERT, UPDATE or DELETE after DDL, and `total_changes()` also counts rows written by
//! triggers.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rusqlite::Connection;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Write {
    Insert,
    Update,
    Delete,
}

/// What the authorizer saw while the last statement was prepared.
#[derive(Debug, Default)]
pub struct Seen {
    schema: bool,
    write: Option<Write>,
    /// The statement is prepared only to check it: a `PRAGMA` is refused, as SQLite runs some
    /// while it prepares them (`foreign_keys`, `page_size`).
    checking: bool,
    /// A `PRAGMA` was refused while checking.
    pub pragma: bool,
}

impl Seen {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn checking() -> Self {
        Self {
            checking: true,
            ..Self::default()
        }
    }

    /// The tag (`UPDATE 3`) and rows affected of a statement that has run, given `changes()`.
    pub fn outcome(&self, changes: u64) -> (Option<String>, Option<u64>) {
        let verb = match self.write {
            Some(_) if self.schema => return (None, None),
            None => return (None, None),
            Some(Write::Insert) => "INSERT",
            Some(Write::Update) => "UPDATE",
            Some(Write::Delete) => "DELETE",
        };
        (Some(format!("{verb} {changes}")), Some(changes))
    }

    fn note(&mut self, action: &AuthAction<'_>) {
        let write = match action {
            AuthAction::Insert { table_name } if !internal(table_name) => Write::Insert,
            AuthAction::Update { table_name, .. } if !internal(table_name) => Write::Update,
            AuthAction::Delete { table_name } if !internal(table_name) => Write::Delete,
            AuthAction::CreateIndex { .. }
            | AuthAction::CreateTable { .. }
            | AuthAction::CreateTempIndex { .. }
            | AuthAction::CreateTempTable { .. }
            | AuthAction::CreateTempTrigger { .. }
            | AuthAction::CreateTempView { .. }
            | AuthAction::CreateTrigger { .. }
            | AuthAction::CreateView { .. }
            | AuthAction::CreateVtable { .. }
            | AuthAction::DropIndex { .. }
            | AuthAction::DropTable { .. }
            | AuthAction::DropTempIndex { .. }
            | AuthAction::DropTempTable { .. }
            | AuthAction::DropTempTrigger { .. }
            | AuthAction::DropTempView { .. }
            | AuthAction::DropTrigger { .. }
            | AuthAction::DropView { .. }
            | AuthAction::DropVtable { .. }
            | AuthAction::AlterTable { .. } => {
                self.schema = true;
                return;
            }
            _ => return,
        };
        self.write.get_or_insert(write);
    }
}

/// `sqlite_schema`, `sqlite_sequence` and the like: SQLite writes them for DDL and
/// AUTOINCREMENT. User tables cannot start with `sqlite_`.
fn internal(table: &str) -> bool {
    table.starts_with("sqlite_")
}

/// Installs the authorizer. It allows everything but a `PRAGMA` while checking; it only
/// records actions of the statement itself, not of the triggers and views it uses.
pub fn watch(connection: &mut Connection) -> rusqlite::Result<Arc<Mutex<Seen>>> {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let noted = seen.clone();
    connection.authorizer(Some(move |context: AuthContext<'_>| {
        let mut seen = lock(&noted);
        if seen.checking && matches!(context.action, AuthAction::Pragma { .. }) {
            seen.pragma = true;
            return Authorization::Deny;
        }
        if context.accessor.is_none() {
            seen.note(&context.action);
        }
        Authorization::Allow
    }))?;
    Ok(seen)
}

pub fn lock(seen: &Mutex<Seen>) -> MutexGuard<'_, Seen> {
    seen.lock().unwrap_or_else(PoisonError::into_inner)
}
