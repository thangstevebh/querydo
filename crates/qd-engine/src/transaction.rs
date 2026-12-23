//! The session's transaction as the transaction bar shows it: the status after each statement, how
//! many statements the open transaction holds, and how the last one ended.

use std::time::Duration;

use qd_core::TransactionStatus;
use qd_sql::{Class, TxEffect};
use tokio::time::Instant;

/// [`SessionHandle::transaction`](crate::SessionHandle::transaction) sends a new value when a
/// statement goes into the open transaction, after every statement, `COMMIT` and `ROLLBACK`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransactionState {
    /// The engine opens a transaction before the first statement that needs one.
    pub manual_commit: bool,
    /// As the server reported it after the last statement.
    pub status: TransactionStatus,
    /// Statements sent in the open transaction; `BEGIN`, `COMMIT`, `ROLLBACK`, savepoints and
    /// `SET TRANSACTION` do not count. 0 when none is open.
    pub statements: usize,
    /// When the open transaction began.
    pub opened: Option<Instant>,
    /// When the last statement in the open transaction ended, or its result was last read.
    pub last_activity: Option<Instant>,
    /// When the engine rolls the open transaction back if nothing runs before.
    pub rolls_back_at: Option<Instant>,
    /// How the last transaction ended; `None` again once another one opens.
    pub ended: Option<TransactionEnd>,
}

/// Each carries the statements the transaction held, as [`TransactionState::statements`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransactionEnd {
    /// [`SessionHandle::commit`](crate::SessionHandle::commit), or a `COMMIT` the user ran.
    Committed { statements: usize },
    /// [`SessionHandle::rollback`](crate::SessionHandle::rollback), a `ROLLBACK` the user ran,
    /// or a failed statement after which the server rolled back (a MySQL deadlock).
    RolledBack { statements: usize },
    /// `COMMIT` of a failed transaction: PostgreSQL rolls it back.
    CommitRolledBack { statements: usize },
    /// A statement that ended it without being a `COMMIT`: MySQL DDL commits the open
    /// transaction before it runs. `verb` names it, as [`qd_sql::Class::verb`].
    ImplicitCommit { statements: usize, verb: String },
    /// Nothing ran for [`SessionOptions::idle_rollback`](crate::SessionOptions::idle_rollback).
    IdleRollback { statements: usize, after: Duration },
    /// The connection dropped; the server rolled it back.
    Lost { statements: usize },
}

impl TransactionState {
    pub(crate) fn new(manual_commit: bool, status: TransactionStatus) -> Self {
        Self {
            manual_commit,
            status,
            statements: 0,
            opened: None,
            last_activity: None,
            rolls_back_at: None,
            ended: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.status != TransactionStatus::Idle
    }

    /// A statement the user sent went to the server. In an open transaction it counts from
    /// now, so one still reading its rows is not left out of the count. A statement that
    /// commits the open transaction before it runs (MySQL DDL) is not part of it. Whether it was
    /// counted goes to [`Self::after_statement`].
    pub(crate) fn sent(&mut self, class: &Class) -> bool {
        let counted = self.is_open()
            && counts(class.transaction)
            && class.transaction != TxEffect::ImplicitCommit;
        if counted {
            self.statements += 1;
        }
        counted
    }

    /// The statement [`Self::sent`] counted lost the connection before the server answered.
    pub(crate) fn unsent(&mut self) {
        self.statements = self.statements.saturating_sub(1);
    }

    /// After a statement the user sent, whether or not it failed; `now` is what the server
    /// reports after it. `counted`: [`Self::sent`] counted it already.
    pub(crate) fn after_statement(
        &mut self,
        class: &Class,
        failed: bool,
        counted: bool,
        now: TransactionStatus,
        at: Instant,
        idle_rollback: Option<Duration>,
    ) {
        let before = self.status;
        if before == TransactionStatus::Idle && now != TransactionStatus::Idle {
            self.open(at);
        }
        if now != TransactionStatus::Idle {
            if counts(class.transaction) && !counted {
                self.statements += 1;
            }
            self.status = now;
            self.touch(at, idle_rollback);
        } else if before != TransactionStatus::Idle {
            let statements = self.statements;
            let end = if failed {
                TransactionEnd::RolledBack { statements }
            } else if class.transaction == TxEffect::Ends {
                match class.verb.as_str() {
                    "ROLLBACK" | "ABORT" => TransactionEnd::RolledBack { statements },
                    _ if before == TransactionStatus::Failed => {
                        TransactionEnd::CommitRolledBack { statements }
                    }
                    _ => TransactionEnd::Committed { statements },
                }
            } else {
                TransactionEnd::ImplicitCommit {
                    statements,
                    verb: class.verb.clone(),
                }
            };
            self.end(end);
        }
    }

    /// The engine sent `BEGIN` for manual commit.
    pub(crate) fn begun(
        &mut self,
        now: TransactionStatus,
        at: Instant,
        idle_rollback: Option<Duration>,
    ) {
        self.open(at);
        self.status = now;
        self.touch(at, idle_rollback);
    }

    /// Rows of the open result were read: the idle rollback counts from here.
    pub(crate) fn touch(&mut self, at: Instant, idle_rollback: Option<Duration>) {
        if self.is_open() {
            self.last_activity = Some(at);
            self.rolls_back_at = idle_rollback.map(|limit| at + limit);
        }
    }

    pub(crate) fn end(&mut self, end: TransactionEnd) {
        self.status = TransactionStatus::Idle;
        self.statements = 0;
        self.opened = None;
        self.last_activity = None;
        self.rolls_back_at = None;
        self.ended = Some(end);
    }

    fn open(&mut self, at: Instant) {
        self.statements = 0;
        self.opened = Some(at);
        self.ended = None;
    }
}

fn counts(effect: TxEffect) -> bool {
    !matches!(
        effect,
        TxEffect::Begins | TxEffect::Ends | TxEffect::Savepoint | TxEffect::SetsNextTransaction
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use TransactionStatus::{Active, Failed, Idle};
    use qd_core::DbKind;

    fn class(sql: &str, kind: DbKind) -> Class {
        qd_sql::classify(sql, kind)
    }

    /// As the actor runs a statement the user sent: counted when it goes, then the status the
    /// server reports after it.
    fn ran(
        state: &mut TransactionState,
        class: &Class,
        failed: bool,
        now: TransactionStatus,
        at: Instant,
        idle_rollback: Option<Duration>,
    ) {
        let counted = state.sent(class);
        state.after_statement(class, failed, counted, now, at, idle_rollback);
    }

    #[test]
    fn counts_and_ends_follow_the_statements() {
        let at = Instant::now();
        let limit = Some(Duration::from_secs(300));
        let pg = DbKind::Postgres;
        let mut state = TransactionState::new(false, Idle);
        ran(&mut state, &class("select 1", pg), false, Idle, at, limit);
        assert_eq!(state, TransactionState::new(false, Idle));

        ran(&mut state, &class("begin", pg), false, Active, at, limit);
        assert_eq!((state.statements, state.opened), (0, Some(at)));
        assert_eq!(state.rolls_back_at, Some(at + Duration::from_secs(300)));
        let later = at + Duration::from_secs(10);
        let update = class("update t set a = 1", pg);
        ran(&mut state, &update, false, Active, later, limit);
        ran(
            &mut state,
            &class("savepoint a", pg),
            false,
            Active,
            later,
            limit,
        );
        ran(&mut state, &class("selec", pg), true, Failed, later, limit);
        assert_eq!((state.status, state.statements), (Failed, 2));
        assert_eq!(state.last_activity, Some(later));
        ran(&mut state, &class("commit", pg), false, Idle, later, limit);
        assert_eq!(
            state.ended,
            Some(TransactionEnd::CommitRolledBack { statements: 2 })
        );
        assert_eq!(
            (state.statements, state.opened, state.rolls_back_at),
            (0, None, None)
        );

        let start = class("start transaction", pg);
        ran(&mut state, &start, false, Active, at, None);
        assert_eq!((&state.ended, state.rolls_back_at), (&None, None));
        ran(
            &mut state,
            &class("delete from t", pg),
            false,
            Active,
            at,
            None,
        );
        ran(&mut state, &class("ROLLBACK", pg), false, Idle, at, None);
        assert_eq!(
            state.ended,
            Some(TransactionEnd::RolledBack { statements: 1 })
        );
        ran(&mut state, &class("begin", pg), false, Active, at, None);
        ran(&mut state, &class("end", pg), false, Idle, at, None);
        assert_eq!(
            state.ended,
            Some(TransactionEnd::Committed { statements: 0 })
        );
    }

    #[test]
    fn mysql_ends_without_a_commit() {
        let at = Instant::now();
        let my = DbKind::MySql;
        let mut state = TransactionState::new(true, Idle);
        let insert = class("insert into t values (1)", my);
        ran(&mut state, &insert, false, Active, at, None);
        assert_eq!(state.statements, 1);
        ran(
            &mut state,
            &class("update t set a = 2", my),
            false,
            Active,
            at,
            None,
        );
        let alter = class("alter table t add b int", my);
        ran(&mut state, &alter, false, Idle, at, None);
        assert_eq!(
            state.ended,
            Some(TransactionEnd::ImplicitCommit {
                statements: 2,
                verb: "ALTER".into()
            })
        );
        ran(
            &mut state,
            &class("update t set a = 3", my),
            false,
            Active,
            at,
            None,
        );
        // A deadlock: the server rolled back the transaction the failed statement was sent in.
        ran(
            &mut state,
            &class("update t set a = 4", my),
            true,
            Idle,
            at,
            None,
        );
        assert_eq!(
            state.ended,
            Some(TransactionEnd::RolledBack { statements: 2 })
        );
    }

    #[test]
    fn a_statement_counts_from_when_it_is_sent() {
        let at = Instant::now();
        let pg = DbKind::Postgres;
        let mut state = TransactionState::new(true, Idle);
        let select = class("select n from generate_series(1, 1000000) n", pg);
        assert!(!state.sent(&select), "no transaction is open");
        assert_eq!(state.statements, 0);

        state.begun(Active, at, None);
        assert!(state.sent(&select));
        assert_eq!(state.statements, 1, "still reading its rows");
        state.after_statement(&select, false, true, Active, at, None);
        assert_eq!(state.statements, 1, "not counted twice");

        for sql in [
            "begin",
            "commit",
            "rollback",
            "savepoint a",
            "release savepoint a",
            "rollback to savepoint a",
            "set transaction isolation level serializable",
        ] {
            assert!(!state.sent(&class(sql, pg)), "{sql}");
        }
        assert_eq!(state.statements, 1);

        let wrong = class("selec", pg);
        assert!(state.sent(&wrong));
        state.after_statement(&wrong, true, true, Failed, at, None);
        assert_eq!((state.status, state.statements), (Failed, 2));

        assert!(state.sent(&select));
        state.unsent();
        assert_eq!(state.statements, 2, "lost before the server answered");
    }

    #[test]
    fn a_statement_that_commits_first_is_not_counted_when_sent() {
        let at = Instant::now();
        let my = DbKind::MySql;
        let mut state = TransactionState::new(true, Idle);
        ran(
            &mut state,
            &class("insert into t values (1)", my),
            false,
            Active,
            at,
            None,
        );
        for sql in [
            "create table u (a int)",
            "set autocommit = 1",
            "lock tables t read",
        ] {
            assert!(!state.sent(&class(sql, my)), "{sql}");
        }
        assert_eq!(state.statements, 1);
        let select = class("select * from t", my);
        assert!(state.sent(&select));
        assert_eq!(state.statements, 2);
    }
}
