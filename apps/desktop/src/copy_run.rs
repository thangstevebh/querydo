//! A running Copy Tables: its list of tables, which Run in Background closes and the toast opens
//! again. The window keeps it, and after its end too, so the toast can still show what failed.

use std::collections::BTreeSet;
use std::ops::Range;
use std::time::{Duration, SystemTime};

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::Error;
use qd_engine::{
    CopyEnd, CopyFailure, CopyStage, CopyState, CopyStatus, CopySummary, PartKind, Side, TablesCopy,
};
use qd_store::{ConnectionId, Status};
use rust_i18n::t;
use tokio::sync::watch;

use crate::connect;
use crate::copy_tables::CopyStart;
use crate::dialog::{self, Confirm, Dismiss};
use crate::export::{all_names, some_names};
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
/// Sentences about missing indexes, checks and keys before the rest are counted in one.
const PARTS_SAID: usize = 3;

pub enum CopyRunEvent {
    /// Run in Background, or Close once it ended.
    Hidden,
    Ended,
    ShowInTree,
}

impl EventEmitter<CopyRunEvent> for CopyRun {}

/// How many of the tables are at each state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub total: usize,
    pub done: usize,
    pub failed: usize,
}

struct Ended {
    end: End,
    elapsed: Duration,
}

enum End {
    Finished,
    Cancelled,
    Lost(String),
    /// A pair of connections did not open: the connection, and the reason.
    NotConnected(String, SharedString),
    /// The engine stopped.
    Stopped,
}

/// What History keeps of a copy.
pub struct CopyEntry {
    pub text: String,
    pub started_at: SystemTime,
    pub duration: Duration,
    pub status: Status,
    pub rows: Option<u64>,
    pub error: Option<String>,
}

pub struct CopyRun {
    pub source: ConnectionId,
    pub target: ConnectionId,
    from: String,
    to: String,
    namespace: String,
    into: String,
    copy: TablesCopy,
    told: BTreeSet<(String, String)>,
    stage: watch::Receiver<CopyStage>,
    started_at: SystemTime,
    cancelling: bool,
    ended: Option<Ended>,
    list: UniformListScrollHandle,
    focus: FocusHandle,
    enter: FocusHandle,
    work: Option<Task<()>>,
    tick: Option<Task<()>>,
}

impl Drop for CopyRun {
    fn drop(&mut self) {
        self.copy.cancel();
    }
}

impl CopyRun {
    pub fn new(start: CopyStart, cx: &mut Context<Self>) -> Self {
        let CopyStart {
            source,
            target,
            namespace,
            into,
            copy,
            told,
        } = start;
        let copying = connect::copy_tables(copy.clone(), cx);
        let work = cx.spawn(async move |this, cx| {
            let summary = copying.await;
            let _ = this.update(cx, |this, cx| this.end(summary, cx));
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
            source: source.id,
            target: target.id,
            from: source.name,
            to: target.name,
            namespace,
            into,
            stage: copy.stage(),
            copy,
            told,
            started_at: SystemTime::now(),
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
            total: self.copy.len(),
            ..Counts::default()
        };
        for ix in 0..self.copy.len() {
            match self.copy.status(ix).state {
                CopyState::Done => counts.done += 1,
                CopyState::Failed(_) => counts.failed += 1,
                _ => {}
            }
        }
        counts
    }

    pub fn running(&self) -> bool {
        self.ended.is_none()
    }

    pub fn from_name(&self) -> &str {
        &self.from
    }

    pub fn to_name(&self) -> &str {
        &self.to
    }

    /// The schema the tables went to, for Show in Tree.
    pub fn into_schema(&self) -> &str {
        &self.into
    }

    pub fn cancelling(&self) -> bool {
        self.cancelling
    }

    /// The button of `Enter`, which has the focus when the list opens.
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.enter
    }

    /// Stops it. Tables already copied stay; the one being copied leaves nothing.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.ended.is_some() {
            return;
        }
        self.copy.cancel();
        self.cancelling = true;
        cx.notify();
    }

    /// The app quits: no time to wait for the tables being copied.
    pub fn quit(&self) {
        self.copy.cancel();
    }

    /// New tables come into sight while the end of the list shows.
    fn follow(&mut self, cx: &mut Context<Self>) {
        if self.list.is_scrolled_to_end() != Some(false) {
            self.list.scroll_to_bottom();
        }
        cx.notify();
    }

    fn end(&mut self, summary: Option<CopySummary>, cx: &mut Context<Self>) {
        let (end, elapsed) = match summary {
            None => (End::Stopped, Duration::ZERO),
            Some(summary) => {
                if let Some(error) = &summary.refused {
                    tracing::warn!(
                        pairs = summary.pairs,
                        %error,
                        "Copy Tables went on with fewer connections"
                    );
                }
                let end = match summary.end {
                    CopyEnd::Finished => End::Finished,
                    CopyEnd::Cancelled => End::Cancelled,
                    CopyEnd::Failed { side, error } => {
                        let name = match side {
                            Side::From => self.from.clone(),
                            Side::To => self.to.clone(),
                        };
                        match error {
                            Error::ConnectionLost { .. } => End::Lost(name),
                            error => End::NotConnected(name, connect::reason(error.to_string())),
                        }
                    }
                };
                (end, summary.elapsed)
            }
        };
        self.ended = Some(Ended { end, elapsed });
        self.cancelling = false;
        self.work = None;
        self.tick = None;
        cx.emit(CopyRunEvent::Ended);
        cx.notify();
    }

    /// The tables listed: those that had their turn while it runs, every one after its end.
    fn listed(&self) -> Vec<usize> {
        (0..self.copy.len())
            .filter(|&ix| {
                self.ended.is_some() || !matches!(self.copy.status(ix).state, CopyState::Waiting)
            })
            .collect()
    }

    /// How it ended, as the toast says it.
    pub fn outcome(&self) -> Option<(Tone, SharedString)> {
        let ended = self.ended.as_ref()?;
        let counts = self.counts();
        let (from, to) = (&self.from, &self.to);
        let outcome = match &ended.end {
            End::Finished if counts.failed > 0 => (
                Tone::Warn,
                t!(
                    "copy_tables.toast_some",
                    done = count(counts.done),
                    total = count(counts.total),
                    from = from,
                    to = to,
                    failed = count(counts.failed)
                )
                .into(),
            ),
            End::Finished => {
                let took = time(ended.elapsed);
                let text = match counts.done {
                    1 => t!(
                        "copy_tables.toast_done_one",
                        from = from,
                        to = to,
                        time = took
                    ),
                    done => t!(
                        "copy_tables.toast_done",
                        count = count(done),
                        from = from,
                        to = to,
                        time = took
                    ),
                };
                (Tone::Ok, text.into())
            }
            End::Cancelled => (
                Tone::Info,
                t!("copy_tables.cancelled", copied = self.copied()).into(),
            ),
            End::Lost(connection) => (
                Tone::Err,
                t!(
                    "copy_tables.lost",
                    connection = connection,
                    copied = self.copied()
                )
                .into(),
            ),
            End::NotConnected(connection, reason) => (
                Tone::Err,
                t!(
                    "copy_tables.stopped_by",
                    connection = connection,
                    reason = reason,
                    copied = self.copied()
                )
                .into(),
            ),
            End::Stopped => (
                Tone::Err,
                t!(
                    "copy_tables.engine_stopped",
                    reason = t!("connection.engine_stopped"),
                    copied = self.copied()
                )
                .into(),
            ),
        };
        Some(outcome)
    }

    /// Whether a table went in: Show in Tree has something to show.
    pub fn copied_any(&self) -> bool {
        self.counts().done > 0
    }

    /// `3 tables were copied; orders and order_items were not.`
    fn copied(&self) -> String {
        let not: Vec<String> = (0..self.copy.len())
            .filter(|&ix| !matches!(self.copy.status(ix).state, CopyState::Done))
            .map(|ix| self.copy.name(ix).to_owned())
            .collect();
        copied_sentence(self.copy.len() - not.len(), &not)
    }

    /// The entry of History, once it ended.
    pub fn entry(&self) -> Option<CopyEntry> {
        let ended = self.ended.as_ref()?;
        let counts = self.counts();
        let names: Vec<String> = (0..self.copy.len())
            .map(|ix| self.copy.name(ix).to_owned())
            .collect();
        let rows: u64 = (0..self.copy.len())
            .map(|ix| self.copy.status(ix))
            .filter(|status| matches!(status.state, CopyState::Done))
            .map(|status| status.rows)
            .sum();
        let (status, error) = match &ended.end {
            End::Finished => (Status::Ok, None),
            End::Cancelled => (Status::Cancelled, None),
            End::Lost(connection) => (
                Status::Error,
                Some(t!("copy_tables.lost_error", connection = connection).to_string()),
            ),
            End::NotConnected(connection, reason) => (
                Status::Error,
                Some(
                    t!(
                        "copy_tables.not_connected",
                        connection = connection,
                        reason = reason
                    )
                    .to_string(),
                ),
            ),
            End::Stopped => (
                Status::Error,
                Some(t!("connection.engine_stopped").to_string()),
            ),
        };
        Some(CopyEntry {
            text: history_text(
                (&self.from, &self.namespace),
                &self.into,
                &names,
                rows,
                counts.failed,
            ),
            started_at: self.started_at,
            duration: ended.elapsed,
            status,
            rows: Some(rows),
            error,
        })
    }

    fn title(&self, counts: Counts) -> String {
        let (from, to) = (&self.from, &self.to);
        let (total, done) = (count(counts.total), count(counts.done));
        match self.ended.as_ref().map(|ended| &ended.end) {
            None if counts.total == 1 => t!("copy_tables.running_one", from = from, to = to).into(),
            None => t!("copy_tables.running", count = total, from = from, to = to).into(),
            Some(End::Finished) if counts.failed > 0 => t!(
                "copy_tables.ended_some",
                done = done,
                total = total,
                from = from,
                to = to
            )
            .into(),
            Some(End::Finished) if counts.total == 1 => {
                t!("copy_tables.ended_one", from = from, to = to).into()
            }
            Some(End::Finished) => {
                t!("copy_tables.ended", count = total, from = from, to = to).into()
            }
            Some(End::Cancelled) => t!("copy_tables.ended_cancelled").into(),
            Some(_) => t!("copy_tables.ended_failed").into(),
        }
    }

    /// `1 of 5 done · 1 failed · into public`, and what the copy does last.
    fn subtitle(&self, counts: Counts) -> String {
        let mut parts: Vec<String> = vec![
            t!(
                "copy_tables.progress",
                done = count(counts.done),
                total = count(counts.total)
            )
            .into(),
        ];
        if counts.failed > 0 {
            parts.push(t!("copy_tables.failed", count = count(counts.failed)).into());
        }
        parts.push(t!("copy_tables.into", schema = self.into).into());
        match &self.ended {
            None if *self.stage.borrow() == CopyStage::ForeignKeys => {
                parts.push(t!("copy_tables.adding_keys").into())
            }
            Some(Ended {
                end: End::Finished,
                elapsed,
            }) => parts.push(t!("copy_tables.in_time", time = time(*elapsed)).into()),
            _ => {}
        }
        parts.join(" · ")
    }

    fn rows(&self, listed: &[usize], range: Range<usize>, cx: &App) -> Vec<AnyElement> {
        let tokens = tokens(cx);
        range
            .filter_map(|at| Some((at, *listed.get(at)?)))
            .map(|(at, ix)| {
                let name: SharedString = self.copy.name(ix).to_owned().into();
                let status = self.copy.status(ix);
                let failed = matches!(status.state, CopyState::Failed(_));
                let detail = detail(&status);
                let icon = |icon: IconName, ink: u32| {
                    Icon::new(icon)
                        .size(px(ICON_SM))
                        .flex_none()
                        .text_color(color(ink))
                        .into_any_element()
                };
                let lead = match &status.state {
                    CopyState::Done => icon(IconName::CircleCheck, tokens.ok),
                    CopyState::Failed(_) => icon(IconName::CircleX, tokens.err),
                    CopyState::Creating | CopyState::Copying | CopyState::Indexing
                        if self.running() =>
                    {
                        ui::spinner::spinner(cx).into_any_element()
                    }
                    _ => icon(IconName::Ban, tokens.fg2),
                };
                let line = h_flex()
                    .id(("copy-run-row", at))
                    .test_support()
                    .aria_label(SharedString::from(format!("{name} {detail}")))
                    .w_full()
                    .h(px(ROW_HEIGHT))
                    .px(px(10.))
                    .gap(px(6.))
                    .when(at > 0, |line| line.border_t_1())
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
                        ("copy-run-tip", at),
                        line,
                        Tooltip::new(("copy-run-tooltip", at), detail).max_width(420.),
                    )
                    .w_full()
                    .into_any_element(),
                    false => line.into_any_element(),
                }
            })
            .collect()
    }

    /// What tables copied do not have: a sentence each, the rest counted in one. Keys the dialog
    /// said would be missing are not said again.
    fn missing(&self) -> Vec<String> {
        let mut said = Vec::new();
        for ix in 0..self.copy.len() {
            let table = self.copy.name(ix);
            for part in self.copy.status(ix).missing {
                if part.kind == PartKind::ForeignKey
                    && self.told.contains(&(table.to_owned(), part.name.clone()))
                {
                    continue;
                }
                let key = match part.kind {
                    PartKind::Index => "copy_tables.no_index",
                    PartKind::Check => "copy_tables.no_check",
                    PartKind::ForeignKey => "copy_tables.no_key",
                };
                said.push((
                    format!("{table}.{}", part.name),
                    t!(
                        key,
                        table = table,
                        name = part.name,
                        reason = connect::reason(&part.reason)
                    )
                    .to_string(),
                ));
            }
        }
        if said.len() <= PARTS_SAID + 1 {
            return said.into_iter().map(|(_, text)| text).collect();
        }
        let rest: Vec<String> = said[PARTS_SAID..]
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        let mut sentences: Vec<String> = said[..PARTS_SAID]
            .iter()
            .map(|(_, text)| text.clone())
            .collect();
        sentences.push(
            t!(
                "copy_tables.more_missing",
                count = count(rest.len()),
                names = some_names(&rest)
            )
            .into(),
        );
        sentences
    }

    fn messages(&self, cx: &App) -> Vec<AnyElement> {
        let mut messages: Vec<AnyElement> = self
            .missing()
            .into_iter()
            .map(|text| ui::message::plain("copy-run-missing", Tone::Warn, text.into(), cx))
            .collect();
        if let Some(ended) = &self.ended
            && !matches!(ended.end, End::Finished)
            && let Some((tone, text)) = self.outcome()
        {
            messages.push(ui::message::plain("copy-run-outcome", tone, text, cx));
        }
        messages
    }

    fn list(&self, listed: Vec<usize>, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let room = (f32::from(window.viewport_size().height) - 300.).max(4. * ROW_HEIGHT);
        let shown = self.copy.len().min(ROWS_SHOWN) as f32;
        let frame = div()
            .id("copy-run-list")
            .test_support()
            .relative()
            .h(px((shown * ROW_HEIGHT + 2.).min(room)))
            .border_1()
            .border_color(color(tokens.line))
            .bg(color(tokens.bg));
        if listed.is_empty() {
            let waiting = t!("copy_tables.connecting", from = self.from, to = self.to);
            return frame
                .child(div().px(px(10.)).py(px(3.)).when(self.running(), |line| {
                    line.child(ui::spinner::waiting(waiting, cx))
                }))
                .into_any_element();
        }
        let rows = listed.len();
        frame
            .child(
                uniform_list(
                    "copy-run-rows",
                    rows,
                    cx.processor(move |this, range, _, cx| this.rows(&listed, range, cx)),
                )
                .track_scroll(&self.list)
                .size_full(),
            )
            .vertical_scrollbar(&self.list)
            .into_any_element()
    }

    fn hide(&mut self, cx: &mut Context<Self>) {
        cx.emit(CopyRunEvent::Hidden);
    }
}

/// What the right of a line says.
fn detail(status: &CopyStatus) -> String {
    let rows = match status.rows {
        1 => t!("copy_tables.rows_one").to_string(),
        rows => t!("copy_tables.rows", rows = count(rows as usize)).to_string(),
    };
    match &status.state {
        CopyState::Waiting | CopyState::Stopped => t!("copy_tables.not_copied").into(),
        CopyState::Creating => t!("copy_tables.creating").into(),
        CopyState::Copying => rows,
        CopyState::Indexing => format!("{rows} · {}", t!("copy_tables.adding_indexes")),
        CopyState::Done => format!("{rows} · {}", time(status.elapsed)),
        CopyState::Failed(failure) => match failure.as_ref() {
            CopyFailure::Query(error) => connect::reason(error.to_string()).to_string(),
            CopyFailure::HasRows => t!("copy_tables.has_rows_now").into(),
            CopyFailure::Gone => t!("copy_tables.gone").into(),
        },
    }
}

fn copied_sentence(copied: usize, not: &[String]) -> String {
    let names = all_names(not);
    let rest = match not.len() {
        0 => return String::new(),
        1 => t!("copy_tables.not_one", names = names),
        _ => t!("copy_tables.not_some", names = names),
    };
    match copied {
        0 => t!("copy_tables.copied_none").into(),
        1 => t!("copy_tables.copied_one", rest = rest).into(),
        copied => t!("copy_tables.copied", count = count(copied), rest = rest).into(),
    }
}

/// `-- Copy 5 tables from shop-staging (public) into public: customers, … · 4,218,271 rows ·
/// 1 failed`: every table, so History finds the copy by any of them.
fn history_text(
    (from, schema): (&str, &str),
    into: &str,
    names: &[String],
    rows: u64,
    failed: usize,
) -> String {
    let (tables, names) = (names.len(), names.join(", "));
    let mut text = match tables {
        1 => t!(
            "copy_tables.history_one",
            from = from,
            schema = schema,
            into = into,
            names = names
        ),
        tables => t!(
            "copy_tables.history",
            count = count(tables),
            from = from,
            schema = schema,
            into = into,
            names = names
        ),
    }
    .to_string();
    let rows = match rows {
        1 => t!("copy_tables.history_one_row").to_string(),
        rows => t!("copy_tables.history_rows", rows = count(rows as usize)).to_string(),
    };
    text.push_str(&format!(" · {rows}"));
    if failed > 0 {
        let failed = t!("copy_tables.history_failed", count = count(failed));
        text.push_str(&format!(" · {failed}"));
    }
    text
}

impl Render for CopyRun {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let counts = self.counts();
        let running = self.running();
        let title: SharedString = self.title(counts).into();
        let subtitle: SharedString = self.subtitle(counts).into();
        let tree = !running && self.copied_any();
        let messages = self.messages(cx);

        let footer = dialog::footer(cx)
            .when(running, |footer| {
                let label = match self.cancelling {
                    true => t!("copy_tables.cancelling"),
                    false => t!("copy_tables.cancel"),
                };
                footer.child(ui::button::off(
                    ui::button::button("copy-run-cancel", None, label, Look::Plain, cx).on_click(
                        cx.listener(|this, _, window, cx| {
                            // This button goes as the copy ends, and Enter is then Close.
                            window.focus(&this.enter, cx);
                            this.cancel(cx)
                        }),
                    ),
                    self.cancelling,
                ))
            })
            .child(div().flex_1())
            .when(tree, |footer| {
                footer.child(
                    ui::button::button(
                        "copy-run-tree",
                        None,
                        t!("copy_tables.show_in_tree"),
                        Look::Plain,
                        cx,
                    )
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(CopyRunEvent::ShowInTree))),
                )
            })
            .child({
                let label = match running {
                    true => t!("copy_tables.background"),
                    false => t!("copy_tables.close"),
                };
                ui::button::button("copy-run-hide", None, label, Look::Primary, cx)
                    .track_focus(&self.enter)
                    .on_click(cx.listener(|this, _, _, cx| this.hide(cx)))
            });

        dialog::panel("copy-run-panel", WIDTH, cx)
            .key_context(dialog::CONTEXT)
            .on_action(cx.listener(|this, _: &Confirm, _, cx| this.hide(cx)))
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| this.hide(cx)))
            .test_support()
            .text_size(px(TEXT))
            .child(
                dialog::heading()
                    .child(title.clone())
                    .id("copy-run-title")
                    .test_support()
                    .aria_label(title),
            )
            .child(
                dialog::explanation(subtitle.clone(), cx)
                    .id("copy-run-subtitle")
                    .test_support()
                    .aria_label(subtitle),
            )
            .child(
                dialog::body()
                    .child(self.list(self.listed(), window, cx))
                    .children(messages)
                    .when(running, |body| {
                        body.child(
                            div()
                                .text_size(px(TEXT_SM))
                                .text_color(color(tokens.fg2))
                                .child(t!("copy_tables.awake").to_string()),
                        )
                    }),
            )
            .child(footer)
            .focus_trap("copy-run", &self.focus)
    }
}

#[cfg(test)]
mod tests {
    use super::{copied_sentence, history_text};

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn the_end_names_the_tables_not_copied() {
        assert_eq!(
            copied_sentence(3, &names(&["order_items", "orders"])),
            "3 tables were copied; order_items and orders were not."
        );
        assert_eq!(
            copied_sentence(1, &names(&["orders"])),
            "1 table was copied; orders was not."
        );
        assert_eq!(
            copied_sentence(0, &names(&["orders"])),
            "No table was copied."
        );
        assert_eq!(copied_sentence(2, &[]), "");
    }

    #[test]
    fn history_says_where_from_where_to_and_every_table() {
        assert_eq!(
            history_text(
                ("shop-staging", "public"),
                "public",
                &names(&[
                    "customers",
                    "order_items",
                    "orders",
                    "payments",
                    "shipments"
                ]),
                4_218_271,
                1
            ),
            "-- Copy 5 tables from shop-staging (public) into public: customers, order_items, \
             orders, payments, shipments · 4,218,271 rows · 1 failed"
        );
        assert_eq!(
            history_text(("a", "main"), "main", &names(&["t"]), 1, 0),
            "-- Copy 1 table from a (main) into main: t · 1 row"
        );
        assert_eq!(
            history_text(("a", "public"), "public_test", &names(&["t", "u"]), 0, 0),
            "-- Copy 2 tables from a (public) into public_test: t, u · 0 rows"
        );
    }
}
