//! What the result area of a tab holds: the Result tabs, one per result set with rows, and the
//! lines of Messages; and how each state is worded.

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::table::{TableEvent, TableState};
use gpui_kit::*;
use qd_core::{DbKind, Error};
use qd_engine::{CloseReason, MemoryCap, Outcome, ResultBuffer, Run, RunState, RunStatus};
use rust_i18n::t;

use crate::connect;
use crate::connection_dialog::Field;
use crate::grid::ResultGrid;
use crate::pins::PinName;
use crate::result_find::ResultFind;
use crate::safety;
use crate::transaction;
use crate::ui::Tone;

/// Messages keeps this many lines; older ones go.
const KEPT_LINES: usize = 1000;
/// The head of a statement in Messages and in the tooltip of a Result tab.
const HEAD_CHARS: usize = 160;
/// A Result tab shows this much of its name; its tooltip has all of it.
const NAME_CHARS: usize = 32;

/// What ran, as the editor had it, for Run Again, Go to Error and the lines of Messages.
#[derive(Clone, Debug)]
pub struct Source {
    pub text: String,
    /// Where the text was in the editor, and the editor's version then.
    pub at: Option<(Range<usize>, u64)>,
}

impl Source {
    /// The head without the comments before the statement's first word.
    pub fn head(&self, kind: DbKind) -> SharedString {
        match qd_sql::statement_body(&self.text, kind) {
            "" => head(&self.text),
            body => head(body),
        }
    }
}

/// One line of the statement: whitespace runs become one space.
pub fn head(text: &str) -> SharedString {
    let mut out = String::new();
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        if out.chars().count() > HEAD_CHARS {
            break;
        }
    }
    let mut cut: String = out.chars().take(HEAD_CHARS).collect();
    if cut.len() < out.len() {
        cut.push('…');
    }
    cut.into()
}

/// Why an earlier result is closed, in the app's words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClosedBy {
    Statement(usize),
    ResultSet(usize),
    /// Saving edited cells ran on the session.
    Save,
    /// An export ran the statement again on the session.
    Export,
}

/// A Result tab before it has a run, or the run it shows.
pub enum Phase {
    Connecting(SharedString),
    Sent,
    /// No run: the session could not open, or the statement was not sent.
    Failed(SharedString),
    Run(Run),
}

pub struct Slot {
    pub id: u64,
    /// The statement run that made it; Run Again replaces every slot of a group.
    pub group: u64,
    /// `None` while it is the only Result tab ("Result"). Counts the tabs not pinned.
    pub number: Option<usize>,
    /// From the `-- name:` line above its statement, with ` (2)` after a name an earlier tab of the
    /// run has.
    pub name: Option<SharedString>,
    /// The time of day its statement ran, which a pinned tab shows after its name.
    pub ran_at: SharedString,
    /// Pinned, in the order of pinning: a run keeps it, and its title, at the front.
    pub pinned: Option<u64>,
    pub source: Source,
    /// The line number in Messages of the statement that made it.
    pub statement: usize,
    pub phase: Phase,
    pub status: Option<RunStatus>,
    pub started: Instant,
    pub closed_by: Option<ClosedBy>,
    /// The idle limit of the session it was read on: the environment's.
    pub idle_close: Option<Duration>,
    pub table: Option<Entity<TableState<ResultGrid>>>,
    /// Find in this Result tab, from its first `⌘F`.
    pub find: Option<Entity<ResultFind>>,
    /// Which result of its run it is, from 0: the pins of the result at this place in the run
    /// before are for it. The number of the tab changes when another closes; this does not.
    pub place: usize,
    /// The session its run was read on, counted by the tab: an export runs the statement again only
    /// on that one.
    pub session: u64,
    pub(crate) watch: Option<Task<()>>,
    pub(crate) _events: Option<Subscription>,
}

/// The rows go on the freeing thread: a million of them hold the main thread for over 100 ms.
impl Drop for Slot {
    fn drop(&mut self) {
        if let Phase::Run(run) = std::mem::replace(&mut self.phase, Phase::Sent) {
            let buffer = run.buffer().clone();
            drop(run);
            crate::free::later(buffer);
        }
    }
}

impl Slot {
    pub fn new(
        id: u64,
        group: u64,
        source: Source,
        statement: usize,
        idle_close: Option<Duration>,
    ) -> Self {
        Self {
            id,
            group,
            number: None,
            name: None,
            ran_at: chrono::Local::now().format("%H:%M").to_string().into(),
            pinned: None,
            source,
            statement,
            phase: Phase::Sent,
            status: None,
            started: Instant::now(),
            closed_by: None,
            idle_close,
            table: None,
            find: None,
            place: 0,
            session: 0,
            watch: None,
            _events: None,
        }
    }

    pub fn title(&self) -> SharedString {
        if let Some(name) = &self.name {
            return name.clone();
        }
        match self.number {
            None => t!("result.result").into(),
            Some(number) => t!("result.numbered", number = number).into(),
        }
    }

    /// The title as the tab has room for: a long name is cut, with `…`.
    pub fn tab_title(&self) -> SharedString {
        let title = self.title();
        match title.char_indices().nth(NAME_CHARS) {
            Some((at, _)) => format!("{}…", title[..at].trim_end()).into(),
            None => title,
        }
    }

    /// What its line in Messages calls it: its name, or its number once there is more than
    /// one Result tab.
    pub fn label(&self) -> Option<String> {
        self.name
            .as_ref()
            .map(|name| name.to_string())
            .or_else(|| self.number.map(|_| self.title().to_string()))
    }

    pub fn run(&self) -> Option<&Run> {
        match &self.phase {
            Phase::Run(run) => Some(run),
            _ => None,
        }
    }

    pub fn has_rows(&self) -> bool {
        matches!(
            self.status
                .as_ref()
                .and_then(|status| status.outcome.as_ref()),
            Some(Outcome::Rows { .. })
        )
    }

    pub fn buffer(&self) -> Option<&Arc<ResultBuffer>> {
        self.run().map(Run::buffer)
    }

    pub fn is_final(&self) -> bool {
        match &self.phase {
            Phase::Failed(_) => true,
            Phase::Run(_) => self
                .status
                .as_ref()
                .is_some_and(|status| status.state.is_final()),
            _ => false,
        }
    }

    /// The message above the grid, with Run Again when it helps.
    pub fn message(&self) -> Option<SlotMessage> {
        let status = self.status.as_ref();
        let rows = status.map_or(0, |status| status.loaded);
        let elapsed = status.map_or(Duration::ZERO, |status| status.elapsed);
        let note = |tone, icon, text: String, again| {
            Some(SlotMessage {
                tone,
                icon,
                text: text.into(),
                again,
            })
        };
        match &self.phase {
            Phase::Failed(text) => {
                return note(Tone::Err, Icon::Error, text.to_string(), false);
            }
            Phase::Run(_) => {}
            _ => return None,
        }
        let status = status?;
        match &status.state {
            RunState::Done => match &status.outcome {
                Some(Outcome::Command { tag, rows_affected }) => note(
                    Tone::Ok,
                    Icon::Done,
                    command(tag.as_deref(), *rows_affected, elapsed),
                    false,
                ),
                _ => None,
            },
            RunState::Failed(error) => note(Tone::Err, Icon::Error, error_text(error), false),
            RunState::Cancelled => note(
                Tone::Warn,
                Icon::Warn,
                match rows {
                    0 => t!("result.cancelled_none", time = time(elapsed)).into(),
                    _ => t!("result.cancelled", time = time(elapsed), rows = count(rows)).into(),
                },
                false,
            ),
            RunState::CapReached(MemoryCap::Session) => note(
                Tone::Warn,
                Icon::Memory,
                t!("result.cap_session", rows = count(rows)).into(),
                false,
            ),
            RunState::CapReached(MemoryCap::App) => note(
                Tone::Warn,
                Icon::Memory,
                t!("result.cap_app", rows = count(rows)).into(),
                true,
            ),
            RunState::Closed(CloseReason::IdleTimeout) => note(
                Tone::Info,
                Icon::Clock,
                match self.idle_close {
                    Some(limit) => t!("result.closed_idle", time = span(limit), rows = count(rows)),
                    None => t!("result.closed_idle_unknown", rows = count(rows)),
                }
                .into(),
                true,
            ),
            RunState::Closed(CloseReason::NextStatement | CloseReason::NextResultSet) => {
                let text = match self.closed_by {
                    Some(ClosedBy::ResultSet(number)) => {
                        t!("result.closed_set", number = number, rows = count(rows))
                    }
                    Some(ClosedBy::Statement(number)) => {
                        t!(
                            "result.closed_statement",
                            number = number,
                            rows = count(rows)
                        )
                    }
                    Some(ClosedBy::Save) => t!("result.closed_save", rows = count(rows)),
                    Some(ClosedBy::Export) => t!("result.closed_export", rows = count(rows)),
                    None => return None,
                };
                note(Tone::Info, Icon::Info, text.into(), true)
            }
            _ => None,
        }
    }

    /// The line under the grid: rows and state, then the time. The rows count the rows a save added
    /// and leave out those it deleted.
    pub fn footer(&self, cx: &App) -> Option<(SharedString, Option<SharedString>)> {
        let status = self.status.as_ref()?;
        if !self.has_rows() {
            return None;
        }
        let (added, gone) = self
            .table
            .as_ref()
            .map_or((0, 0), |table| table.read(cx).delegate().edit.saved_rows());
        let rows = (status.loaded + added).saturating_sub(gone);
        let elapsed = Some(time(status.elapsed).into());
        Some(match &status.state {
            RunState::Reading => (t!("result.loaded_more", rows = count(rows)).into(), elapsed),
            RunState::Done => (rows_text(rows).into(), elapsed),
            RunState::Cancelled => (t!("result.rows_cancelled", rows = count(rows)).into(), None),
            RunState::CapReached(MemoryCap::Session) => {
                (t!("result.rows_capped", rows = count(rows)).into(), elapsed)
            }
            RunState::CapReached(MemoryCap::App) => {
                (t!("result.rows_capped", rows = count(rows)).into(), None)
            }
            RunState::Closed(_) => (t!("result.rows_closed", rows = count(rows)).into(), None),
            RunState::Failed(_) => (rows_text(rows).into(), elapsed),
            _ => (rows_text(rows).into(), None),
        })
    }

    /// Run Again in the line under the grid (4, cancelled).
    pub fn again_in_footer(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|status| status.state == RunState::Cancelled)
            && self.has_rows()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Done,
    Error,
    Warn,
    Memory,
    Clock,
    Info,
}

impl Icon {
    pub fn of(tone: Tone) -> Icon {
        match tone {
            Tone::Ok => Icon::Done,
            Tone::Err => Icon::Error,
            Tone::Warn => Icon::Warn,
            Tone::Info => Icon::Info,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SlotMessage {
    pub tone: Tone,
    pub icon: Icon,
    pub text: SharedString,
    pub again: bool,
}

/// One line of Messages.
#[derive(Clone, Debug)]
pub struct Line {
    pub time: SharedString,
    /// `None` for a line about the connection.
    pub number: Option<usize>,
    pub head: SharedString,
    pub result: SharedString,
    pub detail: Option<SharedString>,
    pub error: bool,
    /// Clicking the line selects this in the editor, while the text there is the same.
    pub source: Option<Source>,
    /// The slot whose state the line follows.
    pub slot: Option<u64>,
}

impl Line {
    /// A line about the connection: connected, reconnected, could not connect.
    pub fn event(text: SharedString, error: bool) -> Self {
        Self {
            time: clock(),
            number: None,
            head: text,
            result: SharedString::default(),
            detail: None,
            error,
            source: None,
            slot: None,
        }
    }
}

/// The message under the lines of Messages: an error or a stopped script.
#[derive(Clone, Debug)]
pub struct Notice {
    pub text: SharedString,
    pub detail: Option<SharedString>,
    /// A second message under it, blue: what an export left in the folder.
    pub also: Option<SharedString>,
    pub error: Option<ErrorAt>,
    /// The statement number Continue starts from, with what it runs.
    pub resume: Option<Resume>,
    /// Edit Connection…, opening at this field: the read-only flag stopped it, or no SSH secret is
    /// saved.
    pub edit_connection: Option<Field>,
    /// For what is not an error: yellow for a transaction the server or the engine ended, green for
    /// a finished export. `None` is red.
    pub look: Option<(Tone, Icon)>,
    /// The file Show in Finder selects.
    pub reveal: Option<PathBuf>,
}

impl Notice {
    pub fn error(text: SharedString) -> Self {
        Self {
            text,
            detail: None,
            also: None,
            error: None,
            resume: None,
            edit_connection: None,
            look: None,
            reveal: None,
        }
    }

    pub fn warning(text: SharedString, icon: Icon) -> Self {
        Self {
            look: Some((Tone::Warn, icon)),
            ..Self::error(text)
        }
    }
}

/// Where Go to Error goes.
#[derive(Clone, Debug)]
pub struct ErrorAt {
    pub statement: Source,
    /// The underlined token, when the server says where (PostgreSQL).
    pub token: Option<Range<usize>>,
}

#[derive(Clone, Debug)]
pub struct Resume {
    pub number: usize,
    pub text: String,
    /// Where `text` starts in the editor, with the editor's version then.
    pub at: Option<(usize, u64)>,
    pub before: usize,
    pub total: usize,
}

/// What the tab is busy with, for the right end of the result tabs (4).
#[derive(Clone, Debug)]
pub enum Progress {
    /// The connection's name, and the SSH server it goes through.
    Connecting(SharedString, Option<SharedString>),
    Running(Instant),
    Script {
        at: usize,
        total: usize,
        started: Instant,
    },
}

impl Progress {
    pub fn text(&self) -> SharedString {
        match self {
            Self::Connecting(name, None) => t!("result.connecting", name = name).into(),
            Self::Connecting(name, Some(ssh)) => {
                t!("result.connecting_through", name = name, ssh = ssh).into()
            }
            Self::Running(started) => t!("result.running", time = time(started.elapsed())).into(),
            Self::Script { at, total, started } => t!(
                "script.running",
                at = at,
                total = total,
                time = time(started.elapsed())
            )
            .into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    Slot(u64),
    Messages,
}

#[derive(Default)]
pub struct Results {
    pub slots: Vec<Slot>,
    pub lines: Vec<Line>,
    pub shown: Option<Shown>,
    pub notice: Option<Notice>,
    pub progress: Option<Progress>,
    /// The red dot of Messages: the last run had an error.
    pub error: bool,
    /// The last line of the last script, without its time.
    pub summary: Option<SharedString>,
    /// While a script runs, its first Result tab comes to the front, unless a tab was picked before
    /// it.
    pub follow: bool,
    /// The line of Messages that was clicked.
    pub picked: Option<usize>,
    /// The idle limit of the tab's session, for the Result tabs it reads.
    pub idle_close: Option<Duration>,
    /// The log of Messages. A new line or notice scrolls it to the end, where the summary of a
    /// script and the notice of an error are.
    pub log_scroll: ScrollHandle,
    /// The columns pinned in the results of this tab, by the place of the result. A run that fails
    /// leaves them for the next one.
    pins: HashMap<usize, Vec<PinName>>,
    counter: usize,
    next_id: u64,
}

impl Results {
    pub fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn next_number(&mut self) -> usize {
        self.counter += 1;
        self.counter
    }

    /// The number the next statement will have in Messages.
    pub fn coming_number(&self) -> usize {
        self.counter + 1
    }

    pub fn slot(&self, id: u64) -> Option<&Slot> {
        self.slots.iter().find(|slot| slot.id == id)
    }

    pub fn slot_mut(&mut self, id: u64) -> Option<&mut Slot> {
        self.slots.iter_mut().find(|slot| slot.id == id)
    }

    pub fn shown_slot(&self) -> Option<&Slot> {
        match self.shown {
            Some(Shown::Slot(id)) => self.slot(id),
            _ => None,
        }
    }

    /// The place of the next result of `group` in its run: after the other results of its
    /// statement, else after every result.
    pub fn next_place(&self, group: u64) -> usize {
        let after = |slots: &mut dyn Iterator<Item = &Slot>| slots.map(|slot| slot.place + 1).max();
        after(&mut self.slots.iter().filter(|slot| slot.group == group))
            .or_else(|| after(&mut self.slots.iter()))
            .unwrap_or(0)
    }

    pub fn keep_pins(&mut self, place: usize, names: Vec<PinName>) {
        self.pins.insert(place, names);
    }

    /// Pins the columns of a new result as in the result before at its place; those it no longer
    /// has are not pinned again when they come back.
    pub fn pin_again(&mut self, place: usize, grid: &mut ResultGrid) {
        if let Some(names) = self.pins.get_mut(&place) {
            grid.pin_named(names);
            *names = grid.pin_names();
        }
    }

    /// Slots not pinned are "Result" alone, "Result 1", "Result 2"… together; a pinned one keeps
    /// its title.
    pub fn renumber(&mut self) {
        let alone = self.unpinned() == 1;
        for (ix, slot) in self
            .slots
            .iter_mut()
            .filter(|slot| slot.pinned.is_none())
            .enumerate()
        {
            slot.number = (!alone).then_some(ix + 1);
        }
    }

    /// The Result tabs a run replaces.
    pub fn unpinned(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.pinned.is_none())
            .count()
    }

    /// The name of a new Result tab of `text`: ` (2)` when a tab of the run already has it; pinned
    /// tabs, from an earlier run, have the time they ran.
    pub fn name_of(&self, text: &str, kind: DbKind) -> Option<SharedString> {
        let name = qd_sql::statement_name(text, kind)?;
        let taken = |name: &str| {
            self.slots
                .iter()
                .filter(|slot| slot.pinned.is_none())
                .any(|slot| slot.name.as_deref() == Some(name))
        };
        if !taken(name) {
            return Some(name.to_owned().into());
        }
        (2..)
            .map(|nth| format!("{name} ({nth})"))
            .find(|name| !taken(name))
            .map(Into::into)
    }

    /// A new run takes the slots not pinned away; the pinned ones go to the front in the order they
    /// were pinned, their results closed by the statement that runs next.
    pub fn drop_unpinned(&mut self) -> Vec<Run> {
        let (mut pinned, gone): (Vec<Slot>, Vec<Slot>) = std::mem::take(&mut self.slots)
            .into_iter()
            .partition(|slot| slot.pinned.is_some());
        pinned.sort_by_key(|slot| slot.pinned);
        let mut closing = self.close(&gone);
        closing.extend(self.close(&pinned));
        let number = self.coming_number();
        for slot in &mut pinned {
            if !slot.is_final() {
                slot.closed_by = Some(ClosedBy::Statement(number));
            }
        }
        self.slots = pinned;
        self.shown = None;
        closing
    }

    /// Pin Result, Unpin Result: unpinned, the next run replaces it.
    pub fn pin(&mut self, id: u64, pinned: bool) {
        let order = self.next_id();
        if let Some(slot) = self.slot_mut(id) {
            slot.pinned = pinned.then_some(order);
        }
    }

    /// The open results among `slots`, for closing on the server; their lines say they closed.
    pub fn close(&mut self, slots: &[Slot]) -> Vec<Run> {
        let mut open = Vec::new();
        for slot in slots {
            let Some(run) = slot.run().filter(|_| !slot.is_final()) else {
                continue;
            };
            open.push(run.clone());
            if let Some(status) = &slot.status {
                let mut status = status.clone();
                status.state = RunState::Closed(CloseReason::NextStatement);
                let label = slot.label();
                let (result, _, error) = line_result(&status, label.as_deref());
                self.update_line(slot.id, result, error);
            }
        }
        open
    }

    /// The last line of a script: `2 of 3 statements ran · 1 error · 0.07 s`.
    pub fn push_summary(&mut self, text: SharedString, elapsed: Option<SharedString>) {
        self.summary = Some(text.clone());
        let text = match elapsed {
            Some(elapsed) => format!("{text} · {elapsed}").into(),
            None => text,
        };
        self.push_line(Line::event(text, false));
    }

    pub fn set_notice(&mut self, notice: Notice) {
        self.notice = Some(notice);
        self.log_scroll.scroll_to_bottom();
    }

    pub fn push_line(&mut self, line: Line) {
        self.lines.push(line);
        self.log_scroll.scroll_to_bottom();
        if self.lines.len() > KEPT_LINES {
            let extra = self.lines.len() - KEPT_LINES;
            self.lines.drain(..extra);
            self.picked = self.picked.and_then(|picked| picked.checked_sub(extra));
        }
    }

    /// The line of `slot` follows its state.
    pub fn update_line(&mut self, slot: u64, result: SharedString, error: bool) {
        if let Some(line) = self
            .lines
            .iter_mut()
            .rev()
            .find(|line| line.slot == Some(slot))
        {
            line.result = result;
            line.error = error;
        }
    }

    pub fn has_lines(&self) -> bool {
        !self.lines.is_empty() || self.notice.is_some()
    }
}

/// The time of day of a line in Messages.
pub fn clock() -> SharedString {
    chrono::Local::now().format("%H:%M:%S").to_string().into()
}

/// The result part of a line of Messages: `14 rows · Result 1 · 4 ms`, `UPDATE 28 · 31 ms`.
pub fn line_result(
    status: &RunStatus,
    slot: Option<&str>,
) -> (SharedString, Option<SharedString>, bool) {
    let elapsed = time(status.elapsed);
    let rows = status.loaded;
    let join = |parts: Vec<String>| -> SharedString { parts.join(" · ").into() };
    let with_slot = |first: String| {
        let mut parts = vec![first];
        parts.extend(slot.map(str::to_owned));
        parts.push(elapsed.clone());
        join(parts)
    };
    match &status.state {
        RunState::Queued | RunState::Running | RunState::Cancelling => {
            (t!("result.running", time = elapsed).into(), None, false)
        }
        RunState::Reading => (
            with_slot(t!("result.loaded", rows = count(rows)).into()),
            None,
            false,
        ),
        RunState::Done => match &status.outcome {
            Some(Outcome::Command { tag, rows_affected }) => (
                join(vec![command_text(tag, rows_affected), elapsed.clone()]),
                None,
                false,
            ),
            _ => (with_slot(rows_text(rows)), None, false),
        },
        RunState::Failed(error) if safety::read_only_closed(error) => {
            (t!("safety.session_closed").into(), None, true)
        }
        // The box under Messages says what was lost.
        RunState::Failed(Error::TransactionLost { .. }) => {
            (t!("safety.not_run").into(), None, true)
        }
        RunState::Failed(error) => (error_text(error).into(), error_detail(error), true),
        RunState::Cancelled => (
            t!("result.cancelled_none", time = elapsed).into(),
            None,
            false,
        ),
        RunState::CapReached(_) => (
            with_slot(t!("result.rows_capped", rows = count(rows)).into()),
            None,
            false,
        ),
        RunState::Closed(_) => (
            with_slot(t!("result.rows_closed", rows = count(rows)).into()),
            None,
            false,
        ),
    }
}

/// `UPDATE 28`, `28 rows affected`, `Done`.
fn command_text(tag: &Option<String>, rows_affected: &Option<u64>) -> String {
    match (tag, rows_affected) {
        (Some(tag), _) => tag.clone(),
        (None, Some(rows)) => t!("result.affected", rows = count(*rows as usize)).into(),
        (None, None) => t!("result.done").into(),
    }
}

/// What a statement gave, for a toast: `1,204 rows`, `UPDATE 28`, `200 rows loaded`.
pub fn outcome(status: &RunStatus) -> Option<String> {
    let rows = status.loaded;
    Some(match &status.state {
        RunState::Done => match &status.outcome {
            Some(Outcome::Command { tag, rows_affected }) => command_text(tag, rows_affected),
            _ => rows_text(rows),
        },
        RunState::Reading => t!("result.loaded", rows = count(rows)).into(),
        RunState::CapReached(_) => t!("result.rows_capped", rows = count(rows)).into(),
        _ => return None,
    })
}

pub fn rows_text(rows: usize) -> String {
    if rows == 1 {
        t!("result.one_row").into()
    } else {
        t!("result.rows", rows = count(rows)).into()
    }
}

/// `UPDATE 37 · 37 rows affected in 41 ms.`; MySQL and SQLite have no tag for every statement.
pub fn command(tag: Option<&str>, rows_affected: Option<u64>, elapsed: Duration) -> String {
    let time = time(elapsed);
    match (tag, rows_affected) {
        (Some(tag), Some(rows)) => t!(
            "run.command_affected",
            tag = tag,
            rows = count(rows as usize),
            time = time
        )
        .into(),
        (Some(tag), None) => t!("run.command", tag = tag, time = time).into(),
        (None, Some(rows)) => t!("run.affected", rows = count(rows as usize), time = time).into(),
        (None, None) => t!("run.done", time = time).into(),
    }
}

/// `ERROR 42703: column o.total does not exist.` (4); other errors as the engine words them.
pub fn error_text(error: &Error) -> String {
    match error {
        Error::Database(db) | Error::ReadOnlyRefused(db) => {
            let message = db.message.trim().trim_end_matches('.');
            match &db.code {
                Some(code) => t!("run.error_code", code = code, message = message).into(),
                None => t!("run.error", message = message).into(),
            }
        }
        Error::ConnectionLost { message } if safety::read_only_closed(error) => {
            t!("safety.read_only_closed", reason = connect::reason(message)).into()
        }
        Error::ConnectionLost { message } => {
            t!("run.lost", reason = connect::reason(message)).into()
        }
        Error::TransactionLost { statements } => transaction::lost(*statements),
        other => t!("run.error", message = connect::reason(other.to_string())).into(),
    }
}

/// `DETAIL:` and `HINT:` of the server, one per line.
pub fn error_detail(error: &Error) -> Option<SharedString> {
    let (Error::Database(db) | Error::ReadOnlyRefused(db)) = error else {
        return None;
    };
    let mut lines = Vec::new();
    if let Some(detail) = &db.detail {
        lines.push(format!("DETAIL: {detail}"));
    }
    if let Some(hint) = &db.hint {
        lines.push(format!("HINT: {hint}"));
    }
    // The server refused a write that got past the app's check.
    if matches!(error, Error::ReadOnlyRefused(_)) {
        lines.push(t!("safety.refused").into());
    }
    (!lines.is_empty()).then(|| lines.join("\n").into())
}

/// The byte where the server says the error is: `position` counts characters from 1 in the
/// statement sent (PostgreSQL).
pub fn error_byte(error: &Error, statement: &str) -> Option<usize> {
    let (Error::Database(db) | Error::ReadOnlyRefused(db)) = error else {
        return None;
    };
    let position = db.position? as usize;
    statement
        .char_indices()
        .nth(position.checked_sub(1)?)
        .map(|(at, _)| at)
}

/// What the underline covers from `at`: a name with its qualifiers (`o.total`), else the
/// token there, else the character.
pub fn token_at(text: &str, at: usize, kind: qd_core::DbKind) -> Range<usize> {
    let name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '"' | '`' | '$');
    let rest = &text[at..];
    if rest.chars().next().is_some_and(name) {
        let end = rest.find(|c: char| !name(c)).unwrap_or(rest.len());
        return at..at + end;
    }
    qd_sql::tokenize(rest, kind)
        .into_iter()
        .find(|token| !rest[token.range.clone()].trim().is_empty())
        .map(|token| at + token.range.start..at + token.range.end)
        .unwrap_or_else(|| at..at + rest.chars().next().map_or(0, char::len_utf8))
}

/// Line and column from 1, by characters, of `at` in `text`.
pub fn line_column(text: &str, at: usize) -> (usize, usize) {
    let before = &text[..at];
    let line = before.matches('\n').count() + 1;
    let column = before
        .rfind('\n')
        .map_or(before, |newline| &before[newline + 1..])
        .chars()
        .count()
        + 1;
    (line, column)
}

/// `38 ms`, `4.2 s`.
/// "2 minutes", "1 hour", in the largest unit that divides the time.
pub fn span(limit: Duration) -> String {
    match limit.as_secs() {
        3600 => t!("result.span.hour"),
        seconds if seconds % 3600 == 0 => t!("result.span.hours", count = seconds / 3600),
        60 => t!("result.span.minute"),
        seconds if seconds % 60 == 0 => t!("result.span.minutes", count = seconds / 60),
        1 => t!("result.span.second"),
        seconds => t!("result.span.seconds", count = seconds),
    }
    .into()
}

pub fn time(elapsed: Duration) -> String {
    let ms = elapsed.as_millis();
    if ms < 1000 {
        format!("{ms} ms")
    } else {
        format!("{:.1} s", elapsed.as_secs_f64())
    }
}

/// For what goes on for minutes: `4 s`, `1 min 20 s`, `1 h 5 min`.
pub fn long_time(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, seconds) => format!("{seconds} s"),
        (0, minutes, seconds) => format!("{minutes} min {seconds} s"),
        (hours, minutes, _) => format!("{hours} h {minutes} min"),
    }
}

/// `1,400,200` (4).
pub fn count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (ix, digit) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// The grid's own selection events: a cell or a row picked by the table clears the rows
/// picked on the row numbers.
pub fn follow_table(event: &TableEvent, table: &mut TableState<ResultGrid>) {
    let selected = table.selected_cell();
    let grid = table.delegate_mut();
    if matches!(event, TableEvent::SelectCell(..) | TableEvent::SelectRow(_)) {
        grid.edit.warning = None;
        grid.edit.stressed = false;
    }
    match event {
        TableEvent::SelectCell(row, col) => {
            grid.set_picked(Some((*row, *col)));
            grid.hold_scroll(*col);
            grid.cell_selected(selected);
        }
        TableEvent::SelectRow(_) | TableEvent::SelectColumn(_) | TableEvent::ClearSelection => {
            grid.set_picked(None);
            grid.clear_block();
        }
        _ => {}
    }
    match event {
        TableEvent::SelectCell(..) | TableEvent::SelectColumn(_) => grid.clear_rows(),
        TableEvent::ClearSelection => grid.selection_cleared(),
        TableEvent::SelectRow(row) => {
            let row = grid.row_at(*row);
            grid.select_one(row);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{command, count, error_byte, head, line_column, long_time, span, time, token_at};
    use qd_core::{DbError, DbKind, Error};
    use std::time::Duration;

    fn at(position: u32) -> Error {
        Error::Database(DbError {
            code: None,
            message: "no".into(),
            detail: None,
            hint: None,
            position: Some(position),
        })
    }

    #[test]
    fn a_time_of_minutes_has_no_fractions() {
        let of = |seconds| long_time(Duration::from_secs(seconds));
        assert_eq!(long_time(Duration::from_millis(999)), "0 s");
        assert_eq!(of(59), "59 s");
        assert_eq!(of(60), "1 min 0 s");
        assert_eq!(of(80), "1 min 20 s");
        assert_eq!(of(3_599), "59 min 59 s");
        assert_eq!(of(3_900), "1 h 5 min");
        assert_eq!(of(90_000), "25 h 0 min");
    }

    #[test]
    fn numbers_have_commas() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(1000), "1,000");
        assert_eq!(count(1_400_200), "1,400,200");
        assert_eq!(time(Duration::from_millis(38)), "38 ms");
        assert_eq!(time(Duration::from_millis(4200)), "4.2 s");
    }

    #[test]
    fn an_idle_limit_reads_in_its_largest_unit() {
        let span = |seconds| span(Duration::from_secs(seconds));
        assert_eq!(span(120), "2 minutes");
        assert_eq!(span(60), "1 minute");
        assert_eq!(span(900), "15 minutes");
        assert_eq!(span(3600), "1 hour");
        assert_eq!(span(7200), "2 hours");
        assert_eq!(span(5400), "90 minutes");
        assert_eq!(span(1), "1 second");
        assert_eq!(span(90), "90 seconds");
    }

    #[test]
    fn a_command_says_its_tag_and_rows() {
        let ms = Duration::from_millis(41);
        assert_eq!(
            command(Some("UPDATE 37"), Some(37), ms),
            "UPDATE 37 · 37 rows affected in 41 ms."
        );
        assert_eq!(command(None, Some(2), ms), "2 rows affected in 41 ms.");
        assert_eq!(command(None, None, ms), "Done in 41 ms.");
    }

    #[test]
    fn the_head_is_one_line() {
        assert_eq!(
            head("select *\n  from t\n where x = 1"),
            "select * from t where x = 1"
        );
        assert_eq!(head(&"x ".repeat(200)).chars().count(), 161);
    }

    #[test]
    fn the_error_lands_on_its_token() {
        let statement = "select o.id, o.status,\n       o.total * 1.1 as gross\nfrom orders o";
        let at = error_byte(&at(31), statement).unwrap();
        assert_eq!(&statement[at..at + 7], "o.total");
        let token = token_at(statement, at, DbKind::Postgres);
        assert_eq!(&statement[token], "o.total");
        assert_eq!(line_column(statement, at), (2, 8));
    }

    #[test]
    fn a_position_counts_characters() {
        let statement = "select 'é' + x";
        let at = error_byte(&at(12), statement).unwrap();
        assert_eq!(&statement[at..], "+ x");
        assert_eq!(line_column(statement, at), (1, 12));
    }
}
