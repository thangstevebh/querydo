use qd_core::{Error, Result};
use qd_sql::Statement;

use crate::actor::Sets;
use crate::export::{ExportError, ExportSummary, RowSink};
use crate::language;
use crate::run::{Run, RunState};
use crate::session::SessionHandle;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnError {
    Stop,
    Continue,
}

/// Statements split by `qd-sql`, run one after another on one session; every result set of a
/// statement before the next statement.
pub struct Script {
    session: SessionHandle,
    text: String,
    statements: Vec<Statement>,
    next: usize,
    on_error: OnError,
    /// The last result set handed out.
    previous: Option<Run>,
    stopped: bool,
    /// Checked whole before the first statement.
    unchecked: bool,
    /// The user said yes to its dangerous statements.
    confirmed: bool,
}

impl Script {
    pub(crate) fn new(
        session: SessionHandle,
        text: &str,
        on_error: OnError,
        confirmed: bool,
    ) -> Self {
        let statements = language::split(text, session.kind());
        Self {
            session,
            text: text.to_owned(),
            statements,
            next: 0,
            on_error,
            previous: None,
            stopped: false,
            unchecked: true,
            confirmed,
        }
    }

    /// The check of the whole script, on the first call only. A refusal stops the script with
    /// [`Script::started`] at the statement refused, though nothing ran.
    fn refused(&mut self) -> Option<Error> {
        if !std::mem::take(&mut self.unchecked) {
            return None;
        }
        if let Some((at, error)) = crate::safety::repeated_batch(&self.text, self.session.kind())
            && !self.statements.is_empty()
        {
            // At the batch `GO n` would repeat.
            let before = self
                .statements
                .iter()
                .rposition(|statement| statement.range.end <= at)
                .unwrap_or(0);
            self.next = before + 1;
            self.stopped = true;
            return Some(error);
        }
        let check = self.session.check_as(&self.text, self.confirmed);
        let error = check.error()?;
        self.next = check.index().map_or(0, |index| index + 1);
        self.stopped = true;
        Some(error)
    }

    /// The next result set of the statement before ([`Run::next_set`]), else the next statement.
    /// The run before is closed and keeps its loaded rows:
    /// [`Closed(NextResultSet)`](crate::CloseReason::NextResultSet), or
    /// [`Closed(NextStatement)`](crate::CloseReason::NextStatement) once the next statement runs.
    /// Waits for the run before to load its first batch or end, so an error in it is seen first.
    /// `None` once all ran, after a cancel, or after an error with [`OnError::Stop`].
    pub async fn next(&mut self) -> Option<Result<Run>> {
        if let Some(error) = self.refused() {
            return Some(Err(error));
        }
        if let Some(previous) = self.previous.take() {
            settle(&previous).await;
            if let Some(run) = previous.next_set().await {
                self.previous = Some(run.clone());
                return Some(Ok(run));
            }
            self.stop_after(&previous);
        }
        if self.stopped {
            return None;
        }
        let statement = self.statements.get(self.next)?;
        self.next += 1;
        match self.session.run_checked(statement.text(&self.text)).await {
            Ok(run) => {
                self.previous = Some(run.clone());
                Some(Ok(run))
            }
            Err(error) => {
                self.stopped = true;
                Some(Err(error))
            }
        }
    }

    /// Like [`Script::next`], but the result set goes down the export path
    /// ([`SessionHandle::export`]): its rows go to `sink`, never into a buffer. Each result set
    /// of a statement gets a call of its own. `None` once all ran, after a cancel, after an
    /// error with [`OnError::Stop`], or after a failed write or a lost connection.
    pub async fn next_export(
        &mut self,
        sink: Box<dyn RowSink>,
    ) -> Option<Result<ExportSummary, ExportError>> {
        if let Some(error) = self.refused() {
            return Some(Err(error.into()));
        }
        let mut sink = sink;
        if let Some(previous) = self.previous.take() {
            settle(&previous).await;
            match previous.next_export(sink).await {
                Ok((run, result)) => {
                    self.previous = Some(run);
                    self.stop_after_export(&result);
                    return Some(result);
                }
                Err(back) => {
                    sink = back;
                    self.stop_after(&previous);
                }
            }
        }
        if self.stopped {
            return None;
        }
        let statement = self.statements.get(self.next)?;
        self.next += 1;
        let (run, result) = self
            .session
            .export_sets(statement.text(&self.text), sink, Sets::Each, false)
            .await;
        self.previous = run;
        self.stop_after_export(&result);
        Some(result)
    }

    /// Before the next statement, once the run before has no next set.
    fn stop_after(&mut self, previous: &Run) {
        let state = previous.status().borrow().state.clone();
        let failed = matches!(state, RunState::Failed(_)) && self.on_error == OnError::Stop;
        if previous.cancel_requested() || state == RunState::Cancelled || failed {
            self.stopped = true;
        }
    }

    fn stop_after_export(&mut self, result: &Result<ExportSummary, ExportError>) {
        match result {
            Err(ExportError::Write(_))
            | Err(ExportError::Query(Error::Cancelled | Error::ConnectionLost { .. })) => {
                self.stopped = true
            }
            Err(ExportError::Query(_)) if self.on_error == OnError::Stop => self.stopped = true,
            _ => {}
        }
    }

    pub fn statements(&self) -> &[Statement] {
        &self.statements
    }

    /// The script as given; [`Statement::text`] cuts each statement out of it.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Statements started so far; a later result set of a statement does not count. After the
    /// check refused the script, the position of the statement refused, though none ran.
    pub fn started(&self) -> usize {
        self.next
    }
}

/// Until the run has its first batch, or ended.
async fn settle(run: &Run) {
    let _ = run
        .status()
        .wait_for(|status| status.state.is_final() || status.state == RunState::Reading)
        .await;
}
