//! The words of the safety checks: a statement the read-only flag blocks, the server's refusal, and
//! the question before dangerous statements.

use std::ops::Range;

use qd_core::Error;
use qd_engine::{Blocked, Confirm};
use qd_sql::Danger;
use rust_i18n::t;

const READ_ONLY_FAILED: &str = "could not make the session read-only: ";
const READ_ONLY_CLOSED: &str = "querydo closed the read-only session";

/// `an UPDATE`, `a SET`.
fn with_article(verb: &str) -> String {
    match verb.chars().next() {
        None => t!("safety.a_statement").into(),
        Some(first) if "AEIOU".contains(first.to_ascii_uppercase()) => format!("an {verb}"),
        Some(_) => format!("a {verb}"),
    }
}

/// Why nothing was sent, with the line of the editor the statement starts on.
pub fn blocked(blocked: &Blocked, line: usize, script: bool) -> String {
    let what = if blocked.turns_off {
        t!("safety.turns_off", what = with_article(&blocked.verb)).into()
    } else if blocked.verb.is_empty() {
        t!("safety.not_a_read").into()
    } else {
        with_article(&blocked.verb)
    };
    if script {
        t!("safety.blocked_script", line = line, what = what).into()
    } else {
        t!("safety.blocked_one", line = line, what = what).into()
    }
}

/// The driver closed the session because the read-only mode went off from inside.
pub fn read_only_closed(error: &Error) -> bool {
    matches!(error, Error::ConnectionLost { message } if message.contains(READ_ONLY_CLOSED))
}

/// The session could not be made read-only, so the connection closed before any statement.
pub fn read_only_failed(name: &str, reason: &str) -> Option<String> {
    let rest = reason.strip_prefix(READ_ONLY_FAILED)?;
    Some(
        t!(
            "safety.read_only_failed",
            name = name,
            reason = rest.trim_end_matches('.')
        )
        .into(),
    )
}

/// One statement checked, or more.
pub fn single(confirm: &Confirm) -> bool {
    confirm.statements() == 1 && confirm.dangers().len() == 1
}

pub fn title(confirm: &Confirm) -> String {
    let dangers = confirm.dangers();
    match dangers {
        [only] if single(confirm) => t!("safety.run_title", what = only.danger.title()).into(),
        [_] => t!("safety.script_title_one").into(),
        _ => t!("safety.script_title", count = dangers.len()).into(),
    }
}

/// The sentence under the title, with `**` around the names drawn in bold.
pub fn explanation(confirm: &Confirm, place: &str) -> String {
    match confirm.dangers() {
        [only] if single(confirm) => danger(&only.danger, place),
        _ => t!(
            "safety.script_explanation",
            count = confirm.statements(),
            place = place
        )
        .into(),
    }
}

fn danger(danger: &Danger, place: &str) -> String {
    let rows = |named: &str, unnamed: &str, table: &Option<String>| match table {
        Some(table) => t!(named, table = table, place = place).to_string(),
        None => t!(unnamed, place = place).to_string(),
    };
    match danger {
        Danger::UpdateWithoutWhere { table } => {
            rows("safety.update", "safety.update_unnamed", table)
        }
        Danger::DeleteWithoutWhere { table } => {
            rows("safety.delete", "safety.delete_unnamed", table)
        }
        Danger::Truncate { table } => rows("safety.truncate", "safety.truncate_unnamed", table),
        Danger::Drop { object, name } => match (object.as_str(), name) {
            ("TABLE", Some(name)) => t!("safety.drop_table", name = name, place = place).into(),
            ("TABLE", None) => t!("safety.drop_table_unnamed", place = place).into(),
            ("", Some(name)) => t!("safety.drop_other", name = name, place = place).into(),
            ("", None) => t!("safety.drop_other_unnamed", place = place).into(),
            (object, Some(name)) => t!(
                "safety.drop",
                object = object.to_lowercase(),
                name = name,
                place = place
            )
            .into(),
            (object, None) => t!(
                "safety.drop_unnamed",
                object = object.to_lowercase(),
                place = place
            )
            .into(),
        },
        Danger::AlterDrop { name, dropped, .. } => {
            let (what, lost) = match dropped.as_str() {
                "COLUMN" => (t!("safety.dropped.column"), Some(t!("safety.lost.column"))),
                "PARTITION" => (
                    t!("safety.dropped.partition"),
                    Some(t!("safety.lost.partition")),
                ),
                "CONSTRAINT" => (t!("safety.dropped.constraint"), None),
                "DEFAULT" => (t!("safety.dropped.default"), None),
                "PRIMARY KEY" => (t!("safety.dropped.primary_key"), None),
                _ => (t!("safety.dropped.other"), None),
            };
            let sentence = match name {
                Some(name) => t!("safety.alter_drop", what = what, name = name, place = place),
                None => t!("safety.alter_drop_unnamed", what = what, place = place),
            };
            match lost {
                Some(lost) => format!("{sentence} {lost}"),
                None => sentence.into(),
            }
        }
    }
}

/// A statement as the editor shows it: the engine sends it without its `;`.
pub fn statement(sent: &str) -> String {
    format!("{};", sent.trim().trim_end_matches(';').trim_end())
}

/// The text without its `**` marks, and the ranges they held: the names drawn in bold.
pub fn bold(marked: &str) -> (String, Vec<Range<usize>>) {
    let mut text = String::with_capacity(marked.len());
    let mut ranges = Vec::new();
    for (ix, part) in marked.split("**").enumerate() {
        let start = text.len();
        text.push_str(part);
        if ix % 2 == 1 && !part.is_empty() {
            ranges.push(start..text.len());
        }
    }
    (text, ranges)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_names_lose_their_marks() {
        let (text, ranges) = bold("This deletes every row in **orders** on **orders-staging**.");
        assert_eq!(text, "This deletes every row in orders on orders-staging.");
        let names: Vec<&str> = ranges.iter().map(|range| &text[range.clone()]).collect();
        assert_eq!(names, ["orders", "orders-staging"]);
        assert_eq!(bold("no marks"), ("no marks".to_owned(), Vec::new()));
    }

    #[test]
    fn a_statement_ends_as_typed() {
        assert_eq!(statement("delete from t"), "delete from t;");
        assert_eq!(statement("  delete from t ;\n"), "delete from t;");
        assert_eq!(
            statement("update t\n   set x = 0"),
            "update t\n   set x = 0;"
        );
    }

    #[test]
    fn each_danger_says_what_it_would_do() {
        let table = |name: &str| Some(name.to_owned());
        let cases = [
            (
                Danger::UpdateWithoutWhere {
                    table: table("orders"),
                },
                "This changes every row in **orders** on **staging**.",
            ),
            (
                Danger::DeleteWithoutWhere { table: None },
                "This deletes every row in the table on **staging**.",
            ),
            (
                Danger::Truncate {
                    table: table("audit_log"),
                },
                "This deletes every row in **audit_log** on **staging**.",
            ),
            (
                Danger::Drop {
                    object: "TABLE".into(),
                    name: table("orders_backup"),
                },
                "This deletes the table **orders_backup** and its data on **staging**.",
            ),
            (
                Danger::Drop {
                    object: "MATERIALIZED VIEW".into(),
                    name: table("totals"),
                },
                "This deletes the materialized view **totals** on **staging**.",
            ),
            (
                Danger::Drop {
                    object: String::new(),
                    name: None,
                },
                "This deletes what the statement names on **staging**.",
            ),
            (
                Danger::AlterDrop {
                    object: "TABLE".into(),
                    name: table("orders"),
                    dropped: "COLUMN".into(),
                },
                "This drops a column of **orders** on **staging**. The column's data is lost.",
            ),
            (
                Danger::AlterDrop {
                    object: "TABLE".into(),
                    name: table("orders"),
                    dropped: "CONSTRAINT".into(),
                },
                "This drops a constraint of **orders** on **staging**.",
            ),
            (
                Danger::AlterDrop {
                    object: "TABLE".into(),
                    name: None,
                    dropped: "PARTITION".into(),
                },
                "This drops a partition of the table on **staging**. The partition's data is lost.",
            ),
        ];
        for (case, sentence) in cases {
            assert_eq!(danger(&case, "staging"), sentence, "{case:?}");
        }
    }

    #[test]
    fn a_read_only_open_that_failed_names_its_reason() {
        assert_eq!(
            read_only_failed(
                "billing-prod",
                "could not make the session read-only: the server still reports \
                 transaction_read_only = OFF"
            )
            .as_deref(),
            Some(
                "Could not connect to billing-prod: could not make the session read-only (the \
                 server still reports transaction_read_only = OFF). querydo closed the \
                 connection; no statement ran."
            )
        );
        assert_eq!(
            read_only_failed("x", "password authentication failed"),
            None
        );
    }
}
