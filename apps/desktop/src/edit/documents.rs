//! Edits in a grid of documents. A cell is one place in its document, and more than one column can
//! show it, `address` and `address.city`: so the edits of a row are kept as the changes of its
//! document, and its cells are those of the document with the changes made.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::SharedString;
use qd_core::{CollectionName, DocumentChange, DocumentStep, steps_name};
use qd_engine::{
    DocumentProblem, DocumentRow, DocumentSaveError, DocumentSavePlan, DocumentTexts, MOST_DELETED,
    ResultBuffer, SavedDocument,
};
use rust_i18n::t;

use super::{Added, Applied, CellEdits, Editability, Pending, Tally};
use crate::result;

/// The most characters of a value in the tip of a cell another program changed.
const TOLD: usize = 60;

/// The collection whose documents can be edited, and what reads the values typed.
#[derive(Clone)]
pub struct DocumentTarget {
    pub name: CollectionName,
    pub texts: DocumentTexts,
}

impl PartialEq for DocumentTarget {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl fmt::Debug for DocumentTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DocumentTarget({})", self.name)
    }
}

impl Pending {
    /// The row of the grid that a command of the save is about.
    pub fn row(&self, row: DocumentRow) -> Option<usize> {
        match row {
            DocumentRow::Changed(row) | DocumentRow::Deleted(row) => self.rows.get(&row).copied(),
            DocumentRow::New(at) => self.added.get(at).copied(),
        }
    }
}

/// One document with changes not saved.
#[derive(Clone)]
pub struct EditedDocument {
    pub changes: Vec<DocumentChange>,
    /// The document with them, the only one of a buffer with the columns of the grid.
    pub shown: Arc<ResultBuffer>,
    /// The columns whose cells hold something else than was read.
    cols: BTreeSet<usize>,
}

impl EditedDocument {
    /// `None` when `changes` are none, or cannot be made in the document at `row` of `read`.
    pub fn new(read: &ResultBuffer, row: usize, changes: Vec<DocumentChange>) -> Option<Self> {
        if changes.is_empty() {
            return None;
        }
        let shown = read.edited(row, &changes)?.ok()?;
        // Typed, a value says its kind: `5` and `Double(5)` look the same in a cell.
        let (before, after) = (read.typed_row(row)?, shown.typed_row(0)?);
        let cells = before.iter().zip(&after).enumerate();
        let cols = cells.filter(|(_, (before, after))| before != after);
        Some(Self {
            changes,
            cols: cols.map(|(col, _)| col).collect(),
            shown: Arc::new(shown),
        })
    }
}

/// `⌘Z` puts these changes of a document in the place of those it has.
struct Step {
    row: usize,
    at: Vec<DocumentStep>,
    before: Vec<DocumentChange>,
}

#[derive(Default)]
pub(super) struct Documents {
    rows: BTreeMap<usize, EditedDocument>,
    /// Those read again since they were edited, as they were before: a buffer of one document.
    first: HashMap<usize, Arc<ResultBuffer>>,
    /// Those added, each alone in a buffer: as it was made, and once saved as the server has it.
    added: HashMap<usize, Arc<ResultBuffer>>,
    /// The keys the server refused in the row that failed; none when it named no key.
    refused: Vec<String>,
    undo: Vec<Step>,
}

impl Documents {
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Nothing is edited any more. Those added stay until their rows go.
    pub fn clear(&mut self) {
        *self = Self {
            added: std::mem::take(&mut self.added),
            ..Self::default()
        };
    }

    /// The row goes, with all there is of it.
    pub fn forget(&mut self, row: usize) {
        self.rows.remove(&row);
        self.first.remove(&row);
        self.added.remove(&row);
        self.undo.retain(|step| step.row != row);
    }

    pub fn names_refused(&self) -> bool {
        !self.refused.is_empty()
    }

    /// `changed`: a save would change the document at this row.
    pub fn count(&self, tally: &mut Tally, changed: impl Fn(usize) -> bool) {
        for (row, document) in &self.rows {
            if changed(*row) {
                tally.changed += 1;
                tally.cells += document.changes.len();
            }
        }
    }

    pub fn rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.rows.keys().copied()
    }

    pub fn has(&self, row: usize) -> bool {
        self.rows.contains_key(&row)
    }

    pub fn cells(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        let of = |(row, document): (&usize, &EditedDocument)| {
            let row = *row;
            let cols: Vec<usize> = document.cols.iter().copied().collect();
            cols.into_iter().map(move |col| (row, col))
        };
        self.rows.iter().flat_map(of)
    }

    pub fn is_edited(&self, row: usize, col: usize) -> bool {
        let document = self.rows.get(&row);
        document.is_some_and(|document| document.cols.contains(&col))
    }
}

/// The edits of documents.
impl CellEdits {
    /// The grid shows other columns, those of `read`.
    pub fn documents_in(&mut self, read: &ResultBuffer) {
        let Documents {
            rows, first, added, ..
        } = &mut self.documents;
        for alone in first.values_mut().chain(added.values_mut()) {
            if let Some(again) = alone.with_columns(read.document_columns().to_vec()) {
                *alone = Arc::new(again);
            }
        }
        for (row, edited) in rows {
            let (read, at) = match added.get(row) {
                Some(alone) => (&**alone, 0),
                None => (read, *row),
            };
            if let Some(again) = EditedDocument::new(read, at, edited.changes.clone()) {
                *edited = again;
            }
        }
    }

    /// Add Row and Duplicate Row: `document`, alone in its buffer, under `above`. Its number.
    pub fn add_document(&mut self, above: Option<usize>, document: Arc<ResultBuffer>) -> usize {
        let row = self.add_row(above, Vec::new());
        self.documents.added.insert(row, document);
        row
    }

    /// The document added at `row`, alone in a buffer, without what is typed in it since.
    pub fn added_document(&self, row: usize) -> Option<&Arc<ResultBuffer>> {
        self.documents.added.get(&row)
    }

    /// A new document was saved, and is `stored` now.
    pub fn document_added(&mut self, row: usize, stored: Arc<ResultBuffer>) {
        self.document_settled(row);
        self.documents.added.insert(row, stored);
        self.added.insert(row, Added::Document);
    }

    /// Deleted by a save, or found gone by it: the grid no longer shows the row.
    pub fn document_deleted(&mut self, row: usize) {
        self.document_settled(row);
        self.deleted.remove(&row);
        self.gone.insert(row);
    }

    pub fn target_document(&self) -> Option<&DocumentTarget> {
        match &self.state {
            Editability::Documents(target) => Some(target),
            _ => None,
        }
    }

    pub fn document(&self, row: usize) -> Option<&EditedDocument> {
        self.documents.rows.get(&row)
    }

    pub fn documents(&self) -> impl Iterator<Item = (usize, &EditedDocument)> {
        self.documents.rows.iter().map(|(row, it)| (*row, it))
    }

    /// A change at `at` leaves the document at `row` as `edited`, or as it was read.
    pub fn set_document(
        &mut self,
        row: usize,
        at: Vec<DocumentStep>,
        edited: Option<EditedDocument>,
    ) {
        let before = self.document(row).map(|it| it.changes.clone());
        let before = before.unwrap_or_default();
        let after = edited.as_ref().map(|it| &it.changes[..]);
        self.notice = None;
        self.warning = None;
        if self.failed == Some(row) {
            self.failed = None;
        }
        if before != after.unwrap_or_default() {
            self.documents.undo.push(Step { row, at, before });
        }
        self.put_document(row, edited);
    }

    /// As [`set_document`](Self::set_document), and `⌘Z` does not take it back.
    pub fn put_document(&mut self, row: usize, edited: Option<EditedDocument>) {
        self.version += 1;
        match edited {
            Some(edited) => {
                self.documents.rows.insert(row, edited);
            }
            None => {
                self.documents.rows.remove(&row);
                self.documents.first.remove(&row);
            }
        }
    }

    /// `⌘Z`: the row, the place in its document, and the changes it had before.
    pub fn undo_document(&mut self) -> Option<(usize, Vec<DocumentStep>, Vec<DocumentChange>)> {
        let step = self.documents.undo.pop()?;
        self.notice = None;
        self.warning = None;
        Some((step.row, step.at, step.before))
    }

    /// The server has something else at `row` than was read, and the grid now too: `before` is
    /// what it showed. What `⌘Z` would bring back was typed over that.
    pub fn document_read_again(&mut self, row: usize, before: Arc<ResultBuffer>) {
        self.documents.first.entry(row).or_insert(before);
        self.documents.undo.retain(|step| step.row != row);
    }

    /// Saved, or gone from the server: no edits any more.
    pub fn document_settled(&mut self, row: usize) {
        self.put_document(row, None);
        self.documents.undo.retain(|step| step.row != row);
        if self.failed == Some(row) {
            self.failed = None;
        }
    }

    /// The server refused what was typed at `keys` of `row`.
    pub fn refuse_document(&mut self, row: usize, keys: &[String]) {
        self.failed = Some(row);
        self.documents.refused = keys.to_vec();
    }

    /// The cell of the key `path` in `row` holds something the server refused. It may name a key
    /// inside the one of the cell, or the object around it.
    pub(super) fn refused_document(&self, row: usize, path: &[String]) -> bool {
        let keys = &self.documents.refused;
        let path = path.join(".");
        let within = |outer: &str, inner: &str| {
            let rest = inner.strip_prefix(outer);
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        };
        self.failed == Some(row)
            && (keys.is_empty()
                || keys
                    .iter()
                    .any(|key| within(&path, key) || within(key, &path)))
    }

    /// What the pointer over an edited cell says when another program changed it meanwhile.
    /// `now` is the row as the grid has it, and its place there.
    pub fn changed_by_others(
        &self,
        row: usize,
        col: usize,
        now: (&ResultBuffer, usize),
    ) -> Option<SharedString> {
        let edited = self.document(row).filter(|it| it.cols.contains(&col))?;
        let first = self.documents.first.get(&row)?;
        let cell = |buffer: &ResultBuffer, row| buffer.typed_row(row)?.into_iter().nth(col);
        others_text(
            cell(first, 0)?,
            cell(now.0, now.1)?,
            cell(&edited.shown, 0)?,
        )
    }

    /// The document at `row` as it was before another program changed it; `None` when none did.
    pub fn document_before(&self, row: usize) -> Option<&Arc<ResultBuffer>> {
        self.documents.first.get(&row)
    }
}

/// What the pointer over an edited value deep in a document says when another program changed it
/// meanwhile. Each document is a row of its buffer.
pub fn changed_inside(
    before: (&ResultBuffer, usize),
    now: (&ResultBuffer, usize),
    shown: (&ResultBuffer, usize),
    at: &[DocumentStep],
) -> Option<SharedString> {
    let held = |(buffer, row): (&ResultBuffer, usize)| {
        let mut place = Vec::with_capacity(at.len());
        for step in at {
            place.push(match step {
                DocumentStep::Item(ix) => *ix,
                DocumentStep::Key(key) => {
                    let all = buffer.nodes(row, &place, 0..usize::MAX)?.nodes;
                    all.iter()
                        .position(|node| node.key.as_deref() == Some(key))?
                }
            });
        }
        buffer.typed_node(row, &place)
    };
    others_text(held(before), held(now), held(shown))
}

fn others_text(
    before: Option<String>,
    now: Option<String>,
    yours: Option<String>,
) -> Option<SharedString> {
    if before == now {
        return None;
    }
    let told = |value: Option<String>| value.map_or(t!("documents.no_value").into(), short);
    let text = t!(
        "documents.changed_by_others",
        before = told(before),
        now = told(now),
        yours = told(yours)
    );
    Some(text.into())
}

fn short(text: String) -> String {
    match text.char_indices().nth(TOLD) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text,
    }
}

fn changed(documents: usize) -> String {
    match documents {
        1 => t!("documents.changed_one").into(),
        documents => t!("documents.changed", documents = result::count(documents)).into(),
    }
}

fn new_documents(documents: usize) -> String {
    match documents {
        1 => t!("documents.new_one").into(),
        documents => t!("documents.new", documents = result::count(documents)).into(),
    }
}

/// The words of the counts that are not 0.
fn counted(parts: [(usize, String); 3]) -> Vec<String> {
    let some = parts.into_iter().filter(|(count, _)| *count > 0);
    some.map(|(_, words)| words).collect()
}

/// `1 new document · 2 documents changed · 1 document to delete`, a count of 0 left out.
pub fn bar_text(tally: Tally) -> String {
    let to_delete = match tally.deleted {
        1 => t!("documents.to_delete_one").into(),
        documents => t!("documents.to_delete", documents = result::count(documents)).into(),
    };
    let parts = [
        (tally.new, new_documents(tally.new)),
        (tally.changed, changed(tally.changed)),
        (tally.deleted, to_delete),
    ];
    counted(parts).join(" · ")
}

/// The edit bar over the documents one save deletes.
pub fn too_many_text(documents: usize) -> String {
    t!(
        "documents.too_many",
        documents = result::count(documents),
        most = result::count(MOST_DELETED)
    )
    .into()
}

pub fn review_title(name: &CollectionName) -> String {
    t!("edit.review_title", table = name.to_string()).into()
}

/// How the commands go, and what is read first. `place` is the connection, in `**`.
pub fn review_explanation(plan: &DocumentSavePlan, place: &str) -> String {
    let commands = plan.commands();
    let count = commands.len();
    let read = commands.filter(|(row, _)| !matches!(row, DocumentRow::New(_)));
    let how: String = match (count, plan.together()) {
        (1, _) => t!("documents.review_one", place = place).into(),
        (count, true) => t!(
            "documents.review_together",
            count = result::count(count),
            place = place
        )
        .into(),
        (count, false) => t!(
            "documents.review_in_turn",
            count = result::count(count),
            place = place
        )
        .into(),
    };
    let first = match read.count() {
        0 => return how,
        1 => t!("documents.reads_one"),
        documents => t!("documents.reads", documents = result::count(documents)),
    };
    format!("{how} {first}")
}

/// `Run 4 Commands`.
pub fn run_label(count: usize) -> String {
    match count {
        1 => t!("documents.run_one").into(),
        count => t!("documents.run", count = result::count(count)).into(),
    }
}

/// `Saved shop.orders in 9 ms: 1 new document, 2 documents changed. The grid shows what the server
/// stored.` Instead of the last sentence, how many new ones the filter does not keep.
pub fn saved_text(name: &CollectionName, applied: &Applied, elapsed: Duration) -> String {
    let deleted = match applied.deleted {
        1 => t!("documents.deleted_one").into(),
        documents => t!("documents.deleted", documents = result::count(documents)).into(),
    };
    let done = counted([
        (applied.new, new_documents(applied.new)),
        (applied.changed, changed(applied.changed)),
        (applied.deleted, deleted),
    ]);
    let saved = t!(
        "documents.saved",
        table = name.to_string(),
        time = result::time(elapsed),
        done = done.join(", ")
    );
    let then = match applied.outside {
        0 => t!("documents.shows_stored"),
        1 if applied.new == 1 => t!("documents.outside_it"),
        1 => t!("documents.outside_one"),
        documents => t!("documents.outside", documents = result::count(documents)),
    };
    format!("{saved} {then}")
}

/// The commands of `plan` that saved something, each with how many documents it is about, for the
/// history: those that delete go together, as a user can mark thousands at once.
pub fn sent(plan: &DocumentSavePlan, saved: &[SavedDocument]) -> Vec<(String, u64)> {
    let saved: HashSet<DocumentRow> = saved.iter().map(|saved| saved.row).collect();
    let sent = plan.commands().filter(|(row, _)| saved.contains(row));
    let (deletes, others): (Vec<_>, Vec<_>) =
        sent.partition(|(row, _)| matches!(row, DocumentRow::Deleted(_)));
    let deletes: Vec<&str> = deletes.into_iter().map(|(_, text)| text).collect();
    let together = (!deletes.is_empty()).then(|| (deletes.join("\n"), deletes.len() as u64));
    let others = others.into_iter().map(|(_, text)| (text.to_owned(), 1));
    together.into_iter().chain(others).collect()
}

/// The buttons beside why a save did not end as asked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ways {
    /// Read Again, of the document at this row of the grid.
    pub read_again: Option<usize>,
    /// Discard Edits.
    pub discard: bool,
    /// Check Again.
    pub check_again: bool,
}

pub fn ways(error: &DocumentSaveError, pending: &Pending) -> Ways {
    let (row, problem) = match error {
        DocumentSaveError::Document { row, problem }
        | DocumentSaveError::Stopped { row, problem, .. } => (row, problem),
        DocumentSaveError::Unknown { .. } => {
            return Ways {
                check_again: true,
                ..Ways::default()
            };
        }
        _ => return Ways::default(),
    };
    match (problem, row) {
        (DocumentProblem::Changed(_), row) => Ways {
            read_again: pending.row(*row),
            discard: true,
            check_again: false,
        },
        (DocumentProblem::Deleted, _) => Ways {
            discard: true,
            ..Ways::default()
        },
        _ => Ways::default(),
    }
}

/// What Read Again says of the document at `row`, the number the grid shows: `lost` are the places
/// whose edits cannot be made in it any more.
pub fn read_again_text(row: usize, lost: &[Vec<DocumentStep>], left: bool) -> String {
    let names: Vec<String> = lost.iter().map(|at| steps_name(at)).collect();
    match (names.is_empty(), left) {
        (true, true) => t!("documents.read_again", row = row).into(),
        (true, false) => t!("documents.read_again_same", row = row).into(),
        (false, _) => t!(
            "documents.read_again_lost",
            row = row,
            keys = names.join(", ")
        )
        .into(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use qd_core::CollectionName;
    use qd_engine::{DocumentRow, MOST_DELETED};

    use super::super::{Applied, Pending, Tally};
    use super::{bar_text, run_label, saved_text, too_many_text};

    fn tally(new: usize, changed: usize, deleted: usize) -> Tally {
        Tally {
            new,
            changed,
            deleted,
            cells: changed,
        }
    }

    #[test]
    fn the_bar_counts_documents_and_leaves_out_none() {
        assert_eq!(bar_text(tally(1, 0, 0)), "1 new document");
        assert_eq!(bar_text(tally(0, 1, 0)), "1 document changed");
        assert_eq!(bar_text(tally(0, 0, 1)), "1 document to delete");
        assert_eq!(
            bar_text(tally(1, 2, 1)),
            "1 new document · 2 documents changed · 1 document to delete"
        );
        assert_eq!(
            bar_text(tally(1_200, 0, 3_000)),
            "1,200 new documents · 3,000 documents to delete"
        );
    }

    #[test]
    fn one_save_deletes_up_to_ten_thousand_documents() {
        assert!(!tally(0, 0, MOST_DELETED).too_many());
        assert!(tally(0, 0, MOST_DELETED + 1).too_many());
        assert_eq!(
            too_many_text(12_400),
            "12,400 documents to delete. One save deletes up to 10,000."
        );
    }

    #[test]
    fn the_button_counts_the_commands() {
        assert_eq!(run_label(1), "Run 1 Command");
        assert_eq!(run_label(10_000), "Run 10,000 Commands");
    }

    #[test]
    fn a_save_says_what_it_did_and_which_ones_leave() {
        let name = CollectionName::new("shop", "orders");
        let text = |new, changed, deleted, outside| {
            let applied = Applied {
                new,
                changed,
                deleted,
                outside,
                ..Applied::default()
            };
            saved_text(&name, &applied, Duration::from_millis(9))
        };
        let stored = "The grid shows what the server stored.";
        assert_eq!(
            text(1, 2, 1, 0),
            format!(
                "Saved shop.orders in 9 ms: 1 new document, 2 documents changed, 1 document \
                 deleted. {stored}"
            )
        );
        assert_eq!(
            text(0, 0, 300, 0),
            format!("Saved shop.orders in 9 ms: 300 documents deleted. {stored}")
        );
        assert_eq!(
            text(1, 0, 0, 1),
            "Saved shop.orders in 9 ms: 1 new document. It does not match the filter, so it leaves \
             the grid at the next load."
        );
        let one = text(3, 0, 0, 1);
        assert!(one.contains(": 3 new documents. "), "{one}");
        assert!(!one.contains(". It does"), "which of the three: {one}");
        assert!(text(3, 0, 0, 2).contains("2 "));
    }

    /// The engine names the new documents by their place, and the others by the number shown.
    #[test]
    fn a_command_is_about_a_row_of_the_grid() {
        let pending = Pending {
            rows: [(3, 7)].into_iter().collect(),
            added: vec![40, 41],
            ..Pending::default()
        };
        assert_eq!(pending.row(DocumentRow::Changed(3)), Some(7));
        assert_eq!(pending.row(DocumentRow::Deleted(3)), Some(7));
        assert_eq!(pending.row(DocumentRow::New(1)), Some(41));
        assert_eq!(pending.row(DocumentRow::Deleted(7)), None);
        assert_eq!(pending.row(DocumentRow::New(2)), None);
    }
}
