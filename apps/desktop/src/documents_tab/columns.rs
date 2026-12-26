//! The columns of the documents: those of the first ones, and those the user adds in the panel for a
//! key inside an object. An added one comes from the documents loaded, and the server is not asked.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::*;
use qd_core::DocumentColumn;
use qd_engine::ResultBuffer;
use qd_store::DocumentsPage;
use rust_i18n::t;

use super::{Changed, DocumentsView, Sent};
use crate::grid::{Pick, ResultGrid};
use crate::result_view::Table;

/// Puts `added` after the column of the key that holds it and those added there before, else before
/// the last one, `other keys`.
fn insert(columns: &mut Vec<DocumentColumn>, added: DocumentColumn) {
    let first =
        |column: &DocumentColumn| column.path.as_ref().and_then(|path| path.first()).cloned();
    let outer = first(&added);
    let beside = columns.iter().rposition(|column| first(column) == outer);
    let at = match beside {
        Some(beside) => beside + 1,
        None => {
            let rest = columns.iter().position(|column| column.path.is_none());
            rest.unwrap_or(columns.len())
        }
    };
    columns.insert(at, added);
}

fn holds(columns: &[DocumentColumn], key: &[String]) -> bool {
    let mut paths = columns.iter().filter_map(|column| column.path.as_deref());
    paths.any(|path| path == key)
}

impl DocumentsView {
    /// Those of the grid in front, in its order.
    pub(super) fn columns(&self, cx: &App) -> Vec<DocumentColumn> {
        self.columns_of(self.record.page, cx)
    }

    pub(super) fn columns_of(&self, page: DocumentsPage, cx: &App) -> Vec<DocumentColumn> {
        let shown = self.part(page).shown.as_ref();
        let grid = shown.map(|shown| shown.table.read(cx));
        let buffer = grid.and_then(|table| table.delegate().buffer());
        buffer.map_or_else(Vec::new, |buffer| buffer.document_columns().to_vec())
    }

    pub fn has_column(&self, key: &[String], cx: &App) -> bool {
        holds(&self.columns(cx), key)
    }

    /// The documents of the grid, whatever columns it shows of them.
    pub fn loaded(&self) -> Option<&Arc<ResultBuffer>> {
        self.front().shown.as_ref().map(|shown| shown.run.buffer())
    }

    /// The keys columns were added for at a part.
    fn keys_added(&self, page: DocumentsPage) -> &Vec<Vec<String>> {
        match page {
            DocumentsPage::Data => &self.record.columns,
            page => &self.part(page).columns,
        }
    }

    fn keys_added_mut(&mut self, page: DocumentsPage) -> &mut Vec<Vec<String>> {
        match page {
            DocumentsPage::Data => &mut self.record.columns,
            page => &mut self.part_mut(page).columns,
        }
    }

    /// The documents of a read, with the columns added to the part; those of Data too, where a
    /// pipeline leaves the documents as they are.
    pub(super) fn with_added(
        &self,
        page: DocumentsPage,
        sent: &Sent,
        read: &Arc<ResultBuffer>,
    ) -> Arc<ResultBuffer> {
        let mut columns = read.document_columns().to_vec();
        let came = columns.len();
        let kept = sent.ran.as_ref().is_some_and(|ran| ran.keeps);
        let of_data = self.record.columns.iter().filter(|_| kept);
        let indexes = &self.part(page).indexes;
        for key in of_data.chain(self.keys_added(page)) {
            if !holds(&columns, key)
                && let Some(column) = read.column_at(key, indexes)
                // After a stage that changed the keys, most of them are gone.
                && (page == DocumentsPage::Data || !column.type_name.is_empty())
            {
                insert(&mut columns, column);
            }
        }
        let viewed = (columns.len() > came).then(|| read.with_columns(columns));
        viewed.flatten().map_or_else(|| read.clone(), Arc::new)
    }

    /// Show as Column of the panel.
    pub fn add_column(&mut self, key: Vec<String>, cx: &mut Context<Self>) {
        let page = self.record.page;
        let part = self.part(page);
        let Some(shown) = &part.shown else {
            return;
        };
        if self.has_column(&key, cx) {
            return;
        }
        let (table, read) = (shown.table.downgrade(), shown.run.buffer().clone());
        let indexes = part.indexes.clone();
        let added = self.keys_added_mut(page);
        if added.contains(&key) {
            return;
        }
        added.push(key.clone());
        self.columns_changed(page, cx);
        // Its type is of every document loaded, and there may be a million.
        let looking = cx
            .background_executor()
            .spawn(async move { read.column_at(&key, &indexes) });
        cx.spawn(async move |this, cx| {
            let column = looking.await;
            let _ = this.update(cx, |this, cx| {
                if let (Some(table), Some(column)) = (table.upgrade(), column) {
                    this.column_came(page, &table, column, cx);
                }
            });
        })
        .detach();
    }

    fn columns_changed(&self, page: DocumentsPage, cx: &mut Context<Self>) {
        if page == DocumentsPage::Data {
            cx.emit(Changed);
        }
    }

    fn column_came(
        &mut self,
        page: DocumentsPage,
        table: &Table,
        column: DocumentColumn,
        cx: &mut Context<Self>,
    ) {
        let shown = self.part(page).shown.as_ref();
        let same = shown.is_some_and(|shown| shown.table == *table);
        let mut columns = self.columns_of(page, cx);
        let Some(key) = column.path.clone().filter(|_| same) else {
            return;
        };
        // Removed again on the way.
        if !self.keys_added(page).contains(&key) || holds(&columns, &key) {
            return;
        }
        insert(&mut columns, column);
        self.set_columns(page, columns, cx);
        let col = self
            .columns_of(page, cx)
            .iter()
            .position(|column| column.path.as_ref() == Some(&key));
        if let Some(col) = col {
            table.update(cx, |table, cx| ResultGrid::show_column(table, col, cx));
        }
    }

    /// Remove Column of the menu of a column added.
    pub fn remove_column(&mut self, col: usize, cx: &mut Context<Self>) {
        let page = self.record.page;
        let mut columns = self.columns_of(page, cx);
        let key = columns.get(col).and_then(|column| column.path.clone());
        let Some(key) = key.filter(|key| self.keys_added(page).contains(key)) else {
            return;
        };
        self.keys_added_mut(page).retain(|added| *added != key);
        self.columns_changed(page, cx);
        columns.remove(col);
        self.set_columns(page, columns, cx);
    }

    fn set_columns(
        &mut self,
        page: DocumentsPage,
        columns: Vec<DocumentColumn>,
        cx: &mut Context<Self>,
    ) {
        let Some(shown) = &self.part(page).shown else {
            return;
        };
        let served = self.served(page, &shown.sent, &columns, cx);
        let Some(buffer) = shown.run.buffer().with_columns(columns).map(Arc::new) else {
            return;
        };
        let table = shown.table.clone();
        let pins = table.update(cx, |table, cx| {
            ResultGrid::set_columns(table, buffer.clone(), served, cx);
            table.delegate().pin_names()
        });
        if page == DocumentsPage::Data {
            // The box of Filter… stood under a head.
            self.filter.box_open = None;
        }
        let part = self.part_mut(page);
        part.pins = pins;
        if let Some(shown) = &mut part.shown {
            shown.view(buffer);
        }
        cx.notify();
    }

    /// The columns added at a part, by their places.
    pub(super) fn added(&self, page: DocumentsPage, columns: &[DocumentColumn]) -> Vec<usize> {
        let keys = self.keys_added(page);
        let columns = columns.iter().enumerate();
        let added = columns.filter(|(_, column)| {
            let key = column.path.as_ref();
            key.is_some_and(|key| keys.contains(key))
        });
        added.map(|(at, _)| at).collect()
    }
}

/// What Copy for the shell of the database takes.
pub struct Typed {
    documents: Arc<ResultBuffer>,
    /// Those with edits and those added, by their rows, each alone in a buffer.
    apart: HashMap<usize, Arc<ResultBuffer>>,
    /// As loaded or added.
    rows: Vec<usize>,
    /// `None` for whole documents.
    columns: Option<Vec<DocumentColumn>>,
}

impl Typed {
    /// A line for each value, or for each document, and how many there are. A key a document does
    /// not have gives none.
    pub fn text(self) -> (String, usize) {
        let Self {
            documents,
            apart,
            rows,
            columns,
        } = self;
        let of = |row: usize| match apart.get(&row) {
            Some(alone) => (alone, 0),
            None => (&documents, row),
        };
        let mut lines = Vec::new();
        match columns {
            None => lines.extend(rows.iter().filter_map(|row| {
                let (documents, row) = of(*row);
                documents.typed_document(row)
            })),
            Some(columns) => {
                let whole = documents.with_columns(columns.clone());
                for row in rows {
                    let cells = match apart.get(&row) {
                        Some(alone) => {
                            let alone = alone.with_columns(columns.clone());
                            alone.and_then(|cells| cells.typed_row(0))
                        }
                        None => whole.as_ref().and_then(|cells| cells.typed_row(row)),
                    };
                    lines.extend(cells.into_iter().flatten().flatten());
                }
            }
        }
        (lines.join("\n"), lines.len())
    }
}

/// Copy for the shell of the database.
impl DocumentsView {
    /// The shell whose notation it writes: that of the filter.
    pub fn notation(&self) -> &'static str {
        self.filter.texts().map_or("", |texts| texts.notation())
    }

    /// What the item of the cell's menu copies, for [`Typed::text`] off the UI thread.
    pub fn typed(&self, cx: &App) -> Option<(Pick, Typed)> {
        let shown = self.front().shown.as_ref()?;
        let table = shown.table.read(cx);
        let grid = table.delegate();
        let pick = ResultGrid::pick(table, true)?;
        let all = self.columns(cx);
        let of = |cols: &[usize]| {
            cols.iter()
                .filter_map(|col| all.get(*col).cloned())
                .collect()
        };
        let (rows, columns) = match &pick {
            Pick::Cell(row, col) => (vec![*row], Some(of(&[*col]))),
            Pick::Rows(rows) => (rows.clone(), None),
            Pick::Block(rows, cols) => (rows.clone().collect(), Some(of(cols))),
        };
        let rows: Vec<usize> = rows.into_iter().map(|row| grid.row_at(row)).collect();
        let apart = rows.iter();
        let apart = apart.filter_map(|row| Some((*row, Arc::clone(grid.document_apart(*row)?))));
        let typed = Typed {
            documents: shown.run.buffer().clone(),
            apart: apart.collect(),
            rows,
            columns,
        };
        Some((pick, typed))
    }

    /// Why the item is off: the cell is of a key its document does not have.
    pub fn nothing_typed(&self, cx: &App) -> Option<SharedString> {
        let table = self.front().shown.as_ref()?.table.read(cx);
        let grid = table.delegate();
        let Some(Pick::Cell(row, col)) = ResultGrid::pick(table, true) else {
            return None;
        };
        let missing = grid.is_missing(grid.row_at(row), col);
        missing.then(|| t!("documents.missing", key = grid.column_name(col)).into())
    }
}

#[cfg(test)]
mod tests {
    use qd_core::DocumentColumn;

    use super::insert;

    fn column(path: Option<&[&str]>) -> DocumentColumn {
        DocumentColumn {
            path: path.map(|path| path.iter().map(|key| (*key).to_owned()).collect()),
            type_name: String::new(),
            indexed: false,
        }
    }

    #[test]
    fn a_column_added_stands_after_the_key_that_holds_it() {
        let mut columns = vec![
            column(Some(&["_id"])),
            column(Some(&["address"])),
            column(Some(&["items"])),
            column(None),
        ];
        for path in [
            &["address", "city"][..],
            &["items", "sku"],
            &["address", "geo", "lat"],
            // Its own key is one of `other keys`.
            &["late", "b.c"],
            &["later"],
        ] {
            insert(&mut columns, column(Some(path)));
        }
        let names: Vec<String> = columns.iter().map(DocumentColumn::name).collect();
        assert_eq!(
            names,
            [
                "_id",
                "address",
                "address.city",
                "address.geo.lat",
                "items",
                "items.sku",
                "late › b.c",
                "later",
                "other keys"
            ]
        );
    }
}
