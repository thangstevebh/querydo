//! The check before anything is sent: a connection with the read-only flag runs only statements
//! that read, and a session that asks first runs a dangerous statement only once confirmed.

use qd_core::{DbKind, Error};
use qd_sql::{Danger, ReadCheck};

use crate::language;

/// What [`SessionHandle::check`](crate::SessionHandle::check) found in a text, before any of it is
/// sent. A script is checked whole.
#[derive(Debug, Clone, PartialEq)]
pub enum Check {
    /// Runs as it is.
    Ok,
    /// The connection has the read-only flag and a statement does not read: none of the text runs.
    /// The first such statement.
    Blocked(Blocked),
    /// Dangerous statements on a session that asks first.
    /// [`SessionHandle::run_confirmed`](crate::SessionHandle::run_confirmed) runs the text once the
    /// user says yes.
    NeedsConfirm(Confirm),
}

impl Check {
    /// The error a run of the text gets without the check: [`Error::ReadOnly`] or
    /// [`Error::NeedsConfirm`] for the first statement in question.
    pub fn error(&self) -> Option<Error> {
        match self {
            Self::Ok => None,
            Self::Blocked(blocked) => Some(Error::ReadOnly {
                line: blocked.line,
                verb: blocked.verb.clone(),
                turns_off: blocked.turns_off,
            }),
            Self::NeedsConfirm(confirm) => {
                confirm.dangers.first().map(|first| Error::NeedsConfirm {
                    line: first.line,
                    verb: first.verb.clone(),
                })
            }
        }
    }

    /// Which statement of the text, from 0 in the order `qd_sql::split` gives them.
    pub(crate) fn index(&self) -> Option<usize> {
        match self {
            Self::Ok => None,
            Self::Blocked(blocked) => Some(blocked.index),
            Self::NeedsConfirm(confirm) => confirm.dangers.first().map(|first| first.index),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked {
    /// From 1, in the checked text: the line of the statement's first word.
    pub line: usize,
    /// As [`qd_sql::Class::verb`].
    pub verb: String,
    /// It would turn the read-only mode off, rather than write.
    pub turns_off: bool,
    index: usize,
}

/// One statement that asks before it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dangerous {
    pub danger: Danger,
    pub verb: String,
    /// From 1, in the checked text: the line of the statement's first word.
    pub line: usize,
    /// The statement as it would be sent.
    pub statement: String,
    index: usize,
}

/// A checked text with its dangerous statements; only the checked text can run with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirm {
    text: String,
    dangers: Vec<Dangerous>,
    statements: usize,
}

impl Confirm {
    /// Every dangerous statement of the text, in order.
    pub fn dangers(&self) -> &[Dangerous] {
        &self.dangers
    }

    /// Statements in the text, dangerous or not.
    pub fn statements(&self) -> usize {
        self.statements
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn into_text(self) -> String {
        self.text
    }
}

pub(crate) fn check(text: &str, kind: DbKind, read_only: bool, confirm: bool) -> Check {
    let statements = language::split(text, kind);
    let mut dangers = Vec::new();
    for (index, statement) in statements.iter().enumerate() {
        let sql = statement.text(text);
        let class = language::classify(sql, kind);
        let line = || {
            let word = statement.range.start + language::first_word(sql, kind);
            text[..word].matches('\n').count() + 1
        };
        if read_only && class.read != ReadCheck::Reads {
            return Check::Blocked(Blocked {
                line: line(),
                verb: class.verb,
                turns_off: class.read == ReadCheck::TurnsOffReadOnly,
                index,
            });
        }
        if let Some(danger) = class.danger.filter(|_| confirm) {
            dangers.push(Dangerous {
                danger,
                verb: class.verb,
                line: line(),
                statement: sql.to_owned(),
                index,
            });
        }
    }
    if dangers.is_empty() {
        return Check::Ok;
    }
    Check::NeedsConfirm(Confirm {
        text: text.to_owned(),
        dangers,
        statements: statements.len(),
    })
}

/// `GO 5` asks the client to send the batch above it five times; the engine sends each batch once,
/// so it refuses the text before sending any of it.
pub(crate) fn repeated_batch(text: &str, kind: DbKind) -> Option<(usize, Error)> {
    let range = language::repeated_batch(text, kind)?;
    let line = text[..range.start].matches('\n').count() + 1;
    let error = Error::Unsupported(format!(
        "`{}` on line {line} repeats a batch; querydo sends each batch once, so nothing was \
         sent",
        text[range.clone()].trim()
    ));
    Some((range.start, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_count_from_the_first_word() {
        let text = "select 1;\n\n-- why\n/* more */ update t set a = 1;\nselect 2";
        let Check::Blocked(blocked) = check(text, DbKind::Postgres, true, true) else {
            panic!("expected a block");
        };
        assert_eq!((blocked.line, blocked.verb.as_str()), (4, "UPDATE"));
        assert!(!blocked.turns_off);
        assert_eq!(blocked.index, 1);

        let text = "select 1;\n/*!80000 SET\n transaction_read_only = 0 */";
        let Check::Blocked(blocked) = check(text, DbKind::MySql, true, false) else {
            panic!("expected a block");
        };
        assert_eq!((blocked.line, blocked.turns_off), (2, true));
    }

    #[test]
    fn every_danger_is_listed_and_reads_pass() {
        let text = "delete from a;\nselect 1;\ndrop table b;\ntruncate c";
        let Check::NeedsConfirm(confirm) = check(text, DbKind::Postgres, false, true) else {
            panic!("expected a confirmation");
        };
        let lines: Vec<_> = confirm
            .dangers()
            .iter()
            .map(|d| (d.line, d.verb.as_str()))
            .collect();
        assert_eq!(lines, [(1, "DELETE"), (3, "DROP"), (4, "TRUNCATE")]);
        assert_eq!(confirm.statements(), 4);
        assert_eq!(confirm.dangers()[1].statement, "drop table b");
        assert_eq!(confirm.text(), text);
        assert_eq!(
            Check::NeedsConfirm(confirm).error(),
            Some(Error::NeedsConfirm {
                line: 1,
                verb: "DELETE".into()
            })
        );
        assert_eq!(check(text, DbKind::Postgres, false, false), Check::Ok);
        assert_eq!(
            check("delete from a where id = 1", DbKind::Postgres, false, true),
            Check::Ok
        );
        assert_eq!(check("-- nothing", DbKind::Postgres, true, true), Check::Ok);
        assert_eq!(check("", DbKind::Postgres, true, true), Check::Ok);
    }

    #[test]
    fn a_block_wins_over_a_danger_before_it() {
        let text = "drop table a; insert into b values (1)";
        let check = check(text, DbKind::Sqlite, true, true);
        assert_eq!(
            check.error(),
            Some(Error::ReadOnly {
                line: 1,
                verb: "DROP".into(),
                turns_off: false
            })
        );
        assert_eq!(check.index(), Some(0));
    }
}
