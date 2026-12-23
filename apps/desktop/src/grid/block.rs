//! A block of cells picked as in a spreadsheet: a drag over the cells, Shift and a click, Shift and
//! an arrow, Select Column. Its figures are worked out from the loaded rows, off the UI thread when
//! the block is large.

use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::table::TableState;
use gpui_kit::*;
use qd_core::Value;
use qd_engine::ResultBuffer;

use super::{ResultGrid, runs};
use crate::edit::is_added;
use crate::order::{self, Key};
use crate::summary::{Summary, Tally};

/// Two corners, rows as shown and columns as the table counts them (the row numbers are 0):
/// `from` where the pick began, `to` the table's selected cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    pub from: (usize, usize),
    pub to: (usize, usize),
}

impl Block {
    pub fn rows(&self) -> RangeInclusive<usize> {
        self.from.0.min(self.to.0)..=self.from.0.max(self.to.0)
    }

    pub fn cols(&self) -> RangeInclusive<usize> {
        self.from.1.min(self.to.1)..=self.from.1.max(self.to.1)
    }

    pub fn cells(&self) -> usize {
        self.rows().count() * self.cols().count()
    }

    pub fn has(&self, (row, col): (usize, usize)) -> bool {
        self.rows().contains(&row) && self.cols().contains(&col)
    }
}

/// Which way the corner moves: an arrow with Shift, or a drag past an edge of the grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Up,
    Down,
    Left,
    Right,
}

/// The figures of a block and the edits they were worked out with; none while they are.
pub(super) struct Tallying {
    key: (Block, u64),
    summary: Option<Summary>,
    _job: Option<Task<()>>,
}

/// A block this small is worked out at once: the bar does not flash Calculating… at each cell
/// a drag goes over.
const AT_ONCE: usize = 20_000;
/// How often a drag past an edge moves the corner a row or a column.
const EDGE_STEP: Duration = Duration::from_millis(40);

impl ResultGrid {
    pub fn block(&self) -> Option<Block> {
        self.block
    }

    /// The figures of the block; `None` while they are worked out.
    pub fn summary(&self) -> Option<&Summary> {
        self.tally
            .as_ref()
            .filter(|tally| Some(tally.key.0) == self.block)
            .and_then(|tally| tally.summary.as_ref())
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Picks the block between two cells; one cell alone is just the table's selected cell.
    fn pick_block(
        table: &mut TableState<Self>,
        from: (usize, usize),
        to: (usize, usize),
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate_mut();
        grid.block = (from != to).then_some(Block { from, to });
        grid.clear_rows();
        // Selecting the corner that moved keeps the block (`cell_selected`).
        table.set_selected_cell(to.0, to.1, cx);
        cx.notify();
    }

    /// The table selected a cell: the block stays only while the table's cell is its moving
    /// corner. Events come after the update that sent them, so a drag's earlier cells arrive once
    /// the block has moved on: the table's cell now, not the event's, says whether it stays.
    pub fn cell_selected(&mut self, selected: Option<(usize, usize)>) {
        if self.block.is_some_and(|block| Some(block.to) != selected) {
            self.block = None;
        }
    }

    /// `Esc`, × of the bar, a pick of rows, a new order or new pins: the block goes.
    pub fn clear_block(&mut self) -> bool {
        self.drag_ended();
        self.block.take().is_some()
    }

    /// A press on a cell. With Shift the block goes from the cell selected, or from where the
    /// block began, to this one. A drag from here picks the cells it goes over.
    pub fn press(
        table: &mut TableState<Self>,
        cell: (usize, usize),
        shift: bool,
        cx: &mut Context<TableState<Self>>,
    ) {
        let anchor = table
            .delegate()
            .block
            .map(|block| block.from)
            .or_else(|| table.selected_cell())
            .filter(|&(_, col)| col > 0 && shift);
        match anchor {
            Some(anchor) => {
                table.delegate_mut().drag = Some(anchor);
                Self::pick_block(table, anchor, cell, cx);
            }
            None => {
                let grid = table.delegate_mut();
                grid.drag = Some(cell);
                if grid.block.take().is_some() {
                    cx.notify();
                }
            }
        }
    }

    /// The pointer over a cell: while the button that pressed is held, the block reaches it.
    pub fn drag_over(
        table: &mut TableState<Self>,
        cell: (usize, usize),
        held: bool,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate_mut();
        if !held {
            grid.drag_ended();
            return;
        }
        let Some(from) = grid.drag else {
            return;
        };
        grid.edge = None;
        if grid.block.map_or(from, |block| block.to) != cell {
            Self::pick_block(table, from, cell, cx);
        }
    }

    pub fn drag_ended(&mut self) {
        self.drag = None;
        self.edge = None;
    }

    /// Past an edge of the grid while dragging: the corner moves that way a row or a column at a
    /// time, and the grid scrolls with it. `None` back over the grid.
    pub fn drag_edge(
        table: &mut TableState<Self>,
        edge: Option<Edge>,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate_mut();
        if grid.drag.is_none() || grid.edge.as_ref().map(|(edge, _)| *edge) == edge {
            return;
        }
        grid.edge = edge.map(|edge| {
            let task = cx.spawn(async move |table, cx| {
                loop {
                    if table
                        .update(cx, |table, cx| Self::move_corner(table, edge, cx))
                        .is_err()
                    {
                        return;
                    }
                    cx.background_executor().timer(EDGE_STEP).await;
                }
            });
            (edge, task)
        });
    }

    /// Shift and an arrow: the corner moves one cell that way.
    pub fn extend(table: &mut TableState<Self>, edge: Edge, cx: &mut Context<TableState<Self>>) {
        Self::move_corner(table, edge, cx);
    }

    fn move_corner(table: &mut TableState<Self>, edge: Edge, cx: &mut Context<TableState<Self>>) {
        let grid = table.delegate();
        let (rows, cols) = (grid.row_count(), grid.columns.len());
        let selected = table.selected_cell().filter(|&(_, col)| col > 0);
        // A drag keeps its own first corner: the table selects a cell only once the button is up.
        let (from, at) = match (grid.drag, grid.block) {
            (Some(from), block) => (from, block.map_or(from, |block| block.to)),
            (None, Some(block)) => (block.from, block.to),
            (None, None) => match selected {
                Some(cell) => (cell, cell),
                None => return,
            },
        };
        if rows == 0 || cols == 0 {
            return;
        }
        let (row, col) = at;
        let to = match edge {
            Edge::Up => (row.saturating_sub(1), col),
            Edge::Down => ((row + 1).min(rows - 1), col),
            Edge::Left => (row, col.saturating_sub(1).max(1)),
            Edge::Right => (row, (col + 1).min(cols)),
        };
        if to != at || grid.block.is_none() {
            Self::pick_block(table, from, to, cx);
        }
        table
            .vertical_scroll_handle
            .scroll_to_item(to.0, ScrollStrategy::Nearest);
        let grid = table.delegate();
        if grid.result_col(to.1).is_some_and(|col| !grid.pins.has(col)) {
            table.scroll_to_col(to.1, cx);
        }
        cx.notify();
    }

    /// Select Column of a column's menu: the column in every row shown. `col` is a column of the
    /// result.
    pub fn select_column(
        table: &mut TableState<Self>,
        col: usize,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate();
        let (rows, col) = (grid.row_count(), grid.table_col(col));
        if rows == 0 {
            return;
        }
        table.delegate_mut().drag_ended();
        Self::pick_block(table, (rows - 1, col), (0, col), cx);
    }

    /// Works out the figures of the block when it, or the edits, changed. Called before the bar
    /// under the grid reads them: worked out while the grid draws, after the bar, they would wait
    /// for a frame the app may not draw until the pointer moves.
    pub fn refresh_tally(&mut self, cx: &mut Context<TableState<Self>>) {
        let Some(block) = self.block else {
            self.tally = None;
            return;
        };
        let key = (block, self.edit.version());
        if self.tally.as_ref().is_some_and(|tally| tally.key == key) {
            return;
        }
        let cells = self.block_cells(block);
        if block.cells() <= AT_ONCE {
            self.tally = Some(Tallying {
                key,
                summary: Some(cells.tally()),
                _job: None,
            });
            return;
        }
        let job = cx.background_executor().spawn(async move { cells.tally() });
        let task = cx.spawn(async move |table, cx| {
            let summary = job.await;
            table
                .update(cx, |table, cx| {
                    if let Some(tally) = table
                        .delegate_mut()
                        .tally
                        .as_mut()
                        .filter(|tally| tally.key == key)
                    {
                        tally.summary = Some(summary);
                        cx.notify();
                    }
                })
                .ok();
        });
        self.tally = Some(Tallying {
            key,
            summary: None,
            _job: Some(task),
        });
    }

    /// What the figures of `block` are worked out from: its rows as loaded, its columns of the
    /// result, and the values that differ from the buffer's (edited, saved, added rows).
    fn block_cells(&self, block: Block) -> BlockCells {
        let cols: Vec<usize> = block
            .cols()
            .filter_map(|col| self.result_col(col))
            .collect();
        let mut likes: HashMap<usize, Option<Value>> = HashMap::new();
        let mut like = |col: usize| {
            likes
                .entry(col)
                .or_insert_with(|| {
                    self.buffer
                        .as_deref()
                        .and_then(|buffer| order::like(buffer, col))
                })
                .clone()
        };
        let (mut loaded, mut added) = (Vec::new(), Vec::new());
        for row in block.rows().map(|at| self.row_at(at)) {
            if is_added(row) {
                for &col in &cols {
                    added.push(as_typed(self.shown_value(row, col), || like(col)));
                }
            } else {
                loaded.push(row);
            }
        }
        let wanted: HashSet<usize> = cols.iter().copied().collect();
        let changed: HashMap<(usize, usize), Option<Value>> = self
            .edit
            .changed()
            .into_iter()
            .filter(|(row, col)| !is_added(*row) && wanted.contains(col))
            .filter(|&(row, _)| {
                self.shown_row(row)
                    .is_some_and(|at| block.rows().contains(&at))
            })
            .map(|(row, col)| {
                let read = self
                    .read_value(row, col)
                    .filter(|read| *read != Value::Null);
                let value = as_typed(self.shown_value(row, col), || read.or_else(|| like(col)));
                ((row, col), value)
            })
            .collect();
        BlockCells {
            buffer: self.buffer.clone(),
            loaded,
            cols,
            changed,
            added,
        }
    }
}

/// Text typed into a cell counts as the kind of value its column holds, as the sort reads it: a
/// number typed into a number column is a number.
fn as_typed(value: Option<Value>, like: impl FnOnce() -> Option<Value>) -> Option<Value> {
    let Some(Value::Text(text)) = &value else {
        return value;
    };
    let like = like();
    let text = text.trim().to_owned();
    match (order::typed(like.as_ref(), &text), like) {
        (Key::Num(_), _) => Some(Value::Decimal(text)),
        (Key::Time(_), Some(Value::Date(_))) => Some(Value::Date(text)),
        (Key::Time(_), Some(Value::Time(_))) => Some(Value::Time(text)),
        (Key::Time(_), Some(Value::Timestamp(_))) => Some(Value::Timestamp(text)),
        (Key::Time(_), Some(Value::TimestampTz(_))) => Some(Value::TimestampTz(text)),
        _ => value,
    }
}

struct BlockCells {
    buffer: Option<Arc<ResultBuffer>>,
    loaded: Vec<usize>,
    cols: Vec<usize>,
    changed: HashMap<(usize, usize), Option<Value>>,
    added: Vec<Option<Value>>,
}

impl BlockCells {
    /// The order of the cells does not change the figures: the rows are read in runs of the
    /// buffer.
    fn tally(mut self) -> Summary {
        let mut tally = Tally::default();
        self.loaded.sort_unstable();
        if let Some(buffer) = &self.buffer {
            for range in runs(&self.loaded) {
                let start = range.start;
                for (offset, row) in buffer.rows(range).iter().enumerate() {
                    for &col in &self.cols {
                        match self.changed.get(&(start + offset, col)) {
                            Some(value) => tally.add(value.as_ref()),
                            None => tally.add(row.get(col)),
                        }
                    }
                }
            }
        }
        for value in &self.added {
            tally.add(value.as_ref());
        }
        tally.finish()
    }
}

#[cfg(test)]
mod tests {
    use qd_core::Value;

    use super::{Block, as_typed};

    #[test]
    fn text_typed_into_a_cell_counts_as_its_column_holds() {
        let text = |text: &str| Some(Value::Text(text.to_owned()));
        let number = || Some(Value::Decimal("1.50".to_owned()));
        assert_eq!(
            as_typed(text(" 0.5 "), number),
            Some(Value::Decimal("0.5".to_owned()))
        );
        assert_eq!(
            as_typed(text("12"), || Some(Value::Int(3))),
            Some(Value::Decimal("12".to_owned()))
        );
        assert_eq!(as_typed(text("abc"), number), text("abc"), "not a number");
        assert_eq!(
            as_typed(text("0.5"), || None),
            text("0.5"),
            "a column of NULL"
        );
        assert_eq!(
            as_typed(text("0.5"), || Some(Value::Text("x".to_owned()))),
            text("0.5"),
            "a text column"
        );
        assert_eq!(
            as_typed(text("2026-01-02 03:04:05"), || {
                Some(Value::Timestamp("2025-01-01 00:00:00".to_owned()))
            }),
            Some(Value::Timestamp("2026-01-02 03:04:05".to_owned()))
        );
        assert_eq!(
            as_typed(text("soon"), || {
                Some(Value::Timestamp("2025-01-01 00:00:00".to_owned()))
            }),
            text("soon")
        );
        assert_eq!(as_typed(number(), || unreachable!()), number(), "not typed");
        assert_eq!(as_typed(None, || unreachable!()), None);
    }

    #[test]
    fn a_block_spans_its_corners_either_way() {
        let block = Block {
            from: (5, 3),
            to: (2, 1),
        };
        assert_eq!(block.rows(), 2..=5);
        assert_eq!(block.cols(), 1..=3);
        assert_eq!(block.cells(), 12);
        assert!(block.has((2, 1)) && block.has((5, 3)) && block.has((4, 2)));
        assert!(!block.has((1, 1)) && !block.has((5, 4)) && !block.has((6, 3)));
        let column = Block {
            from: (999_999, 2),
            to: (0, 2),
        };
        assert_eq!(column.cells(), 1_000_000);
    }
}
