use std::fs;
use std::io::{self, Read};
use std::path::Path;

use crate::cli::{Cli, usage};
use crate::exit::{Exit, Failure};

/// A text to run, SQL or a pipeline, and where it came from, for error messages.
pub struct Input {
    pub text: String,
    /// `script.sql` or `<stdin>`; `None` for the text of a flag.
    pub label: Option<String>,
    /// The text started with a UTF-8 byte order mark, left out of `text`.
    pub bom: bool,
}

pub fn read(cli: &Cli, stdin_is_terminal: bool) -> Result<Input, Failure> {
    read_text(
        cli.execute.as_deref(),
        cli.file.as_deref(),
        stdin_is_terminal,
        "nothing to run: give -e SQL or -f FILE, or pipe SQL into qd",
    )
}

/// `-e` text, a file, or standard input (`-f -`, or a pipe); `nothing` is the usage error when
/// there is none of them.
pub fn read_text(
    execute: Option<&str>,
    file: Option<&Path>,
    stdin_is_terminal: bool,
    nothing: &str,
) -> Result<Input, Failure> {
    let (bytes, label) = if let Some(text) = execute {
        (text.as_bytes().to_vec(), None)
    } else if let Some(path) = file.filter(|path| *path != Path::new("-")) {
        let label = path.display().to_string();
        let bytes = fs::read(path)
            .map_err(|error| Failure::new(Exit::Usage, format!("cannot read {label}: {error}")))?;
        (bytes, Some(label))
    } else if file.is_some() || !stdin_is_terminal {
        let mut bytes = Vec::new();
        io::stdin().read_to_end(&mut bytes).map_err(|error| {
            Failure::new(Exit::Usage, format!("cannot read standard input: {error}"))
        })?;
        (bytes, Some("<stdin>".to_owned()))
    } else {
        usage(nothing.to_owned()).exit()
    };
    let text = String::from_utf8(bytes).map_err(|error| {
        let name = label.as_deref().unwrap_or("the -e text");
        Failure::new(
            Exit::Usage,
            format!(
                "{name} is not UTF-8: invalid byte at offset {}",
                error.utf8_error().valid_up_to()
            ),
        )
    })?;
    let (text, bom) = match text.strip_prefix('\u{feff}') {
        Some(rest) => (rest.to_owned(), true),
        None => (text, false),
    };
    Ok(Input { text, label, bom })
}
