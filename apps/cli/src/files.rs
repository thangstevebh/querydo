//! The files `qd export` and `-o … --split-rows` write: those there already, and what to say of
//! them.

use std::io;
use std::path::PathBuf;

use qd_export::{FileOptions, existing_files};

use crate::confirm::{self, Answer};
use crate::exit::{Exit, Failure};

/// Files shown before the rest is only counted.
const SHOWN: usize = 10;

/// The files already there that an export to `paths` would replace, once the user let it.
/// `nothing` says what did not happen otherwise; `None` once it is said to a user who answered no.
pub async fn ask_to_replace(
    paths: &[PathBuf],
    options: FileOptions,
    yes: bool,
    nothing: &str,
) -> Result<Option<Vec<PathBuf>>, Failure> {
    let existing = existing_files(paths, options).map_err(unreadable)?;
    if existing.is_empty() || yes {
        return Ok(Some(existing));
    }
    let (sentence, them) = match existing.len() {
        1 => ("1 file is there already".to_owned(), "it"),
        count => (format!("{count} files are there already"), "them"),
    };
    let list = list(&existing);
    let question = format!("{sentence}:\n{list}Replace {them}? [y/N] ");
    match confirm::ask_before_connect(question).await {
        Answer::Yes => Ok(Some(existing)),
        Answer::NoTerminal => Err(Failure::new(
            Exit::Failed,
            format!(
                "{sentence}; {nothing}\n{list}\
                 hint: run qd from a terminal to answer, or add --yes to replace {them} without \
                 asking"
            ),
        )),
        Answer::No | Answer::Interrupted => {
            let mut nothing = nothing.to_owned();
            nothing[..1].make_ascii_uppercase();
            eprintln!("{nothing}.");
            Ok(None)
        }
    }
}

fn unreadable(error: io::Error) -> Failure {
    Failure::new(
        Exit::Usage,
        format!("cannot look for files already there: {error}"),
    )
}

fn list(paths: &[PathBuf]) -> String {
    let mut lines: String = paths
        .iter()
        .take(SHOWN)
        .map(|path| format!("  {}\n", path.display()))
        .collect();
    if paths.len() > SHOWN {
        lines.push_str(&format!("  … and {} more\n", paths.len() - SHOWN));
    }
    lines
}

/// `Wrote orders-001.csv to orders-012.csv, 12 files`
pub fn wrote(paths: &[PathBuf]) -> Option<String> {
    let first = paths.first()?.display();
    Some(match paths {
        [_] => format!("Wrote {first}"),
        [.., last] => format!("Wrote {first} to {}, {} files", last.display(), paths.len()),
        [] => return None,
    })
}

/// The files of an earlier export, of those in `existing`, that `written` did not replace: read
/// with the new ones they would add old rows.
pub fn left_over(existing: &[PathBuf], written: &[PathBuf]) -> Option<String> {
    let left: Vec<_> = existing
        .iter()
        .filter(|path| !written.contains(path))
        .cloned()
        .collect();
    let what = match left.len() {
        0 => return None,
        1 => "1 file is left from an earlier export".to_owned(),
        count => format!("{count} files are left from an earlier export"),
    };
    Some(format!("{what}:\n{}", list(&left).trim_end()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn what_was_written() {
        assert_eq!(wrote(&[]), None);
        assert_eq!(
            wrote(&paths(&["a.csv.gz"])).as_deref(),
            Some("Wrote a.csv.gz")
        );
        assert_eq!(
            wrote(&paths(&["a-001.csv", "a-002.csv", "a-003.csv"])).as_deref(),
            Some("Wrote a-001.csv to a-003.csv, 3 files")
        );
    }

    #[test]
    fn what_an_earlier_export_left() {
        let existing = paths(&["a-001.csv", "a-002.csv", "a-003.csv"]);
        assert_eq!(left_over(&existing, &existing), None);
        assert_eq!(
            left_over(&existing, &existing[..2]).as_deref(),
            Some("1 file is left from an earlier export:\n  a-003.csv")
        );
        assert_eq!(
            left_over(&existing, &existing[..1]).as_deref(),
            Some("2 files are left from an earlier export:\n  a-002.csv\n  a-003.csv")
        );
    }

    #[test]
    fn a_long_list_is_cut() {
        let many: Vec<_> = (0..13).map(|n| PathBuf::from(format!("{n}.csv"))).collect();
        let list = list(&many);
        assert_eq!(list.lines().count(), SHOWN + 1);
        assert!(list.ends_with("  9.csv\n  … and 3 more\n"), "{list}");
    }
}
