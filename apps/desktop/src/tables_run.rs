//! A running Export Tables: its list of tables, which Run in Background closes and the toast opens
//! again. The window keeps it, and after its end too, so the toast can still show what failed.

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_engine::{ExportError, TableState, TableStatus, TablesEnd, TablesExport, TablesSummary};
use qd_export::{FileOptions, TableFiles, existing_files};
use qd_store::ConnectionId;
use rust_i18n::t;

use crate::connect::{self, Failure};
use crate::dialog::{self, Confirm, Dismiss};
use crate::export::{self, Claim, display_name, file_size};
use crate::export_form::file_options;
use crate::export_tables::TablesStart;
use crate::result::{count, time};
use crate::theme::{HIT, ICON_SM, TEXT, TEXT_SM, color, tokens};
use crate::ui::button::Look;
use crate::ui::tooltip::Tooltip;
use crate::ui::{self, Tone};

const WIDTH: f32 = 600.;
const ROW_HEIGHT: f32 = HIT + 1.;
/// Tables shown before the list scrolls.
const ROWS_SHOWN: usize = 12;
const TICK: Duration = Duration::from_millis(100);

pub enum RunEvent {
    /// Run in Background, or Close once it ended.
    Hidden,
    Ended,
}

impl EventEmitter<RunEvent> for TablesRun {}

/// How many of the tables are at each state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub total: usize,
    pub done: usize,
    pub failed: usize,
    /// Had their turn: the list shows those.
    started: usize,
}

struct Ended {
    end: End,
    elapsed: Duration,
    /// Numbered files of an earlier export the new ones did not replace.
    left: Vec<PathBuf>,
}

enum End {
    Finished,
    Cancelled,
    /// `the disk is full`.
    Failed(String),
    NotConnected(SharedString),
}

pub struct TablesRun {
    pub connection: ConnectionId,
    name: String,
    folder: PathBuf,
    names: Vec<SharedString>,
    paths: Vec<PathBuf>,
    options: FileOptions,
    export: TablesExport,
    files: Arc<TableFiles>,
    claims: Vec<Claim>,
    cancelling: bool,
    ended: Option<Ended>,
    list: UniformListScrollHandle,
    focus: FocusHandle,
    enter: FocusHandle,
    work: Option<Task<()>>,
    tick: Option<Task<()>>,
}

impl Drop for TablesRun {
    fn drop(&mut self) {
        self.export.cancel();
    }
}

impl TablesRun {
    pub fn new(start: TablesStart, cx: &mut Context<Self>) -> Self {
        let TablesStart {
            saved,
            choices,
            folder,
            names,
            tables,
            files,
            claims,
        } = start;
        let options = file_options(&choices);
        let paths = files.iter().map(|file| file.path.clone()).collect();
        let export = TablesExport::new(tables);
        let files = Arc::new(TableFiles::new(files, options));
        let exporting = connect::export_tables(&saved, export.clone(), files.clone(), cx);
        let work = cx.spawn(async move |this, cx| {
            let ended = exporting.await;
            let Ok(left) = this.read_with(cx, |this, cx| this.left_over(cx)) else {
                return;
            };
            let left = left.await;
            let _ = this.update(cx, |this, cx| this.end(ended, left, cx));
        });
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |this, cx| this.follow(cx)).is_err() {
                    return;
                }
            }
        });
        Self {
            connection: saved.id,
            name: saved.name,
            folder,
            names,
            paths,
            options,
            export,
            files,
            claims,
            cancelling: false,
            ended: None,
            list: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            enter: cx.focus_handle(),
            work: Some(work),
            tick: Some(tick),
        }
    }

    pub fn counts(&self) -> Counts {
        let mut counts = Counts {
            total: self.export.len(),
            ..Counts::default()
        };
        for ix in 0..self.export.len() {
            match self.export.status(ix).state {
                TableState::Waiting => continue,
                TableState::Writing | TableState::Stopped => {}
                TableState::Done => counts.done += 1,
                TableState::Failed(_) => counts.failed += 1,
            }
            counts.started += 1;
        }
        counts
    }

    pub fn running(&self) -> bool {
        self.ended.is_none()
    }

    pub fn connection_name(&self) -> &str {
        &self.name
    }

    pub fn cancelling(&self) -> bool {
        self.cancelling
    }

    /// The button of `Enter`, which has the focus when the list opens.
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.enter
    }

    /// Stops it. Tables already whole keep their files.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.ended.is_some() {
            return;
        }
        self.export.cancel();
        self.cancelling = true;
        if self.counts().started == 0 {
            // It is still connecting, which can take as long as the server lets it.
            self.work = None;
            self.finish(End::Cancelled, Duration::ZERO, Vec::new(), cx);
        }
        cx.notify();
    }

    /// The app quits: no time to wait for the tables being written.
    pub fn quit(&self) {
        self.export.cancel();
        self.files.temp_files().remove();
    }

    /// New tables come into sight while the end of the list shows.
    fn follow(&mut self, cx: &mut Context<Self>) {
        if self.list.is_scrolled_to_end() != Some(false) {
            self.list.scroll_to_bottom();
        }
        cx.notify();
    }

    fn left_over(&self, cx: &App) -> Task<Vec<PathBuf>> {
        if self.options.split_rows.is_none() {
            return Task::ready(Vec::new());
        }
        let options = self.options;
        let whole: Vec<(PathBuf, Vec<PathBuf>)> = self
            .paths
            .iter()
            .enumerate()
            .map(|(ix, path)| (path.clone(), self.files.kept(ix)))
            .filter(|(_, kept)| !kept.is_empty())
            .collect();
        cx.background_spawn(async move {
            whole
                .into_iter()
                .flat_map(|(path, kept)| {
                    let mut there = existing_files(&[path], options).unwrap_or_default();
                    there.retain(|file| !kept.contains(file));
                    there
                })
                .collect()
        })
    }

    fn end(
        &mut self,
        ended: Result<TablesSummary, Failure>,
        left: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        match ended {
            Ok(summary) => {
                if let Some(error) = &summary.refused {
                    tracing::warn!(
                        connections = summary.connections,
                        %error,
                        "Export Tables went on with fewer connections"
                    );
                }
                let end = match summary.end {
                    TablesEnd::Finished => End::Finished,
                    TablesEnd::Cancelled => End::Cancelled,
                    TablesEnd::Failed(error) => End::Failed(reason(&error)),
                };
                self.finish(end, summary.elapsed, left, cx);
            }
            Err(failure) => {
                self.finish(End::NotConnected(failure.reason), Duration::ZERO, left, cx)
            }
        }
    }

    fn finish(&mut self, end: End, elapsed: Duration, left: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.ended = Some(Ended { end, elapsed, left });
        self.cancelling = false;
        self.claims.clear();
        self.tick = None;
        cx.emit(RunEvent::Ended);
        cx.notify();
    }

    /// For Show in Finder: the first file of the first table that is whole.
    pub fn first_file(&self) -> Option<PathBuf> {
        (0..self.export.len()).find_map(|ix| self.files.kept(ix).into_iter().next())
    }

    /// How it ended, as the toast says it.
    pub fn outcome(&self) -> Option<(Tone, SharedString)> {
        let ended = self.ended.as_ref()?;
        let counts = self.counts();
        let outcome = match &ended.end {
            End::Finished if counts.failed > 0 => (
                Tone::Warn,
                t!(
                    "export_tables.toast_some",
                    done = count(counts.done),
                    total = count(counts.total),
                    connection = self.name,
                    failed = count(counts.failed)
                )
                .into(),
            ),
            End::Finished => {
                let (folder, took) = (display_name(&self.folder), time(ended.elapsed));
                let text = match counts.done {
                    1 => t!(
                        "export_tables.toast_done_one",
                        connection = self.name,
                        folder = folder,
                        time = took
                    ),
                    done => t!(
                        "export_tables.toast_done",
                        count = count(done),
                        connection = self.name,
                        folder = folder,
                        time = took
                    ),
                };
                (Tone::Ok, text.into())
            }
            End::Cancelled => (
                Tone::Info,
                t!("export_tables.cancelled", written = self.written()).into(),
            ),
            End::Failed(reason) => (
                Tone::Err,
                t!(
                    "export_tables.stopped_by",
                    reason = reason,
                    written = self.written()
                )
                .into(),
            ),
            End::NotConnected(reason) => (
                Tone::Err,
                t!(
                    "export_tables.not_connected",
                    connection = self.name,
                    reason = reason
                )
                .into(),
            ),
        };
        Some(outcome)
    }

    /// `3 tables were written; orders and order_items were not.`
    fn written(&self) -> String {
        let not: Vec<String> = (0..self.export.len())
            .filter(|&ix| !matches!(self.export.status(ix).state, TableState::Done))
            .map(|ix| self.names[ix].to_string())
            .collect();
        written_sentence(self.export.len() - not.len(), &not)
    }

    fn title(&self, counts: Counts) -> String {
        let connection = &self.name;
        let (total, done) = (count(counts.total), count(counts.done));
        match self.ended.as_ref().map(|ended| &ended.end) {
            None if counts.total == 1 => {
                t!("export_tables.running_one", connection = connection).into()
            }
            None => t!(
                "export_tables.running",
                count = total,
                connection = connection
            )
            .into(),
            Some(End::Finished) if counts.failed > 0 => t!(
                "export_tables.ended_some",
                done = done,
                total = total,
                connection = connection
            )
            .into(),
            Some(End::Finished) if counts.total == 1 => {
                t!("export_tables.ended_one", connection = connection).into()
            }
            Some(End::Finished) => t!(
                "export_tables.ended",
                count = total,
                connection = connection
            )
            .into(),
            Some(End::Cancelled) => t!("export_tables.ended_cancelled").into(),
            Some(End::Failed(_) | End::NotConnected(_)) => t!("export_tables.ended_failed").into(),
        }
    }

    /// `2 of 5 done · 1 failed · to ~/Exports/shop-prod`
    fn subtitle(&self, counts: Counts) -> String {
        let mut parts: Vec<String> = Vec::new();
        parts.push(
            t!(
                "export_tables.progress",
                done = count(counts.done),
                total = count(counts.total)
            )
            .into(),
        );
        if counts.failed > 0 {
            parts.push(t!("export_tables.failed", count = count(counts.failed)).into());
        }
        let folder = connect::home_as_tilde(&self.folder);
        parts.push(t!("export_tables.to_folder", folder = folder).into());
        if let Some(Ended { end, elapsed, .. }) = &self.ended
            && matches!(end, End::Finished)
        {
            parts.push(t!("export_tables.in_time", time = time(*elapsed)).into());
        }
        parts.join(" · ")
    }

    fn rows(&self, range: Range<usize>, cx: &App) -> Vec<AnyElement> {
        let tokens = tokens(cx);
        range
            .filter_map(|ix| Some((ix, self.names.get(ix)?.clone())))
            .map(|(ix, name)| {
                let status = self.export.status(ix);
                let failed = matches!(status.state, TableState::Failed(_));
                let detail = detail(&status);
                let icon = |icon: IconName, ink: u32| {
                    Icon::new(icon)
                        .size(px(ICON_SM))
                        .flex_none()
                        .text_color(color(ink))
                        .into_any_element()
                };
                let lead = match &status.state {
                    TableState::Done => icon(IconName::CircleCheck, tokens.ok),
                    TableState::Failed(_) => icon(IconName::CircleX, tokens.err),
                    TableState::Writing if self.running() => {
                        ui::spinner::spinner(cx).into_any_element()
                    }
                    _ => icon(IconName::Ban, tokens.fg2),
                };
                let line = h_flex()
                    .id(("export-run-row", ix))
                    .test_support()
                    .aria_label(SharedString::from(format!("{name} {detail}")))
                    .w_full()
                    .h(px(ROW_HEIGHT))
                    .px(px(10.))
                    .gap(px(6.))
                    .when(ix > 0, |line| line.border_t_1())
                    .border_color(color(tokens.grid))
                    .child(lead)
                    .child(div().max_w(px(240.)).flex_none().truncate().child(name))
                    .child(div().flex_1())
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(TEXT_SM))
                            .text_color(color(if failed { tokens.err } else { tokens.fg2 }))
                            .child(SharedString::from(detail.clone())),
                    );
                // The line has room for the start of a server's message only.
                match failed {
                    true => ui::tooltip::around(
                        ("export-run-tip", ix),
                        line,
                        Tooltip::new(("export-run-tooltip", ix), detail).max_width(420.),
                    )
                    .w_full()
                    .into_any_element(),
                    false => line.into_any_element(),
                }
            })
            .collect()
    }

    fn message(&self, cx: &App) -> Option<AnyElement> {
        let ended = self.ended.as_ref()?;
        let left = export::left_sentence(&ended.left);
        match &ended.end {
            End::Finished => {
                left.map(|left| ui::message::plain("export-run-left", Tone::Info, left.into(), cx))
            }
            _ => {
                let (tone, text) = self.outcome()?;
                Some(ui::message::with_fix(
                    "export-run-outcome",
                    tone,
                    None,
                    text,
                    left.map(SharedString::from),
                    None,
                    cx,
                ))
            }
        }
    }

    fn list(&self, rows: usize, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let room = (f32::from(window.viewport_size().height) - 300.).max(4. * ROW_HEIGHT);
        let shown = self.export.len().min(ROWS_SHOWN) as f32;
        let frame = div()
            .id("export-run-list")
            .test_support()
            .relative()
            .h(px((shown * ROW_HEIGHT + 2.).min(room)))
            .border_1()
            .border_color(color(tokens.line))
            .bg(color(tokens.bg));
        if rows == 0 {
            let waiting = t!("export_tables.connecting", connection = self.name);
            return frame
                .child(div().px(px(10.)).py(px(3.)).when(self.running(), |line| {
                    line.child(ui::spinner::waiting(waiting, cx))
                }))
                .into_any_element();
        }
        frame
            .child(
                uniform_list(
                    "export-run-rows",
                    rows,
                    cx.processor(|this, range, _, cx| this.rows(range, cx)),
                )
                .track_scroll(&self.list)
                .size_full(),
            )
            .vertical_scrollbar(&self.list)
            .into_any_element()
    }

    fn hide(&mut self, cx: &mut Context<Self>) {
        cx.emit(RunEvent::Hidden);
    }
}

/// What the right of a line says: the rows and bytes, the server's error, or nothing written.
fn detail(status: &TableStatus) -> String {
    let rows = match status.rows {
        1 => t!("export_tables.rows_one").to_string(),
        rows => t!("export_tables.rows", rows = count(rows as usize)).to_string(),
    };
    let mut parts = vec![rows, file_size(status.bytes)];
    match &status.state {
        TableState::Waiting | TableState::Stopped => t!("export_tables.stopped").into(),
        TableState::Failed(error) => reason(error),
        TableState::Writing => parts.join(" · "),
        TableState::Done => {
            if status.files > 1 {
                parts.push(t!("export_tables.files", count = count(status.files as usize)).into());
            }
            parts.push(time(status.elapsed));
            parts.join(" · ")
        }
    }
}

fn reason(error: &ExportError) -> String {
    match error {
        ExportError::Write(error) if export::disk_full(error) => {
            t!("export_tables.disk_full").into()
        }
        ExportError::Write(error) => export::io_text(error),
        ExportError::Query(error) => connect::reason(error.to_string()).to_string(),
    }
}

fn written_sentence(written: usize, not: &[String]) -> String {
    let names = export::all_names(not);
    let rest = match not.len() {
        0 => return String::new(),
        1 => t!("export_tables.not_one", names = names),
        _ => t!("export_tables.not_some", names = names),
    };
    match written {
        0 => t!("export_tables.written_none").into(),
        1 => t!("export_tables.written_one", rest = rest).into(),
        written => t!("export_tables.written", count = count(written), rest = rest).into(),
    }
}

impl Render for TablesRun {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let counts = self.counts();
        let running = self.running();
        // After a stop the tables that had no turn are listed too, as not written.
        let rows = match (&self.ended, counts.started) {
            (Some(_), started) if started > 0 => counts.total,
            (_, started) => started,
        };
        let title: SharedString = self.title(counts).into();
        let subtitle: SharedString = self.subtitle(counts).into();
        let finder = self.first_file().filter(|_| !running);

        let footer = dialog::footer(cx)
            .when(running, |footer| {
                let label = match self.cancelling {
                    true => t!("export_tables.cancelling"),
                    false => t!("export_tables.cancel"),
                };
                footer.child(ui::button::off(
                    ui::button::button("export-run-cancel", None, label, Look::Plain, cx).on_click(
                        cx.listener(|this, _, window, cx| {
                            // This button goes as the export ends, and Enter is then Close.
                            window.focus(&this.enter, cx);
                            this.cancel(cx)
                        }),
                    ),
                    self.cancelling,
                ))
            })
            .child(div().flex_1())
            .children(finder.map(|file| {
                ui::button::button(
                    "export-run-finder",
                    None,
                    crate::system::on_linux(
                        t!("export.show_in_finder"),
                        t!("export.show_in_finder_linux"),
                    ),
                    Look::Plain,
                    cx,
                )
                .on_click(move |_, _, cx| cx.reveal_path(&file))
            }))
            .child({
                let label = match running {
                    true => t!("export_tables.background"),
                    false => t!("export_tables.close"),
                };
                ui::button::button("export-run-hide", None, label, Look::Primary, cx)
                    .track_focus(&self.enter)
                    .on_click(cx.listener(|this, _, _, cx| this.hide(cx)))
            });

        dialog::panel("export-run-panel", WIDTH, cx)
            .key_context(dialog::CONTEXT)
            .on_action(cx.listener(|this, _: &Confirm, _, cx| this.hide(cx)))
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| this.hide(cx)))
            .test_support()
            .text_size(px(TEXT))
            .child(
                dialog::heading()
                    .child(title.clone())
                    .id("export-run-title")
                    .test_support()
                    .aria_label(title),
            )
            .child(
                dialog::explanation(subtitle.clone(), cx)
                    .id("export-run-subtitle")
                    .test_support()
                    .aria_label(subtitle),
            )
            .child(
                dialog::body()
                    .child(self.list(rows, window, cx))
                    .children(self.message(cx))
                    .when(running, |body| {
                        body.child(
                            div()
                                .text_size(px(TEXT_SM))
                                .text_color(color(tokens.fg2))
                                .child(t!("export_tables.awake").to_string()),
                        )
                    }),
            )
            .child(footer)
            .focus_trap("export-run", &self.focus)
    }
}

#[cfg(test)]
mod tests {
    use super::written_sentence;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn the_end_names_the_tables_not_written() {
        assert_eq!(
            written_sentence(3, &names(&["orders", "order_items"])),
            "3 tables were written; orders and order_items were not."
        );
        assert_eq!(
            written_sentence(1, &names(&["orders"])),
            "1 table was written; orders was not."
        );
        assert_eq!(
            written_sentence(2, &names(&["a", "b", "c", "d", "e"])),
            "2 tables were written; a, b, c and 2 more were not."
        );
        assert_eq!(
            written_sentence(0, &names(&["orders"])),
            "No table was written."
        );
    }
}
