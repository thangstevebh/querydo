//! What `qd points` and `qd documents` do with what they read: a table once it is whole, or the
//! output as it comes.

use std::borrow::Borrow;
use std::io::{BufWriter, Write};
use std::time::Duration;

use qd_core::{Column, Error, Row};
use qd_engine::{Engine, ExportError, ExportSummary, Outcome, Run, RunState, RunStatus};

use crate::exit::{Exit, Failure};
use crate::output::{End, Output, write_failed};
use crate::report;
use crate::signals::Signals;
use crate::table::write_table;

pub struct Reading<'a> {
    pub engine: &'a Engine,
    pub output: &'a Output,
    pub signals: &'a Signals,
    /// `--null`.
    pub null: Option<&'a str>,
    pub quiet: bool,
    /// What it reads: `point`.
    pub unit: &'static str,
}

/// A read that came to its end, or to a memory cap.
pub struct Loaded {
    pub columns: Vec<Column>,
    status: RunStatus,
}

impl Loaded {
    pub fn count(&self) -> usize {
        self.status.loaded
    }
}

impl Reading<'_> {
    pub async fn written(
        &self,
        export: impl Future<Output = Result<ExportSummary, ExportError>>,
    ) -> Result<End, Failure> {
        match self.signals.until_done(export).await {
            Ok(summary) => {
                self.status(summary.rows, summary.elapsed);
                Ok(End::done())
            }
            Err(ExportError::Write(error)) => Ok(write_failed(&error)),
            Err(ExportError::Query(error)) => Err(failed(error)),
        }
    }

    /// Reads to the end, or to a memory cap, before the first line is laid out, as `qd` lays out
    /// the rows of a statement.
    pub async fn load(&self, run: &mut Run) -> Result<Loaded, Failure> {
        run.load_all();
        let status = self.signals.until_done(run.finished()).await;
        if let RunState::Failed(error) = status.state {
            return Err(failed(error));
        }
        // Closed or cancelled under way: a table of a part would pass for the whole.
        let whole = matches!(status.state, RunState::Done | RunState::CapReached(_));
        let Some(Outcome::Rows { columns }) = status.outcome.as_ref().filter(|_| whole) else {
            return Err(failed(Error::Cancelled));
        };
        Ok(Loaded {
            columns: columns.clone(),
            status,
        })
    }

    pub fn print<R: Borrow<Row>, I: Iterator<Item = R>>(
        &self,
        loaded: &Loaded,
        rows: impl Fn() -> I,
    ) -> End {
        let mut out = BufWriter::with_capacity(64 << 10, self.output.writer());
        let null = self.null.unwrap_or("NULL");
        let stopped = || self.signals.received().is_some();
        let written = write_table(&mut out, &loaded.columns, rows, null, stopped)
            .and_then(|whole| out.flush().map(|()| whole));
        match written {
            Ok(true) => {}
            Ok(false) => return End::stop(Exit::Interrupted),
            Err(error) => return write_failed(&error),
        }
        let status = &loaded.status;
        self.status(status.loaded as u64, status.elapsed);
        if let RunState::CapReached(cap) = status.state {
            let settings = self.engine.settings();
            let line = report::cap_line(cap, settings, status.loaded, self.unit);
            eprintln!("{line}");
            return End::stop(Exit::Failed);
        }
        End::done()
    }

    fn status(&self, count: u64, elapsed: Duration) {
        if !self.quiet {
            eprintln!("{}", report::read_line(count, self.unit, elapsed));
        }
    }
}

/// What a read ended with, once its connection is closed: a signal comes before the error it
/// caused.
pub fn ended(end: Result<End, Failure>, signals: &Signals) -> Result<End, Failure> {
    match (end, signals.received()) {
        (Ok(end), _) if end.exit == Exit::BrokenPipe => Ok(end),
        (_, Some(exit)) => {
            eprintln!("cancelled");
            Ok(End::stop(exit))
        }
        (end, None) => end,
    }
}

/// The connection is opened again when the server closed it, so it can fail to open here too.
pub fn failed(error: Error) -> Failure {
    let exit = match error {
        Error::ConnectionLost { .. } | Error::Connect { .. } | Error::Tls { .. } => Exit::Connect,
        Error::FilterJson(_) => Exit::Usage,
        _ => Exit::Failed,
    };
    Failure::new(exit, error.to_string())
}
