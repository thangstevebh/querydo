//! What the tabs that read a collection without SQL share: a read under way and its time, what it
//! gave in a grid, what stands in its place, and how each is said.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::table::{TableEvent, TableState};
use gpui_kit::component::v_flex;
use gpui_kit::*;
use qd_core::Error;
use qd_engine::{ResultBuffer, Run, RunState, RunStatus};
use rust_i18n::t;

use crate::connect::{self, Failure};
use crate::grid::ResultGrid;
use crate::history::ReadAsked;
use crate::result::{self, time};
use crate::result_find::ResultFind;
use crate::result_view::{Table, small_button};
use crate::theme::{TEXT_SM, color, tokens};
use crate::ui::{self, Tone, message};
use crate::window::MainWindow;

/// How often the time of a read under way is drawn again.
const TICK: Duration = Duration::from_millis(100);

/// What stands in place of what a tab reads, while there is none.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Area {
    #[default]
    NotLoaded,
    Cancelled(Duration),
    /// The server has no such collection any more.
    Gone,
}

/// Why a read gave nothing.
pub(crate) enum Stop {
    NotConnected(Failure),
    Read(Error),
}

/// A request under way.
pub(crate) struct Work {
    pub since: Instant,
    /// The connection's name, for what the tab says at the end.
    pub name: String,
    pub cancelling: bool,
    /// Its entry of the history, once the read was sent.
    pub asked: Option<ReadAsked>,
    _task: Task<()>,
    _tick: Task<()>,
}

/// Draws the view again as the time of its work goes on.
pub(crate) fn tick<V: 'static>(cx: &Context<V>) -> Task<()> {
    cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor().timer(TICK).await;
            if this.update(cx, |_, cx| cx.notify()).is_err() {
                return;
            }
        }
    })
}

impl Work {
    pub fn new<V: 'static>(name: String, task: Task<()>, cx: &Context<V>) -> Self {
        Self {
            since: Instant::now(),
            name,
            cancelling: false,
            asked: None,
            _task: task,
            _tick: tick(cx),
        }
    }

    pub fn text(&self) -> SharedString {
        t!("result.running", time = time(self.since.elapsed())).into()
    }
}

/// What the last read that gave some rows gave, kept until the next one gives its first. `Q` is
/// what the read asked of the server.
pub(crate) struct Shown<Q> {
    pub run: Run,
    pub status: RunStatus,
    pub table: Table,
    pub find: Option<Entity<ResultFind>>,
    pub sent: Q,
    /// What the grid shows of the read, when not its own buffer.
    view: Option<Arc<ResultBuffer>>,
    _events: Subscription,
    _watch: Task<()>,
}

/// The rows go on the freeing thread, as those of a Result tab.
impl<Q> Drop for Shown<Q> {
    fn drop(&mut self) {
        // Together they keep the rows until both are freed.
        if let Some(view) = self.view.take() {
            crate::free::later(view);
        }
        crate::free::later(self.run.buffer().clone());
    }
}

impl<Q> Shown<Q> {
    /// `follow` hears of each later status, with the grid it is of.
    pub fn new<V: 'static>(
        (run, status): (Run, RunStatus),
        mut grid: ResultGrid,
        sent: Q,
        follow: fn(&mut V, EntityId, RunStatus, &mut Context<V>),
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> Self {
        grid.set_state(&status.state);
        let table = cx.new(|cx| {
            TableState::new(grid, window, cx)
                .cell_selectable(true)
                .row_selectable(true)
                .row_header(false)
                .select_on_modifier_click(false)
                .col_movable(false)
                .col_selectable(false)
                .sortable(false)
                .loop_selection(false)
        });
        table.update(cx, |table, _| {
            table.delegate_mut().scroll = table.horizontal_scroll_handle.clone();
        });
        let events = cx.subscribe(&table, |_, table, event: &TableEvent, cx| {
            table.update(cx, |table, cx| {
                result::follow_table(event, table);
                cx.notify();
            });
        });
        let watch = cx.spawn({
            let mut changes = run.status();
            let table = table.entity_id();
            async move |this, cx| {
                loop {
                    let now = changes.borrow_and_update().clone();
                    let ended = now.state.is_final();
                    let open = this
                        .update(cx, |this, cx| follow(this, table, now, cx))
                        .is_ok();
                    if !open || ended || changes.changed().await.is_err() {
                        return;
                    }
                }
            }
        });
        Self {
            run,
            status,
            table,
            find: None,
            sent,
            view: None,
            _events: events,
            _watch: watch,
        }
    }

    /// The grid shows the rows through `view`.
    pub fn view(&mut self, view: Arc<ResultBuffer>) {
        self.view = (!Arc::ptr_eq(&view, self.run.buffer())).then_some(view);
    }

    /// More rows, or the end of the read.
    pub fn came(&mut self, status: RunStatus, cx: &mut App) {
        self.table.update(cx, |table, cx| {
            table.delegate_mut().set_state(&status.state);
            ResultGrid::rows_came(table, cx);
            cx.notify();
        });
        self.status = status;
    }

    pub fn find(&mut self, window: &mut Window, cx: &mut App) -> Entity<ResultFind> {
        let table = &self.table;
        self.find
            .get_or_insert_with(|| cx.new(|cx| ResultFind::new(table.clone(), window, cx)))
            .clone()
    }
}

/// Follows a read to its first rows; to its end when the `whole` of it is asked for.
pub(crate) async fn first_rows(run: Run, whole: bool) -> Result<(Run, RunStatus), Stop> {
    let mut changes = run.status();
    loop {
        let now = changes.borrow_and_update().clone();
        if (now.state == RunState::Reading && !whole) || now.state.is_final() {
            return Ok((run, now));
        }
        if changes.changed().await.is_err() {
            return Err(Stop::Read(Error::Cancelled));
        }
    }
}

/// The driver says why it cannot connect in sentences of its own; the server's words follow
/// their code.
pub(crate) fn failure_text(error: &Error) -> SharedString {
    match error {
        Error::Connect { .. } => t!(
            "connection.not_connected",
            reason = connect::whole_reason(error)
        )
        .into(),
        error => result::error_text(error).into(),
    }
}

pub(crate) fn gone_text(collection: &str, name: &str) -> String {
    t!("collection.gone", collection = collection, name = name).into()
}

/// The read under way, in the strip of a tab whose grid still shows the one before.
pub(crate) fn progress(work: &Work, cx: &App) -> AnyElement {
    let text = work.text();
    ui::spinner::waiting(text.clone(), cx)
        .id("run-progress")
        .flex_none()
        .text_size(px(TEXT_SM))
        .text_color(color(tokens(cx).fg2))
        .test_support()
        .aria_label(text)
        .into_any_element()
}

/// The lines over the grid; none without `messages`.
pub(crate) fn lines(messages: Vec<AnyElement>, cx: &App) -> Option<AnyElement> {
    (!messages.is_empty()).then(|| {
        v_flex()
            .flex_none()
            .border_b_1()
            .border_color(color(tokens(cx).line))
            .children(messages)
            .into_any_element()
    })
}

pub(crate) fn problem_line(text: SharedString, cx: &App) -> AnyElement {
    message::plain("collection-problem", Tone::Err, text, cx)
}

pub(crate) fn capped_line(text: SharedString, cx: &App) -> AnyElement {
    message::plain("collection-capped", Tone::Warn, text, cx)
}

/// The first read of the tab, and Cancel.
pub(crate) fn waiting(
    work: &Work,
    text: SharedString,
    note: Option<SharedString>,
    cx: &Context<MainWindow>,
) -> AnyElement {
    let label: SharedString = match &note {
        Some(note) => format!("{text}\n{note}").into(),
        None => text.clone(),
    };
    ui::empty::waiting("collection-waiting", text, cx)
        .aria_label(label)
        .children(note.map(|note| div().text_center().text_size(px(TEXT_SM)).child(note)))
        .child(ui::button::off(
            small_button(
                "collection-cancel",
                Some(IconName::Square),
                t!("toolbar.cancel").into(),
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            work.cancelling,
        ))
        .into_any_element()
}

/// `collection` as the tab names it, `name` its connection unless that was deleted, and what
/// Cancel did to the server.
pub(crate) fn area(
    area: Area,
    collection: &str,
    name: Option<&str>,
    cancelled: SharedString,
    cx: &Context<MainWindow>,
) -> AnyElement {
    let Some(name) = name else {
        return ui::empty::empty("collection-load", t!("table.no_connection"), None, cx)
            .into_any_element();
    };
    match area {
        Area::NotLoaded => crate::table_tab::load(
            ("collection-load", "collection-load-button"),
            collection,
            name,
            cx,
        ),
        Area::Cancelled(after) => ui::empty::empty(
            "collection-cancelled",
            t!("result.cancelled_none", time = time(after)),
            Some(cancelled),
            cx,
        )
        .into_any_element(),
        Area::Gone => ui::empty::empty(
            "collection-gone",
            gone_text(collection, name),
            Some(t!("collection.gone_note").into()),
            cx,
        )
        .into_any_element(),
    }
}
