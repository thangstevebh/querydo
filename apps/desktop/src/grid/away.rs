//! The documents of a grid as they are after a run over many of them: read again in their places, and
//! only so many of them. The others leave the grid, and come back a part at a time, read again, as
//! it scrolls to them.

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::table::TableState;
use gpui_kit::*;
use qd_core::DocumentBytes;

use super::ResultGrid;
use crate::edit::is_added;

/// How many come back at once.
pub const COME_BACK: usize = 1_000;

/// Which of the rows that are not there: those before the rows of the grid, or those after them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Before,
    After,
}

type AskBack = Rc<dyn Fn(Side, &mut App)>;

#[derive(Default)]
pub(super) struct Away {
    /// Of the rows as loaded, those the grid still has; `None` for all of them. The end is
    /// `usize::MAX` once no row after them is missing, so that rows loaded later show.
    kept: Option<Range<usize>>,
    /// Asks for rows of a side; `None` once they can't be read any more.
    ask: Option<AskBack>,
}

/// What the server has now of a document of the grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Now {
    Same,
    Is(DocumentBytes),
    Gone,
}

impl ResultGrid {
    /// Some of the rows loaded are not in the grid.
    pub fn is_cut(&self) -> bool {
        self.away.kept.is_some()
    }

    pub(super) fn first(&self) -> usize {
        self.away.kept.as_ref().map_or(0, |kept| kept.start)
    }

    pub(super) fn end(&self) -> usize {
        self.away.kept.as_ref().map_or(usize::MAX, |kept| kept.end)
    }

    /// Rows of that side are not in the grid.
    pub fn lacks(&self, side: Side) -> bool {
        match side {
            Side::Before => self.first() > 0,
            Side::After => self.end() < self.loaded(),
        }
    }

    /// The rows that are not there can be asked for.
    pub fn comes_back(&self) -> bool {
        self.away.ask.is_some()
    }

    /// No row comes back any more: the connection is gone, or the server refused.
    pub fn stop_coming_back(&mut self) {
        self.away.ask = None;
    }

    pub(super) fn ask_back(&self, side: Side, cx: &mut App) {
        if let Some(ask) = self.away.ask.clone() {
            // The answer reads the grid, which is being drawn.
            cx.defer(move |cx| ask(side, cx));
        }
    }

    /// The next rows of a side to come back, as loaded.
    pub fn next_back(&self, side: Side) -> Range<usize> {
        match side {
            Side::Before => self.first().saturating_sub(COME_BACK)..self.first(),
            Side::After => {
                let end = self.end().min(self.loaded());
                end..(end + COME_BACK).min(self.loaded())
            }
        }
    }

    /// `rows` of [`Self::next_back`] are there again.
    pub fn came_back(
        table: &mut TableState<Self>,
        side: Side,
        rows: Range<usize>,
        cx: &mut Context<TableState<Self>>,
    ) {
        Self::in_place(table, cx, |grid| {
            let (first, end) = (grid.first(), grid.end());
            let kept = match side {
                Side::Before => rows.start..end,
                Side::After => first..rows.end,
            };
            grid.keep(kept);
        });
    }

    fn keep(&mut self, kept: Range<usize>) {
        let end = match kept.end < self.loaded() {
            true => kept.end,
            false => usize::MAX,
        };
        self.away.kept = (kept.start > 0 || end != usize::MAX).then_some(kept.start..end);
    }

    /// At most `most` rows around those in view: their rows as loaded or added, and which rows as
    /// loaded those are.
    pub fn around(table: &TableState<Self>, most: usize) -> (Vec<usize>, Range<usize>) {
        let grid = table.delegate();
        let shown = grid.row_count();
        let kept = grid.first()..grid.end();
        let rows =
            |shown: Range<usize>| -> Vec<usize> { shown.map(|at| grid.row_at(at)).collect() };
        if shown <= most {
            return (rows(0..shown), kept);
        }
        let near = near(table.visible_range().rows().clone(), shown, most);
        let rows = rows(near.clone());
        let loaded = || rows.iter().copied().filter(|row| !is_added(*row));
        let (Some(first), Some(last)) = (loaded().min(), loaded().max()) else {
            return (rows, kept);
        };
        let start = match near.start {
            0 => kept.start,
            _ => first,
        };
        let end = match near.end == shown {
            true => kept.end,
            false => last + 1,
        };
        (rows, start..end)
    }

    /// The rows that are not `kept` leave the grid; `ask` is called when it comes to them.
    pub fn let_go(
        table: &mut TableState<Self>,
        kept: Range<usize>,
        ask: impl Fn(Side, &mut App) + 'static,
        cx: &mut Context<TableState<Self>>,
    ) {
        Self::in_place(table, cx, |grid| {
            grid.keep(kept);
            grid.away.ask = Some(Rc::new(ask));
        });
    }

    /// The documents of `rows` as the server has them now.
    pub fn read_all_again(
        table: &mut TableState<Self>,
        rows: &[usize],
        now: Vec<Now>,
        cx: &mut Context<TableState<Self>>,
    ) {
        if now.iter().all(|now| *now == Now::Same) {
            return;
        }
        Self::in_place(table, cx, |grid| {
            let Some(read) = grid.buffer.clone() else {
                return;
            };
            let mut changed = Vec::new();
            for (&row, now) in rows.iter().zip(now) {
                match now {
                    Now::Same => {}
                    Now::Gone => grid.edit.document_deleted(row),
                    Now::Is(document) if is_added(row) => {
                        if let Some(alone) = read.alone(document) {
                            grid.edit.document_added(row, Arc::new(alone));
                        }
                    }
                    Now::Is(document) => changed.push((row, document)),
                }
            }
            read.replace_documents(changed);
            // Find looks through the documents again.
            grid.epoch += 1;
        });
        table.delegate().fill(cx);
    }

    /// Changes which rows show, and what they hold. The first row in view that still shows stays
    /// where it is, and what is selected stays selected.
    fn in_place(
        table: &mut TableState<Self>,
        cx: &mut Context<TableState<Self>>,
        change: impl FnOnce(&mut Self),
    ) {
        let view = table.visible_range().rows().clone();
        let selection = Self::selection(table);
        let grid = table.delegate_mut();
        let count = grid.row_count();
        let seen: Vec<usize> = (view.start.min(count)..view.end.min(count))
            .map(|at| grid.row_at(at))
            .collect();
        change(grid);
        grid.rows_changed();
        let mut seen = seen.into_iter().enumerate();
        let top = seen.find_map(|(down, row)| Some(grid.shown_row(row)?.saturating_sub(down)));
        if let Some(top) = top.filter(|top| *top != view.start) {
            grid.anchored = Some(top);
            table
                .vertical_scroll_handle
                .scroll_to_item_strict(top, ScrollStrategy::Top);
        }
        Self::select_again(table, selection, cx);
        cx.notify();
    }
}

/// `most` rows of `all`, with `view` in the middle where there are enough on both sides.
fn near(view: Range<usize>, all: usize, most: usize) -> Range<usize> {
    let around = most.saturating_sub(view.len()) / 2;
    let start = view
        .start
        .saturating_sub(around)
        .min(all.saturating_sub(most));
    start..(start + most).min(all)
}

#[cfg(test)]
mod tests {
    use super::near;

    #[test]
    fn the_rows_kept_are_those_around_the_view() {
        assert_eq!(near(0..30, 200, 100), 0..100);
        assert_eq!(near(20..50, 200, 100), 0..100);
        assert_eq!(near(90..120, 200, 100), 55..155);
        assert_eq!(near(170..200, 200, 100), 100..200);
        assert_eq!(near(0..0, 200, 100), 0..100);
        assert_eq!(near(10..190, 200, 100), 10..110);
    }
}
