//! `qd format`.

use std::io::{self, IsTerminal, Write};
use std::path::Path;

use qd_core::DbKind;
use qd_sql::Formatted;

use crate::connect::{self, Target};
use crate::exit::{Exit, Failure};
use crate::input;

pub fn run(
    file: Option<&Path>,
    dialect: Option<DbKind>,
    url: Option<&str>,
    conn: Option<&str>,
) -> Exit {
    match format_input(file, dialect, url, conn) {
        Ok(exit) => exit,
        Err(failure) => {
            eprintln!("error: {}", failure.message);
            failure.exit
        }
    }
}

fn format_input(
    file: Option<&Path>,
    dialect: Option<DbKind>,
    url: Option<&str>,
    conn: Option<&str>,
) -> Result<Exit, Failure> {
    let kind = dialect_of(dialect, url, conn)?;
    let input = input::read_text(
        None,
        file,
        io::stdin().is_terminal(),
        "nothing to format: give -f FILE, or pipe SQL into qd format",
    )?;
    let formatted = qd_sql::format(&input.text, kind);
    let label = input.label.as_deref().unwrap_or("<stdin>");
    for line in kept_lines(&input.text, &formatted, kind) {
        eprintln!(
            "warning: {label}:{line}: statement left as is; formatting would change its tokens"
        );
    }
    let written = (|| {
        let mut out = io::stdout().lock();
        if input.bom {
            out.write_all("\u{feff}".as_bytes())?;
        }
        out.write_all(formatted.text.as_bytes())?;
        out.flush()
    })();
    match written {
        Ok(()) => Ok(Exit::Done),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(Exit::BrokenPipe),
        Err(error) => Err(Failure::new(
            Exit::Failed,
            format!("cannot write the output: {error}"),
        )),
    }
}

/// `--dialect`, else the kind of `--conn` or `--url`, read without connecting.
fn dialect_of(
    dialect: Option<DbKind>,
    url: Option<&str>,
    conn: Option<&str>,
) -> Result<DbKind, Failure> {
    if let Some(dialect) = dialect {
        return Ok(dialect);
    }
    let target = match (conn, url) {
        (Some(name), _) => Target::Saved(name),
        (None, Some(url)) => Target::Url { url, ssh: None },
        (None, None) => {
            return Err(Failure::new(
                Exit::Usage,
                format!(
                    "give --dialect {}, or --conn or --url to take it from",
                    DbKind::ALL.map(|kind| kind.schemes()[0]).join("|")
                ),
            ));
        }
    };
    connect::kind_of(target, |message| eprintln!("warning: {message}"))
}

/// Lines of `text` where the kept statements start; `Kept::line` counts lines of the output.
fn kept_lines(text: &str, formatted: &Formatted, kind: DbKind) -> Vec<usize> {
    let statements = qd_sql::split(text, kind);
    let mut next = 0;
    let mut lines = Vec::new();
    for kept in &formatted.kept {
        let kept_text = &formatted.text[kept.range.clone()];
        // A kept statement is the input's text unchanged, and an earlier statement with the
        // same text would have been kept too, so the first match is the one.
        let Some(found) = statements[next..]
            .iter()
            .position(|statement| statement.text(text) == kept_text)
        else {
            continue;
        };
        let start = statements[next + found].range.start;
        lines.push(text[..start].matches('\n').count() + 1);
        next += found + 1;
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_statements_are_found_in_the_input() {
        let text = "select 1;\n\n\nselect a,b from t; delimiter x;\nselect 1";
        let formatted = qd_sql::format(text, DbKind::MySql);
        assert_eq!(formatted.kept.len(), 1, "{formatted:?}");
        assert_ne!(formatted.kept[0].line, 4);
        assert_eq!(kept_lines(text, &formatted, DbKind::MySql), [4]);
    }
}
