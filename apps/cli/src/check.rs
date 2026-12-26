//! `qd check`: asks the server whether each statement has an error, on the metadata connection,
//! without running any.

use std::io::{self, IsTerminal};
use std::time::Instant;

use qd_core::{Checked, DbKind, Error, Unchecked};
use qd_engine::{Metadata, ScriptCheck};
use qd_sql::Statement;

use crate::cli::CheckArgs;
use crate::connect::{self, Target};
use crate::exit::{Exit, Failure};
use crate::input::{self, Input};
use crate::{report, ssh};

pub async fn run(args: CheckArgs) -> Exit {
    match check(&args).await {
        Ok(exit) => exit,
        Err(failure) => {
            eprintln!("error: {}", failure.message);
            failure.exit
        }
    }
}

#[derive(Default)]
struct Tally {
    statements: usize,
    errors: usize,
    unchecked: usize,
    /// The connection went away; the statements from there on were not checked.
    lost: bool,
}

async fn check(args: &CheckArgs) -> Result<Exit, Failure> {
    let ssh = ssh::route(&args.ssh)?;
    let target = Target::new(args.conn.as_deref(), args.url.as_deref(), ssh.as_ref())?;
    let input = input::read_text(
        args.execute.as_deref(),
        args.file.as_deref(),
        io::stdin().is_terminal(),
        "nothing to check: give -e SQL or -f FILE, or pipe SQL into qd check",
    )?;
    let kind = connect::kind_of(target, |_| {})?;
    let statements = qd_sql::split(&input.text, kind);
    let engine = connect::engine();
    let (metadata, _) = connect::open_metadata(&engine, target, |message| {
        eprintln!("warning: {message}");
    })
    .await?;
    let started = Instant::now();
    let tally = check_each(&metadata, &input, &statements, kind).await;
    let _ = metadata.close().await;
    if tally.lost {
        return Ok(Exit::Connect);
    }
    if !args.quiet {
        eprintln!("{}", summary(&tally, started.elapsed()));
    }
    Ok(if tally.errors > 0 {
        Exit::Failed
    } else if tally.unchecked > 0 {
        Exit::Usage
    } else {
        Exit::Done
    })
}

async fn check_each(
    metadata: &Metadata,
    input: &Input,
    statements: &[Statement],
    kind: DbKind,
) -> Tally {
    let mut tally = Tally::default();
    let mut script = ScriptCheck::new(metadata, 0, kind);
    for statement in statements {
        let sql = statement.text(&input.text);
        let checked = script.next(sql).await;
        if !matches!(checked, Checked::Unchecked(Unchecked::Empty)) {
            tally.statements += 1;
        }
        match checked {
            Checked::Fine | Checked::Unchecked(Unchecked::Empty) => {}
            Checked::Problem { error, .. } => {
                tally.errors += 1;
                let error = Error::Database(error);
                eprintln!(
                    "{}",
                    report::statement_error(input, statement.range.clone(), &error)
                );
            }
            Checked::Unchecked(Unchecked::ConnectionLost) => {
                eprintln!(
                    "{}",
                    report::result_error(
                        input,
                        statement.range.clone(),
                        "connection lost; the statements from here on were not checked",
                    )
                );
                tally.lost = true;
                break;
            }
            Checked::Unchecked(reason) => {
                tally.unchecked += 1;
                let product = metadata.server().map(|server| server.product);
                let product = product.as_deref().unwrap_or(kind.name());
                let why = qd_engine::unchecked_text(reason, product, sql, kind);
                eprintln!("{}", not_checked_line(input, statement, kind, &why));
            }
        }
    }
    tally
}

fn not_checked_line(input: &Input, statement: &Statement, kind: DbKind, why: &str) -> String {
    match &input.label {
        Some(label) => format!(
            "{label}:{}: not checked: {why}",
            report::first_word_line(&input.text, statement, kind)
        ),
        None => format!("not checked: {why}"),
    }
}

fn summary(tally: &Tally, elapsed: std::time::Duration) -> String {
    let plural =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut parts = vec![plural(tally.errors, "error", "errors")];
    if tally.unchecked > 0 {
        parts.push(format!("{} not checked", tally.unchecked));
    }
    format!(
        "{}: {} ({})",
        plural(tally.statements, "statement", "statements"),
        parts.join(", "),
        report::elapsed_text(elapsed)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_counts_what_matters() {
        let line = |statements, errors, unchecked| {
            summary(
                &Tally {
                    statements,
                    errors,
                    unchecked,
                    lost: false,
                },
                std::time::Duration::from_millis(35),
            )
        };
        assert_eq!(line(3, 0, 0), "3 statements: 0 errors (35 ms)");
        assert_eq!(line(1, 1, 0), "1 statement: 1 error (35 ms)");
        assert_eq!(
            line(12, 1, 2),
            "12 statements: 1 error, 2 not checked (35 ms)"
        );
    }
}
