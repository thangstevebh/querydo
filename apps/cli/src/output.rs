use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use qd_engine::RowSink;
use qd_export::{CsvOptions, FileOptions, FileOutput, RowFormat, TempFiles};

use crate::cli::RowArgs;
use crate::exit::{Exit, Failure};
use crate::files;

/// How a run ended, and whether the `-o` file may appear.
pub struct End {
    pub exit: Exit,
    pub keep: bool,
}

impl End {
    pub fn done() -> Self {
        Self {
            exit: Exit::Done,
            keep: true,
        }
    }

    pub fn stop(exit: Exit) -> Self {
        Self { exit, keep: false }
    }
}

/// A closed pipe ends quietly, as for a program killed by SIGPIPE; other write errors (a full
/// disk) are reported.
pub fn write_failed(error: &io::Error) -> End {
    if error.kind() == io::ErrorKind::BrokenPipe {
        return End::stop(Exit::BrokenPipe);
    }
    eprintln!("error: cannot write the output: {error}");
    End::stop(Exit::Failed)
}

/// Standard output, or the `-o` file written through a temporary file beside it, so the file
/// appears only once every statement has run.
pub struct Output {
    target: Target,
    /// The rows go to numbered files.
    split: bool,
    written: Arc<AtomicBool>,
    bom: bool,
    /// The numbered files that were there before, which the user let this run replace.
    existing: Vec<PathBuf>,
}

enum Target {
    Stdout,
    File(FileOutput),
}

impl Output {
    /// Opens the output of `-o` and the flags beside it, once the user let it replace the files
    /// of `--split-rows` already there; `None` when they did not. `nothing` says what did not
    /// happen then.
    pub async fn ask_and_open(
        path: Option<&Path>,
        rows: &RowArgs,
        yes: bool,
        nothing: &str,
    ) -> Result<Option<Self>, Failure> {
        let options = rows.file_options_for(path);
        let mut existing = Vec::new();
        if let Some(path) = path
            && options.split_rows.is_some()
        {
            match files::ask_to_replace(&[path.to_owned()], options, yes, nothing).await? {
                Some(there) => existing = there,
                None => return Ok(None),
            }
        }
        let output = Self::open(path, options, rows.bom).map_err(|error| {
            let path = path.unwrap_or("-".as_ref()).display();
            Failure::new(Exit::Usage, format!("cannot write {path}: {error}"))
        })?;
        Ok(Some(Self { existing, ..output }))
    }

    /// `bom`: the UTF-8 byte order mark goes before the first byte of each file, once however
    /// many results it holds.
    pub fn open(path: Option<&Path>, options: FileOptions, bom: bool) -> io::Result<Self> {
        let target = match path {
            None => Target::Stdout,
            Some(path) => Target::File(FileOutput::open(
                path,
                options,
                TempFiles::default(),
                Arc::default(),
            )?),
        };
        Ok(Self {
            target,
            split: options.split_rows.is_some(),
            written: Arc::default(),
            bom,
            existing: Vec::new(),
        })
    }

    /// A new handle on the same output.
    pub fn writer(&self) -> OutWriter {
        let inner: Box<dyn Write + Send> = match &self.target {
            Target::Stdout => Box::new(io::stdout()),
            Target::File(output) => Box::new(output.writer()),
        };
        OutWriter {
            inner,
            written: Arc::clone(&self.written),
            bom: self.bom,
        }
    }

    /// The sink of one statement.
    pub fn sink(&self, format: RowFormat) -> io::Result<Box<dyn RowSink>> {
        let format = match format {
            // Written by the output, once for a whole file rather than once per result.
            RowFormat::Csv(options) => RowFormat::Csv(CsvOptions {
                bom: false,
                ..options
            }),
            format => format,
        };
        match &self.target {
            Target::File(output) if self.split => {
                let bom = self.bom;
                output.sink(Box::new(move |file| {
                    format.sink(OutWriter {
                        inner: Box::new(file),
                        written: Arc::default(),
                        bom,
                    })
                }))
            }
            _ => format.sink(self.writer()),
        }
    }

    pub fn temp_files(&self) -> TempFiles {
        match &self.target {
            Target::Stdout => TempFiles::default(),
            Target::File(output) => output.temp_files(),
        }
    }

    /// Finishes the files as `end` says, and tells what was written and what an earlier export
    /// left beside it.
    pub fn end(mut self, end: End, path: Option<&Path>, quiet: bool) -> Exit {
        let existing = std::mem::take(&mut self.existing);
        match self.finish(end.keep) {
            Ok(written) => {
                // Only what the command line does not say already.
                if !quiet
                    && written.first().map(PathBuf::as_path) != path
                    && let Some(line) = files::wrote(&written)
                {
                    eprintln!("{line}");
                }
                if !written.is_empty()
                    && let Some(line) = files::left_over(&existing, &written)
                {
                    eprintln!("warning: {line}");
                }
                end.exit
            }
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Exit::BrokenPipe,
            Err(error) => {
                eprintln!("error: cannot finish the output: {error}");
                if end.exit == Exit::Done {
                    Exit::Failed
                } else {
                    end.exit
                }
            }
        }
    }

    /// `keep`: rename the temporary files to their names, and return those; otherwise remove
    /// them and leave any file already there alone.
    pub fn finish(self, keep: bool) -> io::Result<Vec<PathBuf>> {
        match self.target {
            Target::Stdout => io::stdout().flush().map(|()| Vec::new()),
            Target::File(output) => output.finish(keep),
        }
    }
}

pub struct OutWriter {
    inner: Box<dyn Write + Send>,
    written: Arc<AtomicBool>,
    bom: bool,
}

impl Write for OutWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.bom && !self.written.swap(true, Ordering::Relaxed) {
            self.inner.write_all("\u{feff}".as_bytes())?;
        }
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::num::NonZeroU64;

    use qd_export::CsvOptions;

    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qd-cli-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn plain(path: &Path, bom: bool) -> io::Result<Output> {
        Output::open(Some(path), FileOptions::default(), bom)
    }

    #[test]
    fn the_file_appears_only_when_kept() {
        let dir = dir("keep");
        let path = dir.join("out.csv");
        let output = plain(&path, false).unwrap();
        output.writer().write_all(b"a\n").unwrap();
        output.writer().write_all(b"b\n").unwrap();
        assert!(!path.exists());
        output.finish(true).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "a\nb\n");
    }

    #[test]
    fn a_given_up_output_leaves_the_old_file_alone() {
        let dir = dir("drop");
        let path = dir.join("out.csv");
        fs::write(&path, "old").unwrap();
        let output = plain(&path, false).unwrap();
        output.writer().write_all(b"new").unwrap();
        output.finish(false).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "old");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[test]
    fn the_signal_handler_can_remove_the_temporary_file() {
        let dir = dir("signal");
        let output = plain(&dir.join("out.tsv"), false).unwrap();
        output.temp_files().remove();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        output.finish(false).unwrap();
    }

    #[test]
    fn the_bom_comes_once_before_the_first_byte() {
        let dir = dir("bom");
        let path = dir.join("out.csv");
        let output = plain(&path, true).unwrap();
        output.writer().write_all(b"").unwrap();
        output.writer().write_all(b"a\n").unwrap();
        output.writer().write_all(b"b\n").unwrap();
        output.finish(true).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "\u{feff}a\nb\n");
    }

    #[test]
    fn every_numbered_file_starts_with_the_bom() {
        let dir = dir("bom-split");
        let options = FileOptions {
            split_rows: NonZeroU64::new(1),
            ..FileOptions::default()
        };
        let output = Output::open(Some(&dir.join("out.csv")), options, true).unwrap();
        for _ in 0..2 {
            let mut sink = output.sink(RowFormat::Csv(CsvOptions::default())).unwrap();
            sink.begin(&[]).unwrap();
            sink.rows(&[vec![], vec![]]).unwrap();
            sink.finish().unwrap();
        }
        let paths = output.finish(true).unwrap();
        assert_eq!(paths.len(), 4);
        for path in paths {
            assert_eq!(fs::read_to_string(&path).unwrap(), "\u{feff}\n\n");
        }
    }
}
