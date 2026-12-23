//! The question before dangerous statements.

use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::time::Duration;

use qd_engine::Confirm;

use crate::signals::Signals;

/// Longest a statement is shown in the list, in characters.
const STATEMENT_CHARS: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Yes,
    /// `n`, an empty line, or the end of input.
    No,
    /// `/dev/tty` cannot be opened: cron, `setsid`, a CI runner.
    NoTerminal,
    Interrupted,
}

/// `the script has 2 dangerous statements and runs on orders-staging`
pub fn sentence(confirm: &Confirm, place: &str) -> String {
    let count = confirm.dangers().len();
    let noun = if count == 1 {
        "statement"
    } else {
        "statements"
    };
    format!("the script has {count} dangerous {noun} and runs on {place}")
}

/// One line per statement, as the app's question lists them: its line, what it is, the statement.
pub fn statements(confirm: &Confirm) -> String {
    let dangers = confirm.dangers();
    let lines: Vec<String> = dangers.iter().map(|d| format!("line {}", d.line)).collect();
    let titles: Vec<String> = dangers.iter().map(|d| d.danger.title()).collect();
    let line_width = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    let title_width = titles.iter().map(|t| t.chars().count()).max().unwrap_or(0);
    let mut out = String::new();
    for ((line, title), danger) in lines.iter().zip(&titles).zip(dangers) {
        let _ = writeln!(
            out,
            "  {line:<line_width$}  {title:<title_width$}  {}",
            one_line(&danger.statement)
        );
    }
    out
}

/// Whitespace as single spaces, cut to [`STATEMENT_CHARS`].
fn one_line(statement: &str) -> String {
    let words: Vec<&str> = statement.split_whitespace().collect();
    let line = words.join(" ");
    if line.chars().count() <= STATEMENT_CHARS {
        return line;
    }
    let cut: String = line.chars().take(STATEMENT_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

/// Asks on `/dev/tty`, so `qd < script.sql` still asks, as the password prompt does. Only `y`
/// or `yes` runs the script.
pub async fn ask(confirm: &Confirm, place: &str, signals: &Signals) -> Answer {
    let Ok(tty) = open_tty() else {
        return Answer::NoTerminal;
    };
    let mut sentence = sentence(confirm, place);
    sentence[..1].make_ascii_uppercase();
    let question = format!(
        "{sentence}. Nothing has run yet.\n{}Run anyway? [y/N] ",
        statements(confirm)
    );
    let reading = tokio::task::spawn_blocking(move || {
        let mut tty = tty;
        tty.write_all(question.as_bytes())?;
        tty.flush()?;
        let mut answer = String::new();
        BufReader::new(tty).read_line(&mut answer)?;
        Ok::<_, io::Error>(answer)
    });
    tokio::pin!(reading);
    loop {
        tokio::select! {
            read = &mut reading => {
                return match read {
                    Ok(Ok(answer)) if is_yes(&answer) => Answer::Yes,
                    _ => Answer::No,
                };
            }
            // The read stays blocked after Ctrl+C; the process exit ends it.
            () = tokio::time::sleep(Duration::from_millis(50)) => {
                if signals.received().is_some() {
                    if let Ok(mut tty) = open_tty() {
                        let _ = tty.write_all(b"\n");
                    }
                    return Answer::Interrupted;
                }
            }
        }
    }
}

/// Asks `question` on `/dev/tty` before a session is open. Ctrl+C there ends `qd` by the
/// signal's default action, so the answer is never [`Answer::Interrupted`].
pub async fn ask_before_connect(question: String) -> Answer {
    let Ok(tty) = open_tty() else {
        return Answer::NoTerminal;
    };
    let read = tokio::task::spawn_blocking(move || {
        let mut tty = tty;
        tty.write_all(question.as_bytes())?;
        tty.flush()?;
        let mut answer = String::new();
        BufReader::new(tty).read_line(&mut answer)?;
        Ok::<_, io::Error>(answer)
    })
    .await;
    match read {
        Ok(Ok(answer)) if is_yes(&answer) => Answer::Yes,
        _ => Answer::No,
    }
}

fn open_tty() -> io::Result<File> {
    OpenOptions::new().read(true).write(true).open("/dev/tty")
}

fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_y_or_yes_runs() {
        for answer in ["y\n", "Y\n", "yes\n", " YES \r\n"] {
            assert!(is_yes(answer), "{answer:?}");
        }
        for answer in ["", "\n", "n\n", "no\n", "yy\n", "ye\n", "sure\n"] {
            assert!(!is_yes(answer), "{answer:?}");
        }
    }

    #[test]
    fn a_long_statement_is_cut_to_one_line() {
        assert_eq!(
            one_line("delete\n  from cart_items\t;"),
            "delete from cart_items ;"
        );
        let long = format!("update t set note = '{}'", "x".repeat(80));
        let shown = one_line(&long);
        assert_eq!(shown.chars().count(), STATEMENT_CHARS);
        assert!(shown.ends_with('…'), "{shown}");
    }
}
