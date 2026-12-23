//! The words of a tab's transaction: the transaction bar and what Messages says when one ends.

use std::time::Duration;

use qd_core::{DbKind, TransactionStatus};
use qd_engine::{TransactionEnd, TransactionState};
use qd_sql::TokenKind;
use rust_i18n::t;
use tokio::time::Instant;

use crate::environments;

/// "1 statement", "3 statements".
pub fn statements(count: usize) -> String {
    match count {
        1 => t!("transaction.statement_one").into(),
        count => t!("transaction.statements", count = count).into(),
    }
}

/// How long the transaction has been open: `0:53` under a minute, then `2 min`.
pub fn elapsed(time: Duration) -> String {
    match time.as_secs() {
        seconds if seconds < 60 => clock(seconds),
        seconds => t!("transaction.minutes", count = seconds / 60).into(),
    }
}

/// `0:48`, the last minute before the idle rollback.
pub fn clock(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// How long the open transaction of `state` has been open at `now`.
pub fn open_for(state: &TransactionState, now: Instant) -> Duration {
    state.opened.map_or(Duration::ZERO, |opened| {
        now.saturating_duration_since(opened)
    })
}

/// The rollback is shown counting down once it is this close.
const COUNTDOWN: Duration = Duration::from_secs(60);

/// What the bar says right of the mode.
#[derive(Debug, PartialEq, Eq)]
pub enum Bar {
    /// Manual commit, nothing open yet.
    NoneOpen,
    Open {
        text: String,
        ending_soon: bool,
    },
    Failed,
    Lost,
}

impl Bar {
    pub fn text(&self) -> String {
        match self {
            Bar::NoneOpen => t!("transaction.none_open").into(),
            Bar::Open { text, .. } => text.clone(),
            Bar::Failed => t!("transaction.failed").into(),
            Bar::Lost => t!("transaction.lost").into(),
        }
    }

    /// In the color of errors: the countdown, a failed or lost transaction.
    pub fn red(&self) -> bool {
        match self {
            Bar::NoneOpen => false,
            Bar::Open { ending_soon, .. } => *ending_soon,
            Bar::Failed | Bar::Lost => true,
        }
    }
}

/// `None` in auto-commit with nothing open: the mode says it all. `lost`: the session dropped
/// with this transaction open.
pub fn bar(state: &TransactionState, lost: bool, now: Instant) -> Option<Bar> {
    if lost {
        return matches!(state.ended, Some(TransactionEnd::Lost { .. })).then_some(Bar::Lost);
    }
    match state.status {
        TransactionStatus::Failed => Some(Bar::Failed),
        TransactionStatus::Active => {
            let mut text = t!(
                "transaction.open",
                statements = statements(state.statements),
                time = elapsed(open_for(state, now))
            )
            .to_string();
            let left = state
                .rolls_back_at
                .map(|at| at.saturating_duration_since(now))
                .filter(|left| *left <= COUNTDOWN);
            if let Some(left) = left {
                let seconds = left.as_secs() + u64::from(left.subsec_nanos() > 0);
                text = format!(
                    "{text} · {}",
                    t!("transaction.rolls_back_in", time = clock(seconds))
                );
            }
            Some(Bar::Open {
                text,
                ending_soon: left.is_some(),
            })
        }
        TransactionStatus::Idle => state.manual_commit.then_some(Bar::NoneOpen),
    }
}

/// What Messages says when a transaction ends.
#[derive(Debug, PartialEq, Eq)]
pub enum Said {
    /// A line among the statements.
    Line(String),
    /// The yellow box under them; `clock` for the idle rollback, else the warning sign.
    Warning { text: String, clock: bool },
}

/// Commit and Rollback get a line only when the app ended the transaction; a `COMMIT` the user
/// typed has its own line. A lost transaction is the error of the statement that found it.
/// `environment` names whose idle limit it was.
pub fn said(
    end: &TransactionEnd,
    by_app: bool,
    product: &str,
    environment: Option<&str>,
) -> Option<Said> {
    let line = match end {
        TransactionEnd::Committed { statements: count } if by_app => {
            t!("transaction.committed", statements = statements(*count))
        }
        TransactionEnd::RolledBack { statements: count } if by_app => {
            t!("transaction.rolled_back", statements = statements(*count))
        }
        TransactionEnd::CommitRolledBack { statements: count } => t!(
            "transaction.commit_rolled_back",
            statements = statements(*count)
        ),
        TransactionEnd::ImplicitCommit {
            statements: count,
            verb,
        } => {
            let text = t!(
                "transaction.implicit_commit",
                product = product,
                statements = statements(*count),
                verb = verb
            );
            return Some(Said::Warning {
                text: text.into(),
                clock: false,
            });
        }
        TransactionEnd::IdleRollback {
            statements: count,
            after,
        } => {
            return Some(Said::Warning {
                text: idle_rollback(*count, *after, environment),
                clock: true,
            });
        }
        _ => return None,
    };
    Some(Said::Line(line.into()))
}

fn idle_rollback(count: usize, after: Duration, environment: Option<&str>) -> String {
    let after = environments::timeout_text(Some(after));
    let whose = match environment {
        Some(name) => t!(
            "transaction.idle_environment",
            environment = name,
            after = after
        ),
        None => t!("transaction.idle_no_environment", after = after),
    };
    format!(
        "{} {whose}",
        t!(
            "transaction.idle_rollback",
            statements = statements(count),
            after = after
        )
    )
}

/// Kinds of object a statement names after its verb, as in `ALTER TABLE`.
const OBJECTS: &[&str] = &[
    "DATABASE",
    "EVENT",
    "FUNCTION",
    "INDEX",
    "PROCEDURE",
    "ROLE",
    "SCHEMA",
    "SEQUENCE",
    "SERVER",
    "TABLE",
    "TABLESPACE",
    "TRIGGER",
    "USER",
    "VIEW",
];

/// `ALTER TABLE` for `alter table t add …`: the verb the engine names, with the kind of object
/// after it when the statement has one.
pub fn statement_name(verb: &str, sql: &str, kind: DbKind) -> String {
    let words: Vec<String> = qd_sql::tokenize(sql, kind)
        .into_iter()
        .filter(|token| token.kind == TokenKind::Word)
        .map(|token| sql[token.range].to_uppercase())
        .collect();
    match words
        .iter()
        .position(|word| word == verb)
        .and_then(|at| words.get(at + 1))
    {
        Some(object) if OBJECTS.contains(&object.as_str()) => format!("{verb} {object}"),
        _ => verb.to_owned(),
    }
}

/// The red box after the statement that found the connection gone.
pub fn lost(count: usize) -> String {
    t!("transaction.lost_notice", statements = statements(count)).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(status: TransactionStatus, statements: usize) -> TransactionState {
        TransactionState {
            manual_commit: true,
            status,
            statements,
            opened: None,
            last_activity: None,
            rolls_back_at: None,
            ended: None,
        }
    }

    fn line(text: &str) -> Option<Said> {
        Some(Said::Line(text.into()))
    }

    #[test]
    fn a_statement_is_named_with_its_object() {
        let name = |verb, sql| statement_name(verb, sql, DbKind::MySql);
        assert_eq!(
            name("ALTER", "alter table orders add column carrier int"),
            "ALTER TABLE"
        );
        assert_eq!(
            name("CREATE", "/* new */ Create Index i on t(x)"),
            "CREATE INDEX"
        );
        assert_eq!(name("DROP", "drop view v"), "DROP VIEW");
        assert_eq!(name("CREATE", "create temporary table t(x int)"), "CREATE");
        assert_eq!(name("LOCK", "lock tables t write"), "LOCK");
        assert_eq!(name("ALTER", ""), "ALTER");
    }

    #[test]
    fn time_reads_in_minutes_and_seconds() {
        assert_eq!(elapsed(Duration::from_secs(0)), "0:00");
        assert_eq!(elapsed(Duration::from_secs(53)), "0:53");
        assert_eq!(elapsed(Duration::from_secs(59)), "0:59");
        assert_eq!(elapsed(Duration::from_secs(60)), "1 min");
        assert_eq!(elapsed(Duration::from_secs(150)), "2 min");
        assert_eq!(elapsed(Duration::from_secs(14 * 60 + 59)), "14 min");
        assert_eq!(clock(48), "0:48");
        assert_eq!(clock(60), "1:00");
        assert_eq!(statements(0), "0 statements");
        assert_eq!(statements(1), "1 statement");
        assert_eq!(statements(3), "3 statements");
    }

    #[test]
    fn the_bar_follows_the_server() {
        let now = Instant::now();
        let mut open = state(TransactionStatus::Active, 3);
        open.opened = Some(now - Duration::from_secs(125));
        assert_eq!(
            bar(&open, false, now),
            Some(Bar::Open {
                text: "Transaction open · 3 statements · 2 min".into(),
                ending_soon: false
            })
        );
        open.rolls_back_at = Some(now + Duration::from_secs(61));
        assert!(
            !bar(&open, false, now).unwrap().red(),
            "not the last minute"
        );
        open.rolls_back_at = Some(now + Duration::from_millis(47_200));
        let soon = bar(&open, false, now).unwrap();
        assert_eq!(
            soon.text(),
            "Transaction open · 3 statements · 2 min · rolls back in 0:48"
        );
        assert!(soon.red());
        open.rolls_back_at = Some(now + Duration::from_secs(60));
        assert_eq!(
            bar(&open, false, now).unwrap().text(),
            "Transaction open · 3 statements · 2 min · rolls back in 1:00"
        );

        let failed = bar(&state(TransactionStatus::Failed, 2), false, now).unwrap();
        assert_eq!(failed, Bar::Failed);
        assert_eq!(
            failed.text(),
            "Transaction failed · statements are ignored until Rollback"
        );
        assert!(failed.red());
        let none = bar(&state(TransactionStatus::Idle, 0), false, now).unwrap();
        assert_eq!(none.text(), "No open transaction");
        assert!(!none.red());
        let mut auto = state(TransactionStatus::Idle, 0);
        auto.manual_commit = false;
        assert_eq!(bar(&auto, false, now), None, "auto-commit, nothing open");
        auto.status = TransactionStatus::Active;
        auto.statements = 1;
        assert!(
            matches!(bar(&auto, false, now), Some(Bar::Open { .. })),
            "a BEGIN the user typed"
        );

        let mut lost = state(TransactionStatus::Idle, 0);
        lost.ended = Some(TransactionEnd::Lost { statements: 3 });
        let gone = bar(&lost, true, now).unwrap();
        assert_eq!(gone.text(), "Transaction lost · the connection dropped");
        assert!(gone.red());
        lost.ended = Some(TransactionEnd::Committed { statements: 3 });
        assert_eq!(bar(&lost, true, now), None, "lost with nothing open");
    }

    #[test]
    fn messages_say_how_it_ended() {
        let committed = TransactionEnd::Committed { statements: 3 };
        assert_eq!(
            said(&committed, true, "PostgreSQL", None),
            line("Committed 3 statements.")
        );
        assert_eq!(said(&committed, false, "PostgreSQL", None), None);
        let rolled_back = TransactionEnd::RolledBack { statements: 1 };
        assert_eq!(
            said(&rolled_back, true, "SQLite", None),
            line("Rolled back 1 statement.")
        );
        assert_eq!(said(&rolled_back, false, "SQLite", None), None);
        assert_eq!(
            said(
                &TransactionEnd::CommitRolledBack { statements: 3 },
                false,
                "PostgreSQL",
                None
            ),
            line(
                "COMMIT rolled back the transaction: a statement in it had failed (3 statements)."
            )
        );
        assert_eq!(
            said(
                &TransactionEnd::ImplicitCommit {
                    statements: 2,
                    verb: "ALTER TABLE".into()
                },
                false,
                "MySQL",
                None
            ),
            Some(Said::Warning {
                text: "MySQL committed the open transaction (2 statements) before ALTER TABLE."
                    .into(),
                clock: false
            })
        );
        assert_eq!(
            said(&TransactionEnd::Lost { statements: 2 }, true, "MySQL", None),
            None
        );
        let idle = |statements, minutes: u64, environment| {
            let end = TransactionEnd::IdleRollback {
                statements,
                after: Duration::from_secs(minutes * 60),
            };
            match said(&end, false, "PostgreSQL", environment) {
                Some(Said::Warning { text, clock: true }) => text,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(
            idle(1, 15, Some("Staging")),
            "Rolled back 1 statement after 15 min with no statement running. Staging ends idle \
             transactions after 15 min."
        );
        assert_eq!(
            idle(2, 5, None),
            "Rolled back 2 statements after 5 min with no statement running. Connections \
             without an environment end idle transactions after 5 min."
        );
        assert_eq!(
            lost(3),
            "The connection was lost while a transaction was open. The server rolled back 3 \
             statements. Run again to reconnect."
        );
    }
}
