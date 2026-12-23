//! Find in the results: the bar of `find_bar.rs` over the grid of one Result tab, without Replace
//! and Find in Selection. It finds in the text of each loaded cell as Copy writes it, off the UI
//! thread, and counts cells.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::component::h_flex;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::table::TableState;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::Value;
use qd_engine::ResultBuffer;
use qd_export::value_text;
use rust_i18n::t;

use crate::dialog::Dismiss;
use crate::find::{Invalid, Options, Pattern};
use crate::find_bar::{self, Count, HEIGHT};
use crate::grid::ResultGrid;
use crate::theme::{TEXT_SM, color, tokens};
use crate::tree::count_text;
use crate::{Find, FindNext, FindPrevious, ReplaceAll, ShowReplace};

/// Of the ids of the bar: `result-find-input`, `result-find-case`…
const PREFIX: &str = "result-find";
/// Rows searched in one go off the UI thread; the count and the tints show what is found
/// between them.
const CHUNK: usize = 50_000;
/// A first search that runs longer says it is counting.
const COUNTING_AFTER: Duration = Duration::from_millis(300);

type Table = Entity<TableState<ResultGrid>>;

/// An edited or saved cell, with the text it showed when it was last searched.
type Edited = ((usize, usize), Option<String>);

pub struct ResultFind {
    table: Table,
    open: bool,
    query: Entity<InputState>,
    options: Options,
    pattern: Result<Option<Pattern>, Invalid>,
    /// Rows `0..searched` are searched.
    searched: usize,
    /// The filters of the grid this search went by: the rows shown change with them.
    epoch: u64,
    /// Find goes to the first cell found at or after this one, its row as shown, when a search
    /// starts.
    from: (usize, usize),
    /// Since when the first search of a query runs; more rows later are searched without it.
    counting: Option<Instant>,
    search: Option<Task<()>>,
    tick: Option<Task<()>>,
    edited: Vec<Edited>,
    drawn: Rc<Cell<Pixels>>,
    _subscriptions: Vec<Subscription>,
}

impl ResultFind {
    pub fn new(table: Table, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(t!("find.placeholder")));
        let subscriptions = vec![
            cx.subscribe_in(
                &query,
                window,
                |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => this.restart(cx),
                    InputEvent::PressEnter {
                        secondary: false,
                        shift,
                    } => this.step(!shift, cx),
                    _ => {}
                },
            ),
            // More rows, edits, and the end of the result.
            cx.observe(&table, |this, _, cx| this.follow(cx)),
        ];
        Self {
            table,
            open: false,
            query,
            options: Options::default(),
            pattern: Ok(None),
            searched: 0,
            epoch: 0,
            from: (0, 0),
            counting: None,
            search: None,
            tick: None,
            edited: Vec::new(),
            drawn: Rc::default(),
            _subscriptions: subscriptions,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The room the bar takes over the grid: none while it is closed.
    pub fn height(&self) -> Pixels {
        if self.open {
            self.drawn.get().max(px(HEIGHT))
        } else {
            px(0.)
        }
    }

    pub fn query(&self) -> &Entity<InputState> {
        &self.query
    }

    /// Whether the first search of the query still runs.
    pub fn is_counting(&self) -> bool {
        self.counting.is_some()
    }

    /// `⌘F` in the grid: the field takes the focus, its text selected.
    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_open = std::mem::replace(&mut self.open, true);
        self.query.update(cx, |query, cx| {
            query.focus(window, cx);
            query.select_all(window, cx);
        });
        if !was_open {
            self.restart(cx);
        }
        cx.notify();
    }

    /// `Esc` or ×: the text to find stays, the focus goes back to the grid.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.open = false;
        self.stop();
        self.table.update(cx, |table, cx| {
            table.delegate_mut().found.clear();
            cx.notify();
        });
        let grid = self.table.read(cx).focus_handle(cx);
        window.focus(&grid, cx);
        cx.notify();
    }

    /// The next cell found after the selected one, or the one before it, in the order the
    /// cells show, round from the last to the first.
    pub fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let table = self.table.read(cx);
        let selected = table
            .selected_cell()
            .and_then(|(row, col)| Some((row, col.checked_sub(1)?)));
        let grid = table.delegate();
        let found = &grid.found;
        let count = found.cells.len();
        if count == 0 {
            return;
        }
        let place = |cell| grid.place_of(cell);
        let on = found
            .current
            .filter(|&at| Some(place(found.cells[at])) == selected);
        let next = match (on, forward, selected) {
            (Some(at), true, _) => (at + 1) % count,
            (Some(at), false, _) => (at + count - 1) % count,
            (None, true, Some(cell)) => {
                found.cells.partition_point(|&found| place(found) <= cell) % count
            }
            (None, false, Some(cell)) => found
                .cells
                .partition_point(|&found| place(found) < cell)
                .checked_sub(1)
                .unwrap_or(count - 1),
            (None, true, None) => 0,
            (None, false, None) => count - 1,
        };
        self.go(next, cx);
    }

    fn go(&mut self, at: usize, cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| {
            let grid = table.delegate_mut();
            grid.found.current = Some(at);
            let cell = grid.found.cells[at];
            ResultGrid::go_to(table, cell, cx);
        });
        cx.notify();
    }

    fn toggle(&mut self, option: find_bar::Flip, cx: &mut Context<Self>) {
        let on = option(&mut self.options);
        *on = !*on;
        self.restart(cx);
    }

    fn stop(&mut self) {
        self.search = None;
        self.tick = None;
        self.counting = None;
    }

    /// A new text or option: finds again from the first row.
    fn restart(&mut self, cx: &mut Context<Self>) {
        self.stop();
        self.searched = 0;
        self.epoch = self.table.read(cx).delegate().epoch();
        self.edited.clear();
        self.pattern = Pattern::new(&self.query.read(cx).value(), self.options);
        self.from = self
            .table
            .read(cx)
            .selected_cell()
            .map_or((0, 0), |(row, col)| (row, col.saturating_sub(1)));
        self.table.update(cx, |table, cx| {
            table.delegate_mut().found.clear();
            cx.notify();
        });
        if self.open && matches!(self.pattern, Ok(Some(_))) {
            self.counting = Some(Instant::now());
            self.tick = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(COUNTING_AFTER).await;
                this.update(cx, |_, cx| cx.notify()).ok();
            }));
        }
        self.resume(cx);
        cx.notify();
    }

    /// Searches the rows taken in and not searched yet; rows that come in while it runs are
    /// searched before it ends. Sorted or filtered, rows are taken in once they are in their
    /// places, always the first rows loaded; the grid leaves out the cells of the rows a filter
    /// keeps out.
    fn resume(&mut self, cx: &mut Context<Self>) {
        if !self.open || self.search.is_some() {
            return;
        }
        let Ok(Some(pattern)) = &self.pattern else {
            return;
        };
        let grid = self.table.read(cx).delegate();
        let Some(buffer) = grid.buffer() else {
            return;
        };
        if self.searched >= grid.taken() {
            self.counting = None;
            return;
        }
        let pattern = pattern.clone();
        self.search = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(rows) = this.read_with(cx, |this, cx| {
                    let taken = this.table.read(cx).delegate().taken();
                    this.searched..(this.searched + CHUNK).min(taken)
                }) else {
                    return;
                };
                if rows.is_empty() {
                    break;
                }
                let cells = cx
                    .background_executor()
                    .spawn({
                        let (buffer, pattern, rows) =
                            (buffer.clone(), pattern.clone(), rows.clone());
                        async move { search(&buffer, rows, &pattern) }
                    })
                    .await;
                if this
                    .update(cx, |this, cx| this.found(rows, cells, cx))
                    .is_err()
                {
                    return;
                }
            }
            this.update(cx, |this, cx| this.done(cx)).ok();
        }));
    }

    /// What a part of the search found, read again where an edit shows other text.
    fn found(
        &mut self,
        rows: Range<usize>,
        mut cells: Vec<(usize, usize)>,
        cx: &mut Context<Self>,
    ) {
        let Ok(Some(pattern)) = &self.pattern else {
            return;
        };
        let from = self.from;
        let go = self.table.update(cx, |table, cx| {
            let grid = table.delegate();
            // The rows added are not in the buffer: the first part reads them as they show.
            let changed: Vec<_> = grid
                .edit
                .changed()
                .into_iter()
                .filter(|(row, _)| rows.contains(row))
                .chain(
                    (rows.start == 0)
                        .then(|| grid.added_cells())
                        .into_iter()
                        .flatten(),
                )
                .collect();
            if !changed.is_empty() {
                cells.retain(|cell| !changed.contains(cell));
                cells.extend(changed.into_iter().filter(|&(row, col)| {
                    grid.shown_text(row, col)
                        .is_some_and(|text| pattern.finds(&text))
                }));
            }
            table.delegate_mut().add_found(cells);
            cx.notify();
            let grid = table.delegate();
            if grid.found.current.is_some() {
                return None;
            }
            let at = grid
                .found
                .cells
                .partition_point(|&cell| grid.place_of(cell) < from);
            (at < grid.found.cells.len()).then_some(at)
        });
        self.searched = rows.end;
        self.edited = edited(self.table.read(cx).delegate(), self.searched);
        if let Some(at) = go {
            self.go(at, cx);
        }
        cx.notify();
    }

    fn done(&mut self, cx: &mut Context<Self>) {
        self.search = None;
        self.tick = None;
        self.counting = None;
        let first = {
            let found = &self.table.read(cx).delegate().found;
            (found.current.is_none() && !found.cells.is_empty()).then_some(0)
        };
        if let Some(at) = first {
            self.go(at, cx);
        }
        // Rows that came in after the last part looked for them.
        self.resume(cx);
        cx.notify();
    }

    /// The grid changed: more rows to search, an edit that changes what a cell shows, or a
    /// filter that shows other rows.
    fn follow(&mut self, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        if self.table.read(cx).delegate().epoch() != self.epoch {
            self.restart(cx);
            return;
        }
        let Ok(Some(pattern)) = &self.pattern else {
            return;
        };
        let now = edited(self.table.read(cx).delegate(), self.searched);
        if now != self.edited {
            let mut cells: Vec<(usize, usize)> = self
                .edited
                .iter()
                .chain(&now)
                .map(|(cell, _)| *cell)
                .collect();
            cells.sort_unstable();
            cells.dedup();
            let pattern = pattern.clone();
            self.table.update(cx, |table, cx| {
                let grid = table.delegate();
                let hits: Vec<_> = cells
                    .iter()
                    .map(|&(row, col)| {
                        grid.shown_text(row, col)
                            .is_some_and(|text| pattern.finds(&text))
                    })
                    .collect();
                table.delegate_mut().refound(cells.into_iter().zip(hits));
                cx.notify();
            });
            self.edited = now;
            cx.notify();
        }
        self.resume(cx);
    }

    fn count(&self, cx: &App) -> Option<Count> {
        if let Some(since) = self.counting {
            return (since.elapsed() >= COUNTING_AFTER).then_some(Count::Counting);
        }
        let found = &self.table.read(cx).delegate().found;
        find_bar::count(&self.pattern, found.cells.len(), found.current)
    }
}

/// The cells of `rows` whose text, as Copy writes it, has a match. NULL has no text: it is
/// not the word `NULL`.
pub fn search(buffer: &ResultBuffer, rows: Range<usize>, pattern: &Pattern) -> Vec<(usize, usize)> {
    let mut cells = Vec::new();
    let mut scratch = String::new();
    let start = rows.start;
    for (ix, row) in buffer.rows(rows).iter().enumerate() {
        for (col, value) in row.iter().enumerate() {
            if matches!(value, Value::Null) {
                continue;
            }
            if pattern.finds(value_text(value, &mut scratch)) {
                cells.push((start + ix, col));
            }
        }
    }
    cells
}

/// The edited and saved cells of the rows searched, and the cells of rows added once the search
/// began, with the text they show.
fn edited(grid: &ResultGrid, searched: usize) -> Vec<Edited> {
    let added = (searched > 0).then(|| grid.added_cells());
    grid.edit
        .changed()
        .into_iter()
        .filter(|(row, _)| *row < searched)
        .chain(added.into_iter().flatten())
        .map(|(row, col)| ((row, col), grid.shown_text(row, col)))
        .collect()
}

impl Render for ResultFind {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let grid = self.table.read(cx).delegate();
        let (found, loaded, whole) = (grid.found.cells.len(), grid.loaded(), grid.whole());
        let bad = self.counting.is_none() && find_bar::bad(&self.pattern, found);
        let loaded: Option<SharedString> =
            (!whole).then(|| t!("find.loaded_rows", rows = count_text(loaded)).into());
        find_bar::frame(PREFIX, &self.drawn, cx)
            .test_support()
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.close(window, cx)))
            .on_action(cx.listener(|this, _: &Find, window, cx| this.show(window, cx)))
            .on_action(cx.listener(|this, _: &FindNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &FindPrevious, _, cx| this.step(false, cx)))
            // The results have nothing to replace: the keys stay here rather than reach the
            // editor's bar.
            .on_action(|_: &ShowReplace, _, _| {})
            .on_action(|_: &ReplaceAll, _, _| {})
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(find_bar::field(
                        &self.query,
                        PREFIX,
                        self.count(cx),
                        bad,
                        window,
                        cx,
                    ))
                    .child(h_flex().gap(px(6.)).children(find_bar::options(
                        PREFIX,
                        self.options,
                        Self::toggle,
                        cx,
                    )))
                    .child(find_bar::steps(PREFIX, found == 0, Self::step, cx))
                    .child(div().flex_1())
                    .when_some(loaded, |line, loaded| {
                        line.child(
                            div()
                                .id("result-find-loaded")
                                .test_support()
                                .aria_label(loaded.clone())
                                .flex_none()
                                .text_size(px(TEXT_SM))
                                .text_color(color(tokens.fg2))
                                .child(loaded),
                        )
                    })
                    .child(find_bar::close(PREFIX, Self::close, cx)),
            )
            .children(find_bar::error(PREFIX, &self.pattern, cx))
    }
}
