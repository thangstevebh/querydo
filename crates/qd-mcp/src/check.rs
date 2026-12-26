//! `check_query`: the server reads each statement without running it, and the answer never lets
//! "not checked" pass for "right".

use qd_core::{Checked, DbError, DbKind, Unchecked};
use qd_engine::{Metadata, ScriptCheck, unchecked_text};
use qd_sql::{Statement, TokenKind};

use crate::text::one_line;
use crate::tools::{Answer, Outcome};

pub const MAX_STATEMENTS: usize = 50;

pub const NOT_RIGHT: &str = "This does not mean the statement is right.";

/// Of a database that takes no SQL: nothing is opened or sent.
pub fn no_sql(product: &str) -> Answer {
    Answer {
        text: format!(
            "NOT CHECKED: {product} takes no SQL, and querydo cannot check a {product} request \
             without running it. This does not mean the request is right."
        ),
        outcome: Outcome::NotChecked,
    }
}

/// `which` names the statement, when there are more.
pub fn lost(which: &str) -> Answer {
    Answer {
        text: format!(
            "{which}NOT CHECKED: the connection was lost. {NOT_RIGHT} Call again: querydo opens \
             the connection again."
        ),
        outcome: Outcome::NotChecked,
    }
}

/// `origin` is a number no other call under way has.
pub async fn check(metadata: &Metadata, kind: DbKind, origin: u64, text: &str) -> Answer {
    let statements = qd_sql::split(text, kind);
    let total = statements.len();
    if total == 0 {
        return Answer::error("there is no statement to check");
    }
    if total > MAX_STATEMENTS {
        return Answer::error(format!(
            "{total} statements in one call, and at most {MAX_STATEMENTS} are checked; nothing \
             was checked. Send them in parts."
        ));
    }
    let mut script = ScriptCheck::new(metadata, origin, kind);
    let mut lines = Vec::new();
    let (mut fine, mut unchecked) = (0, 0);
    let mut changes_names = None;
    for (index, statement) in statements.iter().enumerate() {
        let sql = statement.text(text);
        let number = index + 1;
        let which = if total > 1 {
            format!("Statement {number}: ")
        } else {
            String::new()
        };
        match script.next(sql).await {
            Checked::Fine | Checked::Unchecked(Unchecked::Empty) => fine += 1,
            Checked::Problem { error, .. } => {
                let number = (total > 1).then_some(number);
                lines.push(problem(text, statement, number, kind, &error));
            }
            Checked::Unchecked(Unchecked::ConnectionLost | Unchecked::NotConnected) => {
                unchecked += total - index;
                lines.push(lost(&which).text);
                if number < total {
                    lines.push(format!(
                        "NOT CHECKED either: the statements after statement {number}."
                    ));
                }
                break;
            }
            Checked::Unchecked(Unchecked::Password) => {
                unchecked += 1;
                lines.push(format!(
                    "{which}NOT CHECKED: the statement holds a password, so it was not sent to \
                     the server."
                ));
            }
            Checked::Unchecked(reason) => {
                unchecked += 1;
                let server = metadata.server();
                let product = server
                    .as_ref()
                    .map_or(kind.name(), |server| &server.product);
                let why = unchecked_text(reason, product, sql, kind);
                lines.push(format!("{which}NOT CHECKED: {why} {NOT_RIGHT}"));
            }
        }
        if changes_names.is_none() && !script.checks_names() {
            changes_names = Some(number);
        }
    }
    if fine > 0 {
        let what = match (fine, total) {
            (_, 1) => String::new(),
            (fine, total) if fine == total => format!(" in the {total} statements"),
            (1, _) => " in the other statement".to_owned(),
            (fine, _) => format!(" in the other {fine} statements"),
        };
        lines.push(format!(
            "The server found no error{what}. Nothing was run, so this does not say whether the \
             result is what you want."
        ));
    }
    if let Some(changes) = changes_names.filter(|changes| *changes < total) {
        lines.push(format!(
            "Statement {changes} creates or changes objects and nothing was run, so from \
             statement {} on only the syntax was checked, not the names.",
            changes + 1
        ));
    }
    Answer {
        text: lines.join("\n"),
        outcome: if unchecked > 0 {
            Outcome::NotChecked
        } else {
            Outcome::Ok
        },
    }
}

/// The server's error, with the place in the text the agent sent.
fn problem(
    text: &str,
    statement: &Statement,
    number: Option<usize>,
    kind: DbKind,
    error: &DbError,
) -> String {
    let sql = statement.text(text);
    let place = error.position.and_then(|position| {
        let index = usize::try_from(position).ok()?.checked_sub(1)?;
        let (at, _) = sql.char_indices().nth(index)?;
        let before = &text[..statement.range.start + at];
        let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
        Some((line_of(before), column))
    });
    let mut out = match (number, place) {
        (Some(number), Some((line, column))) => {
            format!("Statement {number}, line {line}, column {column}: error: ")
        }
        (Some(number), None) => {
            let first = statement.range.start + first_word(sql, kind);
            format!(
                "Statement {number} (line {}): error: ",
                line_of(&text[..first])
            )
        }
        (None, Some((line, column))) => format!("Line {line}, column {column}: error: "),
        (None, None) => "Error: ".to_owned(),
    };
    out.push_str(&one_line(&error.message));
    if let Some(code) = &error.code {
        out.push_str(&format!(" ({})", one_line(code)));
    }
    for (label, more) in [("DETAIL", &error.detail), ("HINT", &error.hint)] {
        if let Some(more) = more {
            out.push_str(&format!("\n  {label}: {}", one_line(more)));
        }
    }
    out
}

/// From 1: the line `before` ends on.
fn line_of(before: &str) -> usize {
    before.matches('\n').count() + 1
}

/// Where the statement's first word starts, past the comments sent with it.
fn first_word(sql: &str, kind: DbKind) -> usize {
    qd_sql::tokenize(sql, kind)
        .into_iter()
        .find(|token| {
            !matches!(
                token.kind,
                TokenKind::Whitespace | TokenKind::LineComment | TokenKind::BlockComment
            )
        })
        .map_or(0, |token| token.range.start)
}
