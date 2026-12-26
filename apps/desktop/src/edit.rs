//! Editing the cells of a result, and adding and deleting its rows: whether the result can be
//! edited and why not, the cells edited and the rows added and marked to delete, not saved yet, the
//! values the server stored, and the words of a save.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;

use gpui_kit::SharedString;
use qd_core::{Column, DbKind, Row, Value};
use qd_engine::{
    ColumnEdit, DeletedRow, EditTarget, EditedRow, Edits, InsertColumn, MOST_DELETED, NewRow,
    NotEditable, SavePlan, Saved,
};
use qd_export::value_text;
use rust_i18n::t;

use crate::result;
use crate::transaction;
use crate::ui::Tone;

pub mod documents;

use documents::{DocumentTarget, Documents, Ways};

/// Rows added in the grid count from here, rows read from 0: the two never meet, so edits,
/// picked rows and Find keep both by one number.
pub const NEW_ROW: usize = 1 << 48;
const _: () = assert!(usize::BITS >= 64);

pub fn is_added(row: usize) -> bool {
    row >= NEW_ROW
}

/// A row added in the grid.
#[derive(Clone, Debug, PartialEq)]
pub enum Added {
    /// Not saved: the cells typed are edits; a cell not typed is left to the server.
    New,
    /// Saved and read back: one value per result column, NULL where none was read back.
    Stored(Row),
    /// Saved, where the rows are documents: the server's is in place of the one made here.
    Document,
    /// Saved and not read back: the text typed, by result column; `None` for a cell not typed. It
    /// can't be edited or deleted until the query runs again.
    Unread(Vec<Option<Option<String>>>),
}

/// What an empty cell of a new row says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unset {
    /// The server numbers it.
    Auto,
    /// The server computes it.
    Generated,
    /// The server's default.
    Default,
    /// NOT NULL without a default: the save fails without a value, unless a trigger fills it.
    Required,
}

/// What a save would do, for the edit bar and the questions before a result with edits goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub new: usize,
    /// Rows read or saved with an edited cell, not marked to delete.
    pub changed: usize,
    pub deleted: usize,
    /// Edited cells of the rows changed.
    pub cells: usize,
}

impl Tally {
    pub fn rows(&self) -> usize {
        self.new + self.changed + self.deleted
    }

    /// Over the rows one save deletes: Review & Save… is off.
    pub fn too_many(&self) -> bool {
        self.deleted > MOST_DELETED
    }
}

/// The rows of a save as the engine numbers them, to take its answer back to the grid.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pending {
    /// A row the engine names (`EditedRow::row`, `DeletedRow::row`) to the grid's.
    pub rows: HashMap<usize, usize>,
    /// The new rows, in the order of `Edits::inserted`.
    pub added: Vec<usize>,
    /// The rows to delete, in the order of `Edits::deleted`.
    pub deleted: Vec<usize>,
}

/// The cells typed in a row added, by column; `None` is NULL.
pub type Typed = Vec<(usize, Option<String>)>;

/// What a save did to the rows, for its line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Applied {
    pub new: usize,
    pub changed: usize,
    pub deleted: usize,
    /// The text typed in each new row not read back.
    pub unread: Vec<Typed>,
    /// New rows read back that do not match the table tab's WHERE.
    pub outside: usize,
}

/// Why a new row was not read back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unread {
    /// MySQL: the key comes from a default expression.
    Default,
    /// A key typed as NULL: SQLite numbers the row, MySQL too.
    NullKey,
    /// A trigger in place of the `INSERT`, or another reason the app can't name.
    Other,
}

/// Whether the cells of a result can be edited, once the metadata connection has said.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Editability {
    #[default]
    Checking,
    Yes(EditTarget),
    /// The rows are documents of a collection.
    Documents(DocumentTarget),
    /// What the footer says: `Read-only: columns come from 2 tables`.
    No(SharedString),
}

/// Why a cell does not go into editing.
#[derive(Clone, Debug, PartialEq)]
pub enum Refusal {
    Checking,
    /// The result is read-only: the footer stresses its reason.
    Result,
    /// The column or the value: the footer says this.
    Cell(SharedString),
}

/// The line above the grid after a save, or a save that did not run.
#[derive(Clone, Debug, PartialEq)]
pub struct EditNotice {
    pub tone: Tone,
    pub text: SharedString,
    /// The buttons next to it.
    pub ways: Ways,
}

impl EditNotice {
    pub fn new(tone: Tone, text: impl Into<SharedString>) -> Self {
        Self {
            tone,
            text: text.into(),
            ways: Ways::default(),
        }
    }
}

/// A change `Cmd+Z` takes back: the cell's edit before it, `None` for no edit.
struct Step {
    row: usize,
    col: usize,
    before: Option<Option<String>>,
}

/// The edits of one result.
#[derive(Default)]
pub struct CellEdits {
    pub state: Editability,
    /// (row, column of the result) to the new text; `None` sets NULL.
    cells: BTreeMap<(usize, usize), Option<String>>,
    /// In place of `cells`, where the rows are documents.
    documents: Documents,
    /// What the server stored for cells saved since the rows were read.
    stored: HashMap<(usize, usize), Value>,
    /// The row the server refused: red until it is edited again.
    pub failed: Option<usize>,
    pub notice: Option<EditNotice>,
    /// Why the cell double-clicked can't be edited.
    pub warning: Option<SharedString>,
    /// The reason of a read-only result, after a double-click on it.
    pub stressed: bool,
    undo: Vec<Step>,
    /// Cells saved in a transaction not committed yet, with the value the grid held before the
    /// first such save; `None` for the value read.
    uncommitted: HashMap<(usize, usize), Option<Value>>,
    added: HashMap<usize, Added>,
    /// Rows added below a row read, `None` for above every row, in the order they show. Rows added
    /// below a row added go in its list, after it.
    chains: BTreeMap<Option<usize>, Vec<usize>>,
    next_added: usize,
    /// Rows read or saved, marked to delete.
    deleted: BTreeSet<usize>,
    /// Rows a save deleted: the grid no longer shows them.
    gone: HashSet<usize>,
    /// Saved in a transaction not committed yet: rows deleted, and rows added with the text typed
    /// in them, which come back as they were if it rolls back.
    uncommitted_gone: Vec<usize>,
    uncommitted_added: Vec<(usize, Typed)>,
    /// The rows of the save running.
    pub pending: Option<Pending>,
    /// Counts the changes: the figures of a block of cells follow them.
    version: u64,
}

impl CellEdits {
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Nothing to save: no cell edited, no row added or marked to delete.
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
            && self.documents.is_empty()
            && self.deleted.is_empty()
            && !self.added.values().any(|added| *added == Added::New)
    }

    /// Rows a save would add, change or delete, and edited cells.
    pub fn counts(&self) -> (usize, usize) {
        let tally = self.tally();
        (tally.rows(), tally.cells)
    }

    pub fn tally(&self) -> Tally {
        let mut tally = Tally {
            new: self
                .added
                .values()
                .filter(|added| **added == Added::New)
                .count(),
            deleted: self.deleted.len(),
            ..Tally::default()
        };
        let mut last = None;
        for &(row, _) in self.cells.keys() {
            if !self.updates(row) {
                continue;
            }
            tally.cells += 1;
            if last != Some(row) {
                tally.changed += 1;
                last = Some(row);
            }
        }
        let changed = |row: usize| self.updates(row);
        self.documents.count(&mut tally, changed);
        tally
    }

    /// An edit of the row goes into an `UPDATE`: the row is read or saved, and not marked to
    /// delete.
    fn updates(&self, row: usize) -> bool {
        !self.deleted.contains(&row)
            && matches!(
                self.added.get(&row),
                None | Some(Added::Stored(_) | Added::Document)
            )
    }

    pub fn edited(&self, row: usize, col: usize) -> Option<&Option<String>> {
        self.cells.get(&(row, col))
    }

    /// The cell shows something else than the database has.
    pub fn is_edited(&self, row: usize, col: usize) -> bool {
        self.cells.contains_key(&(row, col)) || self.documents.is_edited(row, col)
    }

    /// The server refused what was typed in the cell. `path`: its key, in a document. In a new one
    /// it can also name a key that is copied, or that is not there.
    pub fn is_refused(&self, row: usize, col: usize, path: Option<&[String]>) -> bool {
        let edited = self.is_edited(row, col);
        match path {
            Some(path) => {
                (edited || self.is_new(row) && self.documents.names_refused())
                    && self.refused_document(row, path)
            }
            None => edited && self.failed == Some(row),
        }
    }

    /// Rows with an edited cell, in order: the order of the `UPDATE` statements.
    pub fn rows(&self) -> Vec<usize> {
        let mut rows: Vec<usize> = self.cells.keys().map(|(row, _)| *row).collect();
        rows.dedup();
        rows.extend(self.documents.rows());
        rows
    }

    /// Cells that show other text than was read: edited, or saved since.
    pub fn changed(&self) -> BTreeSet<(usize, usize)> {
        self.cells
            .keys()
            .chain(self.stored.keys())
            .copied()
            .chain(self.documents.cells())
            .collect()
    }

    pub fn row_changed(&self, row: usize) -> bool {
        self.cells.range((row, 0)..(row + 1, 0)).next().is_some() || self.documents.has(row)
    }

    /// The value the grid holds for a cell before edits: what the server stored at the last
    /// save, else what was read.
    pub fn current<'a>(&'a self, row: usize, col: usize, read: &'a Value) -> &'a Value {
        self.stored.get(&(row, col)).unwrap_or(read)
    }

    /// The row as the grid holds it, for the `WHERE` of the next save.
    pub fn current_row(&self, row: usize, read: &Row) -> Row {
        let mut values = read.clone();
        for (col, value) in values.iter_mut().enumerate() {
            if let Some(stored) = self.stored.get(&(row, col)) {
                *value = stored.clone();
            }
        }
        values
    }

    /// The values the server stored for cells saved since the rows were read, by row: what an
    /// export from memory writes over the rows read.
    pub fn stored_by_row(&self) -> HashMap<usize, Vec<(usize, Value)>> {
        let mut rows: HashMap<usize, Vec<(usize, Value)>> = HashMap::new();
        for ((row, col), value) in &self.stored {
            rows.entry(*row).or_default().push((*col, value.clone()));
        }
        rows
    }

    /// Whether `col` of the result can take an edit, in a row read.
    pub fn check(&self, col: usize, columns: &[Column]) -> Result<(), Refusal> {
        match &self.state {
            Editability::Checking => Err(Refusal::Checking),
            // What a document takes only the document says.
            Editability::No(_) | Editability::Documents(_) => Err(Refusal::Result),
            Editability::Yes(target) => match target.columns.get(col) {
                Some(ColumnEdit::Editable { .. }) => Ok(()),
                Some(ColumnEdit::ReadOnly(why)) => {
                    let name = columns.get(col).map_or("", |column| column.name.as_str());
                    Err(Refusal::Cell(why.message(name).into()))
                }
                None => Err(Refusal::Result),
            },
        }
    }

    /// Whether the cell at `row` and `col` can take an edit: a row marked to delete or not read
    /// back takes none, and a new row only where its `INSERT` takes a value.
    pub fn check_cell(&self, row: usize, col: usize, columns: &[Column]) -> Result<(), Refusal> {
        let target = match &self.state {
            Editability::Checking => return Err(Refusal::Checking),
            Editability::No(_) | Editability::Documents(_) => return Err(Refusal::Result),
            Editability::Yes(target) => target,
        };
        if self.deleted.contains(&row) {
            return Err(Refusal::Cell(t!("edit.deleted_row").into()));
        }
        let name = columns.get(col).map_or("", |column| column.name.as_str());
        match self.added.get(&row) {
            Some(Added::Unread(_)) => Err(Refusal::Cell(t!("edit.unread_row").into())),
            Some(Added::New) => match target.insert.get(col) {
                Some(insert) if insert.takes_value() => Ok(()),
                Some(InsertColumn::Auto { .. }) => {
                    Err(Refusal::Cell(t!("edit.auto_cell", column = name).into()))
                }
                Some(InsertColumn::ReadOnly { reason, .. }) => {
                    Err(Refusal::Cell(reason.message(name).into()))
                }
                Some(_) => Err(Refusal::Cell(
                    t!("edit.generated_cell", column = name).into(),
                )),
                None => Err(Refusal::Result),
            },
            _ => self.check(col, columns),
        }
    }

    /// Rows can be added and deleted: the result is editable.
    pub fn takes_rows(&self) -> Result<(), Refusal> {
        match &self.state {
            Editability::Checking => Err(Refusal::Checking),
            Editability::No(_) => Err(Refusal::Result),
            Editability::Yes(target) if target.insert.is_empty() => Err(Refusal::Result),
            Editability::Yes(_) | Editability::Documents(_) => Ok(()),
        }
    }

    /// What the empty cell `col` of a new row says.
    pub fn unset(&self, col: usize) -> Unset {
        let target = match &self.state {
            Editability::Yes(target) => target,
            // Of a new document only the id made for it is left out.
            Editability::Documents(_) => return Unset::Auto,
            Editability::Checking | Editability::No(_) => return Unset::Default,
        };
        match target.insert.get(col) {
            Some(InsertColumn::Auto { .. }) => Unset::Auto,
            Some(InsertColumn::Generated { .. }) => Unset::Generated,
            Some(InsertColumn::Value { column })
                if target.required.iter().any(|required| required == column) =>
            {
                Unset::Required
            }
            _ => Unset::Default,
        }
    }

    /// The cells Duplicate Row copies: those whose `INSERT` takes the text typed, not the columns
    /// the server numbers or computes.
    pub fn copied(&self, col: usize) -> bool {
        matches!(&self.state, Editability::Yes(target)
            if matches!(target.insert.get(col), Some(InsertColumn::Value { .. })))
    }

    pub fn is_key(&self, col: usize) -> bool {
        matches!(&self.state, Editability::Yes(target) if target.key.iter().any(|key| key.index == col))
    }

    pub fn read_only(&self, col: usize) -> Option<qd_engine::ReadOnlyColumn> {
        match &self.state {
            Editability::Yes(target) => match target.columns.get(col) {
                Some(ColumnEdit::ReadOnly(why)) => Some(*why),
                _ => None,
            },
            _ => None,
        }
    }

    /// A cell takes `text`; the same text as the value it holds takes the edit away. An empty
    /// string is not NULL.
    pub fn set(&mut self, row: usize, col: usize, text: Option<String>, current: &Value) {
        self.version += 1;
        let edit = (!same(current, text.as_deref())).then_some(text);
        self.put(row, col, edit);
    }

    /// A cell of a new row takes `text`, the empty one too: there is no value to compare it
    /// with. Revert Cell leaves it to the server again.
    pub fn set_added(&mut self, row: usize, col: usize, text: Option<String>) {
        self.version += 1;
        self.put(row, col, Some(text));
    }

    fn put(&mut self, row: usize, col: usize, edit: Option<Option<String>>) {
        self.notice = None;
        self.warning = None;
        if self.failed == Some(row) {
            self.failed = None;
        }
        let before = self.cells.get(&(row, col)).cloned();
        match edit {
            Some(text) => self.cells.insert((row, col), text),
            None => self.cells.remove(&(row, col)),
        };
        if self.cells.get(&(row, col)) != before.as_ref() {
            self.undo.push(Step { row, col, before });
        }
    }

    /// Add Row, Duplicate Row: a new row under `above`, the row shown above it (`None`: above every
    /// row), with `cells` set, Duplicate Row's copy. Its number.
    pub fn add_row(&mut self, above: Option<usize>, cells: Typed) -> usize {
        self.version += 1;
        let row = NEW_ROW + self.next_added;
        self.next_added += 1;
        let (anchor, at) = match above {
            Some(above) if is_added(above) => self
                .chain_of(above)
                .map_or((None, 0), |(anchor, at)| (anchor, at + 1)),
            above => (above, 0),
        };
        self.chains.entry(anchor).or_default().insert(at, row);
        self.added.insert(row, Added::New);
        for (col, text) in cells {
            self.cells.insert((row, col), text);
        }
        self.notice = None;
        self.warning = None;
        row
    }

    fn chain_of(&self, row: usize) -> Option<(Option<usize>, usize)> {
        self.chains.iter().find_map(|(anchor, rows)| {
            Some((*anchor, rows.iter().position(|&added| added == row)?))
        })
    }

    /// Rows added, by the row read they show under (`None`: above every row), in order.
    pub fn chains(&self) -> &BTreeMap<Option<usize>, Vec<usize>> {
        &self.chains
    }

    pub fn added(&self, row: usize) -> Option<&Added> {
        self.added.get(&row)
    }

    /// A row saved and not read back: it takes no edit and no Delete Row.
    pub fn is_unread(&self, row: usize) -> bool {
        matches!(self.added.get(&row), Some(Added::Unread(_)))
    }

    /// A row added and not saved.
    pub fn is_new(&self, row: usize) -> bool {
        self.added.get(&row) == Some(&Added::New)
    }

    pub fn is_deleted(&self, row: usize) -> bool {
        self.deleted.contains(&row)
    }

    pub fn deleted_rows(&self) -> &BTreeSet<usize> {
        &self.deleted
    }

    /// Rows a save deleted.
    pub fn gone_rows(&self) -> &HashSet<usize> {
        &self.gone
    }

    /// Rows added a file from memory leaves out, of `rows` or of all of them.
    pub fn skipped(&self, rows: Option<&[usize]>) -> crate::export::Skipped {
        let mut skipped = crate::export::Skipped::default();
        let mut count = |added: &Added| match added {
            Added::New => skipped.new += 1,
            Added::Unread(_) => skipped.unread += 1,
            Added::Stored(_) | Added::Document => {}
        };
        match rows {
            Some(rows) => rows
                .iter()
                .filter_map(|row| self.added.get(row))
                .for_each(&mut count),
            None => self.added.values().for_each(&mut count),
        }
        skipped
    }

    /// Rows a file from memory writes with other values than the grid shows: rows with cells not
    /// saved, and rows marked to delete.
    pub fn unsaved_in_file(&self, row: usize) -> bool {
        self.deleted.contains(&row) || (self.updates(row) && self.row_changed(row))
    }

    /// Rows saves added, and rows they deleted.
    pub fn saved_rows(&self) -> (usize, usize) {
        let added = self
            .added
            .values()
            .filter(|added| **added != Added::New)
            .count();
        (added, self.gone.len())
    }

    /// Delete Row on `rows` would restore them: each is marked to delete.
    pub fn restores(&self, rows: &[usize]) -> bool {
        !rows.is_empty() && rows.iter().all(|row| self.deleted.contains(row))
    }

    /// Delete Row, Restore Row: rows all marked to delete come back; otherwise rows read and rows
    /// saved are marked, and new rows go with their cells. A row not read back stays as it is.
    /// Whether the rows came back.
    pub fn delete_rows(&mut self, rows: &[usize]) -> bool {
        self.version += 1;
        self.notice = None;
        self.warning = None;
        if self.restores(rows) {
            for row in rows {
                self.deleted.remove(row);
                if self.failed == Some(*row) {
                    self.failed = None;
                }
            }
            return true;
        }
        for &row in rows {
            match self.added.get(&row) {
                Some(Added::New) => self.drop_added(row),
                Some(Added::Unread(_)) => {}
                _ => {
                    self.deleted.insert(row);
                }
            }
        }
        false
    }

    /// A new row goes, with its cells and the undo steps of its cells.
    fn drop_added(&mut self, row: usize) {
        if let Some((anchor, at)) = self.chain_of(row)
            && let Some(chain) = self.chains.get_mut(&anchor)
        {
            chain.remove(at);
            if chain.is_empty() {
                self.chains.remove(&anchor);
            }
        }
        self.added.remove(&row);
        self.take_cells(row);
        self.documents.forget(row);
        self.undo.retain(|step| step.row != row);
        if self.failed == Some(row) {
            self.failed = None;
        }
    }

    /// The edited cells of `row`, which are edits no longer.
    fn take_cells(&mut self, row: usize) -> Typed {
        let cols: Vec<usize> = self
            .cells
            .range((row, 0)..(row + 1, 0))
            .map(|(&(_, col), _)| col)
            .collect();
        cols.into_iter()
            .filter_map(|col| Some((col, self.cells.remove(&(row, col))?)))
            .collect()
    }

    pub fn revert(&mut self, row: usize, col: usize) {
        self.version += 1;
        if let Some(before) = self.cells.remove(&(row, col)) {
            self.undo.push(Step {
                row,
                col,
                before: Some(before),
            });
        }
        if self.failed == Some(row) && !self.row_changed(row) {
            self.failed = None;
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty() || self.documents.can_undo()
    }

    /// `Cmd+Z`: the last change to a cell goes back; the cell it was, if any.
    pub fn undo(&mut self) -> Option<(usize, usize)> {
        self.version += 1;
        let step = self.undo.pop()?;
        match step.before {
            Some(text) => self.cells.insert((step.row, step.col), text),
            None => self.cells.remove(&(step.row, step.col)),
        };
        self.notice = None;
        self.warning = None;
        Some((step.row, step.col))
    }

    /// Discard, and Discard Edits: new rows go and rows marked to delete stay. It can't be undone.
    pub fn discard(&mut self) {
        self.version += 1;
        self.cells.clear();
        self.documents.clear();
        self.undo.clear();
        self.deleted.clear();
        let new: Vec<usize> = self
            .added
            .iter()
            .filter(|(_, added)| **added == Added::New)
            .map(|(row, _)| *row)
            .collect();
        for row in new {
            self.drop_added(row);
        }
        self.failed = None;
        self.notice = None;
        self.warning = None;
    }

    pub fn has_uncommitted(&self) -> bool {
        !self.uncommitted.is_empty()
            || !self.uncommitted_gone.is_empty()
            || !self.uncommitted_added.is_empty()
    }

    pub fn uncommitted_cells(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.uncommitted.keys().copied()
    }

    /// The transaction with the saved cells committed: they stay saved.
    pub fn committed(&mut self) {
        self.version += 1;
        self.uncommitted.clear();
        self.uncommitted_gone.clear();
        self.uncommitted_added.clear();
    }

    /// The transaction with the saved cells rolled back, or was lost: the grid holds again what the
    /// database has, and the values saved are edits again, unless a newer edit took their place.
    /// Rows deleted show again, marked to delete; rows added are new rows again, with the text
    /// typed. `read` gives the value read for a cell, or saved for a row added.
    pub fn rolled_back(&mut self, read: impl Fn(usize, usize) -> Option<Value>) {
        self.version += 1;
        for row in std::mem::take(&mut self.uncommitted_gone) {
            self.gone.remove(&row);
            self.deleted.insert(row);
        }
        let added = std::mem::take(&mut self.uncommitted_added);
        let back: HashSet<usize> = added.iter().map(|(row, _)| *row).collect();
        for (row, typed) in added {
            self.added.insert(row, Added::New);
            self.deleted.remove(&row);
            for (col, text) in typed {
                self.cells.entry((row, col)).or_insert(text);
            }
        }
        self.stored.retain(|(row, _), _| !back.contains(row));
        self.uncommitted.retain(|(row, _), _| !back.contains(row));
        let mut cells: Vec<_> = self.uncommitted.drain().collect();
        cells.sort_by_key(|(at, _)| *at);
        for (at, before) in cells {
            let saved = self.stored.remove(&at);
            if let Some(before) = before {
                self.stored.insert(at, before);
            }
            let Some(held) = self.stored.get(&at).cloned().or_else(|| read(at.0, at.1)) else {
                continue;
            };
            match self.cells.get(&at) {
                Some(edit) => {
                    if same(&held, edit.as_deref()) {
                        self.cells.remove(&at);
                    }
                }
                None => {
                    if let Some(saved) = saved {
                        let text = text_of(&saved);
                        if !same(&held, text.as_deref()) {
                            self.cells.insert(at, text);
                        }
                    }
                }
            }
        }
        self.undo.clear();
        self.notice = None;
        self.failed = None;
    }

    /// The edits for the engine: rows changed, new rows and rows to delete. Each row read or saved
    /// goes by `number`, the number the grid shows less one, so the engine's words name the row as
    /// the grid does; new rows go in the order of `new_rows`, the order they show. `read` gives a
    /// row as read, or as saved for a row added. With them, the rows of the grid the engine's rows
    /// stand for.
    pub fn engine_edits(
        &self,
        target: &EditTarget,
        columns: &[Column],
        read: impl Fn(usize) -> Option<Row>,
        number: impl Fn(usize) -> usize,
        new_rows: &[usize],
        filter: Option<String>,
    ) -> (Edits, Pending) {
        let mut pending = Pending::default();
        let mut rows: Vec<EditedRow> = Vec::new();
        let mut last = None;
        for (&(row, col), text) in &self.cells {
            if !self.updates(row) {
                continue;
            }
            if last == Some(row) {
                if let Some(edited) = rows.last_mut() {
                    edited.cells.push((col, text.clone()));
                }
                continue;
            }
            let Some(values) = read(row) else {
                continue;
            };
            last = Some(row);
            let number = number(row);
            pending.rows.insert(number, row);
            rows.push(EditedRow {
                row: number,
                values: self.current_row(row, &values),
                cells: vec![(col, text.clone())],
            });
        }
        rows.sort_by_key(|row| row.row);
        let mut inserted = Vec::new();
        for &row in new_rows.iter().filter(|row| self.is_new(**row)) {
            pending.added.push(row);
            inserted.push(NewRow {
                cells: self
                    .cells
                    .range((row, 0)..(row + 1, 0))
                    .map(|(&(_, col), text)| (col, text.clone()))
                    .collect(),
            });
        }
        let mut deleted: Vec<(usize, DeletedRow)> = self
            .deleted
            .iter()
            .filter_map(|&row| {
                let values = read(row)?;
                Some((
                    row,
                    DeletedRow {
                        row: number(row),
                        values: self.current_row(row, &values),
                    },
                ))
            })
            .collect();
        deleted.sort_by_key(|(_, deleted)| deleted.row);
        for (row, deleted) in &deleted {
            pending.rows.insert(deleted.row, *row);
            pending.deleted.push(*row);
        }
        let edits = Edits {
            target: target.clone(),
            columns: columns.to_vec(),
            rows,
            inserted,
            deleted: deleted.into_iter().map(|(_, deleted)| deleted).collect(),
            filter,
        };
        (edits, pending)
    }

    /// A save went through, for the rows of [`CellEdits::pending`]: the cells saved show what the
    /// server stored, and are no longer edited; a row read back empty keeps the text that was
    /// saved. New rows hold the values read back in `width` columns, or the text typed when not
    /// read back; rows deleted leave the grid. Not committed, all of it comes back if the
    /// transaction rolls back. A save can't be undone.
    pub fn apply(&mut self, saved: &Saved, width: usize) -> Applied {
        self.version += 1;
        let pending = self.pending.take().unwrap_or_default();
        for row in &saved.rows {
            let id = pending.rows.get(&row.row).copied().unwrap_or(row.row);
            for (col, text) in self.take_cells(id) {
                let value = row
                    .values
                    .iter()
                    .find(|(at, _)| *at == col)
                    .map(|(_, value)| value.clone())
                    .unwrap_or_else(|| text.map_or(Value::Null, Value::Text));
                let before = self.stored.insert((id, col), value);
                if !saved.committed {
                    self.uncommitted.entry((id, col)).or_insert(before);
                }
            }
        }
        let mut applied = Applied {
            new: saved.inserted.len(),
            changed: saved.rows.len(),
            deleted: pending.deleted.len(),
            ..Applied::default()
        };
        for (&id, inserted) in pending.added.iter().zip(&saved.inserted) {
            let typed = self.take_cells(id);
            let state = match &inserted.values {
                Some(values) => {
                    let mut row = vec![Value::Null; width];
                    for (col, value) in values {
                        if let Some(cell) = row.get_mut(*col) {
                            *cell = value.clone();
                        }
                    }
                    applied.outside += usize::from(inserted.outside_filter);
                    Added::Stored(row)
                }
                None => {
                    let mut cells = vec![None; width];
                    for (col, text) in &typed {
                        if let Some(cell) = cells.get_mut(*col) {
                            *cell = Some(text.clone());
                        }
                    }
                    applied.unread.push(typed.clone());
                    Added::Unread(cells)
                }
            };
            self.added.insert(id, state);
            if !saved.committed {
                self.uncommitted_added.push((id, typed));
            }
        }
        for &id in &pending.deleted {
            self.deleted.remove(&id);
            self.take_cells(id);
            self.gone.insert(id);
            if !saved.committed {
                self.uncommitted_gone.push(id);
            }
        }
        if saved.committed {
            self.committed();
        }
        self.undo.clear();
        self.failed = None;
        applied
    }
}

/// The text a cell holds, as an edit would write it: `None` for NULL.
pub fn text_of(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        value => Some(value_text(value, &mut String::new()).to_owned()),
    }
}

fn same(value: &Value, text: Option<&str>) -> bool {
    match (value, text) {
        (Value::Null, None) => true,
        (Value::Null, Some(_)) | (_, None) => false,
        (value, Some(text)) => value_text(value, &mut String::new()) == text,
    }
}

/// A value the one-line cell editor would change: it drops line breaks and tabs.
pub fn one_line(value: &Value) -> bool {
    match value {
        Value::Text(text) => !text.contains(['\n', '\r', '\t']),
        Value::Null => true,
        value => !value_text(value, &mut String::new()).contains(['\n', '\r', '\t']),
    }
}

/// `2 rows changed · 3 cells`; with rows added or to delete,
/// `1 new row · 1 row changed · 2 rows to delete`, a count of 0 left out.
pub fn bar_text(tally: Tally) -> String {
    let changed = match tally.changed {
        1 => t!("edit.row_changed").to_string(),
        rows => t!("edit.rows_changed", rows = rows).to_string(),
    };
    if tally.new == 0 && tally.deleted == 0 {
        let cells = match tally.cells {
            1 => t!("edit.cell").to_string(),
            cells => t!("edit.cells", cells = cells).to_string(),
        };
        return format!("{changed} · {cells}");
    }
    let mut parts = Vec::new();
    if tally.new > 0 {
        parts.push(new_rows(tally.new));
    }
    if tally.changed > 0 {
        parts.push(changed);
    }
    if tally.deleted > 0 {
        parts.push(match tally.deleted {
            1 => t!("edit.row_to_delete").to_string(),
            rows => t!("edit.rows_to_delete", rows = result::count(rows)).to_string(),
        });
    }
    parts.join(" · ")
}

fn new_rows(rows: usize) -> String {
    match rows {
        1 => t!("edit.new_row").into(),
        rows => t!("edit.new_rows", rows = result::count(rows)).into(),
    }
}

/// The edit bar over the rows one save deletes.
pub fn too_many_text(rows: usize) -> String {
    t!(
        "edit.too_many",
        rows = result::count(rows),
        most = result::count(MOST_DELETED)
    )
    .into()
}

/// `public.orders · editable`, or `Read-only: …`; nothing while the metadata connection is asked.
pub fn footer(state: &Editability) -> Option<(bool, SharedString)> {
    match state {
        Editability::Checking => None,
        Editability::Yes(target) => Some((
            true,
            t!(
                "edit.editable",
                table = format!("{}.{}", target.namespace, target.table)
            )
            .into(),
        )),
        Editability::Documents(target) => Some((
            true,
            t!("edit.editable", table = target.name.to_string()).into(),
        )),
        Editability::No(text) => Some((false, text.clone())),
    }
}

/// The footer's words for a read-only result: `Read-only connection` alone.
pub fn not_editable(reason: &NotEditable) -> String {
    match reason {
        NotEditable::ReadOnlyConnection => t!("edit.read_only_connection").into(),
        reason => t!("edit.read_only", reason = reason.to_string()).into(),
    }
}

/// The title of the preview.
pub fn review_title(plan: &SavePlan) -> String {
    t!("edit.review_title", table = plan.table()).into()
}

/// What the statements do to the transaction, with the connection in `**`; a save that deletes says
/// the rows are read again first.
pub fn review_explanation(plan: &SavePlan, place: &str) -> String {
    let count = plan.writes();
    let statements = transaction::statements(count);
    let only_updates = plan.deletes() == 0 && plan.inserts() == 0;
    let text: String = if plan.in_open_transaction() {
        t!("edit.in_open", statements = statements, place = place).into()
    } else if plan.leaves_open() {
        t!("edit.leaves_open", statements = statements, place = place).into()
    } else if !only_updates {
        t!("edit.commits_rows", statements = statements, place = place).into()
    } else if count == 1 {
        t!("edit.commits_one", place = place).into()
    } else {
        t!("edit.commits", statements = statements, place = place).into()
    };
    match plan.deletes() {
        0 => text,
        1 => format!("{text} {}", t!("edit.reads_deleted_one")),
        rows => format!(
            "{text} {}",
            t!("edit.reads_deleted", rows = result::count(rows))
        ),
    }
}

/// `Run 2 Statements`.
pub fn run_label(count: usize) -> String {
    match count {
        1 => t!("edit.run_one").into(),
        count => t!("edit.run", count = count).into(),
    }
}

/// The preview's warning for a save that deletes rows of `table`: the tables whose rows go with
/// them.
pub fn cascade_text(table: &str, tables: &[String]) -> Option<String> {
    let (last, rest) = tables.split_last()?;
    let tables = match rest {
        [] => last.clone(),
        rest => t!("edit.and", first = rest.join(", "), last = last).into(),
    };
    Some(t!("edit.cascade", table = table, tables = tables).into())
}

/// `Saved 2 rows of public.orders in 9 ms. …`; with rows added or deleted,
/// `Saved main.orders in 14 ms: 1 new row, 1 row changed, 2 rows deleted. …`, and what came of new
/// rows not read back (`unread`, one per row) or out of the WHERE. `db` names the database.
pub fn saved_text(
    applied: &Applied,
    unread: &[Unread],
    db: &str,
    table: &str,
    elapsed: Duration,
) -> String {
    let time = result::time(elapsed);
    if applied.new == 0 && applied.deleted == 0 {
        return match applied.changed {
            1 => t!("edit.saved_one", table = table, time = time).into(),
            rows => t!("edit.saved", rows = rows, table = table, time = time).into(),
        };
    }
    let mut parts = Vec::new();
    if applied.new > 0 {
        parts.push(new_rows(applied.new));
    }
    match applied.changed {
        0 => {}
        1 => parts.push(t!("edit.row_changed").into()),
        rows => parts.push(t!("edit.rows_changed", rows = rows).into()),
    }
    match applied.deleted {
        0 => {}
        1 => parts.push(t!("edit.row_deleted").into()),
        rows => parts.push(t!("edit.rows_deleted", rows = result::count(rows)).into()),
    }
    let mut text: String = t!(
        "edit.saved_rows",
        table = table,
        time = time,
        rows = parts.join(", ")
    )
    .into();
    let mut said = false;
    match unread {
        [] => {}
        [why] if applied.new == 1 => {
            let why: String = match why {
                Unread::Default => t!("edit.unread_default", db = db).into(),
                Unread::NullKey => t!("edit.unread_null", db = db).into(),
                Unread::Other => t!("edit.unread_other").into(),
            };
            text = format!("{text} {why} {}", t!("edit.run_again"));
            said = true;
        }
        rows => {
            let rows = new_rows(rows.len());
            text = format!(
                "{text} {} {}",
                t!("edit.unread_some", rows = rows),
                t!("edit.run_again")
            );
            said = true;
        }
    }
    match applied.outside {
        0 => {}
        1 if applied.new == 1 => {
            text = format!("{text} {}", t!("edit.outside_it"));
            said = true;
        }
        1 => {
            text = format!("{text} {}", t!("edit.outside_one"));
            said = true;
        }
        rows => {
            text = format!("{text} {}", t!("edit.outside", rows = new_rows(rows)));
            said = true;
        }
    }
    if !said {
        text = format!("{text} {}", t!("edit.shows_stored"));
    }
    text
}

/// Why a new row with `typed` cells was not read back from a database of `kind`, as the engine
/// decides it: a key typed as NULL, or a key column left to a default other than the one
/// `AUTO_INCREMENT` column.
pub fn unread(kind: DbKind, target: &EditTarget, typed: &[(usize, Option<String>)]) -> Unread {
    let mut auto = false;
    for key in &target.key {
        match typed.iter().find(|(col, _)| *col == key.index) {
            Some((_, None)) if qd_sql::replaces_null_key(kind) => return Unread::NullKey,
            Some(_) => {}
            None if !auto
                && matches!(
                    target.insert.get(key.index),
                    Some(InsertColumn::Auto { .. })
                ) =>
            {
                auto = true;
            }
            None if qd_sql::hides_default_key(kind) => return Unread::Default,
            None => {}
        }
    }
    Unread::Other
}

/// The statements of a plan that write, as Messages and the history keep them, each with what
/// Messages says it did: `DELETE`s, then `UPDATE`s, then `INSERT`s.
pub fn written(plan: &SavePlan) -> Vec<(String, String)> {
    let statements = plan.statements();
    let framing = statements.len() - plan.writes();
    let inserts = plan.inserts();
    let updates = plan.updates();
    let groups = plan.writes() - updates - inserts;
    let mut left = plan.deletes();
    let mut results: Vec<String> = Vec::with_capacity(plan.writes());
    for _ in 0..groups {
        let rows = left.min(qd_sql::DELETE_GROUP);
        left -= rows;
        results.push(match rows {
            1 => t!("edit.line_deleted_one").into(),
            rows => t!("edit.line_deleted", rows = result::count(rows)).into(),
        });
    }
    results.extend((0..updates).map(|_| t!("edit.line_saved").into()));
    results.extend((0..inserts).map(|_| t!("edit.line_inserted").into()));
    // Only SQL Server's manual commit has no opening, and then no closing either.
    statements
        .into_iter()
        .skip(framing.min(1))
        .take(plan.writes())
        .map(|statement| statement.trim_end_matches(';').to_owned())
        .zip(results)
        .collect()
}

/// The text of a cell as the grid shows it, edited or not.
pub fn shown<'a>(edits: &'a CellEdits, row: usize, col: usize, read: &'a Value) -> Cow<'a, Value> {
    match edits.edited(row, col) {
        Some(Some(text)) => Cow::Owned(Value::Text(text.clone())),
        Some(None) => Cow::Owned(Value::Null),
        None => Cow::Borrowed(edits.current(row, col, read)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qd_engine::{InsertedRow, KeyColumn, ReadOnlyColumn, SavedRow};

    fn target() -> EditTarget {
        EditTarget {
            namespace: "public".into(),
            table: "orders".into(),
            columns: vec![
                ColumnEdit::Editable {
                    column: "id".into(),
                },
                ColumnEdit::Editable {
                    column: "note".into(),
                },
                ColumnEdit::ReadOnly(ReadOnlyColumn::Computed),
            ],
            key: vec![KeyColumn {
                index: 0,
                column: "id".into(),
            }],
            insert: Vec::new(),
            required: Vec::new(),
            key_types: Vec::new(),
        }
    }

    fn edits() -> CellEdits {
        CellEdits {
            state: Editability::Yes(target()),
            ..CellEdits::default()
        }
    }

    #[test]
    fn the_same_text_is_no_edit() {
        let mut edits = edits();
        edits.set(0, 1, Some("paid".into()), &Value::Text("paid".into()));
        assert!(edits.is_empty());
        edits.set(0, 1, Some("shipped".into()), &Value::Text("paid".into()));
        assert_eq!(edits.counts(), (1, 1));
        edits.set(0, 1, Some("paid".into()), &Value::Text("paid".into()));
        assert!(
            edits.is_empty(),
            "typing the value back takes the edit away"
        );
        edits.set(0, 0, Some("10481".into()), &Value::Int(10481));
        assert!(edits.is_empty(), "a number compares as the server wrote it");
    }

    #[test]
    fn an_empty_string_is_not_null() {
        let mut edits = edits();
        edits.set(1, 1, Some(String::new()), &Value::Null);
        assert_eq!(edits.edited(1, 1), Some(&Some(String::new())));
        edits.set(2, 1, None, &Value::Text(String::new()));
        assert_eq!(edits.edited(2, 1), Some(&None));
        edits.set(3, 1, None, &Value::Null);
        assert_eq!(edits.edited(3, 1), None);
        assert_eq!(edits.counts(), (2, 2));
    }

    #[test]
    fn read_only_columns_say_why() {
        let edits = edits();
        let columns: Vec<Column> = ["id", "note", "gross"]
            .into_iter()
            .map(|name| Column {
                name: name.into(),
                type_name: "text".into(),
                nullable: None,
                origin: None,
            })
            .collect();
        assert_eq!(edits.check(1, &columns), Ok(()));
        assert_eq!(
            edits.check(2, &columns),
            Err(Refusal::Cell(
                "gross is computed, so it can't be edited.".into()
            ))
        );
        let no = CellEdits {
            state: Editability::No("columns come from 2 tables".into()),
            ..CellEdits::default()
        };
        assert_eq!(no.check(1, &columns), Err(Refusal::Result));
        assert_eq!(
            CellEdits::default().check(1, &columns),
            Err(Refusal::Checking)
        );
        assert!(edits.is_key(0) && !edits.is_key(1));
    }

    #[test]
    fn rows_go_to_the_engine_in_order_with_what_the_server_stored() {
        let mut edits = edits();
        let read = |row: usize| {
            Some(vec![
                Value::Int(10 + row as i64),
                Value::Text(format!("n{row}")),
                Value::Int(0),
            ])
        };
        edits.set(4, 1, Some("b".into()), &Value::Text("n4".into()));
        edits.set(2, 1, None, &Value::Text("n2".into()));
        edits.set(2, 0, Some("99".into()), &Value::Int(12));
        let saved = Saved {
            rows: vec![SavedRow {
                row: 4,
                values: vec![(1, Value::Text("B".into()))],
            }],
            inserted: Vec::new(),
            deleted: 0,
            elapsed: Duration::from_millis(9),
            committed: true,
        };
        let sent = edits
            .engine_edits(&target(), &[], read, |row| row, &[], None)
            .0;
        assert_eq!(
            sent.rows
                .iter()
                .map(|row| (row.row, row.cells.clone()))
                .collect::<Vec<_>>(),
            vec![
                (2, vec![(0, Some("99".into())), (1, None)]),
                (4, vec![(1, Some("b".into()))])
            ]
        );
        edits.apply(&saved, 3);
        assert_eq!(edits.counts(), (1, 2), "row 2 was not saved");
        assert_eq!(
            edits.current(4, 1, &Value::Text("n4".into())),
            &Value::Text("B".into())
        );
        edits.set(4, 1, Some("c".into()), &Value::Text("B".into()));
        let again = edits
            .engine_edits(&target(), &[], read, |row| row, &[], None)
            .0;
        let row4 = again.rows.iter().find(|row| row.row == 4).unwrap();
        assert_eq!(
            row4.values[1],
            Value::Text("B".into()),
            "the next WHERE has what the server stored"
        );
    }

    #[test]
    fn a_failed_row_clears_when_edited() {
        let mut edits = edits();
        edits.set(3, 1, Some("x".into()), &Value::Null);
        edits.failed = Some(3);
        edits.set(3, 1, Some("y".into()), &Value::Null);
        assert_eq!(edits.failed, None);
        edits.failed = Some(3);
        edits.revert(3, 1);
        assert_eq!(edits.failed, None);
    }

    fn text(value: &str) -> Value {
        Value::Text(value.into())
    }

    fn saved(cells: &[((usize, usize), &str)], committed: bool) -> Saved {
        Saved {
            rows: cells
                .iter()
                .map(|((row, col), value)| SavedRow {
                    row: *row,
                    values: vec![(*col, text(value))],
                })
                .collect(),
            inserted: Vec::new(),
            deleted: 0,
            elapsed: Duration::from_millis(1),
            committed,
        }
    }

    #[test]
    fn undo_goes_back_one_change_at_a_time() {
        let mut edits = edits();
        assert_eq!(edits.undo(), None);
        edits.set(0, 1, Some("a".into()), &text("n0"));
        edits.set(0, 1, Some("a".into()), &text("n0"));
        edits.set(0, 1, Some("b".into()), &text("n0"));
        edits.set(1, 1, None, &text("n1"));
        edits.revert(0, 1);
        edits.revert(0, 1);
        edits.warning = Some("why".into());
        assert_eq!(edits.undo(), Some((0, 1)), "the revert");
        assert_eq!(edits.edited(0, 1), Some(&Some("b".into())));
        assert_eq!(edits.warning, None);
        assert_eq!(edits.undo(), Some((1, 1)), "Set to NULL");
        assert_eq!(edits.edited(1, 1), None);
        assert_eq!(edits.undo(), Some((0, 1)));
        assert_eq!(edits.edited(0, 1), Some(&Some("a".into())));
        assert_eq!(
            edits.undo(),
            Some((0, 1)),
            "the same text again was no step"
        );
        assert!(edits.is_empty());
        assert_eq!(edits.undo(), None);

        edits.set(0, 1, Some("a".into()), &text("n0"));
        edits.set(0, 1, Some("n0".into()), &text("n0"));
        assert!(edits.is_empty(), "typed back to the value read");
        assert_eq!(edits.undo(), Some((0, 1)));
        assert_eq!(edits.edited(0, 1), Some(&Some("a".into())));

        edits.discard();
        assert_eq!(edits.undo(), None, "Discard can't be undone");
        edits.set(0, 1, Some("a".into()), &text("n0"));
        edits.apply(&saved(&[((0, 1), "a")], false), 3);
        assert_eq!(edits.undo(), None, "a save can't be undone");
    }

    #[test]
    fn saved_cells_come_back_when_the_transaction_rolls_back() {
        let read = |row: usize, _: usize| Some(text(&format!("n{row}")));
        let mut edits = edits();
        for row in 0..4 {
            edits.set(row, 1, Some(format!("e{row}")), &text(&format!("n{row}")));
        }
        edits.apply(
            &saved(
                &[
                    ((0, 1), "E0"),
                    ((1, 1), "e1"),
                    ((2, 1), "e2"),
                    ((3, 1), "n3"),
                ],
                false,
            ),
            3,
        );
        assert!(edits.is_empty());
        assert!(edits.has_uncommitted());
        // A newer edit, an edit back to the value read, and a second save of a cell.
        edits.set(1, 1, Some("newer".into()), &text("e1"));
        edits.set(2, 1, Some("n2".into()), &text("e2"));
        edits.set(0, 1, Some("again".into()), &text("E0"));
        edits.apply(&saved(&[((0, 1), "again")], false), 3);
        edits.set(1, 1, Some("newest".into()), &text("e1"));
        edits.failed = Some(1);

        edits.rolled_back(read);
        assert!(!edits.has_uncommitted());
        assert_eq!(
            edits.edited(0, 1),
            Some(&Some("again".into())),
            "the last value saved"
        );
        assert_eq!(edits.current(0, 1, &text("n0")), &text("n0"));
        assert_eq!(edits.edited(1, 1), Some(&Some("newest".into())), "kept");
        assert_eq!(edits.edited(2, 1), None, "the database holds it again");
        assert_eq!(edits.edited(3, 1), None, "the server stored what was read");
        assert_eq!(
            edits.current_row(1, &vec![Value::Int(1), text("n1")])[1],
            text("n1")
        );
        assert_eq!(edits.failed, None);
        assert_eq!(edits.undo(), None);
        assert_eq!(edits.counts(), (2, 2));
    }

    #[test]
    fn a_committed_save_keeps_the_cells() {
        let read = |row: usize, _: usize| Some(text(&format!("n{row}")));
        let mut edits = edits();
        edits.set(0, 1, Some("a".into()), &text("n0"));
        edits.apply(&saved(&[((0, 1), "a")], false), 3);
        edits.committed();
        edits.rolled_back(read);
        assert!(edits.is_empty(), "committed before the rollback");
        assert_eq!(edits.current(0, 1, &text("n0")), &text("a"));

        edits.set(1, 1, Some("b".into()), &text("n1"));
        edits.apply(&saved(&[((1, 1), "b")], false), 3);
        edits.set(2, 1, Some("c".into()), &text("n2"));
        edits.apply(&saved(&[((2, 1), "c")], true), 3);
        assert!(
            !edits.has_uncommitted(),
            "a save that commits commits the earlier one too"
        );
    }

    fn rows_target() -> EditTarget {
        let value = |column: &str| InsertColumn::Value {
            column: column.into(),
        };
        EditTarget {
            namespace: "main".into(),
            table: "orders".into(),
            columns: vec![
                ColumnEdit::Editable {
                    column: "id".into(),
                },
                ColumnEdit::Editable {
                    column: "customer_id".into(),
                },
                ColumnEdit::Editable {
                    column: "status".into(),
                },
                ColumnEdit::ReadOnly(ReadOnlyColumn::Computed),
            ],
            key: vec![KeyColumn {
                index: 0,
                column: "id".into(),
            }],
            insert: vec![
                InsertColumn::Auto {
                    column: "id".into(),
                    typed: false,
                },
                value("customer_id"),
                value("status"),
                InsertColumn::Generated {
                    column: "total".into(),
                },
            ],
            required: vec!["customer_id".into()],
            key_types: Vec::new(),
        }
    }

    fn row_edits() -> CellEdits {
        CellEdits {
            state: Editability::Yes(rows_target()),
            ..CellEdits::default()
        }
    }

    fn named(names: &[&str]) -> Vec<Column> {
        names
            .iter()
            .map(|name| Column {
                name: (*name).into(),
                type_name: "text".into(),
                nullable: None,
                origin: None,
            })
            .collect()
    }

    #[test]
    fn new_rows_go_under_the_row_picked() {
        let mut edits = row_edits();
        let a = edits.add_row(Some(2), Vec::new());
        let b = edits.add_row(Some(a), Vec::new());
        let c = edits.add_row(Some(2), Vec::new());
        let d = edits.add_row(None, Vec::new());
        let e = edits.add_row(Some(a), Vec::new());
        assert!(is_added(a) && !is_added(2) && a != b);
        assert_eq!(
            edits.chains()[&Some(2)],
            vec![c, a, e, b],
            "under the row picked, a new row under a new row goes after it"
        );
        assert_eq!(edits.chains()[&None], vec![d]);
        assert_eq!(edits.tally().new, 5);
        assert!(
            !edits.is_empty(),
            "a new row with no value typed is a change"
        );
        assert!(!edits.delete_rows(&[a]));
        assert_eq!(edits.chains()[&Some(2)], vec![c, e, b]);
        assert_eq!(edits.added(a), None);
        edits.delete_rows(&[d]);
        assert!(!edits.chains().contains_key(&None), "an empty list goes");
        let f = edits.add_row(Some(2), Vec::new());
        assert!(![a, b, c, d, e].contains(&f), "a number is not used again");
    }

    #[test]
    fn a_new_row_takes_text_where_its_insert_takes_a_value() {
        let mut edits = row_edits();
        let columns = named(&["id", "customer_id", "status", "total"]);
        let row = edits.add_row(Some(0), Vec::new());
        assert_eq!(edits.check_cell(row, 1, &columns), Ok(()));
        assert_eq!(
            edits.check_cell(row, 0, &columns),
            Err(Refusal::Cell(
                "The server numbers id, so it can't be typed.".into()
            ))
        );
        assert_eq!(
            edits.check_cell(row, 3, &columns),
            Err(Refusal::Cell(
                "total is computed, so it can't be edited.".into()
            ))
        );
        assert_eq!(
            edits.check_cell(0, 0, &columns),
            Ok(()),
            "the key of a row read can be edited"
        );
        assert_eq!(
            [0, 1, 2, 3].map(|col| edits.unset(col)),
            [
                Unset::Auto,
                Unset::Required,
                Unset::Default,
                Unset::Generated
            ]
        );
        assert!(!edits.copied(0) && edits.copied(1) && edits.copied(2) && !edits.copied(3));
        edits.set_added(row, 2, Some(String::new()));
        assert_eq!(
            edits.edited(row, 2),
            Some(&Some(String::new())),
            "an empty string, not the default"
        );
        edits.revert(row, 2);
        assert_eq!(edits.edited(row, 2), None, "the default again");
        edits.delete_rows(&[5]);
        assert_eq!(
            edits.check_cell(5, 1, &columns),
            Err(Refusal::Cell(
                "This row is marked to delete: Restore Row to edit it.".into()
            ))
        );
        assert_eq!(edits.takes_rows(), Ok(()));
        assert_eq!(
            super::tests::edits().takes_rows(),
            Err(Refusal::Result),
            "no INSERT known"
        );
        assert_eq!(CellEdits::default().takes_rows(), Err(Refusal::Checking));
    }

    #[test]
    fn delete_row_marks_restores_and_drops_new_rows() {
        let mut edits = row_edits();
        edits.set(4, 2, Some("x".into()), &text("paid"));
        let new = edits.add_row(Some(4), vec![(2, Some("typed".into()))]);
        edits.set_added(new, 1, Some("7".into()));
        assert!(!edits.delete_rows(&[4, 5]));
        assert_eq!(
            edits.tally(),
            Tally {
                new: 1,
                changed: 0,
                deleted: 2,
                cells: 0
            },
            "a row changed and deleted is only deleted"
        );
        assert!(!edits.restores(&[4, 6]));
        assert!(
            !edits.delete_rows(&[4, 6]),
            "a group with a row not marked marks them all"
        );
        assert_eq!(edits.tally().deleted, 3);
        edits.failed = Some(6);
        assert!(edits.restores(&[4, 6]));
        assert!(edits.delete_rows(&[4, 6]), "all marked: Restore");
        assert_eq!(edits.failed, None, "Restore clears the red border");
        assert_eq!(
            edits.tally(),
            Tally {
                new: 1,
                changed: 1,
                deleted: 1,
                cells: 1
            },
            "the edit of row 4 is back"
        );
        assert!(!edits.delete_rows(&[new]));
        assert_eq!(edits.edited(new, 1), None);
        assert_eq!(edits.tally().new, 0);
        assert_eq!(
            edits.undo(),
            Some((4, 2)),
            "the steps of the new row went with it"
        );
        assert_eq!(edits.undo(), None);
    }

    #[test]
    fn the_engine_gets_rows_by_their_number_in_the_grid() {
        let mut edits = row_edits();
        let read = |row: usize| {
            Some(vec![
                Value::Int(100 + row as i64),
                Value::Int(1),
                text("paid"),
                Value::Int(9),
            ])
        };
        edits.set(7, 2, Some("shipped".into()), &text("paid"));
        edits.set(3, 2, Some("lost".into()), &text("paid"));
        edits.delete_rows(&[5, 3]);
        let first = edits.add_row(Some(7), vec![(1, Some("4".into()))]);
        let second = edits.add_row(Some(1), Vec::new());
        // Sorted: row 7 shows second, row 5 fifth, row 3 seventh.
        let number = |row: usize| match row {
            7 => 1,
            5 => 4,
            3 => 6,
            row => row,
        };
        let (sent, pending) = edits.engine_edits(
            &rows_target(),
            &[],
            read,
            number,
            &[second, first],
            Some("status = 'paid'".into()),
        );
        assert_eq!(
            sent.rows
                .iter()
                .map(|row| (row.row, row.cells.clone()))
                .collect::<Vec<_>>(),
            vec![(1, vec![(2, Some("shipped".into()))])],
            "row 3 is deleted, not changed"
        );
        assert_eq!(
            sent.deleted.iter().map(|row| row.row).collect::<Vec<_>>(),
            vec![4, 6]
        );
        assert_eq!(sent.deleted[0].values[0], Value::Int(105));
        assert_eq!(
            sent.inserted
                .iter()
                .map(|row| row.cells.clone())
                .collect::<Vec<_>>(),
            vec![vec![], vec![(1, Some("4".into()))]],
            "in the order they show"
        );
        assert_eq!(sent.filter.as_deref(), Some("status = 'paid'"));
        assert_eq!(pending.rows, HashMap::from([(1, 7), (4, 5), (6, 3)]));
        assert_eq!(pending.added, vec![second, first]);
        assert_eq!(pending.deleted, vec![5, 3]);
    }

    fn inserted(values: Option<Vec<(usize, Value)>>, outside_filter: bool) -> InsertedRow {
        InsertedRow {
            values,
            outside_filter,
        }
    }

    #[test]
    fn a_save_turns_new_rows_into_rows_and_deleted_rows_go() {
        let mut edits = row_edits();
        edits.set(7, 2, Some("shipped".into()), &text("paid"));
        edits.delete_rows(&[5]);
        let stored = edits.add_row(Some(7), vec![(1, Some("4".into()))]);
        let unread = edits.add_row(Some(stored), vec![(2, None)]);
        edits.pending = Some(Pending {
            rows: HashMap::from([(0, 7), (3, 5)]),
            added: vec![stored, unread],
            deleted: vec![5],
        });
        let saved = Saved {
            rows: vec![SavedRow {
                row: 0,
                values: vec![(2, text("SHIPPED"))],
            }],
            inserted: vec![
                inserted(
                    Some(vec![
                        (0, Value::Int(10469)),
                        (1, Value::Int(4)),
                        (2, text("pending")),
                    ]),
                    true,
                ),
                inserted(None, false),
            ],
            deleted: 1,
            elapsed: Duration::from_millis(14),
            committed: true,
        };
        let applied = edits.apply(&saved, 4);
        assert_eq!(
            applied,
            Applied {
                new: 2,
                changed: 1,
                deleted: 1,
                unread: vec![vec![(2, None)]],
                outside: 1
            }
        );
        assert!(edits.is_empty());
        assert_eq!(edits.pending, None);
        assert_eq!(
            edits.current(7, 2, &text("paid")),
            &text("SHIPPED"),
            "by the number the engine gave"
        );
        assert_eq!(
            edits.added(stored),
            Some(&Added::Stored(vec![
                Value::Int(10469),
                Value::Int(4),
                text("pending"),
                Value::Null
            ]))
        );
        assert_eq!(
            edits.added(unread),
            Some(&Added::Unread(vec![None, None, Some(None), None]))
        );
        assert!(edits.gone_rows().contains(&5) && !edits.is_deleted(5));
        assert_eq!(edits.chains()[&Some(7)], vec![stored, unread], "in place");
        let columns = named(&["id", "customer_id", "status", "total"]);
        assert_eq!(
            edits.check_cell(stored, 2, &columns),
            Ok(()),
            "a row saved is a row"
        );
        assert!(matches!(
            edits.check_cell(unread, 2, &columns),
            Err(Refusal::Cell(_))
        ));
        assert!(!edits.delete_rows(&[unread]));
        assert!(
            !edits.is_deleted(unread) && edits.added(unread).is_some(),
            "a row not read back can't be deleted"
        );
        edits.delete_rows(&[stored]);
        assert!(edits.is_deleted(stored));
        assert!(!edits.has_uncommitted());
    }

    #[test]
    fn rows_saved_come_back_when_the_transaction_rolls_back() {
        let mut edits = row_edits();
        let read = |_: usize, _: usize| Some(text("paid"));
        let save = |edits: &mut CellEdits, new: usize, committed: bool| {
            edits.pending = Some(Pending {
                rows: HashMap::from([(3, 5)]),
                added: vec![new],
                deleted: vec![5],
            });
            let saved = Saved {
                rows: Vec::new(),
                inserted: vec![inserted(
                    Some(vec![(0, Value::Int(1)), (1, Value::Int(4)), (2, text("x"))]),
                    false,
                )],
                deleted: 1,
                elapsed: Duration::from_millis(1),
                committed,
            };
            edits.apply(&saved, 4);
        };
        edits.delete_rows(&[5]);
        let new = edits.add_row(Some(7), vec![(1, Some("4".into())), (2, Some("x".into()))]);
        save(&mut edits, new, false);
        assert!(edits.has_uncommitted() && edits.is_empty());
        edits.set(new, 2, Some("y".into()), &text("x"));
        edits.rolled_back(read);
        assert!(!edits.has_uncommitted());
        assert!(edits.is_new(new), "a new row again");
        assert_eq!(
            edits.edited(new, 1),
            Some(&Some("4".into())),
            "the text typed"
        );
        assert_eq!(
            edits.edited(new, 2),
            Some(&Some("y".into())),
            "a newer edit stays"
        );
        assert!(
            edits.is_deleted(5) && !edits.gone_rows().contains(&5),
            "back, marked to delete"
        );
        assert_eq!(
            edits.tally(),
            Tally {
                new: 1,
                changed: 0,
                deleted: 1,
                cells: 0
            }
        );

        save(&mut edits, new, false);
        edits.committed();
        edits.rolled_back(read);
        assert!(edits.is_empty(), "committed before the rollback");
        assert!(edits.gone_rows().contains(&5));
        assert!(matches!(edits.added(new), Some(Added::Stored(_))));
    }

    #[test]
    fn discard_drops_new_rows_and_marks() {
        let mut edits = row_edits();
        let new = edits.add_row(None, vec![(1, Some("4".into()))]);
        edits.delete_rows(&[2]);
        edits.set(1, 2, Some("x".into()), &text("paid"));
        edits.failed = Some(new);
        edits.discard();
        assert!(edits.is_empty());
        assert!(edits.chains().is_empty() && edits.added(new).is_none());
        assert!(!edits.is_deleted(2));
        assert_eq!(edits.failed, None);
    }

    #[test]
    fn one_save_deletes_up_to_ten_thousand_rows() {
        let mut edits = row_edits();
        let rows: Vec<usize> = (0..12_400).collect();
        edits.delete_rows(&rows);
        let tally = edits.tally();
        assert!(tally.too_many());
        assert_eq!(bar_text(tally), "12,400 rows to delete");
        assert_eq!(
            too_many_text(tally.deleted),
            "12,400 rows to delete. One save deletes up to 10,000: use a DELETE statement in the \
             editor for more."
        );
        assert!(edits.delete_rows(&rows[..2_400]), "Restore of some");
        assert!(!edits.tally().too_many());
    }

    #[test]
    fn words_of_rows_added_and_deleted() {
        let tally = |new, changed, deleted| Tally {
            new,
            changed,
            deleted,
            cells: 9,
        };
        assert_eq!(
            bar_text(tally(1, 1, 2)),
            "1 new row · 1 row changed · 2 rows to delete"
        );
        assert_eq!(bar_text(tally(2, 0, 1)), "2 new rows · 1 row to delete");
        assert_eq!(bar_text(tally(0, 0, 3)), "3 rows to delete");

        let ms = Duration::from_millis;
        let applied = Applied {
            new: 1,
            changed: 1,
            deleted: 2,
            ..Applied::default()
        };
        assert_eq!(
            saved_text(&applied, &[], "SQLite", "main.orders", ms(14)),
            "Saved main.orders in 14 ms: 1 new row, 1 row changed, 2 rows deleted. The grid \
             shows the values the server stored."
        );
        let one_new = Applied {
            new: 1,
            unread: vec![Vec::new()],
            ..Applied::default()
        };
        assert_eq!(
            saved_text(
                &one_new,
                &[Unread::Default],
                "MySQL",
                "main.devices",
                ms(11)
            ),
            "Saved main.devices in 11 ms: 1 new row. MySQL gives no way to read it back, because \
             its key comes from DEFAULT. Run the query again to see what the server stored."
        );
        let outside = Applied {
            new: 1,
            outside: 1,
            ..Applied::default()
        };
        assert_eq!(
            saved_text(&outside, &[], "SQLite", "main.orders", ms(9)),
            "Saved main.orders in 9 ms: 1 new row. It does not match the WHERE, so it leaves \
             the grid at the next load."
        );
        let mixed = Applied {
            new: 3,
            outside: 2,
            ..Applied::default()
        };
        assert_eq!(
            saved_text(&mixed, &[Unread::Other], "MySQL", "shop.orders", ms(9)),
            "Saved shop.orders in 9 ms: 3 new rows. 1 new row could not be read back. Run the \
             query again to see what the server stored. 2 new rows do not match the WHERE, so \
             they leave the grid at the next load."
        );

        assert_eq!(
            cascade_text("orders", &["order_items".into()]).as_deref(),
            Some(
                "Deleting rows of orders also deletes their rows in order_items (ON DELETE \
                 CASCADE). querydo can't tell how many."
            )
        );
        assert_eq!(
            cascade_text("orders", &["a".into(), "b".into(), "c".into()]).as_deref(),
            Some(
                "Deleting rows of orders also deletes their rows in a, b and c (ON DELETE \
                 CASCADE). querydo can't tell how many."
            )
        );
        assert_eq!(cascade_text("orders", &[]), None);
    }

    #[test]
    fn a_new_row_not_read_back_says_why() {
        let counted = rows_target();
        assert_eq!(unread(DbKind::MySql, &counted, &[]), Unread::Other);
        let mut uuid = rows_target();
        uuid.insert[0] = InsertColumn::Value {
            column: "id".into(),
        };
        assert_eq!(
            unread(DbKind::MySql, &uuid, &[(1, Some("4".into()))]),
            Unread::Default
        );
        assert_eq!(
            unread(DbKind::Sqlite, &counted, &[(0, None)]),
            Unread::NullKey
        );
        assert_eq!(
            unread(DbKind::Postgres, &uuid, &[]),
            Unread::Other,
            "PostgreSQL returns the key: a trigger kept the row"
        );
    }

    #[test]
    fn line_breaks_and_tabs_stay_out_of_the_one_line_editor() {
        assert!(one_line(&Value::Text("call before delivery".into())));
        assert!(!one_line(&Value::Text("a\nb".into())));
        assert!(!one_line(&Value::Text("a\tb".into())));
        assert!(one_line(&Value::Null));
        assert!(one_line(&Value::Int(4)));
    }

    #[test]
    fn words_of_the_edit_bar_and_the_messages() {
        let changed = |changed, cells| Tally {
            changed,
            cells,
            ..Tally::default()
        };
        assert_eq!(bar_text(changed(2, 3)), "2 rows changed · 3 cells");
        assert_eq!(bar_text(changed(1, 1)), "1 row changed · 1 cell");
        assert_eq!(run_label(2), "Run 2 Statements");
        assert_eq!(run_label(1), "Run 1 Statement");
        let changed = |changed| Applied {
            changed,
            ..Applied::default()
        };
        let ms9 = Duration::from_millis(9);
        assert_eq!(
            saved_text(&changed(2), &[], "PostgreSQL", "public.orders", ms9),
            "Saved 2 rows of public.orders in 9 ms. The grid shows the values the server stored."
        );
        assert_eq!(
            saved_text(&changed(1), &[], "PostgreSQL", "public.orders", ms9),
            "Saved 1 row of public.orders in 9 ms. The grid shows the values the server stored."
        );
        assert_eq!(
            footer(&Editability::Yes(target())),
            Some((true, "public.orders · editable".into()))
        );
        let no_key = NotEditable::NoPrimaryKey {
            table: "import_rows".into(),
        };
        assert_eq!(
            footer(&Editability::No(not_editable(&no_key).into())),
            Some((false, "Read-only: import_rows has no primary key".into()))
        );
        assert_eq!(
            not_editable(&NotEditable::ReadOnlyConnection),
            "Read-only connection"
        );
        assert_eq!(footer(&Editability::Checking), None);
    }

    #[test]
    fn why_each_database_did_not_give_a_new_row_back() {
        let counted = rows_target();
        let mut uuid = rows_target();
        uuid.insert[0] = InsertColumn::Value {
            column: "id".into(),
        };
        let mut said = String::new();
        for kind in DbKind::ALL {
            said.push_str(&format!("{kind:?}\n"));
            for (name, target) in [("numbered", &counted), ("default", &uuid)] {
                for (typed, cells) in [
                    ("nothing", vec![]),
                    ("the key", vec![(0, Some("4".to_owned()))]),
                    ("null", vec![(0, None)]),
                    ("another column", vec![(1, Some("4".to_owned()))]),
                ] {
                    let why = unread(kind, target, &cells);
                    said.push_str(&format!("  {name} key, {typed} typed: {why:?}\n"));
                }
            }
        }
        insta::assert_snapshot!(said);
    }
}
