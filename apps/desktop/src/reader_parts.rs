//! What the Properties of the tabs that read a collection without SQL share: a part that is a list,
//! in a grid, and a part that is a text, in an editor that is only read.

use std::collections::BTreeMap;

use gpui_kit::component::input::EditorState;
use gpui_kit::component::table::TableEvent;
use gpui_kit::component::v_flex;
use gpui_kit::*;
use qd_core::Value;

use crate::find_bar::FindBar;
use crate::grid::{Listing, RowWork};
use crate::highlight;
use crate::properties::{follow_listing, listing_table, part_grid};
use crate::result_find::ResultFind;
use crate::result_view::Table;
use crate::window::MainWindow;

pub(crate) struct PartGrid {
    pub table: Table,
    columns: Vec<String>,
    rows: Vec<Vec<Value>>,
    find: Option<Entity<ResultFind>>,
    _events: Subscription,
}

impl PartGrid {
    /// Puts `rows` in `part`, or nothing when there are none. A grid that has the same ones keeps
    /// its place. `true` when the focus was in a grid that is gone.
    pub fn refresh<V: 'static>(
        part: &mut Option<Self>,
        columns: Vec<String>,
        rows: Vec<Vec<Value>>,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> bool {
        Self::refresh_with(part, columns, rows, BTreeMap::new(), window, cx)
    }

    /// As [`Self::refresh`], with what is being done to some of the rows.
    pub fn refresh_with<V: 'static>(
        part: &mut Option<Self>,
        columns: Vec<String>,
        rows: Vec<Vec<Value>>,
        work: BTreeMap<usize, RowWork>,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> bool {
        let same = |grid: &&Self| grid.rows == rows && grid.columns == columns;
        if let Some(grid) = part.as_ref().filter(same) {
            grid.set_work(work, cx);
            return false;
        }
        let focused = part.take().is_some_and(|grid| {
            let focus = grid.table.read(cx).focus_handle(cx);
            focus.contains_focused(window, cx)
        });
        if rows.is_empty() {
            return focused;
        }
        let look = Listing {
            dim: vec![false; rows.len()],
            work,
            ..Listing::default()
        };
        let table = listing_table(&columns, rows.clone(), look, window, cx);
        let events = cx.subscribe(&table, |_, table, event: &TableEvent, cx| {
            follow_listing(&table, event, cx);
            cx.notify();
        });
        if focused {
            window.focus(&table.focus_handle(cx), cx);
        }
        *part = Some(Self {
            table,
            columns,
            rows,
            find: None,
            _events: events,
        });
        false
    }

    pub fn rows(&self) -> &[Vec<Value>] {
        &self.rows
    }

    /// How far it is now, with the grid as it stands.
    pub fn set_work(&self, work: BTreeMap<usize, RowWork>, cx: &mut App) {
        self.table.update(cx, |table, cx| {
            if let Some(listing) = &mut table.delegate_mut().listing {
                listing.work = work;
                cx.notify();
            }
        });
    }

    /// Find in its rows, made when first asked for.
    pub fn result_find(&mut self, window: &mut Window, cx: &mut App) -> Entity<ResultFind> {
        let table = &self.table;
        self.find
            .get_or_insert_with(|| cx.new(|cx| ResultFind::new(table.clone(), window, cx)))
            .clone()
    }

    pub fn find(&self) -> Option<Entity<ResultFind>> {
        self.find.clone()
    }

    pub fn body(&self, cx: &Context<MainWindow>) -> AnyElement {
        let find = self.find.clone().filter(|find| find.read(cx).is_open());
        v_flex()
            .size_full()
            .children(find)
            .child(part_grid(&self.table, cx))
            .into_any_element()
    }
}

pub(crate) struct PartText {
    pub editor: Entity<EditorState>,
    pub find: Entity<FindBar>,
}

impl PartText {
    /// Puts `text` in `part`. One that holds it already keeps its place.
    pub fn refresh<V: 'static>(
        part: &mut Option<Self>,
        language: &'static str,
        text: String,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        let part = part.get_or_insert_with(|| {
            let editor = cx.new(|cx| {
                let mut editor = EditorState::new(window, cx)
                    .line_number(true)
                    .language(language);
                editor.set_highlighter_factory(highlight::factory(), cx);
                editor
            });
            let find = cx.new(|cx| FindBar::new(editor.clone(), false, window, cx));
            Self { editor, find }
        });
        if part.editor.read(cx).value() != text {
            part.editor.update(cx, |editor, cx| {
                editor.set_value(text, window, cx);
                editor.set_selected_range(0..0, cx);
            });
        }
    }
}
